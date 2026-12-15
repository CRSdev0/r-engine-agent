//! Terrain voxels (R_ENGINE_TERRAIN_VOXELS): the Workspace's Terrain as a sparse grid of 4-stud cells, each a material and an
//! occupancy, written by `FillBlock`, `FillBall`, `FillWedge`, `FillRegion`, `WriteVoxels` and an explosion's crater, read by
//! `ReadVoxels` and counted by `CountCells`. Nothing collides with it yet: the cells are data only.
//!
//! Every rule below was fitted to Studio 0.749's cells, read back one by one with ReadVoxels (tools/physics/scenarios/terrain/
//! voxels-fillblock, -fillball, -crater, -fillwedge and -edges): in float32 arithmetic, the fills and the crater give 52,626 of
//! the 52,632 cells those dumps hold exactly.
//!
//! - **A cell** holds a material and an occupancy byte `b` (0 to 255). ReadVoxels reads `(b + 1) / 256`, and a cell with `b`
//!   0 is empty: Air at 0 (measured: every occupancy Studio returned is k/256 with k = 0 or 2 to 256).
//! - **A fill's occupancy** at a cell is a float `v` of the cell's centre, stored as `round(v · 255)` (0.25 reads 65/256, 0.5
//!   reads 129/256); WriteVoxels stores `floor(v · 255)` (0.5 reads 0.5, 0.333 reads 85/256).
//!   - FillBlock: in the block's own axes, the least of the three overlaps of the cell's span `[p − 2, p + 2]` with the block's
//!     `[−h, h]`, over 4 (rotated blocks included: yaw45, tilted).
//!   - FillBall: `(r − d) / 4 + 0.5`, d the distance from the ball's centre to the cell's.
//!   - FillWedge: the overlap along the wedge's X, and up its Y a staircase: the cell filled from its bottom up to the slope's
//!     height at the cell's low Z (`((p.z − 2) · h.y / h.z − (p.y − 2)) / 4`), for a cell whose centre lies within 2 studs of
//!     the wedge's Y and Z extents; past that, nothing. The wedge's full face is at +Z, its slope falls toward −Z.
//!   - FillRegion: whole cells.
//! - **A fill meets what a cell holds:** the same material keeps the larger byte; Water never replaces another material; any
//!   other material replaces the cell when its byte is at least the cell's, else leaves it. Air leaves `min(b, 255 − air)`.
//! - **A crater** (an Explosion with ExplosionType Craters and BlastPressure above 0: world/physics/events.rs) is FillBall(Air)
//!   at the explosion with radius BlastRadius, which leaves Water cells as they were (r 1 to 20, off-grid centres, rock beside
//!   water, a crater half in air).
//! - **Materials:** a material that is no terrain material (Plastic) fills Grass.
//! - **Regions** (ReadVoxels, WriteVoxels, FillRegion): the cells from `floor(min / 4)` to `floor(max / 4)`, the last one
//!   excluded, so an unaligned region is read and written (a Region3 from +1 to +9 reads two cells, its first the cell at 0).
//!
//! Not matched: six cells of a wedge rolled by π (voxels-fillwedge upside-down), where the slope or an edge lands on a rounding
//! tie that Studio's float order breaks the other way; and CountCells after voxels-edges' writes, where Studio counts 282 and
//! the cells read back hold 261 non-empty ones (r-engine counts those).
use std::rc::Rc;
use std::sync::OnceLock;

use glam::{Affine3A, IVec3, Vec3};
use mlua::prelude::*;
use rustc_hash::FxHashMap;

use super::{camera, cframe_arg, vector_arg};
use crate::{
    Engine,
    reflection::EnumItemId,
    lua::{Args, Flow, none, raise, values},
    services::MethodFn,
};

/// R_ENGINE_TERRAIN_VOXELS=0: Terrain holds no voxels, as before: its Fill*, ReadVoxels and WriteVoxels are not emulated, CountCells
/// returns 0 and an explosion's crater cuts nothing.
pub fn voxels_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_TERRAIN_VOXELS, &ON, |value| value != Some("0"))
}

/// A cell's side, in studs
const CELL: f32 = 4.0;

/// The terrain materials, by the index a cell stores (0, Air, is an empty cell's)
pub(super) const MATERIALS: [&str; 23] = [
    "Air", "Water", "Grass", "Slate", "Concrete", "Brick", "Sand", "WoodPlanks", "Rock", "Glacier", "Snow", "Sandstone", "Mud",
    "Basalt", "Ground", "CrackedLava", "Asphalt", "Cobblestone", "Ice", "LeafyGrass", "Salt", "Limestone", "Pavement",
];
const AIR: u8 = 0;
const WATER: u8 = 1;
const GRASS: u8 = 2;

/// The most cells ReadVoxels and WriteVoxels take (measured: a region of 162³ cells, just past 2²², raises "Region is too large")
const MOST_READ: i64 = 1 << 22;

/// The most cells a fill walks: past it a fill raises "Region is too large" (not measured: a guard against filling the
/// memory; 2²⁶ cells is a 4096 × 256 × 4096-stud block)
const MOST_FILLED: i64 = 1 << 26;

/// One cell: a material (an index of [`MATERIALS`]) and its occupancy byte (0: empty, and Air)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    pub material: u8,
    pub occupancy: u8,
}

impl Cell {
    const EMPTY: Cell = Cell { material: AIR, occupancy: 0 };

