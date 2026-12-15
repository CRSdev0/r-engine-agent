//! What rich text markup leaves of a text: a TextLabel's, TextButton's or TextBox's ContentText (`content`). The markup is
//! read as a 0.747 client reads it (138 cases read back as each label's ContentText, the same cases as r-interface's rich
//! text parser, which formats the runs this only joins): XML's syntax, every tag closed by its own name or `/>`, known
//! attributes' values parsed, entities and `<br/>` replaced, comments dropped; markup the client rejects shows its source.

use std::borrow::Cow;

use super::num::c_isspace;
use crate::{InstanceId, K, NameId, Reflection, State, value::Value};

fn entity(name: &[u8]) -> Option<u8> {
    Some(match name {
        b"lt" => b'<',
        b"gt" => b'>',
        b"amp" => b'&',
        b"quot" => b'"',
        b"apos" => b'\'',
        _ => return None,
    })
}

/// A numeric character reference's byte: `&#66;` and `&#x42;` are "B". Measured (a 0.747 client): the client keeps the
/// number's low byte only (`&#9731;` is the control character 0x03, not a snowman), and a reference that is not a number
/// (`&#xZZ;`) stays as it is written.
fn numeric_entity(text: &[u8]) -> Option<u8> {
    let (digits, radix) = match text.strip_prefix(b"#")? {
        [b'x', rest @ ..] => (rest, 16),
        rest => (rest, 10),
    };
    if digits.is_empty() || !digits.iter().all(|&byte| (byte as char).is_digit(radix)) {
        return None;
    }
    let value = digits.iter().fold(0u32, |value, &byte| value.wrapping_mul(radix).wrapping_add((byte as char).to_digit(radix).unwrap()));
    Some(value as u8)
}

/// Known entities and numeric references replaced, others kept as written
fn unescape(text: &[u8], out: &mut Vec<u8>) {
    let mut index = 0;
    while index < text.len() {
        if text[index] == b'&' {
            if let Some(length) = text[index + 1..].iter().take(12).position(|&byte| byte == b';')
                && let Some(byte) = numeric_entity(&text[index + 1..index + 1 + length])
            {
                out.push(byte);
                index += length + 2;
                continue;
            }
            let start = index + 1;
            let mut end = start;
            while end < text.len() && text[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end > start && end < text.len() && text[end] == b';' {
                match entity(&text[start..end]) {
                    Some(replacement) => out.push(replacement),
                    None => out.extend_from_slice(&text[index..=end]),
                }
                index = end + 1;
                continue;
            }
        }
        out.push(text[index]);
        index += 1;
    }
}

/// XML's white space (a vertical tab is none: `<b\v>` makes the source show raw)
fn is_markup_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// XML's NameStartChar, bytewise: a letter, `_`, `:` or any non-ASCII byte (`<_x>`, `<a:b>`, `<é>` are tags; `<1>`,
/// `< b>` and `<>` are none)
fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b':' || byte >= 0x80
}

/// XML's NameChar, bytewise (`<foo-bar>`, `<foo.bar>`, `<f1>`; `<foo$>` is no tag)
fn is_name_char(byte: u8) -> bool {
    is_name_start(byte) || byte.is_ascii_digit() || byte == b'-' || byte == b'.'
}

/// One tag of rich text markup
struct Tag<'s> {
    closing: bool,
    self_closing: bool,
    name: &'s [u8],
    /// `name="value"` / `name='value'` pairs in source order; a repeated name keeps its first value
    attributes: Vec<(&'s [u8], &'s [u8])>,
    /// The index after the tag's `>`
    end: usize,
}

