//! TextService:GetTextSize without a text layer (a host layer, r-interface's, measures with real fonts and replaces this): a script
//! that reads `.X` of it ran into nil in a plain `r-engine run` (a settings window). The answer comes from Studio's own
//! measurements, per Enum.Font (data/text-advances.json, from a text_advances probe): Studio hints its fonts, so a glyph's advance
//! is a whole number of pixels at the size asked and does not scale down from a large size. A least-squares line per character over 23
//! sizes (8-100), `round(a x size + c)` summed over the string, reproduces 76 % of 3,744 sample strings exactly (mean error 0.66 px, 95th
//! percentile 3). A line is `floor(ratio x size)` high (Legacy 1.5, every other font 1.0). FredokaOne at the integer sizes 1-100 is a
//! client's own table (data/fredoka-sizes.json: advances, kerns, ligatures). Lines break as a client breaks them ([`measure`]).
//!
//! TextService:GetTextBoundsAsync (a GetTextBoundsParams: Text, Font, Size, Width, RichText) is the same measurement of a Font face
//! (measured in a playing client, Studio 0.747, tools/parity/probes/text_bounds.luau): the bounds of an Enum.Font face are what
//! GetTextSize answers for it, with Width as the frame's width (none when not above 0), but for SourceSansItalic, which GetTextSize
//! measures upright. Every other face of the family files a client has measures as data/text-faces.json says (tools/text-faces.mjs):
//! as an Enum.Font face, or with a table of its own fitted as data/text-advances.json's are, and so do the faces of the cloud
//! families (Roblox's font catalogue, `rbxassetid://<id>`) data/text-cloud-faces.json lists. A family file a client lacks raises
//! "Temp read failed." once its load is done, and an `rbxassetid://` that is no asset id "Request asset was not found"; any other
//! cloud family and rich text markup are measured as SourceSans and plain text, and reported missing. A client loads a face on its
//! first call, which yields (the faces it starts with do not). A server measures as a client does.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::OnceLock,
};

use mlua::prelude::*;
use serde::Deserialize;

use crate::{
    Engine, K, NameId, Value,
    lua::{Args, Flow, Ret, convert, raise, values},
    scheduler::JobTarget,
    services::{Behaviors, FIRST, method, strings},
    value::FontValue,
};

#[derive(Deserialize)]
struct Font {
    height: f64,
    a: Vec<f64>,
    c: Vec<f64>,
}

fn fonts() -> &'static HashMap<String, Font> {
    static FONTS: OnceLock<HashMap<String, Font>> = OnceLock::new();
    FONTS.get_or_init(|| serde_json::from_slice(include_bytes!("../data/text-advances.json")).expect("data/text-advances.json"))
}

/// FredokaOne, a font games measure their UI with, size by size (data/fredoka-sizes.json, measured in a playing client, Studio 0.747):
/// the advance of each printable ASCII glyph at every integer size `first`.. (a whole number of pixels), a line's height, the kerns
/// of glyph pairs within a text, and the font's ligatures with their kerns. A string's width is its clusters' advances and the
/// kerns between them.
#[derive(Deserialize)]
struct SizedFile {
    first: usize,
    heights: Vec<f64>,
    advances: Vec<Vec<f64>>,
    /// per size: `[first code, second code, kern]` for each pair that moves (whole pixels; a space kerns with nothing). A ligature's
    /// pair holds what the ligature changes: its width is the two advances and that kern.
    kerns: Vec<Vec<(u32, u32, f64)>>,
    /// the pairs the font draws as one glyph, which a line never breaks
    ligatures: Vec<String>,
    /// per size: `[left, right, kern]` between a ligature and a glyph or another ligature (a ligature kerns as a glyph of its own,
    /// not as the letters it joins)
    ligature_kerns: Vec<Vec<(String, String, f64)>>,
}

struct Sized {
    first: usize,
    heights: Vec<f64>,
    advances: Vec<Vec<f64>>,
    /// per size, by cluster ([`Sized::cluster`]): the kern between two clusters next to each other in a text
    kerns: Vec<HashMap<(u32, u32), f64>>,
    ligatures: Vec<(char, char)>,
}

/// A ligature's cluster id: past every char's
const LIGATURE: u32 = 0x11_0000;

impl Sized {
    /// The cluster id of a char or of a ligature named by its two chars
    fn cluster(&self, text: &str) -> u32 {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(one), None) => one as u32,
            (Some(a), Some(b)) => LIGATURE + self.ligatures.iter().position(|&pair| pair == (a, b)).expect("a ligature of data/fredoka-sizes.json") as u32,
            _ => panic!("an empty cluster in data/fredoka-sizes.json"),
        }
    }
}

fn sized() -> &'static Sized {
    static SIZED: OnceLock<Sized> = OnceLock::new();
    SIZED.get_or_init(|| {
        let file: SizedFile = serde_json::from_slice(include_bytes!("../data/fredoka-sizes.json")).expect("data/fredoka-sizes.json");
        let ligatures = file.ligatures.iter().map(|pair| {
            let mut chars = pair.chars();
            (chars.next().expect("a ligature's first char"), chars.next().expect("a ligature's second char"))
        }).collect();
        let mut table = Sized { first: file.first, heights: file.heights, advances: file.advances, kerns: Vec::new(), ligatures };
        let kerns = file
            .kerns
            .iter()
            .zip(&file.ligature_kerns)
            .map(|(pairs, ligature)| {
                let mut kerns: HashMap<(u32, u32), f64> = pairs.iter().map(|&(a, b, kern)| ((a, b), kern)).collect();
                kerns.extend(ligature.iter().map(|(a, b, kern)| ((table.cluster(a), table.cluster(b)), *kern)));
                kerns
            })
            .collect();
        table.kerns = kerns;
        table
    })
}

/// data/text-faces.json (tools/text-faces.mjs, a sweep of every weight and style of the family files a playing client has, Studio
/// 0.747): the family files (`families`), and per family file `"<FontWeight> <FontStyle>"` of a face no Enum.Font names and the
/// Enum.Font face it measures as (`same`), or the table of `tables` it measures with when it measures as none (`own`, which also
/// holds SourceSansItalic's face: the tables hold GetTextSize's upright answer for it). A family without the weight or style asked
/// measures as the face it has that a client picks: Bold (from SemiBold up) or Regular, in the style asked, else the other.
/// data/text-cloud-faces.json is the same for the cloud families measured (`rbxassetid://<id>`, Roblox's font catalogue: `families`),
/// with `cloud`, the faces each has (`"<FontWeight> <FontStyle>"`); a run reads it only when it measures one of them.
#[derive(Deserialize)]
struct FaceFile {
    families: Vec<String>,
    #[serde(default)]
    cloud: HashMap<String, Cloud>,
    same: HashMap<String, HashMap<String, String>>,
    own: HashMap<String, HashMap<String, String>>,
    tables: HashMap<String, Font>,
}

#[derive(Deserialize)]
struct Cloud {
    faces: Vec<String>,
}

/// How a face of a family file measures: with `table`, loading the face `load` when it measures as another (an Enum.Font face's own,
/// `"<family> <weight> <style>"`), else the face asked.
struct Measured {
    table: String,
    load: Option<String>,
}