    /// The occupancy ReadVoxels returns: `(b + 1) / 256`, 0 for an empty cell
    pub fn read(self) -> f64 {
        if self.occupancy == 0 { 0.0 } else { (f64::from(self.occupancy) + 1.0) / 256.0 }
    }
}

/// Cells along a chunk's side
const CHUNK: i32 = 16;
const CHUNK_CELLS: usize = (CHUNK * CHUNK * CHUNK) as usize;

struct Chunk {
    cells: Box<[Cell; CHUNK_CELLS]>,
    /// Its non-empty cells
    filled: u32,
}

/// The Terrain's cells, in chunks of 16³ made when a cell in one is first filled
#[derive(Default)]
pub struct Voxels {
    chunks: FxHashMap<IVec3, Chunk>,
    /// Non-empty cells in all chunks
    filled: u64,
}

fn split(cell: IVec3) -> (IVec3, usize) {
    let chunk = IVec3::new(cell.x.div_euclid(CHUNK), cell.y.div_euclid(CHUNK), cell.z.div_euclid(CHUNK));
    let at = cell - chunk * CHUNK;
    (chunk, ((at.x * CHUNK + at.y) * CHUNK + at.z) as usize)
}

impl Voxels {
    pub fn get(&self, cell: IVec3) -> Cell {
        let (chunk, at) = split(cell);
        self.chunks.get(&chunk).map_or(Cell::EMPTY, |chunk| chunk.cells[at])
    }

    pub fn set(&mut self, cell: IVec3, value: Cell) {
        let value = if value.occupancy == 0 { Cell::EMPTY } else { value };
        let (key, at) = split(cell);
        let chunk = match self.chunks.get_mut(&key) {
            Some(chunk) => chunk,
            None if value == Cell::EMPTY => return,
            None => self.chunks.entry(key).or_insert_with(|| Chunk { cells: Box::new([Cell::EMPTY; CHUNK_CELLS]), filled: 0 }),
        };
        let was = chunk.cells[at].occupancy != 0;
        let is = value.occupancy != 0;
        chunk.cells[at] = value;
        if was != is {
            if is {
                chunk.filled += 1;
                self.filled += 1;
            } else {
                chunk.filled -= 1;
                self.filled -= 1;
            }
        }
        if chunk.filled == 0 {
            self.chunks.remove(&key);
        }
    }

    /// CountCells: the non-empty cells
    pub fn count(&self) -> u64 {
        self.filled
    }

    /// Fills every cell from `lo` to `hi` (both included) with `fill` at the occupancy `occupancy` gives the cell's centre.
    /// Air and a crater only empty cells, so they walk the chunks that hold some within the range, and no other cell.
    fn fill(&mut self, lo: IVec3, hi: IVec3, fill: Fill, occupancy: impl Fn(Vec3) -> f32) {
        if matches!(fill, Fill::Air | Fill::Crater) {
            let (first, last) = (split(lo).0, split(hi).0);
            let mut held: Vec<IVec3> =
                self.chunks.keys().copied().filter(|key| key.cmpge(first).all() && key.cmple(last).all()).collect();
            held.sort_unstable_by_key(|key| (key.x, key.y, key.z));
            for key in held {
                let from = (key * CHUNK).max(lo);
                let to = (key * CHUNK + IVec3::splat(CHUNK - 1)).min(hi);
                self.fill_cells_of(from, to, fill, &occupancy);
            }
            return;
        }
        self.fill_cells_of(lo, hi, fill, &occupancy);
    }

    fn fill_cells_of(&mut self, lo: IVec3, hi: IVec3, fill: Fill, occupancy: &impl Fn(Vec3) -> f32) {
        for x in lo.x..=hi.x {
            for y in lo.y..=hi.y {
                for z in lo.z..=hi.z {
                    let cell = IVec3::new(x, y, z);
                    let byte = fill_byte(occupancy(centre(cell)));
                    if byte == 0 {
                        continue;
                    }
                    let old = self.get(cell);
                    let new = merge(old, fill, byte);
                    if new != old {
                        self.set(cell, new);
                    }
                }
            }
        }
    }

    pub fn fill_block(&mut self, frame: &Affine3A, size: Vec3, material: u8) {
        let (lo, hi) = oriented_cells(frame, size * 0.5);
        let axes = axes(frame);
        let position = Vec3::from(frame.translation);
        self.fill(lo, hi, Fill::of(material), |c| block_occupancy(local(c, position, &axes), size));
    }

    pub fn fill_ball(&mut self, centre: Vec3, radius: f32, material: u8) {
        self.ball(centre, radius, Fill::of(material));
    }

    fn ball(&mut self, centre: Vec3, radius: f32, fill: Fill) {
        let (lo, hi) = cells_between(centre - Vec3::splat(radius), centre + Vec3::splat(radius));
        self.fill(lo, hi, fill, |c| ball_occupancy(c, centre, radius));
    }

    pub fn fill_wedge(&mut self, frame: &Affine3A, size: Vec3, material: u8) {
        let (lo, hi) = oriented_cells(frame, size * 0.5);
        let axes = axes(frame);
        let position = Vec3::from(frame.translation);
        self.fill(lo, hi, Fill::of(material), |c| wedge_occupancy(local(c, position, &axes), size));
    }

    /// An explosion's crater: FillBall(Air) that leaves Water
    pub fn crater(&mut self, centre: Vec3, radius: f32) {
        self.ball(centre, radius, Fill::Crater);
    }

    /// FillRegion: whole cells
    fn fill_cells(&mut self, lo: IVec3, count: IVec3, material: u8) {
        if count.cmple(IVec3::ZERO).any() {
            return;
        }
        self.fill(lo, lo + count - IVec3::ONE, Fill::of(material), |_| 1.0);
    }
}

