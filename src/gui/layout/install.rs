//! Port of runtime/layout/install.luau: wires the layout into the engine: computed-property getters
//! with lazy layout (a read lays out the instance's tree first, like the real engine), invalidation
//! on GUI changes (the PropertyChanged / HierarchyChanged hooks), the per-frame layout pass (Render
//! phase), CanvasPosition clamping, UIGridStyleLayout.ApplyLayout and UIPageLayout navigation.

use std::rc::Rc;

use mlua::prelude::*;

use super::{Layout, pass::Pass};
use crate::{
    ClassId, Engine, InstanceId, NameId,
    lua::{convert, instance::set_property, none},
    scheduler::{IdleHook, Phase},
    services::{GetterFn, MethodFn, SetterFn},
    value::Value,
};

/// Runs `f` with a pass over the engine's layout, state, hooks and text layouter. None while a pass
/// is already running (the Luau `Computing` flag) or before the layout is installed.
fn with_pass<R>(engine: &Engine, f: impl FnOnce(&mut Pass) -> R) -> Option<R> {
    let Ok(mut guard) = engine.layout().try_borrow_mut() else { return None };
    let layout = guard.as_mut()?;
    let hooks = engine.hooks.borrow();
    let mut state = engine.state.borrow_mut();
    let text = engine.gui.text_layouter();
    let mut pass = Pass { l: layout, state: &mut state, hooks: &hooks, reflection: &engine.reflection, text: &*text, engine, loose: false };
    Some(f(&mut pass))
}

/// `Layout.Ensure(Proxy)`: lays out `id`'s tree when it changed (lazy computed-property reads),
/// then applies pending scrolls. A tree changed since the frame's layout point (`Layout::mark_frame_layout`) is one a client lays
/// out for this read: the script pays the pass ([`lazy_layout_price`]); one changed before it the client had laid out already.
pub fn ensure(engine: &Engine, id: InstanceId) {
    crate::gui::wake(engine);
    let _memory = crate::gui::memory_scope();
    let price = with_pass(engine, |pass| {
        if pass.state.dom.get(id).is_none() {
            return 0.0;
        }
        let root = pass.find_root(id);
        if pass.l.server {
            pass.l.read_on_server(pass.state, pass.reflection, root);
        }
        // (what the per-frame pass laid out of this tree's changes since the frame's layout point: a client lays them out now)
        let mut price = pass.l.owed.remove(&root).unwrap_or(0.0);
        if !pass.is_laid_out(root) {
            let charged = pass.l.changed_since_frame_layout(root);
            let before = pass.l.stats;
            let version = pass.l.record(id).map(|record| record.version);
            pass.run(root);
            // (measured: a read of an object the change left alone, after a write that re-lays nothing, such as another
            // label's Text, lays nothing out for the read: about 1 us over a clean read)
            let read_changed = pass.l.record(id).map(|record| record.version) != version;
            let relaid = pass.l.stats.relaid > before.relaid;
            if charged && (read_changed || relaid) {
                price += lazy_layout_price(&before, &pass.l.stats, read_changed);
                if pass.l.print_stats {
                    let (after, before) = (pass.l.stats, before);
                    eprintln!(
                        "layout-lazy {:.2} us computed={} stored={} moved={} skipped={} memo={} near={}",
                        price * 1e6,
                        after.computed - before.computed,
                        after.stored - before.stored,
                        after.moved - before.moved,
                        after.skipped - before.skipped,
                        after.memo - before.memo,
                        after.relaid_near - before.relaid_near
                    );
                }
            }
        }
        // (a scroll made since the frame's layout point: a client lays the scrolled tree out at its next read, this one for this
        // tree; every pending scroll is applied here, another tree's is owed to its own next read)
        for (scrolled, moved, after) in pass.process_scrolls() {
            if !after || moved == 0 {
                continue;
            }
            let scroll = LAZY_SCROLL_PASS + LAZY_SCROLL_OBJECT * moved as f64;
            if pass.l.print_stats {
                eprintln!("layout-lazy-scroll {:.2} us moved={moved}", scroll * 1e6);
            }
            let scrolled_root = pass.find_root(scrolled);
            if scrolled_root == root {
                price += scroll;
            } else {
                *pass.l.owed.entry(scrolled_root).or_default() += scroll;
            }
        }
        price
    });
    if let Some(price) = price.filter(|price| *price > 0.0) {
        engine.state.borrow().sched.charge(price);
    }
}

/// Lays out `id`'s tree when it changed, at no price: Roblox's own GUI (chrome.rs), which a client's core scripts lay out
/// on their own time, not a game script's.
pub fn ensure_uncharged(engine: &Engine, id: InstanceId) {
    with_pass(engine, |pass| {
        if pass.state.dom.get(id).is_none() {
            return;
        }
        let root = pass.find_root(id);
        pass.l.owed.remove(&root);
        if !pass.is_laid_out(root) {
            pass.run(root);
        }
    });
}

