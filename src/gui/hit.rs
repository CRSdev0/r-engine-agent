//! The GuiObjects at a screen point, topmost first: BasePlayerGui / LayerCollector:GetGuiObjectsAtPosition, from the layout's
//! records. Measured in a 0.747 rendered desktop client and its server (tools/parity/probes/gui_objects_at_position.luau and
//! gui_objects_at_position_plain.luau); the order, shapes and culling are the rules r-interface's input measured for its hit tests
//! (its input/hit.rs and input/world.rs, from which this is ported):
//!
//! - Order: the ScreenGuis by DisplayOrder, ties in the order they came into the PlayerGui (a subtree's parents first;
//!   Enabled does not change it: layers.rs `hit_of`), then creation, over the BillboardGuis (an AlwaysOnTop one over the
//!   others, the nearer over the farther); in each, the objects as the exporter draws them (ZIndexBehavior Sibling: children
//!   over their parent, siblings by ZIndex then child order; Global: by ZIndex across the tree, CanvasGroups holding theirs),
//!   topmost first.
//! - What is listed: every visible GuiObject whose shape holds the point (occluded ones too), whatever its Active,
//!   Interactable or transparency; never a LayerCollector. Hidden objects and their descendants, a disabled ScreenGui and the
//!   part of an object a ClipsDescendants ancestor (or a ScrollingFrame's window, a CanvasGroup) cuts off are not; nor is an
//!   object made since the last frame, while one moved, hidden or destroyed since is met as it is now.
//! - Shape: the object's turned rect (a negative size the other way round), closed on all four edges, rounded by its first
//!   UICorner child (each corner's circle). A turned object whose unturned rect lies wholly outside its clip, and an
//!   AutomaticSize object whose centre is not strictly inside its clip (but a text object; not inside a ScrollingFrame
//!   scrolled away from (0, 0)) are culled; such an AutomaticSize object's own children with it unless a layout places them
//!   or they are turned.
//! - The point: whole pixels (a fraction rounds to the nearest, a half up). A BasePlayerGui takes it in the space of
//!   InputObject.Position, below the top bar's inset; a LayerCollector in the screen's, the inset included. A ScreenGui's
//!   IgnoreGuiInset moves its objects, not the point.
//! - Which GUIs: the LayerCollectors the called one holds or is, among the ScreenGuis and BillboardGuis in the PlayerGuis and
//!   the CoreGui (and the StarterGui in edit mode) and the ScreenGuis nested in them; a ScreenGui elsewhere (in the Workspace)
//!   lists its own objects. A SurfaceGui lists nothing, and a BillboardGui need not be Active. A server lists what it lays out
//!   as a client would, on a screen without a top bar.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use super::{
    layout::{Layout, Record, Transform, absolute_position, ids::F, record::{compose, rotation_about}},
    styled::{self, PartRef},
};
use crate::{ClassId, Engine, InstanceId, NameId, Reflection, State, value::Value};

mod world;

/// A CanvasGroup an entry is drawn in: its rect, and whether it is culled. A turned one cuts nothing off its descendants (None).
#[derive(Clone, Debug)]
struct Group {
    rect: Option<[f64; 4]>,
    culled: bool,
}

/// One GuiObject of the draw order
#[derive(Clone, Debug)]
struct Entry {
    id: InstanceId,
    /// The record's X, Y, W, H (a negative size the other way round)
    rect: [f64; 4],
    /// The same at its AbsolutePosition, unturned
    flat: [f64; 4],
    /// A ScrollingFrame: its shape is within its unturned rect too
    scroller: bool,
    /// None = identity
    matrix: Option<Transform>,
    clip: Option<[f64; 4]>,
    culled: bool,
    groups: Option<Rc<Vec<Group>>>,
    /// The LayerCollector it is drawn in
    root: InstanceId,
    /// Its instance's serial when the order was made
    serial: u32,
}

const IDENTITY: Transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Measured (5009 points): rects and clips are closed on all four edges
const EPSILON: f64 = 1e-6;

/// The classes and names hit-testing reads
#[allow(non_snake_case)]
struct Ids {
    GuiObject: ClassId,
    LayerCollector: ClassId,
    ScreenGui: ClassId,
    BillboardGui: Option<ClassId>,
    Folder: Option<ClassId>,
    PlayerGui: Option<ClassId>,
    CoreGui: Option<ClassId>,
    StarterGui: Option<ClassId>,
    Players: Option<ClassId>,
    ScrollingFrame: Option<ClassId>,
    CanvasGroup: Option<ClassId>,
    UICorner: Option<ClassId>,
    texts: [Option<ClassId>; 3],
    ZIndex: NameId,
    Rotation: NameId,
    ClipsDescendants: NameId,
    CanvasPosition: NameId,
    AutomaticSize: NameId,
    Enabled: NameId,
    DisplayOrder: NameId,
    ZIndexBehavior: NameId,
    radii: Option<[NameId; 4]>,
    global: Option<u32>,
    auto_none: Option<u32>,
    world: Option<world::Ids>,
}