/// What a fill writes: a material, Air (which cuts), or a crater (Air that leaves Water)
#[derive(Clone, Copy)]
enum Fill {
    Material(u8),
    Air,
    Crater,
}

impl Fill {
    fn of(material: u8) -> Fill {
        if material == AIR { Fill::Air } else { Fill::Material(material) }
    }
}

/// A fill of `byte` meeting the cell `old` (the module's notes)
fn merge(old: Cell, fill: Fill, byte: u8) -> Cell {
    match fill {
        Fill::Crater if old.material == WATER => old,
        Fill::Air | Fill::Crater => Cell { material: old.material, occupancy: old.occupancy.min(255 - byte) },
        Fill::Material(material) => {
            if old.occupancy == 0 {
                Cell { material, occupancy: byte }
            } else if old.material == material {
                Cell { material, occupancy: old.occupancy.max(byte) }
            } else if material == WATER || byte < old.occupancy {
                old
            } else {
                Cell { material, occupancy: byte }
            }
        }
    }
}

/// A fill's occupancy as a cell stores it: `round(v · 255)`, 0 to 255
fn fill_byte(value: f32) -> u8 {
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= 1.0 {
        255
    } else {
        (value * 255.0 + 0.5).floor() as u8
    }
}

/// WriteVoxels' occupancy as a cell stores it: `floor(v · 255)`, 0 to 255
fn written_byte(value: f32) -> u8 {
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= 1.0 {
        255
    } else {
        (value * 255.0).floor() as u8
    }
}

fn centre(cell: IVec3) -> Vec3 {
    cell.as_vec3() * CELL + Vec3::splat(CELL / 2.0)
}

/// The frame's axes (its right, up and back vectors)
fn axes(frame: &Affine3A) -> [Vec3; 3] {
    [Vec3::from(frame.matrix3.x_axis), Vec3::from(frame.matrix3.y_axis), Vec3::from(frame.matrix3.z_axis)]
}

/// A point in the frame's own axes, as Studio's float32 arithmetic gives it: each axis's dot product with the offset from the
/// frame's position, summed from x to z (another order breaks the rounding ties of voxels-fillwedge's rolled wedge otherwise)
fn local(point: Vec3, position: Vec3, axes: &[Vec3; 3]) -> [f32; 3] {
    let d = point - position;
    axes.map(|a| a.x * d.x + a.y * d.y + a.z * d.z)
}

/// The share of a cell's span `[p − 2, p + 2]` inside `[−h, h]`
fn overlap(p: f32, half: f32) -> f32 {
    let inside = (p + 2.0).min(half) - (p - 2.0).max(-half);
    if inside <= 0.0 {
        0.0
    } else if inside >= CELL {
        1.0
    } else {
        inside / CELL
    }
}

fn block_occupancy(p: [f32; 3], size: Vec3) -> f32 {
    let half = size * 0.5;
    overlap(p[0], half.x).min(overlap(p[1], half.y)).min(overlap(p[2], half.z))
}

fn ball_occupancy(cell: Vec3, centre: Vec3, radius: f32) -> f32 {
    let d = cell - centre;
    let distance = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    (radius - distance) / CELL + 0.5
}

fn wedge_occupancy(p: [f32; 3], size: Vec3) -> f32 {
    let half = size * 0.5;
    // (a NaN coordinate is outside)
    let near = p[1].abs() < half.y + 2.0 && p[2].abs() < half.z + 2.0;
    if !near {
        return 0.0;
    }
    let top = (p[2] - 2.0) * half.y / half.z;
    let slope = (top - (p[1] - 2.0)) / CELL;
    overlap(p[0], half.x).min(slope.clamp(0.0, 1.0))
}

/// The cells a box of half-size `half` in `frame` reaches: its world bounds, out to whole cells
fn oriented_cells(frame: &Affine3A, half: Vec3) -> (IVec3, IVec3) {
    let m = frame.matrix3;
    let reach = Vec3::from(m.x_axis).abs() * half.x + Vec3::from(m.y_axis).abs() * half.y + Vec3::from(m.z_axis).abs() * half.z;
    let position = Vec3::from(frame.translation);
    cells_between(position - reach, position + reach)
}

/// The cells a world box from `low` to `high` meets (indices saturate at i32's ends)
fn cells_between(low: Vec3, high: Vec3) -> (IVec3, IVec3) {
    let past = (high / CELL).ceil().as_ivec3();
    ((low / CELL).floor().as_ivec3(), IVec3::new(past.x.saturating_sub(1), past.y.saturating_sub(1), past.z.saturating_sub(1)))
}

/// A region's first cell and its cell counts (the module's notes), None past `most` cells (a flat region counts each axis
/// as at least one, since its planes are still made)
fn region_cells(min: Vec3, max: Vec3, most: i64) -> Option<(IVec3, IVec3)> {
    let lo = (min / CELL).floor().as_ivec3();
    let hi = (max / CELL).floor().as_ivec3();
    let count = [span(lo.x, hi.x), span(lo.y, hi.y), span(lo.z, hi.z)];
    if count[0].max(1).saturating_mul(count[1].max(1)).saturating_mul(count[2].max(1)) > most {
        return None;
    }
    let count = count.map(|c| c.min(i64::from(i32::MAX)) as i32);
    Some((lo, IVec3::new(count[0], count[1], count[2])))
}

