//! A StyleRule's Selector: its parse, a nested rule's composition with its ancestors', SelectorError, and matching an instance.
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2; tools/parity/probes/style_selectors.luau,
//! style_nesting.luau, style_reach.luau, style_pseudo_edges.luau, style_selector_errors.luau, twice on each side; the client's
//! own parse trees at identity 8 beside them, docs/engine.md "Styles"):
//!
//! - A selector is groups separated by `,`; a group is segments joined by `>` (a child) or `>>` (a descendant), and `::Class`
//!   ends one with a pseudo-instance. Whitespace between and around parts is ignored and is no combinator: `#A Frame` is
//!   `Frame#A`. A segment's parts, in any order: `Class` (IsA, case-sensitive), `.Tag`, `#Name`, `:State` (Idle, Hover,
//!   Press, NonInteractable, any case), `@Query` and `[Property=value]` (parsed and ignored). An identifier is ASCII letters,
//!   digits, `-` and `_`.
//! - A part whose meaning is wrong (an unknown class or state, a second class or name on one element, a pseudo class that is not
//!   allowed) is dropped with its error and the rest still applies; a group left empty matches nothing. A syntax error leaves
//!   the rule matching nothing. SelectorError is the first error found either way.
//! - After `::Class` only a name may follow, and only for UIStroke and UIShadow ([`PSEUDO_NAMED`]); another class's name is
//!   ``Class `UICorner` does not support named pseudo-elements`` and a tag, a state, a query or a comparator ``Expected class to
//!   follow `::` ``, syntax errors both (with spaces between too), before the class's own error.
//! - A nested rule's group that starts with no combinator merges into its parent's last segment (tags, states and queries
//!   unite; a class or name that differs from the parent's is an error and the child's wins; into a pseudo segment a tag, a
//!   state or a query is a syntax error, ``Pseudo-element `::UICorner` cannot contain tags (.T).``, and a name counts only for
//!   a class that takes one); one that starts with `>`, `>>` or `::` continues the chain. A nested rule of only comparators
//!   (`[Name=x]`) merges nothing and applies, where a rule of its own reads INVALID. Groups multiply, the child's outer. Its
//!   SelectorError: an ancestor's syntax error first (``Ancestor StyleRule has invalid selector.``, whatever its own), then its
//!   own syntax error, then a merge's error, then its own meaning error.
//! - A group's first segment is relative to the link's parent (the scope root): with no combinator or `>>` it is the root or
//!   any descendant of it, with `>` the root or a child of it. No segment matches above the root.

use std::borrow::Cow;

use rbx_dom_weak::types as _;

use crate::{ClassId, InstanceId, Reflection, State, value::Str};

pub(crate) const INVALID: &str = "Selector was invalid, but no error message was generated.";
const EXPECTED_PART: &str = "Expected a selector part, but found nothing.";
const GROUPS_START: &str = "Selector groups must start with a selector and be separated by ','";
const EMPTY_GROUP: &str = "Selector groups cannot include empty selectors";
const TWO_CLASSES: &str = "Matching more than one class on the same element is impossible";
const TWO_NAMES: &str = "Matching more than one name on the same element is impossible";
const COMPARATOR: &str = "Unrecognized property comparator";
const MERGE_CLASSES: &str = "Merging two incompatible class filters";
const MERGE_NAMES: &str = "Merging two incompatible name filters";
pub(crate) const ANCESTOR_INVALID: &str = "Ancestor StyleRule has invalid selector.";
/// A tag, a state, a query or a comparator after a pseudo-instance's class
const PSEUDO_PART: &str = "Expected class to follow `::`";

/// The classes a `::Class` segment may name (another class is an error that drops the segment)
pub(crate) const PSEUDO_CLASSES: [&str; 14] = [
    "UICorner", "UIStroke", "UIPadding", "UIGradient", "UIAspectRatioConstraint", "UISizeConstraint", "UITextSizeConstraint", "UIListLayout",
    "UIGridLayout", "UIScale", "UIFlexItem", "UIPageLayout", "UITableLayout", "UIShadow",
];

