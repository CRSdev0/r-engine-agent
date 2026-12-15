//! A Sound's length from its asset's bytes: the sample frames a client plays, at the stream's rate.
//!
//! Roblox delivers sounds as Ogg Vorbis: one logical stream, at the rate it was uploaded with (44.1, 48 and 96 kHz seen; every
//! audio object in a client's HTTP cache, 117 of them, and 1,228 of a game's 1,229 sounds fetched by id were Ogg Vorbis,
//! 2026-11-29/30), and an older upload as the MP3 it was uploaded as (the 1,229th: an emote's song, LAME 3.99 at 128 kb/s with an
//! Info tag). A client's TimeLength is the frames it plays over the stream's rate, in double precision: measured exactly (to the
//! bit, `%.17g`) on a 0.747 client and server.
//!
//! - **Ogg Vorbis** (16 streams: own tones of 100 to 576,007 frames at 22.05 to 96 kHz, mono and stereo, a single-page stream
//!   whose end granule trims it and one whose granules sit past what its packets hold, and six game sounds): what the packets
//!   decode to with the stream's start and end trims applied, the end granule's count for a stream starting at 0 (every one Roblox
//!   delivered), the packets' own count where the end granule asks for more than they hold. Read with Symphonia's Ogg demuxer
//!   (or [`fast_read`], its single-pass equal), which walks the pages and packets and works out each packet's frames from the
//!   Vorbis headers' block sizes, without decoding the audio.
//! - **MP3** ([`read_mp3`]; 31 files: own tones of LAME, shine and Media Foundation at 11.025 to 48 kHz, CBR and VBR, with and
//!   without an ID3v2 tag, an Info, Xing or VBRI first frame, tag frame counts made wrong, junk before the first frame, a Xing frame
//!   in the middle, an ID3v1 tag after the last frame, a last frame cut short, and the emote's song as delivered): every MPEG audio
//!   frame, at 1,152 frames each (MPEG-1) or 576 (MPEG-2 and 2.5), with no gapless trims: a client plays the encoder's delay and
//!   padding and its decoder's 529-frame lag (where the audio starts, from PlaybackLoudness's block RMS: a tone after 1 s of silence
//!   is heard 1105 frames late, 2,257 behind an Info frame, as a decoder that plays every frame from the first puts it). A first
//!   frame holding a Xing tag is not played; one holding an Info or VBRI tag plays as a frame of silence; no tag's frame count is
//!   read (a Xing count of 30 or 60 for 45 frames reads 45).
//!
//! Anything else (another container, Opus or FLAC in Ogg, several logical streams, a stream that does not read to its end, MPEG
//! layer I or II, an MP3 with bytes between its frames) has no length here: such a sound stays unloaded and says why, rather
//! than taking a length the client may not give it.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Mutex,
};

use rustc_hash::FxHashMap;
use symphonia::core::{
    checksum::Crc32,
    codecs::{CodecParameters, audio::well_known::CODEC_ID_VORBIS},
    formats::{FormatOptions, FormatReader},
    io::{BitReaderRtl, MediaSourceStream, MediaSourceStreamOptions, Monitor, ReadBitsRtl},
};

use crate::files;

/// A stream's playable sample frames and its rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Length {
    pub frames: u64,
    pub rate: u32,
}

impl Length {
    /// TimeLength: frames over the rate, in double precision (measured: the client's value to the bit).
    pub fn seconds(self) -> f64 {
        self.frames as f64 / f64::from(self.rate)
    }
}

/// The length of the sound in `bytes`, or why there is none.
pub fn read(bytes: Vec<u8>) -> Result<Length, String> {
    if bytes.starts_with(b"OggS") {
        if let Some(length) = fast_read(&bytes) {
            return Ok(length);
        }
        return read_symphonia(bytes);
    }
    read_mp3(&bytes).map_err(|why| why.unwrap_or_else(|| format!("neither Ogg Vorbis nor MP3 ({}), the formats Roblox delivers sounds in", kind_of(&bytes))))
}

/// An MPEG audio Layer III frame's header: what the walk needs of it.
#[derive(Clone, Copy)]
struct Mp3Frame {
    /// The header's version bits: 3 MPEG-1, 2 MPEG-2, 0 MPEG-2.5
    version: u8,
    rate: u32,
    /// Bytes from this header to the next one
    size: usize,
    /// Bytes of side information after the header (where a first frame's Xing, Info tag starts)
    side: usize,
}