/// Cells from `lo` to `hi`, `hi` excluded, none when `hi` is not past `lo` (cell indices saturate at i32's ends)
fn span(lo: i32, hi: i32) -> i64 {
    (i64::from(hi) - i64::from(lo)).max(0)
}

fn cell_total(count: IVec3) -> i64 {
    i64::from(count.x) * i64::from(count.y) * i64::from(count.z)
}

/// The Terrain materials' enum items, both ways
struct Materials {
    items: Vec<EnumItemId>,
    index: FxHashMap<EnumItemId, u8>,
}

impl Materials {
    fn of(engine: &Engine) -> Option<Materials> {
        let mut items = Vec::with_capacity(MATERIALS.len());
        let mut index = FxHashMap::default();
        for (at, name) in MATERIALS.iter().enumerate() {
            let item = engine.reflection.enum_item("Material", name)?;
            items.push(item);
            index.insert(item, at as u8);
        }
        Some(Materials { items, index })
    }

    /// A material's cell index: a material that is no terrain material fills Grass (measured: Plastic)
    fn cell(&self, item: EnumItemId) -> u8 {
        self.index.get(&item).copied().unwrap_or(GRASS)
    }
}

fn store(engine: &Engine) -> std::cell::RefMut<'_, Voxels> {
    std::cell::RefMut::map(engine.state.borrow_mut(), |state| &mut state.terrain)
}

/// An explosion's crater in the Terrain's cells (world/mod.rs excavate_explosion_crater)
pub fn crater(engine: &Engine, centre: Vec3, radius: f32) {
    if !voxels_on() || !centre.is_finite() || !radius.is_finite() {
        return;
    }
    store(engine).crater(centre, radius);
}

/// A typed argument the way reflection casts it: nil "Argument N missing or nil", else "Unable to cast <value> to <type>"
fn typed<T>(engine: &Engine, args: &Args, at: usize, kind: &str, read: impl Fn(&LuaValue) -> Option<T>) -> Result<T, Flow> {
    let value = args.get(at);
    if value.is_nil() {
        return raise(format!("Argument {at} missing or nil"));
    }
    match read(value) {
        Some(found) => Ok(found),
        None => raise(format!("Unable to cast {} to {kind}", camera::cast_name(engine, value))),
    }
}

fn region_of(value: &LuaValue) -> Option<(Vec3, Vec3)> {
    let LuaValue::UserData(ud) = value else { return None };
    let region = ud.borrow::<lune_roblox::datatypes::types::Region3>().ok()?;
    let region = rbx_dom_weak::types::Region3::from(*region);
    Some((Vec3::new(region.min.x, region.min.y, region.min.z), Vec3::new(region.max.x, region.max.y, region.max.z)))
}

/// ReadVoxels' and WriteVoxels' region and resolution, read from the first to the last: a region that is no Region3 and a
/// resolution that is no number are missing ("Argument 2 missing or nil" for "4", measured), a resolution but 4 raises
/// "Resolution has to be 4" (2, 8, 0 and 4.5 measured)
fn voxel_region(args: &Args) -> Result<(IVec3, IVec3), Flow> {
    let Some((min, max)) = region_of(args.get(1)) else { return raise("Argument 1 missing or nil") };
    let resolution = match args.get(2) {
        LuaValue::Number(number) => *number,
        LuaValue::Integer(number) => *number as f64,
        _ => return raise("Argument 2 missing or nil"),
    };
    if resolution != 4.0 {
        return raise("Resolution has to be 4");
    }
    match region_cells(min, max, MOST_READ) {
        Some(cells) => Ok(cells),
        None => raise("Region is too large"),
    }
}

/// The extents of a fill: none past 0 raises "Extents cannot be empty" (measured: a zero or negative size, radius 0 or −4)
fn extents(size: Vec3) -> Result<(), Flow> {
    if !(size.cmpgt(Vec3::ZERO).all()) {
        return raise("Extents cannot be empty");
    }
    Ok(())
}

/// The cells from `lo` to `hi`, both included, no more than [`MOST_FILLED`]
fn fill_guard(lo: IVec3, hi: IVec3) -> Result<(), Flow> {
    let count = [span(lo.x, hi.x) + 1, span(lo.y, hi.y) + 1, span(lo.z, hi.z) + 1];
    if count[0].saturating_mul(count[1]).saturating_mul(count[2]) > MOST_FILLED {
        return raise("Region is too large");
    }
    Ok(())
}

/// An array argument of WriteVoxels at one level: a table of `length` entries, else "Bad argument <name> to 'WriteVoxels'
/// (<shape> expected)" (measured: a 2×2×2 materials table for a 3×2×2 region, "(3x2x2 array expected)"; an occupancy row one
/// short, "Bad argument occupancy[2][2] to 'WriteVoxels' (2-element array expected)")
fn array_of(value: &LuaValue, length: i32, name: &str, shape: &str) -> Result<LuaTable, Flow> {
    match value {
        LuaValue::Table(table) if table.raw_len() == length as usize => Ok(table.clone()),
        _ => raise(format!("Bad argument {name} to 'WriteVoxels' ({shape} expected)")),
    }
}