/// data/text-faces.json (or data/text-cloud-faces.json), and each family's 18 faces (by [`slot`]) as they measure: an Enum.Font face
/// the tables hold with its own table, a `same` face with the one it measures as, an `own` face with its table (SourceSansItalic's
/// too).
struct Faces {
    file: FaceFile,
    families: HashMap<String, [Option<Measured>; 18]>,
}

const WEIGHTS: [&str; 9] = ["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Heavy"];

/// A face's place among its family's 18: FontWeight by FontStyle
fn slot(weight: &str, style: &str) -> Option<usize> {
    let style = match style {
        "Normal" => 0,
        "Italic" => 1,
        _ => return None,
    };
    WEIGHTS.iter().position(|name| *name == weight).map(|weight| weight * 2 + style)
}

fn faces() -> &'static Faces {
    static FACES: OnceLock<Faces> = OnceLock::new();
    FACES.get_or_init(|| index(serde_json::from_slice(include_bytes!("../data/text-faces.json")).expect("data/text-faces.json")))
}

fn cloud_faces() -> &'static Faces {
    static FACES: OnceLock<Faces> = OnceLock::new();
    FACES.get_or_init(|| index(serde_json::from_slice(include_bytes!("../data/text-cloud-faces.json")).expect("data/text-cloud-faces.json")))
}

fn index(file: FaceFile) -> Faces {
    #[derive(Deserialize)]
    struct Enums {
        #[serde(rename = "fromEnum")]
        from_enum: HashMap<String, (String, String, String)>,
    }
    let enums: Enums = serde_json::from_slice(crate::data::FONT_ENUMS).expect("data/font-enums.json");
    let mut families: HashMap<String, [Option<Measured>; 18]> = file.families.iter().map(|family| (family.clone(), Default::default())).collect();
    let mut put = |family: &str, face: Option<usize>, measured: Measured| {
        if let (Some(slots), Some(face)) = (families.get_mut(family), face) {
            slots[face] = Some(measured);
        }
    };
    // (a face two Enum.Font names share measures as the first by name: put last)
    let mut named: Vec<_> = enums.from_enum.iter().filter(|(name, _)| fonts().contains_key(name.as_str())).collect();
    named.sort_by(|a, b| b.0.cmp(a.0));
    for (name, (family, weight, style)) in named {
        put(family, slot(weight, style), Measured { table: name.clone(), load: None });
    }
    for (family, faces) in &file.same {
        for (face, name) in faces {
            let load = enums.from_enum.get(name).map(|(family, weight, style)| format!("{family} {weight} {style}"));
            let (weight, style) = face.split_once(' ').unwrap_or_default();
            put(family, slot(weight, style), Measured { table: name.clone(), load });
        }
    }
    for (family, faces) in &file.own {
        for (face, name) in faces {
            let (weight, style) = face.split_once(' ').unwrap_or_default();
            put(family, slot(weight, style), Measured { table: name.clone(), load: None });
        }
    }
    Faces { file, families }
}

/// How GetTextBoundsAsync measures a Font face: with the table `table` (an Enum.Font face's, or one of data/text-faces.json's), or
/// `Err` with what its load raises once done (a family file a client does not have, an `rbxasset://` path or no scheme: "Temp read
/// failed."; an `rbxassetid://` that is no asset id: "Request asset was not found"); `exact` unless it is a cloud family
/// data/text-cloud-faces.json does not list, which this engine cannot download (measured as SourceSans), and `load`, the face the
/// client loads for it.
pub struct Face {
    pub table: Result<&'static str, &'static str>,
    pub exact: bool,
    pub load: String,
}

pub fn face(engine: &Engine, font: &FontValue) -> Face {
    let reflection = &engine.reflection;
    let named = font.family.to_str_lossy();
    face_named(&named, &reflection.enum_item_info(font.weight).name, &reflection.enum_item_info(font.style).name)
}

/// The table [`measure`] reads for a FontFace as the GUI layout gives it (gui::text: its family, numeric weight and "normal" /
/// "italic"): [`face`]'s, and SourceSans's where that face's load fails.
pub fn face_table(family: &str, weight: f64, style: &str) -> &'static str {
    let weight = WEIGHTS[((weight / 100.0).round().clamp(1.0, 9.0) as usize) - 1];
    let style = if style.eq_ignore_ascii_case("italic") { "Italic" } else { "Normal" };
    face_named(family, weight, style).table.unwrap_or("SourceSans")
}

/// [`face`] of a family and its weight and style names
fn face_named(named: &str, weight: &str, style: &str) -> Face {
    let own = || format!("{named} {weight} {style}");
    match cloud_id(named) {
        Some(CloudId::Asset(id, load)) => {
            let family = format!("rbxassetid://{id}");
            let (Some(slots), Some(cloud)) = (cloud_faces().families.get(&family), cloud_faces().file.cloud.get(&family)) else {
                return Face { table: Ok("SourceSans"), exact: false, load: format!("{load} {weight} {style}") };
            };
            // (the face a client picks for a weight or style the family lacks is the one it loads: measured, a call of it waits
            // for no load once that face has one)
            let load = match picked(&cloud.faces, weight, style) {
                Some(face) => format!("{load} {face}"),
                None => format!("{load} {weight} {style}"),
            };
            let table = slot(weight, style).and_then(|face| slots[face].as_ref()).map_or("SourceSans", |measured| measured.table.as_str());
            return Face { table: Ok(table), exact: true, load };
        }
        // (the family's load fails: every face of it raises at once after its first call)
        Some(CloudId::NotFound(load)) => return Face { table: Err("Request asset was not found"), exact: true, load },
        Some(CloudId::Unread) => return Face { table: Ok("SourceSans"), exact: false, load: own() },
        None => {}
    }
    let Some((_, slots)) = family_file(named) else {
        return Face { table: Err("Temp read failed."), exact: true, load: own() };
    };
    match slot(weight, style).and_then(|face| slots[face].as_ref()) {
        // (a face measuring as another loads that one: FredokaOne Bold needs no load once FredokaOne has one)
        Some(measured) => Face { table: Ok(&measured.table), exact: true, load: measured.load.clone().unwrap_or_else(own) },
        // (none: data/text-faces.json names every face of a family file)
        None => Face { table: Ok("SourceSans"), exact: false, load: own() },
    }
}

/// A cloud family's face a client measures and loads for a weight and style: the face asked for, else the family's Bold from
/// SemiBold up or its Regular below, in the style asked, else in the other (as every family measures: data/text-faces.json).
fn picked<'a>(faces: &'a [String], weight: &str, style: &str) -> Option<&'a str> {
    let base = if WEIGHTS.iter().position(|name| *name == weight)? >= 5 { "Bold" } else { "Regular" };
    let other = if style == "Italic" { "Normal" } else { "Italic" };
    [(weight, style), (base, style), (base, other), ("Regular", style), ("Regular", other)]
        .into_iter()
        .find_map(|wanted| faces.iter().find(|face| face.split_once(' ') == Some(wanted)))
        .map(String::as_str)
}

