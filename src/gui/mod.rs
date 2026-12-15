//! The GUI a client lays out: the layout of every LayerCollector's GuiObjects (sizes, positions, AutomaticSize, constraints,
//! list / grid / page / table / flex layouts, scrolling, text bounds; [`layout`]), the order its LayerCollectors came in
//! ([`layers`]), the styled values the layout reads ([`styled`]), the text it measures ([`text`]) and the rectangles
//! Path2Ds resolve against ([`path2d_layout`]). A script reads the
//! results as a Roblox client gives them: AbsoluteSize, AbsolutePosition, AbsoluteRotation, AbsoluteCanvasSize,
//! AbsoluteWindowSize, AbsoluteContentSize, AbsoluteCellSize and AbsoluteCellCount, TextBounds and TextFits, CanvasPosition
//! clamped, UIPageLayout navigation, with their Changed signals after each frame's layout.
//!
//! Every engine has it ([`install`], at Engine.Start before the host's layers): a client and an edit engine lay their GUI out
//! as a client does, a server only for its scripts' reads, its text measured as a client's (layout/install.rs `install_server`), and
//! `R_ENGINE_GUI_LAYOUT=0` leaves it out (those members then keep their static values). A host that draws the GUI reads the layout's records (`Engine::layout`), lays
//! text out with its fonts ([`set_text_layouter`]) and hears of a script's reads of an object's rectangle
//! ([`set_laid_out`]).

pub mod cache_counts;
pub mod hit;
pub mod layers;
pub mod layout;
pub mod num;
pub mod path2d_layout;
pub mod rich_text;
pub mod styled;
pub mod text;
pub mod world;

use std::{
    any::Any,
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::OnceLock,
};

use crate::{Engine, InstanceId};

type LaidOutHandler = Cell<Option<fn(&Engine, InstanceId)>>;

/// The GUI's state in an engine (`Engine::gui`).
pub struct Gui {
    /// The layout's state (records, invalidation stamps, caches): None until [`install`]
    pub layout: RefCell<Option<layout::Layout>>,
    /// The LayerCollectors' order among equal DisplayOrders
    pub layer_order: RefCell<layers::LayerOrder>,
    /// Where the parents of Path2Ds were at the last frame's layout
    pub path_frames: RefCell<path2d_layout::Frames>,
    /// What GetGuiObjectsAtPosition reads: the ScreenGuis' draw order, and what the last frame drew
    pub hits: hit::Hits,
    /// Who lays text out for the layout: [`text::StudioText`] unless a host gave its own
    text: RefCell<Rc<dyn text::TextLayouter>>,
    /// A host's handler of a script's read of an object's AbsolutePosition, AbsoluteSize or AbsoluteRotation
    laid_out: LaidOutHandler,
    /// A server's layout before its scripts' first read: the engine it starts in then ([`wake`])
    asleep: RefCell<Option<Weak<Engine>>>,
    /// Whether `asleep` holds an engine (one load on every read)
    sleeping: Cell<bool>,
}

impl Default for Gui {
    fn default() -> Self {
        Gui {
            layout: RefCell::new(None),
            layer_order: RefCell::default(),
            path_frames: RefCell::default(),
            hits: hit::Hits::default(),
            text: RefCell::new(Rc::new(text::StudioText)),
            laid_out: Cell::new(None),
            asleep: RefCell::new(None),
            sleeping: Cell::new(false),
        }
    }
}

impl Gui {
    /// Drops what refers back to the engine or holds its instances (Engine::teardown)
    pub(crate) fn teardown(&self) {
        drop(self.layout.borrow_mut().take());
        drop(std::mem::take(&mut *self.layer_order.borrow_mut()));
        drop(std::mem::take(&mut *self.path_frames.borrow_mut()));
        self.hits.teardown();
        let r_engine: Rc<dyn text::TextLayouter> = Rc::new(text::StudioText);
        drop(std::mem::replace(&mut *self.text.borrow_mut(), r_engine));
        self.laid_out.set(None);
        self.sleeping.set(false);
        drop(self.asleep.borrow_mut().take());
    }

