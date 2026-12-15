//! Layout engine (phase 2 of the native engine): a bit-exact port of `runtime/layout/init.luau`
//! (sizes, AutomaticSize, constraints, list / grid / page / table layouts, flex, scrolling, text
//! bounds, float32 emulation, incremental invalidation and record versions), `install.luau`
//! (computed-property getters with lazy layout, invalidation hooks, the per-frame pass, CanvasPosition
//! clamping, UIPageLayout navigation) and `clipping.luau`.
//!
//! State lives in [`Layout`] (one per engine, `Engine::layout`). A pass borrows it together with the
//! engine state, hooks and text engine ([`Pass`]); property writes made by the pass reach the
//! invalidation hook while the layout is borrowed, which ignores them exactly as the Luau hook
//! ignores computed properties and `Layout.Writing` writes.
//!
//! Reading results: `engine.layout().borrow()` -> `Layout::record(id)` (the Luau `Layout.Records`),
//! [`record::absolute_position`], `Layout::changed_records` (for retained export).

pub mod ids;
mod install;
mod pass;
pub mod record;
#[cfg(test)]
mod tests;

use std::time::Instant;

use rustc_hash::{FxHashMap, FxHashSet};

pub use install::{displayed_roots, ensure, ensure_uncharged, ensure_with_state, install, install_server, invalidate, mark_changed, pages, resize_screen, set_track_churn, start, stats_snapshot, take_churn, topbar_moved, turn_page, update_all};
pub use record::{Rect, Record, ScrollBars, TextInfo, Transform, absolute_position};

use crate::{InstanceId, K, NameId, Reflection, State, styles};
use ids::{Ids, P};

type SlotChunk<T> = Option<Box<[Option<(u32, T)>]>>;

/// Per-instance storage indexed by arena slot, guarded by the id's generation (slots may be reused
/// by instance GC: a stale entry never answers for a new instance).
///
/// The slots are kept in fixed-size chunks made as they are first written: storage grows by a chunk,
/// never by moving what is there. (One growing vector of records moved tens of megabytes whenever
/// the arena passed a power of two, in every per-instance store at once: a 20-40 ms layout pass in a
/// story whose rebuilt UI keeps its old instances alive.)
pub struct Slots<T> {
    chunks: Vec<SlotChunk<T>>,
}

const SLOT_CHUNK_BITS: usize = 8;
const SLOT_CHUNK: usize = 1 << SLOT_CHUNK_BITS;

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Slots { chunks: Vec::new() }
    }
}

impl<T> Slots<T> {
    #[inline]
    fn slot(&self, index: usize) -> Option<&Option<(u32, T)>> {
        self.chunks.get(index >> SLOT_CHUNK_BITS)?.as_ref().map(|chunk| &chunk[index & (SLOT_CHUNK - 1)])
    }

    #[inline]
    fn slot_mut(&mut self, index: usize) -> Option<&mut Option<(u32, T)>> {
        self.chunks.get_mut(index >> SLOT_CHUNK_BITS)?.as_mut().map(|chunk| &mut chunk[index & (SLOT_CHUNK - 1)])
    }

    #[inline]
    pub fn get(&self, id: InstanceId) -> Option<&T> {
        match self.slot(id.index as usize) {
            Some(Some((generation, value))) if *generation == id.generation => Some(value),
            _ => None,
        }
    }

    #[inline]
    pub fn get_mut(&mut self, id: InstanceId) -> Option<&mut T> {
        match self.slot_mut(id.index as usize) {
            Some(Some((generation, value))) if *generation == id.generation => Some(value),
            _ => None,
        }
    }

    #[inline]
    pub fn set(&mut self, id: InstanceId, value: T) {
        let index = id.index as usize;
        let chunk = index >> SLOT_CHUNK_BITS;
        if self.chunks.len() <= chunk {
            self.chunks.resize_with(chunk + 1, || None);
        }
        let chunk = self.chunks[chunk].get_or_insert_with(|| (0..SLOT_CHUNK).map(|_| None).collect());
        chunk[index & (SLOT_CHUNK - 1)] = Some((id.generation, value));
    }

    #[inline]
    pub fn take(&mut self, id: InstanceId) -> Option<T> {
        let slot = self.slot_mut(id.index as usize)?;
        match slot {
            Some((generation, _)) if *generation == id.generation => slot.take().map(|(_, value)| value),
            _ => None,
        }
    }

    /// The number of stored values (diagnostics and tests)
    pub fn count(&self) -> usize {
        self.chunks.iter().flatten().map(|chunk| chunk.iter().filter(|slot| slot.is_some()).count()).sum()
    }
}

/// [`Slots`] of large values that only some instances have (a layout record is 224 bytes and half
/// of a UI's instances are decorations and layouts without one; one text label in a hundred
/// instances keeps a sticky text; an export entry exists for visited GUI nodes): a slot holds a
/// pointer, so an instance without the value costs 16 bytes in the store, not the value's size.
/// (Inline, a story that kept the UIs it rebuilt paid ~1.4 KB of empty slots per instance.)
pub struct BoxSlots<T>(Slots<Box<T>>);

impl<T> Default for BoxSlots<T> {
    fn default() -> Self {
        BoxSlots(Slots::default())
    }
}

impl<T> BoxSlots<T> {
    #[inline]
    pub fn get(&self, id: InstanceId) -> Option<&T> {
        self.0.get(id).map(|value| &**value)
    }

    #[inline]
    pub fn get_mut(&mut self, id: InstanceId) -> Option<&mut T> {
        self.0.get_mut(id).map(|value| &mut **value)
    }

    #[inline]
    pub fn set(&mut self, id: InstanceId, value: T) {
        // (the slot's allocation is reused when it has one)
        match self.0.get_mut(id) {
            Some(held) => **held = value,
            None => self.0.set(id, Box::new(value)),
        }
    }

    #[inline]
    pub fn take(&mut self, id: InstanceId) -> Option<T> {
        self.0.take(id).map(|value| *value)
    }

    pub fn count(&self) -> usize {
        self.0.count()
    }
}