/// What a family that is a content id names, as a client reads it (measured, Studio 0.747, 2026-12-03).
enum CloudId {
    /// an asset, and the family its loads are of: the text with spaces around the id dropped (a zero or `+` before the id, a tab or
    /// `&version=` after it, load again), a www.roblox.com/asset URL's `rbxassetid://<id>` (an assetdelivery URL's loads again on a
    /// client, not here)
    Asset(u64, String),
    /// an `rbxassetid://` that is no asset id (none, 0, a sign other than `+`, a fraction, letters, over 19 digits): its load fails
    NotFound(String),
    /// another cloud content id this engine does not read as a family (a web URL without `id=`, `rbxthumb://`)
    Unread,
}

/// A family read as a cloud content id: `rbxassetid://<id>` (the scheme in lower case, at the very start; the id after spaces and a
/// `+`, up to an `&`), or an `http://` or `https://` URL (in any case) with an `id=`. None for another text, which a client reads as
/// a family file's path: another scheme (`foo://`, `RBXASSETID://`), whitespace before it, or none.
fn cloud_id(named: &str) -> Option<CloudId> {
    // (a family file's path, which every Enum.Font face has, is none: one compare per call, no search)
    if named.starts_with("rbxasset://") {
        return None;
    }
    let id = |text: &str| -> Option<u64> {
        let digits = text.split('&').next().unwrap_or_default().trim();
        let digits = digits.strip_prefix('+').unwrap_or(digits);
        if digits.is_empty() || digits.len() > 19 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u64>().ok().filter(|&id| id > 0)
    };
    if let Some(rest) = named.strip_prefix("rbxassetid://") {
        let load = format!("rbxassetid://{}", rest.trim_matches(' '));
        return Some(match id(rest) {
            Some(asset) => CloudId::Asset(asset, load),
            None => CloudId::NotFound(load),
        });
    }
    let scheme = |prefix: &str| named.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix));
    if scheme("http://") || scheme("https://") {
        let Some(at) = named.to_ascii_lowercase().find("id=") else { return Some(CloudId::Unread) };
        let text = named[at + 3..].split('&').next().unwrap_or_default().trim_matches(' ');
        return Some(id(text).map_or(CloudId::Unread, |asset| CloudId::Asset(asset, format!("rbxassetid://{text}"))));
    }
    named.starts_with("rbxthumb://").then_some(CloudId::Unread)
}

/// The family file a family names, and its faces, read as a client reads an `rbxasset://` path on Windows: the file's name in any
/// case, `\` as `/`, empty and `.` parts skipped, `..` a step back, spaces at the end dropped (measured, Studio 0.747:
/// "roboto.json", "Roboto.json ", "../families/Roboto.json", "fonts//families" and "fontsamilies" read Roboto; "RBXASSET://"
/// and "Roboto" raise).
/// Whether a client has the family file `named` names (read as [`family_file`] reads it): rich text's `<font face>` takes one
/// (gui/rich_text.rs)
pub(crate) fn has_family_file(named: &str) -> bool {
    family_file(named).is_some()
}

fn family_file(named: &str) -> Option<(&'static str, &'static [Option<Measured>; 18])> {
    let families = &faces().families;
    if let Some((family, slots)) = families.get_key_value(named) {
        return Some((family, slots));
    }
    let path = named.strip_prefix("rbxasset://")?.trim_end_matches(' ').replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let path = parts.join("/");
    families.iter().find(|(family, _)| family["rbxasset://".len()..].eq_ignore_ascii_case(&path)).map(|(family, slots)| (family.as_str(), slots))
}

/// The faces a playing client has loaded: the Enum.Font faces it starts with (a call from a metamethod, which cannot yield, measured
/// them; every other face raised "thread is not yieldable"), then those calls loaded.
struct LoadedFaces(RefCell<HashSet<String>>);

impl crate::Extension for LoadedFaces {}

const LOADED_AT_START: &[&str] = &["SourceSans", "SourceSansBold", "SourceSansItalic", "SourceSansLight", "SourceSansSemibold", "Arial", "ArialBold", "Arimo", "ArimoBold"];

/// Marks the face `load` loaded; whether it was already.
fn loaded(engine: &Engine, load: &str) -> bool {
    let faces = engine.extension_or_insert_with(|| {
        let faces = &engine.reflection.font_enum_faces;
        LoadedFaces(RefCell::new(LOADED_AT_START.iter().filter_map(|name| faces.get(*name)).map(|(family, weight, style)| format!("{family} {weight} {style}")).collect()))
    });
    !faces.0.borrow_mut().insert(load.to_string())
}

/// The column of FredokaOne's table for `size`, when the font is FredokaOne and the size is a whole number the table covers.
fn column(font: &str, size: f64) -> Option<usize> {
    let table = sized();
    if font != "FredokaOne" || size.fract() != 0.0 || size < table.first as f64 {
        return None;
    }
    let column = size as usize - table.first;
    (column < table.heights.len()).then_some(column)
}

/// The marks that kern with the glyph after them only once a letter came before them in the text: before the text's first letter,
/// a client shapes them apart from it (".T" alone, after a space or a digit or at a paragraph's start is unkerned; "a.T", "a .T",
/// "a1.T" and "a\n.T" kern). They are the only glyphs before a letter that kern.
const MARKS: [char; 4] = ['"', '\'', ',', '.'];

/// Lays `paragraph` out on one line: `pens` gets each cluster's pen position and then the line's end (one more than the clusters),
/// `spaces` whether each cluster is a space. A cluster is a glyph, or one of FredokaOne's ligatures (`column`: its table's size),
/// which a line never breaks; FredokaOne's clusters kern. `lettered`: whether a letter came before, in the text's earlier
/// paragraphs too ([`MARKS`]).
fn shape(font: &Font, column: Option<usize>, paragraph: &str, size: f64, lettered: &mut bool, pens: &mut Vec<f64>, spaces: &mut Vec<bool>) {
    pens.clear();
    spaces.clear();
    let mut pen = 0.0;
    let Some(column) = column else {
        let count = font.a.len() as f64;
        let (mean_a, mean_c) = (font.a.iter().sum::<f64>() / count, font.c.iter().sum::<f64>() / count);
        for character in paragraph.chars() {
            let (a, c) = match (character as u32).checked_sub(32).filter(|index| *index < 95) {
                Some(index) => (font.a[index as usize], font.c[index as usize]),
                None => (mean_a, mean_c),
            };
            pens.push(pen);
            spaces.push(character == ' ');
            pen += (a * size + c + 0.5).floor().max(0.0);
        }
        pens.push(pen);
        return;
    };
    let table = sized();
    let advance = |character: char| match (character as u32).checked_sub(32).filter(|index| *index < 95) {
        Some(index) => table.advances[index as usize][column],
        None => table.advances.iter().map(|row| row[column]).sum::<f64>() / table.advances.len() as f64,
    };
    let kerns = &table.kerns[column];
    let mut chars = paragraph.chars().peekable();
    let mut before: Option<(u32, char)> = None;
    while let Some(character) = chars.next() {
        let ligature = chars.peek().and_then(|&next| table.ligatures.iter().position(|&pair| pair == (character, next)).map(|index| (index, next)));
        let (cluster, width) = match ligature {
            Some((index, next)) => {
                chars.next();
                let kern = kerns.get(&(character as u32, next as u32)).copied().unwrap_or(0.0);
                (LIGATURE + index as u32, advance(character) + advance(next) + kern)
            }
            None => (character as u32, advance(character)),
        };
        if let Some((left, last)) = before && (*lettered || !MARKS.contains(&last)) {
            pen += kerns.get(&(left, cluster)).copied().unwrap_or(0.0);
        }
        pens.push(pen);
        spaces.push(character == ' ');
        pen += width;
        *lettered |= character.is_alphabetic();
        before = Some((cluster, if ligature.is_some() { '\0' } else { character }));
    }
    pens.push(pen);
}