impl Ids {
    fn new(reflection: &Reflection) -> Option<Ids> {
        let class = |name: &str| reflection.class_id(name);
        let name = |name: &str| reflection.name_id(name);
        Some(Ids {
            GuiObject: class("GuiObject")?,
            LayerCollector: class("LayerCollector")?,
            ScreenGui: class("ScreenGui")?,
            BillboardGui: class("BillboardGui"),
            Folder: class("Folder"),
            PlayerGui: class("PlayerGui"),
            CoreGui: class("CoreGui"),
            StarterGui: class("StarterGui"),
            Players: class("Players"),
            ScrollingFrame: class("ScrollingFrame"),
            CanvasGroup: class("CanvasGroup"),
            UICorner: class("UICorner"),
            texts: [class("TextLabel"), class("TextButton"), class("TextBox")],
            ZIndex: name("ZIndex")?,
            Rotation: name("Rotation")?,
            ClipsDescendants: name("ClipsDescendants")?,
            CanvasPosition: name("CanvasPosition")?,
            AutomaticSize: name("AutomaticSize")?,
            Enabled: name("Enabled")?,
            DisplayOrder: name("DisplayOrder")?,
            ZIndexBehavior: name("ZIndexBehavior")?,
            radii: (|| Some([name("TopLeftRadius")?, name("TopRightRadius")?, name("BottomRightRadius")?, name("BottomLeftRadius")?]))(),
            global: reflection.enum_item("ZIndexBehavior", "Global"),
            auto_none: reflection.enum_item("AutomaticSize", "None"),
            world: world::Ids::new(reflection),
        })
    }

    fn is(&self, reflection: &Reflection, class: ClassId, of: ClassId) -> bool {
        reflection.class(class).is_a(of)
    }
}

/// A draw order and the layout's geometry version, the tree's structure version and the GUI property changes it was made at
type LiveOrder = (u64, u64, u64, Rc<Vec<Entry>>);

/// The hit-testing state of an engine (`Engine::gui`)
#[derive(Default)]
pub struct Hits {
    ids: RefCell<Option<Rc<Ids>>>,
    /// How many instances had been made at the last frame's draw (`Dom::created`): those made since are not listed
    made: Cell<u32>,
    /// The ScreenGuis' draw order as it is now, and the layout's geometry version, the tree's structure version and the
    /// changes of the GUI properties it reads that it was made at
    live: RefCell<Option<LiveOrder>>,
    /// Changes of the GUI properties the order reads (other than the layout's geometry)
    changes: Cell<u64>,
}

impl Hits {
    pub(crate) fn teardown(&self) {
        drop(self.ids.borrow_mut().take());
        drop(self.live.borrow_mut().take());
    }
}

fn ids(engine: &Engine) -> Option<Rc<Ids>> {
    let hits = &engine.gui.hits;
    if let Some(ids) = hits.ids.borrow().as_ref() {
        return Some(ids.clone());
    }
    let ids = Rc::new(Ids::new(&engine.reflection)?);
    *hits.ids.borrow_mut() = Some(ids.clone());
    Some(ids)
}