/// A ComputeSize result (width, height, text box, base size, child measure size, held size).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sized {
    pub w: f64,
    pub h: f64,
    pub text_box: Option<f64>,
    pub base_w: f64,
    pub base_h: f64,
    pub measure_w: Option<f64>,
    pub measure_h: Option<f64>,
    /// What an automatic parent measures this object at on an automatic axis whose UISizeConstraint MaxSize
    /// cut it: its content clamped by the constraint plus its padding offsets (None when that is not wider).
    pub held_w: Option<f64>,
    pub held_h: Option<f64>,
    /// A text object's TextBounds as this measure laid its text out (absolute px).
    pub bounds: Option<(f64, f64)>,
    /// The room an object automatic on one axis with a UIAspectRatioConstraint gives its children to grow into on
    /// that axis (local units, inside its padding); see ComputeSize.
    pub grow: Option<(Option<f64>, Option<f64>)>,
    /// What the plain children of an automatic object with a UIAspectRatioConstraint size their scale Size against on
    /// its automatic axes, instead of its box less its padding (local units); see ComputeSize.
    pub basis: Option<(Option<f64>, Option<f64>)>,
    /// Where the children of an automatic XY object with a UIAspectRatioConstraint start below its top when its box is
    /// shorter than its top and bottom padding: the box less the bottom padding (local units); see ComputeSize.
    pub start_y: Option<f64>,
}

/// ComputeSize's inputs (the memo key; compared with Luau `==`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SizeArgs {
    pub parent_w: f64,
    pub parent_h: f64,
    pub scale: f64,
    pub available: Option<f64>,
    pub measure_parent_w: Option<f64>,
    pub measure_parent_h: Option<f64>,
    pub available_h: Option<f64>,
    pub full_w: Option<f64>,
    pub full_h: Option<f64>,
}

/// TextCarries entry: the local box a text child's text stays laid out in, a kept AutomaticSize Y
/// height, or a kept automatic width.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CarryEntry {
    pub height: Option<f64>,
    pub width: Option<f64>,
}

/// TextCarries of one object: its carried children in the order the measure met them. A child is found through
/// `index` once there are more than [`CarryList::SCAN`] of them: a list of 10,000 carried labels searched child by
/// child, on insert and again on every lookup, was 100 million comparisons a measure.
#[derive(Default)]
pub(crate) struct CarryList {
    entries: Vec<(InstanceId, CarryEntry)>,
    /// child -> its place in `entries` (empty while `entries` is short enough to scan)
    index: FxHashMap<InstanceId, u32>,
}

impl CarryList {
    /// The longest list searched entry by entry
    const SCAN: usize = 8;

    #[inline]
    fn place(&self, child: InstanceId) -> Option<usize> {
        #[cfg(test)]
        if SCAN_CARRIES.with(|scan| scan.get()) {
            return self.scan(child);
        }
        if self.entries.len() <= Self::SCAN {
            self.scan(child)
        } else {
            #[cfg(test)]
            CARRY_COMPARISONS.with(|count| count.set(count.get() + 1));
            self.index.get(&child).map(|&place| place as usize)
        }
    }

    /// `child`'s place by a search entry by entry
    #[inline]
    fn scan(&self, child: InstanceId) -> Option<usize> {
        let found = self.entries.iter().position(|(other, _)| *other == child);
        #[cfg(test)]
        CARRY_COMPARISONS.with(|count| count.set(count.get() + found.map_or(self.entries.len(), |place| place + 1) as u64));
        found
    }