/// (width, height) of `text` at `size` in `font` (an Enum.Font item's name, or a table of data/text-faces.json) inside a frame `limit`
/// wide, as a playing client lays it out (Studio 0.747: 24,000 texts of FredokaOne, and sweeps of SourceSans, GothamBold,
/// Arial and Legacy). Each paragraph
/// (a newline ends one) is laid out on one line, kerned, and broken greedily: a line's width is the distance from its first cluster's
/// pen position to the next line's, so the kern across a break counts on the line before it. A cluster that does not fit goes to the
/// next line, after the spaces before it when the clusters from there to it fit a line of their own (the spaces before the break do
/// not count in the line's width), else right before it (the spaces count: a word wider than the frame breaks between clusters, after
/// what fits on the line it starts on). A paragraph whose first cluster is wider than the frame starts with an empty line. The last
/// line's trailing spaces count when they fit, or when its other clusters do not fit either, or when it holds only spaces.
pub fn measure(font: &str, text: &str, size: f64, limit: f64) -> (f64, f64) {
    let table = fonts();
    let column = column(font, size);
    // (a face's table only when no Enum.Font's has the name, a cloud face's only when no family file's has it: GetTextSize never
    // parses data/text-faces.json, and a run without a cloud family never parses data/text-cloud-faces.json)
    let Some(font) = table
        .get(font)
        .or_else(|| faces().file.tables.get(font))
        .or_else(|| cloud_faces().file.tables.get(font))
        .or_else(|| table.get("SourceSans"))
    else {
        return (0.0, size);
    };
    let line_height = match column {
        Some(column) => sized().heights[column],
        None => (font.height * size + 1e-6).floor(),
    };
    let (mut pens, mut spaces) = (Vec::new(), Vec::new());
    let mut lettered = false;
    let mut widest: f64 = 0.0;
    let mut lines = 0.0;
    for paragraph in text.split('\n') {
        lines += 1.0;
        shape(font, column, paragraph, size, &mut lettered, &mut pens, &mut spaces);
        let count = spaces.len();
        if count == 0 {
            continue;
        }
        let width = |from: usize, to: usize| pens[to] - pens[from];
        let trimmed = |from: usize, mut to: usize| {
            while to > from && spaces[to - 1] {
                to -= 1;
            }
            width(from, to)
        };
        if !spaces[0] && width(0, 1) > limit {
            lines += 1.0;
        }
        let mut start = 0;
        // (where the line could break: after its last run of spaces)
        let mut opening = 0;
        for (index, &space) in spaces.iter().enumerate().take(count) {
            if space {
                opening = index + 1;
                continue;
            }
            if index > start && width(start, index + 1) > limit {
                if opening > start && width(opening, index + 1) <= limit {
                    widest = widest.max(trimmed(start, opening));
                    start = opening;
                } else {
                    widest = widest.max(width(start, index));
                    start = index;
                }
                lines += 1.0;
            }
        }
        let (full, content) = (width(start, count), trimmed(start, count));
        let only_spaces = spaces[start..].iter().all(|space| *space);
        widest = widest.max(if full <= limit || content > limit || only_spaces { full } else { content });
    }
    ((widest + 0.5).floor(), lines * line_height)
}

pub fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let reflection = engine.reflection.clone();
    let Some(class) = reflection.class_id("TextService") else { return };
    if let Some(name) = reflection.name_id("GetTextBoundsAsync") {
        behaviors.add_method(class, name, method(get_text_bounds));
    }
    let Some(name) = reflection.name_id("GetTextSize") else { return };
    // (its text read as a client reads a string parameter, on a server too: services::strings)
    behaviors.add_method(class, name, strings(FIRST, method(|lua, engine, _, args| {
        let text = args.string(1).map(|text| text.to_string_lossy()).unwrap_or_default();
        let size = args.number(2).unwrap_or(14.0);
        let font = match convert::from_lua(args.get(3)) {
            Value::EnumItem(item) => engine.reflection.enum_item_info(item).name.to_string(),
            _ => "SourceSans".to_string(),
        };
        let limit = match convert::from_lua(args.get(4)) {
            Value::Vector2(frame) if frame.x > 0.0 => frame.x as f64,
            _ => f64::INFINITY,
        };
        engine.state.borrow().sched.charge(crate::cost::TEXT_MEASURED);
        let (x, y) = measure(&font, &text, size, limit);
        let size = Value::Vector2(rbx_dom_weak::types::Vector2::new(x as f32, y as f32));
        Ok(values([convert::to_lua(lua, engine, &size)?]))
    })));
}

/// TextService:GetTextBoundsAsync (measured in a playing client and a server, Studio 0.747: tools/parity/probes/text_bounds.luau). A
/// server measures as a client does (Studio 0.747 and 0.750, a play session's server with its fonts loaded).
fn get_text_bounds(lua: &Lua, engine: &Rc<Engine>, service: crate::InstanceId, args: &Args) -> Ret {
    // (`TextService.GetTextBoundsAsync(params)`: the params in the service's place)
    if !engine.reflection.is_a(engine.state.borrow().dom.at(service).class, "TextService") {
        return raise("Expected ':' not '.' calling member function GetTextBoundsAsync");
    }
    let params = match args.get(1) {
        LuaValue::Nil => return raise("Argument 1 missing or nil"),
        value => match crate::lua::instance_id(value) {
            Some(params) => params,
            None => return raise("Unable to cast value to Object"),
        },
    };
    let class = engine.state.borrow().dom.at(params).class;
    if !engine.reflection.is_a(class, "GetTextBoundsParams") {
        return raise("Argument 1 is invalid: expected 'GetTextBoundsParams' instance type");
    }
    let (text, font, size, width, rich) = {
        let state = engine.state.borrow();
        let get = |name: NameId| state.dom.raw_get(params, name);
        let text = get(K::Text as NameId).and_then(Value::as_str).map(|text| text.to_str_lossy().into_owned()).unwrap_or_default();
        let font = match get(K::Font as NameId) {
            Some(Value::Font(font)) => (**font).clone(),
            _ => crate::lua::types::font_from_enum(engine, engine.reflection.enum_item("Font", "SourceSans").unwrap_or(0)),
        };
        let size = get(K::Size as NameId).and_then(Value::as_number).unwrap_or(20.0);
        let width = engine.reflection.name_id("Width").and_then(get).and_then(Value::as_number).unwrap_or(0.0);
        (text, font, size, width, matches!(get(K::RichText as NameId), Some(Value::Bool(true))))
    };
    if font.family.as_bytes().is_empty() {
        return raise("Font with empty asset ID passed to TextService:GetTextBoundsAsync()");
    }
    let face = face(engine, &font);
    let table = match face.table {
        Ok(table) => table,
        Err(message) => {
            // A family file the client does not have, or an id that is no asset: its load fails, so the first call raises once the
            // load is done (here at the next resumption point) and every later call at once; a first call that cannot yield raises
            // "thread is not yieldable", and the load goes on (measured, Studio 0.747: text_bounds.luau, and a sweep of 22 family
            // texts)
            if loaded(engine, &face.load) {
                return raise(message);
            }
            let thread = lua.current_thread();
            crate::lua::refuse_unyieldable(&thread, crate::lua::NOT_YIELDABLE)?;
            // (resumed with a protocol error, which the call raises: lua/cfunction.rs rust_continue, lua/raw.rs namecall_continue)
            let failed = Value::String(message.into());
            let raised = vec![Value::Lua(Box::new(crate::lua::signal_marker())), Value::Number(1.0), failed, Value::Number(0.0)];
            engine.state.borrow_mut().sched.defer(JobTarget::Thread(thread), raised);
            return Err(Flow::Yield);
        }
    };
    if !face.exact {
        let missing = format!("GetTextBoundsAsync of {} (a cloud family this engine cannot download; measured as {table})", face.load);
        engine.missing(lua, "TextService", &missing)?;
    }
    if rich && text.contains(['<', '&']) {
        // (rich text needs a host layer's parser: Studio reads the tags, entities and <br/>, and raises on markup that does not parse)
        engine.missing(lua, "TextService", "GetTextBoundsAsync of rich text markup (measured as plain text)")?;
    }
    engine.state.borrow().sched.charge(crate::cost::TEXT_MEASURED);
    // (Size stores 1 to 100, whole: convert::number_for; a value from elsewhere measures within them)
    let size = if size.is_nan() { 1.0 } else { size.trunc().clamp(1.0, 100.0) };
    let limit = if width > 0.0 { width } else { f64::INFINITY };
    let (x, y) = measure(table, &text, size, limit);
    let bounds = Value::Vector2(rbx_dom_weak::types::Vector2::new(x as f32, y as f32));
    if loaded(engine, &face.load) {
        return Ok(values([convert::to_lua(lua, engine, &bounds)?]));
    }
    // The first call of a face waits for it to load (a call that cannot yield raises, and the load goes on: a later call finds it
    // loaded). The client resumes the call when the load is done, which depends on the machine; here at the next resumption point.
    let thread = lua.current_thread();
    crate::lua::refuse_unyieldable(&thread, crate::lua::NOT_YIELDABLE)?;
    engine.state.borrow_mut().sched.defer(JobTarget::Thread(thread), vec![bounds]);
    Err(Flow::Yield)
}

