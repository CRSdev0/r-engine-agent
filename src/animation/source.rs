//! Where an Animation's keyframes come from. A host turns loading on ([`enable`]; `r-engine record` /
//! `r-engine run` do); without it every track plays without keyframes, as before tracks ran (r-interface's
//! golden runs, a WebAssembly host). An AnimationId resolves, first match wins, to:
//!
//! 1. a clip registered in this engine: KeyframeSequenceProvider:RegisterKeyframeSequence and
//!    AnimationClipProvider:RegisterAnimationClip keep the clip as it is then ([`register`]);
//!    AnimationClipProvider:RegisterActiveAnimationClip's `active://N` is the instance itself, which the track
//!    follows ([`active_clip`]);
//! 2. `<id>.rbxm` / `<id>.rbxmx` / `<id>.rbx` (a Roblox archive) in a mounted directory ([`Loading::directories`], `--animations`);
//! 3. the download cache, `<state dir>/animations/<id>.rbxm`;
//! 4. a download through the asset worker (its `asset` command, [`crate::project::model_assets::AssetWorker`],
//!    which handles any authentication), written into that cache (features `bundles`; not `--offline`
//!    beyond what the worker's own cache holds). A live engine's arrives some frames later ([`crate::fetches`]).
//!
//! Decoded clips are kept per process by file and stamp (a warm `r-engine serve` decodes each once). A host's engine decodes
//! the clips it has on disk ahead, on a thread of their own beside its frames ([`warm`]), so a script's first LoadAnimation of
//! one finds it decoded.
//! An id that resolves nowhere is warned about once per engine and its tracks have Length 0.
//!
//! The file's clip is a KeyframeSequence or a CurveAnimation ([`super::curve_clip`]).
//!
//! KeyframeSequenceProvider:GetKeyframeSequenceAsync resolves the same way ([`sequence`]): a copy
//! of the registered sequence as it was registered, else the file's KeyframeSequence made as new
//! instances (its plan kept per process like the clips); of a CurveAnimation, the KeyframeSequence made
//! of it. AnimationClipProvider:GetAnimationClipAsync ([`animation_clip`]) gives the clip as it is. Each of
//! the two keeps the copy it gave of an id and gives it again ([`earlier_copy`]).

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
};

use rbx_dom_weak::WeakDom;
use rustc_hash::FxHashMap;

use super::clip::{self, Clip, EngineTree, FileTree, Tree};
use crate::{
    Engine, InstanceId,
    content_id::{self, AssetRef},
    fetches::{Have, Wanted},
    files,
    project::ModelPlan,
};

/// How an engine loads keyframes ([`enable`]).
#[derive(Clone, Debug, Default)]
pub struct Loading {
    /// Directories of pre-fetched animations, `<id>.rbxm` / `<id>.rbxmx` / `<id>.rbx` (searched in order)
    pub directories: Vec<PathBuf>,
    /// Download what the directories and the cache lack (through the asset worker)
    pub download: bool,
}

#[derive(Default)]
pub(crate) struct Loader {
    loading: Option<Loading>,
    /// The ids of clips registered in this engine (RegisterKeyframeSequence, RegisterAnimationClip)
    pub registered: FxHashMap<String, InstanceId>,
    pub next_registered: u64,
    /// AnimationClipProvider:RegisterActiveAnimationClip's instances: `active://N` is number N
    pub active_clips: Vec<InstanceId>,
    /// KeyframeSequenceProvider:RegisterActiveKeyframeSequence's, counted apart
    pub active_sequences: Vec<InstanceId>,
    /// Each registered clip as it was when registered, with the digest of that content: what the Get...Async members
    /// copy
    kept: FxHashMap<String, (u128, crate::instance::KeptTree)>,
    /// The copy GetKeyframeSequenceAsync made of each registered id, and GetAnimationClipAsync's: each gives the same
    /// instance every time
    sequence_copies: FxHashMap<String, InstanceId>,
    clip_copies: FxHashMap<String, InstanceId>,
    /// What each id that is not Active plays: the clip as it was when registered, None for an instance that is no clip
    snapshots: FxHashMap<String, Option<Arc<Clip>>>,
    /// File-backed AnimationIds already resolved cleanly in this engine (avoids re-statting disk and
    /// locking the process clip cache when many rigs load the same asset)
    resolved_files: FxHashMap<String, Arc<Clip>>,
    /// The id of each content registered ([`digest`])
    digests: FxHashMap<u128, String>,
    /// When each animation asset asked for arrives (by asset id)
    fetches: FxHashMap<String, f64>,
    /// Ids already warned about
    warned: Vec<String>,
    worker: Option<Downloader>,
}

pub(crate) fn loader(engine: &Engine) -> &RefCell<Loader> {
    &super::extension(engine).loader
}

/// Turns keyframe loading on for `engine` (before scripts load animations), and decodes the clips it has on disk ahead ([`warm`]).
pub fn enable(engine: &Engine, loading: Loading) {
    enable_cold(engine, loading.clone());
    if !cfg!(test) && warming() {
        warm(engine, &loading);
    }
}

/// [`enable`] without decoding ahead: `r-engine record` and `r-engine run`, whose runs load what their scripts ask for and
/// no more, and whose checkout's download cache holds every clip any run of it fetched
pub(crate) fn enable_cold(engine: &Engine, loading: Loading) {
    let mut slot = loader(engine).borrow_mut();
    slot.loading = Some(loading);
    slot.resolved_files.clear();
}

/// [`warm`]: `R_ENGINE_CLIP_WARM=0` turns it off, and with it a decode's wait for the same file's decode on another thread
/// ([`kept_made`]). It changes no result: only which thread decodes a clip, and when.
fn warming() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("R_ENGINE_CLIP_WARM").is_none_or(|value| value != "0"))
}

/// How many bytes of clip files [`warm`] decodes at most, the newest first (a checkout's download cache, which every run of it
/// filled, can hold thousands; a player's holds its place's)
const WARM_BYTES: u64 = 48 << 20;