    /// Sets `child`'s entry: a child set again keeps its place and takes the new entry.
    pub fn set(&mut self, child: InstanceId, entry: CarryEntry) {
        #[cfg(test)]
        CARRY_CALLS.with(|calls| calls.set((calls.get().0 + 1, calls.get().1)));
        match self.place(child) {
            Some(place) => self.entries[place].1 = entry,
            None => {
                self.entries.push((child, entry));
                let count = self.entries.len();
                if count == Self::SCAN + 1 {
                    self.index = self.entries.iter().enumerate().map(|(place, (id, _))| (*id, place as u32)).collect();
                } else if count > Self::SCAN + 1 {
                    self.index.insert(child, count as u32 - 1);
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, child: InstanceId) -> Option<CarryEntry> {
        #[cfg(test)]
        CARRY_CALLS.with(|calls| calls.set((calls.get().0, calls.get().1 + 1)));
        self.place(child).map(|place| self.entries[place].1)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[(InstanceId, CarryEntry)] {
        &self.entries
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: every carry list of this thread is searched entry by entry, as before the index (the reference a
    /// layout with the index is compared with)
    pub(crate) static SCAN_CARRIES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: an object's kinds of children are worked out at every read (`Pass::child_flags` without what it kept)
    pub(crate) static FRESH_CHILD_FLAGS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: the carry entries this thread's layouts set and looked up
    pub(crate) static CARRY_CALLS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    /// Tests: the work this thread's carry lookups did, in entries compared by a search plus one for each index probe
    /// (what the carry list's cost is measured in: a count does not move with the machine's load, a time does)
    pub(crate) static CARRY_COMPARISONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) type Carry = std::rc::Rc<CarryList>;

pub(crate) struct MemoEntry {
    pub args: SizeArgs,
    pub result: Sized,
    pub carry: Option<Carry>,
}

pub(crate) struct Memo {
    pub stamp: u64,
    pub generation: u64,
    pub entries: Vec<MemoEntry>,
}

/// StickyText's key (TextMeasureKey): the text properties and measuring context a kept automatic
/// width depends on. Numbers compare by bits (Luau compares their `tostring`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StickyKey {
    pub text: Box<[u8]>,
    pub family: Box<[u8]>,
    pub weight: u64,
    pub italic: bool,
    pub text_size: Option<u64>,
    pub rich: bool,
    pub line_height: Option<u64>,
    pub x_alignment: Option<u32>,
    pub scale: u64,
    pub pixel_scale: u64,
    pub constraint: Option<(Option<u64>, Option<u64>)>,
}

/// A [`StickyKey`] as the object gives it, its text and family borrowed: what the kept key is compared with.
pub(crate) struct StickyProbe<'s> {
    pub text: &'s [u8],
    pub family: &'s [u8],
    pub weight: u64,
    pub italic: bool,
    pub text_size: Option<u64>,
    pub rich: bool,
    pub line_height: Option<u64>,
    pub x_alignment: Option<u32>,
    pub scale: u64,
    pub pixel_scale: u64,
    pub constraint: Option<(Option<u64>, Option<u64>)>,
}

impl StickyProbe<'_> {
    /// Whether `key` is this key (`StickyKey`'s `==`, field by field)
    pub fn matches(&self, key: &StickyKey) -> bool {
        *self.text == *key.text
            && *self.family == *key.family
            && self.weight == key.weight
            && self.italic == key.italic
            && self.text_size == key.text_size
            && self.rich == key.rich
            && self.line_height == key.line_height
            && self.x_alignment == key.x_alignment
            && self.scale == key.scale
            && self.pixel_scale == key.pixel_scale
            && self.constraint == key.constraint
    }

    pub fn into_key(self) -> StickyKey {
        StickyKey {
            text: self.text.into(),
            family: self.family.into(),
            weight: self.weight,
            italic: self.italic,
            text_size: self.text_size,
            rich: self.rich,
            line_height: self.line_height,
            x_alignment: self.x_alignment,
            scale: self.scale,
            pixel_scale: self.pixel_scale,
            constraint: self.constraint,
        }
    }
}

pub(crate) struct Sticky {
    pub key: StickyKey,
    pub info: TextInfo,
    pub text_box: Option<f64>,
}

/// Reused per-call vectors of LayoutChildren (no allocation per laid-out container).
#[derive(Default)]
pub(crate) struct Scratch {
    pub resolved: Vec<Vec<pass::Resolved>>,
    pub pairs: Vec<Vec<Option<(f64, f64)>>>,
    pub boxes: Vec<Vec<Option<f64>>>,
    pub indices: Vec<Vec<usize>>,
}

/// `Layout.Stats` (R_INTERFACE_LAYOUT_STATS=1 prints them after every UpdateAll that ran a pass).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub time: f64,
    pub passes: u64,
    pub computed: u64,
    pub memo: u64,
    pub measures: u64,
    pub stored: u64,
    pub skipped: u64,
    pub moved: u64,
    pub texts: u64,
    /// Number of scroll passes applied (`process_pending_scrolls` entries that moved at least one record)
    pub scroll_passes: u64,
    /// Records a scroll moved (`Pass::moved` while pending scrolls are applied)
    pub scroll_moved: u64,
    /// Skipped records a client lays out again anyway: in a pass after a geometry write in the tree (`Layout::relay`),
    /// every unchanged child of every object the pass lays out (`skipped` there)
    pub relaid: u64,
    /// The records under those (their subtrees, which a client walks again too)
    pub relaid_under: u64,
    /// Of `relaid`, the unchanged siblings of the objects written (children of their parents): what a script's read lays out
    /// again (install.rs `ensure`), where the frame's layout re-lays the whole tree
    pub relaid_near: u64,
    /// The records of trees whose objects a client sorts again after a ZIndex write (each such tree once a frame)
    pub resorted: u64,
}

impl Stats {
    pub fn add(&mut self, other: &Stats) {
        self.time += other.time;
        self.passes += other.passes;
        self.computed += other.computed;
        self.memo += other.memo;
        self.measures += other.measures;
        self.stored += other.stored;
        self.skipped += other.skipped;
        self.moved += other.moved;
        self.texts += other.texts;
        self.scroll_passes += other.scroll_passes;
        self.scroll_moved += other.scroll_moved;
        self.relaid += other.relaid;
        self.relaid_under += other.relaid_under;
        self.relaid_near += other.relaid_near;
        self.resorted += other.resorted;
    }

    pub fn delta_since(&self, before: &Stats) -> Stats {
        Stats {
            time: (self.time - before.time).max(0.0),
            passes: self.passes.saturating_sub(before.passes),
            computed: self.computed.saturating_sub(before.computed),
            memo: self.memo.saturating_sub(before.memo),
            measures: self.measures.saturating_sub(before.measures),
            stored: self.stored.saturating_sub(before.stored),
            skipped: self.skipped.saturating_sub(before.skipped),
            moved: self.moved.saturating_sub(before.moved),
            texts: self.texts.saturating_sub(before.texts),
            scroll_passes: self.scroll_passes.saturating_sub(before.scroll_passes),
            scroll_moved: self.scroll_moved.saturating_sub(before.scroll_moved),
            relaid: self.relaid.saturating_sub(before.relaid),
            relaid_under: self.relaid_under.saturating_sub(before.relaid_under),
            relaid_near: self.relaid_near.saturating_sub(before.relaid_near),
            resorted: self.resorted.saturating_sub(before.resorted),
        }
    }
}

/// Per-instance layout churn counters recorded when `Layout::track_churn` is enabled (`r-interface cost`).
/// `stored` and `moved` hold fractional attributed shares when an ancestor's record is shared by
/// multiple changed descendants in the same pass.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ObjectChurn {
    pub stored: f64,
    pub ancestor_stored: f64,
    pub moved: f64,
    pub scroll_passes: u64,
    pub scroll_moved: u64,
    /// `Stats::relaid` / `relaid_under` of the passes this object's geometry writes caused (shared by a pass's sources)
    pub relaid: f64,
    pub relaid_under: f64,
}

/// Resolved per-instance layout churn record emitted per sequence frame for `r-interface cost`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutChurnEntry {
    pub id: u64,
    pub name: String,
    pub path: String,
    pub class: String,
    pub sibling_index: u32,
    pub path_count: u32,
    pub pos: [f64; 2],
    pub stored: f64,
    pub ancestor_stored: f64,
    pub moved: f64,
    pub scroll_passes: u64,
    pub scroll_moved: u64,
    pub relaid: f64,
    pub relaid_under: f64,
}