/// GetGuiObjectsAtPosition, the hook that keeps the draw order current and the frame point that marks what was drawn
/// (gui::install, a server's too)
pub(crate) fn install(engine: &Rc<Engine>) {
    let Some(ids) = ids(engine) else { return };
    if let Some(name) = engine.reflection.name_id("GetGuiObjectsAtPosition") {
        // (the arguments are cast as a client casts them first: lua/arguments.rs CHECKED_EMULATED)
        let method: crate::services::MethodFn = Rc::new(|lua, engine, id, args| {
            let number = |index: usize| match args.get(index) {
                mlua::Value::String(text) => super::num::tonumber(&text.as_bytes()).unwrap_or(f64::NAN),
                _ => args.number(index).unwrap_or(f64::NAN),
            };
            let found = objects_at(engine, id, number(1), number(2));
            let table = lua.create_table_with_capacity(found.len(), 0)?;
            for found in found {
                table.raw_push(crate::lua::instance_value(lua, engine, found)?)?;
            }
            Ok(crate::lua::values([mlua::Value::Table(table)]))
        });
        let mut behaviors = engine.behaviors.borrow_mut();
        for class in [engine.reflection.class_id("BasePlayerGui"), Some(ids.LayerCollector)].into_iter().flatten() {
            behaviors.add_method(class, name, method.clone());
        }
    }
    let mut names = vec![ids.ZIndex, ids.Rotation, ids.ClipsDescendants, ids.CanvasPosition, ids.AutomaticSize, ids.Enabled, ids.DisplayOrder, ids.ZIndexBehavior];
    if let Some(name) = engine.reflection.name_id("Visible") {
        names.push(name);
    }
    let names: &'static [NameId] = Box::leak(names.into_boxed_slice());
    let weak = Rc::downgrade(engine);
    engine.hooks.borrow_mut().watch(crate::Watch::names(names).without_part_motion(), Box::new(move |_, _, _| {
        if let Some(engine) = weak.upgrade() {
            let changes = &engine.gui.hits.changes;
            changes.set(changes.get() + 1);
        }
    }));
    // (what a frame drew: on a playing client after the PreRender handlers, as r-interface's input measured it; an object made
    // after it is not listed until the next frame, in a client and on a server alike. Idle while nothing was made since, so a
    // Context.Advance skips the frame as it would without the hook)
    let weak = Rc::downgrade(engine);
    let idle = crate::scheduler::IdleHook { idle: Rc::new(|engine| engine.state.borrow().dom.created() == engine.gui.hits.made.get()), skipped: None };
    engine.state.borrow_mut().sched.add_idle_hook(
        crate::scheduler::Phase::RenderEvents,
        Rc::new(move |_, _, _| {
            if let Some(engine) = weak.upgrade() {
                let made = engine.state.borrow().dom.created();
                engine.gui.hits.made.set(made);
            }
            Ok(())
        }),
        idle,
    );
}

/// The ScreenGuis' draw order as it is now (made again when the layout's geometry, the tree or a GUI property it reads changed)
fn screen_order(engine: &Engine, ids: &Ids) -> Rc<Vec<Entry>> {
    let layout_guard = engine.layout().borrow();
    let Some(layout) = layout_guard.as_ref() else { return Rc::new(Vec::new()) };
    let state = engine.state.borrow();
    let hits = &engine.gui.hits;
    let key = (layout.geometry_version, state.dom.structure_version, hits.changes.get());
    if let Some((geometry, structure, changes, order)) = hits.live.borrow().as_ref()
        && (*geometry, *structure, *changes) == key
    {
        return order.clone();
    }
    let roots = displayed_roots(engine, &state, ids);
    let mut out = Vec::new();
    for root in roots {
        if state.dom.at(root).class == ids.ScreenGui {
            collect_root(engine, &state, layout, ids, root, None, &mut out);
        }
    }
    let order = Rc::new(out);
    *hits.live.borrow_mut() = Some((key.0, key.1, key.2, order.clone()));
    order
}

/// `root`'s objects in draw order onto `out`, mapped onto the screen by `place` (a BillboardGui's); nothing for a disabled or
/// unlaid root
fn collect_root(engine: &Engine, state: &State, layout: &Layout, ids: &Ids, root: InstanceId, place: Option<&world::Place>, out: &mut Vec<Entry>) {
    if layout.record(root).is_none() || matches!(state.dom.raw_get(root, ids.Enabled), Some(Value::Bool(false))) {
        return;
    }
    let global = ids.global.is_some() && state.dom.raw_get(root, ids.ZIndexBehavior).and_then(Value::as_enum) == ids.global;
    let mut collect = Collect {
        ids,
        reflection: &engine.reflection,
        root,
        state,
        layout,
        global,
        rotation_clipping: engine.options.clips_descendants_supports_rotation,
        sequence: 0,
        pool: Vec::new(),
    };
    let start = out.len();
    let clip = place.filter(|place| place.clips).map(|place| [0.0, 0.0, place.laid_out[0], place.laid_out[1]]);
    let mut tree = Item { entry: None, z: 0.0, sequence: 0, group: false, children: Vec::new() };
    collect.visit(root, &mut tree, out, None, clip, None, Inherit::default());
    if global {
        emit_global(tree, false, out);
    }
    if let Some(place) = place {
        for entry in &mut out[start..] {
            place.apply(entry);
        }
    }
}

