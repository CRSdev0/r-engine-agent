//! Pseudo-instances: the hidden UI components (`Frame::UICorner`) a rule gives each instance it matches, and GetStyled's
//! selector argument that reads them.
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2; tools/parity/probes/style_pseudo.luau,
//! style_extras.luau, style_motion.luau, style_pseudo_edges.luau, twice on each side):
//!
//! - A rule whose group ends `::Class` (UICorner, UIStroke, UIPadding, UIGradient, UIAspectRatioConstraint, UISizeConstraint,
//!   UITextSizeConstraint, UIListLayout, UIGridLayout, UIScale, UIFlexItem, UIPageLayout, UITableLayout, UIShadow) gives each
//!   GuiBase2d its element matches one pseudo-instance of that class where the element takes one ([`takes`]), whether or not the
//!   rule sets a value; the rules naming one class build one, through the cascade, with tokens, states and transitions as for the
//!   instance's own values. No script sees it (no child, no ChildAdded, no FindFirstChild or QueryDescendants); a GUI layer lays
//!   it out and draws it as a child of that class ([`super::pseudo`]; a real child of the class wins, measured for a
//!   UISizeConstraint).
//! - A UICorner's CornerRadius sets its four corners, and reads TopLeftRadius (as a real one's does).
//! - A UIStroke's or UIShadow's may be named (`::UIStroke#Outline`): here an element has one of the class, named by its last
//!   matching rule (its class's name where that rule names none), as a TextLabel's is; a name a nested rule merges in counts as
//!   the rule's own. Not matched (STYLE-NAMED-PSEUDO-SEVERAL): a client gives another GuiObject one for each name its rules give
//!   (`#B`, `#C` and the unnamed one side by side, each read by its own `::UIStroke#Name`).
//! - `GetStyled(name, selector)`: `""`, or any selector on a class that has none (a UICorner, a StyleSheet), raises
//!   ``GetStyled(): Selectors are not supported on class <Class>``; then on an instance with no active styles (no rule has matched
//!   it, nor was its link's whole reach styled since it came in: [`super::resolve`] `Entry::active`) any text raises
//!   ``GetStyled: Instance has no active styles, cannot resolve selector '<text>'``; blank text reads the instance itself; a
//!   selector that does not parse ``GetStyled: Invalid selector: <its SelectorError>``, a list ``... Trailing characters after
//!   parsed selector``; one that is not a lone `::Class` (`#Name`) ``GetStyled: Selector must only contain pseudo-instances (e.g.
//!   '::UIStroke')``; a class that is not allowed ``GetStyled: Unsupported pseudo-instance class 'Frame'``, one that does not
//!   exist ``GetStyled: Unknown pseudo-instance class 'Nope'``; a pseudo-instance the instance lacks, or one of another name,
//!   ``GetStyled: Selector segment 'UIStroke#B' not found (pseudo-instance does not exist)``; a name that is no property of the
//!   class ``GetStyled: Property 'X' not found on class 'UICorner'``, one that takes no style (Name, Parent, ClassName)
//!   ``GetStyled(): Property Name does not support styling``. Spaces around it are allowed.

use super::selector::{self, Combinator};
use crate::{ClassId, NameId, Reflection, value::{Str, Value}};

/// A pseudo-instance a rule's `::Class` gives an instance: its class and the values its rules style (by name id; a property
/// they leave reads the class's default). Never an instance a script sees.
#[derive(Clone, Debug)]
pub struct Pseudo {
    pub class: ClassId,
    pub values: Vec<(NameId, Value)>,
    /// The name its last matching rule gave it (a UIStroke's or UIShadow's; None: its class's name), which GetStyled's
    /// `::Class#Name` reads it by
    pub(crate) name: Option<Str>,
}

impl Pseudo {
    /// The styled value of property `name` (None: the class's default)
    #[inline]
    pub fn get(&self, name: NameId) -> Option<&Value> {
        self.values.binary_search_by_key(&name, |(id, _)| *id).ok().map(|index| &self.values[index].1)
    }
}

