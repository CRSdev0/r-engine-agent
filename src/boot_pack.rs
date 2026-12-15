//! Single-file read-only memory-mapped boot pack (`.r-interface-boot`) for a mounted project tree.
//!
//! Packs a project's directory listings (`ScanNode` trees), compiled Luau bytecode, pre-encoded
//! compact binary JSON (`BJSON`) payloads, small mounted files (project manifests, `.meta.json`,
//! `.model.json`, asset manifest, text/TOML/YAML/CSV files) and compiled engine Luau chunks into
//! one contiguous file. Opening the pack performs a single `CreateFileW` + `MapViewOfFile` (or
//! single read fallback) instead of walking thousands of directories and opening tens of thousands
//! of loose source and JSON files — avoiding per-file antivirus scan stalls on NTFS while keeping
//! runtime execution identical.
//!
//! Safety and freshness invariants:
//! - Header carries the format version, live Luau compiler ABI digest, engine compiler digest and
//!   SHA-256 of the entire table of contents (TOC). Any compiler, patch or format change rejects
//!   the pack cleanly.
//! - Every payload slice carries an independent 64-bit checksum (`module_store::payload_check`),
//!   verified before handing out a slice so torn or corrupted pages are never trusted.
//! - Root directory identity (`files::dir_id`: volume + 128-bit NTFS file id / Unix dev+ino) of
//!   the project root and each packed layout/external root, plus anchor file stamps and content
//!   digests (`.game-commit`, `r-interface.json`, data-roots manifest, studio places/name map, asset
//!   manifest), are verified on open. Any mismatch rejects the pack and falls back to loose files.
//! - Kill switch: `R_INTERFACE_BOOT_PACK=0` disables loading any boot pack.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
    time::Instant,
};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    Reflection,
    files::{self, FileStamp},
    lua::modules::{
        self,
        store::{self, PackBacking, StoredBytes},
    },
    project::{self, CachedDataRoot, ScanNode, plan::Mapping},
};

const MAGIC: &[u8; 8] = b"RINTBOOT";
const TRAILER: &[u8; 8] = b"ENDBOOT1";
// 2: the magic took the product's new name; a pack cooked before it is refused (loose files load) and cooked again
const VERSION: u32 = 2;
const HEADER_LEN: usize = 128;

/// Whether `R_INTERFACE_BOOT_PACK=0` disabled boot-pack loading.
pub fn disabled() -> bool {
    crate::env_track::var(crate::env_track::Key::R_INTERFACE_BOOT_PACK).as_deref() == Some("0")
}

/// Options for [`cook`].
#[derive(Clone, Debug)]
pub struct CookOptions {
    /// Root folder of the project (`<app>/game`).
    pub project_root: PathBuf,
    /// Layout roots to pack (e.g. `<project>/shared`, `<project>/source`).
    pub roots: Vec<String>,
    /// Optional repo directory whose warm `module-store` can supply already-compiled bytecode and BJSON.
    pub repo: Option<PathBuf>,
    /// Destination `.r-interface-boot` path (written atomically via a temporary sibling file and rename).
    pub out_path: PathBuf,
}

/// Summary returned by [`cook`].
#[derive(Clone, Debug)]
pub struct CookStats {
    pub dirs: usize,
    pub luau: usize,
    pub luau_from_store: usize,
    pub bjson: usize,
    pub bjson_from_store: usize,
    pub raw: usize,
    pub engine_chunks: usize,
    pub total_bytes: u64,
    pub elapsed_ms: f64,
}

/// Summary returned by [`activate`].
#[derive(Clone, Debug)]
pub struct OpenStats {
    pub dirs: usize,
    pub luau: usize,
    pub bjson: usize,
    pub raw: usize,
    pub engine_chunks: usize,
    pub file_bytes: u64,
    pub open_ms: f64,
    pub mapped: bool,
}

#[derive(Clone, Debug)]
struct Anchor {
    rel_path: String,
    present: bool,
    stamp: Option<FileStamp>,
    sha256: [u8; 32],
}

#[derive(Clone, Debug)]
struct DirIdAnchor {
    rel_path: String,
    volume: u64,
    file: [u64; 2],
}

#[derive(Clone, Debug)]
struct PackedDir {
    rel_path: String,
    entries: Arc<[String]>,
    child_dirs: Vec<(String, u32)>,
    unlisted: bool,
    approx_instances: usize,
    meta_files: bool,
}

#[derive(Clone, Copy, Debug)]
struct PackedLuau {
    source_len: u64,
    source_sha256: [u8; 32],
    offset: u64,
    len: u32,
    check: u64,
}

#[derive(Clone, Copy, Debug)]
struct PackedBjson {
    offset: u64,
    len: u32,
    check: u64,
    runs_source: bool,
}

#[derive(Clone, Copy, Debug)]
struct PackedRaw {
    offset: u64,
    len: u32,
    check: u64,
}

#[derive(Clone, Copy, Debug)]
struct PackedEngineChunk {
    source_sha256: [u8; 32],
    source_len: u64,
    offset: u64,
    len: u32,
    check: u64,
}

pub(crate) struct BootPack {
    project_root_norm: String,
    #[cfg(windows)]
    project_root_lower: String,
    backing: Arc<PackBacking>,
    dirs: Vec<PackedDir>,
    dir_index: FxHashMap<String, u32>,
    layout_roots: FxHashMap<String, Vec<(String, u32)>>,
    data_roots_entries: Vec<(String, Vec<String>)>,
    data_roots_external: Option<String>,
    data_roots_noted: Vec<String>,
    luau: FxHashMap<String, PackedLuau>,
    bjson: FxHashMap<String, PackedBjson>,
    raw: FxHashMap<String, PackedRaw>,
    engine_chunks: Vec<PackedEngineChunk>,
}

struct ActiveState {
    pack: Option<Arc<BootPack>>,
    refs: usize,
}

static ACTIVE: OnceLock<RwLock<ActiveState>> = OnceLock::new();

fn active_lock() -> &'static RwLock<ActiveState> {
    ACTIVE.get_or_init(|| RwLock::new(ActiveState { pack: None, refs: 0 }))
}

fn active_pack() -> Option<Arc<BootPack>> {
    if files::is_noting() {
        return None;
    }
    ACTIVE.get()?.read().ok()?.pack.clone()
}

/// Returns whether a boot pack is currently active in this process.
pub fn is_active() -> bool {
    active_pack().is_some()
}