/// Decodes the clip files `loading` reads (its directories', then the download cache's `<id>.rbxm` / `.rbxmx` / `.rbx`)
/// into the process's clips ([`clips`]) and the clip store, on a thread of their own below the normal priority: the newest
/// first, up to [`WARM_BYTES`]. A clip a script asks for while it is being decoded waits for that decode ([`kept_made`]); one
/// asked for before it is reached is decoded where it is asked for, as before, and then skipped. What a file notes is not kept
/// (the engine that reads it decodes it again, and warns), as on the download thread ([`prepare_clip`]).
pub(crate) fn warm(engine: &Engine, loading: &Loading) {
    let mut directories = loading.directories.clone();
    if let Ok(state) = crate::try_state_dir(&engine.options.repo) {
        directories.push(state.join("animations"));
    }
    let store = clip_store(engine);
    let spawned = std::thread::Builder::new().name("r-engine-clip-warm".into()).spawn(move || {
        crate::profiler::cpu::below_normal();
        warm_into(clips(), &warm_files(&directories, WARM_BYTES), store);
    });
    drop(spawned);
}

/// [`warm`]'s decodes of `files` into `cache` (and `store`), in their order
fn warm_into(cache: &Kept<Clip>, files: &[PathBuf], store: Option<Arc<crate::lua::modules::store::Store>>) {
    for path in files {
        let stored = store.clone().map(|store| (&STORED_CLIPS, store));
        let _ = kept_made(cache, path, stored, |dom| Clip::find(&FileTree(dom), dom.root_ref()));
    }
}

/// The clip files of `directories` ([`warm`]): each `<id>.<extension>` whose id is a number, the newest first, up to `budget`
/// bytes (a file past what is left of it is skipped, and the smaller ones after it still taken while they fit)
fn warm_files(directories: &[PathBuf], budget: u64) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let clip = path.extension().is_some_and(|extension| ["rbxm", "rbxmx", "rbx"].iter().any(|known| extension == *known))
                && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()));
            let Some(meta) = entry.metadata().ok().filter(|meta| clip && meta.is_file()) else { continue };
            found.push((meta.modified().ok(), meta.len(), path));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    let mut left = budget;
    found.into_iter().filter_map(|(_, len, path)| (len <= left).then(|| { left -= len; path })).collect()
}

/// What was made of model files, per process, by file and stamp.
type Kept<T> = Mutex<HashMap<PathBuf, (files::Stamp, Result<Arc<T>, String>)>>;

/// `make`'s result for model file `path`, made once per process while the file is unchanged. What reading it noted
/// (an archive's content that reads as empty: project::decode_model) is warned about in `engine`, and such a file is
/// read again next time, so every engine that loads it says so. Returns the value and whether it is clean (cacheable).
fn kept_checked<T>(engine: &Engine, cache: &Kept<T>, path: &Path, make: impl FnOnce(&WeakDom) -> Result<T, String>) -> Result<(Arc<T>, bool), String> {
    kept_stored(engine, cache, path, None, make)
}

/// How a value made of a model file is kept across processes ([`kept_stored`]): as bytes in a store, by the file's content
struct Stored<T> {
    /// The value the bytes hold, None for bytes it cannot read
    read: fn(&[u8]) -> Option<T>,
    write: fn(&T) -> Vec<u8>,
    /// The store's key for the file's bytes
    key: fn(&[u8]) -> crate::lua::modules::store::EntryKey,
}

/// [`kept_checked`], and with `stored` (how, and the store), the value is also kept in that store by the file's content: a
/// process that did not make it yet reads it from there instead of decoding the file again. Only a clean value is stored (one
/// whose file noted nothing), so one read back is clean too.
fn kept_stored<T>(
    engine: &Engine,
    cache: &Kept<T>,
    path: &Path,
    stored: Option<(&Stored<T>, Arc<crate::lua::modules::store::Store>)>,
    make: impl FnOnce(&WeakDom) -> Result<T, String>,
) -> Result<(Arc<T>, bool), String> {
    files::note(path);
    let (made, notes) = kept_made(cache, path, stored, make)?;
    crate::project::warn_notes(engine, &path.to_string_lossy(), &notes);
    made.map(|value| (value, notes.is_empty()))
}

/// [`kept_stored`] on any thread: the value, and what reading the file noted, for the engine that asked to warn about.
#[allow(clippy::type_complexity)]
fn kept_made<T>(
    cache: &Kept<T>,
    path: &Path,
    stored: Option<(&Stored<T>, Arc<crate::lua::modules::store::Store>)>,
    make: impl FnOnce(&WeakDom) -> Result<T, String>,
) -> Result<(Result<Arc<T>, String>, Vec<String>), String> {
    let stamp = files::stamp(path).ok_or_else(|| format!("{}: not found", path.display()))?;
    let cached = || cache.lock().unwrap().get(path).filter(|(kept, _)| *kept == stamp).map(|(_, made)| made.clone());
    if let Some(made) = cached() {
        return Ok((made, Vec::new()));
    }
    // (a file another thread is decoding into the same cache is waited for, not decoded twice: [`warm`])
    let _decoding = if warming() {
        let decoding = Decoding::of(cache, path);
        if let Some(made) = cached() {
            return Ok((made, Vec::new()));
        }
        Some(decoding)
    } else {
        None
    };
    let mut notes = Vec::new();
    let made = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display())).and_then(|bytes| {
        let key = stored.as_ref().map(|(how, _)| (how.key)(&bytes));
        if let (Some((how, store)), Some(key)) = (&stored, &key)
            && let Some(value) = store.get(key).and_then(|bytes| (how.read)(&bytes))
        {
            return Ok(value);
        }
        let value = crate::project::decode_model(&bytes).and_then(|(dom, noted)| {
            notes = noted;
            make(&dom)
        })?;
        if let (Some((how, store)), Some(key), true) = (&stored, key, notes.is_empty()) {
            store.put(key, Arc::from((how.write)(&value)));
        }
        Ok(value)
    });
    let made = made.map(Arc::new);
    if notes.is_empty() {
        cache.lock().unwrap().insert(path.to_path_buf(), (stamp, made.clone()));
    }
    Ok((made, notes))
}