/// The LayerCollectors on the screen, bottom first: those in the CoreGui (and the StarterGui in edit mode) and every player's
/// PlayerGui, through Folders, and the ScreenGuis nested in them, by DisplayOrder, then the order they came in, then creation
fn displayed_roots(engine: &Engine, state: &State, ids: &Ids) -> Vec<InstanceId> {
    fn collect(engine: &Engine, ids: &Ids, state: &State, holder: InstanceId, out: &mut Vec<InstanceId>) {
        for &child in &state.dom.at(holder).children {
            let class = state.dom.at(child).class;
            if ids.is(&engine.reflection, class, ids.LayerCollector) {
                out.push(child);
            } else if Some(class) == ids.Folder {
                collect(engine, ids, state, child, out);
            }
        }
    }
    let game = engine.world().game;
    let edit = engine.options.edit_mode();
    let mut result = Vec::new();
    for &child in &state.dom.at(game).children {
        let class = Some(state.dom.at(child).class);
        if class == ids.CoreGui || (class == ids.StarterGui && edit) {
            collect(engine, ids, state, child, &mut result);
        } else if class == ids.Players {
            for &player in &state.dom.at(child).children {
                for &holder in &state.dom.at(player).children {
                    if Some(state.dom.at(holder).class) == ids.PlayerGui {
                        collect(engine, ids, state, holder, &mut result);
                    }
                }
            }
        }
    }
    for id in super::layers::nested_screen_guis(engine, state) {
        if !result.contains(&id) && displayed(engine, state, ids, id) {
            result.push(id);
        }
    }
    let order = |id: InstanceId| state.dom.raw_get(id, ids.DisplayOrder).and_then(Value::as_number).unwrap_or(0.0);
    let layers = engine.gui.layer_order.borrow();
    result.sort_by(|&a, &b| {
        let (oa, ob) = (order(a), order(b));
        if oa != ob {
            oa.partial_cmp(&ob).unwrap_or(std::cmp::Ordering::Equal)
        } else {
            layers.hit_of(a).cmp(&layers.hit_of(b)).then_with(|| state.dom.at(a).serial.cmp(&state.dom.at(b).serial))
        }
    });
    result
}

/// Whether a LayerCollector is in a PlayerGui, the CoreGui or (in edit mode) the StarterGui
fn displayed(engine: &Engine, state: &State, ids: &Ids, root: InstanceId) -> bool {
    let mut current = state.dom.at(root).parent;
    while let Some(node) = current {
        let class = Some(state.dom.at(node).class);
        if class == ids.PlayerGui || class == ids.CoreGui {
            return true;
        }
        if class == ids.StarterGui {
            return engine.options.edit_mode();
        }
        current = state.dom.at(node).parent;
    }
    false
}

/// A rect of a negative width or height the other way round (a 0.747 client hits and clips by it)
fn upright(x: f64, y: f64, w: f64, h: f64) -> [f64; 4] {
    [if w < 0.0 { x + w } else { x }, if h < 0.0 { y + h } else { y }, w.abs(), h.abs()]
}

/// The rect an object clips its descendants to (a ScrollingFrame's window)
fn clip_rect(record: &Record) -> [f64; 4] {
    let (x, y) = absolute_position(record);
    match record.window {
        Some(window) => [x + window.x - record.x, y + window.y - record.y, window.w, window.h],
        None => upright(x, y, record.w, record.h),
    }
}

/// Whether the record's unturned rect lies wholly outside `clip`
fn outside(record: &Record, clip: Option<[f64; 4]>) -> bool {
    let Some(clip) = clip else { return false };
    if clip[2] <= 0.0 || clip[3] <= 0.0 {
        return true;
    }
    let (x, y) = absolute_position(record);
    x + record.w <= clip[0] || x >= clip[0] + clip[2] || y + record.h <= clip[1] || y >= clip[1] + clip[3]
}

struct Item {
    entry: Option<Entry>,
    z: f64,
    sequence: u32,
    group: bool,
    children: Vec<Item>,
}

struct Collect<'a> {
    ids: &'a Ids,
    reflection: &'a Reflection,
    root: InstanceId,
    state: &'a State,
    layout: &'a Layout,
    global: bool,
    rotation_clipping: bool,
    sequence: u32,
    /// Reused child lists across recursion levels
    pool: Vec<Vec<InstanceId>>,
}

/// What a node's children inherit besides the matrix and clip: whether a ScrollingFrame above is scrolled away from (0, 0)
/// (no AutomaticSize culling inside it), and whether the node is an AutomaticSize object culled with its children
#[derive(Clone, Copy, Default)]
struct Inherit {
    scrolled: bool,
    culled_parent: bool,
}

