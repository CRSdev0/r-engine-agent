//! A Rojo project's `globIgnorePaths`: what a mount of the project leaves out, as `rojo build` 7.6.1 leaves it out (measured
//! against its builds of 100 projects over one tree, 12 of which Rojo refuses beside a project of each kind inside a mounted
//! folder; tests.rs `rojo_glob_ignore_paths_leave_out_what_rojo_leaves_out`):
//!
//! - A glob is matched with the path of each entry a directory lists, a file or a folder, from the project file's folder on
//!   (`src/a.luau`): an entry that matches makes nothing, nor does anything below it. `src/dir` leaves the folder out;
//!   `src/dir/**` and `**/dir/**` leave out what is in it and keep the folder, empty.
//! - Only listed entries are asked about. What Rojo opens by path is still read: a `$path`'s own target (a file or a folder), a
//!   directory's init files, `init.meta.json` and `default.project.json`, and the meta file beside a file.
//! - A project inside the project (a directory's `default.project.json`, a `*.project.json` beside other files or named by a
//!   `$path`) is matched by the outer project's globs and by its own, its own from its own folder on; its globs end with it.
//! - The path is the one Rojo walks, as the `$path`s spell it: `../shared/a.luau` below `"$path": "../shared"`, `src/./a.luau`
//!   below `"src/."`; a `./` in front is dropped. A path that does not start with the project's folder (an absolute `$path`
//!   outside it) is matched by none of its globs.

use std::{path::Path, rc::Rc, sync::Arc};

/// The globs of a project file's `globIgnorePaths` (`list`: its strings, None when it is not a list of strings), or why Rojo
/// refuses the project
pub(crate) fn globs(list: Option<Vec<&str>>) -> Result<Vec<Arc<Glob>>, String> {
    let list = list.ok_or("globIgnorePaths: not a list of strings")?;
    list.into_iter().map(|pattern| Glob::new(pattern).map(Arc::new).map_err(|reason| format!("globIgnorePaths: error parsing glob '{pattern}': {reason}"))).collect()
}

/// [`globs`] of a project file read as JSON; none when it names none
pub(crate) fn project_globs(project: &serde_json::Value) -> Result<Vec<Arc<Glob>>, String> {
    match project.get("globIgnorePaths") {
        Some(list) => globs(list.as_array().and_then(|list| list.iter().map(serde_json::Value::as_str).collect())),
        None => Ok(Vec::new()),
    }
}

/// A glob as a mount meets it below one folder
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IgnoreRule {
    glob: Arc<Glob>,
    /// The folder's path on disk, `/`-separated
    root: String,
    /// The folder's path from the project file's folder on, up to the separator before a name: "", "src/", "../shared/"
    prefix: String,
}

impl IgnoreRule {
    /// The rule of `glob` in the folder of its project file
    pub(crate) fn of_project(glob: Arc<Glob>, folder: &str) -> IgnoreRule {
        IgnoreRule { glob, root: folder.to_string(), prefix: String::new() }
    }

    /// The rule of `glob`, whose project file's folder is `base`, below the folder Rojo reaches as `folder` (the project files'
    /// own spelling); None below a folder whose path does not start with `base`
    pub(crate) fn spelled(glob: Arc<Glob>, base: &Path, folder: &Path) -> Option<IgnoreRule> {
        let entry = folder.join("x");
        let prefix = up_to_name(entry.strip_prefix(base).ok()?);
        Some(IgnoreRule { glob, root: String::new(), prefix })
    }

    /// The rule as it is where its folder is at `root`
    pub(crate) fn at(mut self, root: &str) -> IgnoreRule {
        self.root = root.to_string();
        self
    }

    /// The path of `directory` from the project file's folder on, as [`IgnoreRule::prefix`] spells it
    fn prefix_of(&self, directory: &str) -> Option<String> {
        match directory.strip_prefix(self.root.as_str())? {
            "" => Some(self.prefix.clone()),
            rest => rest.strip_prefix('/').map(|rest| format!("{}{rest}/", self.prefix)),
        }
    }
}