/// The pseudo classes a `::Class#Name` may name (one an element's last matching rule names is read by `GetStyled(p, "::Class#Name")`;
/// another class's name is an error, and a name a nested rule merges into one is ignored)
pub(crate) const PSEUDO_NAMED: [&str; 2] = ["UIStroke", "UIShadow"];

/// The GuiStates a `:State` part names, as bits of [`Segment::states`] (the enum's values: Idle 0, Hover 1, Press 2,
/// NonInteractable 3)
pub(crate) const STATES: [&str; 4] = ["idle", "hover", "press", "noninteractable"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Combinator {
    /// `>>`, or none: below the previous segment's element (the first segment: the scope root or below it)
    Descendant,
    /// `>`: a child of the previous segment's element (the first segment: the scope root or a child of it)
    Child,
    /// `::`: the pseudo-instance the previous segment's element has
    Pseudo,
}

/// One element's filters
#[derive(Clone, Debug)]
pub(crate) struct Segment {
    pub combinator: Combinator,
    /// Written with its combinator (a nested rule's first segment then continues its parent's chain instead of merging into it)
    pub explicit: bool,
    pub class: Option<ClassId>,
    pub name: Option<Str>,
    pub tags: Vec<Str>,
    /// [`STATES`] bits: the element's GuiState must be each (two states match nothing)
    pub states: u8,
    pub queries: Vec<Str>,
}

impl Segment {
    fn new(combinator: Combinator, explicit: bool) -> Self {
        Segment { combinator, explicit, class: None, name: None, tags: Vec::new(), states: 0, queries: Vec::new() }
    }

    fn is_empty(&self) -> bool {
        self.class.is_none() && self.name.is_none() && self.tags.is_empty() && self.states == 0 && self.queries.is_empty()
    }
}

/// A chain of segments, the last the styled element (or its pseudo-instance)
#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub segments: Vec<Segment>,
}

impl Group {
    /// The segment that names the styled instance: the last, or the one before a pseudo-instance
    pub fn target(&self) -> Option<&Segment> {
        self.segments.iter().rev().find(|segment| segment.combinator != Combinator::Pseudo)
    }

    /// Whether the group styles a pseudo-instance (styles/pseudo.rs) rather than the matched instance
    pub fn pseudo(&self) -> bool {
        self.segments.last().is_some_and(|segment| segment.combinator == Combinator::Pseudo)
    }
}

/// A parsed (and, for a nested rule, composed) selector
#[derive(Clone, Debug, Default)]
pub(crate) struct Selector {
    pub groups: Vec<Group>,
    /// The first error found (SelectorError), None for none
    pub error: Option<Cow<'static, str>>,
    /// No syntax error: the groups apply
    pub valid: bool,
    /// A group's element is only property comparators (`[Name=x]`): invalid as a rule's own selector, valid nested, merging
    /// nothing into its parent's element (`groups` holds it then)
    pub nested_only: bool,
}

struct Parser<'a> {
    reflection: &'a Reflection,
    text: &'a [u8],
    at: usize,
    error: Option<Cow<'static, str>>,
    /// A segment of only property comparators was read (see [`Selector::nested_only`])
    bare: bool,
}