impl Collect<'_> {
    /// A property as a client draws it (its own value until a style changed anything)
    #[inline]
    fn get(&self, id: InstanceId, name: NameId) -> Option<&Value> {
        styled::seen_ref_get(self.state, self.layout.styled.get(), PartRef::Instance(id), name)
    }

    fn z(&self, id: InstanceId) -> f64 {
        self.get(id, self.ids.ZIndex).and_then(Value::as_number).unwrap_or(1.0)
    }

    /// GuiObject children, looking through Folders
    fn gui_children_into(&self, id: InstanceId, out: &mut Vec<InstanceId>) {
        for &child in &self.state.dom.at(id).children {
            let class = self.state.dom.at(child).class;
            if self.ids.is(self.reflection, class, self.ids.GuiObject) {
                out.push(child);
            } else if Some(class) == self.ids.Folder {
                self.gui_children_into(child, out);
            }
        }
    }

    /// The GuiObject children, by ZIndex (stable) unless Global
    fn ordered_children_into(&self, id: InstanceId, children: &mut Vec<InstanceId>) {
        children.clear();
        if self.layout.real_child_flags(self.state, id) & (F::GUI_OBJECT | F::FOLDER) == 0 {
            return;
        }
        self.gui_children_into(id, children);
        if !self.global && children.len() > 1 {
            let mut keyed: Vec<(f64, usize, InstanceId)> = children.iter().enumerate().map(|(i, &c)| (self.z(c), i, c)).collect();
            keyed.sort_by(|a, b| if a.0 == b.0 { a.1.cmp(&b.1) } else { a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal) });
            children.clear();
            children.extend(keyed.into_iter().map(|k| k.2));
        }
    }

    fn has_layout(&self, id: InstanceId) -> bool {
        self.layout.part_flags(self.state, id) & F::GRID_LAYOUTS != 0
    }

    /// An AutomaticSize object whose centre is not strictly inside its clip
    fn auto_culled(&self, id: InstanceId, record: &Record, clip: Option<[f64; 4]>) -> bool {
        let Some(clip) = clip else { return false };
        let automatic = matches!(self.get(id, self.ids.AutomaticSize), Some(Value::EnumItem(item)) if Some(*item) != self.ids.auto_none);
        if !automatic {
            return false;
        }
        let (cx, cy) = (record.x + record.w / 2.0, record.y + record.h / 2.0);
        !(cx > clip[0] && cx < clip[0] + clip[2] && cy > clip[1] && cy < clip[1] + clip[3])
    }

    fn is_text(&self, class: ClassId) -> bool {
        self.ids.texts.iter().flatten().any(|&text| self.ids.is(self.reflection, class, text))
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(&mut self, id: InstanceId, parent: &mut Item, out: &mut Vec<Entry>, matrix: Option<Transform>, clip: Option<[f64; 4]>, groups: Option<Rc<Vec<Group>>>, inherit: Inherit) {
        if self.layout.real_child_flags(self.state, id) & (F::GUI_OBJECT | F::FOLDER) == 0 {
            return;
        }
        let mut children = self.pool.pop().unwrap_or_default();
        self.ordered_children_into(id, &mut children);
        let ids = self.ids;
        for &child in &children {
            let Some(record) = self.layout.record(child) else { continue };
            if !record.visible {
                continue;
            }
            let instance = self.state.dom.at(child);
            let (class, serial) = (instance.class, instance.serial);
            let rotation = record.own_rotation.unwrap_or_else(|| self.get(child, ids.Rotation).and_then(Value::as_number).unwrap_or(0.0));
            let child_rotated = record.rotation != 0.0;
            let mut child_matrix = matrix;
            if rotation != 0.0 {
                let about = rotation_about(rotation, record.x + record.w / 2.0, record.y + record.h / 2.0);
                child_matrix = Some(compose(&matrix.unwrap_or(IDENTITY), &about));
            }
            self.sequence += 1;
            let escapes = child_rotated && !self.rotation_clipping;
            let node_clip = if escapes { None } else { clip };
            // (a turned object whose unturned rect is wholly outside its clip is culled, both modes)
            let rotation_culled = child_rotated && outside(record, clip);
            let auto = !inherit.scrolled && node_clip.is_some() && self.auto_culled(child, record, node_clip);
            let scroller = Some(class) == ids.ScrollingFrame;
            let entry = Entry {
                id: child,
                rect: upright(record.x, record.y, record.w, record.h),
                flat: {
                    let (x, y) = absolute_position(record);
                    upright(x, y, record.w, record.h)
                },
                scroller,
                matrix: child_matrix,
                clip: node_clip,
                culled: rotation_culled || (auto && !self.is_text(class)) || (inherit.culled_parent && !child_rotated),
                groups: groups.clone(),
                root: self.root,
                serial,
            };
            let child_inherit = Inherit {
                scrolled: inherit.scrolled || (scroller && self.get(child, ids.CanvasPosition).and_then(Value::as_vector2).is_some_and(|p| p.x != 0.0 || p.y != 0.0)),
                culled_parent: auto && !self.has_layout(child),
            };
            let is_group = Some(class) == ids.CanvasGroup;
            let mut child_clip = clip;
            let clips = matches!(self.get(child, ids.ClipsDescendants), Some(Value::Bool(true))) || is_group;
            if clips && !child_rotated {
                let rect = clip_rect(record);
                let (mut x1, mut y1, mut x2, mut y2) = (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]);
                if let Some(c) = clip {
                    x1 = x1.max(c[0]);
                    y1 = y1.max(c[1]);
                    x2 = x2.min(c[0] + c[2]);
                    y2 = y2.min(c[1] + c[3]);
                }
                child_clip = Some([x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0)]);
            }
            let child_groups = if is_group {
                let mut list = groups.as_ref().map(|g| (**g).clone()).unwrap_or_default();
                list.push(Group { rect: (!child_rotated).then(|| upright(record.x, record.y, record.w, record.h)), culled: rotation_culled });
                Some(Rc::new(list))
            } else {
                groups.clone()
            };
            if self.global {
                let mut item = Item { entry: Some(entry), z: self.z(child), sequence: self.sequence, group: is_group, children: Vec::new() };
                self.visit(child, &mut item, out, child_matrix, child_clip, child_groups, child_inherit);
                parent.children.push(item);
            } else {
                out.push(entry);
                self.visit(child, parent, out, child_matrix, child_clip, child_groups, child_inherit);
            }
        }
        children.clear();
        if self.pool.len() < 32 {
            self.pool.push(children);
        }
    }
}