/// The files being decoded into a cache ([`kept_made`]), by the cache's address and the file, and the signal that one is done
static DECODING: (Mutex<Option<HashSet<DecodingKey>>>, Condvar) = (Mutex::new(None), Condvar::new());

/// A file being decoded into a cache: the cache's address and the file
type DecodingKey = (usize, PathBuf);

/// A thread's claim to decode a file into a cache: taken once no other thread holds it (waiting for that one's decode to end),
/// given up when dropped
struct Decoding {
    key: DecodingKey,
}

impl Decoding {
    fn of<T>(cache: &Kept<T>, path: &Path) -> Self {
        let key = (cache as *const Kept<T> as usize, path.to_path_buf());
        let (lock, done) = &DECODING;
        let mut held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while held.as_ref().is_some_and(|held| held.contains(&key)) {
            held = done.wait(held).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        held.get_or_insert_with(HashSet::new).insert(key.clone());
        Decoding { key }
    }
}

impl Drop for Decoding {
    fn drop(&mut self) {
        let (lock, done) = &DECODING;
        let mut held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(held) = held.as_mut() {
            held.remove(&self.key);
        }
        done.notify_all();
    }
}

fn kept<T>(engine: &Engine, cache: &Kept<T>, path: &Path, make: impl FnOnce(&WeakDom) -> Result<T, String>) -> Result<Arc<T>, String> {
    kept_checked(engine, cache, path, make).map(|(value, _)| value)
}

/// The clip in model file `path` (decoded once per process while the file is unchanged).
pub fn clip_from_file(engine: &Engine, path: &Path) -> Result<Arc<Clip>, String> {
    clip_from_file_checked(engine, path).map(|(clip, _)| clip)
}

fn clip_from_file_checked(engine: &Engine, path: &Path) -> Result<(Arc<Clip>, bool), String> {
    let stored = clip_store(engine).map(|store| (&STORED_CLIPS, store));
    kept_stored(engine, clips(), path, stored, |dom| Clip::find(&FileTree(dom), dom.root_ref()))
}

fn clips() -> &'static Kept<Clip> {
    static CLIPS: std::sync::OnceLock<Kept<Clip>> = std::sync::OnceLock::new();
    CLIPS.get_or_init(Default::default)
}

/// Decodes a downloaded clip into [`clips`] on the thread that downloaded it. (One whose file notes something is not kept: the
/// engine reads it again and warns.)
fn prepare_clip(engine: &Engine) -> crate::fetches::Prepare {
    let store = clip_store(engine);
    Box::new(move |path| {
        let stored = store.map(|store| (&STORED_CLIPS, store));
        let _ = kept_made(clips(), path, stored, |dom| Clip::find(&FileTree(dom), dom.root_ref()));
    })
}

/// Decoded clips as the clip store keeps them ([`clip_store`])
const STORED_CLIPS: Stored<Clip> = Stored { read: super::kept_clip::read, write: super::kept_clip::write, key: stored_clip_key };

/// The clip store's key of the clip decoded from an animation file's `bytes` (the store is the decoding code's own:
/// [`clip_store`])
fn stored_clip_key(bytes: &[u8]) -> crate::lua::modules::store::EntryKey {
    use crate::lua::modules::store;
    let mut material = Vec::with_capacity(bytes.len() + 64);
    material.extend_from_slice(b"r-engine animation clip\0");
    material.extend_from_slice(bytes);
    store::EntryKey { kind: store::KIND_CLIP, hash: store::sha256(&material), source_len: bytes.len() as u64 }
}

/// The store decoded clips are kept in: `<state dir>/clip-store`, one per decoding code ([`clip_identity`])
fn clip_store(engine: &Engine) -> Option<Arc<crate::lua::modules::store::Store>> {
    let state = crate::try_state_dir(&engine.options.repo).ok()?;
    crate::lua::modules::store::derived_store(&state, "clip-store", clip_identity::get())
}

/// [`clip_from_file`] with the clips kept in `store`, decoded by `make` when it does not hold the file's (tests: a process's
/// first decode, and another process's read of what it stored)
#[cfg(test)]
pub(super) fn clip_from_file_stored(engine: &Engine, path: &Path, store: Arc<crate::lua::modules::store::Store>, make: impl FnOnce(&WeakDom) -> Result<Clip, String>) -> Result<Arc<Clip>, String> {
    kept_stored(engine, &Kept::default(), path, Some((&STORED_CLIPS, store)), make).map(|(clip, _)| clip)
}

/// [`warm_files`] (tests)
#[cfg(test)]
pub(super) fn files_to_warm(directories: &[PathBuf], budget: u64) -> Vec<PathBuf> {
    warm_files(directories, budget)
}

/// `files` decoded as [`warm`] decodes them, into a cache of their own, and each one's clip there (tests)
#[cfg(test)]
pub(super) fn warmed(files: &[PathBuf]) -> Vec<Option<Arc<Clip>>> {
    let cache = Kept::default();
    warm_into(&cache, files, None);
    let kept = cache.lock().unwrap();
    files.iter().map(|path| kept.get(path).and_then(|(_, made)| made.as_ref().ok().cloned())).collect()
}

/// How often `threads` threads asking at once for `path`'s clip in one cache decode it, each decode taking a while (tests)
#[cfg(test)]
pub(super) fn decodes_at_once(path: &Path, threads: usize) -> usize {
    let cache: Kept<Clip> = Kept::default();
    let decodes = std::sync::atomic::AtomicUsize::new(0);
    let ready = std::sync::Barrier::new(threads);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                ready.wait();
                let made = kept_made(&cache, path, None, |dom| {
                    decodes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    Clip::find(&FileTree(dom), dom.root_ref())
                });
                assert!(made.is_ok_and(|(made, _)| made.is_ok()), "every thread gets the clip");
            });
        }
    });
    decodes.into_inner()
}

