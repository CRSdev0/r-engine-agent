//! Geometric diagnostic report (`r-engine run --inspect <file.json> [--inspect-svg <file.svg>]`): what a client lays out and
//! projects at the end of a run, as deterministic JSON for an agent to reason about, without drawing a single pixel.
//!
//! - **GUI:** every displayed GuiObject in the client's draw order ([`crate::gui::hit::draw_order`]), bottom first, with its
//!   rectangle, screen-space corners and bounding rect, accumulated rotation, effective clip (its own clip and every
//!   CanvasGroup, intersected), visible rectangle on the screen, culling, ZIndex, background colour and transparency and,
//!   for text objects, the laid-out text size, bounds, fit and colour. Unrelated objects whose visible rectangles overlap
//!   are listed as `overlaps` (below/above in draw order). Issues name culled, zero-size, off-screen and non-fitting objects.
//!   Geometry comes from the same layout records and draw-order walk (ported from r-interface) that `GetGuiObjectsAtPosition`
//!   answers from; appearance (textures, rounded corners, gradients, strokes, shadows, Path2Ds, images, glyph shapes) is not
//!   drawn or modelled here.
//! - **Parts:** every BasePart in the Workspace, in tree order, with its shape, size, colour, transparency and projection
//!   through the CurrentCamera (the camera's projection calibrated in `world/camera.rs`): the projected bounding box
//!   clipped to the viewport, whether it is behind the camera (or crosses its near plane), depth and distance from the
//!   camera, viewport area fraction (an upper bound: the projected box, not the exact silhouette) and the projected box
//!   corners. `nearestFirst` orders part indices near to far. Parts are boxes/wedges/balls/cylinders as far as their `Size`
//!   box goes; meshes, terrain, lighting, materials, textures, decals, particles, trails and beams are not modelled and
//!   occlusion is only the depth order of these boxes, not a pixel test.
//! - **SVG:** an optional geometry-only debug picture (`svg`) drawn from this same report: part boxes as wireframe,
//!   GUI objects as coloured rectangles/polygons with plain system-font text. It is explicitly approximate and never a
//!   Roblox render; real images come from `r-engine record` and `r-object`.
//!
//! Nothing in JSON is a pixel prediction: the report describes the geometry and properties a client lays out and projects.

use std::{fmt::Write as _, path::{Path, PathBuf}};

use glam::{Affine3A, Vec3};
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::{
    ClassId, Engine, InstanceId, NameId, State, Value,
    gui::styled::{self, PartRef},
    world::{
        self, camera, frame,
        query::Shape,
    },
};

/// The report schema version.
pub const SCHEMA: u32 = 1;

const MAX_OVERLAPS: usize = 200;
const MAX_ISSUES: usize = 200;