#[cfg(test)]
mod tests {
    use super::{CloudId, WEIGHTS, cloud_faces, cloud_id, faces, family_file, fonts, measure, picked, slot};

    /// data/text-faces.json names only tables it or data/text-advances.json holds, each face of the 45 family files a client has once
    /// (with the Enum.Font faces, all 18), and its own tables by names no Enum.Font has. FredokaOne has one face (every weight and
    /// style measures as it); GothamSSm is Montserrat, whose SemiBold is a face of its own; a weight a family lacks measures as its
    /// Bold (from SemiBold up) or Regular, in the style asked, else the other (SourceSansPro ExtraBold is SourceSansBold, where the
    /// family has Black; GrenzeGotisch has no italic).
    #[test]
    fn text_faces_measure_as_faces_the_tables_hold() {
        let file = &faces().file;
        assert_eq!(file.families.len(), 45);
        for (family, slots) in &faces().families {
            assert!(slots.iter().all(Option::is_some), "{family}");
        }
        for (family, faces) in &file.same {
            for (face, name) in faces {
                assert!(fonts().contains_key(name), "{family} {face}: {name}");
                assert!(!file.own.get(family).is_some_and(|own| own.contains_key(face)), "{family} {face} is in both");
            }
        }
        for (family, faces) in &file.own {
            for (face, name) in faces {
                assert!(file.tables.contains_key(name), "{family} {face}: {name}");
            }
        }
        for family in file.same.keys().chain(file.own.keys()) {
            assert!(file.families.contains(family), "{family}");
        }
        for (name, table) in &file.tables {
            assert!(!fonts().contains_key(name.as_str()), "{name}");
            assert_eq!((table.a.len(), table.c.len()), (95, 95), "{name}");
        }
        let faces = |family: &str| file.same.get(family).map_or(0, |faces| faces.len()) + file.own.get(family).map_or(0, |faces| faces.len());
        assert_eq!(faces("rbxasset://fonts/families/Montserrat.json"), 18);
        let fredoka = &file.same["rbxasset://fonts/families/FredokaOne.json"];
        assert_eq!(fredoka.len(), 17);
        assert!(fredoka.values().all(|name| name == "FredokaOne"));
        let own = |family: &str, face: &str| file.own[&format!("rbxasset://fonts/families/{family}.json")][face].as_str();
        let same = |family: &str, face: &str| file.same[&format!("rbxasset://fonts/families/{family}.json")][face].as_str();
        assert_eq!(own("GothamSSm", "SemiBold Normal"), "GothamSSm SemiBold Normal");
        assert_eq!(own("Montserrat", "SemiBold Normal"), "GothamSSm SemiBold Normal");
        assert_eq!(same("Montserrat", "Bold Normal"), "GothamBold");
        assert_eq!(own("SourceSansPro", "Regular Italic"), "SourceSansPro Regular Italic");
        assert_eq!(same("SourceSansPro", "ExtraBold Normal"), "SourceSansBold");
        assert_eq!(same("SourceSansPro", "Thin Normal"), "SourceSans");
        assert_eq!(own("GrenzeGotisch", "SemiBold Italic"), "GrenzeGotisch Bold Normal");
        assert_eq!(own("Roboto", "Bold Normal"), own("Roboto", "SemiBold Normal"));
    }

    /// A playing client's GetTextBoundsAsync of faces of their own (Studio 0.747, 2026-12-03, two takes alike), each of
    /// which r-engine measured as the nearest Enum.Font face before. Their tables read 6,515 of the 8,928 sample strings exactly, 95 % within
    /// 3 px (as data/text-advances.json reads Studio's: no kerning), and every line's height. `(family, face, text, size, width, height)`.
    const OWN_FACES: &[(&str, &str, &str, f64, f64, f64)] = &[
        ("GothamSSm", "SemiBold Normal", "Hello", 36.0, 82.0, 36.0),
        ("GothamSSm", "SemiBold Normal", "The quick brown fox jumps over the lazy dog", 8.0, 171.0, 8.0),
        ("GothamSSm", "SemiBold Normal", "Join Match", 20.0, 97.0, 20.0),
        ("Montserrat", "SemiBold Normal", "Join Match", 20.0, 97.0, 20.0),
        ("GothamSSm", "Regular Italic", "Hello", 36.0, 78.0, 36.0),
        ("GothamSSm", "Regular Italic", "Join Match", 20.0, 99.0, 20.0),
        ("Roboto", "Bold Normal", "Hello", 20.0, 43.0, 20.0),
        ("Roboto", "Bold Normal", "Level 12 - Wave 30/40", 14.0, 125.0, 14.0),
        ("Roboto", "ExtraBold Normal", "Join Match", 36.0, 160.0, 36.0),
        ("SourceSansPro", "Regular Italic", "Hello", 20.0, 35.0, 20.0),
        ("SourceSansPro", "Regular Italic", "Level 12 - Wave 30/40", 20.0, 142.0, 20.0),
        ("SourceSansPro", "Heavy Normal", "Hello", 36.0, 69.0, 36.0),
        ("SourceSansPro", "Heavy Normal", "Level 12 - Wave 30/40", 14.0, 108.0, 14.0),
        ("SourceSansPro", "Heavy Normal", "Join Match", 20.0, 82.0, 20.0),
        ("BuilderSans", "SemiBold Normal", "Hello", 36.0, 69.0, 36.0),
        ("BuilderSans", "SemiBold Normal", "Join Match", 20.0, 85.0, 20.0),
        ("Nunito", "Bold Normal", "Level 12 - Wave 30/40", 14.0, 120.0, 14.0),
        ("Nunito", "Bold Normal", "Join Match", 20.0, 74.0, 20.0),
    ];

