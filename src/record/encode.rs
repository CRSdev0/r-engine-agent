//! Engine values as a recording writes them: playback JSON (r-object's README "Playback": numbers,
//! booleans, strings and content URIs, `[x, y, z]` vectors and colours, 12-number CFrames,
//! `[min, max]` ranges, `[[t, v, envelope]...]` / `[[t, r, g, b]...]` sequences, `[xs, xo, ys, yo]`
//! UDim2s, `[scale, offset]` UDims, `[minX, minY, maxX, maxY]` Rects, enum items by value, fonts as
//! `{"family": uri, "weight": n, "style": n}`), and
//! rbx-dom variants for the scene file (by the type rbx-dom's reflection gives the property).

use glam::Affine3A;
use rbx_dom_weak::types::{self as dom, Variant, VariantType};
use rbx_reflection::DataType;

use serde_json::{Value as Json, json};

use crate::{
    Engine, InstanceId,
    value::Value,
    world::frame,
};

/// A playback number: five decimals, as the recorder this one replaced wrote them (and no negative zero).
pub fn round(value: f64) -> f64 {
    let rounded = (value * 1e5).round() / 1e5;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// [`round`]ed, as a playback value writes it.
pub fn number(value: f64) -> Json {
    spelled(round(value))
}

/// A number, or `"nan"`, `"inf"` or `"-inf"` for what JSON has none for (r-object's docs/playback.md,
/// "NaN and infinity"): `json!` makes each a `null`, which r-object refuses the whole playback for.
fn spelled(value: f64) -> Json {
    if value.is_finite() {
        json!(value)
    } else if value.is_nan() {
        json!("nan")
    } else if value > 0.0 {
        json!("inf")
    } else {
        json!("-inf")
    }
}

/// A CFrame as playback numbers: `CFrame.new(x, y, z, R00, R01, R02, ...)`'s twelve.
pub fn cframe_numbers(transform: &Affine3A) -> [f64; 12] {
    let cframe = frame::from_affine(transform);
    let (p, o) = (cframe.position, cframe.orientation);
    [
        round(p.x as f64), round(p.y as f64), round(p.z as f64),
        round(o.x.x as f64), round(o.x.y as f64), round(o.x.z as f64),
        round(o.y.x as f64), round(o.y.y as f64), round(o.y.z as f64),
        round(o.z.x as f64), round(o.z.y as f64), round(o.z.z as f64),
    ]
}

/// A CFrame as playback numbers: `CFrame.new(x, y, z, R00, R01, R02, ...)`'s twelve.
pub fn cframe_json(transform: &Affine3A) -> Json {
    Json::Array(cframe_numbers(transform).into_iter().map(spelled).collect())
}

/// A content URI naming a relative local file (`checker.png` the project holds, `./x.png`, `output/x.mesh`,
/// `file://output/x.mesh`), as the absolute `file://` URI of the file the engine read for it (`Options::local_file`: the
/// project's folder), `%` escaped as r-object's file URIs are read, a `#` fragment kept; None for anything else (an asset, an
/// absolute path or file URI, nothing). A recording names the file so: r-object reads a relative path from the folder it runs
/// in, which is not the project's.
pub fn local_uri(engine: &Engine, uri: &str) -> Option<String> {
    let text = uri.trim();
    let (path, fragment) = match text.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (text, None),
    };
    let named = if path.get(..7).is_some_and(|head| head.eq_ignore_ascii_case("file://")) { &path[7..] } else { path };
    let bytes = named.as_bytes();
    let drive = |b: &[u8]| b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if named.is_empty() || drive(bytes) || named.starts_with(['/', '\\']) || std::path::Path::new(named).is_absolute() {
        return None;
    }
    let file = engine.options.local_file(path)?;
    let mut resolved = format!("file://{}", file.display().to_string().replace('%', "%25"));
    if let Some(fragment) = fragment {
        resolved.push('#');
        resolved.push_str(fragment);
    }
    Some(resolved)
}