/// Isolated in its own leaf module, so a change of `OUT_DIR/clip_identity.rs` rebuilds one small codegen unit
mod clip_identity {
    const DIGEST: &str = include!(concat!(env!("OUT_DIR"), "/clip_identity.rs"));

    #[inline(never)]
    pub(super) fn get() -> &'static str {
        std::hint::black_box(DIGEST)
    }
}

/// The KeyframeSequence in model file `path` as a plan to make it of (converted once per process
/// while the file is unchanged); of a CurveAnimation, the sequence made of it
/// ([`super::curve_clip::sequence`]).
fn sequence_from_file(engine: &Engine, path: &Path) -> Result<Arc<ModelPlan>, String> {
    static SEQUENCES: std::sync::OnceLock<Kept<ModelPlan>> = std::sync::OnceLock::new();
    kept(engine, SEQUENCES.get_or_init(Default::default), path, |dom| {
        let (node, curve) = clip::clip_node(&FileTree(dom), dom.root_ref())?;
        if curve {
            let (made, sequence) = super::curve_clip::sequence(&FileTree(dom), node);
            return Ok(ModelPlan::new(&engine.reflection, &made, &[sequence]));
        }
        Ok(ModelPlan::new(&engine.reflection, dom, &[node]))
    })
}

/// The clip in model file `path`, a KeyframeSequence or a CurveAnimation, as a plan to make it of.
fn animation_clip_from_file(engine: &Engine, path: &Path) -> Result<Arc<ModelPlan>, String> {
    static CLIPS: std::sync::OnceLock<Kept<ModelPlan>> = std::sync::OnceLock::new();
    kept(engine, CLIPS.get_or_init(Default::default), path, |dom| {
        let (node, _) = clip::clip_node(&FileTree(dom), dom.root_ref())?;
        Ok(ModelPlan::new(&engine.reflection, dom, &[node]))
    })
}

/// Where an AnimationId's keyframes are.
enum Found {
    /// Nothing to load: an empty id, or loading is off
    Nothing,
    /// A clip registered in this engine
    Registered(InstanceId),
    /// A model file (downloaded when it had to be)
    File(PathBuf),
    /// The model file of this name is on its way (a live engine: crate::fetches)
    Fetching(String),
}

/// Where the AnimationId `uri` resolves (the order above); Err when it could not load. (The files it
/// looks for are noted: files::note.) `again`: a download that failed is tried again (crate::fetches::Wanted).
fn locate(engine: &Engine, uri: &str, again: bool) -> Result<Found, String> {
    let found = locate_unnoted(engine, uri, again);
    // (an id no client can read fails the same way every run, and so does one only the noted files could hold)
    let files_alone = engine.options.offline && reads_without_clip(uri);
    if !files_alone && found.as_ref().is_err_and(|error| !error.starts_with(content_id::INVALID)) {
        files::note_unchecked("an animation failed to load");
    }
    found
}

fn locate_unnoted(engine: &Engine, uri: &str, again: bool) -> Result<Found, String> {
    if uri.is_empty() {
        return Ok(Found::Nothing);
    }
    let slot = loader(engine);
    if let Some(found) = active_clip(engine, uri) {
        return found.map(Found::Registered);
    }
    let registered = slot.borrow().registered.get(uri.trim()).copied();
    if let Some(sequence) = registered {
        if engine.state.borrow().dom.get(sequence).is_none() {
            return Err(format!("{uri}: its registered KeyframeSequence was destroyed"));
        }
        return Ok(Found::Registered(sequence));
    }
    // (an id a client cannot read raises its error whether or not this engine loads files: content_id::animation)
    let id = content_id::animation(uri)?;
    let Some(loading) = slot.borrow().loading.clone() else { return Ok(Found::Nothing) };
    let Some(id) = id else { return Err(format!("{uri}: names no asset")) };
    for directory in &loading.directories {
        for extension in ["rbxm", "rbxmx", "rbx"] {
            let file = directory.join(format!("{id}.{extension}"));
            files::note(&file);
            if files::is_file(&file) {
                return Ok(Found::File(file));
            }
        }
    }
    let cache = crate::state_dir(&engine.options.repo).join("animations");
    let cached = cache.join(format!("{id}.rbxm"));
    files::note(&cached);
    if !loading.download || engine.options.offline && reads_without_clip(uri) {
        if files::is_file(&cached) {
            return Ok(Found::File(cached));
        }
        return Err(format!("{uri}: not in {} or the --animations directories", cache.display()));
    }
    let wanted = Wanted { uri, asset: AssetRef::latest(id), cached: &cached, cache: &cache, again, fresh: false };
    Ok(match crate::fetches::have(engine, &wanted, || Some(prepare_clip(engine)))? {
        Have::Here => Found::File(cached),
        Have::Fetching => {
            // (the wait a client's first fetch takes counts from here: [`arrival`])
            arrival(engine, uri);
            Found::Fetching(crate::fetches::file_name(&cached))
        }
    })
}

/// Why a file that is on its way cannot be read yet, for a caller that did not wait for it
pub(crate) fn on_its_way(uri: &str) -> String {
    format!("{uri}: still downloading")
}