/// `rules` as they are below folder `target`, which a project file in `folder` reaches by the relative `$path` `path`
pub(crate) fn along(rules: &[IgnoreRule], folder: &str, path: &Path, target: &str) -> Rc<[IgnoreRule]> {
    rules
        .iter()
        .filter_map(|rule| {
            let before = rule.prefix_of(folder)?;
            let mut prefix = up_to_name(&Path::new(&before).join(path).join("x"));
            // (what is in front of a path that starts at the base is not part of it: Path::strip_prefix)
            while before.is_empty() && prefix.starts_with("./") {
                prefix.drain(..2);
            }
            Some(IgnoreRule { glob: rule.glob.clone(), root: target.to_string(), prefix })
        })
        .collect()
}

/// The text of `entry`, a path whose last name is one character, up to that name, as globset matches a path
fn up_to_name(entry: &Path) -> String {
    let mut text = entry.to_string_lossy().into_owned();
    text.pop();
    if cfg!(windows) { text.replace('\\', "/") } else { text }
}

/// Which entries of one directory its rules leave out
pub(crate) struct LeftOut<'a> {
    /// Each glob that reaches the directory, with the path its entries start with and that path's length
    rules: Vec<(&'a Glob, String, usize)>,
}

impl<'a> LeftOut<'a> {
    pub(crate) fn new(rules: &'a [IgnoreRule], directory: &str) -> LeftOut<'a> {
        let rules = rules.iter().filter_map(|rule| rule.prefix_of(directory).map(|prefix| (&*rule.glob, prefix.len(), prefix)));
        LeftOut { rules: rules.map(|(glob, length, prefix)| (glob, prefix, length)).collect() }
    }

    pub(crate) fn has(&mut self, entry: &str) -> bool {
        self.rules.iter_mut().any(|(glob, path, length)| {
            path.truncate(*length);
            path.push_str(entry);
            glob.matches(path.as_bytes())
        })
    }
}

/// A glob as Rojo 7.6.1 reads one: globset 0.4.14's `Glob::new`, matched with a whole path, byte by byte. `?` is any byte, `*`
/// any bytes (`/` too), `**` between separators (`a/**/b`, `**/b`) any folders, `/**` at the end what is below, `[a-c]` and
/// `[!a-c]` (`[^a-c]`) one byte, `{a,b}` either. On Windows `\` is `/`; elsewhere it escapes the character after it.
#[derive(Clone, Debug)]
pub(crate) struct Glob {
    pattern: String,
    steps: Vec<Step>,
}

impl PartialEq for Glob {
    fn eq(&self, other: &Glob) -> bool {
        self.pattern == other.pattern
    }
}

/// One step of a glob's matcher: what it takes, or where it goes on
#[derive(Clone, Debug)]
enum Step {
    Byte(u8),
    Any,
    Set(Box<[bool; 256]>),
    Jump(usize),
    /// Both ways
    Split(usize, usize),
}

/// A glob's parts (globset's tokens)
enum Part {
    Literal(char),
    /// `?`
    Any,
    /// `*`
    Star,
    /// `**/` in front
    Folders,
    /// `/**` at the end
    Below,
    /// `/**/`
    Between,
    Class { negated: bool, ranges: Vec<(char, char)> },
    Either(Vec<Vec<Part>>),
}

impl Glob {
    /// Why globset refuses the pattern, in its words
    pub(crate) fn new(pattern: &str) -> Result<Glob, String> {
        let mut parser = Parser { open: vec![Vec::new()], chars: pattern.chars().peekable(), last: None, before: None };
        parser.parse()?;
        let parts = match parser.open.len() {
            1 => parser.open.pop().unwrap_or_default(),
            _ => return Err("unclosed alternate group; missing '}' (maybe escape '{' with '[{]'?)".to_string()),
        };
        let mut steps = Vec::new();
        match parts.as_slice() {
            // (the whole glob `**`: everything)
            [Part::Folders] => star(&mut steps),
            parts => emit(parts, &mut steps),
        }
        Ok(Glob { pattern: pattern.to_string(), steps })
    }