/// What a client spends laying a changed GUI out for a script's read (`ensure`): a pass, the records it stored or moved, the
/// texts it laid out when the read object is among what changed (`texts_read`: a label's TextBounds after its Text), and
/// after a geometry write the written objects' unchanged siblings, which the read lays out again (`Stats::relaid_near`; one
/// it skipped elsewhere, unchanged, costs about nothing).
fn lazy_layout_price(before: &super::Stats, after: &super::Stats, texts_read: bool) -> f64 {
    let objects = (after.stored - before.stored) + (after.moved - before.moved);
    let siblings = after.relaid_near - before.relaid_near;
    let texts = if texts_read { after.texts - before.texts } else { 0 };
    LAZY_LAYOUT_PASS + LAZY_LAYOUT_OBJECT * objects as f64 + LAZY_LAYOUT_SIBLING * siblings as f64 + LAZY_LAYOUT_TEXT * texts as f64
}

// A client's lazy layout, measured in a rendered Studio 0.747 client (Roblox, notes/cost-calibration.md "Lazy reads"): the
// first computed-property read after a write in Heartbeat, less a first read after no write (about 8 us, which a read costs
// whatever it lays out), 25 rounds a case, the geometric mean of two sessions (one ran 1.3 to 2.1x slower throughout on a
// loaded machine). One card's inner frame resized among 100 / 300 / 1,000 cards of a grid (4 records stored, no sibling of
// the frame re-laid): 23 us, flat; a frame's leaf resized at depth 1 or 32 among 20 siblings: 38 / 35 us (the ancestors cost
// nothing seen); one child of a plain frame resized among 100 / 300 / 1,000 children: 80 / 205 / 707 us, 0.68 us a sibling
// (a read lays out the written object's siblings again, not the rest of the tree as the frame's layout does); a label's Text
// changed and its TextBounds read: 64 us; a ScrollingFrame of 100 / 300 / 1,000 cards scrolled and a card's AbsolutePosition
// read: 138 / 169 / 276 us, 123 us and 0.051 a moved record. (A Studio 0.744 lobby probe priced 2.3 us a pass, 0.312 a
// record and 62 a scroll; the record price is kept, the new cases do not tell it apart.)
const LAZY_LAYOUT_PASS: f64 = 23e-6;
const LAZY_LAYOUT_OBJECT: f64 = 0.312e-6;
const LAZY_LAYOUT_SIBLING: f64 = 0.68e-6;
const LAZY_LAYOUT_TEXT: f64 = 40e-6;
const LAZY_SCROLL_PASS: f64 = 123e-6;
const LAZY_SCROLL_OBJECT: f64 = 0.051e-6;

/// `Layout.Ensure(Proxy)` for a caller that already holds the engine state: a PropertyChanged
/// hook (runtime/input scrolling.luau refreshes a presented ScrollingFrame when ScrollingEnabled
/// changes). Added by the input port (phase 5); a no-op while a pass runs, like `ensure`.
pub fn ensure_with_state(engine: &Engine, state: &mut crate::State, id: InstanceId) {
    let _memory = crate::gui::memory_scope();
    let Ok(mut guard) = engine.layout().try_borrow_mut() else { return };
    let Some(layout) = guard.as_mut() else { return };
    let hooks = engine.hooks.borrow();
    let text = engine.gui.text_layouter();
    let mut pass = Pass { l: layout, state, hooks: &hooks, reflection: &engine.reflection, text: &*text, engine, loose: false };
    if pass.state.dom.get(id).is_none() {
        return;
    }
    let root = pass.find_root(id);
    if !pass.is_laid_out(root) {
        pass.run(root);
    }
    let _ = pass.process_scrolls();
}