/// What stands for the content of `root` and its descendants: their classes, names, stored properties, attributes and
/// tags, in order. Two instances built the same way have the same; a property that holds an instance counts as set,
/// whichever instance it is.
fn digest(state: &crate::State, reflection: &crate::Reflection, root: InstanceId) -> u128 {
    use std::{fmt::Write, hash::Hasher};
    let (mut first, mut second) = (std::collections::hash_map::DefaultHasher::new(), rustc_hash::FxHasher::default());
    let mut text = String::new();
    let mut stack = vec![(root, 0u32)];
    while let Some((id, depth)) = stack.pop() {
        let instance = state.dom.at(id);
        text.clear();
        let _ = write!(text, "{depth}|{}|{:?}|", reflection.class(instance.class).name, instance.name);
        for entry in instance.props().iter() {
            let _ = match entry.1.as_instance() {
                Some(_) => write!(text, "{}=instance;", entry.0),
                None => write!(text, "{}={:?};", entry.0, entry.1),
            };
        }
        let _ = write!(text, "|{:?}|{:?}", instance.cold().attributes, instance.cold().tags);
        first.write(text.as_bytes());
        second.write(text.as_bytes());
        stack.extend(instance.children.iter().rev().map(|&child| (child, depth + 1)));
    }
    (first.finish() as u128) << 64 | second.finish() as u128
}

/// The number of an `active://N` id: None for an id of another kind, Err for one that is not a whole number
/// (measured: "active://x", "active://-1" and "active://" raise this from LoadAnimation).
fn active_number(uri: &str) -> Option<Result<usize, String>> {
    let digits = uri.trim().strip_prefix("active://")?;
    Some(match digits.parse::<usize>() {
        Ok(number) if digits.bytes().all(|byte| byte.is_ascii_digit()) => Ok(number),
        _ => Err("Invalid 'active' animation format: it should be active://ID".to_string()),
    })
}

fn unknown_active(uri: &str) -> String {
    format!("Unknown 'active' animation: '{}'", uri.trim())
}

/// The clip an `active://N` id plays: the instance AnimationClipProvider:RegisterActiveAnimationClip registered as
/// number N, a CurveAnimation or a KeyframeSequence. None for an id of another kind; Err is what LoadAnimation and
/// GetAnimationClipAsync raise. Measured in Studio 0.747: the two providers count their active ids apart and a
/// track looks only here, so the id KeyframeSequenceProvider:RegisterActiveKeyframeSequence returned plays the
/// AnimationClipProvider's clip of that number, or raises when there is none.
pub(crate) fn active_clip(engine: &Engine, uri: &str) -> Option<Result<InstanceId, String>> {
    Some(active_number(uri)?.and_then(|number| loader(engine).borrow().active_clips.get(number).copied().ok_or_else(|| unknown_active(uri))))
}

/// The same in KeyframeSequenceProvider's own list (GetKeyframeSequenceAsync).
fn active_sequence(engine: &Engine, uri: &str) -> Option<Result<InstanceId, String>> {
    Some(active_number(uri)?.and_then(|number| loader(engine).borrow().active_sequences.get(number).copied().ok_or_else(|| unknown_active(uri))))
}

/// KeyframeSequenceProvider:RegisterKeyframeSequence and AnimationClipProvider:RegisterAnimationClip: the id of
/// `instance`, a CurveAnimation (`curve` Some(true)), a KeyframeSequence (Some(false)) or something that is no clip
/// (None; the first of the two takes one). Measured in Studio 0.747: the id stands for the content. Registering the
/// same clip again, a clone of it or another built the same way gives the same id, and a clip changed in any way (a
/// key, its name, an attribute) gives another; a track of the id plays the clip as it was when registered, whatever
/// became of the instance since. Studio's id is 32 hexadecimal digits of that content; here the ids count up, one
/// per content. The id of what is no clip plays nothing (a track of Length 0 that stays at 0 s).
///
/// GetKeyframeSequenceAsync and GetAnimationClipAsync give the clip as it was registered too (measured). So a clip is
/// kept here as data when it is registered (instance::KeptTree: its classes, names and stored properties, which
/// share what they hold with the instance's): no instance is made, no id or signal is used and no cost is charged,
/// so a script sees nothing of it (`registering_a_clip_makes_nothing_a_script_sees` times it). A clip that is not
/// Archivable is registered as what is no clip (measured: its track has Length 0, GetKeyframeSequenceAsync gives an
/// empty KeyframeSequence after raising once ([`sequence`]) and GetAnimationClipAsync never answers), and a
/// descendant that is not Archivable is left out of the copies.
pub(crate) fn register(engine: &Engine, instance: InstanceId, curve: Option<bool>) -> String {
    let slot = loader(engine);
    let state = engine.state.borrow();
    let kept = curve.and_then(|_| crate::instance::KeptTree::of(&state, instance));
    // (measured: two different sequences that are not Archivable get one id, which is not the id of a Part)
    let content = if curve.is_some() && kept.is_none() { 0 } else { digest(&state, &engine.reflection, instance) };
    if let Some(uri) = slot.borrow().digests.get(&content) {
        return uri.clone();
    }
    let clip = curve.filter(|_| kept.is_some()).map(|curve| Arc::new(Clip::of(&EngineTree { state: &state, reflection: &engine.reflection }, instance, curve)));
    drop(state);
    let uri = {
        let mut loader = slot.borrow_mut();
        loader.next_registered += 1;
        let uri = format!("rbxtemp://{}", loader.next_registered);
        loader.registered.insert(uri.clone(), instance);
        loader.snapshots.insert(uri.clone(), clip);
        if let Some(kept) = kept {
            loader.kept.insert(uri.clone(), (content, kept));
        }
        loader.digests.insert(content, uri.clone());
        uri
    };
    engine.state.borrow_mut().dom.pin(instance);
    uri
}

/// Whether `uri` is the id of a registered instance that is no clip.
fn no_clip(engine: &Engine, uri: &str) -> bool {
    matches!(loader(engine).borrow().snapshots.get(uri.trim()), Some(None))
}

/// GetKeyframeSequenceAsync's error for the id of what is no clip, the first time ([`sequence`]): Studio's text.
pub const NOT_VALID: &str = "KeyframeSequence loaded is not valid.";

/// GetAnimationClipAsync's error for an id that never answers ([`animation_clip`]).
pub const NEVER: &str = "never";