impl Mp3Frame {
    /// The frame whose header starts at `at`, if one does (Layer III only; no free-format bitrate, whose size is unknown).
    #[inline]
    fn at(bytes: &[u8], at: usize) -> Option<Mp3Frame> {
        const KBPS: [[u16; 15]; 2] = [[0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320], [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]];
        let &[sync, flags, rates, mode] = bytes.get(at..at.checked_add(4)?)? else { return None };
        let version = (flags >> 3) & 3;
        let (bitrate, rate_index) = (usize::from(rates >> 4), usize::from((rates >> 2) & 3));
        if sync != 0xFF || flags & 0xE0 != 0xE0 || version == 1 || (flags >> 1) & 3 != 1 || bitrate == 0 || bitrate == 15 || rate_index == 3 {
            return None;
        }
        let mpeg1 = version == 3;
        let rate = [44_100, 48_000, 32_000][rate_index] >> [2, 0, 1, 0][usize::from(version)];
        let bytes_per_kbps = if mpeg1 { 144_000 } else { 72_000 };
        let size = bytes_per_kbps * usize::from(KBPS[usize::from(!mpeg1)][bitrate]) / rate as usize + usize::from((rates >> 1) & 1);
        let side = match (mpeg1, mode >> 6 == 3) {
            (true, false) => 32,
            (true, true) | (false, false) => 17,
            (false, true) => 9,
        };
        Some(Mp3Frame { version, rate, size, side })
    }

    /// Whether `next` continues this frame's stream (a VBR stream's bitrate changes from frame to frame; its version and rate do not).
    #[inline]
    fn same_stream(self, next: Mp3Frame) -> bool {
        next.version == self.version && next.rate == self.rate
    }
}

/// Bytes a client was seen to skip before an MP3's first frame (100 of junk, measured) are looked through up to this far, so the
/// bytes of an image or a model never read as a sound.
const MP3_LEAD: usize = 64 * 1024;

/// The first frame of a stream at or after `from` (within `limit` bytes): one right at `from`, or after junk one followed by a
/// frame of the same stream, so that two headers chance together before anything is taken as a stream.
fn mp3_stream_at(bytes: &[u8], from: usize, limit: usize) -> Option<(usize, Mp3Frame)> {
    if let Some(frame) = Mp3Frame::at(bytes, from) {
        return Some((from, frame));
    }
    let end = bytes.len().min(from.saturating_add(limit));
    (from + 1..end).find_map(|at| {
        let frame = Mp3Frame::at(bytes, at)?;
        let next = Mp3Frame::at(bytes, at + frame.size)?;
        frame.same_stream(next).then_some((at, frame))
    })
}

/// An MP3's length as a client plays it (module notes): every frame after the ID3v2 tags (and any junk before the first), the
/// first one only when it holds no Xing tag. `Err(None)` for bytes that are no MP3; `Err(Some(why))` for one r-engine reads no length
/// of.
fn read_mp3(bytes: &[u8]) -> Result<Length, Option<String>> {
    // ID3v2 tags (one or more, each a 10-byte header, a syncsafe size and an optional 10-byte footer)
    let mut at = 0usize;
    while let Some(&[b'I', b'D', b'3', _, _, flags, a, b, c, d]) = bytes.get(at..at + 10) {
        if (a | b | c | d) & 0x80 != 0 {
            return Err(Some("an MP3 whose ID3v2 tag has a broken size".to_string()));
        }
        let size = (usize::from(a) << 21) | (usize::from(b) << 14) | (usize::from(c) << 7) | usize::from(d);
        at += 10 + size + if flags & 0x10 != 0 { 10 } else { 0 };
    }
    let tagged = at > 0;
    let Some((start, first)) = mp3_stream_at(bytes, at, MP3_LEAD) else {
        return Err(tagged.then(|| "an MP3 tag with no MPEG audio layer III frames after it (layers I and II are not measured)".to_string()));
    };
    let mut frames = 0u64;
    at = start;
    while let Some(frame) = Mp3Frame::at(bytes, at).filter(|frame| first.same_stream(*frame)) {
        frames += 1;
        // (a last frame cut short still plays)
        at = at.saturating_add(frame.size);
    }
    // (after the frames: nothing, a cut frame's end, or a trailer a client does not play, as an ID3v1 tag; frames of the stream
    // again after bytes that are not one are not measured)
    if at < bytes.len() && mp3_stream_at(bytes, at, usize::MAX).is_some_and(|(_, frame)| first.same_stream(frame)) {
        return Err(Some("an MP3 with bytes between its frames that are no frame (not measured)".to_string()));
    }
    let tag = bytes.get(start + 4 + first.side..start + 8 + first.side);
    if tag == Some(b"Xing") {
        frames -= 1;
    }
    if frames == 0 {
        return Err(Some("an MP3 with no audio frames".to_string()));
    }
    let per_frame = if first.version == 3 { 1152 } else { 576 };
    Ok(Length { frames: frames * per_frame, rate: first.rate })
}