/// The sizes StyleQueries compare, laid out before the engine's style pass. A client's queries take the AbsoluteSize a change
/// made before the pass gives (measured in a 0.747 client, r-engine tools/parity/probes/style_queries.luau: IsActive follows a Size
/// write, a UIScale and a condition change at the first pass after them), where this layout's per-frame pass runs after the
/// style pass. A playing client's style pass comes after the render step's bindings, the tween step and the frame's layout
/// point (r-engine's `Phase::Tween`), so there, after `Layout::mark_frame_layout`, while a StyleQuery exists, the trees holding one
/// are laid out: their stored sizes reach the queries through `styles::size_changed`, a size written in a binding, by the
/// tween step, in Heartbeat or in deferred work before it included (measured in a 0.747 client, the parity backlog's
/// probe/r-interface-U03 style_late job: IsActive reads true at the same frame's RenderStepped for each of those writes,
/// data/studio/style-query-late/). What this lays out of a change since the frame's layout point (none, at that point) stays
/// owed to the tree's next read (as in [`update_all`]). One count a frame while no StyleQuery exists.
fn query_layout(engine: &Engine, query: ClassId) {
    let version = {
        let state = engine.state.borrow();
        let count = state.dom.tracked_count(query);
        if count == 0 {
            return;
        }
        (state.dom.structure_version, count)
    };
    // Calm-frame fast path: the set of roots holding a StyleQuery is unchanged and every one
    // of them was already laid out at the current layout clock and generation (zero allocations,
    // no DOM enumeration and no Pass borrow).
    {
        let Ok(mut guard) = engine.layout().try_borrow_mut() else { return };
        let Some(layout) = guard.as_mut() else { return };
        if layout.query_roots_version == Some(version) {
            let clock = (layout.clock, layout.generation);
            if layout.query_checked == Some(clock) {
                return;
            }
            if layout.query_roots.iter().all(|&root| layout.is_laid_out(root)) {
                layout.query_checked = Some(clock);
                return;
            }
        }
    }
    let _memory = crate::gui::memory_scope();
    with_pass(engine, |pass| {
        if pass.l.query_roots_version != Some(version) {
            let queries = pass.state.dom.instances_of_class(query);
            pass.l.query_roots.clear();
            let mut seen_parents = rustc_hash::FxHashSet::default();
            let mut seen_roots = rustc_hash::FxHashSet::default();
            for q in queries {
                let Some(parent) = pass.state.dom.get(q).and_then(|q| q.parent) else { continue };
                if !seen_parents.insert(parent) {
                    continue;
                }
                let root = pass.find_root(parent);
                if seen_roots.insert(root) {
                    pass.l.query_roots.push(root);
                }
            }
            pass.l.query_roots_version = Some(version);
            pass.l.query_checked = None;
        }
        let mut index = 0;
        while index < pass.l.query_roots.len() {
            let root = pass.l.query_roots[index];
            index += 1;
            if !pass.is_laid_out(root) {
                let owed = pass.l.changed_since_frame_layout(root);
                let before = pass.l.stats;
                pass.run(root);
                if owed {
                    *pass.l.owed.entry(root).or_default() += lazy_layout_price(&before, &pass.l.stats, true);
                }
            }
        }
        pass.l.query_checked = Some((pass.l.clock, pass.l.generation));
        // (the layout a client's style pass reads lays the held TextBounds out too)
        pass.release_held_bounds(None);
    });
}

/// `Layout.UpdateAll(Game)`: lays out every displayed root whose tree changed (the per-frame pass).
pub fn update_all(engine: &Engine) {
    let (game, structure_version) = frame_pass_key(engine);
    // Calm-frame fast path: nothing changed since the previous UpdateAll (no layout change, no tree
    // edit, no pending scroll, no held TextBounds, no ZIndex resort).
    {
        let Ok(guard) = engine.layout().try_borrow() else { return };
        let Some(layout) = guard.as_ref() else { return };
        if layout.update_all_calm(structure_version, game) {
            return;
        }
    }
    let _memory = crate::gui::memory_scope();
    let nested = crate::gui::layers::nested_screen_guis(engine, &engine.state.borrow());
    with_pass(engine, |pass| {
        // (a server lays out at a frame only the LayerCollectors its scripts' reads laid out: Layout::read_on_server)
        let roots = if pass.l.server { pass.l.server_roots(pass.state) } else { pass.displayed_roots(game, &nested) };
        let mut ran = false;
        // (a change since the frame's layout point that this pass lays out is still owed to the tree's next read: ensure)
        for root in roots {
            if !pass.is_laid_out(root) {
                let owed = pass.l.changed_since_frame_layout(root);
                let before = pass.l.stats;
                pass.run(root);
                if owed {
                    *pass.l.owed.entry(root).or_default() += lazy_layout_price(&before, &pass.l.stats, true);
                }
                ran = true;
            }
        }
        if !pass.l.scrolled_is_empty() {
            let started = std::time::Instant::now();
            for (scrolled, moved, after) in pass.process_scrolls() {
                if after && moved > 0 {
                    let root = pass.find_root(scrolled);
                    *pass.l.owed.entry(root).or_default() += LAZY_SCROLL_PASS + LAZY_SCROLL_OBJECT * moved as f64;
                }
            }
            pass.l.stats.time += super::elapsed(started);
            ran = true;
        }
        // (the frame's layout lays out the TextBounds a first read did not see: pass.rs holds_text_bounds)
        pass.release_held_bounds(None);
        pass.l.count_resorts();
        if pass.l.scrolled_is_empty() && pass.l.held_bounds.is_empty() && pass.l.resort_roots.is_empty() {
            pass.l.update_all_clean = Some((pass.l.clock, pass.l.generation, pass.state.dom.structure_version, game));
        } else {
            pass.l.update_all_clean = None;
        }
        if ran && pass.l.print_stats {
            let stats = pass.l.stats;
            eprintln!(
                "layout-stats {} passes={} computed={} memo={} measures={} stored={} skipped={} moved={} texts={} relaid={} relaidUnder={}",
                stats.time * 1000.0,
                stats.passes,
                stats.computed,
                stats.memo,
                stats.measures,
                stats.stored,
                stats.skipped,
                stats.moved,
                stats.texts,
                stats.relaid,
                stats.relaid_under
            );
            pass.l.cumulative.add(&pass.l.stats);
            pass.l.stats = Default::default();
        }
    });
}

/// The DataModel and DOM structure the per-frame pass lays out at ([`update_all`], [`frame_pass_idle`])
fn frame_pass_key(engine: &Engine) -> (InstanceId, u64) {
    let state = engine.state.borrow();
    (state.collection.game.unwrap_or_else(|| engine.world().game), state.dom.structure_version)
}

