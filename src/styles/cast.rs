//! Which properties a style styles on each class, and how a rule's value becomes a property's styled value.
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2; tools/parity/probes/style_values.luau,
//! style_properties.luau, style_clamps.luau, style_tokens.luau, twice on each side; the lists are the client's own
//! ReflectionService:GetStyledPropertyNames, data/styled-properties.txt):
//!
//! - A class styles the properties its list names (a class not listed, its nearest listed superclass's); any other name a rule
//!   sets is ignored for it. BackgroundColor, Transparency, TextColor and Font style their current properties (BackgroundColor3,
//!   BackgroundTransparency, TextColor3, FontFace); BorderColor, FontSize and TextWrap style nothing.
//! - A value is cast to the property's type at the pass: a number's text is a number (`" 0.5 "`, `"0x10"`), a bool 0 or 1; a number
//!   is a bool (0 false), `"true"` and `"false"` are; a number (`%.20g`), a bool, a Color3 (`1, 0, 0`) or an EnumItem (its name) is
//!   text; a BrickColor is a Color3; an int rounds half away from zero and is its least value past its range or for not-a-number;
//!   an enum takes an item of its own enum only. A float is a float32. Then the property's limits apply as for a write
//!   (reflection.rs Limits), but TextSize keeps any number. What does not cast names its reason (`Unable to cast string to
//!   Color3`, `Variant cast failed`).

use rustc_hash::FxHashMap;

use crate::{
    ClassId, Engine, NameId, Reflection,
    reflection::{EngineType, Limits, PropertyInfo, ScriptType},
    value::{ContentValue, Str, Value},
};
use rbx_dom_weak::types::{self as dom, Variant};
use std::rc::Rc;

/// The client's lists of styled properties (tools/styles/styled-properties.mjs)
const LISTS: &str = include_str!("../../data/styled-properties.txt");

/// Properties a class's list names that no style reaches: GetStyled keeps reading the own value (measured,
/// tools/parity/probes/style_properties.luau, while ScrollingFrame's ClipsDescendants and UIListLayout's FillDirection, whose
/// defaults differ from their base classes' too, take styles)
const UNSTYLED: [(&str, &str); 3] = [("ScrollingFrame", "SelectionGroup"), ("CanvasGroup", "ClipsDescendants"), ("UITableLayout", "FillDirection")];

/// The legacy names a style styles through their current property
const LEGACY: [(&str, &str); 4] = [("BackgroundColor", "BackgroundColor3"), ("Transparency", "BackgroundTransparency"), ("TextColor", "TextColor3"), ("Font", "FontFace")];

/// The styled properties of every class, by class id
pub(crate) struct Styled {
    /// Each class's list (an index into `lists`), its nearest listed superclass's for one not listed
    by_class: Vec<Option<u16>>,
    lists: Vec<Box<[NameId]>>,
    /// (legacy name, current name)
    legacy: Vec<(NameId, NameId)>,
}

/// Where a rule's value for a name goes on an instance of a class
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The property it styles (the current one for a legacy name)
    pub name: NameId,
    /// The legacy name it was given as, if one
    pub legacy: Option<NameId>,
}

impl Styled {
    pub fn load(reflection: &Reflection) -> Self {
        let mut listed: FxHashMap<ClassId, u16> = FxHashMap::default();
        let mut lists: Vec<Box<[NameId]>> = Vec::new();
        for line in LISTS.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let Some((class_name, names)) = line.split_once(' ') else { continue };
            let Some(class) = reflection.class_id(class_name) else { continue };
            let mut ids: Vec<NameId> = names
                .split(',')
                .filter(|name| !UNSTYLED.contains(&(class_name, name)))
                .filter_map(|name| reflection.name_id(name))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            listed.insert(class, lists.len() as u16);
            lists.push(ids.into_boxed_slice());
        }
        let by_class = (0..reflection.classes.len())
            .map(|index| {
                let mut at = Some(index as ClassId);
                while let Some(class) = at {
                    if let Some(&list) = listed.get(&class) {
                        return Some(list);
                    }
                    at = reflection.class(class).superclass;
                }
                None
            })
            .collect();
        let legacy = LEGACY.iter().filter_map(|(old, new)| Some((reflection.name_id(old)?, reflection.name_id(new)?))).collect();
        Styled { by_class, lists, legacy }
    }

    /// The properties `class` styles (sorted by id)
    pub fn of(&self, class: ClassId) -> &[NameId] {
        match self.by_class.get(class as usize).copied().flatten() {
            Some(list) => &self.lists[list as usize],
            None => &[],
        }
    }

    /// Whether `class` styles anything
    #[inline]
    pub fn any(&self, class: ClassId) -> bool {
        !self.of(class).is_empty()
    }

    /// Whether `name` is one of the 4 legacy styled names (BackgroundColor, Transparency, TextColor, Font)
    #[inline]
    pub fn is_legacy(&self, name: NameId) -> bool {
        self.legacy.iter().any(|&(legacy, _)| legacy == name)
    }

    /// Where a value named `name` goes on an instance of `class`, None where it styles nothing
    pub fn target(&self, reflection: &Reflection, class: ClassId, name: NameId) -> Option<Target> {
        let list = self.of(class);
        if list.binary_search(&name).is_ok() {
            return Some(Target { name, legacy: None });
        }
        let &(_, current) = self.legacy.iter().find(|(legacy, _)| *legacy == name)?;
        (list.binary_search(&current).is_ok() && reflection.class_property(class, name).is_some()).then_some(Target { name: current, legacy: Some(name) })
    }
}