/// The tag at `source[start]` (a `<`), or None where the `<` starts no well-formed tag. Measured: a name follows the `<` or
/// `</` at once; a closing tag holds its name and white space only (`</b x="1">`, `</b/>` show raw); attributes are white-space
/// separated `name="value"` or `name='value'` (no value, no quotes, an open quote or none between two show raw), `=` may have
/// white space around it, and a quoted value may hold `>`; `/>` closes an empty tag (`<br/ >` shows raw).
fn read_tag(source: &[u8], start: usize) -> Option<Tag<'_>> {
    let at = |index: usize| source.get(index).copied();
    let mut index = start + 1;
    let closing = at(index) == Some(b'/');
    if closing {
        index += 1;
    }
    let name_start = index;
    if !at(index).is_some_and(is_name_start) {
        return None;
    }
    while at(index).is_some_and(is_name_char) {
        index += 1;
    }
    let name = &source[name_start..index];
    let mut attributes: Vec<(&[u8], &[u8])> = Vec::new();
    loop {
        let space_start = index;
        while at(index).is_some_and(is_markup_space) {
            index += 1;
        }
        match at(index)? {
            b'>' => return Some(Tag { closing, self_closing: false, name, attributes, end: index + 1 }),
            b'/' if !closing && at(index + 1) == Some(b'>') => return Some(Tag { closing, self_closing: true, name, attributes, end: index + 2 }),
            byte if !closing && index > space_start && is_name_start(byte) => {
                let key_start = index;
                while at(index).is_some_and(is_name_char) {
                    index += 1;
                }
                let key = &source[key_start..index];
                while at(index).is_some_and(is_markup_space) {
                    index += 1;
                }
                if at(index)? != b'=' {
                    return None;
                }
                index += 1;
                while at(index).is_some_and(is_markup_space) {
                    index += 1;
                }
                let quote = at(index).filter(|&byte| byte == b'"' || byte == b'\'')?;
                let value_start = index + 1;
                let value_end = value_start + source[value_start..].iter().position(|&byte| byte == quote)?;
                if !attributes.iter().any(|(existing, _)| *existing == key) {
                    attributes.push((key, &source[value_start..value_end]));
                }
                index = value_end + 1;
            }
            _ => return None,
        }
    }
}

/// An attribute's value by its exact name (`<font SIZE="30">` sets no size)
fn attribute<'s>(attributes: &[(&'s [u8], &'s [u8])], name: &[u8]) -> Option<&'s [u8]> {
    attributes.iter().find(|(key, _)| *key == name).map(|(_, value)| *value)
}

fn trimmed(value: &[u8]) -> Option<&str> {
    Some(std::str::from_utf8(value).ok()?.trim_matches(|c: char| c.is_ascii() && is_markup_space(c as u8)))
}