/// The layout's persistent state (the module-level tables of runtime/layout/init.luau).
pub struct Layout {
    pub ids: Ids,
    pub pixel_scale: f64,
    pub edit_mode: bool,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub top_inset: f64,
    /// Where the top bar's band right of Roblox's buttons starts (GuiService.TopbarInset's Min.X: 164, 120 with chat off,
    /// 0 on a gamepad; services/mod.rs TopBar), None without Roblox's top bar: a TopbarSafeInsets ScreenGui is laid out in
    /// that band
    pub topbar_start: Option<f64>,
    /// A host keeps `topbar_start` itself (a top bar of its own): r-engine's bar's moves are not followed (`topbar_moved`)
    pub topbar_host: bool,
    /// A host keeps GUI it draws held by nothing (r-interface's Roblox GUI, kept out of game scripts' sight): a tree
    /// held by nothing is laid out as one on the screen, not as a client lays out an object never parented (pass.rs `unheld`)
    pub unheld_on_screen: bool,
    pub clips_descendants_supports_rotation: bool,
    /// `Layout.Generation` (Invalidate forces a full pass)
    pub generation: u64,
    pub(crate) clock: u64,
    stamps: Slots<u64>,
    stored_stamps: Slots<u64>,
    size_memo: BoxSlots<Memo>,
    root_stamps: Slots<u64>,
    root_generations: Slots<u64>,
    /// ScrollingFrames whose CanvasPosition changed (insertion order)
    scrolled: Vec<InstanceId>,
    scrolled_set: FxHashSet<InstanceId>,
    /// ScrollingFrames a finger drags or that coast / spring back after a touch drag: their CanvasPosition may lie past
    /// the scroll range (a touch overscroll, input/touch.rs) and is not clamped to it
    pub overscroll: FxHashSet<InstanceId>,
    changed: FxHashSet<InstanceId>,
    record_version: u64,
    /// Bumped whenever any record's hit-testing geometry changes (`Record::same_hit_geometry`), is newly stored, moved, or forgotten
    pub geometry_version: u64,
    records: BoxSlots<Record>,
    /// By object: its child list's version, the tree's structure version and the kinds of real children it had then
    /// (`Layout::real_child_flags`)
    child_flags: std::cell::RefCell<Slots<(u32, u64, u32)>>,
    /// By object: the [`ids::F`] bits of the pseudo-instances a style gives it (`Layout::pseudo_flags`), cleared on
    /// `property_changed` when `styled_pseudo` changes with `Parent` (pseudo added or removed) and on `forget`
    pseudo_flags: std::cell::RefCell<Slots<u32>>,
    sticky: BoxSlots<Sticky>,
    text_carries: Slots<Option<Carry>>,
    carry_stores: Slots<usize>,
    carry_maps: Vec<FxHashMap<InstanceId, [f64; 6]>>,
    carry_capture: Option<usize>,
    carry_apply: Option<usize>,
    /// The objects whose children are being laid out (outermost first): id, rect, scroll window, rotation (their
    /// records are out of `records` meanwhile)
    open: Vec<(InstanceId, [f64; 4], Option<Rect>, f64)>,
    pub stats: Stats,
    /// Whether a style changed anything here yet (styled.rs [`crate::gui::styled::Seen`]: until then the pass reads own values
    /// behind one test, and no object has a pseudo-instance)
    pub styled: crate::gui::styled::Seen,
    /// By object, the page the wheel turned the pseudo UIPageLayout a style gives it to (a pseudo-instance has no CurrentPage:
    /// install.rs `turn_page`); none: its first page
    pub pseudo_pages: FxHashMap<InstanceId, InstanceId>,
    /// Counters already flushed by `print_stats` so [`Self::total_stats`] stays monotonic
    cumulative: Stats,
    pub print_stats: bool,
    /// A ScreenGui's own UIScale children scale its content (pass.rs `layout_root`); `R_INTERFACE_SCREEN_UISCALE=0`: ignored, as before
    pub screen_ui_scale: bool,
    /// The layout clock at the frame's layout point (`mark_frame_layout`): a tree whose last change is later has changed since a
    /// client laid it out, and the read that lays it out pays the pass (install.rs `ensure`)
    frame_layout_clock: u64,
    /// Each pending scroll's mark (`scroll_seq` when it was marked), and the mark at the frame's layout point
    scroll_marks: FxHashMap<InstanceId, u64>,
    scroll_seq: u64,
    frame_scroll_seq: u64,
    /// By root, what the per-frame pass laid out of a change made after the frame's layout point: a client lays that out at the
    /// tree's next read before the next point, which pays it (install.rs `ensure`)
    pub(crate) owed: FxHashMap<InstanceId, f64>,
    /// Scratch vectors (children lists) reused across calls
    pool: Vec<Vec<InstanceId>>,
    /// LayoutChildren's per-call vectors, reused (a stack: calls nest)
    scratch: Scratch,
    list_scratch: pass::ListVectors,
    /// Total time spent in layout passes (seconds), for profiling
    pub profile_time: f64,
    /// Per-instance churn attribution for `r-interface cost` sequences (off by default; zero cost when false)
    pub(crate) track_churn: bool,
    pub(crate) churn: FxHashMap<InstanceId, ObjectChurn>,
    /// Instances directly mutated since the last layout pass (causes of pass work when `track_churn` is true)
    pub(crate) dirty_sources: FxHashSet<InstanceId>,
    /// Raw `(stored, moved)` counts recorded per node during the active `Pass::run`, attributed to
    /// `dirty_sources` when the pass completes.
    pub(crate) pass_churn: FxHashMap<InstanceId, (u64, u64)>,
    /// Roots whose tree had a geometry write since their last pass (`mark_relay`), each with the parents of the objects
    /// written: a client lays every object of such a tree out again, the unchanged ones too (`Stats::relaid`)
    relay: FxHashMap<InstanceId, FxHashSet<InstanceId>>,
    /// The running pass's entry of `relay` (None: not a pass after a geometry write)
    pub(crate) relaying: Option<FxHashSet<InstanceId>>,
    /// Roots whose tree had a ZIndex write since the frame's layout (`Stats::resorted`)
    resort_roots: FxHashSet<InstanceId>,
    /// The record counts of the children laid out so far, one entry per object being laid out (`Record::count`)
    pub(crate) count_stack: Vec<u32>,
    /// Cached roots holding at least one StyleQuery (`install::query_layout`), keyed by `(dom.structure_version, tracked_count(StyleQuery))`
    pub(crate) query_roots: Vec<InstanceId>,
    pub(crate) query_roots_version: Option<(u64, usize)>,
    /// `(clock, generation)` at which every root in `query_roots` was already verified laid out
    pub(crate) query_checked: Option<(u64, u64)>,
    /// `(clock, generation, structure_version, game)` at which `update_all` already verified every displayed root laid out
    pub(crate) update_all_clean: Option<(u64, u64, u64, InstanceId)>,
    /// Text objects whose new TextBounds a client's first read does not see yet (pass.rs `holds_text_bounds`): the value
    /// that read leaves for the next one, or the frame's layout (pass.rs `Pass::release_held_bounds`)
    pub(crate) held_bounds: FxHashMap<InstanceId, (f64, f64)>,
    /// A server's layout (gui::install): an 800 x 600 screen, only what its scripts read
    pub server: bool,
    /// The LayerCollectors a server's scripts' reads laid out, laid out again at every frame while in the DataModel
    /// ([`Layout::read_on_server`])
    server_roots: Vec<InstanceId>,
    /// Where GuiObjects taken out of a GUI were last placed there ([`Layout::kept_placement`]): the point in their parent's
    /// content, in its local units, and the anchor it was placed by
    kept: FxHashMap<InstanceId, [f32; 4]>,
}