/// What GetStyled's selector names
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The instance itself (blank text)
    Own,
    /// Its pseudo-instance of a class, of a name (None: unnamed)
    Pseudo(ClassId, Option<Str>),
}

/// Which pseudo classes an element of `class` takes, as bits by [`selector::PSEUDO_CLASSES`]' index (measured,
/// style_pseudo_edges.luau, a rule of no values per class on each: a layer collector takes UIPadding, the two constraints of sizes,
/// UIListLayout, UIGridLayout, UIScale and UIPageLayout; a TextLabel, TextButton or TextBox every one but UITableLayout and
/// UIShadow; any other GuiObject every one but UITableLayout and UITextSizeConstraint; none takes a UITableLayout)
pub(crate) fn takes(reflection: &Reflection, class: ClassId) -> u16 {
    let bit = |name: &str| selector::PSEUDO_CLASSES.iter().position(|held| *held == name).map_or(0, |at| 1u16 << at);
    let is = |name: &str| reflection.class_id(name).is_some_and(|of| reflection.class(class).is_a(of));
    let all = (1u16 << selector::PSEUDO_CLASSES.len()) - 1;
    if is("GuiObject") {
        let text = is("TextLabel") || is("TextButton") || is("TextBox");
        all & !bit("UITableLayout") & !bit(if text { "UIShadow" } else { "UITextSizeConstraint" })
    } else {
        ["UIPadding", "UIAspectRatioConstraint", "UISizeConstraint", "UIListLayout", "UIGridLayout", "UIScale", "UIPageLayout"].iter().fold(0, |bits, name| bits | bit(name))
    }
}

fn space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// What GetStyled's selector `text` reads on an instance of `class`, or the error it raises; `pseudo_capable` whether the class
/// has pseudo-instances (a GuiBase2d), `active` whether the instance has active styles
pub(crate) fn target(reflection: &Reflection, class: ClassId, pseudo_capable: bool, active: bool, text: &[u8]) -> Result<Target, String> {
    if text.is_empty() || !pseudo_capable {
        return Err(format!("GetStyled(): Selectors are not supported on class {}", reflection.class(class).name));
    }
    if !active {
        return Err(format!("GetStyled: Instance has no active styles, cannot resolve selector '{}'", String::from_utf8_lossy(text)));
    }
    let Some(start) = text.iter().position(|byte| !space(byte)) else { return Ok(Target::Own) };
    let parsed = selector::parse(reflection, text);
    if !parsed.valid {
        return Err(format!("GetStyled: Invalid selector: {}", parsed.error.as_deref().unwrap_or(selector::INVALID)));
    }
    if parsed.groups.len() > 1 {
        return Err("GetStyled: Invalid selector: Trailing characters after parsed selector".into());
    }
    const ONLY: &str = "GetStyled: Selector must only contain pseudo-instances (e.g. '::UIStroke')";
    match parsed.groups.first() {
        Some(group) => match group.segments.as_slice() {
            [segment] if segment.combinator == Combinator::Pseudo => segment.class.map(|class| Target::Pseudo(class, segment.name.clone())).ok_or_else(|| ONLY.to_string()),
            _ => Err(ONLY.into()),
        },
        // (a part the parse dropped: a pseudo class that is not allowed or does not exist, or an unknown class)
        None => {
            let rest = &text[start..];
            let Some(after) = rest.strip_prefix(b"::") else { return Err(ONLY.into()) };
            let end = after.iter().position(|&byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')).unwrap_or(after.len());
            let name = String::from_utf8_lossy(&after[..end]);
            Err(match reflection.class_id(&name) {
                Some(_) => format!("GetStyled: Unsupported pseudo-instance class '{name}'"),
                None => format!("GetStyled: Unknown pseudo-instance class '{name}'"),
            })
        }
    }
}