/// A whole number attribute value as a client takes it (`<font size>`): white space around it and a minus sign, no plus sign,
/// fraction, exponent, hex or unit (" 30", "30 ", "-5"; not "+30", "22.5", "1e1", "0x1E", "30px" or "")
fn whole_value(value: &[u8]) -> bool {
    let Some(text) = trimmed(value) else { return false };
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// A number attribute value (`transparency`, `thickness`, `weight`): as [`whole_value`] with a decimal fraction (".5", "0.5 ")
fn number_value(value: &[u8]) -> bool {
    let Some(text) = trimmed(value) else { return false };
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    !(whole.is_empty() && fraction.is_empty()) && digits(whole) && digits(fraction) && !(unsigned.ends_with('.') && whole.is_empty())
}

/// A colour attribute value: "#rrggbb", "#rgb" or "rgb(r, g, b)", the whole value ("FF0000", "red", "x rgb(1,2,3)", "rgb(1,2)"
/// and "" show raw)
fn color_value(value: &[u8]) -> bool {
    if let Some(hex) = value.strip_prefix(b"#") {
        return hex.iter().all(|byte| byte.is_ascii_hexdigit()) && matches!(hex.len(), 3 | 6);
    }
    // "rgb%(%s*(%d+)%s*,%s*(%d+)%s*,%s*(%d+)%s*%)"
    let Some(rest) = value.strip_prefix(b"rgb(") else { return false };
    let mut cursor = 0;
    for index in 0..3 {
        while cursor < rest.len() && c_isspace(rest[cursor]) {
            cursor += 1;
        }
        let digits_start = cursor;
        while cursor < rest.len() && rest[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == digits_start {
            return false;
        }
        while cursor < rest.len() && c_isspace(rest[cursor]) {
            cursor += 1;
        }
        let terminator = if index < 2 { b',' } else { b')' };
        if cursor >= rest.len() || rest[cursor] != terminator {
            return false;
        }
        cursor += 1;
    }
    cursor == rest.len()
}

fn weight_keyword(name: &[u8]) -> bool {
    matches!(
        name.to_ascii_lowercase().as_slice(),
        b"thin" | b"extralight" | b"light" | b"regular" | b"medium" | b"semibold" | b"bold" | b"extrabold" | b"heavy"
    )
}

/// Whether a known tag's attributes parse. `face_known` answers for a `<font face>`: an Enum.Font name or a family file a
/// client has (anything else shows raw).
fn attributes_parse(name: &[u8], attributes: &[(&[u8], &[u8])], face_known: &dyn Fn(&str) -> bool) -> bool {
    let check = |key: &[u8], parse: fn(&[u8]) -> bool| attribute(attributes, key).is_none_or(parse);
    match name {
        b"font" => {
            check(b"color", color_value)
                && check(b"size", whole_value)
                && attribute(attributes, b"face").is_none_or(|face| face_known(&String::from_utf8_lossy(face)))
                && check(b"weight", |weight| number_value(weight) || weight_keyword(weight))
                && check(b"transparency", number_value)
        }
        b"stroke" => {
            let joins = attribute(attributes, b"joins").unwrap_or(b"round");
            matches!(joins.to_ascii_lowercase().as_slice(), b"round" | b"bevel" | b"miter")
                && check(b"color", color_value)
                && check(b"thickness", number_value)
                && check(b"transparency", number_value)
        }
        b"mark" => check(b"color", color_value) && check(b"transparency", number_value),
        _ => true,
    }
}

const KNOWN_TAGS: [&[u8]; 12] = [b"b", b"i", b"u", b"s", b"font", b"stroke", b"mark", b"uc", b"uppercase", b"sc", b"smallcaps", b"br"];

/// The text rich markup `source` shows (ContentText), or None where a client rejects the markup and shows the source. Measured
/// (a 0.747 client, 138 cases): every tag, known or not, needs its closing tag of exactly the same name (case and all: `<B>AW</b>`
/// shows raw), or `/>`; an unclosed, stray or crossed tag shows raw. Other names than the known lowercase ones (`<foo>`, `<B>`,
/// `<UC>`) are dropped with their text kept; `<uc>` and `<sc>` do not change it. `<br>` without its slash is a tag like any
/// other (`A<br>V` shows raw, `A<br>V</br>` breaks the line once). A `<` that starts no tag (`A < V`, `<1>`, `<>`, a `<` at the
/// end) and an unclosed comment show raw; a lone `>` and an unknown entity are text. A known attribute's value must parse
/// (`<font size="30px">`, `color="red"`, `transparency="x"`, stroke `joins="zzz"` show raw); attributes are matched by exact
/// name, unknown ones are ignored, and so is an unknown `<font family>` where an unknown `<font face>` shows raw.
pub fn content(source: &[u8], face_known: &dyn Fn(&str) -> bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(source.len());
    let mut stack: Vec<&[u8]> = Vec::new();
    // (the text between two tags, a comment's both sides joined, unescaped as one at the next tag: r-interface's runs)
    let mut text: Vec<u8> = Vec::new();
    let mut index = 0;
    let find = |needle: &[u8], from: usize| source.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|found| found + from);
    while index < source.len() {
        if source[index] != b'<' {
            text.push(source[index]);
            index += 1;
            continue;
        }
        if source[index..].starts_with(b"<!--") {
            index = find(b"-->", index + 4)? + 3;
            continue;
        }
        let tag = read_tag(source, index)?;
        unescape(&text, &mut out);
        text.clear();
        index = tag.end;
        if tag.closing {
            if stack.pop()? != tag.name {
                return None;
            }
            continue;
        }
        if tag.name == b"br" {
            out.push(b'\n');
        }
        if tag.self_closing {
            continue;
        }
        if KNOWN_TAGS.contains(&tag.name) && !attributes_parse(tag.name, &tag.attributes, face_known) {
            return None;
        }
        stack.push(tag.name);
    }
    unescape(&text, &mut out);
    stack.is_empty().then_some(out)
}

/// Whether a client takes `face` in a `<font face>`: an Enum.Font name, or a family a client has a file of (its name without white
/// space, `rbxasset://fonts/families/<name>.json`, read as a client reads the path)
fn face_known(reflection: &Reflection, face: &str) -> bool {
    if reflection.font_enum_faces.contains_key(face) {
        return true;
    }
    let compact: String = face.chars().filter(|&ch| !(ch.is_ascii() && c_isspace(ch as u8))).collect();
    crate::text_measure::has_family_file(&format!("rbxasset://fonts/families/{compact}.json"))
}

/// What a text object with Text `text` shows: its Text where RichText is off or the markup does not parse, else [`content`]
pub fn shown<'a>(reflection: &Reflection, text: &'a [u8], rich: bool) -> Cow<'a, [u8]> {
    if !rich || !text.iter().any(|&byte| byte == b'<' || byte == b'&') {
        return Cow::Borrowed(text);
    }
    match content(text, &|face| face_known(reflection, face)) {
        Some(shown) => Cow::Owned(shown),
        None => Cow::Borrowed(text),
    }
}