fn ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.text.get(self.at + offset).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(space) {
            self.at += 1;
        }
    }

    fn ident(&mut self) -> Option<&'a [u8]> {
        let start = self.at;
        while self.peek().is_some_and(ident_byte) {
            self.at += 1;
        }
        (self.at > start).then(|| &self.text[start..self.at])
    }

    /// An identifier's ASCII text (every [`ident_byte`] is ASCII, so UTF-8 validation is infallible and allocation-free).
    #[inline]
    fn ident_str(&mut self) -> Option<&'a str> {
        self.ident().and_then(|bytes| std::str::from_utf8(bytes).ok())
    }

    /// A meaning error: kept if it is the first, the part dropped
    fn note(&mut self, message: Cow<'static, str>) {
        if self.error.is_none() {
            self.error = Some(message);
        }
    }

    fn combinator(&mut self) -> Option<Combinator> {
        match (self.peek(), self.peek_at(1)) {
            (Some(b'>'), Some(b'>')) => {
                self.at += 2;
                Some(Combinator::Descendant)
            }
            (Some(b'>'), _) => {
                self.at += 1;
                Some(Combinator::Child)
            }
            (Some(b':'), Some(b':')) => {
                self.at += 2;
                Some(Combinator::Pseudo)
            }
            _ => None,
        }
    }

    fn selector(&mut self) -> Result<Vec<Group>, Cow<'static, str>> {
        self.skip_space();
        match self.peek() {
            None => return Err(Cow::Borrowed(INVALID)),
            Some(b',') => return Err(Cow::Borrowed(GROUPS_START)),
            _ => {}
        }
        let mut groups = Vec::new();
        loop {
            if let Some(group) = self.group()? {
                groups.push(group);
            }
            self.skip_space();
            match self.peek() {
                None => break,
                Some(b',') => {
                    self.at += 1;
                    self.skip_space();
                    if matches!(self.peek(), None | Some(b',')) {
                        return Err(Cow::Borrowed(EMPTY_GROUP));
                    }
                }
                Some(_) => return Err(Cow::Borrowed(EXPECTED_PART)),
            }
        }
        Ok(groups)
    }

    /// A group; None when a part's error left a segment empty (the group matches nothing)
    fn group(&mut self) -> Result<Option<Group>, Cow<'static, str>> {
        self.skip_space();
        let (mut combinator, mut explicit) = match self.combinator() {
            Some(combinator) => (combinator, true),
            None => (Combinator::Descendant, false),
        };
        let mut segments = Vec::new();
        let mut emptied = false;
        loop {
            self.skip_space();
            let (segment, dropped, bare) = self.segment(combinator, explicit)?;
            if !dropped {
                emptied |= segment.is_empty() && !bare;
                segments.push(segment);
            }
            self.skip_space();
            match self.combinator() {
                Some(next) => {
                    combinator = next;
                    explicit = true;
                }
                None => break,
            }
        }
        Ok((!emptied && !segments.is_empty()).then_some(Group { segments }))
    }

    /// A segment, whether a pseudo segment was dropped whole (an unknown or refused class after `::`), and whether it is only
    /// property comparators at a group's start (a nested rule's, merging nothing: [`Selector::nested_only`])
    fn segment(&mut self, combinator: Combinator, explicit: bool) -> Result<(Segment, bool, bool), Cow<'static, str>> {
        if combinator == Combinator::Pseudo {
            return self.pseudo_segment(explicit);
        }
        let mut segment = Segment::new(combinator, explicit);
        let (mut parts, mut comparators) = (0usize, 0usize);
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(byte) if ident_byte(byte) => {
                    let text = self.ident_str().unwrap_or("");
                    match self.reflection.class_id(text) {
                        None => self.note(Cow::Owned(format!("No class named `{text}` exists"))),
                        Some(_) if segment.class.is_some() => self.note(Cow::Borrowed(TWO_CLASSES)),
                        Some(class) => segment.class = Some(class),
                    }
                    parts += 1;
                }
                Some(b'.') => {
                    self.at += 1;
                    let Some(tag) = self.ident() else { return Err(Cow::Borrowed("Expected ident to follow `.`")) };
                    let tag = Str::new(tag);
                    if !segment.tags.contains(&tag) {
                        segment.tags.push(tag);
                    }
                    parts += 1;
                }
                Some(b'#') => {
                    self.at += 1;
                    let Some(name) = self.ident() else { return Err(Cow::Borrowed("Expected ident to follow `#`")) };
                    let name = Str::new(name);
                    if segment.name.is_some() {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        segment.name = Some(name);
                    }
                    parts += 1;
                }
                Some(b':') if self.peek_at(1) != Some(b':') => {
                    self.at += 1;
                    let Some(state) = self.ident_str() else { return Err(Cow::Borrowed("Expected ident to follow `:`")) };
                    match STATES.iter().position(|known| known.eq_ignore_ascii_case(state)) {
                        Some(index) => segment.states |= 1 << index,
                        None => self.note(Cow::Owned(format!("Unknown state `{state}`"))),
                    }
                    parts += 1;
                }
                Some(b'@') => {
                    self.at += 1;
                    let Some(query) = self.ident() else { return Err(Cow::Borrowed("Expected ident to follow `@`")) };
                    let query = Str::new(query);
                    if !segment.queries.contains(&query) {
                        segment.queries.push(query);
                    }
                    parts += 1;
                }
                Some(b'[') => {
                    self.at += 1;
                    self.comparator()?;
                    comparators += 1;
                }
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if parts == 0 {
            // (a nested rule's `[Name=x]` merges into its parent's element, measured: style_pseudo_edges.luau)
            if comparators > 0 && !explicit {
                self.bare = true;
                return Ok((segment, false, true));
            }
            return Err(Cow::Borrowed(if comparators == 0 { EXPECTED_PART } else { INVALID }));
        }
        Ok((segment, false, false))
    }

    /// A `::Class` segment: the class, then a name for a class that takes one ([`PSEUDO_NAMED`]); a name on another class, or a
    /// tag, a state, a query or a comparator, is a syntax error, and these come before the class's own error (measured,
    /// style_pseudo_edges.luau: `::Nope#B` reads ``Class `Nope` does not support named pseudo-elements``)
    fn pseudo_segment(&mut self, explicit: bool) -> Result<(Segment, bool, bool), Cow<'static, str>> {
        let mut segment = Segment::new(Combinator::Pseudo, explicit);
        let Some(text) = self.ident_str() else { return Err(Cow::Borrowed(EXPECTED_PART)) };
        let (class, problem) = match self.reflection.class_id(text) {
            None => (None, Some(Cow::Owned(format!("No class named `{text}` exists")))),
            Some(_) if !PSEUDO_CLASSES.contains(&text) => (None, Some(Cow::Owned(format!("Class {text} is not allowed as a pseudo-selector")))),
            Some(class) => (Some(class), None),
        };
        let named_ok = class.is_some() && PSEUDO_NAMED.contains(&text);
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(b'#') if named_ok => {
                    self.at += 1;
                    let Some(name) = self.ident() else { return Err(Cow::Borrowed("Expected ident to follow `#`")) };
                    if segment.name.is_some() {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        segment.name = Some(Str::new(name));
                    }
                }
                Some(b'#') => return Err(Cow::Owned(format!("Class `{text}` does not support named pseudo-elements"))),
                Some(b'.' | b'@' | b'[') => return Err(Cow::Borrowed(PSEUDO_PART)),
                Some(b':') if self.peek_at(1) != Some(b':') => return Err(Cow::Borrowed(PSEUDO_PART)),
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if let Some(problem) = problem {
            self.note(problem);
        }
        segment.class = class;
        Ok((segment, class.is_none(), false))
    }

    /// A property comparator after its `[`: `[Name=value]` (a `$` before the name allowed), parsed and ignored
    fn comparator(&mut self) -> Result<(), Cow<'static, str>> {
        self.skip_space();
        if self.peek() == Some(b'$') {
            self.at += 1;
        }
        if self.ident().is_none() {
            return Err(Cow::Borrowed("Expected ident to follow '['"));
        }
        self.skip_space();
        if self.peek() != Some(b'=') {
            return Err(Cow::Borrowed(COMPARATOR));
        }
        self.at += 1;
        while let Some(byte) = self.peek() {
            self.at += 1;
            if byte == b']' {
                return Ok(());
            }
        }
        Err(Cow::Borrowed(COMPARATOR))
    }

    /// Zero-allocation error-only pass matching [`parse`] (`parse(reflection, text).error`) for top-level rules
    /// whose SelectorError is updated without a StyleLink or cascade needing the parsed [`Group`] tree.
    fn selector_error_only(&mut self) -> Result<Option<Cow<'static, str>>, Cow<'static, str>> {
        self.skip_space();
        match self.peek() {
            None => return Err(Cow::Borrowed(INVALID)),
            Some(b',') => return Err(Cow::Borrowed(GROUPS_START)),
            _ => {}
        }
        let mut pseudo_err: Option<Cow<'static, str>> = None;
        loop {
            let group_pseudo = self.group_error_only()?;
            if pseudo_err.is_none() {
                pseudo_err = group_pseudo;
            }
            self.skip_space();
            match self.peek() {
                None => break,
                Some(b',') => {
                    self.at += 1;
                    self.skip_space();
                    if matches!(self.peek(), None | Some(b',')) {
                        return Err(Cow::Borrowed(EMPTY_GROUP));
                    }
                }
                Some(_) => return Err(Cow::Borrowed(EXPECTED_PART)),
            }
        }
        Ok(pseudo_err)
    }

    fn group_error_only(&mut self) -> Result<Option<Cow<'static, str>>, Cow<'static, str>> {
        self.skip_space();
        let (mut combinator, mut explicit) = match self.combinator() {
            Some(combinator) => (combinator, true),
            None => (Combinator::Descendant, false),
        };
        let mut segments = 0usize;
        let mut emptied = false;
        let mut prev_pseudo: Option<ClassId> = None;
        let mut first_pseudo_err: Option<Cow<'static, str>> = None;
        loop {
            self.skip_space();
            let (class, dropped, is_empty, bare) = if combinator == Combinator::Pseudo {
                let (class, dropped) = self.pseudo_segment_error_only()?;
                (class, dropped, false, false)
            } else {
                let (is_empty, bare) = self.segment_error_only(explicit)?;
                (None, false, is_empty, bare)
            };
            if !dropped {
                emptied |= is_empty && !bare;
                segments += 1;
                if let Some(prev_class) = prev_pseudo
                    && first_pseudo_err.is_none()
                {
                    let name = &*self.reflection.class(prev_class).name;
                    first_pseudo_err = Some(Cow::Owned(match combinator {
                        Combinator::Child => format!("Pseudo-element `::{name}` cannot contain children (>)."),
                        Combinator::Descendant => format!("Pseudo-element `::{name}` cannot contain descendants (>>)."),
                        Combinator::Pseudo => {
                            let child = class.map_or("", |c| &*self.reflection.class(c).name);
                            format!("Pseudo-element `::{child}` is not a valid child of `::{name}`.")
                        }
                    }));
                }
                prev_pseudo = if combinator == Combinator::Pseudo { class } else { None };
            }
            self.skip_space();
            match self.combinator() {
                Some(next) => {
                    combinator = next;
                    explicit = true;
                }
                None => break,
            }
        }
        Ok((!emptied && segments > 0).then_some(first_pseudo_err).flatten())
    }

    fn segment_error_only(&mut self, explicit: bool) -> Result<(bool, bool), Cow<'static, str>> {
        let (mut has_class, mut has_name, mut has_other) = (false, false, false);
        let (mut parts, mut comparators) = (0usize, 0usize);
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(byte) if ident_byte(byte) => {
                    let text = self.ident_str().unwrap_or("");
                    match self.reflection.class_id(text) {
                        None => self.note(Cow::Owned(format!("No class named `{text}` exists"))),
                        Some(_) if has_class => self.note(Cow::Borrowed(TWO_CLASSES)),
                        Some(_) => has_class = true,
                    }
                    parts += 1;
                }
                Some(b'.') => {
                    self.at += 1;
                    if self.ident().is_none() {
                        return Err(Cow::Borrowed("Expected ident to follow `.`"));
                    }
                    has_other = true;
                    parts += 1;
                }
                Some(b'#') => {
                    self.at += 1;
                    if self.ident().is_none() {
                        return Err(Cow::Borrowed("Expected ident to follow `#`"));
                    }
                    if has_name {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        has_name = true;
                    }
                    parts += 1;
                }
                Some(b':') if self.peek_at(1) != Some(b':') => {
                    self.at += 1;
                    let Some(state) = self.ident_str() else { return Err(Cow::Borrowed("Expected ident to follow `:`")) };
                    if STATES.iter().any(|known| known.eq_ignore_ascii_case(state)) {
                        has_other = true;
                    } else {
                        self.note(Cow::Owned(format!("Unknown state `{state}`")));
                    }
                    parts += 1;
                }
                Some(b'@') => {
                    self.at += 1;
                    if self.ident().is_none() {
                        return Err(Cow::Borrowed("Expected ident to follow `@`"));
                    }
                    has_other = true;
                    parts += 1;
                }
                Some(b'[') => {
                    self.at += 1;
                    self.comparator()?;
                    comparators += 1;
                }
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if parts == 0 {
            if comparators > 0 && !explicit {
                self.bare = true;
                return Ok((true, true));
            }
            return Err(Cow::Borrowed(if comparators == 0 { EXPECTED_PART } else { INVALID }));
        }
        Ok((!has_class && !has_name && !has_other, false))
    }

    fn pseudo_segment_error_only(&mut self) -> Result<(Option<ClassId>, bool), Cow<'static, str>> {
        let Some(text) = self.ident_str() else { return Err(Cow::Borrowed(EXPECTED_PART)) };
        let (class, problem) = match self.reflection.class_id(text) {
            None => (None, Some(Cow::Owned(format!("No class named `{text}` exists")))),
            Some(_) if !PSEUDO_CLASSES.contains(&text) => (None, Some(Cow::Owned(format!("Class {text} is not allowed as a pseudo-selector")))),
            Some(class) => (Some(class), None),
        };
        let named_ok = class.is_some() && PSEUDO_NAMED.contains(&text);
        let mut has_name = false;
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(b'#') if named_ok => {
                    self.at += 1;
                    if self.ident().is_none() {
                        return Err(Cow::Borrowed("Expected ident to follow `#`"));
                    }
                    if has_name {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        has_name = true;
                    }
                }
                Some(b'#') => return Err(Cow::Owned(format!("Class `{text}` does not support named pseudo-elements"))),
                Some(b'.' | b'@' | b'[') => return Err(Cow::Borrowed(PSEUDO_PART)),
                Some(b':') if self.peek_at(1) != Some(b':') => return Err(Cow::Borrowed(PSEUDO_PART)),
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if let Some(problem) = problem {
            self.note(problem);
        }
        Ok((class, class.is_none()))
    }
}