fn flatten(item: Item, list: &mut Vec<Item>) {
    for mut child in item.children {
        if child.group {
            list.push(child);
        } else {
            let grandchildren = std::mem::take(&mut child.children);
            let holder = Item { entry: None, z: 0.0, sequence: 0, group: false, children: grandchildren };
            list.push(child);
            flatten(holder, list);
        }
    }
}

fn emit_global(mut item: Item, include_self: bool, out: &mut Vec<Entry>) {
    if include_self && let Some(entry) = item.entry.take() {
        out.push(entry);
    }
    let mut list = Vec::new();
    flatten(item, &mut list);
    // ((Z, Sequence) is a total order)
    list.sort_by(|a, b| if a.z != b.z { a.z.partial_cmp(&b.z).unwrap_or(std::cmp::Ordering::Equal) } else { a.sequence.cmp(&b.sequence) });
    for child in list {
        if child.group {
            emit_global(child, true, out);
        } else if let Some(entry) = child.entry {
            out.push(entry);
        }
    }
}

/// A screen point in the matrix' local (unturned) space
fn to_local(m: &Option<Transform>, x: f64, y: f64) -> (f64, f64) {
    let Some(m) = m else { return (x, y) };
    let determinant = m[0] * m[3] - m[2] * m[1];
    if determinant == 0.0 {
        return (f64::INFINITY, f64::INFINITY);
    }
    let (dx, dy) = (x - m[4], y - m[5]);
    ((m[3] * dx - m[2] * dy) / determinant, (-m[1] * dx + m[0] * dy) / determinant)
}

fn within(r: &[f64; 4], x: f64, y: f64) -> bool {
    x >= r[0] - EPSILON && y >= r[1] - EPSILON && x <= r[0] + r[2] + EPSILON && y <= r[1] + r[3] + EPSILON
}

/// Whether (x, y) is cut off from the entry: culled, outside a CanvasGroup it is drawn in, or outside its clip
fn cut_off(entry: &Entry, x: f64, y: f64) -> bool {
    if entry.culled {
        return true;
    }
    if let Some(groups) = &entry.groups
        && groups.iter().any(|group| group.culled || group.rect.is_some_and(|rect| !within(&rect, x, y)))
    {
        return true;
    }
    entry.clip.is_some_and(|clip| clip[2] <= 0.0 || clip[3] <= 0.0 || !within(&clip, x, y))
}

/// The local point, where (x, y) lies inside the entry's unrounded shape and clip
fn point_in_rect(entry: &Entry, x: f64, y: f64) -> Option<(f64, f64)> {
    if cut_off(entry, x, y) {
        return None;
    }
    if entry.scroller && entry.matrix.is_some() && !within(&entry.flat, x, y) {
        return None;
    }
    let (lx, ly) = to_local(&entry.matrix, x, y);
    within(&entry.rect, lx, ly).then_some((lx, ly))
}