/// Fallback through Symphonia's full Ogg demuxer (errors, multi-stream, chained, non-Vorbis or unusual pages).
fn read_symphonia(bytes: Vec<u8>) -> Result<Length, String> {
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), MediaSourceStreamOptions::default());
    let mut reader = symphonia::default::formats::OggReader::try_new(source, FormatOptions::default()).map_err(|error| format!("an Ogg stream that does not read: {error}"))?;
    let [track] = reader.tracks() else {
        return Err(format!("an Ogg file of {} logical streams, where Roblox delivers one", reader.tracks().len()));
    };
    let (id, rate) = match &track.codec_params {
        Some(CodecParameters::Audio(audio)) if audio.codec == CODEC_ID_VORBIS => match audio.sample_rate {
            Some(rate) if rate > 0 => (track.id, rate),
            _ => return Err("an Ogg Vorbis stream without a sample rate".to_string()),
        },
        Some(CodecParameters::Audio(_)) => return Err("an Ogg stream of a codec other than Vorbis, which is all Roblox delivers".to_string()),
        _ => return Err("an Ogg stream that holds no audio".to_string()),
    };
    // (each packet's frames with the stream's start and end trims applied: Packet::dur)
    let mut frames: u64 = 0;
    loop {
        match reader.next_packet() {
            Ok(Some(packet)) if packet.track_id == id => frames = frames.checked_add(packet.dur.get()).ok_or("an Ogg stream too long to count")?,
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => return Err(format!("an Ogg stream that does not read to its end: {error}")),
        }
    }
    Ok(Length { frames, rate })
}

struct OggPage<'a> {
    absgp: u64,
    serial: u32,
    sequence: u32,
    is_continuation: bool,
    is_first_page: bool,
    is_last_page: bool,
    segments: &'a [u8],
    body: &'a [u8],
}

/// Reads one Ogg page from `bytes[*pos..]` and verifies its Ogg CRC-32; returns `None` on any structural or checksum issue.
#[inline]
fn next_page<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<OggPage<'a>> {
    let rest = bytes.get(*pos..)?;
    if rest.len() < 27 || &rest[..4] != b"OggS" || rest[4] != 0 {
        return None;
    }
    let flags = rest[5];
    if flags & 0xf8 != 0 {
        return None;
    }
    let absgp = u64::from_le_bytes(rest[6..14].try_into().ok()?);
    let serial = u32::from_le_bytes(rest[14..18].try_into().ok()?);
    let sequence = u32::from_le_bytes(rest[18..22].try_into().ok()?);
    let expected_crc = u32::from_le_bytes(rest[22..26].try_into().ok()?);
    let n_segments = usize::from(rest[26]);
    let seg_end = 27 + n_segments;
    let segments = rest.get(27..seg_end)?;
    let mut body_len = 0usize;
    for &seg in segments {
        body_len += usize::from(seg);
    }
    let page_end = seg_end + body_len;
    let body = rest.get(seg_end..page_end)?;
    let mut crc = Crc32::new(0);
    crc.process_buf_bytes(&rest[..22]);
    crc.process_buf_bytes(&[0u8; 4]);
    crc.process_buf_bytes(&rest[26..page_end]);
    if crc.crc() != expected_crc {
        return None;
    }
    *pos += page_end;
    Some(OggPage {
        absgp,
        serial,
        sequence,
        is_continuation: (flags & 0x01) != 0,
        is_first_page: (flags & 0x02) != 0,
        is_last_page: (flags & 0x04) != 0,
        segments,
        body,
    })
}

