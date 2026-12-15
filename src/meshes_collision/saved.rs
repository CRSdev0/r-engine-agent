//! Convex pieces of the CSGPHS stream saved by Studio. Points are in the part's original local frame.
use std::io::Read;

use glam::Vec3;
use rustc_hash::FxHashSet;

pub(super) enum Geometry {
    Box,
    Pieces(Vec<Vec<Vec3>>),
}

pub(super) fn fidelity(bytes: &[u8]) -> Option<&'static str> {
    let header = bytes.strip_prefix(b"CSGPHS")?;
    match (word(header, 0)?, header.get(4..)?) {
        (0, b"BLOCK") => Some("Box"),
        (8, [1, 0, ..]) => Some("Hull"),
        // The two-block UnionOperation saved at Default in 0.747 uses code 6.
        (8, [2 | 6, 0, ..]) => Some("Default"),
        (8, [3, 0, ..]) => Some("PreciseConvexDecomposition"),
        (8, [7, _, ..]) => Some("Tunable"),
        _ => None,
    }
}

fn word(bytes: &[u8], index: usize) -> Option<u32> {
    let start = index.checked_mul(4)?;
    Some(u32::from_le_bytes(bytes.get(start..start.checked_add(4)?)?.try_into().ok()?))
}

fn point(bytes: &[u8]) -> Option<Vec3> {
    let p = Vec3::new(f32::from_bits(word(bytes, 0)?), f32::from_bits(word(bytes, 1)?), f32::from_bits(word(bytes, 2)?));
    p.is_finite().then_some(p)
}

/// The first 60 decompressed bytes contain the unscaled bounds, before any connectivity or vertices.
pub(super) fn bounds(bytes: &[u8]) -> Option<(Vec3, Vec3)> {
    let header = bytes.strip_prefix(b"CSGPHS")?;
    if word(header, 0)? != 8 { return None; }
    let mut decoder = zstd::stream::read::Decoder::new(header.get(6..)?).ok()?;
    let mut info = [0; 60];
    decoder.read_exact(&mut info).ok()?;
    let min = point(&info[36..48])?;
    let max = point(&info[48..])?;
    min.cmple(max).all().then_some((min, max))
}

/// A C symbol adds a vertex. The last E of a surface closes one more loop than its S symbols opened.
/// Reading the stored little-endian words in order consumes each word's valid bits most significant first.
fn surface_sizes(stream: &[u8], bit_count: usize, hull_count: usize) -> Option<Vec<usize>> {
    if stream.len() != bit_count.div_ceil(32).checked_mul(4)? || hull_count > bit_count / 3 {
        return None;
    }
    let mut bits = stream.chunks_exact(4).enumerate().flat_map(|(i, chunk)| {
        let word = u32::from_le_bytes(chunk.try_into().expect("a four-byte word"));
        let width = (bit_count - i * 32).min(32);
        (0..width).rev().map(move |bit| (word >> bit) & 1)
    });
    let mut sizes = Vec::new();
    let (mut vertices, mut open_splits) = (3usize, 0usize);
    let mut unfinished = false;
    while let Some(first) = bits.next() {
        unfinished = true;
        if first == 0 {
            vertices += 1;
            continue;
        }
        match (bits.next()?, bits.next()?) {
            (0, 0) => open_splits += 1,
            (1, 1) if open_splits == 0 => {
                if sizes.len() == hull_count { return None; }
                sizes.push(vertices);
                vertices = 3;
                unfinished = false;
            }
            (1, 1) => open_splits -= 1,
            _ => {}
        }
    }
    (!unfinished && sizes.len() == hull_count).then_some(sizes)
}

/// A table of u32 offsets, including zero and the total, followed by that many words of values.
fn jagged<'a>(input: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let count = word(input, 0)? as usize;
    let (offsets, rest) = input.get(4..)?.split_at_checked(count.checked_mul(4)?)?;
    if count == 0 || word(offsets, 0)? != 0 { return None; }
    let total = word(offsets, count - 1)? as usize;
    let (values, tail) = rest.split_at_checked(total.checked_mul(4)?)?;
    *input = tail;
    Some((offsets, values))
}