/// The type a cast's reason names a value by
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Nil => "nil",
        Value::Bool(_) => "bool",
        Value::Number(_) => "double",
        Value::String(_) => "string",
        Value::EnumItem(_) => "token",
        Value::Instance(_) | Value::NoInstance => "Object",
        Value::UDim(_) => "UDim",
        Value::UDim2(_) => "UDim2",
        Value::Vector2(_) => "Vector2",
        Value::Vector3(_) => "Vector3",
        Value::Color3(_) => "Color3",
        Value::Rect(_) => "Rect",
        Value::NumberRange(_) => "NumberRange",
        Value::NumberSequence(_) => "NumberSequence",
        Value::ColorSequence(_) => "ColorSequence",
        Value::Font(_) => "Font",
        Value::Content(_) => "Content",
        Value::Dom(variant) => match **variant {
            Variant::BrickColor(_) => "BrickColor",
            Variant::CFrame(_) => "CFrame",
            _ => "Variant",
        },
        Value::Lua(_) => "Variant",
    }
}

fn failed(from: &Value, to: &str) -> String {
    format!("Unable to cast {} to {to}", type_name(from))
}

/// A number's text as a number: spaces around it, a `0x` hex form, an exponent; None for text that is no number (`inf` and `nan` too)
fn text_number(text: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(text).ok()?.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'));
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let number = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()? as f64
    } else {
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')) {
            return None;
        }
        digits.parse::<f64>().ok()?
    };
    Some(if negative { -number } else { number })
}

/// An int property's styled number: rounded half away from zero, the least int32 past the range or for not-a-number
fn int32_rounded(number: f64) -> f64 {
    let rounded = number.round() + 0.0;
    if rounded >= i32::MIN as f64 && rounded <= i32::MAX as f64 { rounded } else { i32::MIN as f64 }
}

/// A styled number as the property keeps it, None where its limits refuse it (AspectRatio)
fn number_value(info: &PropertyInfo, number: f64) -> Option<f64> {
    let number = match info.engine_type {
        EngineType::Integer => int32_rounded(number),
        EngineType::Int64 => {
            let rounded = number.round() + 0.0;
            if rounded.is_finite() && rounded.abs() < 9.223372036854775808e18 { rounded } else { 0.0 }
        }
        EngineType::Float => number as f32 as f64,
        _ => number,
    };
    if info.limits == Limits::Positive && !(number > 0.0) {
        return None;
    }
    Some(info.limits.keep(number))
}

/// The outcome of a cast: the value, a reason it failed (warned), or a value the property refuses without a word
pub(crate) enum Cast {
    Value(Value),
    Failed(String),
    Refused,
}