/// Where a pseudo segment may not be: followed by another segment, or holding a tag, a state or a query; the first such error
fn pseudo_error(reflection: &Reflection, group: &Group) -> Option<Cow<'static, str>> {
    for (index, segment) in group.segments.iter().enumerate() {
        if segment.combinator != Combinator::Pseudo {
            continue;
        }
        let name = segment.class.map_or("", |class| &*reflection.class(class).name);
        if let Some(tag) = segment.tags.first() {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain tags (.{tag}).")));
        }
        if segment.states != 0 {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain states (:).")));
        }
        if let Some(query) = segment.queries.first() {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain queries (@{query}).")));
        }
        if let Some(next) = group.segments.get(index + 1) {
            return Some(Cow::Owned(match next.combinator {
                Combinator::Child => format!("Pseudo-element `::{name}` cannot contain children (>)."),
                Combinator::Descendant => format!("Pseudo-element `::{name}` cannot contain descendants (>>)."),
                Combinator::Pseudo => {
                    let child = next.class.map_or("", |class| &*reflection.class(class).name);
                    format!("Pseudo-element `::{child}` is not a valid child of `::{name}`.")
                }
            }));
        }
    }
    None
}

/// The first pseudo-instance error of `groups` (a syntax error: the selector then matches nothing)
fn check_pseudo(reflection: &Reflection, groups: &[Group]) -> Option<Cow<'static, str>> {
    groups.iter().find_map(|group| pseudo_error(reflection, group))
}

