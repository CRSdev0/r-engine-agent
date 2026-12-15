//! The text the layout measures: what it reads of a text object ([`TextObject`]), what it needs back ([`TextMeasure`]),
//! and who lays the text out ([`TextLayouter`]).
//!
//! The layout asks one question of text: `LayoutText` (a TextLabel's, TextButton's or TextBox's text in a content box,
//! with TextWrapped, TextScaled, a UITextSizeConstraint, LineHeight and the automatic width it measures). r-engine answers it
//! with [`StudioText`], from Studio's measured per-font advances (crate::text_measure, the same tables as
//! TextService:GetTextSize): no fonts are read. A host that draws text lays it out with its fonts and gives its own
//! [`TextLayouter`] (`gui::set_text_layouter`, in its `Layer`, as it gives TextService's methods); what it laid out rides
//! along in [`TextMeasure::drawn`] for it to draw.

use std::{any::Any, rc::Rc};

use super::num::{clamp, f32r, lmax, next_f32};
use crate::Engine;

/// A UITextSizeConstraint child's raw MinTextSize / MaxTextSize.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeConstraint {
    pub min_text_size: f64,
    pub max_text_size: f64,
}

/// Enum.TextTruncate as the layout passes it on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Truncate {
    #[default]
    None,
    AtEnd,
    SplitWord,
}

impl Truncate {
    /// Enum.TextTruncate item name ("AtEnd", "SplitWord"; anything else is none).
    pub fn from_name(name: &str) -> Truncate {
        match name {
            "AtEnd" => Truncate::AtEnd,
            "SplitWord" => Truncate::SplitWord,
            _ => Truncate::None,
        }
    }
}

/// The text properties of a TextLabel / TextButton / TextBox the layout reads.
#[derive(Clone, Copy, Debug)]
pub struct TextObject<'a> {
    /// DisplayText: Text, or PlaceholderText for an empty TextBox.
    pub text: &'a [u8],
    pub rich: bool,
    /// FontFace parts: family URI, weight (100-900), style ("normal" / "italic").
    pub family: &'a str,
    pub weight: f64,
    pub style: &'a str,
    pub wrapped: bool,
    pub scaled: bool,
    /// `TextSize` (14 when unset).
    pub text_size: f64,
    /// `LineHeight` (1 when unset).
    pub line_height: f64,
    pub truncate: Truncate,
    pub constraint: Option<SizeConstraint>,
    /// A TextBox laid out as plain text: wrap whitespace that does not fit starts the next line.
    pub box_wrap: bool,
    /// Content of a BillboardGui sent as a ScreenGui (gui::world): TextScaled text takes the billboard's rule.
    pub billboard: bool,
}

/// `LayoutText`'s result as the layout reads it.
#[derive(Clone)]
pub struct TextMeasure {
    /// The TextSize actually used (TextScaled / constraints), unscaled.
    pub text_size: f64,
    /// DPI x UIScale.
    pub pixel_scale: f64,
    /// TextBounds in absolute (UIScale-multiplied) logical px, rounded up to whole logical px ([`text_bounds`]).
    pub absolute_x: f64,
    pub absolute_y: f64,
    /// Local (unscaled) bounds for automatic sizes, from the rounded TextBounds.
    pub bounds_x: f64,
    pub bounds_y: f64,
    /// Local (unscaled) bounds of the text as laid out, before the rounding: what TextFits compares with the box.
    pub fit_x: f64,
    pub fit_y: f64,
    /// Whether the text as laid out fits its box, the half of TextFits the layout gives.
    pub layout_fits: bool,
    /// The laid-out text's width in device px, before any conversion (TextBounds.X x DPI x UIScale).
    pub width: f64,
    /// Whether the text was laid out as rich text.
    pub rich: bool,
    /// The advance in device px of the last run of spaces or tabs on the text's last line (0 without one): a client's
    /// first TextBounds read after a new layout can be the old value when the change is exactly this (layout pass.rs
    /// `holds_text_bounds`).
    pub last_run: f64,
    /// Identifies the laid-out lines: two measures with the same non-zero key show the same text (a host's cached
    /// layout's address); 0 when the layouter keeps none, and then the numbers above are compared.
    pub key: usize,
    /// What the host's layouter laid out, for it to draw (None from [`StudioText`]).
    pub drawn: Option<Rc<dyn Any>>,
}

impl std::fmt::Debug for TextMeasure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextMeasure")
            .field("text_size", &self.text_size)
            .field("pixel_scale", &self.pixel_scale)
            .field("absolute", &(self.absolute_x, self.absolute_y))
            .field("bounds", &(self.bounds_x, self.bounds_y))
            .field("fit", &(self.fit_x, self.fit_y))
            .field("width", &self.width)
            .field("rich", &self.rich)
            .finish()
    }
}