/// Single-pass, zero-packet-copy length reader for a clean single-stream Ogg Vorbis 1 file.
/// Produces the exact same frame count as Symphonia's `OggReader` (`sum(Packet::dur)`) by verifying every page's CRC-32,
/// parsing the Vorbis identification and setup headers for mode block sizes, and inspecting only each audio packet's first byte
/// (bit 0 = audio flag, bits 1..=6 = mode number) with Symphonia's page start/end trimming rules. Returns `None` on anything
/// unusual or invalid so [`read_symphonia`] handles it with its exact error messages.
fn fast_read(bytes: &[u8]) -> Option<Length> {
    let mut pos = 0usize;
    let first = next_page(bytes, &mut pos)?;
    if !first.is_first_page || first.is_continuation || first.is_last_page {
        return None;
    }
    // Identification header: one complete 30-byte packet on the first page.
    if first.segments != [30] || first.body.len() != 30 {
        return None;
    }
    let id = first.body;
    if id[0] != 1 || &id[1..7] != b"vorbis" || u32::from_le_bytes(id[7..11].try_into().ok()?) != 0 {
        return None;
    }
    let n_channels = id[11];
    let rate = u32::from_le_bytes(id[12..16].try_into().ok()?);
    let bs0_exp = id[28] & 0x0f;
    let bs1_exp = id[28] >> 4;
    if n_channels == 0 || rate == 0 || !(6..=13).contains(&bs0_exp) || !(6..=13).contains(&bs1_exp) || bs0_exp > bs1_exp || id[29] != 1 {
        return None;
    }

    let stream_serial = first.serial;
    let mut prev_seq = first.sequence;
    let mut header_stage: u8 = 0; // 0: expecting comment, 1: expecting setup, 2: audio
    let mut header_partial: Vec<u8> = Vec::new();
    let mut num_modes: u8 = 0;
    let mut mode_mask: u8 = 0;
    let mut modes_block_flags: u64 = 0;
    let mut prev_bs_exp: Option<u8> = None;

    let mut in_audio_partial = false;
    let mut partial_first_byte: Option<u8> = None;
    let mut prev_page_end_ts: Option<i64> = None;
    let mut frames: u64 = 0;
    let mut saw_last_page = false;

    // An Ogg page holds at most 255 segments, so at most 255 completed packets.
    let mut page_pkts = [(0u16, 0u16); 255];

    while pos < bytes.len() {
        let page = next_page(bytes, &mut pos)?;
        if page.is_first_page || page.serial != stream_serial || page.sequence != prev_seq.checked_add(1)? {
            return None;
        }
        prev_seq = page.sequence;

        let expected_cont = if header_stage < 2 { !header_partial.is_empty() } else { in_audio_partial };
        if page.is_continuation != expected_cont {
            return None;
        }

        let mut body_off = 0usize;
        let mut seg_idx = 0usize;

        // Parse Vorbis comment and setup headers before audio packets begin.
        while header_stage < 2 && seg_idx < page.segments.len() {
            let pkt_start = body_off;
            let mut completed = false;
            while seg_idx < page.segments.len() {
                let seg = usize::from(page.segments[seg_idx]);
                seg_idx += 1;
                body_off += seg;
                if seg < 255 {
                    completed = true;
                    break;
                }
            }
            let slice = &page.body[pkt_start..body_off];
            if !completed {
                header_partial.extend_from_slice(slice);
                break;
            }
            let pkt: &[u8] = if header_partial.is_empty() {
                slice
            } else {
                header_partial.extend_from_slice(slice);
                &header_partial
            };
            match header_stage {
                0 => {
                    if pkt.len() < 7 || pkt[0] != 3 || &pkt[1..7] != b"vorbis" {
                        return None;
                    }
                    header_stage = 1;
                }
                1 => {
                    let (modes, flags) = parse_vorbis_setup_modes(pkt, n_channels)?;
                    num_modes = modes;
                    let mode_bits = ilog(u32::from(num_modes) - 1);
                    mode_mask = (1u8 << mode_bits) - 1;
                    modes_block_flags = flags;
                    header_stage = 2;
                }
                _ => unreachable!(),
            }
            header_partial.clear();
        }

        // Audio packets: inspect only the first byte of each packet (no packet buffer copies).
        if header_stage == 2 && seg_idx < page.segments.len() {
            let mut pkt_count = 0usize;
            let mut total_pkt_dur = 0u64;
            let mut total_pkt_discard = 0u64;
            let mut cur_first_byte = if in_audio_partial { partial_first_byte } else { None };
            let mut pkt_has_bytes = in_audio_partial;

            while seg_idx < page.segments.len() {
                let seg = usize::from(page.segments[seg_idx]);
                seg_idx += 1;
                if seg > 0 {
                    if cur_first_byte.is_none() {
                        cur_first_byte = Some(page.body[body_off]);
                    }
                    pkt_has_bytes = true;
                    body_off += seg;
                }
                if seg < 255 {
                    let first_byte = cur_first_byte?;
                    if first_byte & 1 != 0 {
                        return None;
                    }
                    let mode_num = (first_byte >> 1) & mode_mask;
                    if mode_num >= num_modes {
                        return None;
                    }
                    let cur_bs_exp = if (modes_block_flags >> mode_num) & 1 != 0 { bs1_exp } else { bs0_exp };
                    let cur_block_n = 1u16 << cur_bs_exp;
                    let (dur, discard) = match prev_bs_exp {
                        Some(prev) => (((1u16 << prev) >> 2) + (cur_block_n >> 2), 0u16),
                        None => (cur_block_n >> 1, cur_block_n >> 1),
                    };
                    prev_bs_exp = Some(cur_bs_exp);
                    page_pkts[pkt_count] = (dur, discard);
                    pkt_count += 1;
                    total_pkt_dur += u64::from(dur);
                    total_pkt_discard += u64::from(discard);
                    cur_first_byte = None;
                    pkt_has_bytes = false;
                }
            }
            in_audio_partial = pkt_has_bytes;
            partial_first_byte = cur_first_byte;

            if pkt_count > 0 {
                let page_end_ts = i64::try_from(page.absgp).ok()?;
                let page_start_ts = match prev_page_end_ts {
                    Some(prev) => prev,
                    None => {
                        let raw = page_end_ts.saturating_sub_unsigned(total_pkt_dur);
                        if page.is_last_page {
                            let no_padding = total_pkt_discard.checked_add(page_end_ts as u64)?;
                            if total_pkt_dur >= no_padding { -(total_pkt_discard as i64) } else { raw }
                        } else {
                            raw
                        }
                    }
                };
                prev_page_end_ts = Some(page_end_ts);

                let mut next_pkt_pts = page_start_ts;
                for &(dur, trim_start) in &page_pkts[..pkt_count] {
                    next_pkt_pts = next_pkt_pts.saturating_add_unsigned(u64::from(dur));
                    let mut eff = u64::from(dur - trim_start);
                    if next_pkt_pts > page_end_ts {
                        let trim_end = page_end_ts.abs_diff(next_pkt_pts).min(eff);
                        eff -= trim_end;
                    }
                    frames = frames.checked_add(eff)?;
                }
            }
        }

        if page.is_last_page {
            saw_last_page = true;
            if pos != bytes.len() {
                return None;
            }
            break;
        }
    }

    if !saw_last_page || header_stage != 2 || in_audio_partial || !header_partial.is_empty() || prev_page_end_ts.is_none() {
        return None;
    }
    Some(Length { frames, rate })
}

