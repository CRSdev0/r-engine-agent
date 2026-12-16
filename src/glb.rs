//! Bounds and counts of a local glTF 2.0 binary (`.glb`) file, for harnesses that size or validate a `MeshPart`'s
//! geometry without another tool: `Context.GlbBounds(path)` returns `{min, max, size, center, vertices, triangles,
//! meshes, primitives}` as `Vector3`s and counts. The bounds are the world-space box of every triangle-list primitive's
//! `POSITION` vertices with each node's matrix or translation/rotation/scale applied, and `vertices` / `triangles` count
//! the file's mesh data (each primitive once, not each node instance).
//!
//! Only the GLB container with its embedded BIN chunk is read (glTF JSON chunk, version 2), `POSITION` accessors stored
//! as float VEC3, and primitive mode TRIANGLES (or omitted); an unsupported accessor (sparse, quantized, another
//! buffer) or malformed container is an error naming what was found.

use glam::{Affine3A, Quat, Vec3, Vec3A};
use serde_json::Value as Json;

/// The bounds and geometry counts of a GLB file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbInfo {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub vertices: usize,
    pub triangles: usize,
    pub meshes: usize,
    pub primitives: usize,
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn as_usize(value: &Json) -> Option<usize> {
    value.as_u64().and_then(|number| usize::try_from(number).ok())
}

fn as_index(value: &Json, what: &str) -> Result<usize, String> {
    as_usize(value).ok_or_else(|| format!("{what}: a non-negative integer expected"))
}

fn array_index<'a>(doc: &'a Json, list: &str, index: usize, what: &str) -> Result<&'a Json, String> {
    doc.get(list)
        .and_then(Json::as_array)
        .and_then(|items| items.get(index))
        .ok_or_else(|| format!("{what}: {list}[{index}] is missing"))
}

struct Positions {
    count: usize,
    offset: usize,
    stride: usize,
}

fn position_layout(doc: &Json, bin: &[u8], primitive: &Json) -> Result<Positions, String> {
    let accessor_index = primitive
        .get("attributes")
        .and_then(|attributes| attributes.get("POSITION"))
        .ok_or("a primitive has no POSITION attribute")?;
    let accessor_index = as_index(accessor_index, "POSITION")?;
    let accessor = array_index(doc, "accessors", accessor_index, "POSITION")?;
    if accessor.get("sparse").is_some() {
        return Err("sparse POSITION accessors are not supported".into());
    }
    let component = accessor.get("componentType").and_then(as_usize).ok_or("POSITION accessor has no componentType")?;
    if component != 5126 {
        return Err(format!("POSITION componentType {component} is not FLOAT (5126)"));
    }
    if accessor.get("type").and_then(Json::as_str) != Some("VEC3") {
        return Err("POSITION accessor type is not VEC3".into());
    }
    let count = accessor.get("count").and_then(as_usize).ok_or("POSITION accessor has no count")?;
    if count == 0 {
        return Ok(Positions { count: 0, offset: 0, stride: 12 });
    }
    let view_index = accessor.get("bufferView").and_then(as_usize).ok_or("POSITION accessor has no bufferView")?;
    let view = array_index(doc, "bufferViews", view_index, "POSITION bufferView")?;
    let buffer = view.get("buffer").and_then(as_usize).ok_or("POSITION bufferView has no buffer")?;
    if buffer != 0 {
        return Err(format!("POSITION bufferView uses buffer {buffer}; only the embedded GLB BIN buffer (0) is supported"));
    }
    let view_offset = view.get("byteOffset").and_then(as_usize).unwrap_or(0);
    let accessor_offset = accessor.get("byteOffset").and_then(as_usize).unwrap_or(0);
    let stride = view.get("byteStride").and_then(as_usize).unwrap_or(12);
    if stride < 12 {
        return Err(format!("POSITION byteStride {stride} is smaller than a VEC3 float"));
    }
    let offset = view_offset
        .checked_add(accessor_offset)
        .ok_or("POSITION offset overflows")?;
    let needed = offset
        .checked_add(stride.checked_mul(count - 1).ok_or("POSITION size overflows")?)
        .and_then(|last| last.checked_add(12))
        .ok_or("POSITION size overflows")?;
    if needed > bin.len() {
        return Err(format!("POSITION data ends at byte {needed}, beyond the {} byte BIN chunk", bin.len()));
    }
    Ok(Positions { count, offset, stride })
}