fn text_of(value: Option<&Value>) -> &[u8] {
    value.and_then(Value::as_str).map_or(&[], |text| text.as_bytes())
}

/// A TextLabel's, TextButton's or TextBox's ContentText as it is now: its Text as [`shown`] (measured in a 0.747 client and its
/// server, tools/parity/probes/content_text.luau: at once after a write of Text or RichText, in the DataModel or not, focused
/// or not; a TextBox's PlaceholderText takes no part)
pub fn content_text(state: &State, reflection: &Reflection, id: InstanceId) -> Vec<u8> {
    let text = text_of(state.dom.raw_get(id, K::Text as NameId));
    let rich = matches!(state.dom.raw_get(id, K::RichText as NameId), Some(Value::Bool(true)));
    shown(reflection, text, rich).into_owned()
}

/// A text object's Text changed: its ContentText's Changed and property signal, after Text's, whether or not what it shows changed
/// (`<u>Hi</u>` to `<b>Hi</b>` fires them); a write of RichText changes ContentText without them (measured, content_text.luau)
pub(crate) fn text_changed(state: &mut State, reflection: &Reflection, id: InstanceId) {
    let class = state.dom.at(id).class;
    if reflection.class_property(class, K::ContentText as NameId).is_some() {
        crate::instance::fire_computed_changed(state, reflection, id, K::ContentText as NameId);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(source: &str) -> String {
        let known = |face: &str| matches!(face, "Arial" | "Gotham" | "GothamBold" | "Montserrat");
        String::from_utf8_lossy(&content(source.as_bytes(), &known).unwrap_or_else(|| source.as_bytes().to_vec())).into_owned()
    }

    /// What a 0.747 client shows of rich markup (each label's ContentText): the raw source where it rejects the markup, else
    /// the text without its tags. r-interface's rich text parser holds the same cases.
    #[test]
    fn markup_a_client_rejects_shows_its_source() {
        let cases: &[(&str, &str)] = &[
            ("A<foo>W<foo>A", "A<foo>W<foo>A"),
            ("A<foo>W</foo>A", "AWA"),
            ("A<foo/>W", "AW"),
            ("A</foo>W", "A</foo>W"),
            ("<b>A<foo>W</b>A</foo>", "<b>A<foo>W</b>A</foo>"),
            ("<foo x=\"1\">AW</foo>", "AW"),
            ("<FOO>AW</foo>", "<FOO>AW</foo>"),
            ("<b>A<foo>W</foo></b>", "AW"),
            ("<foo>A<bar>W</bar></foo>", "AW"),
            ("A<foo>W", "A<foo>W"),
            ("<foo>", "<foo>"),
            ("A<b>W<foo></b>", "A<b>W<foo></b>"),
            ("A<foo>W</bar>", "A<foo>W</bar>"),
            ("A<foo-bar>W</foo-bar>", "AW"),
            ("A<foo>W</foo >", "AW"),
            ("A<foo>W<foo>A<foo>W<foo>A<foo>T<foo>o<foo>", "A<foo>W<foo>A<foo>W<foo>A<foo>T<foo>o<foo>"),
            ("A<foo x=\"1\"/>W", "AW"),
            ("<foo><foo>A</foo></foo>", "A"),
            ("<b>A</b></foo>", "<b>A</b></foo>"),
            ("<foo x=\">\">A</foo>", "A"),
            ("A<foo />W", "AW"),
            ("<b>A<i>W</b></i>", "<b>A<i>W</b></i>"),
            ("<b>AW", "<b>AW"),
            ("A</b>W", "A</b>W"),
            ("<B>AW</b>", "<B>AW</b>"),
            ("A<b>W</B>", "A<b>W</B>"),
            ("A<b/>W", "AW"),
            ("A<i/>W</i>", "A<i/>W</i>"),
            ("A<b>W</b></b>", "A<b>W</b></b>"),
            ("<B>AW</B>", "AW"),
            ("<FONT size=\"30\">AW</FONT>", "AW"),
            ("<UC>av</UC>", "av"),
            ("<uc>av</uc>", "av"),
            ("<sc>Av</SC>", "<sc>Av</SC>"),
            ("<font>AW</font>", "AW"),
            ("A<b >W</b >", "AW"),
            ("<font size=\"30\">A</font >", "A"),
            ("<font size=\"30\">A", "<font size=\"30\">A"),
            ("<b>AW</b>", "AW"),
            ("AW", "AW"),
            ("A<br/>W", "A\nW"),
            ("A<br>W", "A<br>W"),
            ("A<br>W</br>", "A\nW"),
            ("A<br />W", "A\nW"),
            ("A<br/ >W", "A<br/ >W"),
            ("A<br x=\"1\"/>W", "A\nW"),
            ("<b>A<br>W</b>", "<b>A<br>W</b>"),
            ("A < W", "A < W"),
            ("<b>A</b><1>", "<b>A</b><1>"),
            ("<b>A</b><1>W</1>", "<b>A</b><1>W</1>"),
            ("<b>A</b>< b>", "<b>A</b>< b>"),
            ("<b>A</b><>", "<b>A</b><>"),
            ("<b>A</b> < W", "<b>A</b> < W"),
            ("<b>A</b><", "<b>A</b><"),
            ("<b>A</b>>", "A>"),
            ("<b>A</b><foo", "<b>A</b><foo"),
            ("<b>A</b></>", "<b>A</b></>"),
            ("<b>A</b>1<2", "<b>A</b>1<2"),
            ("A<>W", "A<>W"),
            ("A<1>W</1>", "A<1>W</1>"),
            ("A< b>W</ b>", "A< b>W</ b>"),
            ("<b>A</b>&foo;", "A&foo;"),
            ("&foo;AW", "&foo;AW"),
            ("A<!--x-->W", "AW"),
            ("A<!--x W", "A<!--x W"),
            ("<b>A</b><!--x", "<b>A</b><!--x"),
            ("<foo>A<!--x-->W</foo>", "AW"),
            ("<foo-bar>W</foo>", "<foo-bar>W</foo>"),
            ("<foo.bar>W</foo.bar>", "W"),
            ("<foo_bar>W</foo_bar>", "W"),
            ("<f1>W</f1>", "W"),
            ("<b>A</b><_x>W</_x>", "AW"),
            ("<b>A</b><a:b>W</a:b>", "AW"),
            ("<b>A</b><foo$>W</foo$>", "<b>A</b><foo$>W</foo$>"),
            ("<b>A</b><x->W</x->", "AW"),
            ("<b\t>A</b>W", "AW"),
            ("<b\n>A</b>W", "AW"),
            ("<b>A< /b>W", "<b>A< /b>W"),
            ("<b>A</ b>W", "<b>A</ b>W"),
            ("<b>A</b x=\"1\">W", "<b>A</b x=\"1\">W"),
            ("<b>A</b/>W", "<b>A</b/>W"),
            ("<font size=30>A</font>W", "<font size=30>A</font>W"),
            ("<font size='30'>A</font>W", "AW"),
            ("<b>A</b><foo x='>'>W</foo>", "AW"),
            ("<font size=\"30>A</font>W", "<font size=\"30>A</font>W"),
            ("<b>A</b><foo bar>W</foo>", "<b>A</b><foo bar>W</foo>"),
            ("<b x>A</b>W", "<b x>A</b>W"),
            ("<font size=\"x\">A</font>W", "<font size=\"x\">A</font>W"),
            ("<font size=\"30\"color=\"#FF0000\">A</font>W", "<font size=\"30\"color=\"#FF0000\">A</font>W"),
            ("<font size = \"30\">A</font>W", "AW"),
            ("<b>A</b><foo a-b=\"1\">W</foo>", "AW"),
            ("<font SIZE=\"30\">A</font>W", "AW"),
            ("<font foo=\"1\">A</font>W", "AW"),
            ("<b x=\"1\">A</b>W", "AW"),
            ("<font color=\"zzz\">A</font>W", "<font color=\"zzz\">A</font>W"),
            ("<font color=\"\">A</font>W", "<font color=\"\">A</font>W"),
            ("<font color=\"rgb(1,2)\">A</font>W", "<font color=\"rgb(1,2)\">A</font>W"),
            ("<font color=\"rgb(255, 0, 0)\">A</font>W", "AW"),
            ("<font color=\"FF0000\">A</font>W", "<font color=\"FF0000\">A</font>W"),
            ("<font color=\"#F80\">A</font>W", "AW"),
            ("<font color=\"red\">A</font>W", "<font color=\"red\">A</font>W"),
            ("<font color=\"x rgb(1,2,3)\">A</font>W", "<font color=\"x rgb(1,2,3)\">A</font>W"),
            ("<font transparency=\"x\">A</font>W", "<font transparency=\"x\">A</font>W"),
            ("<font transparency=\".5\">A</font>W", "AW"),
            ("<font transparency=\"0.5 \">A</font>W", "AW"),
            ("<font weight=\"zzz\">A</font>W", "<font weight=\"zzz\">A</font>W"),
            ("<font weight=\"bold\">A</font>W", "AW"),
            ("<font weight=\"Bold\">A</font>W", "AW"),
            ("<font weight=\"700\">A</font>W", "AW"),
            ("<font face=\"Nope\">A</font>W", "<font face=\"Nope\">A</font>W"),
            ("<font face=\"Arial\">A</font>W", "AW"),
            ("<font family=\"rbxasset://fonts/families/Nope.json\">A</font>W", "AW"),
            ("<font size=\"30px\">A</font>W", "<font size=\"30px\">A</font>W"),
            ("<font size=\" 30\">A</font>W", "AW"),
            ("<font size=\"30 \">A</font>W", "AW"),
            ("<font size=\"\">A</font>W", "<font size=\"\">A</font>W"),
            ("<font size=\"1e1\">A</font>W", "<font size=\"1e1\">A</font>W"),
            ("<font size=\"22.5\">A</font>W", "<font size=\"22.5\">A</font>W"),
            ("<font size=\"+30\">A</font>W", "<font size=\"+30\">A</font>W"),
            ("<font size=\"0x1E\">A</font>W", "<font size=\"0x1E\">A</font>W"),
            ("<font size=\"30\" size=\"20\">A</font>W", "AW"),
            ("<stroke thickness=\"x\">A</stroke>W", "<stroke thickness=\"x\">A</stroke>W"),
            ("<stroke color=\"zzz\">A</stroke>W", "<stroke color=\"zzz\">A</stroke>W"),
            ("<stroke transparency=\"x\">A</stroke>W", "<stroke transparency=\"x\">A</stroke>W"),
            ("<stroke joins=\"zzz\">A</stroke>W", "<stroke joins=\"zzz\">A</stroke>W"),
            ("<mark color=\"zzz\">A</mark>W", "<mark color=\"zzz\">A</mark>W"),
            ("<mark transparency=\"x\">A</mark>W", "<mark transparency=\"x\">A</mark>W"),
            ("<b>A</b><é>W</é>", "AW"),
            ("<b>A</b><:x>W</:x>", "AW"),
            ("<b\u{b}>A</b>W", "<b\u{b}>A</b>W"),
            ("<b>A</b\t>W", "AW"),
            ("<b>A</b> & W", "A & W"),
            ("<b>A</b>&amp;", "A&"),
            ("<b>A</b>&#66;", "AB"),
            ("<b>A</b>&#x42;", "AB"),
            ("<b>A</b>&#9731;", "A\u{3}"),
            ("<b>A</b>&#xZZ;", "A&#xZZ;"),
            ("<b>A</b>&lt", "A&lt"),
            ("<b>A</b>&LT;", "A&LT;"),
        ];
        for &(source, expected) in cases {
            assert_eq!(shown(source), expected, "{source:?}");
        }
    }
}