/// RAII guard that keeps an activated [`BootPack`] registered until dropped.
pub struct ActiveGuard {
    pack: Arc<BootPack>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = active_lock().write() {
            let same = state.pack.as_ref().is_some_and(|current| Arc::ptr_eq(current, &self.pack));
            if same {
                state.refs = state.refs.saturating_sub(1);
                if state.refs == 0 {
                    state.pack = None;
                }
            }
        }
    }
}

fn norm_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

fn norm_path_buf(path: &Path) -> String {
    norm_path(&path.to_string_lossy())
}

impl BootPack {
    /// Strips the bound `project_root` from `path`, returning `(prefix_used_by_caller, rel_path)`
    /// where `rel_path` uses forward slashes with no leading/trailing slash (`""` for the root itself).
    fn split_rel(&self, path: &str) -> Option<(String, String)> {
        let norm = norm_path(path);
        #[cfg(windows)]
        let matches = {
            let lower = norm.to_ascii_lowercase();
            lower == self.project_root_lower
                || (lower.starts_with(&self.project_root_lower) && lower.as_bytes().get(self.project_root_lower.len()) == Some(&b'/'))
        };
        #[cfg(not(windows))]
        let matches = norm == self.project_root_norm
            || (norm.starts_with(&self.project_root_norm) && norm.as_bytes().get(self.project_root_norm.len()) == Some(&b'/'));
        if !matches {
            return None;
        }
        let prefix = norm[..self.project_root_norm.len()].to_string();
        let rel = if norm.len() == self.project_root_norm.len() {
            String::new()
        } else {
            norm[self.project_root_norm.len() + 1..].to_string()
        };
        Some((prefix, rel))
    }

    fn payload_slice(&self, offset: u64, len: u32, check: u64) -> Option<StoredBytes> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len as usize)?;
        let bytes = self.backing.bytes();
        if end > bytes.len() {
            return None;
        }
        if store::payload_check(&bytes[start..end]) != check {
            return None;
        }
        Some(StoredBytes::mapped(self.backing.clone(), start, end))
    }

    fn build_scan_node(&self, dir_idx: u32, prefix: &str) -> ScanNode {
        let packed = &self.dirs[dir_idx as usize];
        let full_path = if packed.rel_path.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}/{}", packed.rel_path)
        };
        let mut dirs = FxHashMap::with_capacity_and_hasher(packed.child_dirs.len(), Default::default());
        for (name, child_idx) in &packed.child_dirs {
            dirs.insert(name.clone(), self.build_scan_node(*child_idx, prefix));
        }
        ScanNode {
            path: full_path,
            entries: packed.entries.clone(),
            stamps: Vec::new(),
            dirs,
            loops: Vec::new(),
            linked: false,
            unlisted: packed.unlisted,
            approx_instances: packed.approx_instances,
            meta_files: packed.meta_files,
        }
    }
}

// Lookup hooks called from project.rs, lua/modules.rs, project/model_assets.rs

pub(crate) fn lookup_dir(path: &str) -> Option<Arc<ScanNode>> {
    let pack = active_pack()?;
    let (prefix, rel) = pack.split_rel(path)?;
    let &idx = pack.dir_index.get(&rel)?;
    Some(Arc::new(pack.build_scan_node(idx, &prefix)))
}

pub(crate) fn lookup_layout_root(root: &str, reflection: &Reflection) -> Option<Vec<(String, Arc<ScanNode>)>> {
    let pack = active_pack()?;
    let (prefix, rel) = pack.split_rel(root)?;
    let entries = pack.layout_roots.get(&rel)?;
    let mut out = Vec::with_capacity(entries.len());
    for (name, dir_idx) in entries {
        if !name.starts_with('.') && reflection.class_by_name(name).is_some_and(|c| c.service) {
            out.push((name.clone(), Arc::new(pack.build_scan_node(*dir_idx, &prefix))));
        }
    }
    Some(out)
}

pub(crate) fn lookup_layout_root_dirs(root: &str) -> Option<Vec<(String, Arc<ScanNode>)>> {
    let pack = active_pack()?;
    let (prefix, rel) = pack.split_rel(root)?;
    let entries = pack.layout_roots.get(&rel)?;
    let mut out = Vec::with_capacity(entries.len());
    for (name, dir_idx) in entries {
        if !name.starts_with('.') {
            out.push((name.clone(), Arc::new(pack.build_scan_node(*dir_idx, &prefix))));
        }
    }
    Some(out)
}

pub(crate) fn lookup_data_roots(project_root: &str) -> Option<CachedDataRoot> {
    let pack = active_pack()?;
    let (prefix, rel) = pack.split_rel(project_root)?;
    if !rel.is_empty() {
        return None;
    }
    let entries = pack
        .data_roots_entries
        .iter()
        .map(|(rel_source, paths)| (format!("{prefix}/{rel_source}"), paths.clone()))
        .collect();
    let external_dir = pack.data_roots_external.as_ref().map(|r| format!("{prefix}/{r}"));
    let noted_paths = pack.data_roots_noted.iter().map(|r| format!("{prefix}/{r}")).collect();
    Some(CachedDataRoot { entries, external_dir, noted_paths })
}

pub(crate) fn lookup_luau(path: &str) -> Option<(u64, [u8; 32], StoredBytes)> {
    let pack = active_pack()?;
    let (_, rel) = pack.split_rel(path)?;
    let entry = pack.luau.get(&rel)?;
    let bytecode = pack.payload_slice(entry.offset, entry.len, entry.check)?;
    Some((entry.source_len, entry.source_sha256, bytecode))
}

pub(crate) enum PackedBjsonResult {
    Payload(StoredBytes),
    RunsSource,
}

pub(crate) fn lookup_bjson(path: &str) -> Option<PackedBjsonResult> {
    let pack = active_pack()?;
    let (_, rel) = pack.split_rel(path)?;
    let entry = pack.bjson.get(&rel)?;
    if entry.runs_source {
        return Some(PackedBjsonResult::RunsSource);
    }
    let bytes = pack.payload_slice(entry.offset, entry.len, entry.check)?;
    if !store::validate_bjson(&bytes) {
        return None;
    }
    Some(PackedBjsonResult::Payload(bytes))
}

pub(crate) fn lookup_raw(path: &str) -> Option<StoredBytes> {
    let pack = active_pack()?;
    let (_, rel) = pack.split_rel(path)?;
    let entry = pack.raw.get(&rel)?;
    pack.payload_slice(entry.offset, entry.len, entry.check)
}

/// Reads a packed raw file (such as the project asset manifest) from the active boot pack without
/// opening loose files on disk.
pub fn lookup_raw_bytes(path: &str) -> Option<Vec<u8>> {
    lookup_raw(path).map(|bytes| bytes.to_vec())
}