    /// Whether the glob matches the whole `path` (every step it can be at is followed at once: no backtracking)
    pub(crate) fn matches(&self, path: &[u8]) -> bool {
        let end = self.steps.len();
        let (mut now, mut next) = (Vec::new(), Vec::new());
        let mut seen = vec![usize::MAX; end + 1];
        self.follow(0, 0, &mut now, &mut seen);
        for (index, &byte) in path.iter().enumerate() {
            next.clear();
            for &step in &now {
                let taken = match self.steps.get(step) {
                    Some(Step::Byte(wanted)) => *wanted == byte,
                    Some(Step::Any) => true,
                    Some(Step::Set(set)) => set[byte as usize],
                    _ => false,
                };
                if taken {
                    self.follow(step + 1, index + 1, &mut next, &mut seen);
                }
            }
            std::mem::swap(&mut now, &mut next);
            if now.is_empty() {
                return false;
            }
        }
        now.contains(&end)
    }

    /// Adds the steps that take a byte (or the end) `step` is or leads to, each once for the path's `index` (without
    /// recursion: a pattern can be longer than any stack)
    fn follow(&self, step: usize, index: usize, at: &mut Vec<usize>, seen: &mut [usize]) {
        let mut waiting = Vec::new();
        let mut next = Some(step);
        while let Some(step) = next.or_else(|| waiting.pop()) {
            next = None;
            if std::mem::replace(&mut seen[step], index) == index {
                continue;
            }
            match self.steps.get(step) {
                Some(Step::Jump(to)) => next = Some(*to),
                Some(Step::Split(a, b)) => {
                    next = Some(*a);
                    waiting.push(*b);
                }
                _ => at.push(step),
            }
        }
    }
}

/// `.*`
fn star(steps: &mut Vec<Step>) {
    let start = steps.len();
    steps.extend([Step::Split(start + 1, start + 3), Step::Any, Step::Jump(start)]);
}

/// `(?:|.*/)`
fn folders(steps: &mut Vec<Step>) {
    let start = steps.len();
    steps.push(Step::Split(0, 0));
    star(steps);
    steps.push(Step::Byte(b'/'));
    steps[start] = Step::Split(start + 1, steps.len());
}

fn emit(parts: &[Part], steps: &mut Vec<Step>) {
    for part in parts {
        match part {
            Part::Literal(c) => steps.extend(c.encode_utf8(&mut [0; 4]).bytes().map(Step::Byte)),
            Part::Any => steps.push(Step::Any),
            Part::Star => star(steps),
            Part::Folders => folders(steps),
            Part::Below => {
                steps.push(Step::Byte(b'/'));
                star(steps);
            }
            Part::Between => {
                steps.push(Step::Byte(b'/'));
                folders(steps);
            }
            Part::Class { negated, ranges } => {
                let mut set = Box::new([*negated; 256]);
                // (globset writes a class's characters out as their bytes: `[é]` is either byte of é, and a range runs from its
                // first character's last byte to its last character's first)
                for &(first, last) in ranges {
                    let (mut low, mut high) = ([0; 4], [0; 4]);
                    let low = first.encode_utf8(&mut low).as_bytes();
                    let high = last.encode_utf8(&mut high).as_bytes();
                    if first == last {
                        low.iter().for_each(|&byte| set[byte as usize] = !negated);
                        continue;
                    }
                    let (&from, &to) = (&low[low.len() - 1], &high[0]);
                    low[..low.len() - 1].iter().chain(&high[1..]).chain([from..=to].into_iter().flatten().collect::<Vec<u8>>().iter()).for_each(|&byte| set[byte as usize] = !negated);
                }
                steps.push(Step::Set(set));
            }
            Part::Either(groups) => {
                // (an empty one is none: `{,a}` is `a`)
                let groups: Vec<&Vec<Part>> = groups.iter().filter(|group| !group.is_empty()).collect();
                let mut ends = Vec::new();
                for (index, group) in groups.iter().enumerate() {
                    let start = steps.len();
                    if index + 1 < groups.len() {
                        steps.push(Step::Split(0, 0));
                    }
                    emit(group, steps);
                    if index + 1 < groups.len() {
                        ends.push(steps.len());
                        steps.push(Step::Jump(0));
                        steps[start] = Step::Split(start + 1, steps.len());
                    }
                }
                let end = steps.len();
                ends.into_iter().for_each(|jump| steps[jump] = Step::Jump(end));
            }
        }
    }
}

/// globset 0.4.14's reading of a pattern
struct Parser<'a> {
    /// The parts read so far, then those of each alternative of the group being read
    open: Vec<Vec<Part>>,
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    /// The character read last, and the one before it
    last: Option<char>,
    before: Option<char>,
}