fn position_at(bin: &[u8], layout: &Positions, index: usize) -> Option<[f32; 3]> {
    let at = layout.offset + index * layout.stride;
    let bytes = bin.get(at..at + 12)?;
    Some([
        f32::from_le_bytes(bytes[0..4].try_into().ok()?),
        f32::from_le_bytes(bytes[4..8].try_into().ok()?),
        f32::from_le_bytes(bytes[8..12].try_into().ok()?),
    ])
}

fn triangle_count(doc: &Json, primitive: &Json, vertices: usize) -> Result<usize, String> {
    let mode = primitive.get("mode").and_then(as_usize).unwrap_or(4);
    if mode != 4 {
        return Ok(0);
    }
    match primitive.get("indices") {
        Some(index) => {
            let accessor = array_index(doc, "accessors", as_index(index, "indices")?, "indices")?;
            let count = accessor.get("count").and_then(as_usize).ok_or("indices accessor has no count")?;
            Ok(count / 3)
        }
        None => Ok(vertices / 3),
    }
}

fn node_frame(node: &Json) -> Result<Affine3A, String> {
    if let Some(matrix) = node.get("matrix") {
        let values: Vec<f64> = matrix
            .as_array()
            .ok_or("node matrix is not an array")?
            .iter()
            .map(|value| value.as_f64().ok_or("node matrix entry is not a number"))
            .collect::<Result<_, _>>()?;
        if values.len() != 16 {
            return Err(format!("node matrix has {} entries, not 16", values.len()));
        }
        let mut c = [0.0f32; 16];
        for (to, from) in c.iter_mut().zip(values) {
            *to = from as f32;
        }
        return Ok(Affine3A::from_cols(
            Vec3A::new(c[0], c[1], c[2]),
            Vec3A::new(c[4], c[5], c[6]),
            Vec3A::new(c[8], c[9], c[10]),
            Vec3A::new(c[12], c[13], c[14]),
        ));
    }
    let vector = |key: &str, default: [f32; 3]| -> Result<[f32; 3], String> {
        match node.get(key) {
            None => Ok(default),
            Some(value) => {
                let items = value.as_array().ok_or_else(|| format!("node {key} is not an array"))?;
                if items.len() != 3 {
                    return Err(format!("node {key} has {} entries, not 3", items.len()));
                }
                let mut result = [0.0f32; 3];
                for (out, item) in result.iter_mut().zip(items) {
                    *out = item.as_f64().ok_or_else(|| format!("node {key} entry is not a number"))? as f32;
                }
                Ok(result)
            }
        }
    };
    let translation = Vec3::from_array(vector("translation", [0.0, 0.0, 0.0])?);
    let scale = Vec3::from_array(vector("scale", [1.0, 1.0, 1.0])?);
    let rotation = match node.get("rotation") {
        None => Quat::IDENTITY,
        Some(value) => {
            let items = value.as_array().ok_or("node rotation is not an array")?;
            if items.len() != 4 {
                return Err(format!("node rotation has {} entries, not 4", items.len()));
            }
            let values: Vec<f32> = items
                .iter()
                .map(|item| item.as_f64().map(|n| n as f32).ok_or_else(|| "node rotation entry is not a number".to_string()))
                .collect::<Result<_, String>>()?;
            Quat::from_xyzw(values[0], values[1], values[2], values[3]).normalize()
        }
    };
    Ok(Affine3A::from_scale_rotation_translation(scale, rotation, translation))
}