impl Layout {
    pub fn new(reflection: &std::sync::Arc<Reflection>, options: &crate::Options) -> Layout {
        let server = options.server();
        Layout {
            ids: Ids::of(reflection),
            // (a server lays its GUI out on an 800 x 600 screen with no inset and no device scale: measured in Roblox 0.747, a
            // ScreenGui's AbsoluteSize, and a (0.5, 0.25) frame at (0.5, 0.5) in it 400 x 150 at (400, 300))
            pixel_scale: if server { 1.0 } else { options.pixel_scale },
            edit_mode: options.edit_mode(),
            viewport_width: if server { 800.0 } else { options.profile.device.viewport().0 },
            viewport_height: if server { 600.0 } else { options.profile.device.viewport().1 },
            top_inset: if server { 0.0 } else { options.profile.device.topbar_inset() },
            topbar_start: if server { None } else { crate::services::topbar_band_start(options) },
            topbar_host: false,
            unheld_on_screen: false,
            clips_descendants_supports_rotation: options.clips_descendants_supports_rotation,
            generation: 1,
            clock: 0,
            stamps: Slots::default(),
            stored_stamps: Slots::default(),
            size_memo: BoxSlots::default(),
            root_stamps: Slots::default(),
            root_generations: Slots::default(),
            scrolled: Vec::new(),
            scrolled_set: FxHashSet::default(),
            overscroll: FxHashSet::default(),
            changed: FxHashSet::default(),
            record_version: 0,
            geometry_version: 0,
            records: BoxSlots::default(),
            child_flags: Default::default(),
            pseudo_flags: Default::default(),
            sticky: BoxSlots::default(),
            text_carries: Slots::default(),
            carry_stores: Slots::default(),
            carry_maps: Vec::new(),
            carry_capture: None,
            carry_apply: None,
            open: Vec::new(),
            stats: Stats::default(),
            styled: Default::default(),
            pseudo_pages: FxHashMap::default(),
            cumulative: Stats::default(),
            frame_layout_clock: 0,
            scroll_marks: FxHashMap::default(),
            scroll_seq: 0,
            frame_scroll_seq: 0,
            owed: FxHashMap::default(),
            print_stats: crate::env_track::var(crate::env_track::Key::R_INTERFACE_LAYOUT_STATS).as_deref() == Some("1"),
            screen_ui_scale: crate::env_track::var(crate::env_track::Key::R_INTERFACE_SCREEN_UISCALE).as_deref() != Some("0"),
            pool: Vec::new(),
            scratch: Scratch::default(),
            list_scratch: Default::default(),
            profile_time: 0.0,
            track_churn: false,
            churn: FxHashMap::default(),
            dirty_sources: FxHashSet::default(),
            pass_churn: FxHashMap::default(),
            relay: FxHashMap::default(),
            relaying: None,
            resort_roots: FxHashSet::default(),
            count_stack: Vec::new(),
            query_roots: Vec::new(),
            query_roots_version: None,
            query_checked: None,
            update_all_clean: None,
            held_bounds: FxHashMap::default(),
            server,
            server_roots: Vec::new(),
            kept: FxHashMap::default(),
        }
    }

    /// Where a GuiObject root is placed (pass.rs `layout_root`): from the point its last placement in a GUI put it at, in its
    /// parent's terms, by the anchor that placement used, its later Position and AnchorPoint aside; at (0, 0) when it was never
    /// laid out in one. Measured in Roblox 0.747, a playing client and a server (tools/parity/probes/gui_detached.luau): a 5 x 1
    /// label at (1, 2) laid out in a frame at (100, 50) reads (101, 52), then (1, 2) once its Parent is nil, a frame later, after
    /// a new Position, once destroyed, and moved into a Folder of the Workspace; its child at (3, 4) reads (4, 6). The point is
    /// from the parent's content corner in its own units: after UIPadding (10, 5) and a list's rows ((0, 23) under a 20 px item
    /// and 3 px of padding), before its scroll ((1, 102) in a canvas scrolled by 40), UIScale (2) and rotation. A new Size
    /// grows from it by the anchor of that placement: the object's own AnchorPoint then (a 10 x 10 frame anchored at 0.5 at
    /// (20, 20) reads (15, 15), 30 x 30 (5, 5), with AnchorPoint 1 set after), 0.5 in a grid's cell, 0 in a list's row.
    pub(crate) fn kept_placement(&self, id: InstanceId) -> (Option<(f64, f64)>, (f64, f64)) {
        match self.kept.get(&id) {
            Some(kept) => (Some((f64::from(kept[0]), f64::from(kept[1]))), (f64::from(kept[2]), f64::from(kept[3]))),
            None => (Some((0.0, 0.0)), (0.0, 0.0)),
        }
    }

    /// The GuiBase2d `start` is or is in through Folders: what lays a GuiObject held there out
    fn gui_holder(&self, state: &State, reflection: &Reflection, start: Option<InstanceId>) -> Option<InstanceId> {
        let mut current = start;
        while let Some(node) = current {
            let instance = state.dom.get(node)?;
            if reflection.class(instance.class).is_a(self.ids.c.GuiBase2d) {
                return Some(node);
            }
            if instance.class != self.ids.c.Folder {
                return None;
            }
            current = instance.parent;
        }
        None
    }

    /// `id` left `old_parent`: the GuiObjects it took out of a GUI (itself, or those in it through Folders) keep where they
    /// were last placed there ([`Layout::kept_placement`]), read from their records' placement terms
    fn keep_placements(&mut self, state: &State, reflection: &Reflection, id: InstanceId, old_parent: Option<InstanceId>) {
        let Some(holder) = self.gui_holder(state, reflection, old_parent) else { return };
        let Some(instance) = state.dom.get(id) else { return };
        if self.gui_holder(state, reflection, instance.parent).is_some() {
            return;
        }
        let Some(parent_scale) = self.records.get(holder).map(|record| record.scale).filter(|scale| *scale > 0.0) else { return };
        let mut pending = vec![id];
        while let Some(node) = pending.pop() {
            let Some(instance) = state.dom.get(node) else { continue };
            if reflection.class(instance.class).is_a(self.ids.c.GuiObject) {
                let Some((place, width, height)) = self.records.get(node).and_then(|record| record.place().map(|place| (place, record.w, record.h))) else { continue };
                let anchor_x = if width != 0.0 { place[1] / width } else { 0.0 };
                let anchor_y = if height != 0.0 { place[3] / height } else { 0.0 };
                self.kept.insert(node, [(place[0] / parent_scale) as f32, (place[2] / parent_scale) as f32, anchor_x as f32, anchor_y as f32]);
            } else if instance.class == self.ids.c.Folder {
                pending.extend(instance.children.iter().copied());
            }
        }
    }

    /// A server's script read laid `root`'s tree out: a LayerCollector in the DataModel is laid out at every frame from now on,
    /// while it stays there. Measured in Roblox 0.747, a server (tools/parity/probes/gui_server.luau): a frame added to a
    /// ScreenGui read once, in StarterGui or ReplicatedStorage, is laid out at the next frame with no read (its Changed fires),
    /// also after the ScreenGui moved from one to the other; one in a ScreenGui never read, or in a Frame read once in a Folder
    /// of the Workspace, is not; a ScreenGui taken out of the DataModel for a frame and put back is laid out again only for a read.
    pub(crate) fn read_on_server(&mut self, state: &State, reflection: &Reflection, root: InstanceId) {
        if self.server_roots.contains(&root) || !reflection.class(state.dom.at(root).class).is_a(self.ids.c.LayerCollector) {
            return;
        }
        if crate::services::in_data_model(state, root) {
            self.server_roots.push(root);
        }
    }