#[inline(always)]
fn ilog(x: u32) -> u32 {
    32 - x.leading_zeros()
}

fn lookup1_values(entries: u32, dimensions: u16) -> Option<u32> {
    if dimensions == 0 {
        return None;
    }
    let dim = u32::from(dimensions);
    let mut value = (entries as f32).powf(1.0f32 / f32::from(dimensions)).floor() as u32;
    while value.checked_pow(dim).is_none_or(|p| p > entries) {
        value = value.checked_sub(1)?;
    }
    while value.checked_add(1).and_then(|v| v.checked_pow(dim)).is_some_and(|p| p <= entries) {
        value += 1;
    }
    Some(value)
}

/// Parses a Vorbis I setup header packet for `(num_modes, modes_block_flags)`.
fn parse_vorbis_setup_modes(pkt: &[u8], audio_channels: u8) -> Option<(u8, u64)> {
    if pkt.len() < 7 || pkt[0] != 5 || &pkt[1..7] != b"vorbis" {
        return None;
    }
    let mut bs = BitReaderRtl::new(&pkt[7..]);

    // Codebooks
    let codebook_count = bs.read_bits_leq32(8).ok()? + 1;
    for _ in 0..codebook_count {
        if bs.read_bits_leq32(24).ok()? != 0x564342 {
            return None;
        }
        let dimensions = bs.read_bits_leq32(16).ok()? as u16;
        let entries = bs.read_bits_leq32(24).ok()?;
        if !bs.read_bool().ok()? {
            if bs.read_bool().ok()? {
                for _ in 0..entries {
                    if bs.read_bool().ok()? {
                        bs.ignore_bits(5).ok()?;
                    }
                }
            } else {
                bs.ignore_bits(entries.checked_mul(5)?).ok()?;
            }
        } else {
            let mut cur_entry = 0u32;
            bs.ignore_bits(5).ok()?;
            loop {
                let num_bits = if entries > cur_entry { ilog(entries - cur_entry) } else { 0 };
                let num = bs.read_bits_leq32(num_bits).ok()?;
                cur_entry = cur_entry.checked_add(num)?;
                if cur_entry > entries {
                    return None;
                }
                if cur_entry == entries {
                    break;
                }
            }
        }
        let lookup_type = bs.read_bits_leq32(4).ok()?;
        match lookup_type {
            0 => {}
            1 | 2 => {
                bs.ignore_bits(64).ok()?;
                let value_bits = bs.read_bits_leq32(4).ok()? + 1;
                bs.ignore_bits(1).ok()?;
                let lookup_values = if lookup_type == 1 {
                    lookup1_values(entries, dimensions)?
                } else {
                    entries.checked_mul(u32::from(dimensions))?
                };
                bs.ignore_bits(lookup_values.checked_mul(value_bits)?).ok()?;
            }
            _ => return None,
        }
    }

    // Time domain transforms (placeholders, must be 0)
    let tdt_count = bs.read_bits_leq32(6).ok()? + 1;
    for _ in 0..tdt_count {
        if bs.read_bits_leq32(16).ok()? != 0 {
            return None;
        }
    }

    // Floors
    let floor_count = bs.read_bits_leq32(6).ok()? + 1;
    for _ in 0..floor_count {
        match bs.read_bits_leq32(16).ok()? {
            0 => {
                bs.ignore_bits(8 + 16 + 16 + 6 + 8).ok()?;
                let n_books = bs.read_bits_leq32(4).ok()? + 1;
                bs.ignore_bits(n_books * 8).ok()?;
            }
            1 => {
                let partitions = bs.read_bits_leq32(5).ok()? as usize;
                let mut part_classes = [0u8; 32];
                let mut class_dims = [0u8; 16];
                if partitions > 0 {
                    let mut max_class = 0u8;
                    for slot in &mut part_classes[..partitions] {
                        let c = bs.read_bits_leq32(4).ok()? as u8;
                        *slot = c;
                        max_class = max_class.max(c);
                    }
                    for dim in &mut class_dims[..=usize::from(max_class)] {
                        *dim = bs.read_bits_leq32(3).ok()? as u8 + 1;
                        let subclass_bits = bs.read_bits_leq32(2).ok()?;
                        if subclass_bits != 0 {
                            bs.ignore_bits(8).ok()?;
                        }
                        bs.ignore_bits((1u32 << subclass_bits) * 8).ok()?;
                    }
                }
                bs.ignore_bits(2).ok()?;
                let rangebits = bs.read_bits_leq32(4).ok()?;
                for &class_idx in &part_classes[..partitions] {
                    bs.ignore_bits(u32::from(class_dims[usize::from(class_idx)]) * rangebits).ok()?;
                }
            }
            _ => return None,
        }
    }

    // Residues
    let residue_count = bs.read_bits_leq32(6).ok()? + 1;
    for _ in 0..residue_count {
        bs.ignore_bits(16 + 24 + 24 + 24).ok()?;
        let classifications = bs.read_bits_leq32(6).ok()? + 1;
        bs.ignore_bits(8).ok()?;
        let mut num_codebooks = 0u32;
        for _ in 0..classifications {
            let low = bs.read_bits_leq32(3).ok()? as u8;
            let high = if bs.read_bool().ok()? { bs.read_bits_leq32(5).ok()? as u8 } else { 0 };
            num_codebooks += ((high << 3) | low).count_ones();
        }
        bs.ignore_bits(num_codebooks * 8).ok()?;
    }

    // Channel mappings
    let mapping_count = bs.read_bits_leq32(6).ok()? + 1;
    for _ in 0..mapping_count {
        if bs.read_bits_leq32(16).ok()? != 0 {
            return None;
        }
        let num_submaps = if bs.read_bool().ok()? { bs.read_bits_leq32(4).ok()? + 1 } else { 1 };
        if bs.read_bool().ok()? {
            let coupling_steps = bs.read_bits_leq32(8).ok()? + 1;
            let coupling_bits = ilog(u32::from(audio_channels - 1));
            bs.ignore_bits(coupling_steps * coupling_bits * 2).ok()?;
        }
        if bs.read_bits_leq32(2).ok()? != 0 {
            return None;
        }
        if num_submaps > 1 {
            bs.ignore_bits(u32::from(audio_channels) * 4).ok()?;
        }
        bs.ignore_bits(num_submaps * 24).ok()?;
    }

    // Modes
    let mode_count = (bs.read_bits_leq32(6).ok()? + 1) as u8;
    let mut modes_block_flags = 0u64;
    for i in 0..mode_count {
        if bs.read_bool().ok()? {
            modes_block_flags |= 1u64 << i;
        }
        if bs.read_bits_leq32(16).ok()? != 0 || bs.read_bits_leq32(16).ok()? != 0 {
            return None;
        }
        bs.ignore_bits(8).ok()?;
    }
    if !bs.read_bool().ok()? {
        return None;
    }
    Some((mode_count, modes_block_flags))
}