/// Each `[x][y][z]` entry of a WriteVoxels array, its shape checked level by level
fn entries(value: &LuaValue, name: &str, count: IVec3, mut each: impl FnMut(IVec3, LuaValue) -> Result<(), Flow>) -> Result<(), Flow> {
    let top = array_of(value, count.x, name, &format!("{}x{}x{} array", count.x, count.y, count.z))?;
    for x in 1..=count.x {
        let plane = array_of(&top.raw_get(x)?, count.y, &format!("{name}[{x}]"), &format!("{}x{} array", count.y, count.z))?;
        for y in 1..=count.y {
            let line = array_of(&plane.raw_get(y)?, count.z, &format!("{name}[{x}][{y}]"), &format!("{}-element array", count.z))?;
            for z in 1..=count.z {
                each(IVec3::new(x - 1, y - 1, z - 1), line.raw_get(z)?)?;
            }
        }
    }
    Ok(())
}

fn index(at: IVec3, count: IVec3) -> usize {
    ((at.x * count.y + at.y) * count.z + at.z) as usize
}

fn read_voxels(lua: &Lua, engine: &Engine, materials: &Materials, args: &Args) -> Result<LuaMultiValue, Flow> {
    let (lo, count) = voxel_region(args)?;
    let items = materials.items.iter().map(|&item| crate::lua::enum_item_value(lua, engine, item)).collect::<LuaResult<Vec<_>>>()?;
    let size = LuaValue::Vector(mlua::Vector::new(count.x as f32, count.y as f32, count.z as f32));
    let material_table = lua.create_table()?;
    let occupancy_table = lua.create_table()?;
    let voxels = &engine.state.borrow().terrain;
    for x in 0..count.x {
        let material_plane = lua.create_table()?;
        let occupancy_plane = lua.create_table()?;
        for y in 0..count.y {
            let material_line = lua.create_table()?;
            let occupancy_line = lua.create_table()?;
            for z in 0..count.z {
                let cell = voxels.get(lo + IVec3::new(x, y, z));
                material_line.raw_set(z + 1, items[usize::from(cell.material)].clone())?;
                occupancy_line.raw_set(z + 1, cell.read())?;
            }
            material_plane.raw_set(y + 1, material_line)?;
            occupancy_plane.raw_set(y + 1, occupancy_line)?;
        }
        material_table.raw_set(x + 1, material_plane)?;
        occupancy_table.raw_set(x + 1, occupancy_plane)?;
    }
    material_table.raw_set("Size", size.clone())?;
    occupancy_table.raw_set("Size", size)?;
    Ok(values([LuaValue::Table(material_table), LuaValue::Table(occupancy_table)]))
}

/// WriteVoxels: each cell set to its entry, Air or an occupancy that stores 0 leaving it empty; the arrays are checked whole
/// before any cell is written
fn write_voxels(engine: &Engine, materials: &Materials, args: &Args) -> Result<LuaMultiValue, Flow> {
    let (lo, count) = voxel_region(args)?;
    let total = cell_total(count) as usize;
    let mut cells = vec![Cell::EMPTY; total];
    entries(args.get(3), "materials", count, |at, value| {
        let item = match &value {
            LuaValue::UserData(ud) => ud.borrow::<crate::lua::types::LEnumItem>().ok().map(|item| item.0),
            _ => None,
        };
        match item {
            Some(item) if engine.reflection.enum_item_type_name(item) == "Material" => {
                cells[index(at, count)].material = materials.cell(item);
                Ok(())
            }
            // (not measured: an entry that is no Material)
            _ => raise("Bad argument materials to 'WriteVoxels' (Material expected)"),
        }
    })?;
    entries(args.get(4), "occupancy", count, |at, value| {
        let number = match value {
            LuaValue::Number(number) => number,
            LuaValue::Integer(number) => number as f64,
            // (not measured: an entry that is no number)
            _ => return raise("Bad argument occupancy to 'WriteVoxels' (number expected)"),
        };
        cells[index(at, count)].occupancy = written_byte(number as f32);
        Ok(())
    })?;
    let mut voxels = store(engine);
    for x in 0..count.x {
        for y in 0..count.y {
            for z in 0..count.z {
                let at = IVec3::new(x, y, z);
                let cell = cells[index(at, count)];
                voxels.set(lo + at, if cell.material == AIR { Cell::EMPTY } else { cell });
            }
        }
    }
    Ok(none())
}