    #[test]
    fn faces_of_their_own_measure_as_a_client_measures_them() {
        let file = &faces().file;
        for &(family, face, text, size, width, height) in OWN_FACES {
            let table = &file.own[&format!("rbxasset://fonts/families/{family}.json")][face];
            let (x, y) = measure(table, text, size, 1e5);
            assert!((x - width).abs() <= 3.0, "{family} {face} {text:?} at {size}: width {x}, a client {width}");
            assert_eq!(y, height, "{family} {face} {text:?} at {size}");
        }
    }

    /// A family file is found as a client reads the path on Windows (Studio 0.747): any case, `\` and `//` as `/`, `..` and the
    /// spaces at the end; not with another scheme's case or without the scheme.
    #[test]
    fn family_files_are_read_as_a_client_reads_their_paths() {
        let roboto = Some("rbxasset://fonts/families/Roboto.json");
        for named in [
            "rbxasset://fonts/families/Roboto.json",
            "rbxasset://fonts/families/roboto.json",
            "rbxasset://fonts/families/ROBOTO.JSON",
            "rbxasset://fonts/families/Roboto.json ",
            "rbxasset://fonts/families/../families/Roboto.json",
            "rbxasset://fonts//families/Roboto.json",
            "rbxasset://fonts\\families\\Roboto.json",
        ] {
            assert_eq!(family_file(named).map(|(family, _)| family), roboto, "{named}");
        }
        for named in [
            "rbxasset://fonts/families/Roboto",
            "RBXASSET://fonts/families/Roboto.json",
            "Roboto",
            "rbxasset://fonts/families/Gotham.json",
            "rbxasset://fonts/families/NoSuchFamily.json",
            "rbxasset://fonts/Roboto-Regular.ttf",
        ] {
            assert!(family_file(named).is_none(), "{named}");
        }
    }

    /// A client's GetTextBoundsAsync of labels in the cloud families a game's UI names (Roblox's font catalogue: Poppins, Prompt,
    /// PT Serif, Rubik, Builder Mono; Studio 0.747, 2026-12-03), which r-engine measured as SourceSans before.
    /// `(id, face, text, size, width)`. Poppins has no kerning (its tables read 1,249 of the sweep's 1,296 samples exactly) and Builder
    /// Mono measures as Code; the others kern (TEXT-KERN), so within 3 px.
    const CLOUD_FACES: &[(u64, &str, &str, f64, f64)] = &[
        (11702779409, "Bold Normal", "Hello world, Level 12", 20.0, 141.0),
        (11702779409, "Bold Italic", "Hello world, Level 12", 20.0, 141.0),
        (11702779409, "ExtraBold Normal", "Wave 30/40", 28.0, 122.0),
        (11702779409, "Medium Normal", "Search", 16.0, 40.0),
        (12187607287, "ExtraBold Normal", "Diamond III", 24.0, 93.0),
        (12187606624, "Bold Normal", "1,234,567", 14.0, 48.0),
        (12187365977, "ExtraBold Normal", "1,234,567", 36.0, 158.0),
        (16658246179, "Regular Normal", "Join Match", 20.0, 100.0),
    ];

    /// The cloud families measured (data/text-cloud-faces.json): every face of each measures with a table data/text-advances.json or
    /// one of the two files holds, a weight or style a family lacks as the face [`picked`] names, which is also the one it loads (two
    /// sweeps alike: Rubik Thin is its Regular, not its Light; PT Serif SemiBold Italic its Bold Italic; Builder Mono has no italic),
    /// and labels measure as a client measures them.
    #[test]
    fn cloud_families_measure_with_their_own_faces() {
        let file = &cloud_faces().file;
        assert_eq!(file.cloud.len(), 5);
        assert_eq!(file.families.len(), 5);
        assert!(faces().file.cloud.is_empty());
        for faces in file.same.values() {
            assert!(faces.values().all(|name| fonts().contains_key(name)));
        }
        for own in file.own.values() {
            assert!(own.values().all(|name| file.tables.contains_key(name) || faces().file.tables.contains_key(name)));
        }
        for (family, cloud) in &file.cloud {
            let slots = &cloud_faces().families[family];
            let table = |weight: &str, style: &str| slots[slot(weight, style).expect("a face")].as_ref().map(|measured| measured.table.as_str());
            for weight in WEIGHTS {
                for style in ["Normal", "Italic"] {
                    let pick = picked(&cloud.faces, weight, style).expect("a face the family has");
                    let (pick_weight, pick_style) = pick.split_once(' ').expect("a weight and a style");
                    assert!(table(weight, style).is_some(), "{family} {weight} {style}");
                    assert_eq!(table(weight, style), table(pick_weight, pick_style), "{family} {weight} {style} measures as {pick}");
                }
            }
        }
        let faces_of = |id: &str| &file.cloud[&format!("rbxassetid://{id}")].faces;
        assert_eq!(picked(faces_of("12187365977"), "Thin", "Normal"), Some("Regular Normal"));
        assert_eq!(picked(faces_of("12187606624"), "SemiBold", "Italic"), Some("Bold Italic"));
        assert_eq!(picked(faces_of("16658246179"), "Heavy", "Italic"), Some("Bold Normal"));
        for &(id, face, text, size, width) in CLOUD_FACES {
            let (weight, style) = face.split_once(' ').expect("a weight and a style");
            let measured = cloud_faces().families[&format!("rbxassetid://{id}")][slot(weight, style).expect("a face")].as_ref().expect("measured");
            let (x, y) = measure(&measured.table, text, size, 1e5);
            let slack = if id == 11702779409 || id == 16658246179 { 0.0 } else { 3.0 };
            assert!((x - width).abs() <= slack, "{id} {face} {text:?} at {size}: width {x}, a client {width}");
            assert_eq!(y, size, "{id} {face} {text:?} at {size}");
        }
    }