/// A selector's SelectorError alone without allocating [`Group`]/[`Segment`]/[`Str`] nodes.
/// Returns the exact same `Option<Cow<'static, str>>` as `parse(reflection, text).error`.
pub(crate) fn error_only(reflection: &Reflection, text: &[u8]) -> Option<Cow<'static, str>> {
    let mut parser = Parser { reflection, text, at: 0, error: None, bare: false };
    match parser.selector_error_only() {
        Ok(Some(message)) => Some(parser.error.unwrap_or(message)),
        Ok(None) if parser.bare => Some(parser.error.unwrap_or(Cow::Borrowed(INVALID))),
        Ok(None) => parser.error,
        Err(message) => Some(parser.error.unwrap_or(message)),
    }
}

/// A selector as a rule's own Selector text gives it
pub(crate) fn parse(reflection: &Reflection, text: &[u8]) -> Selector {
    let mut parser = Parser { reflection, text, at: 0, error: None, bare: false };
    match parser.selector() {
        Ok(groups) => match check_pseudo(reflection, &groups) {
            Some(message) => Selector { groups: Vec::new(), error: Some(parser.error.unwrap_or(message)), valid: false, nested_only: false },
            // (a rule of its own matches nothing with it: `[Name=A]`, style_selectors.luau)
            None if parser.bare => Selector { groups, error: Some(parser.error.unwrap_or(Cow::Borrowed(INVALID))), valid: false, nested_only: true },
            None => Selector { groups, error: parser.error, valid: true, nested_only: false },
        },
        Err(message) => Selector { groups: Vec::new(), error: Some(parser.error.unwrap_or(message)), valid: false, nested_only: false },
    }
}