fn visit_node(doc: &Json, bin: &[u8], index: usize, parent: Affine3A, depth: usize, bounds: &mut Option<([f32; 3], [f32; 3])>, meshes_seen: &mut bool) -> Result<(), String> {
    if depth > 10_000 {
        return Err("node hierarchy is too deep".into());
    }
    let node = array_index(doc, "nodes", index, "scene")?;
    let world = parent * node_frame(node)?;
    if let Some(mesh) = node.get("mesh").and_then(as_usize) {
        let mesh_value = array_index(doc, "meshes", mesh, "node mesh")?;
        let primitives = mesh_value
            .get("primitives")
            .and_then(Json::as_array)
            .ok_or_else(|| format!("mesh {mesh} has no primitives"))?;
        for primitive in primitives {
            let layout = position_layout(doc, bin, primitive)?;
            for vertex in 0..layout.count {
                let Some(position) = position_at(bin, &layout, vertex) else { continue };
                if !position.iter().all(|value| value.is_finite()) {
                    return Err("POSITION contains a non-finite number".into());
                }
                let point = world.transform_point3(Vec3::from_array(position));
                let point = [point.x, point.y, point.z];
                match bounds {
                    Some((min, max)) => {
                        for axis in 0..3 {
                            min[axis] = min[axis].min(point[axis]);
                            max[axis] = max[axis].max(point[axis]);
                        }
                    }
                    None => *bounds = Some((point, point)),
                }
                *meshes_seen = true;
            }
        }
    }
    if let Some(children) = node.get("children").and_then(Json::as_array) {
        for child in children {
            visit_node(doc, bin, as_index(child, "node child")?, world, depth + 1, bounds, meshes_seen)?;
        }
    }
    Ok(())
}