/// Whether a local point inside `r` lies inside the corner circles `corners` (top left, top right, bottom right, bottom left)
fn in_corners(r: &[f64; 4], corners: &[f64; 4], lx: f64, ly: f64) -> bool {
    // (the corner's circle where the point is in its square; at most one is, the radii being at most half a side)
    let right = lx > r[0] + r[2] / 2.0;
    let below = ly > r[1] + r[3] / 2.0;
    let radius = corners[match (right, below) {
        (false, false) => 0,
        (true, false) => 1,
        (true, true) => 2,
        (false, true) => 3,
    }];
    let dx = if right { lx - (r[0] + r[2] - radius) } else { r[0] + radius - lx };
    let dy = if below { ly - (r[1] + r[3] - radius) } else { r[1] + radius - ly };
    dx <= 0.0 || dy <= 0.0 || dx * dx + dy * dy <= radius * radius + EPSILON
}

/// The radii `id`'s first UICorner child (or the pseudo-instance a style gives it) rounds its corners by: each corner's scale of
/// the shorter side plus its offset (scaled by the UIScales above), at most half the shorter side
fn corners(state: &State, layout: &Layout, ids: &Ids, id: InstanceId, w: f64, h: f64) -> [f64; 4] {
    let (Some(class), Some(radii)) = (ids.UICorner, ids.radii) else { return [0.0; 4] };
    let (real, pseudo) = layout.child_and_pseudo_flags(state, id);
    if (real | pseudo) & F::UI_CORNER == 0 {
        return [0.0; 4];
    }
    let part = if real & F::UI_CORNER != 0 {
        match state.dom.find_child_of_class(id, class) {
            Some(child) => PartRef::Instance(child),
            None => return [0.0; 4],
        }
    } else {
        match crate::styles::pseudo(state, id).iter().find(|p| p.class == class) {
            Some(p) => PartRef::Pseudo(p),
            None => return [0.0; 4],
        }
    };
    let scale = layout.record(id).map_or(1.0, |record| record.scale);
    let short = w.abs().min(h.abs());
    let seen = layout.styled.get();
    radii.map(|name| match styled::seen_ref_get(state, seen, part, name) {
        Some(Value::UDim(radius)) => (radius.scale as f64 * short + radius.offset as f64 * scale).clamp(0.0, short / 2.0),
        _ => 0.0,
    })
}

/// One GuiObject of the screen's draw order, with the clip a geometric diagnostic needs (inspect.rs)
pub(crate) struct DrawObject {
    pub id: InstanceId,
    pub rect: [f64; 4],
    pub matrix: Option<Transform>,
    /// The entry's clip and every CanvasGroup it is drawn in, intersected, in screen pixels
    pub clip: Option<[f64; 4]>,
    pub culled: bool,
    pub root: InstanceId,
}

fn intersect_clips(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    [x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0)]
}

/// The displayed LayerCollectors' GuiObjects in draw order, bottom first, as [`objects_at`] reads them, with the effective clip
/// of each: its own clip and each CanvasGroup it is drawn in, intersected in screen pixels. Unlike the hit list, objects made
/// since the last frame are included (the layout is laid out first), so a diagnostic sees the state as it is now.
pub(crate) fn draw_order(engine: &Engine) -> Vec<DrawObject> {
    let Some(ids) = ids(engine) else { return Vec::new() };
    let roots = displayed_roots(engine, &engine.state.borrow(), &ids);
    if engine.options.server() {
        crate::gui::wake(engine);
        for &root in &roots {
            super::layout::ensure_uncharged(engine, root);
        }
    }
    super::layout::update_all(engine);
    let mut order: Vec<Entry> = Vec::new();
    {
        let layout_guard = engine.layout().borrow();
        let Some(layout) = layout_guard.as_ref() else { return Vec::new() };
        let state = engine.state.borrow();
        if ids.BillboardGui.is_some() {
            for place in world::places(engine, &state, layout, &ids, &roots) {
                collect_root(engine, &state, layout, &ids, place.root, Some(&place), &mut order);
            }
        }
    }
    {
        let screen = screen_order(engine, &ids);
        order.extend(screen.iter().cloned());
    }
    order
        .into_iter()
        .map(|entry| {
            let mut clip = entry.clip;
            let mut group_culled = false;
            if let Some(groups) = &entry.groups {
                for group in groups.iter() {
                    if group.culled {
                        group_culled = true;
                        break;
                    }
                    if let Some(rect) = group.rect {
                        clip = Some(match clip {
                            Some(current) => intersect_clips(current, rect),
                            None => rect,
                        });
                    }
                }
            }
            if group_culled {
                clip = Some([0.0, 0.0, 0.0, 0.0]);
            }
            DrawObject { id: entry.id, rect: entry.rect, matrix: entry.matrix, clip, culled: entry.culled, root: entry.root }
        })
        .collect()
}

