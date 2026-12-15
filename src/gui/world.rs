//! World GUIs drawn as ScreenGuis: a ScreenGui whose `RInterfaceWorldGui` attribute is "BillboardGui" or "SurfaceGui" holds
//! the content of that kind of GUI, laid out at its size (a renderer of 3D scenes sends a scene's world GUIs so, many to
//! one model). Its content is drawn as a Roblox client draws that kind's (docs/render.md "World GUIs"; measured in a
//! 0.747 client at device scales 1 and 1.5, beside a ScreenGui copy of each world GUI's content):
//! - a Path2D in either kind: its `Thickness + 1` strip solid, sampled at 4 points a pixel (render/path2d.rs);
//! - TextScaled text in a BillboardGui: its own size rule (text/measure.rs `layout_billboard_scaled`).
//!
//! A ScreenGui without the attribute, or with another value, is a ScreenGui.

use crate::{InstanceId, State, value::Value};

/// The attribute naming the world GUI a ScreenGui's content stands for.
pub const ATTRIBUTE: &[u8] = b"RInterfaceWorldGui";

/// The kind of world GUI a ScreenGui's content stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorldGui {
    Billboard,
    Surface,
}

impl WorldGui {
    /// The kind `root` (a LayerCollector) names in its `RInterfaceWorldGui` attribute.
    pub fn of(state: &State, root: InstanceId) -> Option<WorldGui> {
        match state.dom.at(root).attribute(ATTRIBUTE) {
            Some(Value::String(name)) => Self::named(name.as_bytes()),
            _ => None,
        }
    }

    /// The kind of a class name ("BillboardGui", "SurfaceGui").
    pub fn named(name: &[u8]) -> Option<WorldGui> {
        match name {
            b"BillboardGui" => Some(WorldGui::Billboard),
            b"SurfaceGui" => Some(WorldGui::Surface),
            _ => None,
        }
    }

    /// The class name, as the scene's layers name it (`world`).
    pub fn name(self) -> &'static str {
        match self {
            WorldGui::Billboard => "BillboardGui",
            WorldGui::Surface => "SurfaceGui",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_class_names_are_world_kinds() {
        assert_eq!(WorldGui::named(b"BillboardGui"), Some(WorldGui::Billboard));
        assert_eq!(WorldGui::named(b"SurfaceGui"), Some(WorldGui::Surface));
        for other in [&b"ScreenGui"[..], b"billboard", b"", b"BillboardGui "] {
            assert_eq!(WorldGui::named(other), None);
        }
        assert_eq!(WorldGui::Billboard.name(), "BillboardGui");
    }
}