    /// The LayerCollectors a server lays out at this frame ([`Layout::read_on_server`]), those out of the DataModel dropped
    pub(crate) fn server_roots(&mut self, state: &State) -> Vec<InstanceId> {
        self.server_roots.retain(|&root| state.dom.get(root).is_some() && crate::services::in_data_model(state, root));
        self.server_roots.clone()
    }

    /// A geometry write in `id`'s tree (`property_changed`, `hierarchy_changed`): measured in a 0.747 client
    /// (notes/cost-calibration.md "Re-laid objects"), the tree's next layout lays every object of the tree out again
    /// (its LayerCollector's; another ScreenGui's tree is not), which a write that leaves the geometry alone does not.
    /// `parent`: the object whose children the write makes a script's read lay out again (the written object's parent).
    pub fn mark_relay(&mut self, state: &State, reflection: &Reflection, id: InstanceId, parent: Option<InstanceId>) {
        if state.dom.get(id).is_some() {
            let root = self.find_root(state, reflection, id);
            let parents = self.relay.entry(root).or_default();
            if let Some(parent) = parent {
                parents.insert(parent);
            }
        }
    }

    /// Whether `root`'s next pass re-lays the unchanged objects too, and the parents of the objects written (forgotten
    /// here): `Pass::run`
    pub(crate) fn take_relay(&mut self, root: InstanceId) -> Option<FxHashSet<InstanceId>> {
        self.relay.remove(&root)
    }

    /// The frame's ZIndex writes: a client sorts every object of each tree that had one again (measured in a 0.747 client:
    /// 0.18 us an object, by the tree's size, not the parent's: one ZIndex write among 10 siblings beside 1,000 frames cost
    /// as much as one among 1,000 siblings). Counted into `Stats::resorted` once a frame (install.rs `update_all`).
    pub(crate) fn count_resorts(&mut self) {
        if self.resort_roots.is_empty() {
            return;
        }
        let mut total = 0u64;
        for root in std::mem::take(&mut self.resort_roots) {
            if let Some(record) = self.records.get(root) {
                total += u64::from(record.count.max(1));
            }
        }
        self.stats.resorted += total;
    }

    /// `Layout.Records[Proxy]`
    #[inline]
    pub fn record(&self, id: InstanceId) -> Option<&Record> {
        self.records.get(id)
    }

    /// The [`ids::F`] bits of `id`'s real children: worked out once per change of its child list (`child_version`) and
    /// of the tree (`structure_version`), shared across layout, export and hit testing.
    #[inline]
    pub fn real_child_flags(&self, state: &State, id: InstanceId) -> u32 {
        let instance = state.dom.at(id);
        if instance.children.is_empty() {
            return 0;
        }
        let version = (instance.child_version, state.dom.structure_version);
        #[cfg(test)]
        let fresh = FRESH_CHILD_FLAGS.with(|flag| flag.get());
        #[cfg(not(test))]
        let fresh = false;
        if !fresh && let Some(&(children, structure, flags)) = self.child_flags.borrow().get(id) && (children, structure) == version {
            return flags;
        }
        let mut flags = 0;
        for &child in &instance.children {
            flags |= self.ids.class_flags(state.dom.at(child).class);
        }
        self.child_flags.borrow_mut().set(id, (version.0, version.1, flags));
        flags
    }

    /// The [`ids::F`] bits of the pseudo-instances a style gives `id`: cached until a pseudo-instance is added or
    /// removed (`property_changed` with `styled_pseudo` and `Parent`). Always 0 while `self.styled` is false.
    #[inline]
    pub(crate) fn pseudo_flags(&self, state: &State, id: InstanceId) -> u32 {
        if !self.styled.get() {
            return 0;
        }
        #[cfg(test)]
        let fresh = FRESH_CHILD_FLAGS.with(|flag| flag.get());
        #[cfg(not(test))]
        let fresh = false;
        if !fresh && let Some(&flags) = self.pseudo_flags.borrow().get(id) {
            return flags;
        }
        let flags = styles::pseudo(state, id).iter().fold(0, |flags, pseudo| flags | self.ids.class_flags(pseudo.class));
        self.pseudo_flags.borrow_mut().set(id, flags);
        flags
    }

    /// Separate `(real, pseudo)` [`ids::F`] bits for `id`.
    #[inline]
    pub fn child_and_pseudo_flags(&self, state: &State, id: InstanceId) -> (u32, u32) {
        (self.real_child_flags(state, id), self.pseudo_flags(state, id))
    }

    /// Union of real-child and pseudo-instance [`ids::F`] bits for `id`.
    #[inline]
    pub fn part_flags(&self, state: &State, id: InstanceId) -> u32 {
        let real = self.real_child_flags(state, id);
        if self.styled.get() { real | self.pseudo_flags(state, id) } else { real }
    }

    /// Monotonic lifetime layout pass counters (unaffected by `R_INTERFACE_LAYOUT_STATS=1` resets)
    pub fn total_stats(&self) -> Stats {
        let mut total = self.cumulative;
        total.add(&self.stats);
        total
    }

    /// Stored (records, size memos, sticky texts) (diagnostics)
    pub fn counts(&self) -> (usize, usize, usize) {
        (self.records.count(), self.size_memo.count(), self.sticky.count())
    }

    /// `Layout.ChangedRecords()`: instances whose record changed since the previous call.
    pub fn changed_records(&mut self) -> FxHashSet<InstanceId> {
        std::mem::take(&mut self.changed)
    }

    /// `Layout.Invalidate()`
    pub fn invalidate(&mut self) {
        self.generation += 1;
    }

    /// Whether `root`'s tree is already laid out at the current generation and stamp (`Pass::is_laid_out`).
    #[inline]
    pub(crate) fn is_laid_out(&self, root: InstanceId) -> bool {
        self.root_generations.get(root).copied() == Some(self.generation)
            && self.root_stamps.get(root).copied() == Some(self.stamps.get(root).copied().unwrap_or(0))
    }

    /// The frame's layout point: a client lays every changed GUI out once a frame, after the render step's bindings and before
    /// PreRender, for nothing a script pays (install.rs `ensure` charges only a tree changed after this point).
    pub fn mark_frame_layout(&mut self) {
        self.frame_layout_clock = self.clock;
        self.frame_scroll_seq = self.scroll_seq;
        self.owed.clear();
    }