    /// A family's content id read as a client reads it (Studio 0.747, 2026-12-03): the asset and the family its loads are
    /// of ("load"), an id that is no asset (its load fails: "Request asset was not found"), a cloud id r-engine does not read as a family,
    /// and a text read as a family file's path (its load fails: "Temp read failed.").
    #[test]
    fn cloud_family_ids_are_read_as_a_client_reads_them() {
        let read = |named: &str| match cloud_id(named) {
            Some(CloudId::Asset(id, load)) => format!("{id} load {load}"),
            Some(CloudId::NotFound(load)) => format!("not found, load {load}"),
            Some(CloudId::Unread) => "unread".to_string(),
            None => "a file".to_string(),
        };
        let poppins = "11702779409 load rbxassetid://11702779409";
        for (named, read_as) in [
            ("rbxassetid://11702779409", poppins),
            ("rbxassetid://11702779409 ", poppins),
            ("rbxassetid:// 11702779409", poppins),
            ("https://www.roblox.com/asset/?id=11702779409", poppins),
            ("HTTPS://www.roblox.com/asset?id=11702779409", poppins),
            ("rbxassetid://011702779409", "11702779409 load rbxassetid://011702779409"),
            ("https://www.roblox.com/asset/?id=011702779409", "11702779409 load rbxassetid://011702779409"),
            ("rbxassetid://+11702779409", "11702779409 load rbxassetid://+11702779409"),
            ("rbxassetid://11702779409\t", "11702779409 load rbxassetid://11702779409\t"),
            ("rbxassetid://11702779409&version=1", "11702779409 load rbxassetid://11702779409&version=1"),
            ("rbxassetid://abc", "not found, load rbxassetid://abc"),
            ("rbxassetid://0", "not found, load rbxassetid://0"),
            ("rbxassetid://", "not found, load rbxassetid://"),
            ("rbxassetid://-5", "not found, load rbxassetid://-5"),
            ("rbxassetid://11702779409.0", "not found, load rbxassetid://11702779409.0"),
            ("rbxassetid://99999999999999999999999", "not found, load rbxassetid://99999999999999999999999"),
            ("rbxthumb://type=Asset&id=11702779409&w=150&h=150", "unread"),
            ("RBXASSETID://11702779409", "a file"),
            ("Rbxassetid://11702779409", "a file"),
            (" rbxassetid://11702779409", "a file"),
            ("foo://11702779409", "a file"),
            ("11702779409", "a file"),
            ("rbxasset://fonts/families/Roboto.json", "a file"),
        ] {
            assert_eq!(read(named), read_as, "{named:?}");
        }
    }

    /// Studio's answers (an empty test place, 2026-10-23, the text_advances probe): single lines at sizes 14 and 20 in an unbounded
    /// frame, and the 62 characters of "The quick brown fox jumps over the lazy dog and keeps running" in frames 40-220 px wide.
    /// `(font, text, size, frame, width, height)`.
    const STUDIO: &[(&str, &str, f64, f64, f64, f64)] = &[
        ("FredokaOne", "Hello", 14.0, 1e5, 31.0, 14.0),
        ("FredokaOne", "Hello", 20.0, 1e5, 43.0, 20.0),
        ("FredokaOne", "WWW", 14.0, 1e5, 36.0, 14.0),
        ("FredokaOne", "iii", 14.0, 1e5, 9.0, 14.0),
        ("FredokaOne", "1,234,567", 20.0, 1e5, 76.0, 20.0),
        ("FredokaOne", "Level 12 - Wave 30/40", 14.0, 1e5, 135.0, 14.0),
        ("SourceSans", "Hello", 14.0, 1e5, 26.0, 14.0),
        ("Legacy", "Hello", 14.0, 1e5, 44.0, 21.0),
        ("Legacy", "Hello", 20.0, 1e5, 62.0, 30.0),
        ("SourceSans", "The quick brown fox jumps over the lazy dog and keeps running", 14.0, 40.0, 40.0, 154.0),
        ("SourceSans", "The quick brown fox jumps over the lazy dog and keeps running", 14.0, 100.0, 98.0, 56.0),
        ("SourceSans", "The quick brown fox jumps over the lazy dog and keeps running", 20.0, 100.0, 82.0, 120.0),
        ("SourceSans", "The quick brown fox jumps over the lazy dog and keeps running", 14.0, 220.0, 216.0, 28.0),
        ("FredokaOne", "The quick brown fox jumps over the lazy dog and keeps running", 20.0, 150.0, 138.0, 80.0),
        ("FredokaOne", "The quick brown fox jumps over the lazy dog and keeps running", 14.0, 100.0, 98.0, 56.0),
        ("GothamBold", "The quick brown fox jumps over the lazy dog and keeps running", 20.0, 220.0, 216.0, 60.0),
        ("SourceSans", "Hello world again and again", 20.0, 100.0, 79.0, 60.0),
    ];

    /// TextService:GetTextSize returned nil without a host's text layer (a script reading `.X` failed: the lobby's settings window); it
    /// answers from Studio's own measurements now. Widths within 3 px (the fit's 95th percentile) and the same number of lines.
    #[test]
    fn text_service_measures_text_as_studio_does() {
        for &(font, text, size, frame, width, height) in STUDIO {
            let (x, y) = measure(font, text, size, frame);
            assert!((x - width).abs() <= 3.0, "{font} {text:?} {size} in {frame}: width {x}, Studio {width}");
            assert_eq!(y, height, "{font} {text:?} {size} in {frame}: height {y}, Studio {height}");
        }
    }

    /// FredokaOne at the integer sizes UI uses, from Studio's own table (data/fredoka-sizes.json, the fredoka_sizes probe in an
    /// empty test place, 2026-10-23; the same in a playing client, 2026-11-27): a glyph's advance is a whole number of pixels and pairs
    /// kern by whole pixels. The per-glyph fit (data/text-advances.json) read 57 % of these samples exactly and was up to 8 px wide on
    /// "The quick brown fox..." at 48; the table read 694 of 704 exactly, the 10 others ("Sett", "All") 1 px off where a ligature (tt,
    /// ll) met a glyph it kerns with as a letter but not as a ligature. `(text, size, width, height)`, all pinned exactly.
    const FREDOKA: &[(&str, f64, f64, f64)] = &[
        ("Hello", 10.0, 22.0, 10.0),
        ("Hello", 13.0, 29.0, 13.0),
        ("Hello", 15.0, 33.0, 15.0),
        ("Hello", 16.0, 35.0, 16.0),
        ("Hello", 24.0, 51.0, 24.0),
        ("Hello", 36.0, 76.0, 36.0),
        ("Hello", 48.0, 100.0, 48.0),
        ("The quick brown fox jumps over the lazy dog", 10.0, 191.0, 10.0),
        ("The quick brown fox jumps over the lazy dog", 13.0, 252.0, 13.0),
        ("The quick brown fox jumps over the lazy dog", 15.0, 284.0, 15.0),
        ("The quick brown fox jumps over the lazy dog", 16.0, 306.0, 16.0),
        ("The quick brown fox jumps over the lazy dog", 24.0, 443.0, 24.0),
        ("The quick brown fox jumps over the lazy dog", 36.0, 662.0, 36.0),
        ("The quick brown fox jumps over the lazy dog", 48.0, 869.0, 48.0),
        ("Level 12 - Wave 30/40", 10.0, 98.0, 10.0),
        ("Level 12 - Wave 30/40", 13.0, 125.0, 13.0),
        ("Level 12 - Wave 30/40", 15.0, 140.0, 15.0),
        ("Level 12 - Wave 30/40", 16.0, 155.0, 16.0),
        ("Level 12 - Wave 30/40", 24.0, 222.0, 24.0),
        ("Level 12 - Wave 30/40", 36.0, 331.0, 36.0),
        ("Level 12 - Wave 30/40", 48.0, 434.0, 48.0),
        ("Wa Yo Ty AV", 10.0, 52.0, 10.0),
        ("Wa Yo Ty AV", 13.0, 71.0, 13.0),
        ("Wa Yo Ty AV", 15.0, 78.0, 15.0),
        ("Wa Yo Ty AV", 16.0, 85.0, 16.0),
        ("Wa Yo Ty AV", 24.0, 123.0, 24.0),
        ("Wa Yo Ty AV", 36.0, 184.0, 36.0),
        ("Wa Yo Ty AV", 48.0, 244.0, 48.0),
        ("Join Match", 10.0, 48.0, 10.0),
        ("Join Match", 13.0, 61.0, 13.0),
        ("Join Match", 15.0, 70.0, 15.0),
        ("Join Match", 16.0, 75.0, 16.0),
        ("Join Match", 24.0, 109.0, 24.0),
        ("Join Match", 36.0, 163.0, 36.0),
        ("Join Match", 48.0, 213.0, 48.0),
        ("Unit Limit: 6/6", 10.0, 61.0, 10.0),
        ("Unit Limit: 6/6", 13.0, 78.0, 13.0),
        ("Unit Limit: 6/6", 15.0, 88.0, 15.0),
        ("Unit Limit: 6/6", 16.0, 97.0, 16.0),
        ("Unit Limit: 6/6", 24.0, 141.0, 24.0),
        ("Unit Limit: 6/6", 36.0, 210.0, 36.0),
        ("Unit Limit: 6/6", 48.0, 275.0, 48.0),
    ];