/// What an AnimationId plays ([`resolve`])
pub(crate) enum Plays {
    Nothing,
    Clip(Arc<Clip>),
    /// The clip of the file of this name, which is on its way (crate::fetches)
    Fetching(String),
}

/// What the AnimationId `uri` plays: Nothing when there is nothing to load (an empty id, or loading
/// is off), Err when it could not load. `again`: as [`locate`]'s.
pub(crate) fn resolve(engine: &Engine, uri: &str, again: bool) -> Result<Plays, String> {
    {
        let slot = loader(engine).borrow();
        if let Some(kept) = slot.snapshots.get(uri.trim()) {
            return Ok(kept.clone().map_or(Plays::Nothing, Plays::Clip));
        }
        if let Some(cached) = slot.resolved_files.get(uri) {
            return Ok(Plays::Clip(cached.clone()));
        }
    }
    match locate(engine, uri, again)? {
        Found::Nothing => Ok(Plays::Nothing),
        Found::Fetching(file) => Ok(Plays::Fetching(file)),
        Found::Registered(registered) => {
            let state = engine.state.borrow();
            let tree = EngineTree { state: &state, reflection: &engine.reflection };
            Ok(Plays::Clip(Arc::new(Clip::of(&tree, registered, is_curve(engine, &state, registered)))))
        }
        Found::File(file) => {
            let (clip, clean) = clip_from_file_checked(engine, &file)?;
            if clean {
                loader(engine).borrow_mut().resolved_files.insert(uri.to_string(), clip.clone());
            }
            Ok(Plays::Clip(clip))
        }
    }
}

pub(crate) fn is_curve(engine: &Engine, state: &crate::State, clip: InstanceId) -> bool {
    state.dom.get(clip).is_some_and(|instance| engine.reflection.class(instance.class).name.as_ref() == "CurveAnimation")
}

/// Whether the registered clip `uri` names no longer has the content it was registered with.
fn changed_since(engine: &Engine, uri: &str, registered: InstanceId) -> bool {
    let state = engine.state.borrow();
    if state.dom.get(registered).is_none() {
        return true;
    }
    let now = digest(&state, &engine.reflection, registered);
    loader(engine).borrow().kept.get(uri.trim()).is_some_and(|(then, _)| *then != now)
}

/// A copy of the registered clip `uri` names as it was registered, as new unparented instances. GetAnimationClipAsync's
/// (`bare` false) is a clone of the instance while that still has the content it was registered with, as before
/// clips were kept, else made from what was kept; GetKeyframeSequenceAsync's (`bare`) is always made from what was
/// kept, without the clip's own Name, attributes and tags (measured: a sequence named "Seq" with an attribute and a
/// tag comes back named "KeyframeSequence" with neither, its Loop, Priority and everything below it as they were).
fn copy_of_registered(engine: &Engine, uri: &str, registered: InstanceId, bare: bool) -> Option<InstanceId> {
    if !bare && !changed_since(engine, uri, registered) {
        return crate::lua::instance::clone(engine, registered);
    }
    let slot = loader(engine).borrow();
    let (_, kept) = slot.kept.get(uri.trim())?;
    let mut state = engine.state.borrow_mut();
    let copy = kept.make(&mut state, &engine.reflection, bare);
    // (priced as the clone it stands for, without the first-of-a-frame and cold-source parts: cost.rs)
    let work: f64 = kept.nodes().iter().map(|node| crate::cost::cloned(&engine.reflection, node.class)).sum();
    state.sched.charge(work);
    crate::boundary::add_cost(work);
    Some(copy)
}

/// The copy one of the two Get...Async members gave of id `uri` before, if it did (measured, Studio 0.747 for a registered id
/// and a 0.747 playing client and server for an asset's: each gives the same instance every time, also after a script
/// renamed, emptied or destroyed it, the two members' copies are two, and an asset's id in any of its forms is one;
/// animation_clips.luau). The Luau stubs ask first ([`kept_copy`]): a copy given before comes back without a yield.
fn earlier_copy(engine: &Engine, uri: &str, sequences: bool) -> Option<InstanceId> {
    let key = copy_key(engine, uri)?;
    let slot = loader(engine).borrow();
    let found = if sequences { &slot.sequence_copies } else { &slot.clip_copies }.get(&key).copied()?;
    engine.state.borrow().dom.get(found).map(|_| found)
}

/// The copy [`earlier_copy`] keeps for `uri`, for the providers' stubs (lua/stubs.rs): the members yield only for an id they
/// have not given yet.
pub fn kept_copy(engine: &Engine, uri: &str, sequences: bool) -> Option<InstanceId> {
    earlier_copy(engine, uri, sequences)
}

/// What the copies are kept by: an asset's id (its forms are one asset), or an id this engine gave out as written; none for
/// text that names neither (no copy is kept of it).
fn copy_key(engine: &Engine, uri: &str) -> Option<String> {
    match content_id::animation(uri) {
        Ok(Some(id)) => Some(format!("rbxassetid://{id}")),
        _ => is_registered(engine, uri).then(|| uri.trim().to_string()),
    }
}

/// Keeps `copy` as the one [`earlier_copy`] returns for `uri` from now on (kept alive without script references).
fn keep_copy(engine: &Engine, uri: &str, sequences: bool, copy: InstanceId) -> InstanceId {
    let Some(key) = copy_key(engine, uri) else { return copy };
    let mut slot = loader(engine).borrow_mut();
    if sequences { &mut slot.sequence_copies } else { &mut slot.clip_copies }.insert(key, copy);
    engine.state.borrow_mut().dom.pin(copy);
    copy
}