/// Whether the frame's [`update_all`] would do nothing: no layout (a server's before its scripts' first read, gui::wake), or one
/// its calm-frame fast path returns from ([`Layout::update_all_calm`]). Context.Advance skips a frame only while this holds
/// (scheduler.rs `frame_idle`).
fn frame_pass_idle(engine: &Engine) -> bool {
    let Ok(guard) = engine.layout().try_borrow() else { return false };
    let Some(layout) = guard.as_ref() else { return true };
    let (game, structure_version) = frame_pass_key(engine);
    layout.update_all_calm(structure_version, game)
}

/// Monotonic lifetime layout pass counters (unaffected by `R_INTERFACE_LAYOUT_STATS=1` resets).
pub fn stats_snapshot(engine: &Engine) -> super::Stats {
    engine.layout().borrow().as_ref().map(|layout| layout.total_stats()).unwrap_or_default()
}

/// Enables or disables per-instance layout churn tracking (`r-interface cost` sequences) and clears any buffered churn.
pub fn set_track_churn(engine: &Engine, enabled: bool) {
    if let Ok(mut guard) = engine.layout().try_borrow_mut() && let Some(layout) = guard.as_mut() {
        layout.track_churn = enabled;
        layout.churn.clear();
        layout.dirty_sources.clear();
        layout.pass_churn.clear();
    }
}