/// A nested rule's selector: its own (`child`) composed with its parent rule's composed one (`parent`)
pub(crate) fn compose(reflection: &Reflection, parent: &Selector, child: &Selector) -> Selector {
    // (an ancestor's syntax error first, the rule's own after it, then a merge's error before the rule's own meaning error:
    // measured, style_selector_errors.luau, a child of its own syntax error and one of `#Q#R` merged into `#A`)
    if !parent.valid {
        return Selector { groups: Vec::new(), error: Some(Cow::Borrowed(ANCESTOR_INVALID)), valid: false, nested_only: false };
    }
    if !child.valid && !child.nested_only {
        return child.clone();
    }
    // (a nested `[Name=x]`'s INVALID is its own parse's alone: nested it is no error)
    let own_error = if child.nested_only && child.error.as_deref() == Some(INVALID) { None } else { child.error.clone() };
    let mut error: Option<Cow<'static, str>> = None;
    let mut note = |message: Cow<'static, str>| {
        if error.is_none() {
            error = Some(message);
        }
    };
    let mut groups = Vec::with_capacity(parent.groups.len() * child.groups.len());
    let mut syntax: Option<Cow<'static, str>> = None;
    for own in &child.groups {
        for base in &parent.groups {
            let first = &own.segments[0];
            if first.explicit {
                let mut segments = base.segments.clone();
                segments.extend(own.segments.iter().cloned());
                groups.push(Group { segments });
                continue;
            }
            let mut segments = base.segments.clone();
            let Some(last) = segments.last_mut() else { continue };
            if last.combinator == Combinator::Pseudo && syntax.is_none() {
                let name = last.class.map_or("", |class| &*reflection.class(class).name);
                if let Some(tag) = first.tags.first() {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain tags (.{tag}).")));
                } else if first.states != 0 {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain states (:).")));
                } else if let Some(query) = first.queries.first() {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain queries (@{query}).")));
                }
                if let Some(message) = &syntax {
                    note(message.clone());
                }
            }
            match (last.class, first.class) {
                (Some(had), Some(class)) if had != class => {
                    note(Cow::Borrowed(MERGE_CLASSES));
                    last.class = Some(class);
                }
                (_, Some(class)) => last.class = Some(class),
                _ => {}
            }
            match (&last.name, &first.name) {
                (Some(had), Some(name)) if had != name => {
                    note(Cow::Borrowed(MERGE_NAMES));
                    last.name = Some(name.clone());
                }
                (_, Some(name)) => last.name = Some(name.clone()),
                _ => {}
            }
            for tag in &first.tags {
                if !last.tags.contains(tag) {
                    last.tags.push(tag.clone());
                }
            }
            last.states |= first.states;
            for query in &first.queries {
                if !last.queries.contains(query) {
                    last.queries.push(query.clone());
                }
            }
            segments.extend(own.segments[1..].iter().cloned());
            groups.push(Group { segments });
        }
    }
    let error = error.or(own_error);
    if syntax.is_some() {
        return Selector { groups: Vec::new(), error, valid: false, nested_only: false };
    }
    if let Some(message) = check_pseudo(reflection, &groups) {
        return Selector { groups: Vec::new(), error: Some(error.unwrap_or(message)), valid: false, nested_only: false };
    }
    Selector { groups, error, valid: true, nested_only: false }
}