    /// Who lays text out for the layout now
    pub fn text_layouter(&self) -> Rc<dyn text::TextLayouter> {
        self.text.borrow().clone()
    }
}

/// Whether engines lay their GUI out: `R_ENGINE_GUI_LAYOUT=0` leaves it out.
pub fn enabled() -> bool {
    crate::env_track::var(crate::env_track::Key::R_ENGINE_GUI_LAYOUT).as_deref() != Some("0")
}

/// Installs the GUI's layout in `engine` (Engine.Start, after the engine's own behaviours, before the host's layers): its
/// state, invalidation hooks, getters, setters, methods and per-frame pass, and the LayerCollectors' order. Once: a later
/// call does nothing (a host's layer installs it in an engine started with `R_ENGINE_GUI_LAYOUT=0`). A server's layout has its
/// getters, setters and methods only, and the rest from its scripts' first read ([`wake`]; layout/install.rs `install_server`).
pub fn install(engine: &Rc<Engine>) {
    if engine.gui.layout.borrow().is_some() || engine.gui.sleeping.get() {
        return;
    }
    if engine.options.server() {
        layout::install_server(engine);
        hit::install(engine);
        *engine.gui.asleep.borrow_mut() = Some(Rc::downgrade(engine));
        engine.gui.sleeping.set(true);
        return;
    }
    layout::install(engine);
    path2d_layout::install(engine);
    layers::install(engine);
    hit::install(engine);
}

/// A script reads or writes what a server lays out: its layout starts (state and invalidation hooks; once, and nothing on a
/// client, whose layout started with the engine). Until then a server run pays nothing for a GUI it never reads.
#[inline]
pub(crate) fn wake(engine: &Engine) {
    if engine.gui.sleeping.get() {
        wake_server(engine);
    }
}

#[cold]
fn wake_server(engine: &Engine) {
    // (the hooks are taken while a hook runs: the next read starts it)
    if engine.hooks.try_borrow_mut().is_err() {
        return;
    }
    engine.gui.sleeping.set(false);
    let owner = engine.gui.asleep.borrow_mut().take();
    if let Some(engine) = owner.and_then(|owner| owner.upgrade()) {
        layout::start(&engine);
    }
}

/// A host lays the layout's text out with `layouter` from now on (its fonts; [`text::TextMeasure::drawn`] carries what it
/// laid out to its drawing). What was laid out already is laid out again.
pub fn set_text_layouter(engine: &Engine, layouter: Rc<dyn text::TextLayouter>) {
    *engine.gui.text.borrow_mut() = layouter;
    // (a layer's install comes before anything is laid out: nothing to lay out again)
    let laid_out = engine.layout().borrow().as_ref().is_some_and(|layout| layout.counts().0 > 0);
    if laid_out {
        layout::invalidate(engine);
    }
}

/// A host hears of a script's reads of an object's AbsolutePosition, AbsoluteSize or AbsoluteRotation (laid out for the read
/// first): a client's hit tests meet the object where the read laid it out.
pub fn set_laid_out(engine: &Engine, handler: fn(&Engine, InstanceId)) {
    engine.gui.laid_out.set(Some(handler));
}

/// A script read `id`'s rectangle ([`set_laid_out`])
#[inline]
pub(crate) fn laid_out(engine: &Engine, id: InstanceId) {
    if let Some(handler) = engine.gui.laid_out.get() {
        handler(engine, id);
    }
}

/// A host's memory scope around the layout's work (its allocations counted as the layout's), set once a process
pub static MEMORY_SCOPE: OnceLock<fn() -> Box<dyn Any>> = OnceLock::new();

/// The host's memory scope for the layout's work ([`MEMORY_SCOPE`]), held until dropped; None without one
#[inline]
pub(crate) fn memory_scope() -> Option<Box<dyn Any>> {
    MEMORY_SCOPE.get().map(|scope| scope())
}