/// The displayed GuiObjects at screen point (x, y) (layout screen pixels, topbar inset included), topmost first, across
/// every displayed LayerCollector, as the current layout has it (objects made since the last frame included). The
/// harness-input helper (`interact.rs` `Context.Click`) reads it.
pub(crate) fn screen_objects_at(engine: &Engine, x: f64, y: f64) -> Vec<InstanceId> {
    let Some(ids) = ids(engine) else { return Vec::new() };
    let roots = displayed_roots(engine, &engine.state.borrow(), &ids);
    if engine.options.server() {
        crate::gui::wake(engine);
        for &root in &roots {
            super::layout::ensure_uncharged(engine, root);
        }
    }
    super::layout::update_all(engine);
    let mut order: Vec<Entry> = Vec::new();
    {
        let layout_guard = engine.layout().borrow();
        let Some(layout) = layout_guard.as_ref() else { return Vec::new() };
        let state = engine.state.borrow();
        if ids.BillboardGui.is_some() {
            for place in world::places(engine, &state, layout, &ids, &roots) {
                collect_root(engine, &state, layout, &ids, place.root, Some(&place), &mut order);
            }
        }
    }
    {
        let screen = screen_order(engine, &ids);
        order.extend(screen.iter().cloned());
    }
    let state = engine.state.borrow();
    let layout_guard = engine.layout().borrow();
    let Some(layout) = layout_guard.as_ref() else { return Vec::new() };
    order
        .iter()
        .rev()
        .filter(|entry| {
            point_in_rect(entry, x, y).is_some_and(|(lx, ly)| in_corners(&entry.rect, &corners(&state, layout, &ids, entry.id, entry.rect[2], entry.rect[3]), lx, ly))
        })
        .map(|entry| entry.id)
        .collect()
}

/// GetGuiObjectsAtPosition: the GuiObjects at the point (x, y) that `holder` (a BasePlayerGui or LayerCollector) holds or is the
/// LayerCollector of, topmost first
pub fn objects_at(engine: &Engine, holder: InstanceId, x: f64, y: f64) -> Vec<InstanceId> {
    let Some(ids) = ids(engine) else { return Vec::new() };
    let (holder_class, server) = (engine.state.borrow().dom.at(holder).class, engine.options.server());
    let collector = ids.is(&engine.reflection, holder_class, ids.LayerCollector);
    // (a server lays out what its scripts read: these roots, as a client lays them out)
    let roots = displayed_roots(engine, &engine.state.borrow(), &ids);
    if server {
        crate::gui::wake(engine);
        for &root in &roots {
            super::layout::ensure_uncharged(engine, root);
        }
    }
    super::layout::update_all(engine);
    let elsewhere = collector && !roots.contains(&holder);
    if elsewhere {
        // (a ScreenGui out of the screen's GUIs lists its own objects, laid out as it is read)
        super::layout::ensure_uncharged(engine, holder);
    }
    // (whole pixels: a fraction rounds to the nearest, a half up; a BasePlayerGui's point below the top bar)
    let inset = if collector || server { 0.0 } else { engine.profile().device.topbar_inset() };
    let (x, y) = ((x + 0.5).floor(), (y + 0.5).floor() + inset);
    let mut order: Vec<Entry> = Vec::new();
    {
        let layout_guard = engine.layout().borrow();
        let Some(layout) = layout_guard.as_ref() else { return Vec::new() };
        let state = engine.state.borrow();
        if ids.BillboardGui.is_some_and(|billboard| roots.iter().any(|&root| state.dom.at(root).class == billboard)) {
            for place in world::places(engine, &state, layout, &ids, &roots) {
                if place.root == holder || state.dom.is_descendant_of(place.root, holder) {
                    collect_root(engine, &state, layout, &ids, place.root, Some(&place), &mut order);
                }
            }
        }
        if elsewhere && holder_class == ids.ScreenGui {
            collect_root(engine, &state, layout, &ids, holder, None, &mut order);
        }
    }
    if !elsewhere {
        let screen = screen_order(engine, &ids);
        let state = engine.state.borrow();
        order.extend(screen.iter().filter(|entry| entry.root == holder || state.dom.is_descendant_of(entry.root, holder)).cloned());
    }
    let made = engine.gui.hits.made.get();
    let state = engine.state.borrow();
    let layout_guard = engine.layout().borrow();
    let Some(layout) = layout_guard.as_ref() else { return Vec::new() };
    order
        .iter()
        .rev()
        .filter(|entry| entry.serial <= made || entry.serial >= crate::dom::STARTING_SERIALS)
        .filter(|entry| {
            point_in_rect(entry, x, y).is_some_and(|(lx, ly)| in_corners(&entry.rect, &corners(&state, layout, &ids, entry.id, entry.rect[2], entry.rect[3]), lx, ly))
        })
        .map(|entry| entry.id)
        .collect()
}