    /// Whether the frame's layout point stands where [`Self::mark_frame_layout`] would put it, which then changes nothing: no
    /// change, scroll or owed pass since the last point (install.rs `install_members`, Context.Advance's idle check)
    pub(crate) fn frame_layout_marked(&self) -> bool {
        self.frame_layout_clock == self.clock && self.frame_scroll_seq == self.scroll_seq && self.owed.is_empty()
    }

    /// Whether the per-frame pass returns at once (install.rs `update_all`): every root it lays out was laid out at this layout
    /// clock and generation, DOM structure and DataModel, and no scroll, held TextBounds or ZIndex re-sort waits for it
    pub(crate) fn update_all_calm(&self, structure_version: u64, game: InstanceId) -> bool {
        self.update_all_clean == Some((self.clock, self.generation, structure_version, game))
            && self.scrolled_is_empty()
            && self.held_bounds.is_empty()
            && self.resort_roots.is_empty()
    }

    /// Whether the pending scroll of `id` was made after the frame's layout point
    pub fn scrolled_after_frame_layout(&self, id: InstanceId) -> bool {
        self.scroll_marks.get(&id).is_some_and(|&seq| seq > self.frame_scroll_seq)
    }

    /// The clock value of the last change marked in `id`'s tree (`mark_changed` stamps an object and every ancestor): two equal
    /// reads mean nothing in the tree was marked changed between them. A host keeps per-tree work by it (r-interface's draw order
    /// for hit testing, one ScreenGui at a time).
    pub fn subtree_stamp(&self, id: InstanceId) -> u64 {
        self.stamps.get(id).copied().unwrap_or(0)
    }

    /// Whether `root`'s tree changed after the frame's layout point (`mark_frame_layout`)
    pub fn changed_since_frame_layout(&self, root: InstanceId) -> bool {
        self.stamps.get(root).copied().unwrap_or(0) > self.frame_layout_clock
    }

    fn mark_changed_internal(&mut self, state: &State, id: InstanceId) {
        self.clock += 1;
        let clock = self.clock;
        let mut node = Some(id);
        while let Some(current) = node {
            let Some(instance) = state.dom.get(current) else { break };
            self.stamps.set(current, clock);
            // (a ScreenGui is its own tree's root, also inside a GuiObject: what holds it is not laid out again)
            if instance.class == self.ids.c.ScreenGui {
                break;
            }
            node = instance.parent;
        }
    }

    /// `Layout.MarkChanged`: stamps `id` and every ancestor with a new clock value.
    pub fn mark_changed(&mut self, state: &State, id: InstanceId) {
        if self.track_churn {
            self.dirty_sources.insert(id);
        }
        self.mark_changed_internal(state, id);
    }

    pub(crate) fn scrolled_is_empty(&self) -> bool {
        self.scrolled.is_empty()
    }

    /// `Layout.MarkScrolled`
    pub fn mark_scrolled(&mut self, id: InstanceId) {
        if self.scrolled_set.insert(id) {
            self.scrolled.push(id);
        }
        self.scroll_seq += 1;
        self.scroll_marks.insert(id, self.scroll_seq);
    }

    fn unmark_scrolled(&mut self, id: InstanceId) {
        self.scroll_marks.remove(&id);
        if self.scrolled_set.remove(&id) && let Some(index) = self.scrolled.iter().position(|&s| s == id) {
            self.scrolled.remove(index);
        }
    }

    /// `Layout.FindRoot`: topmost GuiBase2d ancestor-or-self (through Folders), stopping at the first LayerCollector: a
    /// ScreenGui inside a GuiObject is a root of its own (measured in a 0.747 client: laid out over the whole screen,
    /// whatever holds it; notes/layout.md "ScreenGuis inside GuiObjects").
    pub fn find_root(&self, state: &State, reflection: &Reflection, id: InstanceId) -> InstanceId {
        let mut root = id;
        let mut current = state.dom.at(id).parent;
        if reflection.class(state.dom.at(id).class).is_a(self.ids.c.LayerCollector) {
            return root;
        }
        while let Some(node) = current {
            let instance = state.dom.at(node);
            let class = reflection.class(instance.class);
            if class.is_a(self.ids.c.GuiBase2d) {
                root = node;
                if class.is_a(self.ids.c.LayerCollector) {
                    break;
                }
            } else if instance.class != self.ids.c.Folder {
                break;
            }
            current = instance.parent;
        }
        root
    }

    /// `Layout.MarkPlaced`
    pub fn mark_placed(&mut self, state: &State, reflection: &Reflection, id: InstanceId) {
        if self.track_churn {
            self.dirty_sources.insert(id);
        }
        let parent = state.dom.at(id).parent;
        match parent {
            Some(parent) if self.find_root(state, reflection, id) != id => self.mark_changed_internal(state, parent),
            _ => self.mark_changed_internal(state, id),
        }
    }

    /// install.luau's PropertyChanged hook.
    pub fn property_changed(&mut self, state: &State, reflection: &Reflection, id: InstanceId, name: NameId) {
        self.styled.note(state);
        let Some(instance) = state.dom.get(id) else { return };
        let (n, c) = (self.ids.n, self.ids.c);
        // A pseudo-instance a style gives `id` was made, went, or changed a value (r-engine styles::pseudo): as its real
        // component child's write would, it lays `id`'s tree out again, but for the classes that only draw
        if let Some(class) = state.styled_pseudo {
            if name == K::Parent as NameId {
                self.pseudo_flags.get_mut().take(id);
            }
            if [c.UICorner, c.UIGradient, c.UIStroke, c.UIShadow].contains(&class) {
                return;
            }
            let grand = instance.parent;
            self.mark_relay(state, reflection, id, grand);
            self.mark_changed(state, id);
            return;
        }
        let flags = self.ids.name_flags(name);
        if flags & P::COMPUTED != 0 {
            return;
        }
        let class = reflection.class(instance.class);
        if name == n.ZIndex && class.is_a(c.GuiObject) {
            let root = self.find_root(state, reflection, id);
            self.resort_roots.insert(root);
            return;
        }
        let appearance = flags & P::APPEARANCE != 0
            && !(name == n.TextXAlignment
                && class.is_a(c.GuiObject)
                && !matches!(crate::gui::styled::seen_get(state, self.styled.get(), id.into(), n.AutomaticSize), Some(crate::Value::EnumItem(item)) if Some(*item) == self.ids.automatic_none));
        if appearance {
            return;
        }
        // IsRelevant: GuiBase2d / UIComponent / UIBase, except appearance-only components
        if instance.class == c.UICorner || instance.class == c.UIDragDetector || instance.class == c.UIGradient || instance.class == c.UIStroke {
            return;
        }
        if !(class.is_a(c.GuiBase2d) || class.is_a(c.UIComponent) || class.is_a(c.UIBase)) {
            return;
        }
        // (a geometry write, `relays`; a layout object's or modifier's write lays its parent's tree out the same way, measured
        // for UIPadding and UIScale)
        if class.is_a(c.GuiObject) && self.relays(state, reflection, class, id, name) {
            let parent = instance.parent;
            self.mark_relay(state, reflection, id, parent);
        } else if class.is_a(c.UIComponent) && instance.class != c.UIShadow && let Some(parent) = instance.parent {
            let grand = state.dom.get(parent).and_then(|p| p.parent);
            self.mark_relay(state, reflection, parent, grand);
        }
        if name == n.CanvasPosition && instance.class == c.ScrollingFrame {
            self.mark_scrolled(id);
        } else if flags & P::PLACEMENT != 0 && class.is_a(c.GuiObject) {
            self.mark_placed(state, reflection, id);
        } else {
            self.mark_changed(state, id);
        }
    }