/// A Content or content ID `variant` naming a relative local file, made to name it by [`local_uri`].
pub fn localize(engine: &Engine, variant: &mut Variant) {
    let resolved = match &*variant {
        Variant::Content(content) => match content.value() {
            dom::ContentType::Uri(uri) => local_uri(engine, uri).map(|uri| Variant::Content(dom::Content::from_uri(uri))),
            _ => None,
        },
        Variant::ContentId(id) => local_uri(engine, id.as_str()).map(|uri| Variant::ContentId(uri.into())),
        _ => None,
    };
    if let Some(resolved) = resolved {
        *variant = resolved;
    }
}

/// `value` as a playback value; None when playback cannot set it (instances, script values).
pub fn to_json(engine: &Engine, value: &Value) -> Option<Json> {
    Some(match value {
        Value::Bool(b) => json!(b),
        Value::Number(n) => number(*n),
        Value::String(s) => json!(s.to_str_lossy()),
        Value::EnumItem(item) => json!(engine.reflection.enum_item_info(*item).value),
        Value::Vector3(v) => json!([number(v.x as f64), number(v.y as f64), number(v.z as f64)]),
        Value::Vector2(v) => json!([number(v.x as f64), number(v.y as f64)]),
        Value::Color3(c) => json!([number(c.r as f64), number(c.g as f64), number(c.b as f64)]),
        Value::UDim(u) => json!([number(u.scale as f64), u.offset]),
        Value::UDim2(u) => json!([number(u.x.scale as f64), u.x.offset, number(u.y.scale as f64), u.y.offset]),
        Value::Rect(r) => json!([number(r.min.x as f64), number(r.min.y as f64), number(r.max.x as f64), number(r.max.y as f64)]),
        Value::NumberRange(r) => json!([number(r.min as f64), number(r.max as f64)]),
        Value::NumberSequence(s) => Json::Array(s.keypoints.iter().map(|k| json!([number(k.time as f64), number(k.value as f64), number(k.envelope as f64)])).collect()),
        Value::ColorSequence(s) => {
            Json::Array(s.keypoints.iter().map(|k| json!([number(k.time as f64), number(k.color.r as f64), number(k.color.g as f64), number(k.color.b as f64)])).collect())
        }
        Value::Content(content) => match content.location() {
            Some(uri) => json!(uri.to_str_lossy()),
            None => json!(""),
        },
        // a text's FontFace: its family's URI and its weight and style by their items' values, as the scene file's
        // Font holds them (Enum.FontWeight 100..900, Enum.FontStyle Normal 0, Italic 1)
        Value::Font(font) => json!({
            "family": font.family.to_str_lossy(),
            "weight": engine.reflection.enum_item_info(font.weight).value as i64,
            "style": engine.reflection.enum_item_info(font.style).value as i64,
        }),
        Value::Dom(variant) => match &**variant {
            Variant::CFrame(cframe) => cframe_json(&frame::to_affine(cframe)),
            // (its number, what a BrickColor is: a colour names one only as the palette's nearest)
            Variant::BrickColor(brick) => json!(*brick as u16),
            _ => return None,
        },
        _ => return None,
    })
}

/// The numbers of a playback value (None for strings and booleans): two values interpolate when
/// both have the same count.
pub fn numbers(value: &Json) -> Option<Vec<f64>> {
    fn flatten(value: &Json, out: &mut Vec<f64>) -> bool {
        match value {
            Json::Number(n) => {
                out.push(n.as_f64().unwrap_or_default());
                true
            }
            Json::Array(items) => items.iter().all(|item| flatten(item, out)),
            _ => false,
        }
    }
    let mut out = Vec::new();
    flatten(value, &mut out).then_some(out)
}

/// rbx-dom's descriptor of `class.property` (walking up the superclasses).
pub fn dom_property(class_name: &str, property: &str) -> Option<&'static rbx_reflection::PropertyDescriptor<'static>> {
    let database = rbx_reflection_database::get().ok()?;
    let mut current = database.classes.get(class_name);
    while let Some(class) = current {
        if let Some(descriptor) = class.properties.get(property) {
            return Some(descriptor);
        }
        current = class.superclass.and_then(|name| database.classes.get(name));
    }
    None
}