/// KeyframeSequenceProvider's copy of an asset's sequence, as of a registered one ([`copy_of_registered`]'s `bare`): its root
/// named "KeyframeSequence", without attributes or tags (measured, a 0.747 playing client and server: a Keyframe keeps its own;
/// animation_clips.luau).
fn bare_root(engine: &Engine, copy: InstanceId) -> InstanceId {
    let mut state = engine.state.borrow_mut();
    let target = state.dom.at_mut(copy);
    target.set_props(target.props().copied_without(crate::K::Name as crate::NameId));
    target.set_attributes(Default::default());
    target.set_tags(Default::default());
    state.dom.refresh_name(&engine.reflection, copy);
    copy
}

/// A new, unparented copy of the KeyframeSequence the AnimationId `uri` names
/// (KeyframeSequenceProvider:GetKeyframeSequenceAsync): the registered sequence cloned, else the
/// file's sequence made as instances. Err when it could not load or there is nothing to load.
pub fn sequence(engine: &Engine, uri: &str) -> Result<InstanceId, String> {
    // (measured: the id of an instance that is no clip raises [`NOT_VALID`] the first time it is asked for in a
    // session, and from then on gives one KeyframeSequence without keyframes, the same instance every time)
    if no_clip(engine, uri) {
        if let Some(copy) = earlier_copy(engine, uri, true) {
            return Ok(copy);
        }
        let dom = WeakDom::new(rbx_dom_weak::InstanceBuilder::new("KeyframeSequence"));
        let plan = ModelPlan::new(&engine.reflection, &dom, &[dom.root_ref()]);
        let made = plan.instantiate(engine, None).first().copied().ok_or_else(|| format!("{uri}: no KeyframeSequence could be made of it"))?;
        keep_copy(engine, uri, true, made);
        return Err(NOT_VALID.into());
    }
    // (measured: an `active://` id is looked up among KeyframeSequenceProvider's own, whose instance itself comes back;
    // one of AnimationClipProvider's is unknown here)
    if let Some(found) = active_sequence(engine, uri) {
        return found;
    }
    if let Some(copy) = earlier_copy(engine, uri, true) {
        return Ok(copy);
    }
    sequence_made(engine, uri).map(|copy| keep_copy(engine, uri, true, copy))
}

fn sequence_made(engine: &Engine, uri: &str) -> Result<InstanceId, String> {
    match locate(engine, uri, false)? {
        Found::Fetching(_) => Err(on_its_way(uri)),
        Found::Nothing if uri.is_empty() => Err(content_id::null_id()),
        Found::Nothing => Err(format!("{uri}: this engine loads no animation files")),
        Found::Registered(registered) => {
            let made = {
                let state = engine.state.borrow();
                let slot = loader(engine).borrow();
                // (of the clip as it was registered)
                match slot.kept.get(uri.trim()).map(|(_, kept)| kept) {
                    Some(kept) => {
                        let tree = clip::KeptView { tree: kept, reflection: &engine.reflection };
                        (tree.class(0) == "CurveAnimation").then(|| super::curve_clip::sequence(&tree, 0))
                    }
                    None => is_curve(engine, &state, registered).then(|| {
                        let tree = EngineTree { state: &state, reflection: &engine.reflection };
                        super::curve_clip::sequence(&tree, registered)
                    }),
                }
            };
            match made {
                Some((dom, sequence)) => {
                    let plan = ModelPlan::new(&engine.reflection, &dom, &[sequence]);
                    plan.instantiate(engine, None).first().copied().ok_or_else(|| format!("{uri}: no KeyframeSequence could be made of it"))
                }
                None => copy_of_registered(engine, uri, registered, true).ok_or_else(|| format!("{uri}: its registered KeyframeSequence was not kept")),
            }
        }
        Found::File(file) => {
            let plan = sequence_from_file(engine, &file)?;
            let made = plan.instantiate(engine, None).first().copied();
            made.map(|copy| bare_root(engine, copy)).ok_or_else(|| format!("{}: the asset holds no KeyframeSequence", file.display()))
        }
    }
}

/// The clip the AnimationId `uri` names (AnimationClipProvider:GetAnimationClipAsync): a new,
/// unparented copy of the registered clip or of the file's, a KeyframeSequence or a CurveAnimation
/// as it is; the registered instance itself for an `active://` id (measured in Studio 0.747). Err
/// when it could not load or there is nothing to load: [`NEVER`] for the id of a registered instance
/// that is no clip, which Studio never answers (the call was still waiting after 110 s).
pub fn animation_clip(engine: &Engine, uri: &str) -> Result<InstanceId, String> {
    if no_clip(engine, uri) {
        return Err(NEVER.into());
    }
    if let Some(copy) = earlier_copy(engine, uri, false) {
        return Ok(copy);
    }
    animation_clip_made(engine, uri).map(|copy| keep_copy(engine, uri, false, copy))
}

fn animation_clip_made(engine: &Engine, uri: &str) -> Result<InstanceId, String> {
    match locate(engine, uri, false)? {
        Found::Fetching(_) => Err(on_its_way(uri)),
        Found::Nothing if uri.is_empty() => Err(content_id::null_id()),
        Found::Nothing => Err(format!("{uri}: this engine loads no animation files")),
        Found::Registered(registered) if uri.trim().starts_with("active://") => Ok(registered),
        Found::Registered(registered) => copy_of_registered(engine, uri, registered, false).ok_or_else(|| format!("{uri}: its registered clip was not kept")),
        Found::File(file) => {
            let plan = animation_clip_from_file(engine, &file)?;
            plan.instantiate(engine, None).first().copied().ok_or_else(|| format!("{}: the asset holds no animation clip", file.display()))
        }
    }
}

/// Whether `uri` is an id this engine gave out: a registered clip's, or an `active://` one.
pub(crate) fn is_registered(engine: &Engine, uri: &str) -> bool {
    uri.trim().starts_with("active://") || loader(engine).borrow().registered.contains_key(uri.trim())
}

/// Whether `uri` names the asset of a default character's mood (world/character_mood.rs), which every client with such a character
/// plays: a track of it reads the same without its clip (Length 0, Looped false), so a run that cannot load it says nothing, and
/// one that is offline does not start the worker for it.
pub(crate) fn reads_without_clip(uri: &str) -> bool {
    content_id::animation(uri).ok().flatten().is_some_and(crate::world::character_mood::is_default)
}