    /// Whether a write of `name` on the GuiObject `id` is a geometry write (`mark_relay`). Measured in a 0.747 client, one
    /// object's write among 1,000 siblings: Size (also of the same absolute size), Position, AnchorPoint, Rotation, Visible,
    /// SizeConstraint and AutomaticSize lay all 1,000 out again (0.7 to 2 ms a frame), and so does any text input of a text
    /// object that sizes itself to its text (AutomaticSize; Text also when its width stays, TextSize, Font), and LayoutOrder
    /// beside a UIGridLayout (300 cards: 0.48 ms); its Text, TextSize, Font or TextWrapped in a fixed box, TextScaled text,
    /// colours, Name, and LayoutOrder without a layout object do not.
    fn relays(&self, state: &State, reflection: &Reflection, class: &crate::reflection::ClassInfo, id: InstanceId, name: NameId) -> bool {
        let n = &self.ids.n;
        let c = &self.ids.c;
        if name == n.Size || name == n.Position || name == n.AnchorPoint || name == n.Rotation || name == n.Visible || name == n.SizeConstraint || name == n.AutomaticSize {
            return true;
        }
        if name == n.LayoutOrder {
            let parent = state.dom.at(id).parent.and_then(|parent| state.dom.get(parent));
            return parent.is_some_and(|parent| {
                parent.children.iter().any(|&child| state.dom.get(child).is_some_and(|child| reflection.class(child.class).is_a(c.UIGridStyleLayout)))
            });
        }
        // (Name: placement only to a layout object sorting by name, not measured)
        if self.ids.name_flags(name) & P::PLACEMENT != 0 {
            return false;
        }
        (class.is_a(c.TextLabel) || class.is_a(c.TextButton) || class.is_a(c.TextBox))
            && matches!(crate::gui::styled::seen_get(state, self.styled.get(), id.into(), n.AutomaticSize), Some(crate::Value::EnumItem(item)) if Some(*item) != self.ids.automatic_none)
    }

    /// Drops every piece of layout state of a freed instance.
    pub fn forget(&mut self, id: InstanceId) {
        if !self.server_roots.is_empty() {
            self.server_roots.retain(|&root| root != id);
        }
        if !self.kept.is_empty() {
            self.kept.remove(&id);
        }
        if self.records.take(id).is_some() {
            self.geometry_version += 1;
        }
        self.update_all_clean = None;
        self.child_flags.get_mut().take(id);
        self.pseudo_flags.get_mut().take(id);
        self.stamps.take(id);
        self.stored_stamps.take(id);
        self.size_memo.take(id);
        self.root_stamps.take(id);
        self.root_generations.take(id);
        self.sticky.take(id);
        self.text_carries.take(id);
        self.held_bounds.remove(&id);
        if let Some(index) = self.carry_stores.take(id) {
            self.carry_maps[index].clear();
        }
        self.unmark_scrolled(id);
        self.overscroll.remove(&id);
        self.pseudo_pages.remove(&id);
        self.changed.remove(&id);
        self.churn.remove(&id);
        self.dirty_sources.remove(&id);
        self.pass_churn.remove(&id);
        self.relay.remove(&id);
        self.resort_roots.remove(&id);
        if self.query_roots.contains(&id) {
            self.query_roots.clear();
            self.query_roots_version = None;
            self.query_checked = None;
        }
    }

    /// install.luau's HierarchyChanged hook.
    pub fn hierarchy_changed(&mut self, state: &State, reflection: &Reflection, id: InstanceId, old_parent: Option<InstanceId>) {
        if old_parent.is_some() {
            self.keep_placements(state, reflection, id, old_parent);
        }
        if self.track_churn {
            if state.dom.get(id).and_then(|i| i.parent).is_some() {
                self.dirty_sources.insert(id);
            }
            if let Some(old) = old_parent {
                self.dirty_sources.insert(old);
            }
        }
        // (a GuiObject put in or taken out: a geometry write in both trees, measured as Parent = nil and back among 1,000
        // siblings)
        let relevant = state.dom.get(id).is_some_and(|instance| {
            let class = reflection.class(instance.class);
            let c = &self.ids.c;
            let appearance_only = [c.UICorner, c.UIDragDetector, c.UIGradient, c.UIStroke, c.UIShadow].contains(&instance.class);
            class.is_a(c.GuiObject) || (class.is_a(c.UIComponent) && !appearance_only)
        });
        if relevant {
            if let Some(parent) = state.dom.at(id).parent {
                self.mark_relay(state, reflection, id, Some(parent));
            }
            if let Some(old) = old_parent {
                self.mark_relay(state, reflection, old, Some(old));
            }
        }
        self.mark_changed_internal(state, id);
        if let Some(old) = old_parent {
            self.mark_changed_internal(state, old);
        }
    }

    fn take_vec(&mut self) -> Vec<InstanceId> {
        let mut list = self.pool.pop().unwrap_or_default();
        list.clear();
        list
    }

    fn give_vec(&mut self, list: Vec<InstanceId>) {
        if self.pool.len() < 64 {
            self.pool.push(list);
        }
    }
}

pub(crate) fn elapsed(started: Instant) -> f64 {
    started.elapsed().as_secs_f64()
}

/// `Layout.ProfileTime`: seconds spent in layout passes so far (0 before install); None while a
/// pass holds the layout state.
pub fn profile_time(engine: &crate::Engine) -> Option<f64> {
    let guard = engine.layout().try_borrow().ok()?;
    Some(guard.as_ref().map_or(0.0, |layout| layout.profile_time))
}