fn group<'a>(offsets: &[u8], values: &'a [u8], i: usize) -> Option<&'a [u8]> {
    let a = (word(offsets, i)? as usize).checked_mul(4)?;
    let b = (word(offsets, i + 1)? as usize).checked_mul(4)?;
    values.get(a..b)
}

/// An explicit piece is indexed triangle soup. Taking the hull of the whole soup could close an opening.
fn explicit_pieces(mut input: &[u8], pieces: &mut Vec<Vec<Vec3>>) -> Option<()> {
    if input.is_empty() { return Some(()); }
    let (io, indices) = jagged(&mut input)?;
    let (vo, coords) = jagged(&mut input)?;
    if !input.is_empty() || io.len() != vo.len() { return None; }
    let mut seen = FxHashSet::default();
    for i in 0..io.len() / 4 - 1 {
        let indices = group(io, indices, i)?;
        let coords = group(vo, coords, i)?;
        if !indices.len().is_multiple_of(12) || !coords.len().is_multiple_of(12) { return None; }
        for triangle in indices.chunks_exact(12) {
            let mut corners = [Vec3::ZERO; 3];
            for (j, vertex) in corners.iter_mut().enumerate() {
                let offset = (word(triangle, j)? as usize).checked_mul(12)?;
                *vertex = point(coords.get(offset..offset.checked_add(12)?)?)?;
            }
            // Studio can save both windings. One flat convex piece already has both sides.
            let mut key = corners.map(|v| v.to_array().map(|n| if n == 0.0 { 0 } else { n.to_bits() }));
            key.sort_unstable();
            if seen.insert(key) { pieces.push(corners.to_vec()); }
        }
    }
    Some(())
}