/// When the animation asset `uri` arrives in this engine: its first request starts its fetch
/// ([`crate::cost::ANIMATION_FETCH`]); later requests share it (an id's forms are one asset, and every
/// form of one names its latest version: content_id::animation).
pub(crate) fn arrival(engine: &Engine, uri: &str) -> f64 {
    let key = content_id::animation(uri).ok().flatten().map_or_else(|| uri.trim().to_string(), |id| id.to_string());
    let now = engine.state.borrow().sched.now;
    *loader(engine).borrow_mut().fetches.entry(key).or_insert(now + crate::cost::ANIMATION_FETCH)
}

/// What ContentProvider:PreloadAsync makes of the AnimationId `uri`: whether it names an asset to fetch (a file
/// found: a registered sequence is the engine's own, and nothing found loads nothing), and whether it reports it loaded
/// (AssetFetchStatus Success: an id that resolves, or any a client can read in an engine that loads no files).
/// Measured in Studio 0.747's client (2026-11-24): an id the Animator cannot read fails, so does one that names no
/// asset or one not found, and so does `rbxassetid://N#x`, whose track still loads.
/// `again`: as [`locate`]'s. None while it is on its way (a live engine).
pub(crate) fn preloaded(engine: &Engine, uri: &str, again: bool) -> Option<(bool, bool)> {
    let found = locate_unnoted(engine, uri, again);
    if matches!(found, Ok(Found::Fetching(_))) {
        return None;
    }
    let fetched = !uri.trim().is_empty() && !is_registered(engine, uri) && matches!(found, Ok(Found::File(_)));
    Some((fetched, !uri.contains('#') && found.is_ok()))
}

/// Whether the AnimationId `uri` names a file that is on its way (the `...Async` members wait for it). `again`: as [`locate`]'s.
pub(crate) fn fetching(engine: &Engine, uri: &str, again: bool) -> bool {
    !is_registered(engine, uri) && matches!(locate_unnoted(engine, uri, again), Ok(Found::Fetching(_)))
}

/// Whether this run downloads assets
pub(crate) fn downloads(engine: &Engine) -> bool {
    loader(engine).borrow().loading.as_ref().is_some_and(|loading| loading.download)
}

/// Downloads `asset`, which content id `uri` names, into `cached` the way keyframes download (the same switch and
/// worker), the call waiting for it: what [`crate::fetches::have`] does in a run without live fetches.
pub(crate) fn fetch(engine: &Engine, uri: &str, asset: AssetRef, cache: &Path, cached: &Path) -> Result<(), String> {
    if !downloads(engine) {
        return Err(format!("{uri}: this run downloads no assets"));
    }
    let mut loader = loader(engine).borrow_mut();
    let downloader = loader.worker.get_or_insert_with(|| Downloader::new(&engine.options.repo, engine.options.offline));
    crate::timing::time("animations: download", || downloader.download(&engine.options.repo, &asset.worker_uri(), cache, cached))
}

/// What downloads asset files into the state dir's caches: an asset worker, started at its first download
pub(crate) struct Downloader {
    #[cfg(feature = "bundles")]
    worker: crate::project::model_assets::AssetWorker,
}

impl Downloader {
    #[cfg(feature = "bundles")]
    pub(crate) fn new(repo: &Path, offline: bool) -> Self {
        Self { worker: crate::project::model_assets::AssetWorker::new(repo, offline) }
    }

    #[cfg(not(feature = "bundles"))]
    pub(crate) fn new(_: &Path, _: bool) -> Self {
        Self {}
    }

    /// Downloads the asset of `uri` into `cached`, in folder `cache`. The worker is asked for it by its numbers alone
    /// ([`AssetRef::worker_uri`]), never by a script's text.
    #[cfg(feature = "bundles")]
    pub(crate) fn download(&mut self, repo: &Path, uri: &str, cache: &Path, cached: &Path) -> Result<(), String> {
        // Standalone only: the worker runs in the state dir and is sent an absolute path, so compare with its reply and copy
        // to that same path. A host's `cached` stays as it passed it, as before standalone binaries.
        let absolute_cached = if crate::is_standalone(repo) { Some(crate::project::model_assets::absolute_path(cached)?) } else { None };
        let cached = absolute_cached.as_deref().unwrap_or(cached);
        std::fs::create_dir_all(cache).map_err(|error| format!("{}: {error}", cache.display()))?;
        let file = self.worker.fetch_asset(uri, cached)?;
        // A standalone worker can name the file it wrote by a link or another spelling of the same path (a state dir behind a
        // link, say). Copying a file onto itself would truncate it, so compare identity, not only the path text.
        let is_standalone = absolute_cached.is_some();
        let worker_wrote_it_there = file == cached || (is_standalone && crate::files::same_file(&file, cached));
        if !worker_wrote_it_there {
            std::fs::copy(&file, cached).map_err(|error| format!("{}: {error}", cached.display()))?;
        }
        Ok(())
    }

    #[cfg(not(feature = "bundles"))]
    pub(crate) fn download(&mut self, _: &Path, uri: &str, _: &Path, _: &Path) -> Result<(), String> {
        Err(format!("{uri}: this build downloads no assets"))
    }
}

/// Whether `uri`'s failure is new to this engine (warn once).
pub(crate) fn first_failure(engine: &Engine, uri: &str) -> bool {
    let mut loader = loader(engine).borrow_mut();
    if loader.warned.iter().any(|seen| seen == uri) {
        return false;
    }
    loader.warned.push(uri.to_string());
    true
}

/// Stops the download worker (a process that exits next: record::run::release).
pub fn stop(engine: &Engine) {
    if let Some(found) = engine.extension::<super::AnimationExtension>() {
        found.loader.borrow_mut().worker = None;
    }
}
