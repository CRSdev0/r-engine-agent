//! A decoded clip as bytes, kept in the module store by its file's content (source.rs): the next process that plays the
//! same animation file reads the clip from there instead of decoding the model file and reading its keyframes again.
//! Every field the clip plays from is written as it is (floats by their bits), so a clip read back is the decoded one
//! but for its [`Clip::id`], a new one as a decode gives.

use glam::{Quat, Vec3A};

use super::clip::{Clip, JointTrack, Key, Marker, ValueKey, ValueTrack};

/// The layout's own version (the store's key also holds the digest of the code that decodes a clip: build.rs
/// `emit_clip_identity`)
const MAGIC: &[u8; 8] = b"REECLIP2";

/// `clip` as bytes ([`read`] gives it back).
pub(crate) fn write(clip: &Clip) -> Vec<u8> {
    let mut out = Writer(Vec::with_capacity(64 + clip.joints.iter().map(|joint| 48 * joint.keys.len() + 32).sum::<usize>()));
    out.0.extend_from_slice(MAGIC);
    out.flag(clip.uniform_times);
    out.f32(clip.length);
    out.flag(clip.looped);
    out.u32(clip.priority);
    out.flag(clip.curve);
    out.flag(clip.even);
    out.len(clip.joints.len());
    for joint in &clip.joints {
        out.text(&joint.parent);
        out.text(&joint.name);
        out.flag(joint.rotation);
        out.len(joint.keys.len());
        for key in &joint.keys {
            out.f32(key.time);
            for value in key.translation.to_array() {
                out.f32(value);
            }
            for value in key.rotation.to_array() {
                out.f32(value);
            }
            out.u32(key.style);
            out.u32(key.direction);
        }
    }
    for list in [&clip.keyframes, &clip.names] {
        out.len(list.len());
        for (time, name) in list {
            out.f32(*time);
            out.text(name);
        }
    }
    out.len(clip.markers.len());
    for marker in &clip.markers {
        out.f32(marker.time);
        out.text(&marker.name);
        out.bytes(&marker.value);
        out.u32(marker.curve);
    }
    out.len(clip.face.len());
    for track in &clip.face {
        out.text(&track.name);
        out.len(track.keys.len());
        for key in &track.keys {
            out.f32(key.time);
            out.f64(key.value);
            out.u32(key.style);
            out.u32(key.direction);
        }
    }
    out.0
}

/// The clip [`write`] wrote, with a new id; None for bytes it did not write whole.
pub(crate) fn read(bytes: &[u8]) -> Option<Clip> {
    let mut input = Reader(bytes.strip_prefix(MAGIC.as_slice())?);
    let mut clip = Clip {
        uniform_times: input.flag()?,
        length: input.f32()?,
        looped: input.flag()?,
        priority: input.u32()?,
        curve: input.flag()?,
        even: input.flag()?,
        ..Clip::default()
    };
    let joints = input.len(13)?;
    clip.joints.reserve_exact(joints);
    for _ in 0..joints {
        let parent = input.text()?;
        let name = input.text()?;
        let rotation = input.flag()?;
        let count = input.len(40)?;
        let mut keys = Vec::with_capacity(count);
        for _ in 0..count {
            let time = input.f32()?;
            let translation = Vec3A::new(input.f32()?, input.f32()?, input.f32()?);
            let rotation = Quat::from_xyzw(input.f32()?, input.f32()?, input.f32()?, input.f32()?);
            keys.push(Key { time, translation, rotation, style: input.u32()?, direction: input.u32()? });
        }
        clip.joints.push(JointTrack { parent, name, keys, rotation });
    }
    for list in [&mut clip.keyframes, &mut clip.names] {
        let count = input.len(8)?;
        list.reserve_exact(count);
        for _ in 0..count {
            list.push((input.f32()?, input.text()?));
        }
    }
    let markers = input.len(16)?;
    clip.markers.reserve_exact(markers);
    for _ in 0..markers {
        clip.markers.push(Marker { time: input.f32()?, name: input.text()?, value: input.bytes()?, curve: input.u32()? });
    }
    let tracks = input.len(8)?;
    clip.face.reserve_exact(tracks);
    for _ in 0..tracks {
        let name = input.text()?;
        let count = input.len(16)?;
        let mut keys = Vec::with_capacity(count);
        for _ in 0..count {
            keys.push(ValueKey { time: input.f32()?, value: input.f64()?, style: input.u32()?, direction: input.u32()? });
        }
        clip.face.push(ValueTrack { name, keys });
    }
    input.0.is_empty().then_some(clip)
}

struct Writer(Vec<u8>);

impl Writer {
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }

    fn f64(&mut self, value: f64) {
        self.0.extend_from_slice(&value.to_bits().to_le_bytes());
    }

    fn flag(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    fn len(&mut self, len: usize) {
        self.u32(u32::try_from(len).expect("a clip's list fits in 32 bits"));
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.len(bytes.len());
        self.0.extend_from_slice(bytes);
    }

    fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }

    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(u64::from_le_bytes(self.take(8)?.try_into().ok()?)))
    }

    fn flag(&mut self) -> Option<bool> {
        match self.take(1)? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }

    /// A list's length, when the bytes left could hold that many entries of at least `each` bytes
    fn len(&mut self, each: usize) -> Option<usize> {
        let len = self.u32()? as usize;
        (len.saturating_mul(each.max(1)) <= self.0.len()).then_some(len)
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.len(1)?;
        self.take(len).map(<[u8]>::to_vec)
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
}