pub(crate) fn has_file(path: &str) -> Option<bool> {
    let pack = active_pack()?;
    let (_, rel) = pack.split_rel(path)?;
    Some(pack.raw.contains_key(&rel) || pack.luau.contains_key(&rel) || pack.bjson.contains_key(&rel))
}

pub(crate) fn lookup_engine_bytecode(source: &str) -> Option<StoredBytes> {
    let pack = active_pack()?;
    let len = source.len() as u64;
    let hash = store::sha256(source.as_bytes());
    let entry = pack.engine_chunks.iter().find(|c| c.source_len == len && c.source_sha256 == hash)?;
    pack.payload_slice(entry.offset, entry.len, entry.check)
}

// Binary writer / reader helpers

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new(cap: usize) -> Self {
        Self { buf: Vec::with_capacity(cap) }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }
    fn opt_stamp(&mut self, stamp: Option<FileStamp>) {
        match stamp {
            Some(st) => {
                self.u8(1);
                self.bytes(&st.bytes());
            }
            None => self.u8(0),
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or_else(|| "boot pack TOC overflow".to_string())?;
        if end > self.bytes.len() {
            return Err("boot pack TOC truncated".to_string());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn hash32(&mut self) -> Result<[u8; 32], String> {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.take(32)?);
        Ok(out)
    }
    fn str(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        let slice = self.take(len)?;
        std::str::from_utf8(slice).map(str::to_string).map_err(|_| "boot pack invalid UTF-8".to_string())
    }
    fn opt_stamp(&mut self) -> Result<Option<FileStamp>, String> {
        if self.u8()? == 0 {
            return Ok(None);
        }
        let raw = self.take(48)?;
        let field = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
        Ok(Some(FileStamp {
            volume: field(0),
            file: [field(1), field(2)],
            len: field(3),
            modified: field(4),
            changed: field(5),
        }))
    }
}

fn anchor_paths() -> [&'static str; 7] {
    [
        ".game-commit",
        "r-interface.json",
        "default.project.json",
        project::DATA_ROOTS_FILE,
        project::PLACES_FILE,
        project::STUDIO_NAME_MAP,
        project::model_assets::MANIFEST,
    ]
}

fn collect_anchor(project_root: &Path, rel_path: &str) -> Anchor {
    let full = project_root.join(rel_path);
    match std::fs::read(&full) {
        Ok(bytes) => {
            let stamp = files::file_stamp(&full).filter(FileStamp::strict);
            Anchor { rel_path: rel_path.to_string(), present: true, stamp, sha256: store::sha256(&bytes) }
        }
        Err(_) => Anchor { rel_path: rel_path.to_string(), present: false, stamp: None, sha256: [0u8; 32] },
    }
}

fn verify_anchor(project_root: &Path, anchor: &Anchor) -> Result<(), String> {
    let full = project_root.join(&anchor.rel_path);
    if !anchor.present {
        if files::stamp(&full).is_some() {
            return Err(format!("anchor {} appeared since pack was cooked", anchor.rel_path));
        }
        return Ok(());
    }
    if let Some(expected_stamp) = anchor.stamp {
        let current = files::file_stamp(&full).ok_or_else(|| format!("anchor {} missing", anchor.rel_path))?;
        if current == expected_stamp {
            return Ok(());
        }
        // Fallback to exact content digest check in case timestamps shifted (e.g. copy) while bytes are identical
        let bytes = std::fs::read(&full).map_err(|e| format!("anchor {}: {e}", anchor.rel_path))?;
        if store::sha256(&bytes) != anchor.sha256 {
            return Err(format!("anchor {} changed", anchor.rel_path));
        }
        return Ok(());
    }
    let bytes = std::fs::read(&full).map_err(|e| format!("anchor {}: {e}", anchor.rel_path))?;
    if store::sha256(&bytes) != anchor.sha256 {
        return Err(format!("anchor {} changed", anchor.rel_path));
    }
    Ok(())
}

fn ends_with_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len() && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

fn is_raw_mounted_ext(name: &str) -> bool {
    ends_with_ci(name, ".meta.json")
        || ends_with_ci(name, ".model.json")
        || ends_with_ci(name, ".project.json")
        || ends_with_ci(name, ".toml")
        || ends_with_ci(name, ".yaml")
        || ends_with_ci(name, ".yml")
        || ends_with_ci(name, ".txt")
        || ends_with_ci(name, ".csv")
        || ends_with_ci(name, ".rbxm")
        || ends_with_ci(name, ".rbxmx")
        || ends_with_ci(name, ".rbx")
}

/// Flattens a `ScanNode` tree into `dirs` (deduplicating by relative path) and appends every
/// encountered file's `(rel_path, full_path)` to `files_out`.
fn flatten_scan_node(
    node: &ScanNode,
    project_norm: &str,
    dirs: &mut Vec<PackedDir>,
    dir_index: &mut FxHashMap<String, u32>,
    files_out: &mut Vec<(String, String)>,
    seen_files: &mut FxHashSet<String>,
) -> u32 {
    let node_norm = norm_path(&node.path);
    let rel = node_norm
        .strip_prefix(project_norm)
        .map(|s| s.trim_start_matches('/').to_string())
        .unwrap_or_else(|| node_norm.clone());
    if let Some(&existing) = dir_index.get(&rel) {
        return existing;
    }
    let idx = dirs.len() as u32;
    dir_index.insert(rel.clone(), idx);
    dirs.push(PackedDir {
        rel_path: rel.clone(),
        entries: node.entries.clone(),
        child_dirs: Vec::new(),
        unlisted: node.unlisted,
        approx_instances: node.approx_instances,
        meta_files: node.meta_files,
    });
    let mut child_dirs = Vec::with_capacity(node.dirs.len());
    for entry in node.entries.iter() {
        if let Some(child_node) = node.dirs.get(entry) {
            let child_idx = flatten_scan_node(child_node, project_norm, dirs, dir_index, files_out, seen_files);
            child_dirs.push((entry.clone(), child_idx));
        } else {
            let file_rel = if rel.is_empty() { entry.clone() } else { format!("{rel}/{entry}") };
            if seen_files.insert(file_rel.clone()) {
                files_out.push((file_rel, format!("{}/{entry}", node.path)));
            }
        }
    }
    dirs[idx as usize].child_dirs = child_dirs;
    idx
}

enum CookedFile {
    Luau { rel: String, source_len: u64, sha: [u8; 32], bytecode: Vec<u8>, from_store: bool, also_raw: Option<Vec<u8>> },
    Bjson { rel: String, bjson: Vec<u8>, from_store: bool },
    BjsonRunsSource { rel: String, raw: Vec<u8> },
    Raw { rel: String, raw: Vec<u8> },
    Skip,
}

/// Cooks a single-file `.r-interface-boot` pack for `options.project_root` and its layout + data roots.
pub fn cook(options: &CookOptions) -> Result<CookStats, String> {
    let started = Instant::now();
    let project_root = &options.project_root;
    if !project_root.is_dir() {
        return Err(format!("boot pack project root does not exist: {}", project_root.display()));
    }
    let project_norm = norm_path_buf(project_root);
    let store = options.repo.as_deref().and_then(store::for_repo);

    // 1. Capture root directory ids and anchor files
    let mut dir_ids: Vec<DirIdAnchor> = Vec::new();
    if let Some((volume, file)) = files::dir_id(project_root) {
        dir_ids.push(DirIdAnchor { rel_path: String::new(), volume, file });
    }
    let mut anchors: Vec<Anchor> = anchor_paths().iter().map(|rel| collect_anchor(project_root, rel)).collect();
    // Include any *.project.json files directly in project_root
    if let Ok(read) = std::fs::read_dir(project_root) {
        let mut extra: Vec<String> = read
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| ends_with_ci(n, ".project.json") && !n.eq_ignore_ascii_case("default.project.json"))
            .collect();
        extra.sort();
        for name in extra {
            anchors.push(collect_anchor(project_root, &name));
        }
    }

    // 2. Scan every layout root and every data root
    let mut dirs: Vec<PackedDir> = Vec::new();
    let mut dir_index: FxHashMap<String, u32> = FxHashMap::default();
    let mut files_to_cook: Vec<(String, String)> = Vec::new();
    let mut seen_files: FxHashSet<String> = FxHashSet::default();
    let mut layout_roots: Vec<(String, Vec<(String, u32)>)> = Vec::new();
    let mut seen_layout: FxHashSet<String> = FxHashSet::default();

    for root in &options.roots {
        let root_norm = norm_path(root);
        let Some(rel_root) = root_norm.strip_prefix(&project_norm).map(|s| s.trim_start_matches('/').to_string()) else {
            continue;
        };
        if !seen_layout.insert(rel_root.clone()) {
            continue;
        }
        let root_path = PathBuf::from(&root_norm);
        if let Some((volume, file)) = files::dir_id(&root_path) {
            dir_ids.push(DirIdAnchor { rel_path: rel_root.clone(), volume, file });
        }
        let mut subdirs: Vec<String> = Vec::new();
        if let Ok(read) = std::fs::read_dir(&root_path) {
            for entry in read.flatten() {
                let Ok(name) = entry.file_name().into_string() else { continue };
                if name.starts_with('.') {
                    continue;
                }
                let is_dir = entry.file_type().ok().is_some_and(|ft| !ft.is_symlink() && ft.is_dir())
                    || std::fs::metadata(root_path.join(&name)).is_ok_and(|m| m.is_dir());
                if is_dir {
                    subdirs.push(name);
                }
            }
        }
        subdirs.sort_unstable();
        let scanned: Vec<(String, ScanNode)> = subdirs
            .into_par_iter()
            .map(|name| {
                let full = format!("{root_norm}/{name}");
                let node = project::scan_dir_tree(full);
                (name, node)
            })
            .collect();
        let mut layout_children = Vec::with_capacity(scanned.len());
        for (name, node) in scanned {
            let idx = flatten_scan_node(&node, &project_norm, &mut dirs, &mut dir_index, &mut files_to_cook, &mut seen_files);
            layout_children.push((name, idx));
        }
        layout_roots.push((rel_root, layout_children));
    }

    // Discover and scan data roots (e.g. external/<Name>/src/<path>)
    let data = project::discover_data_roots(&project_norm);
    if let Some(ext) = &data.external_dir {
        let ext_norm = norm_path(ext);
        if let Some(rel_ext) = ext_norm.strip_prefix(&project_norm).map(|s| s.trim_start_matches('/').to_string())
            && let Some((volume, file)) = files::dir_id(Path::new(&ext_norm))
        {
            dir_ids.push(DirIdAnchor { rel_path: rel_ext, volume, file });
        }
    }
    let mut data_roots_entries: Vec<(String, Vec<String>)> = Vec::new();
    let mut data_subtrees: Vec<String> = Vec::new();
    for (source, subpaths) in &data.entries {
        let src_norm = norm_path(source);
        if let Some(rel_src) = src_norm.strip_prefix(&project_norm).map(|s| s.trim_start_matches('/').to_string()) {
            data_roots_entries.push((rel_src, subpaths.clone()));
            for sub in subpaths {
                data_subtrees.push(format!("{src_norm}/{sub}"));
            }
        }
    }
    let scanned_data: Vec<ScanNode> = data_subtrees.into_par_iter().map(project::scan_dir_tree).collect();
    for node in scanned_data {
        flatten_scan_node(&node, &project_norm, &mut dirs, &mut dir_index, &mut files_to_cook, &mut seen_files);
    }

    let data_roots_external = data
        .external_dir
        .as_deref()
        .map(norm_path)
        .and_then(|s| s.strip_prefix(&project_norm).map(|r| r.trim_start_matches('/').to_string()));
    let data_roots_noted: Vec<String> = data
        .noted_paths
        .iter()
        .filter_map(|p| norm_path(p).strip_prefix(&project_norm).map(|r| r.trim_start_matches('/').to_string()))
        .collect();

    // 3. Collect raw root-level anchor/config files
    let mut root_raw: Vec<(String, Vec<u8>)> = Vec::new();
    let mut root_raw_seen: FxHashSet<String> = FxHashSet::default();
    for anchor in &anchors {
        if anchor.present
            && root_raw_seen.insert(anchor.rel_path.clone())
            && let Ok(bytes) = std::fs::read(project_root.join(&anchor.rel_path))
        {
            root_raw.push((anchor.rel_path.clone(), bytes));
        }
    }

    // 4. Parallel compile/encode all scanned files
    let manifest_rel = project::model_assets::MANIFEST;
    let cooked: Vec<CookedFile> = files_to_cook
        .into_par_iter()
        .map(|(rel, full)| {
            let file_path = Path::new(&full);
            let is_luau = ends_with_ci(&rel, ".luau") || ends_with_ci(&rel, ".lua");
            if is_luau {
                let need_raw = rel.eq_ignore_ascii_case(manifest_rel);
                // Try module-store stamp hit first if we don't also need raw bytes
                if !need_raw
                    && let Some(disk) = store.as_deref()
                    && let Some(stamp) = files::file_stamp(file_path).filter(FileStamp::strict)
                    && let Some(digest) = disk.source_digest(&full, &stamp)
                    && let Some(bc) = disk.get(&store::EntryKey { kind: store::KIND_STD_BYTECODE, hash: digest, source_len: stamp.len })
                {
                    return CookedFile::Luau {
                        rel,
                        source_len: stamp.len,
                        sha: digest,
                        bytecode: bc.as_slice().to_vec(),
                        from_store: true,
                        also_raw: None,
                    };
                }
                let Ok(bytes) = std::fs::read(file_path) else { return CookedFile::Skip };
                let key = store::key_for(store::KIND_STD_BYTECODE, &bytes);
                if let Some(bc) = store.as_deref().and_then(|disk| disk.get(&key)) {
                    return CookedFile::Luau {
                        rel,
                        source_len: bytes.len() as u64,
                        sha: key.hash,
                        bytecode: bc.as_slice().to_vec(),
                        from_store: true,
                        also_raw: need_raw.then_some(bytes),
                    };
                }
                match modules::compiler().compile(&bytes) {
                    Ok(compiled) => CookedFile::Luau {
                        rel,
                        source_len: bytes.len() as u64,
                        sha: key.hash,
                        bytecode: compiled,
                        from_store: false,
                        also_raw: need_raw.then_some(bytes),
                    },
                    Err(_) => CookedFile::Raw { rel, raw: bytes },
                }
            } else if ends_with_ci(&rel, ".json") && !is_raw_mounted_ext(&rel) {
                if let Some(disk) = store.as_deref()
                    && let Some(stamp) = files::file_stamp(file_path).filter(FileStamp::strict)
                    && let Some(digest) = disk.source_digest(&full, &stamp)
                    && let Some(bj) = disk
                        .get(&store::EntryKey { kind: store::KIND_BINARY_JSON, hash: digest, source_len: stamp.len })
                        .filter(|b| store::validate_bjson(b))
                {
                    return CookedFile::Bjson { rel, bjson: bj.as_slice().to_vec(), from_store: true };
                }
                let Ok(bytes) = std::fs::read(file_path) else { return CookedFile::Skip };
                let key = store::key_for(store::KIND_BINARY_JSON, &bytes);
                if let Some(bj) = store.as_deref().and_then(|disk| disk.get(&key)).filter(|b| store::validate_bjson(b)) {
                    return CookedFile::Bjson { rel, bjson: bj.as_slice().to_vec(), from_store: true };
                }
                match project::data_files::json_module(&bytes) {
                    Ok(Some(parsed)) => CookedFile::Bjson { rel, bjson: store::encode_bjson(&parsed), from_store: false },
                    Ok(None) => CookedFile::BjsonRunsSource { rel, raw: bytes },
                    Err(_) => CookedFile::Raw { rel, raw: bytes },
                }
            } else if is_raw_mounted_ext(&rel) {
                match std::fs::read(file_path) {
                    Ok(bytes) => CookedFile::Raw { rel, raw: bytes },
                    Err(_) => CookedFile::Skip,
                }
            } else {
                CookedFile::Skip
            }
        })
        .collect();

    // 5. Compile engine's 6 built-in Luau chunks
    let engine_sources = modules::engine_luau_sources();
    let compiled_engine: Vec<([u8; 32], u64, Vec<u8>)> = engine_sources
        .into_par_iter()
        .map(|src| {
            let bc = modules::engine_compiler().compile(src.as_bytes()).map_err(|e| format!("engine chunk compile: {e}"))?;
            Ok((store::sha256(src.as_bytes()), src.len() as u64, bc))
        })
        .collect::<Result<Vec<_>, String>>()?;

    // 6. Assemble binary payload + TOC
    let mut out = Vec::with_capacity(64 * 1024 * 1024);
    out.resize(HEADER_LEN, 0);

    let push_payload = |buf: &mut Vec<u8>, data: &[u8]| -> (u64, u32, u64) {
        let pad = (4 - (buf.len() & 3)) & 3;
        buf.resize(buf.len() + pad, 0);
        let offset = buf.len() as u64;
        buf.extend_from_slice(data);
        (offset, data.len() as u32, store::payload_check(data))
    };

    let mut luau_entries: Vec<(String, PackedLuau)> = Vec::new();
    let mut bjson_entries: Vec<(String, PackedBjson)> = Vec::new();
    let mut raw_entries: Vec<(String, PackedRaw)> = Vec::new();
    let mut raw_seen: FxHashSet<String> = FxHashSet::default();
    let mut luau_from_store = 0usize;
    let mut bjson_from_store = 0usize;

    for (rel, bytes) in root_raw {
        if raw_seen.insert(rel.clone()) {
            let (offset, len, check) = push_payload(&mut out, &bytes);
            raw_entries.push((rel, PackedRaw { offset, len, check }));
        }
    }

    for item in cooked {
        match item {
            CookedFile::Luau { rel, source_len, sha, bytecode, from_store, also_raw } => {
                if from_store {
                    luau_from_store += 1;
                }
                let (offset, len, check) = push_payload(&mut out, &bytecode);
                luau_entries.push((rel.clone(), PackedLuau { source_len, source_sha256: sha, offset, len, check }));
                if let Some(raw) = also_raw
                    && raw_seen.insert(rel.clone())
                {
                    let (r_off, r_len, r_chk) = push_payload(&mut out, &raw);
                    raw_entries.push((rel, PackedRaw { offset: r_off, len: r_len, check: r_chk }));
                }
            }
            CookedFile::Bjson { rel, bjson, from_store } => {
                if from_store {
                    bjson_from_store += 1;
                }
                let (offset, len, check) = push_payload(&mut out, &bjson);
                bjson_entries.push((rel, PackedBjson { offset, len, check, runs_source: false }));
            }
            CookedFile::BjsonRunsSource { rel, raw } => {
                bjson_entries.push((rel.clone(), PackedBjson { offset: 0, len: 0, check: 0, runs_source: true }));
                if raw_seen.insert(rel.clone()) {
                    let (offset, len, check) = push_payload(&mut out, &raw);
                    raw_entries.push((rel, PackedRaw { offset, len, check }));
                }
            }
            CookedFile::Raw { rel, raw } => {
                if raw_seen.insert(rel.clone()) {
                    let (offset, len, check) = push_payload(&mut out, &raw);
                    raw_entries.push((rel, PackedRaw { offset, len, check }));
                }
            }
            CookedFile::Skip => {}
        }
    }

    let mut engine_entries: Vec<PackedEngineChunk> = Vec::with_capacity(compiled_engine.len());
    for (sha, source_len, bc) in compiled_engine {
        let (offset, len, check) = push_payload(&mut out, &bc);
        engine_entries.push(PackedEngineChunk { source_sha256: sha, source_len, offset, len, check });
    }

    // Encode TOC
    let mut toc = Writer::new(2 * 1024 * 1024);
    toc.u32(dir_ids.len() as u32);
    for d in &dir_ids {
        toc.str(&d.rel_path);
        toc.u64(d.volume);
        toc.u64(d.file[0]);
        toc.u64(d.file[1]);
    }
    toc.u32(anchors.len() as u32);
    for a in &anchors {
        toc.str(&a.rel_path);
        toc.u8(u8::from(a.present));
        if a.present {
            toc.opt_stamp(a.stamp);
            toc.bytes(&a.sha256);
        }
    }
    toc.u32(layout_roots.len() as u32);
    for (rel_root, children) in &layout_roots {
        toc.str(rel_root);
        toc.u32(children.len() as u32);
        for (name, idx) in children {
            toc.str(name);
            toc.u32(*idx);
        }
    }
    toc.u32(data_roots_entries.len() as u32);
    for (rel_src, subpaths) in &data_roots_entries {
        toc.str(rel_src);
        toc.u32(subpaths.len() as u32);
        for sub in subpaths {
            toc.str(sub);
        }
    }
    match &data_roots_external {
        Some(ext) => {
            toc.u8(1);
            toc.str(ext);
        }
        None => toc.u8(0),
    }
    toc.u32(data_roots_noted.len() as u32);
    for p in &data_roots_noted {
        toc.str(p);
    }
    toc.u32(dirs.len() as u32);
    for d in &dirs {
        toc.str(&d.rel_path);
        toc.u32(d.entries.len() as u32);
        for e in d.entries.iter() {
            toc.str(e);
        }
        toc.u32(d.child_dirs.len() as u32);
        for (name, idx) in &d.child_dirs {
            toc.str(name);
            toc.u32(*idx);
        }
        toc.u8(u8::from(d.unlisted));
        toc.u32(d.approx_instances as u32);
        toc.u8(u8::from(d.meta_files));
    }
    toc.u32(luau_entries.len() as u32);
    for (rel, e) in &luau_entries {
        toc.str(rel);
        toc.u64(e.source_len);
        toc.bytes(&e.source_sha256);
        toc.u64(e.offset);
        toc.u32(e.len);
        toc.u64(e.check);
    }
    toc.u32(bjson_entries.len() as u32);
    for (rel, e) in &bjson_entries {
        toc.str(rel);
        toc.u64(e.offset);
        toc.u32(e.len);
        toc.u64(e.check);
        toc.u8(u8::from(e.runs_source));
    }
    toc.u32(raw_entries.len() as u32);
    for (rel, e) in &raw_entries {
        toc.str(rel);
        toc.u64(e.offset);
        toc.u32(e.len);
        toc.u64(e.check);
    }
    toc.u32(engine_entries.len() as u32);
    for e in &engine_entries {
        toc.bytes(&e.source_sha256);
        toc.u64(e.source_len);
        toc.u64(e.offset);
        toc.u32(e.len);
        toc.u64(e.check);
    }

    let pad = (4 - (out.len() & 3)) & 3;
    out.resize(out.len() + pad, 0);
    let toc_offset = out.len() as u64;
    let toc_len = toc.buf.len() as u64;
    let toc_sha = store::sha256(&toc.buf);
    out.extend_from_slice(&toc.buf);
    out.extend_from_slice(TRAILER);

    // Fill 128-byte header
    let luau_abi = store::abi_info().0;
    let engine_digest = *modules::engine_compiler_digest();
    out[0..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&0u32.to_le_bytes());
    out[16..48].copy_from_slice(&luau_abi);
    out[48..80].copy_from_slice(&engine_digest);
    out[80..88].copy_from_slice(&toc_offset.to_le_bytes());
    out[88..96].copy_from_slice(&toc_len.to_le_bytes());
    out[96..128].copy_from_slice(&toc_sha);

    // Atomic write to out_path
    if let Some(parent) = options.out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        "{}.tmp.{}",
        options.out_path.file_name().and_then(|n| n.to_str()).unwrap_or("boot.r-interface-boot"),
        std::process::id()
    );
    let tmp_path = options.out_path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, &out).map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    #[cfg(windows)]
    if options.out_path.exists() {
        let _ = std::fs::remove_file(&options.out_path);
    }
    if let Err(e) = std::fs::rename(&tmp_path, &options.out_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("rename {} -> {}: {e}", tmp_path.display(), options.out_path.display()));
    }

    Ok(CookStats {
        dirs: dirs.len(),
        luau: luau_entries.len(),
        luau_from_store,
        bjson: bjson_entries.len(),
        bjson_from_store,
        raw: raw_entries.len(),
        engine_chunks: engine_entries.len(),
        total_bytes: out.len() as u64,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// Opens, validates and activates `pack_path` for `project_root`. Returns an [`ActiveGuard`] that
/// keeps the pack active until dropped. Fails cleanly (without activating) if `R_INTERFACE_BOOT_PACK=0`,
/// the file is missing/corrupt, compiler ABI differs, or any directory id / anchor file changed.
pub fn activate(pack_path: &Path, project_root: &Path) -> Result<(ActiveGuard, OpenStats), String> {
    if disabled() {
        return Err("disabled by R_INTERFACE_BOOT_PACK=0".to_string());
    }
    let started = Instant::now();
    let (backing, mapped) = match Mapping::open(pack_path) {
        Some(m) => (Arc::new(PackBacking::Mapped(m)), true),
        None => {
            let bytes = std::fs::read(pack_path).map_err(|e| format!("{}: {e}", pack_path.display()))?;
            (Arc::new(PackBacking::Owned(Arc::from(bytes.into_boxed_slice()))), false)
        }
    };
    let raw = backing.bytes();
    if raw.len() < HEADER_LEN + TRAILER.len() {
        return Err("boot pack too small".to_string());
    }
    if &raw[0..8] != MAGIC || &raw[raw.len() - 8..] != TRAILER {
        return Err("boot pack bad magic or trailer".to_string());
    }
    let version = u32::from_le_bytes(raw[8..12].try_into().unwrap());
    if version != VERSION {
        return Err(format!("boot pack version mismatch: got {version}, want {VERSION}"));
    }
    let expected_abi = store::abi_info().0;
    if raw[16..48] != expected_abi {
        return Err("boot pack Luau compiler ABI mismatch".to_string());
    }
    let expected_engine = *modules::engine_compiler_digest();
    if raw[48..80] != expected_engine {
        return Err("boot pack engine compiler digest mismatch".to_string());
    }
    let toc_offset = u64::from_le_bytes(raw[80..88].try_into().unwrap()) as usize;
    let toc_len = u64::from_le_bytes(raw[88..96].try_into().unwrap()) as usize;
    let toc_end = toc_offset.checked_add(toc_len).ok_or_else(|| "boot pack TOC offset overflow".to_string())?;
    if toc_offset < HEADER_LEN || toc_end != raw.len() - TRAILER.len() {
        return Err("boot pack TOC bounds mismatch".to_string());
    }
    let toc_bytes = &raw[toc_offset..toc_end];
    if store::sha256(toc_bytes) != raw[96..128] {
        return Err("boot pack TOC checksum mismatch".to_string());
    }

    let mut r = Reader::new(toc_bytes);
    let dir_id_count = r.u32()? as usize;
    for _ in 0..dir_id_count {
        let rel = r.str()?;
        let volume = r.u64()?;
        let fid = [r.u64()?, r.u64()?];
        let full = if rel.is_empty() { project_root.to_path_buf() } else { project_root.join(&rel) };
        let current = files::dir_id(&full).ok_or_else(|| format!("directory {} missing", full.display()))?;
        if current != (volume, fid) {
            return Err(format!("directory {} replaced since pack was cooked", full.display()));
        }
    }

    let anchor_count = r.u32()? as usize;
    for _ in 0..anchor_count {
        let rel_path = r.str()?;
        let present = r.u8()? != 0;
        let (stamp, sha256) = if present { (r.opt_stamp()?, r.hash32()?) } else { (None, [0u8; 32]) };
        let anchor = Anchor { rel_path, present, stamp, sha256 };
        verify_anchor(project_root, &anchor)?;
    }

    let layout_count = r.u32()? as usize;
    let mut layout_roots = FxHashMap::with_capacity_and_hasher(layout_count, Default::default());
    for _ in 0..layout_count {
        let rel_root = r.str()?;
        let child_count = r.u32()? as usize;
        let mut children = Vec::with_capacity(child_count);
        for _ in 0..child_count {
            let name = r.str()?;
            let idx = r.u32()?;
            children.push((name, idx));
        }
        layout_roots.insert(rel_root, children);
    }

    let data_count = r.u32()? as usize;
    let mut data_roots_entries = Vec::with_capacity(data_count);
    for _ in 0..data_count {
        let rel_src = r.str()?;
        let sub_count = r.u32()? as usize;
        let mut subs = Vec::with_capacity(sub_count);
        for _ in 0..sub_count {
            subs.push(r.str()?);
        }
        data_roots_entries.push((rel_src, subs));
    }
    let data_roots_external = if r.u8()? != 0 { Some(r.str()?) } else { None };
    let noted_count = r.u32()? as usize;
    let mut data_roots_noted = Vec::with_capacity(noted_count);
    for _ in 0..noted_count {
        data_roots_noted.push(r.str()?);
    }

    let dir_count = r.u32()? as usize;
    let mut dirs = Vec::with_capacity(dir_count);
    let mut dir_index = FxHashMap::with_capacity_and_hasher(dir_count, Default::default());
    for idx in 0..dir_count {
        let rel_path = r.str()?;
        let entry_count = r.u32()? as usize;
        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            entries.push(r.str()?);
        }
        let child_count = r.u32()? as usize;
        let mut child_dirs = Vec::with_capacity(child_count);
        for _ in 0..child_count {
            let name = r.str()?;
            let cidx = r.u32()?;
            if (cidx as usize) >= dir_count {
                return Err("boot pack invalid child dir index".to_string());
            }
            child_dirs.push((name, cidx));
        }
        let unlisted = r.u8()? != 0;
        let approx_instances = r.u32()? as usize;
        let meta_files = r.u8()? != 0;
        dir_index.insert(rel_path.clone(), idx as u32);
        dirs.push(PackedDir { rel_path, entries: entries.into(), child_dirs, unlisted, approx_instances, meta_files });
    }
    for children in layout_roots.values() {
        for (_, idx) in children {
            if (*idx as usize) >= dirs.len() {
                return Err("boot pack invalid layout dir index".to_string());
            }
        }
    }

    let luau_count = r.u32()? as usize;
    let mut luau = FxHashMap::with_capacity_and_hasher(luau_count, Default::default());
    for _ in 0..luau_count {
        let rel = r.str()?;
        let source_len = r.u64()?;
        let source_sha256 = r.hash32()?;
        let offset = r.u64()?;
        let len = r.u32()?;
        let check = r.u64()?;
        if offset < HEADER_LEN as u64 || offset.saturating_add(u64::from(len)) > toc_offset as u64 {
            return Err("boot pack Luau entry out of bounds".to_string());
        }
        luau.insert(rel, PackedLuau { source_len, source_sha256, offset, len, check });
    }

    let bjson_count = r.u32()? as usize;
    let mut bjson = FxHashMap::with_capacity_and_hasher(bjson_count, Default::default());
    for _ in 0..bjson_count {
        let rel = r.str()?;
        let offset = r.u64()?;
        let len = r.u32()?;
        let check = r.u64()?;
        let runs_source = r.u8()? != 0;
        if !runs_source && (offset < HEADER_LEN as u64 || offset.saturating_add(u64::from(len)) > toc_offset as u64) {
            return Err("boot pack BJSON entry out of bounds".to_string());
        }
        bjson.insert(rel, PackedBjson { offset, len, check, runs_source });
    }

    let raw_count = r.u32()? as usize;
    let mut raw_map = FxHashMap::with_capacity_and_hasher(raw_count, Default::default());
    for _ in 0..raw_count {
        let rel = r.str()?;
        let offset = r.u64()?;
        let len = r.u32()?;
        let check = r.u64()?;
        if offset < HEADER_LEN as u64 || offset.saturating_add(u64::from(len)) > toc_offset as u64 {
            return Err("boot pack raw entry out of bounds".to_string());
        }
        raw_map.insert(rel, PackedRaw { offset, len, check });
    }

    let engine_count = r.u32()? as usize;
    let mut engine_chunks = Vec::with_capacity(engine_count);
    for _ in 0..engine_count {
        let source_sha256 = r.hash32()?;
        let source_len = r.u64()?;
        let offset = r.u64()?;
        let len = r.u32()?;
        let check = r.u64()?;
        if offset < HEADER_LEN as u64 || offset.saturating_add(u64::from(len)) > toc_offset as u64 {
            return Err("boot pack engine chunk out of bounds".to_string());
        }
        engine_chunks.push(PackedEngineChunk { source_sha256, source_len, offset, len, check });
    }
    if r.pos != toc_bytes.len() {
        return Err("boot pack trailing bytes in TOC".to_string());
    }

    let project_root_norm = norm_path_buf(project_root);
    #[cfg(windows)]
    let project_root_lower = project_root_norm.to_ascii_lowercase();
    let stats = OpenStats {
        dirs: dirs.len(),
        luau: luau.len(),
        bjson: bjson.len(),
        raw: raw_map.len(),
        engine_chunks: engine_chunks.len(),
        file_bytes: raw.len() as u64,
        open_ms: started.elapsed().as_secs_f64() * 1000.0,
        mapped,
    };
    let pack = Arc::new(BootPack {
        project_root_norm,
        #[cfg(windows)]
        project_root_lower,
        backing,
        dirs,
        dir_index,
        layout_roots,
        data_roots_entries,
        data_roots_external,
        data_roots_noted,
        luau,
        bjson,
        raw: raw_map,
        engine_chunks,
    });
    {
        let mut state = active_lock().write().map_err(|_| "boot pack lock poisoned".to_string())?;
        state.pack = Some(pack.clone());
        state.refs = 1;
    }
    Ok((ActiveGuard { pack }, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    };

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("r-engine-boot-pack-{name}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cook_activate_lookup_and_invalidate() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = temp_dir("roundtrip");
        let project = root.join("game");
        let rs = project.join("source/ReplicatedStorage");
        std::fs::create_dir_all(&rs).unwrap();
        std::fs::write(project.join(".game-commit"), "abc1234\n").unwrap();
        std::fs::write(project.join("r-interface.json"), r#"{"use2022Materials":{"source":true}}"#).unwrap();
        std::fs::write(rs.join("Math.luau"), "return { add = function(a, b) return a + b end }\n").unwrap();
        std::fs::write(rs.join("Config.json"), r#"{"speed": 42, "tag": "ok"}"#).unwrap();

        let pack_path = root.join("boot.r-interface-boot");
        let cooked = cook(&CookOptions {
            project_root: project.clone(),
            roots: vec![project.join("source").to_string_lossy().into_owned()],
            repo: None,
            out_path: pack_path.clone(),
        })
        .expect("cook succeeds");
        assert!(cooked.dirs >= 1);
        assert_eq!(cooked.luau, 1);
        assert_eq!(cooked.bjson, 1);
        assert_eq!(cooked.engine_chunks, 6);

        {
            let (_guard, open) = activate(&pack_path, &project).expect("activate succeeds");
            assert_eq!(open.luau, 1);
            assert_eq!(open.bjson, 1);
            let math_path = rs.join("Math.luau").to_string_lossy().into_owned();
            let (len, _sha, bc) = lookup_luau(&math_path).expect("luau hit");
            assert!(len > 10 && !bc.is_empty());
            let cfg_path = rs.join("Config.json").to_string_lossy().into_owned();
            assert!(matches!(lookup_bjson(&cfg_path), Some(PackedBjsonResult::Payload(_))));
            let r_interface_path = project.join("r-interface.json").to_string_lossy().into_owned();
            assert!(lookup_raw(&r_interface_path).is_some());
            assert!(lookup_dir(&rs.to_string_lossy()).is_some());
        }
        assert!(!is_active());

        // Flip a byte in the TOC -> activation must fail
        let mut corrupt = std::fs::read(&pack_path).unwrap();
        let last_toc = corrupt.len() - TRAILER.len() - 1;
        corrupt[last_toc] ^= 0xff;
        let corrupt_path = root.join("corrupt.r-interface-boot");
        std::fs::write(&corrupt_path, &corrupt).unwrap();
        assert!(activate(&corrupt_path, &project).is_err());

        // Edit an anchor file -> activation must fail
        std::fs::write(project.join(".game-commit"), "def5678\n").unwrap();
        assert!(activate(&pack_path, &project).is_err());

        // Replacing the project directory changes dir_id -> activation must fail even with identical anchors
        let project2 = root.join("game2");
        std::fs::create_dir_all(project2.join("source/ReplicatedStorage")).unwrap();
        std::fs::write(project2.join(".game-commit"), "abc1234\n").unwrap();
        std::fs::write(project2.join("r-interface.json"), r#"{"use2022Materials":{"source":true}}"#).unwrap();
        assert!(activate(&pack_path, &project2).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_requires_luau_and_json_from_pack_with_zero_source_reads() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = temp_dir("engine_zero_reads");
        let project = root.join("game");
        let rs = project.join("source/ReplicatedStorage");
        std::fs::create_dir_all(&rs).unwrap();
        std::fs::write(project.join(".game-commit"), "1112223\n").unwrap();
        std::fs::write(rs.join("Helper.luau"), "return { double = function(x) return x * 2 end }\n").unwrap();
        std::fs::write(rs.join("Data.json"), r#"{"count": 21, "label": "packed"}"#).unwrap();

        let pack_path = root.join("boot.r-interface-boot");
        cook(&CookOptions {
            project_root: project.clone(),
            roots: vec![project.join("source").to_string_lossy().into_owned()],
            repo: None,
            out_path: pack_path.clone(),
        })
        .expect("cook succeeds");

        let (_guard, open) = activate(&pack_path, &project).expect("activate succeeds");
        assert_eq!(open.luau, 1);
        assert_eq!(open.bjson, 1);

        let prev_frozen = modules::is_batch_frozen();
        modules::set_batch_frozen(true);
        let reads_before = files::source_bytes_read();
        let text_before = files::text_reads();

        let lua = mlua::Lua::new();
        let engine = crate::Engine::new(crate::Options {
            project: Some(project.clone()),
            ..crate::Options::default()
        })
        .expect("engine new");
        crate::lua::globals::start(&lua, &engine).expect("engine start");
        project::mount_layout_root(&engine, &project.join("source").to_string_lossy());

        let env = engine.lua.borrow().shared.clone().expect("shared script env");
        let result: String = lua
            .load(
                r#"
                local RS = game:GetService("ReplicatedStorage")
                local Helper = require(RS.Helper)
                local Data = require(RS.Data)
                return Data.label .. ":" .. tostring(Helper.double(Data.count))
                "#,
            )
            .set_environment(env)
            .eval()
            .expect("require from boot pack succeeds");

        modules::set_batch_frozen(prev_frozen);
        assert_eq!(result, "packed:42");
        assert_eq!(files::source_bytes_read(), reads_before, "no loose source bytes should be read when served from boot pack");
        assert_eq!(files::text_reads(), text_before, "no FileText fallback reads should occur for normal require()");

        let _ = std::fs::remove_dir_all(&root);
    }
}