/// What `bytes` look like, for a refusal.
fn kind_of(bytes: &[u8]) -> &'static str {
    match bytes {
        [b'I', b'D', b'3', ..] => "MP3",
        [0xFF, second, ..] if second & 0xE0 == 0xE0 => "MPEG audio",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => "WAVE",
        [b'f', b'L', b'a', b'C', ..] => "FLAC",
        _ => "unknown bytes",
    }
}

/// What a file's bytes were read as, per process, by file and stamp (a warm `r-engine serve` reads each sound once). Only lengths
/// are kept: a file that did not read is read again next time.
static KEPT: Mutex<Option<FxHashMap<PathBuf, (files::Stamp, Length)>>> = Mutex::new(None);

/// The length of the sound in file `path`, read once per process while the file is unchanged.
pub fn of_file(path: &Path) -> Result<Length, String> {
    let stamp = files::stamp(path);
    files::note_stamp(path, stamp);
    let stamp = stamp.ok_or_else(|| format!("{}: not found", path.display()))?;
    of_file_stamped_inner(path, stamp)
}

/// [`of_file`] when the caller already queried `path`'s [`files::Stamp`] (avoids a second stat syscall).
pub(crate) fn of_file_stamped(path: &Path, stamp: files::Stamp) -> Result<Length, String> {
    files::note_stamp(path, Some(stamp));
    of_file_stamped_inner(path, stamp)
}