    /// A playing client's FredokaOne layouts (Studio 0.747, GetTextSize), each one r-engine measured otherwise before:
    /// sizes 1-3 (the table started at 4), ligatures (never broken, kerned as glyphs of their own), the marks before a text's first
    /// letter (unkerned), a word wider than the frame breaking after what fits and never inside a ligature, a line's width up to the
    /// next line's pen position, the empty first line of a frame narrower than the first glyph, and trailing spaces.
    /// `(text, size, frame, width, height)`.
    const CLIENT: &[(&str, f64, f64, f64, f64)] = &[
        ("Hello", 1.0, 1e5, 4.0, 1.0),
        ("The quick brown fox jumps over the lazy dog", 1.0, 1e5, 33.0, 1.0),
        ("Hello", 2.0, 1e5, 6.0, 2.0),
        ("Hello", 3.0, 1e5, 8.0, 3.0),
        ("All", 3.0, 1e5, 5.0, 3.0),
        ("Sett", 3.0, 1e5, 7.0, 3.0),
        ("lll", 20.0, 1e5, 17.0, 20.0),
        ("Alll", 20.0, 1e5, 30.0, 20.0),
        ("affluent", 20.0, 1e5, 68.0, 20.0),
        ("Office", 48.0, 1e5, 117.0, 48.0),
        ("fft", 48.0, 1e5, 51.0, 48.0),
        (".T", 20.0, 1e5, 17.0, 20.0),
        ("..T", 20.0, 1e5, 21.0, 20.0),
        ("1.T", 20.0, 1e5, 24.0, 20.0),
        ("\"A", 48.0, 1e5, 48.0, 48.0),
        ("\"\"A", 20.0, 1e5, 27.0, 20.0),
        (".\"A", 20.0, 1e5, 24.0, 20.0),
        ("(.T", 48.0, 1e5, 56.0, 48.0),
        ("\n.T", 20.0, 1e5, 17.0, 40.0),
        ("Hello", 20.0, 21.0, 21.0, 60.0),
        ("Hello", 20.0, 28.0, 22.0, 40.0),
        ("Hello", 20.0, 33.0, 33.0, 40.0),
        ("Hello", 20.0, 16.0, 12.0, 80.0),
        ("ll", 20.0, 9.0, 11.0, 40.0),
        ("T.T", 20.0, 11.0, 13.0, 40.0),
        ("Wa.", 20.0, 14.0, 16.0, 60.0),
        ("WWWWW", 20.0, 1.0, 17.0, 120.0),
        ("WWWWW", 20.0, 16.0, 17.0, 120.0),
        ("iiiiiiiiii", 20.0, 3.0, 4.0, 220.0),
        ("e", 20.0, 9.0, 10.0, 40.0),
        ("Ho", 20.0, 11.0, 12.0, 60.0),
        ("a b", 20.0, 9.0, 14.0, 60.0),
        ("W i", 20.0, 3.0, 21.0, 60.0),
        ("W i", 20.0, 4.0, 17.0, 60.0),
        ("Hello ", 20.0, 9.0, 14.0, 100.0),
        ("Hello ", 20.0, 10.0, 12.0, 100.0),
        ("Hello ", 20.0, 22.0, 22.0, 40.0),
        ("Hello ", 20.0, 25.0, 25.0, 40.0),
        (" ", 20.0, 1.0, 4.0, 20.0),
        ("  ", 14.0, 3.0, 6.0, 14.0),
        ("  Hello  ", 20.0, 12.0, 12.0, 100.0),
        ("  Hello  ", 20.0, 20.0, 20.0, 80.0),
        ("  Hello  ", 20.0, 30.0, 30.0, 40.0),
        ("ab cd", 20.0, 8.0, 14.0, 100.0),
        ("ab cd", 20.0, 9.0, 10.0, 100.0),
        ("The quick brown fox jumps over the lazy dog and keeps running", 14.0, 1.0, 11.0, 714.0),
        ("The quick brown fox jumps over the lazy dog and keeps running", 14.0, 12.0, 12.0, 616.0),
    ];

    #[test]
    fn fredoka_one_lays_out_as_a_client_does() {
        for &(text, size, frame, width, height) in CLIENT {
            let (x, y) = measure("FredokaOne", text, size, frame);
            assert_eq!((x, y), (width, height), "FredokaOne {text:?} at {size} in {frame}: {x} x {y}, a client {width} x {height}");
        }
        // a letter in an earlier paragraph lets a mark kern: "a\n.T" is 14 wide where "\n.T" is 17
        assert_eq!(measure("FredokaOne", "a\n.T", 20.0, 1e5), (14.0, 40.0));
    }

    /// The table names only ligatures whose pairs it measures, and each size holds every ligature's kerns (the cluster ids resolve).
    #[test]
    fn the_fredoka_table_covers_sizes_1_to_100_with_its_ligatures() {
        let table = super::sized();
        assert_eq!((table.first, table.heights.len()), (1, 100));
        assert!(table.advances.iter().all(|row| row.len() == 100));
        assert_eq!(table.ligatures.iter().map(|(a, b)| format!("{a}{b}")).collect::<Vec<_>>(), ["ff", "fi", "fl", "ft", "jj", "ll", "tt"]);
        assert_eq!(table.heights[..3], [1.0, 2.0, 3.0]);
    }

    #[test]
    fn fredoka_one_is_exact_at_the_sizes_the_game_measures() {
        for &(text, size, width, height) in FREDOKA {
            let (x, y) = measure("FredokaOne", text, size, 1e5);
            assert_eq!((x, y), (width, height), "FredokaOne {text:?} at {size}: {x} x {y}, Studio {width} x {height}");
        }
        // a size the table does not hold (a fraction) falls back to the per-glyph fit
        let (x, _) = measure("FredokaOne", "Hello", 14.5, 1e5);
        assert!((x - 33.0).abs() <= 3.0, "{x}");
    }
}