impl TextMeasure {
    /// The host's own laid-out text, when its layouter laid this one out.
    pub fn drawn<T: 'static>(&self) -> Option<&T> {
        self.drawn.as_deref().and_then(|drawn| drawn.downcast_ref::<T>())
    }

    /// Whether `other` shows the same laid-out text at the same size (a record's text drawn as before).
    pub fn same_drawing(&self, other: &TextMeasure) -> bool {
        let lines = if self.key != 0 || other.key != 0 {
            self.key == other.key
        } else {
            self.width == other.width && self.absolute_x == other.absolute_x && self.absolute_y == other.absolute_y && self.rich == other.rich
        };
        lines && self.text_size == other.text_size && self.pixel_scale == other.pixel_scale
    }
}

/// Lays a text object's text out for the layout (`LayoutText`).
pub trait TextLayouter {
    /// Lays out `object`'s text for a content box of (`width`, `height`) local px at the accumulated UIScale `scale` and
    /// device pixel scale `dpi`. `auto_width`: measuring an automatic width (no wrapping, no truncation against the box).
    /// Called while the layout holds the engine's state: an implementation reads none of it.
    #[allow(clippy::too_many_arguments)]
    fn layout_text(&self, engine: &Engine, object: &TextObject, width: f64, height: f64, scale: f64, dpi: f64, auto_width: bool) -> TextMeasure;
}

/// TextBounds (and TextService's sizes) from the laid-out text's logical size: rounded up to a whole logical px.
/// Measured (a Roblox 0.747 client, FFlagTextBoundsRoundUpToLogicalPixels, on in production clients and Studio): with the
/// flag every TextBounds is the unrounded value rounded up (1.5x: 480/480 labels at UIScale 0.625 .. 1.25, 2640/2640
/// Montserrat / FredokaOne values; 2x and 3x likewise; 1x is already whole), and AutomaticSize takes the rounded value;
/// line breaks, TextScaled's size and TextFits still use the unrounded one.
pub fn text_bounds(exact: f64) -> f64 {
    exact.ceil()
}

/// Local (unscaled) bounds under the UIScale `scale`: float32(bounds / UIScale), except that a whole number of px that would
/// come back below itself (float32(local x UIScale) < bounds) rounds up instead (measured, 54/54 such labels).
pub fn local_bounds(absolute: f64, scale: f64) -> f64 {
    if scale == 1.0 {
        return absolute;
    }
    let mut value = f32r(absolute / scale);
    if absolute == absolute.floor() && f32r(value * scale) < absolute {
        value = next_f32(value);
    }
    value
}

/// Largest candidate in [low, high] that fits (low when none does), for fitting sizes that form a prefix of the range. A
/// range without a finite end (high inf or NaN: a box or UIScale of 0 / NaN divided through) is not searched: low.
pub fn largest_fitting(low: f64, high: f64, mut fits: impl FnMut(f64) -> bool) -> f64 {
    if high <= low || fits(high) {
        return lmax(high, low);
    }
    let (mut good, mut bad) = (low - 1.0, high);
    while bad - good > 1.0 && bad - good < f64::INFINITY {
        let middle = ((good + bad) / 2.0).floor();
        if fits(middle) {
            good = middle;
        } else {
            bad = middle;
        }
    }
    lmax(good, low)
}

/// The text rich-text markup shows: the tags left out and the five escapes read (`&lt;` `&gt;` `&quot;` `&apos;`
/// `&amp;`). Markup that is not a tag (a `<` without its `>`) stays as it is.
fn rich_content(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['<', '&']) {
        shown.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('<') {
            match rest.find('>') {
                Some(end) => rest = &rest[end + 1..],
                None => {
                    shown.push_str(rest);
                    rest = "";
                }
            }
            continue;
        }
        let escape = [("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&apos;", '\''), ("&amp;", '&')].into_iter().find(|(name, _)| rest.starts_with(name));
        match escape {
            Some((name, character)) => {
                shown.push(character);
                rest = &rest[name.len()..];
            }
            None => {
                shown.push('&');
                rest = &rest[1..];
            }
        }
    }
    shown.push_str(rest);
    shown
}

/// r-engine's [`TextLayouter`]: the text measured with Studio's per-font advances (crate::text_measure), as
/// TextService:GetTextSize measures it, so TextBounds and the sizes text gives are those of a client to within that
/// measurement's error (whole-pixel advances fitted per character; a line `floor(ratio x size)` tall). TextScaled takes
/// the largest whole size whose text fits the box; a UITextSizeConstraint bounds the size; LineHeight spaces the lines
/// apart; rich text is measured as the text its markup shows. Truncation leaves TextBounds as they are.
pub struct StudioText;