/// Read a `.glb` file's bounds and counts.
pub fn read(bytes: &[u8]) -> Result<GlbInfo, String> {
    if bytes.len() < 12 || bytes.get(0..4) != Some(b"glTF") {
        return Err("not a GLB file (missing glTF magic)".into());
    }
    let version = read_u32(bytes, 4).ok_or("truncated GLB header")?;
    if version != 2 {
        return Err(format!("GLB version {version} is not 2"));
    }
    let declared = read_u32(bytes, 8).ok_or("truncated GLB header")? as usize;
    if declared > bytes.len() {
        return Err(format!("GLB declares {declared} bytes, but the file has {}", bytes.len()));
    }
    let mut at = 12usize;
    let mut json: Option<Json> = None;
    let mut bin: Option<&[u8]> = None;
    while at + 8 <= declared {
        let length = read_u32(bytes, at).ok_or("truncated GLB chunk")? as usize;
        let kind = read_u32(bytes, at + 4).ok_or("truncated GLB chunk")?;
        let data_at = at + 8;
        let data_end = data_at.checked_add(length).ok_or("GLB chunk overflows")?;
        if data_end > declared {
            return Err("GLB chunk ends past the declared file length".into());
        }
        let data = &bytes[data_at..data_end];
        match kind {
            0x4E4F534A => {
                let trimmed = data.strip_suffix(&[0][..]).unwrap_or(data);
                let text = std::str::from_utf8(trimmed).or_else(|_| std::str::from_utf8(data.trim_ascii_end())).map_err(|_| "GLB JSON chunk is not UTF-8".to_string())?;
                json = Some(serde_json::from_str(text.trim_end_matches('\0')).map_err(|error| format!("GLB JSON chunk: {error}"))?);
            }
            0x004E4942 => bin = Some(data),
            _ => {}
        }
        at = data_end;
    }
    let doc = json.ok_or("GLB has no JSON chunk")?;
    let bin = bin.unwrap_or(&[]);
    let meshes = doc.get("meshes").and_then(Json::as_array).map(Vec::len).unwrap_or(0);
    if meshes == 0 {
        return Err("GLB has no meshes".into());
    }
    let mut vertices = 0usize;
    let mut triangles = 0usize;
    let mut primitives = 0usize;
    for (mesh_index, mesh) in doc.get("meshes").and_then(Json::as_array).unwrap().iter().enumerate() {
        let list = mesh
            .get("primitives")
            .and_then(Json::as_array)
            .ok_or_else(|| format!("mesh {mesh_index} has no primitives"))?;
        for primitive in list {
            let layout = position_layout(&doc, bin, primitive)?;
            vertices += layout.count;
            triangles += triangle_count(&doc, primitive, layout.count)?;
            primitives += 1;
        }
    }
    let mut bounds: Option<([f32; 3], [f32; 3])> = None;
    let mut seen = false;
    let roots: Vec<usize> = match doc.get("scenes").and_then(Json::as_array) {
        Some(scenes) if !scenes.is_empty() => {
            let scene_index = doc.get("scene").and_then(as_usize).unwrap_or(0);
            scenes
                .get(scene_index)
                .and_then(|scene| scene.get("nodes"))
                .and_then(Json::as_array)
                .map(|nodes| nodes.iter().filter_map(|node| as_usize(node)).collect())
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    for root in roots {
        visit_node(&doc, bin, root, Affine3A::IDENTITY, 0, &mut bounds, &mut seen)?;
    }
    if !seen {
        // no scene nodes reference a mesh: bounds in each mesh's own frame
        for mesh_index in 0..meshes {
            let mesh = &doc["meshes"][mesh_index];
            for primitive in mesh.get("primitives").and_then(Json::as_array).unwrap() {
                let layout = position_layout(&doc, bin, primitive)?;
                for vertex in 0..layout.count {
                    let Some(position) = position_at(bin, &layout, vertex) else { continue };
                    let point = position;
                    match &mut bounds {
                        Some((min, max)) => {
                            for axis in 0..3 {
                                min[axis] = min[axis].min(point[axis]);
                                max[axis] = max[axis].max(point[axis]);
                            }
                        }
                        None => bounds = Some((point, point)),
                    }
                }
            }
        }
    }
    let (min, max) = bounds.ok_or("GLB has no POSITION vertices")?;
    Ok(GlbInfo { min, max, vertices, triangles, meshes, primitives })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-triangle GLB with POSITION (0,0,0), (2,0,0), (0,4,1) and the given node JSON.
    fn triangle_glb(node: &str) -> Vec<u8> {
        triangle_glb_component(node, 5126)
    }

    fn triangle_glb_component(node: &str, component_type: u32) -> Vec<u8> {
        let positions: [f32; 9] = [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 4.0, 1.0];
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{node}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],"accessors":[{{"bufferView":0,"componentType":{component_type},"count":3,"type":"VEC3","min":[0,0,0],"max":[2,4,1]}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}}],"buffers":[{{"byteLength":36}}]}}"#
        );
        let mut json_bytes = json.into_bytes();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin = Vec::new();
        for value in positions {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    #[test]
    fn reads_bounds_and_counts_with_node_transform() {
        let info = read(&triangle_glb(r#"{"mesh":0,"translation":[10,0,0],"scale":[2,1,1]}"#)).unwrap();
        assert_eq!(info.min, [10.0, 0.0, 0.0]);
        assert_eq!(info.max, [14.0, 4.0, 1.0]);
        assert_eq!((info.vertices, info.triangles, info.meshes, info.primitives), (3, 1, 1, 1));
    }

    #[test]
    fn reads_untransformed_bounds_at_identity() {
        let info = read(&triangle_glb(r#"{"mesh":0}"#)).unwrap();
        assert_eq!(info.min, [0.0, 0.0, 0.0]);
        assert_eq!(info.max, [2.0, 4.0, 1.0]);
    }

    #[test]
    fn rejects_malformed_and_unsupported_files() {
        assert!(read(b"not glb").unwrap_err().contains("GLB"));
        let mut bad = triangle_glb(r#"{"mesh":0}"#);
        bad[0] = b'x';
        assert!(read(&bad).unwrap_err().contains("GLB"));
        let quantized = triangle_glb_component(r#"{"mesh":0}"#, 5123);
        assert!(read(&quantized).unwrap_err().contains("componentType"));
    }
}