/// `value` as the variant rbx-dom stores `data_type` in; `refs` maps recorded instances to their
/// copies (other instance references become none).
pub fn to_variant(engine: &Engine, value: &Value, data_type: &DataType, refs: &dyn Fn(InstanceId) -> Option<dom::Ref>) -> Option<Variant> {
    let DataType::Value(kind) = data_type else {
        // an enum property
        return match value {
            Value::EnumItem(item) => Some(Variant::Enum(dom::Enum::from_u32(engine.reflection.enum_item_info(*item).value as u32))),
            Value::Number(n) => Some(Variant::Enum(dom::Enum::from_u32(*n as u32))),
            _ => None,
        };
    };
    Some(match (kind, value) {
        (VariantType::Bool, Value::Bool(b)) => Variant::Bool(*b),
        (VariantType::Float32, Value::Number(n)) => Variant::Float32(*n as f32),
        (VariantType::Float64, Value::Number(n)) => Variant::Float64(*n),
        (VariantType::Int32, Value::Number(n)) => Variant::Int32(*n as i32),
        (VariantType::Int64, Value::Number(n)) => Variant::Int64(*n as i64),
        (VariantType::String, Value::String(s)) => Variant::String(s.to_str_lossy().into_owned()),
        (VariantType::BinaryString, Value::String(s)) => Variant::BinaryString(s.as_bytes().to_vec().into()),
        (VariantType::MaterialColors, Value::String(s)) => Variant::MaterialColors(dom::MaterialColors::decode(s.as_bytes()).ok()?),
        (VariantType::ContentId, Value::String(s)) => Variant::ContentId(s.to_str_lossy().as_ref().into()),
        (VariantType::ContentId, Value::Content(c)) => Variant::ContentId(c.uri().map(|u| u.to_str_lossy().into_owned()).unwrap_or_default().into()),
        (VariantType::Content, Value::Content(c)) => Variant::Content(match c.location() {
            Some(uri) if !uri.is_empty() => dom::Content::from_uri(uri.to_str_lossy().into_owned()),
            _ => dom::Content::none(),
        }),
        (VariantType::Content, Value::String(s)) => Variant::Content(if s.is_empty() { dom::Content::none() } else { dom::Content::from_uri(s.to_str_lossy().into_owned()) }),
        (VariantType::Vector3, Value::Vector3(v)) => Variant::Vector3(*v),
        (VariantType::Vector2, Value::Vector2(v)) => Variant::Vector2(*v),
        (VariantType::Color3, Value::Color3(c)) => Variant::Color3(*c),
        (VariantType::Color3uint8, Value::Color3(c)) => Variant::Color3uint8(dom::Color3uint8::new(
            (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        )),
        (VariantType::UDim, Value::UDim(u)) => Variant::UDim(*u),
        (VariantType::UDim2, Value::UDim2(u)) => Variant::UDim2(*u),
        (VariantType::Rect, Value::Rect(r)) => Variant::Rect(*r),
        (VariantType::NumberRange, Value::NumberRange(r)) => Variant::NumberRange(*r),
        (VariantType::NumberSequence, Value::NumberSequence(s)) => Variant::NumberSequence((**s).clone()),
        (VariantType::ColorSequence, Value::ColorSequence(s)) => Variant::ColorSequence((**s).clone()),
        (VariantType::Ref, Value::Instance(id)) => Variant::Ref(refs(*id).unwrap_or_else(dom::Ref::none)),
        (VariantType::Ref, Value::Nil) => Variant::Ref(dom::Ref::none()),
        (VariantType::Font, Value::Font(font)) => {
            let weight = engine.reflection.enum_item_info(font.weight).value;
            let style = engine.reflection.enum_item_info(font.style).value;
            Variant::Font(dom::Font {
                family: font.family.to_str_lossy().into_owned(),
                weight: dom::FontWeight::from_u16(weight as u16).unwrap_or_default(),
                style: dom::FontStyle::from_u8(style as u8).unwrap_or_default(),
                cached_face_id: None,
            })
        }
        (VariantType::CFrame, Value::Dom(v)) | (VariantType::OptionalCFrame, Value::Dom(v)) => match (&**v, kind) {
            (Variant::CFrame(c), VariantType::OptionalCFrame) => Variant::OptionalCFrame(Some(*c)),
            (Variant::OptionalCFrame(c), VariantType::OptionalCFrame) => Variant::OptionalCFrame(*c),
            (Variant::CFrame(c), _) => Variant::CFrame(*c),
            _ => return None,
        },
        (_, Value::Dom(v)) if v.ty() == *kind => (**v).clone(),
        _ => return None,
    })
}

/// `value` as a variant of its own type, for a property rbx-dom's database does not know (numbers
/// by the engine type the dump gives them).
pub fn untyped_variant(engine: &Engine, value: &Value, engine_type: crate::reflection::EngineType) -> Option<Variant> {
    use crate::reflection::EngineType;
    Some(match value {
        Value::Bool(b) => Variant::Bool(*b),
        Value::Number(n) => match engine_type {
            EngineType::Integer | EngineType::Int64 => Variant::Int32(*n as i32),
            EngineType::Float => Variant::Float32(*n as f32),
            _ => Variant::Float64(*n),
        },
        Value::String(s) if engine_type == EngineType::ContentId => Variant::ContentId(s.to_str_lossy().as_ref().into()),
        // (bytes that are no text are written as they are)
        Value::String(s) if std::str::from_utf8(s.as_bytes()).is_err() => Variant::BinaryString(s.as_bytes().to_vec().into()),
        Value::String(s) => Variant::String(s.to_str_lossy().into_owned()),
        Value::EnumItem(item) => Variant::Enum(dom::Enum::from_u32(engine.reflection.enum_item_info(*item).value as u32)),
        Value::UDim(u) => Variant::UDim(*u),
        Value::UDim2(u) => Variant::UDim2(*u),
        Value::Vector2(v) => Variant::Vector2(*v),
        Value::Vector3(v) => Variant::Vector3(*v),
        Value::Color3(c) => Variant::Color3(*c),
        Value::Rect(r) => Variant::Rect(*r),
        Value::NumberRange(r) => Variant::NumberRange(*r),
        Value::NumberSequence(s) => Variant::NumberSequence((**s).clone()),
        Value::ColorSequence(s) => Variant::ColorSequence((**s).clone()),
        Value::Content(c) => Variant::Content(match c.location() {
            Some(uri) if !uri.is_empty() => dom::Content::from_uri(uri.to_str_lossy().into_owned()),
            _ => dom::Content::none(),
        }),
        Value::Dom(v) => (**v).clone(),
        _ => return None,
    })
}

/// `uri` (from a Content property's string sibling) as the variant rbx-dom stores `data_type` in,
/// without allocating an intermediate `Rc<ContentValue>`.
pub fn content_uri_to_variant(uri: &crate::value::Str, data_type: &DataType) -> Option<Variant> {
    let DataType::Value(kind) = data_type else { return None };
    match kind {
        VariantType::ContentId => Some(Variant::ContentId(
            if uri.is_empty() { String::new() } else { uri.to_str_lossy().into_owned() }.into(),
        )),
        VariantType::Content => Some(content_uri_untyped(uri)),
        _ => None,
    }
}

/// `uri` (from a Content property's string sibling) as an untyped `Variant::Content`.
pub fn content_uri_untyped(uri: &crate::value::Str) -> Variant {
    Variant::Content(if uri.is_empty() {
        dom::Content::none()
    } else {
        dom::Content::from_uri(uri.to_str_lossy().into_owned())
    })
}

/// The canonical, serialized properties of a class as rbx-dom lists them: (name, type).
pub fn serialized_properties(class_name: &str) -> Vec<(&'static str, &'static DataType<'static>)> {
    let Ok(database) = rbx_reflection_database::get() else { return Vec::new() };
    let mut result = Vec::new();
    let mut current = database.classes.get(class_name);
    while let Some(class) = current {
        for (name, descriptor) in &class.properties {
            let serializes = matches!(
                &descriptor.kind,
                rbx_reflection::PropertyKind::Canonical { serialization: rbx_reflection::PropertySerialization::Serializes | rbx_reflection::PropertySerialization::SerializesAs(_) }
            );
            if serializes && !result.iter().any(|(n, _): &(&'static str, _)| n == name) {
                result.push((*name, &descriptor.data_type));
            }
        }
        current = class.superclass.and_then(|name| database.classes.get(name));
    }
    result
}