pub(super) fn decode(bytes: &[u8]) -> Option<Geometry> {
    let header = bytes.strip_prefix(b"CSGPHS")?;
    match word(header, 0)? {
        0 => return (header.get(4..)? == b"BLOCK").then_some(Geometry::Box),
        8 => {}
        _ => return None,
    }
    // The compressed frame begins after the version, fidelity code and precision byte.
    let mut decoder = zstd::stream::read::Decoder::new(header.get(6..)?).ok()?;
    let mut header = [0; 60];
    decoder.read_exact(&mut header).ok()?;
    let hull_count = word(&header, 0)? as usize;
    let vertex_count = word(&header, 1)? as usize;
    let explicit_len = word(&header, 5)? as usize;
    let bits = word(&header, 6)? as usize;
    let stream_len = word(&header, 7)? as usize;
    let vertex_len = word(&header, 8)? as usize;
    if vertex_len != vertex_count.checked_mul(12)? || hull_count > vertex_count / 3 { return None; }
    let expected = explicit_len.checked_add(stream_len)?.checked_add(vertex_len)?;
    // Only actual decompressed bytes grow the allocation. A short frame cannot reserve a count from its header.
    let mut payload = Vec::new();
    decoder.take(expected as u64 + 1).read_to_end(&mut payload).ok()?;
    if payload.len() != expected { return None; }
    let (explicit, rest) = payload.split_at(explicit_len);
    let (stream, mut points) = rest.split_at(stream_len);
    let sizes = surface_sizes(stream, bits, hull_count)?;
    let mut pieces = Vec::with_capacity(sizes.len());
    for size in sizes {
        let (vertices, tail) = points.split_at_checked(size.checked_mul(12)?)?;
        pieces.push(vertices.chunks_exact(12).map(point).collect::<Option<_>>()?);
        points = tail;
    }
    if !points.is_empty() { return None; }
    explicit_pieces(explicit, &mut pieces)?;
    Some(Geometry::Pieces(pieces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_union_and_two_sided_sheet_from_the_authored_scene() {
        // Two disjoint local blocks and a two-triangle 6-by-3 sheet, saved by Studio 0.747.
        let union = base64::decode("Q1NHUEhTCAAAAAYAKLUv/WAEAHUDANQDAgAAABAAAAAYAAAACAAAAAwALsBAwAAAwL9AQAAAwD8p7lMLtxsAAAA/AAAAwD/AQIAAwL8APwA/wL+AvxegcNRGxvoGACsg2g5OXJIjcdApLwDZnLf4ub/vy34Yk9PD6Bx4lrXWCdeZwzBT").unwrap();
        assert_eq!(fidelity(&union), Some("Default"));
        assert_eq!(bounds(&union), Some((Vec3::new(-3.0, -1.5, -1.5), Vec3::new(3.0, 1.5, 1.5))));
        let Geometry::Pieces(pieces) = decode(&union).unwrap() else { panic!("union decoded as box") };
        assert_eq!(pieces.iter().map(Vec::len).collect::<Vec<_>>(), [8, 8]);
        let sheet = base64::decode("Q1NHUEhTCAAAAAIAKLUv/SC0vQEAmAB4QMDAvwAAQEA/AgwBAwIBDMAQgHByc3sQb2DgHYP307izPxQZyNcCgJWsoDK95IBhzTkBOQ==").unwrap();
        let Geometry::Pieces(triangles) = decode(&sheet).unwrap() else { panic!("sheet decoded as box") };
        assert_eq!(triangles.iter().map(Vec::len).collect::<Vec<_>>(), [3, 3]);
        assert!(triangles.iter().flatten().all(|v| v.y == 0.0));
    }

    fn stream(header: [u32; 9], explicit: &[u32], connectivity: &[u8], points: &[Vec3]) -> Vec<u8> {
        let mut payload = Vec::new();
        for value in header { payload.extend(value.to_le_bytes()); }
        payload.resize(60, 0);
        for word in explicit { payload.extend(word.to_le_bytes()); }
        payload.extend(connectivity);
        for point in points {
            for value in point.to_array() { payload.extend(value.to_le_bytes()); }
        }
        let mut result = b"CSGPHS\x08\0\0\0\x02\0".to_vec();
        result.extend(zstd::stream::encode_all(payload.as_slice(), 1).unwrap());
        result
    }

    #[test]
    fn saved_geometry_keeps_two_convex_pieces_across_a_partial_word() {
        let mut vertices = Vec::new();
        for x_center in [-3.0, 3.0] {
            for x in [-1.0, 1.0] { for y in [-1.0, 1.0] { for z in [-1.0, 1.0] {
                vertices.push(Vec3::new(x_center + x, y, z));
            } } }
        }
        let header = [2, 16, 24, 8, 12, 0, 46, 8, 192];
        let connectivity = [81, 110, 183, 40, 183, 27, 0, 0];
        let Geometry::Pieces(pieces) = decode(&stream(header, &[], &connectivity, &vertices)).unwrap() else { panic!("expected saved hulls") };
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0], vertices[..8]);
        assert_eq!(pieces[1], vertices[8..]);
        let mut wrong = header;
        wrong[0] = 1;
        assert!(decode(&stream(wrong, &[], &connectivity, &vertices)).is_none());
    }

    #[test]
    fn saved_geometry_preserves_a_flat_triangle_and_ignores_its_duplicate_winding() {
        let mut explicit = vec![2, 0, 6, 0, 1, 2, 2, 1, 0, 2, 0, 9];
        let points = [Vec3::ZERO, Vec3::X, Vec3::Z];
        explicit.extend(points.iter().flat_map(|p| p.to_array().map(f32::to_bits)));
        let header = [0, 0, 0, 0, 0, explicit.len() as u32 * 4, 0, 0, 0];
        let Geometry::Pieces(pieces) = decode(&stream(header, &explicit, &[], &[])).unwrap() else { panic!("expected a triangle") };
        assert_eq!(pieces, [points.to_vec()]);
        explicit[4] = 50;
        assert!(decode(&stream(header, &explicit, &[], &[])).is_none());
    }

    #[test]
    fn saved_geometry_distinguishes_a_box_from_missing_or_incomplete_data() {
        let boxed = b"CSGPHS\0\0\0\0BLOCK";
        assert!(matches!(decode(boxed), Some(Geometry::Box)));
        assert!(decode(&boxed[..14]).is_none());
        assert!(decode(b"").is_none());
        assert!(decode(b"CSGPHS\x08\0\0\0\x03\0").is_none());
        let enormous = [1, 4, 4, 4, 4, u32::MAX, 7, 4, 48];
        assert!(decode(&stream(enormous, &[], &[47, 0, 0, 0], &[Vec3::ZERO; 4])).is_none());
    }
}