impl Parser<'_> {
    fn next(&mut self) -> Option<char> {
        self.before = self.last;
        self.last = self.chars.next();
        self.last
    }

    fn push(&mut self, part: Part) {
        if let Some(parts) = self.open.last_mut() {
            parts.push(part);
        }
    }

    fn parse(&mut self) -> Result<(), String> {
        while let Some(c) = self.next() {
            match c {
                '?' => self.push(Part::Any),
                '*' => self.stars(),
                '[' => self.class()?,
                '{' if self.open.len() > 1 => return Err("nested alternate groups are not allowed".to_string()),
                '{' => self.open.push(Vec::new()),
                // (a `}` without a `{` is nothing)
                '}' => {
                    let groups = self.open.split_off(1);
                    self.push(Part::Either(groups));
                }
                ',' if self.open.len() > 1 => self.open.push(Vec::new()),
                '\\' if std::path::is_separator('\\') => self.push(Part::Literal('/')),
                '\\' => match self.next() {
                    Some(c) => self.push(Part::Literal(c)),
                    None => return Err("dangling '\\'".to_string()),
                },
                c => self.push(Part::Literal(c)),
            }
        }
        Ok(())
    }

    fn stars(&mut self) {
        let before = self.before;
        if self.chars.peek() != Some(&'*') {
            return self.push(Part::Star);
        }
        self.next();
        let following = self.chars.peek().copied();
        let first = self.open.last().is_none_or(Vec::is_empty);
        if first && following.is_none_or(std::path::is_separator) {
            self.push(Part::Folders);
            self.next();
            return;
        }
        let in_group = self.open.len() > 1;
        // (`**` not between separators is two `*`)
        if !first && (before.is_some_and(std::path::is_separator) || in_group && matches!(before, Some(',' | '{'))) {
            let end = following.is_none() || in_group && matches!(following, Some(',' | '}'));
            if end || following.is_some_and(std::path::is_separator) {
                // (what is before it is the separator, or a `**/` before that one, which this one adds nothing to)
                if let Some(parts) = self.open.last_mut() {
                    match parts.pop() {
                        Some(part @ (Part::Folders | Part::Below)) => parts.push(part),
                        _ => parts.push(if end { Part::Below } else { Part::Between }),
                    }
                }
                if !in_group || !end {
                    self.next();
                }
                return;
            }
        }
        self.push(Part::Star);
        self.push(Part::Star);
    }

    fn class(&mut self) -> Result<(), String> {
        let negated = matches!(self.chars.peek(), Some('!' | '^'));
        if negated {
            self.next();
        }
        let mut ranges: Vec<(char, char)> = Vec::new();
        let (mut first, mut in_range) = (true, false);
        loop {
            match self.next().ok_or("unclosed character class; missing ']'")? {
                ']' if !first => break,
                '-' if !first && !in_range => in_range = true,
                c if in_range => {
                    in_range = false;
                    if let Some(range) = ranges.last_mut() {
                        range.1 = c;
                        if range.1 < range.0 {
                            return Err(format!("invalid range; '{}' > '{}'", range.0, range.1));
                        }
                    }
                }
                c => ranges.push((c, c)),
            }
            first = false;
        }
        if in_range {
            ranges.push(('-', '-'));
        }
        self.push(Part::Class { negated, ranges });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (globset 0.4.14's own answers, taken on Windows and Linux; a difference of 40 million random patterns and paths is none)
    #[test]
    fn globs_match_as_globset_matches_them() {
        let matches = |pattern: &str, path: &str| Glob::new(pattern).unwrap().matches(path.as_bytes());
        for (pattern, yes, no) in [
            ("**/*.spec.luau", &["a.spec.luau", "src/a.spec.luau", "a/b/.spec.luau"][..], &["a.luau", "a.spec.luaux"][..]),
            ("*.luau", &["a.luau", "src/a.luau"], &["a.lua"]),
            ("src/?.luau", &["src/a.luau", "src//.luau"], &["src/ab.luau", "src/é.luau"]),
            ("src/dir", &["src/dir"], &["src/dir/a", "src/dirs", "x/src/dir"]),
            ("src/dir/**", &["src/dir/a", "src/dir/a/b", "src/dir/"], &["src/dir", "src/dirs/a"]),
            ("**/dir/**", &["dir/a", "x/dir/a/b"], &["dir", "x/dir"]),
            ("a/**/b", &["a/b", "a/x/b", "a/x/y/b"], &["ab", "a/xb"]),
            ("**", &["", "a", "a/b"], &[]),
            ("a**b", &["ab", "a/x/b"], &["a/x"]),
            ("**a", &["a", "x/a", "xa"], &["ab"]),
            ("[!a-c]x", &["dx", "/x"], &["ax", "bx"]),
            ("[]a-]x", &["]x", "ax", "-x"], &["bx"]),
            ("[é]", &[], &["é", "e"]),
            ("[é][é]", &["é"], &["e"]),
            ("{a,b}.*", &["a.json", "b."], &["c.json", "a"]),
            ("a{,b}", &["ab"], &["a"]),
            ("a{}b", &["ab"], &["a{}b"]),
            ("a}b,c", &["ab,c"], &["a}b,c"]),
            ("{x/**,**/y}", &["x/a", "y", "q/y"], &["x"]),
            ("***/a", &["xx/a", "/a"], &["a"]),
            ("a/**/**/b", &["a/b", "a/x/b"], &[]),
            ("", &[""], &["a"]),
        ] {
            yes.iter().for_each(|path| assert!(matches(pattern, path), "{pattern} {path}"));
            no.iter().for_each(|path| assert!(!matches(pattern, path), "{pattern} {path}"));
        }
        assert_eq!(matches("src\\*.luau", "src/a.luau"), cfg!(windows));
        assert_eq!(matches("a\\*", "a*"), cfg!(not(windows)));
        let refused = |pattern: &str| Glob::new(pattern).unwrap_err();
        assert_eq!(refused("src/[a"), "unclosed character class; missing ']'");
        assert_eq!(refused("[z-a]"), "invalid range; 'z' > 'a'");
        assert_eq!(refused("{a,b"), "unclosed alternate group; missing '}' (maybe escape '{' with '[{]'?)");
        assert_eq!(refused("{a,{b,c}}"), "nested alternate groups are not allowed");
    }

    /// A rule's paths are spelled as the `$path`s that lead there spell them
    #[test]
    fn rules_follow_the_paths_spelling() {
        let glob = || Arc::new(Glob::new("**").unwrap());
        let prefix = |base: &str, folder: &str| IgnoreRule::spelled(glob(), Path::new(base), Path::new(folder)).map(|rule| rule.prefix);
        assert_eq!(prefix("/p", "/p/src").as_deref(), Some("src/"));
        assert_eq!(prefix("/p", "/p/./src/").as_deref(), Some("src/"));
        assert_eq!(prefix("/p", "/p/src/./lib").as_deref(), Some("src/./lib/"));
        assert_eq!(prefix("/p", "/p/../shared").as_deref(), Some("../shared/"));
        assert_eq!(prefix("/p", "/p/.").as_deref(), Some(""));
        assert_eq!(prefix("/p", "/shared"), None);
        let rule = IgnoreRule { glob: glob(), root: "C:/g/src".into(), prefix: "src/".into() };
        assert_eq!(rule.prefix_of("C:/g/src/a/b").as_deref(), Some("src/a/b/"));
        assert_eq!(rule.prefix_of("C:/g/src").as_deref(), Some("src/"));
        assert_eq!(rule.prefix_of("C:/g/srcs"), None);
        let moved = along(&[rule, IgnoreRule::of_project(glob(), "C:/g/src/pkg")], "C:/g/src/pkg", Path::new("./lib"), "C:/g/src/pkg/lib");
        assert_eq!(moved.iter().map(|rule| rule.prefix.as_str()).collect::<Vec<_>>(), ["src/pkg/./lib/", "lib/"]);
        assert!(moved.iter().all(|rule| rule.root == "C:/g/src/pkg/lib"));
    }
}