impl TextLayouter for StudioText {
    fn layout_text(&self, _engine: &Engine, object: &TextObject, width: f64, height: f64, scale: f64, dpi: f64, auto_width: bool) -> TextMeasure {
        let table = crate::text_measure::face_table(object.family, object.weight, object.style);
        let raw = String::from_utf8_lossy(object.text);
        let text = if object.rich { rich_content(&raw) } else { raw.into_owned() };
        let wrapped = object.wrapped && !auto_width;
        // (logical px at the UIScale'd size, as a client measures: the box in float32)
        let box_w = if auto_width { f64::INFINITY } else { f32r(width * scale) };
        let box_h = f32r(height * scale);
        let limit = if wrapped { box_w } else { f64::INFINITY };
        let line_height = if object.line_height > 0.0 { object.line_height } else { 1.0 };
        // (LineHeight spaces the lines apart, the last one as tall as the text: three lines of 16 at 1.5 are 64, measured)
        let measure = |size: f64| {
            let (w, h) = crate::text_measure::measure(table, &text, size, limit);
            if line_height == 1.0 {
                return (w, h);
            }
            let line = crate::text_measure::measure(table, "", size, f64::INFINITY).1;
            let lines = if line > 0.0 { (h / line).round() } else { 0.0 };
            (w, if lines > 0.0 { line + (lines - 1.0) * (line * line_height + 1e-6).floor() } else { h })
        };
        let bounded = object.constraint.map(|constraint| (lmax(constraint.min_text_size.floor(), 1.0), lmax(constraint.max_text_size.floor(), 1.0)));
        // (the size in logical px the text is laid out at: floor(TextSize x UIScale), TextScaled's pick, or a constraint's bound)
        let effective = if object.scaled {
            let low = bounded.map_or_else(|| lmax((f32r(scale) + 1e-9).floor(), 1.0), |(low, _)| low);
            let high = bounded.map_or_else(|| lmax((f32r(100.0 * scale) + 1e-9).floor(), 1.0), |(low, high)| lmax(high, low));
            let fits = |size: f64| {
                let (w, h) = measure(size);
                w <= box_w + 1e-6 && h <= box_h + 1e-6
            };
            let picked = largest_fitting(low, lmax(high, low), fits);
            if picked < 3.0 && bounded.is_none() { 1.0 } else { picked }
        } else {
            let effective = lmax((f32r(clamp(object.text_size.floor(), 1.0, 100.0) * scale) + 1e-9).floor(), 1.0);
            match bounded {
                Some((low, high)) => clamp(effective, low, lmax(high, low)),
                None => effective,
            }
        };
        let (exact_x, exact_y) = measure(effective);
        let (absolute_x, absolute_y) = (text_bounds(exact_x), text_bounds(exact_y));
        let text_size = if object.scaled || bounded.is_some() { effective / scale } else { object.text_size };
        TextMeasure {
            text_size,
            pixel_scale: dpi * scale,
            absolute_x,
            absolute_y,
            bounds_x: local_bounds(absolute_x, scale),
            bounds_y: local_bounds(absolute_y, scale),
            fit_x: local_bounds(exact_x, scale),
            fit_y: local_bounds(exact_y, scale),
            layout_fits: !wrapped || exact_x <= box_w + 1e-6,
            width: exact_x * dpi,
            rich: object.rich,
            last_run: 0.0,
            key: 0,
            drawn: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_content_drops_tags_and_reads_escapes() {
        assert_eq!(rich_content("<b>Bold</b> and <font color=\"#ff0000\">red</font>"), "Bold and red");
        assert_eq!(rich_content("a &lt; b &amp;&amp; c &gt; d"), "a < b && c > d");
        assert_eq!(rich_content("1 < 2"), "1 < 2");
        assert_eq!(rich_content("&nbsp;"), "&nbsp;");
    }

    #[test]
    fn local_bounds_never_come_back_below_the_bounds() {
        assert_eq!(local_bounds(15.0, 1.0), 15.0);
        for (bounds, scale) in [(15.0, 0.885), (31.0, 1.3), (7.0, 0.625)] {
            let local = local_bounds(bounds, scale);
            assert!(f32r(local * scale) >= bounds, "{bounds} at {scale}: {local}");
        }
    }

    #[test]
    fn largest_fitting_finds_the_prefixs_end() {
        assert_eq!(largest_fitting(1.0, 100.0, |size| size <= 37.0), 37.0);
        assert_eq!(largest_fitting(1.0, 100.0, |_| false), 1.0);
        assert_eq!(largest_fitting(1.0, 100.0, |_| true), 100.0);
        assert_eq!(largest_fitting(5.0, f64::INFINITY, |size| size <= 9.0), 5.0);
    }
}