/// Drains per-instance layout churn recorded since the last call and resolves each live object's
/// findable identity (path, class, full-path ordinal/count matching `top objs`, and logical position).
pub fn take_churn(engine: &Engine) -> Vec<super::LayoutChurnEntry> {
    let raw = {
        let Ok(mut guard) = engine.layout().try_borrow_mut() else { return Vec::new() };
        let Some(layout) = guard.as_mut() else { return Vec::new() };
        layout.dirty_sources.clear();
        layout.pass_churn.clear();
        if layout.churn.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut layout.churn)
    };
    let state = engine.state.borrow();
    let dom = &state.dom;
    let reflection = &engine.reflection;
    let layout_guard = engine.layout().borrow();
    let layout_ref = layout_guard.as_ref();

    // Count repeating full paths across each churned object's root tree in pre-order (matching
    // `top objs` per-path ordinals, so `Row.Icon` across 5 `Row` frames counts 1..=5 / 5).
    let mut resolved_paths: rustc_hash::FxHashMap<InstanceId, String> = rustc_hash::FxHashMap::default();
    let mut needed_paths: rustc_hash::FxHashSet<String> = rustc_hash::FxHashSet::default();
    let mut roots: Vec<InstanceId> = Vec::new();
    let mut seen_roots: rustc_hash::FxHashSet<InstanceId> = rustc_hash::FxHashSet::default();
    for &id in raw.keys() {
        if dom.get(id).is_none() {
            continue;
        }
        let path = dom.full_name(reflection, id);
        needed_paths.insert(path.clone());
        resolved_paths.insert(id, path);
        if let Some(layout) = layout_ref {
            let root = layout.find_root(&state, reflection, id);
            if seen_roots.insert(root) {
                roots.push(root);
            }
        }
    }
    let mut path_counts: rustc_hash::FxHashMap<String, u32> = rustc_hash::FxHashMap::default();
    let mut path_indices: rustc_hash::FxHashMap<InstanceId, u32> = rustc_hash::FxHashMap::default();
    for root in roots {
        let root_path = dom.full_name(reflection, root);
        let mut stack: Vec<(InstanceId, String)> = vec![(root, root_path)];
        while let Some((node, node_path)) = stack.pop() {
            if needed_paths.contains(&node_path) {
                let count = path_counts.entry(node_path.clone()).or_insert(0);
                *count += 1;
                path_indices.insert(node, *count);
            }
            if let Some(inst) = dom.get(node) {
                for &child in inst.children.iter().rev() {
                    if let Some(child_inst) = dom.get(child) {
                        let child_path = format!("{node_path}.{}", child_inst.name);
                        stack.push((child, child_path));
                    }
                }
            }
        }
    }

    let mut entries = Vec::with_capacity(raw.len());
    for (id, churn) in raw {
        let Some(inst) = dom.get(id) else { continue };
        let name = inst.name.to_string();
        let path = resolved_paths.remove(&id).unwrap_or_else(|| dom.full_name(reflection, id));
        let class = reflection.class(inst.class).name.to_string();
        let sibling_index = path_indices.get(&id).copied().unwrap_or(1);
        let path_count = path_counts.get(&path).copied().unwrap_or(1);
        let pos = {
            let mut cur = Some(id);
            let mut found = [0.0, 0.0];
            while let Some(nid) = cur {
                if let Some(rec) = layout_ref.and_then(|l| l.record(nid)) {
                    let (x, y) = super::absolute_position(rec);
                    found = [x, y];
                    break;
                }
                cur = dom.get(nid).and_then(|i| i.parent);
            }
            found
        };
        entries.push(super::LayoutChurnEntry {
            id: u64::from(inst.serial),
            name,
            path,
            class,
            sibling_index,
            path_count,
            pos,
            stored: churn.stored,
            ancestor_stored: churn.ancestor_stored,
            moved: churn.moved,
            scroll_passes: churn.scroll_passes,
            scroll_moved: churn.scroll_moved,
            relaid: churn.relaid,
            relaid_under: churn.relaid_under,
        });
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

/// The LayerCollectors that are displayed (`Pass::displayed_roots`), in draw order.
pub fn displayed_roots(engine: &Engine) -> Vec<InstanceId> {
    let game = engine.state.borrow().collection.game.unwrap_or_else(|| engine.world().game);
    let nested = crate::gui::layers::nested_screen_guis(engine, &engine.state.borrow());
    with_pass(engine, |pass| pass.displayed_roots(game, &nested)).unwrap_or_default()
}

/// The screen resized (a window's: a `resize` event, session.rs), GUI pixels: the engine's screen and the cameras that show it
/// (r-engine's `world::camera::resize_screen`: ViewportSize and GuiService.TopbarInset with their Changed), and the layout's viewport,
/// everything laid out again at the next update, as a client lays its GUI out again when its window is resized (the ScreenGuis'
/// AbsoluteSize and their content's, with their Changed). The GUI's scene takes the new size in its header (export.rs
/// `viewport_json`).
pub fn resize_screen(engine: &Engine, width: f64, height: f64) {
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0 {
        return;
    }
    crate::world::camera::resize_screen(engine, width, height);
    if let Ok(mut guard) = engine.layout().try_borrow_mut()
        && let Some(layout) = guard.as_mut()
        && (layout.viewport_width, layout.viewport_height) != (width, height)
    {
        layout.viewport_width = width;
        layout.viewport_height = height;
        layout.invalidate();
    }
}

/// r-engine's top bar moved its band (services/mod.rs TopBar: chat turned off or on): a TopbarSafeInsets ScreenGui is laid out in
/// the band where it is now. A host that keeps a bar of its own (`Layout::topbar_host`) is not followed.
pub fn topbar_moved(engine: &Engine, start: f64) {
    if let Ok(mut guard) = engine.layout().try_borrow_mut()
        && let Some(layout) = guard.as_mut()
        && !layout.topbar_host
        && layout.topbar_start.is_some_and(|held| held != start)
    {
        layout.topbar_start = Some(start);
        layout.invalidate();
    }
}

/// `Layout.Invalidate()`: the next Ensure / UpdateAll lays everything out again.
pub fn invalidate(engine: &Engine) {
    if let Ok(mut guard) = engine.layout().try_borrow_mut() && let Some(layout) = guard.as_mut() {
        layout.invalidate();
    }
}

/// `Layout.MarkChanged(Proxy)` from outside a pass.
pub fn mark_changed(engine: &Engine, id: InstanceId) {
    if let Ok(mut guard) = engine.layout().try_borrow_mut() && let Some(layout) = guard.as_mut() {
        layout.mark_changed(&engine.state.borrow(), id);
    }
}

/// `Layout.Pages(LayoutProxy)`: the pages of a UIPageLayout in order.
pub fn pages(engine: &Engine, layout: InstanceId) -> Vec<InstanceId> {
    crate::gui::wake(engine);
    with_pass(engine, |pass| pass.pages(layout)).unwrap_or_default()
}

/// The mouse wheel over `owner` turns its UIPageLayout's pages by `step` (1 the next page: the wheel turned backward; -1 the
/// one before), the layout a real child or the pseudo-instance a `::UIPageLayout` rule gives it. Measured in a 0.747 client
/// (ST4b st4_page, two sessions): a wheel turned backward over a frame of three pages showed its second page, for a real
/// UIPageLayout and a pseudo one, horizontal or vertical (ScrollWheelInputEnabled true, the default). Not measured, chosen
/// here: forward goes back a page, an end stops it but for Circular, one page a wheel event; pages switch at once, as JumpTo
/// does here, and a pseudo-instance's page is kept by its object (`Layout::pseudo_pages`). None when `owner` has no
/// UIPageLayout, else whether a page turned.
pub fn turn_page(engine: &Engine, owner: InstanceId, step: i64) -> Option<bool> {
    let Some((layout, page)) = with_pass(engine, |pass| pass.wheel_page(owner, step)).flatten()? else { return Some(false) };
    match layout {
        crate::gui::styled::Part::Instance(layout) => {
            if let Some(current_page) = engine.reflection.name_id("CurrentPage") {
                set_property(engine, layout, current_page, Value::Instance(page));
            }
            mark_changed(engine, layout);
        }
        crate::gui::styled::Part::Pseudo(of, _) => {
            if let Ok(mut guard) = engine.layout().try_borrow_mut() && let Some(layout) = guard.as_mut() {
                layout.pseudo_pages.insert(of, page);
                layout.mark_changed(&engine.state.borrow(), of);
            }
        }
    }
    Some(true)
}

/// Ensures `id`'s tree is laid out so its records (e.g. `scroll_max`) are current, without flushing
/// pending `CanvasPosition` scrolls that are about to be superseded.
fn ensure_laid_out(engine: &Engine, id: InstanceId) {
    crate::gui::wake(engine);
    let _memory = crate::gui::memory_scope();
    let price = with_pass(engine, |pass| {
        if pass.state.dom.get(id).is_none() {
            return 0.0;
        }
        let root = pass.find_root(id);
        if pass.l.server {
            pass.l.read_on_server(pass.state, pass.reflection, root);
        }
        let mut price = pass.l.owed.remove(&root).unwrap_or(0.0);
        if !pass.is_laid_out(root) {
            let charged = pass.l.changed_since_frame_layout(root);
            let before = pass.l.stats;
            pass.run(root);
            if charged {
                price += lazy_layout_price(&before, &pass.l.stats, true);
            }
        }
        price
    });
    if let Some(price) = price.filter(|price| *price > 0.0) {
        engine.state.borrow().sched.charge(price);
    }
}

/// `Layout.ClampCanvasPosition`: the assigned position clamped against the frame's current layout
/// (laid out first, like reading AbsoluteSize, without flushing pending scrolls that this write
/// supersedes).
fn clamp_canvas_position(engine: &Engine, id: InstanceId, value: Value) -> Value {
    ensure_laid_out(engine, id);
    let Value::Vector2(position) = &value else { return value };
    let clamped = with_pass(engine, |pass| pass.clamp_canvas(id, position.x as f64, position.y as f64)).flatten();
    match clamped {
        Some((x, y)) if x != position.x as f64 || y != position.y as f64 => {
            Value::Vector2(rbx_dom_weak::types::Vector2::new(x as f32, y as f32))
        }
        _ => value,
    }
}

fn read(lua: &Lua, engine: &Engine, id: InstanceId, name: NameId) -> LuaResult<LuaValue> {
    let value = engine.state.borrow().dom.raw_get(id, name).cloned();
    match value {
        Some(value) => convert::to_lua(lua, engine, &value),
        None => Ok(LuaValue::Nil),
    }
}

/// TextBounds's getter: [`lazy`], then a value the layout held back for this read (pass.rs `holds_text_bounds`) is the
/// next read's.
fn text_bounds(name: NameId) -> GetterFn {
    Rc::new(move |lua, engine, id| {
        ensure(engine, id);
        let value = read(lua, engine, id, name)?;
        let held = engine.layout().try_borrow().is_ok_and(|layout| {
            layout.as_ref().is_some_and(|layout| !layout.held_bounds.is_empty() && layout.held_bounds.contains_key(&id))
        });
        if held {
            with_pass(engine, |pass| pass.release_held_bounds(Some(id)));
        }
        Ok(value)
    })
}

/// A getter that lays out the instance's tree first.
fn lazy(name: NameId) -> GetterFn {
    Rc::new(move |lua, engine, id| {
        ensure(engine, id);
        Ok(read(lua, engine, id, name)?)
    })
}

/// AbsolutePosition / AbsoluteSize / AbsoluteRotation: as `lazy`, and the object meets the input's hit tests where it lies now
/// (a client's read lays it out for them: input/hit.rs `laid_out`)
fn absolute(name: NameId) -> GetterFn {
    Rc::new(move |lua, engine, id| {
        ensure(engine, id);
        crate::gui::laid_out(engine, id);
        Ok(read(lua, engine, id, name)?)
    })
}

/// A layout object's getter: lays out its parent's tree first.
fn lazy_parent(name: NameId) -> GetterFn {
    Rc::new(move |lua, engine, id| {
        let parent = engine.state.borrow().dom.at(id).parent;
        if let Some(parent) = parent {
            ensure(engine, parent);
        }
        Ok(read(lua, engine, id, name)?)
    })
}

/// Installs the layout: state, hooks, getters, setters, methods and the Render-phase pass.
pub fn install(engine: &Rc<Engine>) {
    start(engine);
    install_members(engine);
}

/// Installs a server's layout: its getters, setters, methods and per-frame pass, text measured as a client's; its
/// state and invalidation hooks come at its scripts' first read (gui::wake, [`start`]). Measured in Roblox 0.747, a server of
/// a play session with one client (tools/parity/probes/gui_server.luau): a server lays a GUI out when a script reads it, as a
/// client does (an 800 x 600 screen, no inset), and not otherwise: nothing it was not asked for (StarterGui, a PlayerGui, a
/// BillboardGui or SurfaceGui in the Workspace) is laid out at a frame, with or without a Changed connection.
pub fn install_server(engine: &Rc<Engine>) {
    install_members(engine);
}

/// The layout's state and the hooks that invalidate it
pub fn start(engine: &Rc<Engine>) {
    let reflection = engine.reflection.clone();
    let layout = Layout::new(&reflection, &engine.options);
    // (a server's layout starts at a read, perhaps after its styles made their changes: it reads styled values from the start)
    if engine.state.borrow().styles.any_live() {
        layout.styled.raise();
    }
    *engine.layout().borrow_mut() = Some(layout);

    // Changes mark the changed instance's subtree (and its ancestors) for the next incremental pass
    {
        let mut hooks = engine.hooks.borrow_mut();
        let weak = Rc::downgrade(engine);
        // Quiet physics writes target real parts outside the layout classes, with no style or pseudo write.
        hooks.watch(crate::Watch::everything().without_part_motion(), Box::new(move |state, id, name| {
            let Some(engine) = weak.upgrade() else { return };
            // (a pass in progress holds the layout: its own writes are computed properties or
            // Layout.Writing writes, which the Luau hook ignores too)
            let Ok(mut guard) = engine.layout().try_borrow_mut() else { return };
            if let Some(layout) = guard.as_mut() {
                layout.property_changed(state, &engine.reflection, id, name);
            }
        }));
        let weak = Rc::downgrade(engine);
        hooks.hierarchy_changed.push(Box::new(move |state, id, old_parent, _| {
            let Some(engine) = weak.upgrade() else { return };
            let Ok(mut guard) = engine.layout().try_borrow_mut() else { return };
            if let Some(layout) = guard.as_mut() {
                layout.hierarchy_changed(state, &engine.reflection, id, old_parent);
            }
        }));
        // (instance GC, lua/raw.rs: a freed slot's layout state goes with it; the generation check
        // already hides it from a reused slot)
        let weak = Rc::downgrade(engine);
        hooks.instance_freed.push(Box::new(move |_, id| {
            let Some(engine) = weak.upgrade() else { return };
            let Ok(mut guard) = engine.layout().try_borrow_mut() else { return };
            if let Some(layout) = guard.as_mut() {
                layout.forget(id);
            }
        }));
    }
}

/// The layout's getters, setters and methods, and its per-frame pass
fn install_members(engine: &Rc<Engine>) {
    let reflection = engine.reflection.clone();
    let n = |name: &str| reflection.name_id(name);
    let class = |name: &str| reflection.class_id(name);
    let mut behaviors = engine.behaviors.borrow_mut();
    if let Some(base) = class("GuiBase2d") {
        for name in ["AbsolutePosition", "AbsoluteSize", "AbsoluteRotation"] {
            if let Some(name) = n(name) {
                behaviors.add_getter(base, name, absolute(name));
            }
        }
    }
    for class_name in ["TextLabel", "TextButton", "TextBox"] {
        let Some(text_class) = class(class_name) else { continue };
        if let Some(name) = n("TextBounds") {
            behaviors.add_getter(text_class, name, text_bounds(name));
        }
        if let Some(name) = n("TextFits") {
            behaviors.add_getter(text_class, name, lazy(name));
        }
    }
    if let Some(grid_style) = class("UIGridStyleLayout") {
        if let Some(name) = n("AbsoluteContentSize") {
            behaviors.add_getter(grid_style, name, lazy_parent(name));
        }
        if let Some(name) = n("ApplyLayout") {
            let apply: MethodFn = Rc::new(|_, engine, id, _| {
                mark_changed(engine, id);
                let parent = engine.state.borrow().dom.at(id).parent;
                if let Some(parent) = parent {
                    ensure(engine, parent);
                }
                Ok(none())
            });
            behaviors.add_method(grid_style, name, apply);
        }
    }
    if let Some(grid) = class("UIGridLayout") {
        for name in ["AbsoluteCellSize", "AbsoluteCellCount"] {
            if let Some(name) = n(name) {
                behaviors.add_getter(grid, name, lazy_parent(name));
            }
        }
    }

    // UIPageLayout navigation (offline pages switch immediately, as with Animated = false)
    if let (Some(page), Some(current_page)) = (class("UIPageLayout"), n("CurrentPage")) {
        let set_page = move |engine: &Engine, layout: InstanceId, target: Option<InstanceId>| {
            if let Some(target) = target {
                set_property(engine, layout, current_page, Value::Instance(target));
                mark_changed(engine, layout);
            }
        };
        if let Some(name) = n("JumpTo") {
            let jump: MethodFn = Rc::new(move |_, engine, id, args| {
                set_page(engine, id, args.instance(1));
                Ok(none())
            });
            behaviors.add_method(page, name, jump);
        }
        if let Some(name) = n("JumpToIndex") {
            let jump: MethodFn = Rc::new(move |_, engine, id, args| {
                let index = args.number(1).unwrap_or(0.0);
                let list = pages(engine, id);
                let target = if index >= 0.0 && index.fract() == 0.0 { list.get(index as usize).copied() } else { None };
                set_page(engine, id, target);
                Ok(none())
            });
            behaviors.add_method(page, name, jump);
        }
        let circular = n("Circular");
        for (member, step) in [("Next", 1i64), ("Previous", -1i64)] {
            let Some(name) = n(member) else { continue };
            let navigate: MethodFn = Rc::new(move |_, engine, id, _| {
                let list = pages(engine, id);
                let current = engine.state.borrow().dom.raw_get(id, current_page).and_then(Value::as_instance);
                let index = list.iter().position(|p| Some(*p) == current).map_or(0, |i| i as i64);
                let is_circular = circular.is_some_and(|c| matches!(engine.state.borrow().dom.raw_get(id, c), Some(Value::Bool(true))));
                let wanted = index + step;
                let target = if wanted >= 0 && (wanted as usize) < list.len() {
                    Some(list[wanted as usize])
                } else if is_circular && !list.is_empty() {
                    Some(if step > 0 { list[0] } else { list[list.len() - 1] })
                } else {
                    None
                };
                set_page(engine, id, target);
                Ok(none())
            });
            behaviors.add_method(page, name, navigate);
        }
    }

    if let Some(scrolling) = class("ScrollingFrame") {
        for name in ["AbsoluteCanvasSize", "AbsoluteWindowSize"] {
            if let Some(name) = n(name) {
                behaviors.add_getter(scrolling, name, lazy(name));
            }
        }
        // Measured (layout-probe-canvaspos): the assigned position is clamped at once against the
        // frame's current layout (see ClampCanvasPosition).
        if let Some(canvas_position) = n("CanvasPosition") {
            let setter: SetterFn = Rc::new(move |lua, engine, id, value| {
                let class = engine.state.borrow().dom.at(id).class;
                let position = match engine.reflection.class_property(class, canvas_position).cloned() {
                    Some(info) => convert::coerce(lua, engine, &info, &value)?,
                    None => convert::from_lua(&value),
                };
                let clamped = clamp_canvas_position(engine, id, position);
                set_property(engine, id, canvas_position, clamped);
                Ok(())
            });
            behaviors.add_setter(scrolling, canvas_position, setter);
        }
    }
    drop(behaviors);
    engine.clear_member_cache();

    // The frame's layout point: the emulator's Tween phase runs after the render step's bindings and the tween step, and before
    // the style pass, RenderStepped and PreRender, where a client lays its changed GUIs out (measured, notes in
    // Layout::mark_frame_layout); then a client's StyleQueries take their sizes (query_layout)
    let query = reflection.class_id("StyleQuery").filter(|_| !engine.options.server());
    // (both hooks say when they would do nothing, so a server's Context.Advance skips its idle frames, scheduler.rs frame_idle: a
    // layout not started, or one whose frame point is marked already and whose roots are laid out; a client's queries never idle)
    let marked = IdleHook {
        idle: Rc::new(move |engine| query.is_none() && engine.layout().try_borrow().is_ok_and(|guard| guard.as_ref().is_none_or(Layout::frame_layout_marked))),
        skipped: None,
    };
    engine.state.borrow_mut().sched.add_idle_hook(
        Phase::Tween,
        Rc::new(move |_, engine, _| {
            if let Ok(mut guard) = engine.layout().try_borrow_mut() && let Some(layout) = guard.as_mut() {
                layout.mark_frame_layout();
            }
            // (a server's queries read only the sizes its scripts' reads laid out, as r-engine's do)
            if let Some(query) = query {
                query_layout(engine, query);
            }
            Ok(())
        }),
        marked,
    );
    engine.state.borrow_mut().sched.add_idle_hook(
        Phase::Render,
        Rc::new(|_, engine, _| {
            update_all(engine);
            Ok(())
        }),
        IdleHook { idle: Rc::new(frame_pass_idle), skipped: None },
    );
}

#[test]
fn part_motion_leaves_an_attached_surface_gui_laid_out() {
    use crate::{MotionHooks, Options, RunContext, lua};

    let engine = Engine::new(Options {
        physics: true, mode: "play".into(), run_context: RunContext::Client, local_player: false, ..Options::default()
    }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let setup = lua.load(r#"
        local part = Instance.new("Part")
        part.Name = "Moving"
        part.Position = Vector3.new(0, 100, 0)
        part.Parent = workspace
        local surface = Instance.new("SurfaceGui")
        surface.Parent = part
        local frame = Instance.new("Frame")
        frame.Size = UDim2.fromOffset(42, 17)
        frame.Parent = surface
        assert(frame.AbsoluteSize.X == 42)
    "#).set_environment(env).into_function().unwrap();
    let call = lua::globals::call(&lua, &engine, setup, LuaMultiValue::new()).unwrap();
    if let lua::globals::CallOutcome::Failed(error, _) = call.outcome().unwrap() { panic!("{error}"); }
    for _ in 0..4 { crate::scheduler::step(&lua, &engine, None).unwrap(); }
    let names = ["CFrame", "Velocity", "RotVelocity", "AssemblyLinearVelocity", "AssemblyAngularVelocity"]
        .map(|name| engine.reflection.name_id(name).unwrap());
    let mut state = engine.state.borrow_mut();
    let part = state.dom.find_child(engine.world().workspace, b"Moving").unwrap();
    assert!(state.dom.part_frame(part, names[0]).translation.y < 100.0);
    let snapshot = || {
        let guard = engine.layout().borrow();
        let layout = guard.as_ref().unwrap();
        (layout.clock, layout.geometry_version, layout.changed.clone(), layout.resort_roots.clone(), layout.styled.get())
    };
    let before = snapshot();
    let scene = state.physics.take();
    state.gravity.set_stepping(true);
    state.quiet_write = true;
    let hooks = engine.hooks.borrow();
    assert!(hooks.motion_is_unobserved(&state, names));
    for name in names {
        // Check dispatch runs the skipped observers too. They must leave
        // layout's private invalidation state unchanged as well as the DOM.
        hooks.publish_property(&mut state, part, name, MotionHooks::Check);
        assert_eq!(snapshot(), before);
    }
    state.gravity.set_stepping(false);
    (state.physics, state.quiet_write) = (scene, false);
}