/// What matching reads of an element beside the dom: its GuiState
pub(crate) trait Element {
    /// The element's GuiState as a [`STATES`] index, None for one that has none (no GuiObject)
    fn state(&self, state: &State, id: InstanceId) -> Option<u8>;
}

#[inline]
fn segment_matches<E: Element>(state: &State, reflection: &Reflection, element: &E, segment: &Segment, id: InstanceId) -> bool {
    let instance = state.dom.at(id);
    if let Some(class) = segment.class
        && !reflection.class(instance.class).is_a(class)
    {
        return false;
    }
    if let Some(name) = &segment.name
        && instance.name.as_bytes() != name.as_bytes()
    {
        return false;
    }
    if !segment.tags.is_empty() {
        let tags = &instance.cold().tags;
        if !segment.tags.iter().all(|tag| tags.contains(tag)) {
            return false;
        }
    }
    if segment.states != 0 {
        match element.state(state, id) {
            Some(index) if segment.states == 1 << index => {}
            _ => return false,
        }
    }
    // (an active StyleQuery child of the name, as the last pass left them: query.rs)
    segment.queries.is_empty() || segment.queries.iter().all(|query| state.styles.queries.matches(id, query))
}

/// Whether `group` (no pseudo-instance) styles `id` under the scope root `root`
#[inline]
pub(crate) fn matches<E: Element>(state: &State, reflection: &Reflection, element: &E, group: &Group, id: InstanceId, root: InstanceId) -> bool {
    let segments = &group.segments;
    let Some(last) = segments.last() else { return false };
    segment_matches(state, reflection, element, last, id) && chain(state, reflection, element, segments, segments.len() - 1, id, root)
}