const EDGES: [(usize, usize); 12] = [(0, 1), (2, 3), (4, 5), (6, 7), (0, 2), (1, 3), (4, 6), (5, 7), (0, 4), (1, 5), (2, 6), (3, 7)];

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema: u32,
    pub run_context: String,
    pub mode: String,
    pub time: f64,
    pub screen: Screen,
    pub camera: Option<CameraReport>,
    pub gui: GuiReport,
    pub parts: PartsReport,
    pub issues: Vec<Issue>,
    pub issues_truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Screen {
    pub width: f64,
    pub height: f64,
    pub topbar_inset: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraReport {
    pub path: String,
    pub position: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub look: [f32; 3],
    pub field_of_view: f32,
    pub viewport: [f32; 2],
    pub near_plane: f32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiReport {
    pub count: usize,
    pub draw_order: Vec<GuiObject>,
    pub overlaps: Vec<Overlap>,
    pub overlap_count: usize,
    pub overlaps_truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiObject {
    /// The object's index in the bottom-to-top draw order
    pub order: usize,
    pub path: String,
    pub class: String,
    /// The root LayerCollector it is drawn in (a ScreenGui or BillboardGui)
    pub root: String,
    /// The layout record's rectangle, upright, in the unrotated frame of its nearest rotated ancestor (screen pixels when
    /// unrotated)
    pub rect: [f64; 4],
    /// The 2D affine transform from `rect`'s frame to screen pixels: [a, b, c, d, e, f] with x' = a*x + c*y + e, y' = b*x +
    /// d*y + f
    pub matrix: [f64; 6],
    /// The four corners in screen pixels: top-left, top-right, bottom-right, bottom-left of `rect` in its own frame
    pub corners: [[f64; 2]; 4],
    /// The axis-aligned bounding box of `corners` in screen pixels
    pub screen_rect: [f64; 4],
    /// The accumulated rotation in degrees (from `matrix`)
    pub rotation: f64,
    /// The effective clip in screen pixels: its own clip and every CanvasGroup it is drawn in, intersected; null with none
    pub clip: Option<[f64; 4]>,
    /// `screen_rect` intersected with `clip` (zero-sized when fully clipped)
    pub clipped_rect: [f64; 4],
    /// `clipped_rect` intersected with the screen, when it has a positive area
    pub visible_rect: Option<[f64; 4]>,
    pub on_screen: bool,
    pub culled: bool,
    pub z_index: f64,
    pub background_color: [f64; 3],
    pub background_transparency: f64,
    pub text: Option<TextReport>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextReport {
    pub text: String,
    pub font_size: f64,
    pub bounds: [f64; 2],
    pub fits: bool,
    pub color: [f64; 3],
    pub transparency: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overlap {
    pub below: String,
    pub above: String,
    pub below_order: usize,
    pub above_order: usize,
    pub rect: [f64; 4],
    pub area: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartsReport {
    pub count: usize,
    pub items: Vec<PartReport>,
    /// Indices into `items`, nearest to the camera first (by projected center depth)
    pub nearest_first: Vec<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartReport {
    pub path: String,
    pub class: String,
    pub shape: String,
    pub size: [f64; 3],
    pub position: [f32; 3],
    pub color: [f64; 3],
    /// Effective transparency: `1 - (1 - Transparency) * (1 - LocalTransparencyModifier)`
    pub transparency: f64,
    pub anchored: bool,
    pub projection: Option<PartProjection>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartProjection {
    pub on_screen: bool,
    /// Every box corner is behind the camera
    pub behind_camera: bool,
    /// Some box corner is in front of the near plane (closer than it, or behind the camera)
    pub near_clipped: bool,
    /// Projected bounding box of the box clipped to the near plane, in camera viewport pixels, before clipping to the viewport
    pub screen_rect: Option<[f64; 4]>,
    /// `screen_rect` clipped to the camera viewport, when it has a positive area
    pub viewport_rect: Option<[f64; 4]>,
    /// `viewport_rect`'s area over the camera viewport's; an upper bound of the part's pixel coverage
    pub screen_area_fraction: f64,
    /// Depth of the part's center along the camera's look vector, in studs (negative behind the camera)
    pub depth: f64,
    /// Distance from the camera to the part's center, in studs
    pub distance: f64,
    /// The 8 local box corners (bit 0 = +X, bit 1 = +Y, bit 2 = +Z) projected, null for a corner behind the camera
    pub projected_corners: Vec<Option<[f64; 2]>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub kind: String,
    pub path: String,
    pub order: Option<usize>,
}

struct IssueSink {
    list: Vec<Issue>,
    total: usize,
}

impl IssueSink {
    fn new() -> Self {
        IssueSink { list: Vec::new(), total: 0 }
    }

    fn push(&mut self, kind: &str, path: &str, order: Option<usize>) {
        self.total += 1;
        if self.list.len() < MAX_ISSUES {
            self.list.push(Issue { kind: kind.into(), path: path.into(), order });
        }
    }
}

fn map_point(m: &[f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

fn bbox(corners: &[[f64; 2]; 4]) -> [f64; 4] {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for [x, y] in corners {
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
        max_x = max_x.max(*x);
        max_y = max_y.max(*y);
    }
    [min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)]
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    [x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0)]
}

fn positive(rect: [f64; 4]) -> bool {
    rect[2] > 0.0 && rect[3] > 0.0
}

fn finite(rect: &[f64; 4]) -> bool {
    rect.iter().all(|value| value.is_finite())
}

fn gui_ref<'a>(state: &'a State, seen: bool, id: InstanceId, engine: &Engine, name: &str) -> Option<&'a Value> {
    let name = engine.reflection.name_id(name)?;
    styled::seen_ref_get(state, seen, PartRef::Instance(id), name)
}

fn gui_number(state: &State, seen: bool, id: InstanceId, engine: &Engine, name: &str) -> Option<f64> {
    gui_ref(state, seen, id, engine, name).and_then(Value::as_number)
}

fn gui_color(state: &State, seen: bool, id: InstanceId, engine: &Engine, name: &str) -> Option<[f64; 3]> {
    gui_ref(state, seen, id, engine, name).and_then(Value::as_color3).map(|color| [f64::from(color.r), f64::from(color.g), f64::from(color.b)])
}

fn gui_string(state: &State, seen: bool, id: InstanceId, engine: &Engine, name: &str) -> Option<String> {
    match gui_ref(state, seen, id, engine, name)? {
        Value::String(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        _ => None,
    }
}

struct PartNames {
    base_part: ClassId,
    cframe: NameId,
    size: NameId,
    transparency: Option<NameId>,
    local_transparency_modifier: Option<NameId>,
    color: Option<NameId>,
    anchored: Option<NameId>,
}

impl PartNames {
    fn resolve(engine: &Engine) -> Option<PartNames> {
        let reflection = &engine.reflection;
        Some(PartNames {
            base_part: reflection.class_id("BasePart")?,
            cframe: reflection.name_id("CFrame")?,
            size: reflection.name_id("Size")?,
            transparency: reflection.name_id("Transparency"),
            local_transparency_modifier: reflection.name_id("LocalTransparencyModifier"),
            color: reflection.name_id("Color"),
            anchored: reflection.name_id("Anchored"),
        })
    }
}

fn shape_name(shape: Shape) -> &'static str {
    match shape {
        Shape::Box(_) => "Block",
        Shape::Ball(_) => "Ball",
        Shape::Cylinder(..) => "Cylinder",
        Shape::Wedge(_) => "Wedge",
        Shape::CornerWedge(_) => "CornerWedge",
        Shape::Truss(_) => "Truss",
    }
}

fn project_part(projector: &camera::Projector, transform: Affine3A, size: [f64; 3]) -> PartProjection {
    let half = Vec3::new((size[0].max(0.0) * 0.5) as f32, (size[1].max(0.0) * 0.5) as f32, (size[2].max(0.0) * 0.5) as f32);
    let mut world = [Vec3::ZERO; 8];
    let mut xy = [(0.0f32, 0.0f32); 8];
    let mut depths = [0.0f32; 8];
    for (index, point) in world.iter_mut().enumerate() {
        let sign = |bit: usize| if index & (1 << bit) == 0 { -1.0f32 } else { 1.0f32 };
        let local = Vec3::new(sign(0) * half.x, sign(1) * half.y, sign(2) * half.z);
        *point = transform.transform_point3(local);
        let (x, y, depth, _) = projector.project(*point);
        xy[index] = (x, y);
        depths[index] = depth;
    }
    let info = projector.info();
    let near = info.near_plane;
    let behind_camera = depths.iter().all(|&depth| depth <= 0.0);
    let near_clipped = depths.iter().any(|&depth| depth < near);
    let projected_corners: Vec<Option<[f64; 2]>> = (0..8)
        .map(|index| (depths[index] > 0.0).then_some([f64::from(xy[index].0), f64::from(xy[index].1)]))
        .collect();
    // The box clipped to the near plane: its corners in front of the plane and where its edges cross it
    let mut points: Vec<(f32, f32)> = Vec::new();
    for index in 0..8 {
        if depths[index] >= near {
            points.push(xy[index]);
        }
    }
    for (a, b) in EDGES {
        let (da, db) = (depths[a], depths[b]);
        if (da >= near) != (db >= near) {
            let t = (near - da) / (db - da);
            let point = world[a].lerp(world[b], t);
            let (x, y, _, _) = projector.project(point);
            points.push((x, y));
        }
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (x, y) in points {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let screen_rect = min_x.is_finite().then(|| [f64::from(min_x), f64::from(min_y), f64::from(max_x - min_x), f64::from(max_y - min_y)]);
    let viewport = [f64::from(info.viewport[0]), f64::from(info.viewport[1])];
    let viewport_rect = screen_rect.and_then(|rect| {
        let clipped = intersect(rect, [0.0, 0.0, viewport[0], viewport[1]]);
        (positive(clipped) && finite(&clipped)).then_some(clipped)
    });
    let screen_area_fraction = viewport_rect.map_or(0.0, |rect| rect[2] * rect[3] / (viewport[0] * viewport[1]).max(1.0));
    let center = transform.transform_point3(Vec3::ZERO);
    let (_, _, depth, _) = projector.project(center);
    let distance = (center - Vec3::from_array(info.position)).length();
    PartProjection {
        on_screen: viewport_rect.is_some(),
        behind_camera,
        near_clipped,
        screen_rect,
        viewport_rect,
        screen_area_fraction,
        depth: f64::from(depth),
        distance: f64::from(distance),
        projected_corners,
    }
}

/// Build the geometric diagnostic report of `engine` as it is now.
pub fn report(engine: &Engine) -> Report {
    let drawn = crate::gui::hit::draw_order(engine);
    let run_context = if engine.options.server() {
        "server"
    } else if engine.options.edit_mode() {
        "edit"
    } else if crate::loopback::summary(engine).is_some() {
        "loopback"
    } else {
        "client"
    };
    let state = engine.state.borrow();
    let layout_guard = engine.layout().borrow();
    let layout = layout_guard.as_ref();
    let (screen_width, screen_height, top_inset) = match layout {
        Some(layout) => (layout.viewport_width, layout.viewport_height, layout.top_inset),
        None if engine.options.server() => (800.0, 600.0, 0.0),
        None => {
            let (width, height) = engine.profile().device.viewport();
            (width, height, engine.profile().device.topbar_inset())
        }
    };
    let screen = Screen { width: screen_width, height: screen_height, topbar_inset: top_inset };
    let seen = layout.is_some_and(|layout| layout.styled.get());

    // GUI: draw order, rectangles, clips, text and overlaps
    let mut issues = IssueSink::new();
    let mut objects = Vec::with_capacity(drawn.len());
    let mut ids = Vec::with_capacity(drawn.len());
    for (order, object) in drawn.iter().enumerate() {
        let Some(instance) = state.dom.get(object.id) else { continue };
        let class = engine.reflection.class(instance.class).name.to_string();
        let path = state.dom.full_name(&engine.reflection, object.id);
        let matrix = object.matrix.unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let [x, y, width, height] = object.rect;
        let corners = [
            map_point(&matrix, x, y),
            map_point(&matrix, x + width, y),
            map_point(&matrix, x + width, y + height),
            map_point(&matrix, x, y + height),
        ];
        let screen_rect = bbox(&corners);
        let rotation = matrix[1].atan2(matrix[0]).to_degrees();
        let clipped_rect = object.clip.map_or(screen_rect, |clip| intersect(screen_rect, clip));
        let visible = intersect(clipped_rect, [0.0, 0.0, screen_width, screen_height]);
        let visible_rect = (positive(visible) && finite(&visible)).then_some(visible);
        let on_screen = !object.culled && visible_rect.is_some();
        let z_index = gui_number(&state, seen, object.id, engine, "ZIndex").unwrap_or(1.0);
        let background_color = gui_color(&state, seen, object.id, engine, "BackgroundColor3").unwrap_or([0.0, 0.0, 0.0]);
        let background_transparency = gui_number(&state, seen, object.id, engine, "BackgroundTransparency").unwrap_or(0.0);
        let text = layout.and_then(|layout| layout.record(object.id)).and_then(|record| record.text.as_ref()).map(|measure| {
            let mut text = gui_string(&state, seen, object.id, engine, "Text").unwrap_or_default();
            if text.is_empty() && class == "TextBox" {
                text = gui_string(&state, seen, object.id, engine, "PlaceholderText").unwrap_or_default();
            }
            // The layout pass stores the client's full TextFits (fit size against the content box); the measure alone is
            // only one half of it
            let fits = engine
                .reflection
                .name_id("TextFits")
                .and_then(|name| state.dom.raw_get(object.id, name))
                .and_then(Value::as_bool)
                .unwrap_or(measure.layout_fits);
            TextReport {
                text,
                font_size: measure.text_size,
                bounds: [measure.absolute_x, measure.absolute_y],
                fits,
                color: gui_color(&state, seen, object.id, engine, "TextColor3").unwrap_or([0.0, 0.0, 0.0]),
                transparency: gui_number(&state, seen, object.id, engine, "TextTransparency").unwrap_or(0.0),
            }
        });
        if object.culled {
            issues.push("gui-culled", &path, Some(order));
        } else if width <= 0.0 || height <= 0.0 {
            issues.push("gui-zero-size", &path, Some(order));
        } else if !on_screen {
            issues.push("gui-offscreen", &path, Some(order));
        }
        if let Some(text) = &text
            && on_screen
            && !text.text.is_empty()
            && !text.fits
        {
            issues.push("text-does-not-fit", &path, Some(order));
        }
        objects.push(GuiObject {
            order,
            path,
            class,
            root: state.dom.full_name(&engine.reflection, object.root),
            rect: object.rect,
            matrix,
            corners,
            screen_rect,
            rotation,
            clip: object.clip,
            clipped_rect,
            visible_rect,
            on_screen,
            culled: object.culled,
            z_index,
            background_color,
            background_transparency,
            text,
        });
        ids.push(object.id);
    }
    let eligible: Vec<usize> = (0..objects.len()).filter(|&index| objects[index].on_screen && !objects[index].culled).collect();
    let mut overlaps = Vec::new();
    let mut overlap_count = 0usize;
    for (position, &below) in eligible.iter().enumerate() {
        let Some(below_rect) = objects[below].visible_rect else { continue };
        for &above in &eligible[position + 1..] {
            if state.dom.is_descendant_of(ids[above], ids[below]) || state.dom.is_descendant_of(ids[below], ids[above]) {
                continue;
            }
            let Some(above_rect) = objects[above].visible_rect else { continue };
            let rect = intersect(below_rect, above_rect);
            if positive(rect) && finite(&rect) {
                overlap_count += 1;
                if overlaps.len() < MAX_OVERLAPS {
                    overlaps.push(Overlap {
                        below: objects[below].path.clone(),
                        above: objects[above].path.clone(),
                        below_order: objects[below].order,
                        above_order: objects[above].order,
                        rect,
                        area: rect[2] * rect[3],
                    });
                }
            }
        }
    }
    let gui = GuiReport {
        count: objects.len(),
        draw_order: objects,
        overlaps,
        overlap_count,
        overlaps_truncated: overlap_count > MAX_OVERLAPS,
    };

    // Camera and Workspace parts
    let camera_id = camera::current(engine);
    let projector = camera_id.map(|id| camera::Projector::new(engine, id));
    let camera_report = camera_id.zip(projector).map(|(id, projector)| {
        let info = projector.info();
        CameraReport {
            path: state.dom.full_name(&engine.reflection, id),
            position: info.position,
            right: info.right,
            up: info.up,
            look: info.look,
            field_of_view: info.field_of_view_degrees,
            viewport: info.viewport,
            near_plane: info.near_plane,
        }
    });
    let mut parts: Vec<PartReport> = Vec::new();
    if let Some(names) = PartNames::resolve(engine) {
        let workspace = engine.world().workspace;
        let mut stack: Vec<InstanceId> = state.dom.children_of(workspace).iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let Some(instance) = state.dom.get(id) else { continue };
            for &child in instance.children.iter().rev() {
                stack.push(child);
            }
            if !engine.reflection.class(instance.class).is_a(names.base_part) {
                continue;
            }
            let transform = frame::affine_of(state.dom.raw_get(id, names.cframe));
            let size = match state.dom.raw_get(id, names.size) {
                Some(Value::Vector3(size)) => [f64::from(size.x), f64::from(size.y), f64::from(size.z)],
                _ => [0.0; 3],
            };
            let shape = shape_name(world::query::solid(&state, engine, id).shape);
            let transparency = names
                .transparency
                .and_then(|name| state.dom.raw_get(id, name))
                .and_then(Value::as_number)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let local_transparency = names
                .local_transparency_modifier
                .and_then(|name| state.dom.raw_get(id, name))
                .and_then(Value::as_number)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let transparency = (1.0 - (1.0 - transparency) * (1.0 - local_transparency)).clamp(0.0, 1.0);
            let color = names
                .color
                .and_then(|name| state.dom.raw_get(id, name))
                .and_then(Value::as_color3)
                .map_or([0.639, 0.635, 0.647], |color| [f64::from(color.r), f64::from(color.g), f64::from(color.b)]);
            let anchored = names.anchored.and_then(|name| state.dom.raw_get(id, name)).and_then(Value::as_bool).unwrap_or(false);
            let projection = projector.clone().map(|projector| project_part(&projector, transform, size));
            parts.push(PartReport {
                path: state.dom.full_name(&engine.reflection, id),
                class: engine.reflection.class(instance.class).name.to_string(),
                shape: shape.into(),
                size,
                position: transform.translation.to_array(),
                color,
                transparency,
                anchored,
                projection,
            });
        }
    }
    let mut nearest_first: Vec<(usize, f64)> = parts
        .iter()
        .enumerate()
        .filter_map(|(index, part)| {
            part.projection
                .as_ref()
                .filter(|projection| projection.depth > 0.0)
                .map(|projection| (index, projection.depth))
        })
        .collect();
    nearest_first.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let nearest_first: Vec<usize> = nearest_first.into_iter().map(|(index, _)| index).collect();
    let parts = PartsReport { count: parts.len(), items: parts, nearest_first };

    let issues_truncated = issues.total > issues.list.len();
    Report {
        schema: SCHEMA,
        run_context: run_context.into(),
        mode: engine.options.mode.clone(),
        time: state.sched.now,
        screen,
        camera: camera_report,
        gui,
        parts,
        issues: issues.list,
        issues_truncated,
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    crate::files::write_atomic(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Write the report of `engine` to `json_path` and/or the approximate debug SVG to `svg_path`, returning the summary fields
/// (`json`, `svg`, counts) for the run's summary.
pub fn write(engine: &Engine, json_path: Option<&Path>, svg_path: Option<&Path>) -> Result<Json, String> {
    let report = report(engine);
    let mut summary = Map::new();
    if let Some(path) = json_path {
        let out = absolute(path);
        let bytes = serde_json::to_vec(&report).map_err(|error| format!("inspect: {error}"))?;
        write_file(&out, &bytes)?;
        summary.insert("json".into(), json!(out.to_string_lossy().into_owned()));
    }
    if let Some(path) = svg_path {
        let out = absolute(path);
        write_file(&out, svg(&report).as_bytes())?;
        summary.insert("svg".into(), json!(out.to_string_lossy().into_owned()));
    }
    summary.insert("guiObjects".into(), json!(report.gui.count));
    summary.insert("parts".into(), json!(report.parts.count));
    summary.insert("overlaps".into(), json!(report.gui.overlap_count));
    summary.insert("issues".into(), json!(report.issues.len()));
    summary.insert("issuesTruncated".into(), json!(report.issues_truncated));
    Ok(Json::Object(summary))
}

/// A Workspace BasePart's footprint on the XZ ground plane for the top-down plan.
struct Footprint {
    path: String,
    class: String,
    shape: String,
    color: [f64; 3],
    transparency: f64,
    height: f64,
    order: usize,
    hull: Vec<[f64; 2]>,
}

fn convex_hull(mut points: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    points.retain(|point| point[0].is_finite() && point[1].is_finite());
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    points.dedup_by(|a, b| a[0] == b[0] && a[1] == b[1]);
    if points.len() <= 2 {
        return points;
    }
    let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut lower: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for &point in &points {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], point) <= 0.0 {
            lower.pop();
        }
        lower.push(point);
    }
    let mut upper: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for &point in points.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], point) <= 0.0 {
            upper.pop();
        }
        upper.push(point);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn footprints(engine: &Engine) -> Vec<Footprint> {
    let state = engine.state.borrow();
    let Some(names) = PartNames::resolve(engine) else { return Vec::new() };
    let workspace = engine.world().workspace;
    let mut stack: Vec<InstanceId> = state.dom.children_of(workspace).iter().rev().copied().collect();
    let mut found = Vec::new();
    let mut order = 0usize;
    while let Some(id) = stack.pop() {
        let Some(instance) = state.dom.get(id) else { continue };
        for &child in instance.children.iter().rev() {
            stack.push(child);
        }
        if !engine.reflection.class(instance.class).is_a(names.base_part) {
            continue;
        }
        let transform = frame::affine_of(state.dom.raw_get(id, names.cframe));
        let size = match state.dom.raw_get(id, names.size) {
            Some(Value::Vector3(size)) => [f64::from(size.x), f64::from(size.y), f64::from(size.z)],
            _ => [0.0; 3],
        };
        if size.iter().any(|value| !value.is_finite() || *value <= 0.0) {
            continue;
        }
        let half = Vec3::new((size[0] * 0.5) as f32, (size[1] * 0.5) as f32, (size[2] * 0.5) as f32);
        let mut corners = Vec::with_capacity(8);
        for index in 0..8u32 {
            let local = Vec3::new(
                if index & 1 != 0 { half.x } else { -half.x },
                if index & 2 != 0 { half.y } else { -half.y },
                if index & 4 != 0 { half.z } else { -half.z },
            );
            let world = transform.transform_point3(local);
            corners.push([f64::from(world.x), f64::from(world.z)]);
        }
        let hull = convex_hull(corners);
        if hull.len() < 3 {
            continue;
        }
        let transparency = names
            .transparency
            .and_then(|name| state.dom.raw_get(id, name))
            .and_then(Value::as_number)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let local_transparency = names
            .local_transparency_modifier
            .and_then(|name| state.dom.raw_get(id, name))
            .and_then(Value::as_number)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let transparency = (1.0 - (1.0 - transparency) * (1.0 - local_transparency)).clamp(0.0, 1.0);
        let color = names
            .color
            .and_then(|name| state.dom.raw_get(id, name))
            .and_then(Value::as_color3)
            .map_or([0.639, 0.635, 0.647], |color| [f64::from(color.r), f64::from(color.g), f64::from(color.b)]);
        let shape = shape_name(world::query::solid(&state, engine, id).shape).to_string();
        found.push(Footprint {
            path: state.dom.full_name(&engine.reflection, id),
            class: engine.reflection.class(instance.class).name.to_string(),
            shape,
            color,
            transparency,
            height: f64::from(transform.translation.y),
            order,
            hull,
        });
        order += 1;
    }
    // (higher parts occlude lower ones from above; equal heights keep tree order)
    found.sort_by(|a, b| a.height.total_cmp(&b.height).then_with(|| a.order.cmp(&b.order)));
    found
}

/// An approximate geometry-only top-down (+Y) plan of Workspace BaseParts as coloured
/// XZ footprints, deterministic from the engine's state. Never a Roblox render.
pub fn scene_svg(engine: &Engine) -> (String, Json) {
    let parts = footprints(engine);
    let mut min_x = f64::INFINITY;
    let mut min_z = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    for part in &parts {
        for [x, z] in &part.hull {
            min_x = min_x.min(*x);
            min_z = min_z.min(*z);
            max_x = max_x.max(*x);
            max_z = max_z.max(*z);
        }
    }
    let has_parts = !parts.is_empty() && min_x.is_finite() && min_z.is_finite() && max_x.is_finite() && max_z.is_finite();
    let (min_x, min_z, max_x, max_z) = if has_parts { (min_x, min_z, max_x, max_z) } else { (0.0, 0.0, 0.0, 0.0) };
    let (span_x, span_z) = ((max_x - min_x).max(0.0), (max_z - min_z).max(0.0));
    let scale = 960.0 / span_x.max(span_z).max(20.0);
    let margin = 32.0;
    let top_margin = 48.0;
    let map_w = (span_x * scale).max(1.0);
    let map_h = (span_z * scale).max(1.0);
    let width = (map_w + 2.0 * margin).max(360.0);
    let height = (map_h + top_margin + margin).max(360.0);
    let left = (width - map_w) * 0.5;
    let top = top_margin + (height - top_margin - margin - map_h) * 0.5;
    let map_point = |x: f64, z: f64| -> [f64; 2] { [left + (x - min_x) * scale, top + (z - min_z) * scale] };

    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}" data-approximate="true" data-view="top-down-xz">"#,
        fmt_num(width),
        fmt_num(height),
        fmt_num(width),
        fmt_num(height)
    );
    out.push_str("<title>r-engine scene approximate top-down XZ plan</title>\n");
    out.push_str("<desc>APPROXIMATE geometry-only top-down +Y orthographic plan of Workspace BasePart bounding-box footprints on the XZ plane. Coloured polygons with outlines, not a Roblox render; no textures, materials, meshes, terrain, lighting, shadows or exact 3D occlusion. +X is right, +Z is down. For real images use r-engine record and r-object.</desc>\n");
    let _ = writeln!(out, r##"<rect x="0" y="0" width="{}" height="{}" fill="#f1f4f7"/>"##, fmt_num(width), fmt_num(height));
    let _ = writeln!(
        out,
        r##"<text x="16" y="22" font-family="sans-serif" font-size="14" font-weight="bold" fill="#b00020">APPROXIMATE top-down XZ plan - geometry only, not a Roblox render</text>"##
    );
    let _ = writeln!(
        out,
        r##"<text x="16" y="39" font-family="sans-serif" font-size="11" fill="#4a5560">+X right, +Z down | x {}..{} z {}..{} | {} parts</text>"##,
        fmt_num(min_x),
        fmt_num(max_x),
        fmt_num(min_z),
        fmt_num(max_z),
        parts.len()
    );
    if !has_parts {
        let _ = writeln!(
            out,
            r##"<text x="{}" y="{}" font-family="sans-serif" font-size="14" fill="#4a5560" text-anchor="middle">No BaseParts in Workspace</text>"##,
            fmt_num(width * 0.5),
            fmt_num(height * 0.5)
        );
    }
    for part in &parts {
        let points: Vec<String> = part.hull.iter().map(|&[x, z]| {
            let [px, py] = map_point(x, z);
            format!("{},{}", fmt_num(px), fmt_num(py))
        }).collect();
        let _ = writeln!(
            out,
            r##"<g><title>{} ({} {}) y={}</title>"##,
            xml(&part.path),
            xml(&part.class),
            xml(&part.shape),
            fmt_num(part.height)
        );
        let _ = writeln!(
            out,
            r##"<polygon points="{}" fill="{}" fill-opacity="{}" stroke="#20242b" stroke-opacity="0.8" stroke-width="1"/>"##,
            points.join(" "),
            rgb_hex(part.color),
            fmt_num((1.0 - part.transparency).clamp(0.0, 1.0))
        );
        out.push_str("</g>\n");
    }
    out.push_str("</svg>\n");
    let bounds = has_parts.then_some(json!([min_x, min_z, max_x, max_z]));
    let summary = json!({
        "parts": parts.len(),
        "bounds": bounds,
        "approximate": true,
    });
    (out, summary)
}

/// Write [`scene_svg`] to `path` atomically, returning the summary fields (`svg`, `parts`,
/// `bounds`, `approximate`) for the run's summary.
pub fn write_scene_svg(engine: &Engine, path: &Path) -> Result<Json, String> {
    let (svg, mut summary) = scene_svg(engine);
    let out = absolute(path);
    write_file(&out, svg.as_bytes())?;
    summary["svg"] = json!(out.to_string_lossy().into_owned());
    Ok(summary)
}

fn fmt_num(value: f64) -> String {
    if !value.is_finite() {
        return "0".into();
    }
    let value = if value.abs() < 0.005 { 0.0 } else { value };
    let mut text = format!("{value:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text.is_empty() || text == "-" {
        return "0".into();
    }
    text
}

fn rgb_hex([r, g, b]: [f64; 3]) -> String {
    let byte = |value: f64| -> u8 {
        if value.is_finite() {
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
}

fn xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// An approximate, geometry-only SVG debug preview of `report`: part boxes as wireframes (far to near), GUI objects as
/// coloured polygons clipped to their ancestor clip, plain system-font text, and a visible notice that it is not a render.
pub fn svg(report: &Report) -> String {
    let width = report.screen.width;
    let height = report.screen.height;
    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}" data-approximate="true">"#,
        fmt_num(width),
        fmt_num(height),
        fmt_num(width),
        fmt_num(height)
    );
    out.push_str("<title>r-engine inspect approximate geometry debug preview</title>\n");
    out.push_str("<desc>APPROXIMATE geometry-only debug preview from r-engine inspect JSON. Parts are bounding-box wireframes, GUI objects are coloured rectangles/polygons with plain system-font text and axis-aligned clips. No textures, materials, lighting, shadows, meshes, terrain, particles, rounded corners, images or exact 3D occlusion. Not a Roblox render; for real images use r-engine record and r-object.</desc>\n");
    out.push_str("<defs>\n");
    for object in report.gui.draw_order.iter().filter(|object| object.on_screen && !object.culled) {
        if let Some(clip) = object.clip
            && clip[2] > 0.0
            && clip[3] > 0.0
            && finite(&clip)
        {
            let _ = writeln!(
                out,
                r##"<clipPath id="clip-{}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath>"##,
                object.order,
                fmt_num(clip[0]),
                fmt_num(clip[1]),
                fmt_num(clip[2]),
                fmt_num(clip[3])
            );
        }
    }
    out.push_str("</defs>\n");
    let _ = writeln!(
        out,
        r##"<rect x="0" y="0" width="{}" height="{}" fill="#eceff3"/>"##,
        fmt_num(width),
        fmt_num(height)
    );
    let _ = writeln!(
        out,
        r##"<text x="10" y="20" font-family="sans-serif" font-size="14" font-weight="bold" fill="#b00020">APPROXIMATE geometry debug preview - boxes and rectangles, not a Roblox render</text>"##
    );
    // Parts far to near (nearest_first is near to far)
    for &index in report.parts.nearest_first.iter().rev() {
        let Some(part) = report.parts.items.get(index) else { continue };
        let Some(projection) = &part.projection else { continue };
        if !projection.on_screen || projection.projected_corners.len() != 8 {
            continue;
        }
        let color = rgb_hex(part.color);
        let opacity = (1.0 - part.transparency).clamp(0.15, 1.0);
        let _ = writeln!(
            out,
            r##"<g stroke="{}" stroke-opacity="{}" stroke-width="1" fill="none"><title>{}</title>"##,
            color,
            fmt_num(opacity),
            xml(&part.path)
        );
        for (a, b) in EDGES {
            let (Some(p), Some(q)) = (projection.projected_corners[a], projection.projected_corners[b]) else { continue };
            if p.iter().chain(q.iter()).any(|value| !value.is_finite() || value.abs() > 100_000.0) {
                continue;
            }
            let _ = writeln!(
                out,
                r#"<line x1="{}" y1="{}" x2="{}" y2="{}"/>"#,
                fmt_num(p[0]),
                fmt_num(p[1]),
                fmt_num(q[0]),
                fmt_num(q[1])
            );
        }
        out.push_str("</g>\n");
    }
    // GUI bottom to top
    for object in report.gui.draw_order.iter().filter(|object| object.on_screen && !object.culled) {
        let points: Vec<String> = object.corners.iter().map(|p| format!("{},{}", fmt_num(p[0]), fmt_num(p[1]))).collect();
        let clip_attr = match object.clip {
            Some(clip) if clip[2] > 0.0 && clip[3] > 0.0 && finite(&clip) => format!(r#" clip-path="url(#clip-{})""#, object.order),
            _ => String::new(),
        };
        let _ = writeln!(out, r##"<g{}><title>{}</title>"##, clip_attr, xml(&object.path));
        let fill = if object.background_transparency < 0.999 { rgb_hex(object.background_color) } else { "none".into() };
        let fill_opacity = (1.0 - object.background_transparency).clamp(0.0, 1.0);
        let _ = writeln!(
            out,
            r##"<polygon points="{}" fill="{}" fill-opacity="{}" stroke="#232830" stroke-opacity="0.55" stroke-width="1"/>"##,
            points.join(" "),
            fill,
            fmt_num(fill_opacity)
        );
        if let Some(text) = &object.text
            && !text.text.is_empty()
        {
            let center_x = object.screen_rect[0] + object.screen_rect[2] * 0.5;
            let center_y = object.screen_rect[1] + object.screen_rect[3] * 0.5;
            let _ = writeln!(
                out,
                r##"<text x="{}" y="{}" font-family="sans-serif" font-size="{}" text-anchor="middle" dominant-baseline="middle" fill="{}" fill-opacity="{}">{}</text>"##,
                fmt_num(center_x),
                fmt_num(center_y),
                fmt_num(text.font_size.max(1.0)),
                rgb_hex(text.color),
                fmt_num((1.0 - text.transparency).clamp(0.0, 1.0)),
                xml(&text.text)
            );
        }
        out.push_str("</g>\n");
    }
    out.push_str("</svg>\n");
    out
}