/// A rule's value cast to property `info`'s type
pub(crate) fn cast(engine: &Engine, info: &PropertyInfo, value: &Value) -> Cast {
    let reflection = &engine.reflection;
    match info.script_type {
        ScriptType::Number => {
            let number = match value {
                Value::Number(number) => *number,
                Value::Bool(on) => *on as u8 as f64,
                Value::String(text) => match text_number(text.as_bytes()) {
                    Some(number) => number,
                    None => return Cast::Failed(failed(value, &info.engine_type_name)),
                },
                _ => return Cast::Failed(failed(value, &info.engine_type_name)),
            };
            match number_value(info, number) {
                Some(number) => Cast::Value(Value::Number(number)),
                None => Cast::Refused,
            }
        }
        ScriptType::Boolean => match value {
            Value::Bool(on) => Cast::Value(Value::Bool(*on)),
            Value::Number(number) => Cast::Value(Value::Bool(*number != 0.0)),
            Value::String(text) if text.as_bytes() == b"true" => Cast::Value(Value::Bool(true)),
            Value::String(text) if text.as_bytes() == b"false" => Cast::Value(Value::Bool(false)),
            _ => Cast::Failed(failed(value, "bool")),
        },
        ScriptType::String => {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => Str::from(crate::lua::convert::cast_number_text(*number)),
                Value::Bool(on) => Str::from(if *on { "true" } else { "false" }),
                Value::Color3(color) => {
                    let g = |channel: f32| lune_roblox::datatypes::types::format_g(channel as f64, 6);
                    Str::from(format!("{}, {}, {}", g(color.r), g(color.g), g(color.b)))
                }
                Value::EnumItem(item) => Str::from(&*reflection.enum_item_info(*item).name),
                _ => return Cast::Failed(failed(value, "string")),
            };
            Cast::Value(Value::String(text))
        }
        ScriptType::EnumItem => match value {
            Value::EnumItem(item) if Some(reflection.enum_item_info(*item).enum_type) == info.enum_type => Cast::Value(Value::EnumItem(*item)),
            _ => Cast::Failed("Variant cast failed".into()),
        },
        ScriptType::Color3 => match value {
            Value::Color3(color) => Cast::Value(Value::Color3(*color)),
            Value::Dom(variant) => match &**variant {
                Variant::BrickColor(brick) => Cast::Value(Value::Color3(brick_color3(*brick))),
                _ => Cast::Failed(failed(value, "Color3")),
            },
            _ => Cast::Failed(failed(value, "Color3")),
        },
        ScriptType::BrickColor => match value {
            Value::Dom(variant) if matches!(**variant, Variant::BrickColor(_)) => Cast::Value(value.clone()),
            _ => Cast::Failed(failed(value, "BrickColor")),
        },
        ScriptType::Vector2 => match value {
            Value::Vector2(vector) => Cast::Value(Value::Vector2(crate::lua::convert::vector2_for(info, *vector))),
            _ => Cast::Failed(failed(value, "Vector2")),
        },
        ScriptType::Content => match value {
            Value::Content(_) => Cast::Value(value.clone()),
            Value::String(uri) if uri.is_empty() => Cast::Value(Value::Content(Rc::new(ContentValue::None))),
            Value::String(uri) => Cast::Value(Value::Content(Rc::new(ContentValue::Uri(uri.clone())))),
            _ => Cast::Failed(failed(value, "Content")),
        },
        ScriptType::Instance => Cast::Failed(failed(value, "Object")),
        ScriptType::Any | ScriptType::Other => Cast::Value(value.clone()),
        kind => {
            let same = matches!(
                (kind, value),
                (ScriptType::UDim2, Value::UDim2(_))
                    | (ScriptType::UDim, Value::UDim(_))
                    | (ScriptType::Vector3, Value::Vector3(_))
                    | (ScriptType::Rect, Value::Rect(_))
                    | (ScriptType::NumberRange, Value::NumberRange(_))
                    | (ScriptType::NumberSequence, Value::NumberSequence(_))
                    | (ScriptType::ColorSequence, Value::ColorSequence(_))
                    | (ScriptType::Font, Value::Font(_))
            ) || matches!((kind, value), (ScriptType::CFrame, Value::Dom(variant)) if matches!(**variant, Variant::CFrame(_)));
            if same { Cast::Value(value.clone()) } else { Cast::Failed(failed(value, info.cast_type())) }
        }
    }
}

/// A legacy name's value as its current property takes it: BackgroundColor's and TextColor's BrickColor (or Color3) a Color3,
/// Transparency's number as BackgroundTransparency's, Font's EnumItem the face it names
pub(crate) fn cast_legacy(engine: &Engine, legacy: &PropertyInfo, current: &PropertyInfo, value: &Value) -> Cast {
    match legacy.script_type {
        ScriptType::BrickColor => match value {
            Value::Color3(_) | Value::Dom(_) => cast(engine, current, value),
            _ => Cast::Failed(failed(value, "BrickColor")),
        },
        ScriptType::EnumItem => match value {
            Value::EnumItem(item) if Some(engine.reflection.enum_item_info(*item).enum_type) == legacy.enum_type => {
                Cast::Value(Value::Font(Rc::new(crate::lua::types::font_from_enum(engine, *item))))
            }
            _ => Cast::Failed("Variant cast failed".into()),
        },
        _ => cast(engine, current, value),
    }
}

fn brick_color3(brick: dom::BrickColor) -> dom::Color3 {
    let c = brick.to_color3uint8();
    dom::Color3::new(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0)
}

/// A token: a value whose text, spaces, tabs and newlines around it dropped, is `$Name` with Name an identifier (ASCII letters,
/// digits, `-` and `_`); its name
pub(crate) fn token(value: &Value) -> Option<&[u8]> {
    let Value::String(text) = value else { return None };
    let bytes = text.as_bytes();
    let space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
    let start = bytes.iter().position(|byte| !space(byte))?;
    let end = bytes.iter().rposition(|byte| !space(byte))? + 1;
    let name = bytes[start..end].strip_prefix(b"$")?;
    (!name.is_empty() && name.iter().all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')).then_some(name)
}