/// Whether the segments before `index` match above `id` (which `segments[index]` matched), within the scope root
fn chain<E: Element>(state: &State, reflection: &Reflection, element: &E, segments: &[Segment], index: usize, id: InstanceId, root: InstanceId) -> bool {
    let combinator = segments[index].combinator;
    if index == 0 {
        return match combinator {
            Combinator::Child => id == root || state.dom.at(id).parent == Some(root),
            _ => true,
        };
    }
    if id == root {
        return false;
    }
    let previous = &segments[index - 1];
    let mut at = state.dom.at(id).parent;
    while let Some(ancestor) = at {
        if segment_matches(state, reflection, element, previous, ancestor) && chain(state, reflection, element, segments, index - 1, ancestor, root) {
            return true;
        }
        if combinator == Combinator::Child || ancestor == root {
            break;
        }
        at = state.dom.at(ancestor).parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{error_only, parse};
    use crate::Reflection;

    #[test]
    fn error_only_matches_parse_error_across_cases() {
        let reflection = Reflection::load().expect("reflection");
        let cases = [
            "",
            "   ",
            ",",
            ", Frame",
            "Frame,",
            "Frame,, TextLabel",
            "Frame",
            "#A1",
            "Frame TextLabel",
            "Frame #A #B",
            "Bogus",
            "Bogus Frame",
            "Frame Bogus",
            "Frame:Hover",
            "Frame:HOVER:Press",
            "Frame:Nope",
            "Frame:Nope, ,",
            "Frame.Tag#Name@Query",
            "Frame.",
            "Frame#",
            "Frame:",
            "Frame@",
            "Frame > TextLabel >> ImageLabel",
            "> Frame",
            ">> Frame",
            "[Name=A]",
            "> [Name=A]",
            "[Name=A], Frame",
            "[$Token=1]",
            "[=1]",
            "[Name]",
            "[Name=unclosed",
            "Frame::UICorner",
            "Frame::UIStroke#Border",
            "Frame::UIStroke#A#B",
            "Frame::UICorner#Border",
            "Frame::Nope#Border",
            "Frame::Frame",
            "Frame::UICorner.Tag",
            "Frame::UICorner:Hover",
            "Frame::UICorner@Query",
            "Frame::UICorner[X=1]",
            "Frame::UICorner > TextLabel",
            "Frame::UICorner >> TextLabel",
            "Frame::UICorner::UIStroke",
            "Bogus::UICorner > Frame",
            "Frame::Bogus > TextLabel",
            "Frame::UICorner::Bogus > TextLabel",
            "Frame::",
            "Frame !",
        ];
        for case in cases {
            let full = parse(&reflection, case.as_bytes()).error;
            let fast = error_only(&reflection, case.as_bytes());
            assert_eq!(fast.as_deref(), full.as_deref(), "mismatch for selector {case:?}");
        }
    }
}