pub fn install(engine: &Rc<Engine>) {
    if !voxels_on() {
        return;
    }
    let (Some(terrain), Some(materials)) = (engine.reflection.class_id("Terrain"), Materials::of(engine)) else { return };
    let materials = Rc::new(materials);
    let material = {
        let materials = materials.clone();
        move |lua: &Lua, engine: &Engine, args: &Args, at: usize| -> Result<u8, Flow> {
            Ok(materials.cell(crate::services::tween::enum_arg(lua, engine, args, at, "Material")?))
        }
    };
    let cframe = |engine: &Engine, args: &Args, at| typed(engine, args, at, "CoordinateFrame", cframe_arg);
    let vector = |engine: &Engine, args: &Args, at| typed(engine, args, at, "Vector3", vector_arg);
    let members: Vec<(&str, MethodFn)> = vec![
        ("CountCells", Rc::new(|_, engine, _, _| Ok(values([LuaValue::Number(engine.state.borrow().terrain.count() as f64)])))),
        ("FillBlock", {
            let material = material.clone();
            Rc::new(move |lua, engine, _, args| {
                let material = material(lua, engine, args, 3)?;
                let size = vector(engine, args, 2)?;
                let frame = cframe(engine, args, 1)?;
                extents(size)?;
                let (lo, hi) = oriented_cells(&frame, size * 0.5);
                fill_guard(lo, hi)?;
                store(engine).fill_block(&frame, size, material);
                Ok(none())
            })
        }),
        ("FillBall", {
            let material = material.clone();
            Rc::new(move |lua, engine, _, args| {
                let material = material(lua, engine, args, 3)?;
                let radius = camera::float_argument(lua, engine, args, 2)?;
                let centre = vector(engine, args, 1)?;
                extents(Vec3::splat(radius))?;
                let (lo, hi) = cells_between(centre - Vec3::splat(radius), centre + Vec3::splat(radius));
                fill_guard(lo, hi)?;
                store(engine).fill_ball(centre, radius, material);
                Ok(none())
            })
        }),
        ("FillWedge", {
            let material = material.clone();
            Rc::new(move |lua, engine, _, args| {
                let material = material(lua, engine, args, 3)?;
                let size = vector(engine, args, 2)?;
                let frame = cframe(engine, args, 1)?;
                extents(size)?;
                let (lo, hi) = oriented_cells(&frame, size * 0.5);
                fill_guard(lo, hi)?;
                store(engine).fill_wedge(&frame, size, material);
                Ok(none())
            })
        }),
        ("FillRegion", {
            let material = material.clone();
            Rc::new(move |lua, engine, _, args| {
                let material = material(lua, engine, args, 3)?;
                let resolution = camera::float_argument(lua, engine, args, 2)?;
                let (min, max) = typed(engine, args, 1, "Region3", region_of)?;
                // (not measured for FillRegion: ReadVoxels' and WriteVoxels' rule)
                if resolution != 4.0 {
                    return raise("Resolution has to be 4");
                }
                let Some((lo, count)) = region_cells(min, max, MOST_FILLED) else { return raise("Region is too large") };
                store(engine).fill_cells(lo, count, material);
                Ok(none())
            })
        }),
        ("ReadVoxels", {
            let materials = materials.clone();
            Rc::new(move |lua, engine, _, args| read_voxels(lua, engine, &materials, args))
        }),
        ("WriteVoxels", {
            let materials = materials.clone();
            Rc::new(move |_, engine, _, args| write_voxels(engine, &materials, args))
        }),
    ];
    let mut behaviors = engine.behaviors.borrow_mut();
    for (member, function) in members {
        if let Some(name) = engine.reflection.name_id(member) {
            behaviors.add_method(terrain, name, function);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(voxels: &Voxels, lo: IVec3, hi: IVec3) -> f64 {
        let mut total = 0.0;
        for x in lo.x..=hi.x {
            for y in lo.y..=hi.y {
                for z in lo.z..=hi.z {
                    total += voxels.get(IVec3::new(x, y, z)).read();
                }
            }
        }
        total
    }

    fn at(x: i32, y: i32, z: i32) -> IVec3 {
        IVec3::new(x, y, z)
    }

    const ROCK: u8 = 8;

    /// voxels-fillblock: an aligned 24-stud block fills 216 whole cells; one moved by (1, 0.5, 2) fills partial cells to the least
    /// of its three overlaps (0.75 and 0.5 read 0.75 and 129/256), and a 2-stud block on a corner fills 8 cells at 65/256.
    #[test]
    fn fill_block_takes_the_least_overlap() {
        let mut voxels = Voxels::default();
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(128.0, 128.0, 0.0)), Vec3::splat(24.0), ROCK);
        assert_eq!(voxels.count(), 216);
        assert_eq!(sum(&voxels, at(28, 28, -4), at(36, 36, 4)), 216.0);
        let mut voxels = Voxels::default();
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(257.0, 128.5, 2.0)), Vec3::splat(24.0), ROCK);
        // x 244..248 holds 245..248 (0.75), y 116..120 holds 116.5..120 (0.875), z full: 0.75
        assert_eq!(voxels.get(at(61, 29, -2)).read(), 0.75);
        // z -12..-8 holds -10..-8 (0.5): 129/256
        assert_eq!(voxels.get(at(61, 29, -3)).read(), 0.50390625);
        let mut voxels = Voxels::default();
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(640.0, 128.0, 0.0)), Vec3::splat(2.0), ROCK);
        assert_eq!(voxels.count(), 8);
        assert_eq!(voxels.get(at(159, 31, -1)).read(), 0.25390625);
    }

    /// voxels-fillblock yaw45: a 16-stud cube turned 45° fills the cells 12 studs (L1) from its axis at 98/256, the cells within
    /// 8 whole.
    #[test]
    fn fill_block_turns_with_its_frame() {
        let mut voxels = Voxels::default();
        let frame = Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_4), Vec3::new(1152.0, 128.0, 0.0));
        voxels.fill_block(&frame, Vec3::splat(16.0), ROCK);
        assert_eq!(voxels.get(at(286, 30, -1)).read(), 1.0);
        assert_eq!(voxels.get(at(285, 30, 0)).read(), 98.0 / 256.0);
        assert_eq!(voxels.get(at(285, 30, 1)).read(), 0.0);
    }

    /// events/explosion-terrain's crater: a radius-8 ball of Air at the centre of a 24-stud rock cube leaves 180.15625 of 216.
    #[test]
    fn crater_cuts_a_ball_of_air() {
        let mut voxels = Voxels::default();
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(64.0, 64.0, 64.0)), Vec3::splat(24.0), ROCK);
        voxels.crater(Vec3::new(64.0, 64.0, 64.0), 8.0);
        assert_eq!(sum(&voxels, at(13, 13, 13), at(18, 18, 18)), 180.15625);
        let mut cut = Voxels::default();
        cut.fill_block(&Affine3A::from_translation(Vec3::new(64.0, 64.0, 64.0)), Vec3::splat(24.0), ROCK);
        cut.fill_ball(Vec3::new(64.0, 64.0, 64.0), 8.0, AIR);
        assert_eq!(sum(&cut, at(13, 13, 13), at(18, 18, 18)), 180.15625);
    }

    /// voxels-crater r8-water and r8-rock-water: a crater leaves Water and cuts the rock beside it.
    #[test]
    fn crater_leaves_water() {
        let mut voxels = Voxels::default();
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(64.0, 64.0, 52.0)), Vec3::new(48.0, 48.0, 24.0), ROCK);
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(64.0, 64.0, 76.0)), Vec3::new(48.0, 48.0, 24.0), WATER);
        voxels.crater(Vec3::new(64.0, 64.0, 64.0), 8.0);
        assert_eq!(voxels.get(at(16, 16, 16)), Cell { material: WATER, occupancy: 255 });
        assert_eq!(voxels.get(at(16, 16, 15)), Cell::EMPTY);
    }

    /// voxels-fillball fill-r4-corner: a radius-4 ball on a cell corner fills its 8 cells at (4 − √12)/4 + 0.5, 163/256.
    #[test]
    fn fill_ball_falls_off_with_distance() {
        let mut voxels = Voxels::default();
        voxels.fill_ball(Vec3::new(128.0, 128.0, 0.0), 4.0, ROCK);
        assert_eq!(voxels.count(), 8);
        assert_eq!(voxels.get(at(31, 31, -1)).read(), 0.63671875);
    }

    /// voxels-fillblock's overlapping fills: Water never replaces rock; rock replaces Water from an equal byte up and leaves a
    /// fuller Water cell; Air leaves min(b, 255 − air).
    #[test]
    fn fills_meet_what_cells_hold() {
        let rock = |b| Cell { material: ROCK, occupancy: b };
        let water = |b| Cell { material: WATER, occupancy: b };
        assert_eq!(merge(rock(64), Fill::Material(WATER), 255), rock(64));
        assert_eq!(merge(water(191), Fill::Material(ROCK), 191), rock(191));
        assert_eq!(merge(water(191), Fill::Material(ROCK), 128), water(191));
        assert_eq!(merge(rock(64), Fill::Material(ROCK), 128), rock(128));
        assert_eq!(merge(rock(255), Fill::Air, 128), rock(127));
        assert_eq!(merge(water(255), Fill::Crater, 255), water(255));
        assert_eq!(merge(rock(255), Fill::Crater, 255).occupancy, 0);
    }

    /// voxels-fillwedge plain: a 12 × 8 × 16 wedge on a cell corner fills, in a whole-x column, (y −2, z −2) at 129/256, (y −2, z 2
    /// and 6) whole, (y 2, z 6) at 129/256 and nothing at z −6; plain-offset's cell past its tall face is whole.
    #[test]
    fn fill_wedge_fills_a_staircase() {
        let mut voxels = Voxels::default();
        voxels.fill_wedge(&Affine3A::from_translation(Vec3::new(128.0, 128.0, 0.0)), Vec3::new(12.0, 8.0, 16.0), ROCK);
        let read = |y, z| voxels.get(at(31, y, z)).read();
        assert_eq!([read(31, -1), read(31, 0), read(31, 1), read(32, 1), read(31, -2), read(32, 0)], [0.50390625, 1.0, 1.0, 0.50390625, 0.0, 0.0]);
        let mut voxels = Voxels::default();
        voxels.fill_wedge(&Affine3A::from_translation(Vec3::new(257.0, 128.5, 2.0)), Vec3::new(12.0, 8.0, 16.0), ROCK);
        assert_eq!(voxels.get(at(63, 31, 2)).read(), 1.0);
        assert_eq!(voxels.get(at(63, 32, 2)).occupancy, 223);
    }

    /// voxels-edges write-odd: WriteVoxels stores floor(v · 255): 0.5 reads 0.5, 0.333 reads 85/256.
    #[test]
    fn written_occupancy_floors() {
        assert_eq!(written_byte(0.5), 127);
        assert_eq!(written_byte(0.333), 84);
        assert_eq!(written_byte(1.5), 255);
        assert_eq!(written_byte(-0.5), 0);
        assert_eq!(fill_byte(0.5), 128);
        assert_eq!(Cell { material: ROCK, occupancy: 127 }.read(), 0.5);
    }

    /// voxels-edges, through the methods: ReadVoxels' arrays and Size for aligned, unaligned, empty and flat regions, its errors,
    /// WriteVoxels read back cell by cell and its shape errors, the fills' errors, Plastic filling Grass, FillRegion's whole cells
    /// and CountCells.
    #[test]
    fn voxel_methods_answer_as_studio_does() {
        let (lua, engine) = super::super::tests::start();
        super::super::tests::run(
            &lua,
            &engine,
            r##"
            local T = workspace.Terrain
            local function Fails(Message, F)
                local Ok, E = pcall(F)
                if Ok or tostring(E) ~= Message then
                    error(`{Message}: {E}`, 2)
                end
            end
            local V = Vector3.new
            local R, W, G, I, A = Enum.Material.Rock, Enum.Material.Water, Enum.Material.Grass, Enum.Material.Ice, Enum.Material.Air
            local c = V(64, 128, 0)
            local box = Region3.new(c - Vector3.one * 8, c + Vector3.one * 8)
            local M, O = T:ReadVoxels(box, 4)
            assert(#M == 4 and #M[1] == 4 and #M[1][1] == 4 and M.Size == V(4, 4, 4) and O.Size == V(4, 4, 4))
            assert(M[1][1][1] == A and O[1][1][1] == 0)
            assert(T:ReadVoxels(Region3.new(c + Vector3.one, c + Vector3.one * 9), 4).Size == V(2, 2, 2))
            local Z = T:ReadVoxels(Region3.new(c, c), 4)
            assert(#Z == 0 and Z.Size == Vector3.zero)
            local F = T:ReadVoxels(Region3.new(c, c + V(16, 0, 16)), 4)
            assert(#F == 4 and #F[1] == 0 and F.Size == V(4, 0, 4))
            Fails("Resolution has to be 4", function() T:ReadVoxels(box, 2) end)
            Fails("Resolution has to be 4", function() T:ReadVoxels(box, 4.5) end)
            Fails("Argument 2 missing or nil", function() T:ReadVoxels(box, "4") end)
            Fails("Argument 1 missing or nil", function() (T.ReadVoxels :: any)(T, nil, 4) end)
            Fails("Region is too large", function() T:ReadVoxels(Region3.new(Vector3.zero, Vector3.one * 648), 4) end)
            local w = V(128, 128, 0)
            local region = Region3.new(w, w + Vector3.one * 8)
            T:WriteVoxels(region, 4, { { { R, W }, { G, A } }, { { R, R }, { I, R } } }, { { { 1, 0.5 }, { 0.25, 1 } }, { { 0, 1 }, { 1, 0.333 } } })
            local m, o = T:ReadVoxels(region, 4)
            local Out = {}
            for x = 1, 2 do for y = 1, 2 do for z = 1, 2 do
                table.insert(Out, m[x][y][z].Name .. string.format("%.9g", o[x][y][z]))
            end end end
            assert(table.concat(Out, ",") == "Rock1,Water0.5,Grass0.25,Air0,Air0,Rock1,Ice1,Rock0.33203125", table.concat(Out, ","))
            local Rocks = { { { R, R }, { R, R } }, { { R, R }, { R, R } } }
            Fails("Bad argument materials to 'WriteVoxels' (3x2x2 array expected)", function()
                T:WriteVoxels(Region3.new(w, w + V(12, 8, 8)), 4, Rocks, {})
            end)
            Fails("Bad argument occupancy[2][2] to 'WriteVoxels' (2-element array expected)", function()
                T:WriteVoxels(region, 4, Rocks, { { { 1, 1 }, { 1, 1 } }, { { 1, 1 }, { 1 } } })
            end)
            Fails("Resolution has to be 4", function() T:WriteVoxels(region, 2, Rocks, Rocks) end)
            Fails("Extents cannot be empty", function() T:FillBlock(CFrame.new(c), Vector3.zero, R) end)
            Fails("Extents cannot be empty", function() T:FillBlock(CFrame.new(c), V(-8, 8, 8), R) end)
            Fails("Extents cannot be empty", function() T:FillBall(c, 0, R) end)
            Fails("Extents cannot be empty", function() T:FillWedge(CFrame.new(c), V(0, 8, 8), R) end)
            Fails("Argument 3 missing or nil", function() (T.FillBlock :: any)(T, CFrame.new(c), Vector3.one * 8) end)
            T:FillBlock(CFrame.new(256, 128, 0), Vector3.one * 8, Enum.Material.Plastic)
            assert(T:ReadVoxels(Region3.new(V(252, 124, -4), V(256, 128, 0)), 4)[1][1][1] == G)
            T:FillRegion(Region3.new(V(321, 128, 0), V(329, 132, 8)), 4, R)
            local Cells = 0
            local fr = select(2, T:ReadVoxels(Region3.new(V(320, 128, 0), V(328, 132, 8)), 4))
            for x = 1, 2 do for z = 1, 2 do Cells += fr[x][1][z] end end
            assert(Cells == 4, Cells)
            assert(T:CountCells() == 18, T:CountCells())
            "##,
        );
    }

    /// A crater walks only the chunks that hold cells, so a huge one on empty or small terrain is quick; a fill out past i32's
    /// cells neither panics nor fills.
    #[test]
    fn far_and_huge_fills_stay_bounded() {
        let mut voxels = Voxels::default();
        voxels.crater(Vec3::ZERO, 1.0e6);
        voxels.crater(Vec3::new(-1.0e10, 0.0, 0.0), 8.0);
        voxels.fill_ball(Vec3::new(-1.0e10, 0.0, 0.0), 4.0, ROCK);
        assert_eq!(voxels.count(), 0);
        voxels.fill_block(&Affine3A::from_translation(Vec3::new(2.0, 2.0, 2.0)), Vec3::splat(4.0), ROCK);
        assert_eq!(voxels.count(), 1);
        voxels.crater(Vec3::new(2.0, 2.0, 2.0), 1.0e6);
        assert_eq!((voxels.count(), voxels.chunks.len()), (0, 0));
    }

    /// A chunk is made by its first filled cell and dropped with its last; cells in negative chunks keep their places.
    #[test]
    fn chunks_come_and_go() {
        let mut voxels = Voxels::default();
        voxels.set(at(-1, -17, 5), Cell { material: ROCK, occupancy: 9 });
        assert_eq!(voxels.get(at(-1, -17, 5)).occupancy, 9);
        assert_eq!(voxels.get(at(15, -1, 5)), Cell::EMPTY);
        assert_eq!(voxels.chunks.len(), 1);
        voxels.set(at(-1, -17, 5), Cell { material: ROCK, occupancy: 0 });
        assert_eq!((voxels.chunks.len(), voxels.count()), (0, 0));
    }
}