fn read_file_bytes(path: &Path, known_len: u64) -> Result<Vec<u8>, String> {
    if (1..=16 * 1024 * 1024).contains(&known_len) {
        let mut file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut bytes = vec![0u8; known_len as usize];
        if std::io::Read::read_exact(&mut file, &mut bytes).is_ok() {
            return Ok(bytes);
        }
    }
    std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn of_file_stamped_inner(path: &Path, stamp: files::Stamp) -> Result<Length, String> {
    if let Some((kept, length)) = KEPT.lock().unwrap().get_or_insert_with(FxHashMap::default).get(path)
        && *kept == stamp
    {
        return Ok(*length);
    }
    let bytes = read_file_bytes(path, stamp.len)?;
    let length = read(bytes)?;
    KEPT.lock().unwrap().get_or_insert_with(FxHashMap::default).insert(path.to_path_buf(), (stamp, length));
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Own tones (ffmpeg's libvorbis, sine 440 Hz) and the frames a 0.747 client and server gave them (TimeLength x rate, exact):
    /// tests/data/sounds/*.ogg
    #[test]
    #[allow(clippy::excessive_precision)] // (the client's TimeLength as `%.17g` printed it)
    fn lengths_are_the_frames_a_client_plays() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
        for (file, frames, rate, seconds) in [
            ("odd_44k_mono.ogg", 12345, 44100, 0.27993197278911564),
            ("odd_48k_stereo.ogg", 50001, 48000, 1.0416875000000001),
            ("odd_22k_mono.ogg", 7777, 22050, 0.35269841269841268),
            ("tiny_44k_mono.ogg", 100, 44100, 0.0022675736961451248),
            ("half_44k_mono.ogg", 22050, 44100, 0.5),
            // (granules 1000 past what the one page's packets hold: the client plays the packets' 12864)
            ("shifted_44k_mono.ogg", 12864, 44100, 0.29170068027210883),
        ] {
            let bytes = std::fs::read(data.join(file)).unwrap();
            let fast = fast_read(&bytes).unwrap_or_else(|| panic!("fast_read declined valid fixture {file}"));
            let symphonia = read_symphonia(bytes.clone()).unwrap();
            assert_eq!(fast, symphonia, "{file}: fast_read vs symphonia");
            let length = read(bytes).unwrap();
            assert_eq!(length, Length { frames, rate }, "{file}");
            assert_eq!(length.seconds().to_bits(), f64::to_bits(seconds), "{file}");
        }
    }

    #[test]
    fn fast_read_declines_corrupt_truncated_and_chained_streams() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
        let valid = std::fs::read(data.join("two_44k_mono.ogg")).unwrap();
        assert_eq!(fast_read(&valid), Some(read_symphonia(valid.clone()).unwrap()));

        // Truncated before end of last page: fast_read declines and Symphonia gives the error.
        let truncated = valid[..valid.len() - 10].to_vec();
        assert_eq!(fast_read(&truncated), None);
        assert_eq!(read(truncated.clone()), read_symphonia(truncated));

        // Single bit flipped in an audio page body (CRC mismatch): fast_read declines.
        let mut flipped = valid.clone();
        let mid = flipped.len() - 50;
        flipped[mid] ^= 0x01;
        assert_eq!(fast_read(&flipped), None);
        assert_eq!(read(flipped.clone()), read_symphonia(flipped));

        // Chained physical streams (two copies concatenated): fast_read declines.
        let mut chained = valid.clone();
        chained.extend_from_slice(&valid);
        assert_eq!(fast_read(&chained), None);
        assert_eq!(read(chained.clone()), read_symphonia(chained));

        // Header-only stream (EOS on the comment/setup page, zero audio packets): fast_read declines and Symphonia fails.
        let mut pos = 0usize;
        let _p0 = next_page(&valid, &mut pos).unwrap();
        let p1_start = pos;
        let _p1 = next_page(&valid, &mut pos).unwrap();
        let mut headers_only = valid[..pos].to_vec();
        headers_only[p1_start + 5] |= 0x04;
        headers_only[p1_start + 22..p1_start + 26].fill(0);
        let mut crc = Crc32::new(0);
        crc.process_buf_bytes(&headers_only[p1_start..]);
        headers_only[p1_start + 22..p1_start + 26].copy_from_slice(&crc.crc().to_le_bytes());
        assert_eq!(fast_read(&headers_only), None);
        assert_eq!(read(headers_only.clone()), read_symphonia(headers_only));
    }

    /// Own MP3 tones (ffmpeg 7.1's libmp3lame, 440 Hz; some edited as named) and the frames a 0.747 client and server gave them
    /// (TimeLength x rate, exact; each twice): tests/data/sounds/*.mp3. `audio` is what the encoder was given, for contrast.
    #[test]
    #[allow(clippy::excessive_precision)] // (the client's TimeLength as `%.17g` printed it)
    fn mp3_lengths_are_every_frame_a_client_plays() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
        for (file, frames, rate, seconds, audio) in [
            // (12 frames after an Info frame, which plays: 13 x 1152, not the 12,345 frames encoded)
            ("lame_cbr_44k_stereo.mp3", 14976, 44100, 0.3395918367346939, 12345),
            ("lame_cbr_48k_mono.mp3", 10368, 48000, 0.216, 7777),
            // (MPEG-2.5: 576 frames each)
            ("lame_cbr_11k_mono.mp3", 6912, 11025, 0.62693877551020405, 5000),
            // (a Xing frame, which does not play, then 45; the second one's Xing count says 60)
            ("lame_vbr_44k_mono.mp3", 51840, 44100, 1.1755102040816328, 50001),
            ("xing_long_44k_mono.mp3", 51840, 44100, 1.1755102040816328, 50001),
            // (MPEG-2 without a tag or ID3v2: every frame)
            ("noxing_cbr_22k_mono.mp3", 9216, 22050, 0.4179591836734694, 7777),
            // (a VBRI first frame plays, its count of 7 unread)
            ("vbri_44k_stereo.mp3", 14976, 44100, 0.3395918367346939, 12345),
            // (two VBR streams back to back: the first Xing frame does not play, the second does)
            ("concat_xing_44k_stereo.mp3", 28800, 44100, 0.65306122448979587, 24690),
            // (100 bytes of junk before the first frame; an ID3v1 tag after the last; a last frame cut by 60 bytes)
            ("junk_lead_44k_stereo.mp3", 14976, 44100, 0.3395918367346939, 12345),
            ("lame_id3v1_44k_stereo.mp3", 14976, 44100, 0.3395918367346939, 12345),
            ("cut_vbr_44k_mono.mp3", 51840, 44100, 1.1755102040816328, 50001),
        ] {
            let bytes = std::fs::read(data.join(file)).unwrap();
            let length = read(bytes).unwrap_or_else(|why| panic!("{file}: {why}"));
            assert_eq!(length, Length { frames, rate }, "{file} (encoded from {audio})");
            assert_eq!(length.seconds().to_bits(), f64::to_bits(seconds), "{file}");
        }
    }

    #[test]
    fn mp3s_r_engine_cannot_count_have_no_length() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
        let valid = std::fs::read(data.join("noxing_cbr_22k_mono.mp3")).unwrap();
        let frame = Mp3Frame::at(&valid, 0).unwrap().size;
        // bytes between frames, with more frames after them
        let third = (0..3).fold(0, |at, _| at + Mp3Frame::at(&valid, at).unwrap().size);
        let mut gap = valid[..third].to_vec();
        gap.extend_from_slice(b"junk between frames");
        gap.extend_from_slice(&valid[third..]);
        assert!(read(gap).unwrap_err().contains("between its frames"));
        // a lone Xing frame plays nothing
        let mut xing = valid[..frame].to_vec();
        let side = Mp3Frame::at(&xing, 0).unwrap().side;
        xing[4..].fill(0);
        xing[4 + side..8 + side].copy_from_slice(b"Xing");
        assert!(read(xing).unwrap_err().contains("no audio frames"));
        // an ID3v2 tag before something else; layer II frames (MPEG-1, 128 kb/s, 44.1 kHz)
        let mut tagged = b"ID3\x04\0\0\0\0\0\x04".to_vec();
        tagged.extend_from_slice(b"\0\0\0\0RIFF");
        assert!(read(tagged).unwrap_err().contains("no MPEG audio layer III frames"));
        let layer2 = [0xFF, 0xFD, 0x90, 0x00].repeat(8);
        assert!(read(layer2).unwrap_err().contains("neither Ogg Vorbis nor MP3 (MPEG audio)"));
    }

    #[test]
    fn other_bytes_have_no_length() {
        for (bytes, why) in [
            (b"ID3\x04\0\0\0\0\0\0".to_vec(), "an MP3 tag with no MPEG audio layer III frames"),
            (b"RIFF\0\0\0\0WAVEfmt ".to_vec(), "neither Ogg Vorbis nor MP3 (WAVE)"),
            (b"OggS\0\x02".to_vec(), "does not read"),
            (Vec::new(), "unknown bytes"),
        ] {
            let error = read(bytes).unwrap_err();
            assert!(error.contains(why), "{error}");
        }
    }
}
