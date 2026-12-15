//! ControllerManager with a GroundController, AirController, ClimbController or SwimController, as Next Generation solver
//! rows on its RootPart.
//! Studio 0.749 with the Next Generation solver, measured by CONTROLLER-O (`spec/controllers.md` in the physics notes):
//! a GroundController is one constraint of 3 linear rows (stand along the floor normal, 2 move rows in its plane) and
//! 3 angular rows (turn about the up axis, 2 balance rows); an AirController has 2 move rows and up to 4 angular rows. A
//! ClimbController holds the root at a TrussPart its ClimbSensor sees; a SwimController (no water yet) takes the 3D command.
//! Rows are emitted on Next Generation worlds only. Kill switch: `R_ENGINE_CONTROLLERS=0`.
use std::{cell::RefCell, rc::Rc, sync::Arc};
use glam::Vec3;
use rustc_hash::FxHashMap;
use crate::{ClassId, Engine, InstanceId, NameId, Reflection, State, Value};
use crate::world::{convex, frame, query, world_root_of};
use super::body::Collider;
use super::collide::{Pose, Shape};
use super::contact::Material;
use super::rows::{self, BodyId, Connection, Jacobian, Row, Step};

/// PenaltyScaling of every controller row, each its own block, in both stages. c09turn's first unsaturated turn frame: a
/// yaw row of k = 999·I reproduces Studio's 28 dual iterations to 1.5e-6 and its −7.998162 rad/s; 1000 is 5 times
/// further off. The stand's pose lift is the same 999/1000 (c02high: 0.041625 a 1/240 s tick).
const CONTROLLER_PENALTY: f32 = 999.0;

/// The ground search's footprint reaches 0.95 of the root's half-extents: a 2-wide root at x = 3.4 sees a step whose face
/// starts at x = 4 (n17stand), one at x = 2.99 does not (n18standnear), and walking roots first see it between 0.95 and
/// 0.995 of a half-width away (n10, n15slow).
const FOOTPRINT: f32 = 0.95;

/// While the root's centre is off a box face its footprint still meets, HitNormal leans away from the face's edge by
/// this rise over the footprint's reach across the edge: tan 0.2/0.95 for a 2-wide root (n05step: (−4, 19)/√377), 0.2/1.9
/// for a 4-wide one (n12wide), whatever the step's height, the root's depth, GroundOffset, speed or approach (n10–n16).
/// Only 2-stud-tall roots were measured.
const EDGE_RISE: f32 = 0.2;

/// Ahead of the root, along its look vector (−Z), the footprint reaches this much further than 0.95 of the half-depth: a
/// root facing up a 40° slope hits 1.425·hz ahead for depths 0.5 to 2 and any width (batch 12, fz*), while its corners
/// stay at 0.95 (l04slope15turn at 42° of yaw) and a root facing down the slope reaches 0.95·hz behind (fzback).
const AHEAD: f32 = 1.5;

/// Each footprint ray is a ball this wide: on a slope the hit lies this far along the floor's normal from the sample's
/// column, 0.01·sin θ uphill (batch 10: 0.00086 at 5° to 0.00766 at 50°, for centre and edge hits alike).
const SKIN: f32 = 0.01;

/// The lowest normal load the ground walk's planar bound counts, cos 30°: batch 13's walks up z-slopes accelerate at
/// μ²·g·cosθ − g·sinθ to 30° (199.86 at 15°) and at μ²·g·cos30° − g·sinθ from 35° to 50° (98.59 at 40°, load 0.86596 to
/// 0.86602), uphill, downhill, at Friction 1 and at gravity 100, wherever the sensor's hit lies.
const MIN_LOAD: f32 = 0.866_025_4;

/// The floor normal's least height in the walk disc's coefficient, load/n.y (`Switches::disc`): slopes are measured to
/// 50° (n.y 0.643), and a wall-like sense must not blow the coefficient up.
const DISC_MIN_NORMAL_Y: f32 = 0.5;

/// A SwimController without water drives each world axis toward the command with at most this force (batch 8, r02heavy:
/// a mass-28 root gains 5.952 stud/s a frame on x and y at once) and, with no command, brakes each planar axis with at most
/// `SWIM_BRAKE_FORCE` (r01, r02, t01 diagonal: 5.952 a frame on x and z each at mass 2.8, 0.595 at mass 28), the vertical
/// left free (r05up keeps rising at 16). Neither the AirController's MoveMaxForce nor AccelerationTime changes them.
const SWIM_DRIVE_FORCE: f32 = 10_000.0;
const SWIM_BRAKE_FORCE: f32 = 1_000.0;

/// How far below the root's centre the ClimbSensor's level ray runs, for a root `height` studs tall: h/1.05 − 0.3. Batch 6
/// reads HitFrame 0.65238, 1.60476 and 3.50952 below the centre for roots 1, 2 and 4 tall; width, depth, GroundOffset,
/// the distance to the truss, SearchDistance, UpDirection and FacingDirection change nothing. climb-truss-over-top lets go
/// of a truss whose top is 1.6048 below the centre. A root pitched 20° reads 1.2408 (j13), which fits neither its own up
/// axis (r-engine's choice) nor world up.
fn ladder_drop(height: f32) -> f32 { height / 1.05 - 0.3 }

/// Where along a box face's edge Studio's GroundSensor puts its hit when the root's centre is past that edge and the
/// footprint lies square to it, as an offset from the centre's column along `up × outward` (outward: from the face to the
/// centre). CONTROLLER-O's probes (probe-controller-o/edge-hit, edge-map, edge-fit: 114 HitFrames at Studio 0.749, roots
/// 1 to 6 wide and 0.5 to 3 deep, steps 1 to 100 long, moved along the edge, either side, edges along x and z) fit it to
/// 1e-6: the hit is the witness of a GJK closest-point query of the footprint (`fp` across the edge, `fa` along it, 0.95
/// of the half-extents) against the box, at any height. The query ends on the triangle of three footprint corners
/// (+fp, −fa), (−fp, −fa), (−fp, +fa) against the edge's ends (`lo`, `hi`: the face along the offset's axis, from the
/// centre), with the centre `d` past the edge less `SKIN` along the leaning HitNormal (`np`: its part across the edge);
/// the result stays between the footprint's diagonals through the centre, ±(fa/fp)·d, and is 0 past the reach.
/// Not measured: a footprint turned against the edge (Studio's GJK then follows the turn), a corner, a face end within
/// a stud of the footprint (a step moved 9 along a 20-long edge took the other diagonal).
fn edge_along(fp: f32, fa: f32, d: f32, np: f32, lo: f32, hi: f32) -> f32 {
    let (fp, fa) = (f64::from(fp), f64::from(fa));
    let (low, high) = (-f64::from(hi), -f64::from(lo));
    let past = f64::from(d) - f64::from(SKIN) * f64::from(np);
    if past.is_nan() || past >= fp || fp <= 0.0 { return 0.0; }
    let p = [[fp + past, -fa - low], [-fp + past, -fa - high], [-fp + past, fa - low]];
    let (m00, m01, m10, m11) = (p[0][0] - p[2][0], p[1][0] - p[2][0], p[0][1] - p[2][1], p[1][1] - p[2][1]);
    let det = m00 * m11 - m01 * m10;
    if det.abs() < 1e-12 { return 0.0; }
    let w2 = (-m00 * p[2][1] + m10 * p[2][0]) / det;
    let witness = (1.0 - w2) * low + w2 * high;
    let bound = fa / fp * past.max(0.0);
    (-witness.clamp(-bound, bound)) as f32
}

/// How far the footprint reaches back over a box face across its edge (`outward`: from the face to the centre): the
/// corners' reach (`right`, `back`: the footprint's half-axes), then the reach Studio's HitNormal leans by, the larger of
/// that and the sample `ahead`·back behind the centre (the look vector is −back), which reaches further when the root
/// faces the face (probe-controller-o/edge-fit: a 2×2×1 root turned 2° to 270° on a step's edge, every HitNormal to 1e-7;
/// the sample ahead is the nearest from 76° to 104°, where tan θ > 4).
fn edge_reach(right: Vec3, back: Vec3, outward: Vec3, ahead: f32) -> (f32, f32) {
    let corners = right.dot(outward).abs() + back.dot(outward).abs();
    (corners, corners.max(back.dot(outward) * ahead))
}

/// Runtime switches, read once. Each candidate rule can be scored on and off with one exe.
#[derive(Clone, Copy)]
struct Switches {
    on: bool,
    /// Activation threshold above the stand target: 0.0025·GroundOffset (0), or a constant 0.005 stud (1).
    threshold: u8,
    /// The 0.95 footprint and the step-edge HitNormal (`R_ENGINE_CONTROLLER_EDGE=0` turns both off).
    edge: bool,
    /// The ClimbSensor's ray below the centre (`R_ENGINE_CONTROLLER_LADDER=0` casts from the centre).
    ladder: bool,
    /// The stand's pose lift counts as a correction for the root's step rate (`R_ENGINE_CONTROLLER_RATE=0` turns it off).
    rate: bool,
    /// A floor velocity written at creation is not yet seen by a root born off the world step's grid
    /// (`R_ENGINE_CONTROLLER_CONVEYOR=0` sees it).
    conveyor: bool,
    /// The slope rules: the centre's hit unless the footprint rises more than 0.2 above it, the longer reach ahead, the
    /// hit's 0.01 skin, the stand target along the hit's leg and the walk's normal load (`R_ENGINE_CONTROLLER_SLOPE=0` turns
    /// them off).
    slope: bool,
    /// A GroundController's walk is a friction disc around its stand row (`Row::disc`): the planar rows' combined force is
    /// at most the stand row's times the steady walk coefficient, and there is no walk without a stand row
    /// (`R_ENGINE_CONTROLLER_DISC=0` bounds each planar row by the steady force whenever a floor is sensed).
    disc: bool,
    /// A new stand row (after a frame without one, or along another normal) acts only in the position stage while the root
    /// separates from the floor (`R_ENGINE_CONTROLLER_FRESH_STAND=0` solves its velocity too).
    fresh: bool,
    /// A box face's edge hit lies along the edge where Studio's sensor puts it ([`edge_along`]; `R_ENGINE_CONTROLLER_EDGE_ALONG=0`
    /// keeps the centre's column).
    along: bool,
    /// A box face's edge HitNormal leans by the footprint's sample ahead when it reaches further back over the face than the
    /// corners ([`edge_reach`]; `R_ENGINE_CONTROLLER_LEAN_AHEAD=0` keeps the corners' reach).
    lean_ahead: bool,
    /// The AccelerationTime/DecelerationTime ramp steps by BaseMoveSpeed·MoveSpeedFactor/time times one float32 ulp under
    /// the cadence dt: Studio's ground-walk-accel and c07walkacc move vx by k·0.533333302 = k·32·0.0166666657 for f5-f17 at
    /// 60 Hz, other rates unmeasured (`R_ENGINE_CONTROLLER_RAMP_DT=0` steps by the cadence dt).
    ramp_dt: bool,
    /// Every row but a GroundController's linear ones (its stand row and walk) carries the joint compliance
    /// (`R_ENGINE_CONTROLLER_COMPLIANT=0` keeps them all rigid).
    compliant: bool,
}

impl Switches {
    fn read() -> Self {
        use crate::env_track::{Key, var};
        let flag = |key: Key| var(key).and_then(|v| v.trim().parse::<u8>().ok());
        Self { on: flag(Key::R_ENGINE_CONTROLLERS) != Some(0), threshold: flag(Key::R_ENGINE_CONTROLLER_THRESHOLD).unwrap_or(0),
            edge: flag(Key::R_ENGINE_CONTROLLER_EDGE) != Some(0), rate: flag(Key::R_ENGINE_CONTROLLER_RATE) != Some(0),
            ladder: flag(Key::R_ENGINE_CONTROLLER_LADDER) != Some(0), conveyor: flag(Key::R_ENGINE_CONTROLLER_CONVEYOR) != Some(0),
            slope: flag(Key::R_ENGINE_CONTROLLER_SLOPE) != Some(0),
            disc: flag(Key::R_ENGINE_CONTROLLER_DISC) != Some(0),
            fresh: flag(Key::R_ENGINE_CONTROLLER_FRESH_STAND) != Some(0),
            along: flag(Key::R_ENGINE_CONTROLLER_EDGE_ALONG) != Some(0),
            lean_ahead: flag(Key::R_ENGINE_CONTROLLER_LEAN_AHEAD) != Some(0),
            ramp_dt: flag(Key::R_ENGINE_CONTROLLER_RAMP_DT) != Some(0),
            compliant: flag(Key::R_ENGINE_CONTROLLER_COMPLIANT) != Some(0),
        }
    }
}

struct Names {
    root_part: NameId, active_controller: NameId, ground_sensor: NameId, base_move_speed: NameId, base_turn_speed: NameId,
    moving_direction: NameId, facing_direction: NameId, up_direction: NameId, ground_offset: NameId, friction: NameId,
    friction_weight: NameId, move_speed_factor: NameId, turn_speed_factor: NameId, balance_max_torque: NameId,
    balance_rigidity: NameId, acceleration_time: NameId, deceleration_time: NameId, maintain_linear: NameId,
    maintain_angular: NameId, move_max_force: NameId, turn_max_torque: NameId, search_distance: NameId, size: NameId,
    anchored: NameId, gravity: NameId, sensed_part: NameId, hit_frame: NameId, hit_normal: NameId, sensed_material: NameId,
    material: NameId, climb_sensor: NameId, air: Option<crate::reflection::EnumItemId>,
}

impl Names {
    fn new(r: &Reflection) -> Option<Self> {
        let n = |s: &str| r.name_id(s);
        Some(Self { root_part: n("RootPart")?, active_controller: n("ActiveController")?, ground_sensor: n("GroundSensor")?,
            base_move_speed: n("BaseMoveSpeed")?, base_turn_speed: n("BaseTurnSpeed")?, moving_direction: n("MovingDirection")?,
            facing_direction: n("FacingDirection")?, up_direction: n("UpDirection")?, ground_offset: n("GroundOffset")?,
            friction: n("Friction")?, friction_weight: n("FrictionWeight")?, move_speed_factor: n("MoveSpeedFactor")?,
            turn_speed_factor: n("TurnSpeedFactor")?, balance_max_torque: n("BalanceMaxTorque")?, balance_rigidity: n("BalanceRigidityEnabled")?,
            acceleration_time: n("AccelerationTime")?, deceleration_time: n("DecelerationTime")?,
            maintain_linear: n("MaintainLinearMomentum")?, maintain_angular: n("MaintainAngularMomentum")?, move_max_force: n("MoveMaxForce")?,
            turn_max_torque: n("TurnMaxTorque")?, search_distance: n("SearchDistance")?, size: n("Size")?, anchored: n("Anchored")?,
            gravity: n("Gravity")?, sensed_part: n("SensedPart")?, hit_frame: n("HitFrame")?, hit_normal: n("HitNormal")?,
            sensed_material: n("SensedMaterial")?, material: n("Material")?, climb_sensor: n("ClimbSensor")?, air: r.enum_item("Material", "Air") })
    }
}

struct Classes { manager: ClassId, ground: ClassId, air: ClassId, climb: ClassId, swim: ClassId, truss: Option<ClassId>, base: ClassId, sensor: ClassId, world: ClassId }

/// The floor a GroundController senses at the start of a frame.
#[derive(Clone, Copy)]
struct Floor {
    part: InstanceId,
    body: BodyId,
    point: Vec3,
    normal: Vec3,
    material: Material,
    velocity: Vec3,
    /// The unit vector from the hit to the root's centre when the floor was sensed. The stand target reads it, so it holds
    /// for the whole frame: recomputed at each fine step, a lift along a tilted normal turns the leg and chases its own
    /// target (0.00088 above the rest at 10°; batches 10–12 fit the leg of the sensing pose).
    leg: Vec3,
}

impl Floor {
    /// The floor `sense` met from a root centred at `centre`.
    fn new(step: &Step<'_>, centre: Vec3, (part, body, point, normal, material): (InstanceId, BodyId, Vec3, Vec3, Material)) -> Self {
        Self { part, body, point, normal, material, velocity: Controllers::floor_velocity(step, body, point),
            leg: (centre - point).try_normalize().unwrap_or(normal) }
    }
}

/// An anchored floor's velocity as the controller took it.
#[derive(Clone, Copy)]
struct Conveyor {
    part: InstanceId,
    taken: Vec3,
    /// The velocity read at the last sense: a change is a new write, which the controller takes.
    seen: Vec3,
}

#[derive(Default)]
struct Memory {
    /// Scheduler frame of the last sense.
    sensed: Option<u64>,
    floor: Option<Floor>,
    /// Planar command of the AccelerationTime/DecelerationTime ramp, relative to the floor.
    ramp: Option<Vec3>,
    /// The sensed anchored floor's velocity as taken on its first sense and on later writes.
    conveyor: Option<Conveyor>,
    /// The sensor to publish the sensed floor to at the end of the frame.
    publish: Option<InstanceId>,
    /// Scheduler frame of the last ladder sense, the ladder, and the ClimbSensor to publish it to.
    ladder_sensed: Option<u64>,
    ladder: Option<Floor>,
    publish_ladder: Option<InstanceId>,
    /// The floor and ladder the sensors show: sensed again from the frame's final pose.
    shown: Option<Floor>,
    shown_ladder: Option<Floor>,
    /// The floor or ladder body the last step's rows leaned on, solved in the root's island.
    support: Option<BodyId>,
    /// The rows' solved force and torque in the last step, and that step's length: the next step's warm start.
    force: Vec3,
    torque: Vec3,
    dt: f32,
    /// The normal the last frame's GroundController stand row held along, None after a frame without one.
    stood: Option<Vec3>,
}

pub(super) struct Controllers {
    reflection: Arc<Reflection>,
    names: Names,
    classes: Classes,
    switches: Switches,
    managers: Vec<InstanceId>,
    memory: FxHashMap<InstanceId, Memory>,
    /// Each controller's `Active` as of the last step it was the ActiveController.
    last_active: FxHashMap<InstanceId, bool>,
}

type Handle = Rc<RefCell<Controllers>>;

struct Source(Handle);

/// Linear and angular rows on one body, per manager and step.
struct Drive<'a, 'b> { step: &'a Step<'b>, body: BodyId, rows: &'a mut Vec<Row> }

impl Drive<'_, '_> {
    fn linear(&mut self, axis: Vec3, target: f32, bound: f32) {
        if bound > 0.0 && axis.is_finite() && target.is_finite() {
            self.rows.push(Row::single(self.body, Jacobian { linear: axis, angular: Vec3::ZERO }, target, [-bound, bound]));
        }
    }

    fn angular(&mut self, axis: Vec3, target: f32, bound: f32) {
        if bound > 0.0 && axis.is_finite() && target.is_finite() {
            self.rows.push(Row::single(self.body, Jacobian { linear: Vec3::ZERO, angular: axis }, target, [-bound, bound]));
        }
    }

    /// Two rows in the plane normal to `normal` that take the planar velocity to `goal`, the first along the change, so a
    /// box bound on each row acts as the measured isotropic bound (ground walk on the diagonal: 3.0579 a frame per axis).
    ///
    /// With `steady` (the slope rules) the first axis stays in the plane, and lies along the goal while the change is under
    /// 1e-4 of it: at speed the change is float noise (1e-6) that may point anywhere, out of the plane too, and on a slope,
    /// where the rows carry gravity's pull, the warm-started force then lands on a turned axis (ground-slope-40: every third
    /// frame the row sat at its bound against the stand row, 1.2355 stud/s short and 0.0546 off the slope).
    fn planar(&mut self, normal: Vec3, velocity: Vec3, goal: Vec3, bound: f32, steady: bool) {
        let planar = velocity - normal * normal.dot(velocity);
        let change = goal - planar;
        let first = if steady {
            let change = change - normal * normal.dot(change);
            if change.length() > 1e-4 * goal.length().max(1.0) { change.normalize() }
            else { goal.try_normalize().unwrap_or_else(|| normal.any_orthonormal_vector()) }
        } else { change.try_normalize().unwrap_or_else(|| normal.any_orthonormal_vector()) };
        let second = normal.cross(first);
        self.linear(first, first.dot(goal), bound);
        self.linear(second, second.dot(goal), bound);
    }

    /// Mass along an angular axis.
    fn inertia(&self, axis: Vec3) -> f32 {
        let inverse = axis.dot(self.step.inverse_inertia(self.body) * axis);
        if inverse > 0.0 { 1.0 / inverse } else { 0.0 }
    }
}

/// Studio's virtual PD tick, as AlignOrientation in Next Generation: four explicit 1/240 s ticks of
/// `a = (R/2)²·e − R·v; e −= v·h; v += a·h` per 1/60 s step. Ground turn and balance fit R = 100, the air controller
/// R = 40. Balance's error is 2·tan(θ/2) of the tilt (c17airtilt, a11airtiltz: 1e-7 rad/s, the raw angle 1e-4); the
/// turn's is the yaw angle itself (t02turn30 and a12nomomturn: 1e-7 to 1e-9 rad/s, 2·tan(θ/2) 1e-5 to 3e-4).
fn pd(mut error: Vec3, mut velocity: Vec3, responsiveness: f32, dt: f32) -> Vec3 {
    let ticks = ((dt * 240.0).round() as usize).max(1);
    let h = dt / ticks as f32;
    let (p, d) = (responsiveness * responsiveness * 0.25, responsiveness);
    for _ in 0..ticks {
        let acceleration = p * error - d * velocity;
        error -= velocity * h;
        velocity += acceleration * h;
    }
    velocity
}

/// The rotation turning `from` onto `to` as an axis scaled by 2·tan(θ/2). Opposite vectors turn about `fallback`.
fn tangent_error(from: Vec3, to: Vec3, fallback: Vec3) -> Vec3 {
    let axis = from.cross(to);
    let cosine = from.dot(to);
    if 1.0 + cosine <= 1e-6 { return fallback * 1e6; }
    axis * (2.0 / (1.0 + cosine))
}

fn ray(shape: &Shape, origin: Vec3, direction: Vec3) -> Option<(f32, Vec3)> {
    match shape {
        Shape::Box { half } => query::ray_box(origin, direction, *half),
        Shape::Ball { r } => query::ray_sphere(origin, direction, *r),
        Shape::Cylinder { half_len, r } => query::ray_cylinder(origin, direction, *half_len, *r),
        Shape::Wedge { half } => convex::Hull::new(convex::Kind::Wedge, *half).ray(origin, direction),
        Shape::CornerWedge { half } => convex::Hull::new(convex::Kind::CornerWedge, *half).ray(origin, direction),
        Shape::Hull { .. } | Shape::CookedHull { .. } => None,
    }
}

impl Controllers {
    fn reference(&self, state: &State, id: InstanceId, name: NameId) -> Option<InstanceId> {
        state.dom.raw_get(id, name).and_then(Value::as_instance).filter(|&target| state.dom.get(target).is_some())
    }

    fn number(state: &State, id: InstanceId, name: NameId) -> f32 { state.dom.number(id, name).unwrap_or(0.0) as f32 }

    fn vector(state: &State, id: InstanceId, name: NameId) -> Vec3 {
        state.dom.raw_get(id, name).and_then(frame::vector_of).unwrap_or(Vec3::ZERO)
    }

    fn gravity(&self, state: &State, root: InstanceId) -> f32 {
        world_root_of(state, &self.reflection, self.classes.world, root)
            .and_then(|world| state.dom.number(world, self.names.gravity)).unwrap_or(196.2) as f32
    }

    /// Sense the floor below the root: the root's footprint cast down from 0.05 stud above its bottom face for the
    /// sensor's SearchDistance (h05tallsearch: a 4-stud root at y=5 saw the floor at 3.1 and not at 3.0). The hit is the
    /// root's centre projected onto the highest face met, clamped into a box face (n05step: the step corner (4, 1)).
    ///
    /// With the slope rules (batches 10–12), the centre's own ray decides unless the footprint meets a face more than
    /// `EDGE_RISE` higher (a 2-wide root takes its edge from 15° of slope, a 1-wide one from 25°; at 15°, reaches 0.665 and
    /// 0.7125 keep the centre and 0.76 takes the edge). The footprint is its corners and edge midpoints at 0.95 of the
    /// half-extents, the one ahead at `AHEAD` times that; on a tie the midpoints come first (w2a*: the hit lies level with
    /// the centre across the slope). A hit on a sloped face lies `SKIN` along the normal from its column.
    #[allow(clippy::too_many_arguments)]
    fn sense(step: &Step<'_>, owner: BodyId, pose: Pose, size: Vec3, search: f32, edge: bool, slope: bool, along: bool, lean_ahead: bool) -> Option<(InstanceId, BodyId, Vec3, Vec3, Material)> {
        type Hit = (f32, InstanceId, BodyId, Vec3, Vec3, Material);
        let half = size * 0.5;
        let lowest = pose.rot.x_axis.y.abs() * half.x + pose.rot.y_axis.y.abs() * half.y + pose.rot.z_axis.y.abs() * half.z;
        let origin = pose.pos.y - lowest + 0.05;
        if search.is_nan() || search <= 0.0 || !origin.is_finite() { return None; }
        let reach = if edge { FOOTPRINT } else { 1.0 };
        let right = pose.rot.x_axis.with_y(0.0) * (half.x * reach);
        let back = pose.rot.z_axis.with_y(0.0) * (half.z * reach);
        let centre = pose.pos.with_y(origin);
        let ordered = [centre, centre + right, centre - right, centre + back, centre - back * AHEAD,
            centre + right + back, centre + right - back, centre - right + back, centre - right - back];
        let legacy = [centre, centre + right + back, centre + right - back, centre - right + back, centre - right - back];
        let samples: &[Vec3] = if slope { &ordered } else { &legacy };
        let extent = right.abs() + back.abs() * if slope { AHEAD } else { 1.0 };
        let lo = (pose.pos - extent).with_y(origin - search);
        let hi = (pose.pos + extent).with_y(origin);
        let direction = Vec3::NEG_Y * search;
        let mut best: [Option<Hit>; 9] = [None; 9];
        step.visit_floor_geometry(owner, lo, hi, |piece: &Collider| {
            let inverse = piece.pose.rot.transpose();
            let down = inverse * direction;
            for (index, sample) in samples.iter().enumerate() {
                let Some((t, normal)) = ray(&piece.shape, inverse * (*sample - piece.pose.pos), down) else { continue };
                let normal = piece.pose.rot * normal;
                if normal.y <= 0.0 { continue; }
                let height = origin - t * search;
                if best[index].as_ref().is_some_and(|b| b.0 >= height) { continue; }
                let (point, normal) = if let Shape::Box { half: face } = &piece.shape && normal.y > 1.0 - 1e-5 {
                    let local = inverse * (pose.pos - piece.pose.pos);
                    let clamped = local.clamp(-*face, *face);
                    let past = piece.pose.rot * (local - clamped);
                    let past = past - normal * normal.dot(past);
                    let mut point = piece.pose.pos + piece.pose.rot * clamped;
                    // n10–n16: the centre is past the face's edge, so the normal leans away from it.
                    let normal = match past.try_normalize().filter(|_| edge && past.length_squared() > 1e-6) {
                        Some(outward) => {
                            let (across, reach) = edge_reach(right, back, outward, if slope { AHEAD } else { 1.0 });
                            let leaned = (normal * if lean_ahead { reach } else { across } + outward * EDGE_RISE).normalize();
                            // The hit moves along an edge (not a corner) square to the footprint: `edge_along`. Facing the
                            // face, the footprint's nearest point is its sample ahead and the hit keeps the centre's column
                            // (edge-fit yaw 88° and 92°: ±0.014).
                            let offset = Vec3::Y.cross(outward);
                            let on_axis = |axis: Vec3| (axis.dot(offset) * axis.dot(outward)).abs() <= 1e-6 * axis.length_squared();
                            let square = [piece.pose.rot.x_axis, piece.pose.rot.y_axis, piece.pose.rot.z_axis].into_iter().any(|axis| axis.dot(offset).abs() > 1.0 - 1e-6);
                            if along && reach <= across && square && on_axis(right) && on_axis(back) {
                                let local_offset = inverse * offset;
                                let extent = local_offset.abs().dot(*face);
                                let centre = local_offset.dot(local);
                                let fa = right.dot(offset).abs() + back.dot(offset).abs();
                                point += offset * edge_along(across, fa, past.length(), leaned.dot(outward), -extent - centre, extent - centre);
                            }
                            leaned
                        }
                        _ => normal,
                    };
                    (point.with_y(height), normal)
                } else if slope {
                    // The ball's contact: SKIN back along the normal across, and on the face's plane.
                    let across = Vec3::new(normal.x, 0.0, normal.z);
                    (sample.with_y(height) - across * SKIN + Vec3::Y * (SKIN * across.length_squared() / normal.y), normal)
                } else { (sample.with_y(height), normal) };
                best[index] = Some((height, piece.part, piece.body, point, normal, piece.material));
            }
        });
        // The first of the highest; with the slope rules, near-equal heights (a slope along an edge) keep the earlier sample.
        let highest = |hits: &[Option<Hit>], tie: f32| hits.iter().flatten().fold(None::<Hit>, |top, hit| match top {
            Some(top) if hit.0 <= top.0 + tie => Some(top),
            _ => Some(*hit),
        });
        let chosen = if slope {
            match (best[0], highest(&best[1..samples.len()], 1e-5)) {
                (Some(centre), Some(foot)) if foot.0 > centre.0 + EDGE_RISE => Some(foot),
                (Some(centre), _) => Some(centre),
                (None, foot) => foot,
            }
        } else { highest(&best[..samples.len()], 0.0) };
        chosen.map(|(_, part, body, point, normal, material)| (part, body, point, normal, material))
    }

    /// An anchored floor's velocity is taken when the floor is first sensed and again whenever it changes
    /// (CORE-O's probe-core-o/conveyor-residue: Studio carries a root on a floor whose velocity was written at its
    /// creation only at creation residue 0; at residues 2 and 3 the root never moves, while a plain box on the same
    /// floor is carried and a velocity written at PH5 carries the root at every residue). `unseen`: the first sense
    /// comes before a creation-time write is visible, in the root's birth frame off the world step's grid. Only
    /// floors created with their root were measured.
    fn take_conveyor(step: &Step<'_>, conveyor: &mut Option<Conveyor>, floor: Option<&mut Floor>, unseen: bool) {
        let Some(floor) = floor.filter(|floor| step.inverse_mass(floor.body) == 0.0) else { *conveyor = None; return };
        let seen = floor.velocity;
        let taken = match *conveyor {
            Some(last) if last.part == floor.part => if seen == last.seen { last.taken } else { seen },
            _ => if unseen { Vec3::ZERO } else { seen },
        };
        *conveyor = Some(Conveyor { part: floor.part, taken, seen });
        floor.velocity = taken;
    }

    fn floor_velocity(step: &Step<'_>, body: BodyId, point: Vec3) -> Vec3 {
        if step.inverse_mass(body) > 0.0 {
            let (linear, spin) = step.velocities(body);
            linear + spin.cross(point - step.centre(body))
        } else {
            // m01conveyor: an anchored floor's AssemblyLinearVelocity carries the root (5 studs/s from frame 2).
            crate::world::gravity::anchored_point_velocity(step.state, step.root(body), point).0
        }
    }

    /// Sense a ladder for a ClimbController: a level ray along the root's horizontal look direction for the ClimbSensor's
    /// SearchDistance, meeting TrussParts only. It runs `below` under the centre (batch 6), or as low as the truss reaches
    /// when that is higher, up to the centre: climb-weak-force keeps its truss with the root sunk to y = 1, whose ray height
    /// would pass 0.6 under it. climb-truss-sideways: the hold ends on the first step that starts with the centre past the
    /// truss's edge.
    fn sense_ladder(step: &Step<'_>, owner: BodyId, pose: Pose, below: f32, search: f32, truss: ClassId) -> Option<(InstanceId, BodyId, Vec3, Vec3, Material)> {
        if search.is_nan() || search <= 0.0 { return None; }
        let look = (-pose.rot.z_axis).with_y(0.0).try_normalize()?;
        let low = pose.pos - pose.rot.y_axis * below;
        let direction = look * search;
        let (min, max) = (low.min(pose.pos), low.max(pose.pos));
        let mut best: Option<(f32, InstanceId, BodyId, Vec3, Vec3, Material)> = None;
        step.visit_geometry(owner, min.min(min + direction), max.max(max + direction), |piece: &Collider| {
            if step.state.dom.get(piece.part).is_none_or(|obj| obj.class != truss) { return; }
            let rot = piece.pose.rot;
            let reach = match &piece.shape {
                Shape::Box { half } => rot.x_axis.y.abs() * half.x + rot.y_axis.y.abs() * half.y + rot.z_axis.y.abs() * half.z,
                _ => f32::INFINITY,
            };
            let origin = low.with_y(low.y.max(piece.pose.pos.y - reach + 1e-4));
            if origin.y > pose.pos.y.max(low.y) { return; }
            let inverse = piece.pose.rot.transpose();
            let Some((t, normal)) = ray(&piece.shape, inverse * (origin - piece.pose.pos), inverse * direction) else { return };
            if best.as_ref().is_some_and(|b| b.0 <= t) { return; }
            best = Some((t, piece.part, piece.body, origin + direction * t, piece.pose.rot * normal, piece.material));
        });
        best.map(|(_, part, body, point, normal, material)| (part, body, point, normal, material))
    }

    fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>) {
        let reflection = self.reflection.clone();
        if !self.switches.on || !step.next_generation { return; }
        let state = step.state;
        let frame = state.sched.frame;
        for index in 0..self.managers.len() {
            let id = self.managers[index];
            if state.dom.get(id).is_none() { continue; }
            let n = &self.names;
            let Some(root) = self.reference(state, id, n.root_part) else { continue };
            let Some(controller) = self.reference(state, id, n.active_controller) else { continue };
            let class = state.dom.at(controller).class;
            let ground = reflection.class(class).is_a(self.classes.ground);
            let air = reflection.class(class).is_a(self.classes.air);
            let climb = reflection.class(class).is_a(self.classes.climb);
            let swim = reflection.class(class).is_a(self.classes.swim);
            if !ground && !air && !climb && !swim { continue; }
            let Some(body) = step.body(root) else { continue };
            if !step.awake(body) || step.inverse_mass(body) == 0.0 { continue; }
            let cadence = step.cadence(body);
            if !cadence.first_slice { continue; }
            let dt = cadence.dt;
            let Some(pose) = step.part_pose(root) else { continue };
            let size = Self::vector(state, root, n.size);
            let (velocity, spin) = step.velocities(body);
            let gravity = self.gravity(state, root);
            let sensor = self.reference(state, id, self.names.ground_sensor);
            let climb_sensor = self.reference(state, id, self.names.climb_sensor);
            let truss = self.classes.truss;
            let up = Self::vector(state, id, n.up_direction).try_normalize().unwrap_or(Vec3::Y);
            let moving = Self::vector(state, id, n.moving_direction);
            let facing = Self::vector(state, id, n.facing_direction);
            let speed = Self::number(state, id, n.base_move_speed) * Self::number(state, controller, n.move_speed_factor);
            // c08walkmag, w17movey: a direction longer than 1 is normalised, its part along UpDirection dropped.
            let command = moving * (speed / moving.length().max(1.0));
            let command = command - up * up.dot(command);
            let turn_limit = Self::number(state, id, n.base_turn_speed) * Self::number(state, controller, n.turn_speed_factor);
            let rigid = state.dom.boolean(controller, n.balance_rigidity) == Some(true);
            let balance_torque = Self::number(state, controller, n.balance_max_torque);
            let mass = 1.0 / step.inverse_mass(body);
            let threshold_mode = self.switches.threshold;
            let edge = self.switches.edge;
            let slope = self.switches.slope;
            let ladder_on = self.switches.ladder;
            let disc = self.switches.disc;
            let fresh_rule = self.switches.fresh;
            let ramp_dt_rule = self.switches.ramp_dt;
            let along = self.switches.along;
            let lean_ahead = self.switches.lean_ahead;
            let first = rows.len();
            // The rows before this index stay rigid: a GroundController's stand row and walk.
            let mut rigid_end = first;
            let mut pose_only = None;
            let mut drive = Drive { step, body, rows: &mut *rows };
            let memory = self.memory.entry(id).or_default();
            let (carried_force, carried_torque) = (std::mem::take(&mut memory.force), std::mem::take(&mut memory.torque));
            memory.dt = dt;
            // c15airfall, climb-truss-up f20/f30: the managed GroundSensor senses every frame whichever controller is
            // active (Floor in reach under an AirController, none once a climb leaves it).
            if memory.sensed != Some(frame) && (ground || sensor.is_some()) {
                memory.sensed = Some(frame);
                // s14nosensorhigh, x01nosensorfloorlow: without a GroundSensor the controller still finds a floor 3.05 studs
                // below the cast origin and not 3.52; GroundOffset + 1 is assumed.
                let search = sensor.map_or_else(|| Self::number(state, controller, n.ground_offset) + 1.0, |s| Self::number(state, s, n.search_distance));
                memory.floor = Self::sense(step, body, pose, size, search, edge, slope, along, lean_ahead).map(|hit| Floor::new(step, pose.pos, hit));
                let unseen = self.switches.conveyor && step.born(body) && step.off_world_grid();
                Self::take_conveyor(step, &mut memory.conveyor, memory.floor.as_mut(), unseen);
            }
            memory.support = None;
            let stood = memory.stood.take();
            if ground {
                let offset = Self::number(state, controller, n.ground_offset);
                self.last_active.insert(controller, memory.floor.is_some());
                let Some(floor) = memory.floor else { memory.ramp = None; continue };
                memory.support = Some(floor.body);
                let normal = floor.normal;
                // h01tall, h03short: the stand target is GroundOffset plus half the root's height above the floor, held
                // 0.01·GroundOffset low (2.98 at offset 2, 4.96 at offset 4). Along the floor's normal n, the half
                // height counts as h·n.y and GroundOffset along the leg from the hit to the centre, GroundOffset·(n·leg):
                // that fits every slope rest of batches 10–12 (centre hits at 5°–20° to 2e-5, edge hits at 15°–40° of
                // reach 0.76 to 2.85, and the 40° band from 3.4276 to 3.4566 of height); on flat ground both are 1.
                let height = normal.dot(pose.pos - floor.point);
                let target = if slope {
                    offset * normal.dot(floor.leg) + size.y * 0.5 * normal.y
                } else { offset + size.y * 0.5 };
                let threshold = if threshold_mode == 1 { 0.005 } else { 0.0025 * offset };
                let standing = height - target <= threshold;
                // A new stand row (no stand row the frame before, or one along another normal) acts only in the pose
                // stage while the root separates from the floor along the normal at the step's start: Studio's velocity
                // is free and its pose still lifted. sensor-step-walk, walking off the step's edge: f60 falls freely
                // (vy −3.27, vx 16 kept) with the edge sensed in reach, f61 too with a 0.0047 lift, f62 is caught;
                // walking up it, f22 keeps vy 3.296 − 3.27 and vx 15.6568 and is lifted 0.1084. Solved as usual, a slack
                // stand row stays in the solve's Hessian and slows the root's free motion along it (−0.0903 stud/s
                // instead of −3.27 a frame: k = 999·m against m over 28 AL iterations).
                let fresh = stood.is_none_or(|previous| previous.dot(normal) < 1.0 - 1e-6);
                let separating = normal.dot(velocity - floor.velocity) > 0.0;
                let pose_stand = fresh_rule && standing && fresh && separating;
                let stand = drive.rows.len();
                if standing {
                    if pose_stand { pose_only = Some(stand); } else { memory.stood = Some(normal); }
                    // A one-sided row: it stops the fall (no speculative approach) and the pose stage lifts the root by
                    // 0.999·(depth − 0.01·GroundOffset), at most 10 studs/s of the step (c02high: 0.041625 a 1/240 s tick).
                    let mut row = Row::single(body, Jacobian { linear: normal, angular: Vec3::ZERO }, normal.dot(floor.velocity), [0.0, f32::INFINITY]);
                    row.error = Some((height - (target - 0.01 * offset)).min(0.0));
                    row.position_cap = Some(10.0 * dt);
                    drive.rows.push(row);
                }
                // Friction: the controller's Friction and FrictionWeight combine with the floor's material as two contacting
                // parts do. The planar bound is μ²·g per unit mass while a command stands, μ·g when it is zero (w01-w14, w1g*).
                // Studio keeps Friction at most 2 (batch 13: a Friction of 4 reads back 2 and walks as 2).
                let controller_material = Material::from_properties([0.0, Self::number(state, controller, n.friction).min(2.0), 0.0,
                    Self::number(state, controller, n.friction_weight), 0.0, 0.0]);
                let mu = floor.material.combine(controller_material).0;
                let relative = velocity - floor.velocity;
                let planar_velocity = relative - normal * normal.dot(relative);
                // n05step: the command follows the floor plane at its own length.
                let along = command - normal * normal.dot(command);
                let goal = along.try_normalize().map_or(Vec3::ZERO, |d| d * command.length());
                let accelerate = Self::number(state, controller, n.acceleration_time);
                let decelerate = Self::number(state, controller, n.deceleration_time);
                let goal = if accelerate > 0.0 || decelerate > 0.0 {
                    // c07walkacc: a linear ramp of BaseMoveSpeed·MoveSpeedFactor per AccelerationTime (DecelerationTime when
                    // the command is zero), from the previous ramp value.
                    let from = memory.ramp.unwrap_or(planar_velocity);
                    let time = if goal == Vec3::ZERO { decelerate } else { accelerate };
                    let ramp_dt = if ramp_dt_rule && dt > 0.0 { dt.next_down() } else { dt };
                    let next = if time > 0.0 { from + (goal - from).clamp_length_max(speed.abs() / time * ramp_dt) } else { goal };
                    memory.ramp = Some(next);
                    next
                } else { memory.ramp = None; goal };
                // Batch 13 and the slope scenes' stops: both bounds carry the floor's normal load n.y, no lower than
                // MIN_LOAD (a stop on 40° decelerates at μ·g·cos30° + g·sin40° = 321.5, on 15° at μ·g·cos15° + g·sin15°).
                let load = if slope { normal.y.max(MIN_LOAD) } else { 1.0 };
                let acceleration = load * if goal == Vec3::ZERO { mu * gravity } else { mu * mu * gravity };
                // The walk is a friction disc around the stand row, radius coefficient·p_stand, the coefficient set so a
                // stand row holding the root's weight (m·g·n.y·dt) gives the steady bound. Studio: climb-truss-over-top
                // f72-f79 (a switch to ground in mid-air, the floor in reach) walks not at all, and its f80 catch reaches
                // 16 stud/s in one frame; sensor-step-walk f22 (stand row slack, the root rising) and f64-f67 (the floor
                // far below) keep vx 15.6568. The bound is a disc, not a box: ground-walk-ice-diagonal gains 3.0579 a frame
                // on each axis, the disc's radius/√2.
                if (standing && !pose_stand) || !disc {
                    drive.planar(normal, relative, goal, mass * acceleration * dt, slope);
                    if disc && drive.rows.len() == stand + 3 {
                        let coefficient = load * (if goal == Vec3::ZERO { mu } else { mu * mu }) / normal.y.max(DISC_MIN_NORMAL_Y);
                        if coefficient.is_finite() && coefficient > 0.0 {
                            drive.rows[stand].disc = coefficient;
                            drive.rows[stand + 1].tangent = 1;
                            drive.rows[stand + 2].tangent = 2;
                        }
                    }
                }
                // The planar rows drive the velocity relative to the floor; add the floor's back.
                let floor_planar = floor.velocity - normal * normal.dot(floor.velocity);
                for row in &mut drive.rows[first..] {
                    if row.min_impulse != 0.0 { row.target += row.jacobian[0].linear.dot(floor_planar); }
                }
                rigid_end = drive.rows.len();
                // t1g*: the turn's angular acceleration bound is μ²·max(g, 100) for any inertia (c09turn, t03dens10, t04wide).
                let turn_bound = drive.inertia(up) * mu * mu * gravity.max(100.0) * dt;
                Self::turn(&mut drive, pose, up, facing, spin, 100.0, turn_limit, turn_bound, dt);
                Self::balance(&mut drive, pose, up, spin, 100.0, rigid, balance_torque * dt, dt);
            } else if air {
                self.last_active.insert(controller, true);
                memory.ramp = None;
                // a01nomomentum, c16airmove: MoveMaxForce bounds the planar drive; with no command a maintained momentum
                // keeps its velocity.
                let maintain = state.dom.boolean(controller, n.maintain_linear) != Some(false);
                if command != Vec3::ZERO || !maintain {
                    drive.planar(up, velocity, command, Self::number(state, controller, n.move_max_force) * dt, slope);
                }
                // a03turn, a12nomomturn: with MaintainAngularMomentum the yaw is left free while there is no command. Batch 7: any
                // command, however small (m06: 0.001) and with MoveMaxForce 0 (m08), turns it exactly as MaintainAngularMomentum
                // false does, and a spin is kept again once the command ends (m05).
                if command != Vec3::ZERO || state.dom.boolean(controller, n.maintain_angular) == Some(false) {
                    let bound = Self::number(state, controller, n.turn_max_torque) * dt;
                    Self::turn(&mut drive, pose, up, facing, spin, 40.0, turn_limit, bound, dt);
                }
                Self::balance(&mut drive, pose, up, spin, 40.0, rigid, balance_torque * dt, dt);
            } else if climb {
                memory.ramp = None;
                if memory.ladder_sensed != Some(frame) {
                    memory.ladder_sensed = Some(frame);
                    let search = climb_sensor.map_or(0.0, |s| Self::number(state, s, n.search_distance));
                    let below = if ladder_on { ladder_drop(size.y) } else { 0.0 };
                    memory.ladder = truss.and_then(|truss| Self::sense_ladder(step, body, pose, below, search, truss)).map(|hit| Floor::new(step, pose.pos, hit));
                }
                self.last_active.insert(controller, memory.ladder.is_some());
                let Some(ladder) = memory.ladder else { continue };
                memory.support = Some(ladder.body);
                // climb-truss-up, climb-truss-sideways: the command's part into the ladder climbs, its part along the face
                // moves sideways and the distance to the ladder holds. MoveMaxForce bounds each row; the full BaseMoveSpeed
                // is reached in one frame.
                let Some(normal) = (ladder.normal - up * up.dot(ladder.normal)).try_normalize() else { continue };
                let side = up.cross(normal);
                let bound = Self::number(state, controller, n.move_max_force) * dt;
                drive.linear(up, -normal.dot(command), bound);
                drive.linear(normal, 0.0, bound);
                drive.linear(side, side.dot(command), bound);
            } else {
                memory.ramp = None;
                self.last_active.insert(controller, true);
                // swim-move, swim-move-diagonal-up: with no water each world axis takes the 3D command (a light root in one
                // frame); a zero command brakes the planar motion axis by axis and leaves gravity acting (swim-move f40–f42:
                // 16 → 10.048 → 4.095 → 0).
                let full = moving * (speed / moving.length().max(1.0));
                if full != Vec3::ZERO {
                    for axis in [Vec3::X, Vec3::Y, Vec3::Z] { drive.linear(axis, axis.dot(full), SWIM_DRIVE_FORCE * dt); }
                } else {
                    // Measured with up = +Y only, where the rows are X and Z; another up brakes along X and the axis
                    // across it in its plane.
                    let first = (Vec3::X - up * up.x).try_normalize().unwrap_or_else(|| up.any_orthonormal_vector());
                    for axis in [first, up.cross(first)] { drive.linear(axis, 0.0, SWIM_BRAKE_FORCE * dt); }
                }
                // swim-move: the up axis turns toward FacingDirection by the 4-tick PD with R = 20 on the 2·tan(θ/2) error
                // (residual 1.6e-6 rad/s over frames 3–8). PitchMaxTorque and RollMaxTorque are not measured.
                if let Some(goal) = facing.try_normalize() {
                    let target = pd(tangent_error(pose.rot.y_axis, goal, pose.rot.x_axis), spin, 20.0, dt);
                    for axis in [Vec3::X, Vec3::Y, Vec3::Z] { drive.angular(axis, axis.dot(target), f32::INFINITY); }
                }
            }
            // Each row is its own penalty block and starts from the force it carried in the previous step (c09turn: the
            // turn row enters its first unsaturated frame at its bound and stops 0.0018 rad/s short of the clamp; the
            // stand row starts each step holding the root's weight). A GroundController's linear rows, the stand row and
            // the walk, are rigid: ground-turn holds the root at vy exactly 0, where the joint compliance leaves
            // −1e-7·g·dt. Every other row carries the joint compliance: Studio's climb hold (j01base) ends its steps at
            // speed 3.2755e-7 and then 3.2662e-7 (1e-7·g·dt = 3.27e-7), which the write-back rounds to vy −2.38e-7
            // (climb-truss-up f5–f9); swim-move's vertical row matches from its cold f10 (vy −3.81e-6) on; and
            // air-turn-no-momentum's f5 spin stops 1e-7·8 short of the clamp. Assumed, unmeasured either way: the
            // AirController's walk rows (no board row moves with them) and BalanceRigidityEnabled's pose-stage rows.
            // Open leads: a drive's first frame toward a new target (swim-move f10 vx reaches 16 exactly in Studio, 2 ulps
            // short here; climb-truss-up f10 vy is 4 ulps short in Studio, 2 here); air-move-tilt's f1 wz, where phase 2
            // loses its exact match and phase 3 gains one; the swim facing PD (R = 20), fitted against rigid rows, may
            // need refitting on compliant ones (swim-move's quaternion ulps at f11–f12).
            let compliant = self.switches.compliant;
            for (slot, row) in rows[first..].iter_mut().enumerate() {
                row.mechanism = Some(id);
                row.block = slot as u16 + 1;
                row.penalty_scale = Some(CONTROLLER_PENALTY);
                row.warm = true;
                row.rigid = !compliant || first + slot < rigid_end;
                row.impulse = (row.jacobian[0].linear.dot(carried_force) + row.jacobian[0].angular.dot(carried_torque)) * dt;
            }
            // A pose-only stand row: no velocity penalty, so the velocity solve leaves it out (ρ at its 1e-12 floor), and the
            // pose stage's own penalty.
            if let Some(index) = pose_only {
                let row = &mut rows[index];
                row.penalty_scale = Some(0.0);
                row.position_penalty_scale = Some(CONTROLLER_PENALTY);
                row.warm = false;
                row.impulse = 0.0;
            }
        }
    }

    /// Sense again from the frame's final pose for the sensors to show (sensor-step-walk: the HitFrame a script reads in
    /// frame N is the root's position at the end of frame N − 1, while the rows and `Active` used the start-of-frame sense).
    /// A sensor is written when it sees a part or stops seeing one.
    fn after_frame(&mut self, step: &Step<'_>) {
        if !self.switches.on || !step.next_generation { return; }
        let state = step.state;
        let frame = state.sched.frame;
        for index in 0..self.managers.len() {
            let id = self.managers[index];
            let Some(&Memory { sensed, ladder_sensed, .. }) = self.memory.get(&id) else { continue };
            if sensed != Some(frame) && ladder_sensed != Some(frame) { continue; }
            let n = &self.names;
            let Some(root) = self.reference(state, id, n.root_part) else { continue };
            let Some(body) = step.body(root) else { continue };
            let Some(pose) = step.part_pose(root) else { continue };
            let size = Self::vector(state, root, n.size);
            let sensor = self.reference(state, id, n.ground_sensor).filter(|_| sensed == Some(frame));
            let ladder_sensor = self.reference(state, id, n.climb_sensor).filter(|_| ladder_sensed == Some(frame));
            let floor = sensor.and_then(|s| Self::sense(step, body, pose, size, Self::number(state, s, n.search_distance), self.switches.edge, self.switches.slope, self.switches.along, self.switches.lean_ahead));
            let ladder = ladder_sensor.zip(self.classes.truss).and_then(|(s, truss)| Self::sense_ladder(step, body, pose,
                if self.switches.ladder { ladder_drop(size.y) } else { 0.0 }, Self::number(state, s, n.search_distance), truss));
            let floor = floor.map(|hit| Floor::new(step, pose.pos, hit));
            let ladder = ladder.map(|hit| Floor::new(step, pose.pos, hit));
            let Some(memory) = self.memory.get_mut(&id) else { continue };
            if let Some(sensor) = sensor {
                if floor.is_some() || floor.map(|f| f.part) != memory.shown.map(|f| f.part) { memory.publish = Some(sensor); }
                memory.shown = floor;
            }
            if let Some(sensor) = ladder_sensor {
                if ladder.is_some() || ladder.map(|f| f.part) != memory.shown_ladder.map(|f| f.part) { memory.publish_ladder = Some(sensor); }
                memory.shown_ladder = ladder;
            }
        }
    }

    /// Keep each manager's solved row force for the next step's warm start.
    fn solved(&mut self, rows: &[Row]) {
        for row in rows {
            let Some(memory) = row.mechanism.and_then(|id| self.memory.get_mut(&id)) else { continue };
            if memory.dt <= 0.0 || !row.impulse.is_finite() { continue; }
            let force = row.impulse / memory.dt;
            memory.force += row.jacobian[0].linear * force;
            memory.torque += row.jacobian[0].angular * force;
        }
    }

    /// Yaw toward FacingDirection about the up axis, a PD target clamped to BaseTurnSpeed·TurnSpeedFactor.
    #[allow(clippy::too_many_arguments)]
    fn turn(drive: &mut Drive<'_, '_>, pose: Pose, up: Vec3, facing: Vec3, spin: Vec3, responsiveness: f32, limit: f32, bound: f32, dt: f32) {
        let look = -pose.rot.z_axis;
        let look = (look - up * up.dot(look)).try_normalize();
        let goal = (facing - up * up.dot(facing)).try_normalize();
        // ground-turn f15–f20: the PD leaving the BaseTurnSpeed clamp matches Studio to 1e-6 rad/s on the yaw angle (2·tan(θ/2)
        // is 0.046 off). c11turn180: an opposite goal turns the positive way about up.
        let error = match (look, goal) {
            (Some(l), Some(g)) if 1.0 + l.dot(g) <= 1e-6 => std::f32::consts::PI,
            (Some(l), Some(g)) => up.dot(l.cross(g)).atan2(l.dot(g)),
            _ => 0.0,
        };
        let target = pd(up * error, up * up.dot(spin), responsiveness, dt).dot(up).clamp(-limit.abs(), limit.abs());
        drive.angular(up, target, bound);
    }

    /// Keep the root's up axis on UpDirection. BalanceRigidityEnabled closes the tilt in the pose stage at once (g07tiltrigid).
    #[allow(clippy::too_many_arguments)]
    fn balance(drive: &mut Drive<'_, '_>, pose: Pose, up: Vec3, spin: Vec3, responsiveness: f32, rigid: bool, bound: f32, dt: f32) {
        let current = pose.rot.y_axis;
        let error = tangent_error(current, up, pose.rot.x_axis);
        let first = error.try_normalize().filter(|axis| axis.dot(up).abs() < 0.5).unwrap_or_else(|| up.any_orthonormal_vector());
        let first = (first - up * up.dot(first)).normalize_or_zero();
        let second = up.cross(first);
        if rigid {
            let axis = current.cross(up);
            let angle = axis.length().atan2(current.dot(up));
            let turn = axis.normalize_or_zero() * angle;
            for axis in [first, second] {
                let mut row = Row::single(drive.body, Jacobian { linear: Vec3::ZERO, angular: axis }, 0.0, [f32::NEG_INFINITY, f32::INFINITY]);
                row.error = Some(-axis.dot(turn));
                drive.rows.push(row);
            }
            return;
        }
        let perpendicular = spin - up * up.dot(spin);
        let target = pd(error - up * up.dot(error), perpendicular, responsiveness, dt);
        drive.angular(first, first.dot(target), bound);
        drive.angular(second, second.dot(target), bound);
    }

    /// Write the sensed floor to the managed GroundSensor: SensedPart, HitFrame, HitNormal and SensedMaterial.
    fn publish(&mut self, state: &mut State) {
        let reflection = self.reflection.clone();
        let n = &self.names;
        for memory in self.memory.values_mut() {
            for (sensor, floor) in [(memory.publish.take(), memory.shown), (memory.publish_ladder.take(), memory.shown_ladder)] {
                let Some(sensor) = sensor else { continue };
                if state.dom.get(sensor).is_none() { continue; }
                let part = floor.map_or(Value::Nil, |f| Value::Instance(f.part));
                let point = floor.map_or(Vec3::ZERO, |f| f.point);
                let normal = floor.map_or(Vec3::Y, |f| f.normal);
                let material = floor.and_then(|f| state.dom.raw_get(f.part, n.material).cloned())
                    .or_else(|| n.air.map(Value::EnumItem)).unwrap_or(Value::Nil);
                let hit = frame::cframe_value(&glam::Affine3A::from_translation(point));
                for (name, value) in [(n.sensed_part, part), (n.hit_frame, hit), (n.hit_normal, frame::vector_value(normal)), (n.sensed_material, material)] {
                    if state.dom.exchange(sensor, name, value).0 {
                        crate::instance::fire_computed_changed(state, &reflection, sensor, name);
                    }
                }
            }
        }
    }

    fn refresh(&mut self, state: &State) {
        self.managers.clear();
        if let Some(slots) = state.dom.tracked_slots(self.classes.manager) {
            self.managers.extend(slots.iter().filter_map(|&slot| state.dom.id_at_slot(slot)));
        }
        let live = &self.managers;
        self.memory.retain(|id, _| live.contains(id));
    }

    /// Active for a ControllerBase: the manager's ActiveController, an unanchored RootPart and, for a GroundController,
    /// a sensed floor (s16nofloor: false with no floor below).
    fn active(&self, state: &State, id: InstanceId) -> bool {
        if !self.switches.on { return false; }
        let n = &self.names;
        let Some(manager) = state.dom.get(id).and_then(|obj| obj.parent) else { return false };
        if state.dom.get(manager).is_none_or(|obj| obj.class != self.classes.manager) { return false; }
        // climb-truss-up: a controller that is not the ActiveController keeps the value it had when it last was.
        if self.reference(state, manager, n.active_controller) != Some(id) { return self.last_active.get(&id).copied().unwrap_or(false); }
        let Some(root) = self.reference(state, manager, n.root_part) else { return false };
        if state.dom.boolean(root, n.anchored) == Some(true) { return false; }
        let class = self.reflection.class(state.dom.at(id).class);
        if class.is_a(self.classes.ground) {
            return self.memory.get(&manager).is_some_and(|m| m.floor.is_some());
        }
        if class.is_a(self.classes.climb) {
            return self.memory.get(&manager).is_some_and(|m| m.ladder.is_some());
        }
        true
    }
}

impl rows::Source for Source {
    fn active(&self) -> bool {
        let controllers = self.0.borrow();
        controllers.switches.on && !controllers.managers.is_empty()
    }

    fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>) {
        let controllers = self.0.borrow();
        if !step.next_generation { return; }
        let state = step.state;
        for &id in &controllers.managers {
            if state.dom.get(id).is_none() { continue; }
            let Some(root) = controllers.reference(state, id, controllers.names.root_part) else { continue };
            if controllers.reference(state, id, controllers.names.active_controller).is_none() { continue; }
            let Some(body) = step.body(root).filter(|&b| step.awake(b)) else { continue };
            let floor = controllers.memory.get(&id).and_then(|m| m.support).unwrap_or(body);
            out.push(Connection { owner: id, bodies: [body, floor] });
        }
    }

    /// A GroundController's stand lift is a linear correction, so a large one promotes the root to 1/240 s steps and holds
    /// them 60 ticks, as a mature joint's does. c03low and c02high: a coarse start that lifts the root 0.1665 trims its pose
    /// to one tick, the rest of the frame and the next 15 frames run fine, then the root rejoins the coarse grid
    /// (ground-stand-rise and -drop at creation residues 2 and 3: 2 and 3 ticks of lift in the birth or catching frame, not
    /// 4). It does so in the root's birth frame too, unlike a joint's correction, and on the first frame the sensor sees the
    /// floor (sensor-short-search: the f12 catch puts f13 on fine steps). The same travel test as a joint's keeps a root
    /// that walks fast onto a step coarse (n15slow promotes at its step).
    fn nextgen_motion_rate_inputs(&mut self, step: &Step<'_>, out: &mut Vec<Connection>,
        rates: &mut Vec<([BodyId; 2], usize)>, corrections: &mut rows::CorrectionRateInputs) {
        self.nextgen_connections(step, out, rates);
        let controllers = self.0.borrow();
        if !controllers.switches.rate || !step.next_generation { return; }
        let state = step.state;
        for &id in &controllers.managers {
            if state.dom.get(id).is_none() { continue; }
            let Some(root) = controllers.reference(state, id, controllers.names.root_part) else { continue };
            let Some(controller) = controllers.reference(state, id, controllers.names.active_controller) else { continue };
            if !controllers.reflection.class(state.dom.at(controller).class).is_a(controllers.classes.ground) { continue; }
            let Some(body) = step.body(root).filter(|&b| step.awake(b)) else { continue };
            corrections.birth_linear.push([body, body]);
        }
    }

    fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>) {
        self.0.borrow_mut().emit(step, rows);
    }

    fn solved(&mut self, rows: &[Row]) {
        self.0.borrow_mut().solved(rows);
    }

    fn after_frame(&mut self, step: &Step<'_>) {
        self.0.borrow_mut().after_frame(step);
    }

    fn end_frame(&mut self, state: &mut State) {
        self.0.borrow_mut().publish(state);
    }
}

pub(super) fn install(engine: &Rc<Engine>) {
    let r = &engine.reflection;
    let Some(names) = Names::new(r) else { return };
    let (Some(manager), Some(ground), Some(air), Some(climb), Some(swim), Some(base), Some(sensor), Some(world)) = (r.class_id("ControllerManager"),
        r.class_id("GroundController"), r.class_id("AirController"), r.class_id("ClimbController"), r.class_id("SwimController"),
        r.class_id("ControllerBase"), r.class_id("ControllerPartSensor"), r.class_id("WorldRoot")) else { return };
    let truss = r.class_id("TrussPart");
    let switches = Switches::read();
    let mut state = engine.state.borrow_mut();
    state.dom.count_of_class(manager);
    let mut controllers = Controllers { reflection: engine.reflection.clone(), names, classes: Classes { manager, ground, air, climb, swim, truss, base, sensor, world }, switches,
        managers: Vec::new(), memory: FxHashMap::default(), last_active: FxHashMap::default() };
    controllers.refresh(&state);
    drop(state);
    let handle: Handle = Rc::new(RefCell::new(controllers));
    if !switches.on { return; }
    {
        let mut behaviors = engine.behaviors.borrow_mut();
        if let Some(active) = r.name_id("Active") {
            for class in r.classes.iter().enumerate().filter(|(_, c)| c.is_a(base)).map(|(i, _)| i as ClassId).collect::<Vec<_>>() {
                let controllers = handle.clone();
                behaviors.add_getter(class, active, crate::services::getter(move |_, engine, id| {
                    let state = engine.state.borrow();
                    Ok(mlua::Value::Boolean(controllers.borrow().active(&state, id)))
                }));
            }
        }
    }
    let mut hooks = engine.hooks.borrow_mut();
    let refresh = handle.clone();
    hooks.hierarchy_changed.push(Box::new(move |state, id, _, _| {
        let Some(obj) = state.dom.get(id) else { return };
        let mut controllers = refresh.borrow_mut();
        if obj.class == controllers.classes.manager || !obj.children.is_empty() { controllers.refresh(state); }
    }));
    let freed = handle.clone();
    hooks.instance_freed.push(Box::new(move |_, id| {
        let mut controllers = freed.borrow_mut();
        controllers.last_active.remove(&id);
        if controllers.managers.contains(&id) {
            controllers.managers.retain(|&m| m != id);
            controllers.memory.remove(&id);
        }
    }));
    // A changed input wakes the root, as a mover's does.
    let watched: Vec<NameId> = ["RootPart", "ActiveController", "MovingDirection", "FacingDirection", "UpDirection", "BaseMoveSpeed",
        "BaseTurnSpeed", "GroundOffset", "Friction", "FrictionWeight", "MoveSpeedFactor", "TurnSpeedFactor", "BalanceMaxTorque",
        "BalanceRigidityEnabled", "AccelerationTime", "DecelerationTime", "MaintainLinearMomentum", "MaintainAngularMomentum",
        "MoveMaxForce", "TurnMaxTorque", "SearchDistance", "GroundSensor", "ClimbSensor"].iter().filter_map(|s| r.name_id(s)).collect();
    let wake = handle.clone();
    let names = watched.clone();
    let reflection = engine.reflection.clone();
    // No controller can wake while simulate holds the scene.
    hooks.add_non_motion_hook(&watched, Box::new(move |state, id, name| {
        if state.physics.is_none() || !names.contains(&name) { return; }
        let Some(obj) = state.dom.get(id) else { return };
        let controllers = wake.borrow();
        let class = reflection.class(obj.class);
        let manager = if obj.class == controllers.classes.manager { Some(id) }
            else if class.is_a(controllers.classes.base) || class.is_a(controllers.classes.sensor) {
                obj.parent.filter(|&p| state.dom.get(p).is_some_and(|o| o.class == controllers.classes.manager))
                    .or_else(|| controllers.managers.iter().copied().find(|&m| controllers.reference(state, m, controllers.names.ground_sensor) == Some(id)))
            } else { None };
        if let Some(root) = manager.and_then(|m| controllers.reference(state, m, controllers.names.root_part)) {
            rows::wake(state, root);
        }
    }));
    drop(hooks);
    rows::register(engine, Source(handle));
}

#[cfg(test)]
mod tests {
    use super::{edge_along, edge_reach};
    use glam::Vec3;

    /// Studio 0.749 HitFrames from CONTROLLER-O's probes, as offsets along up × outward.
    #[test]
    fn an_edge_hit_lies_along_the_edge_where_studio_puts_it() {
        let lean = |reach: f32| 0.2 / reach.hypot(0.2);
        let cases = [
            // sensor-step-walk f60 and f61 off the step, f19 onto it (2×1 root, 20-long edge)
            (0.95, 0.475, 0.394_268, lean(0.95), -10.0, 10.0, 0.196_103),
            (0.95, 0.475, 0.661_919_6, lean(0.95), -10.0, 10.0, 0.138_493),
            (0.95, 0.475, 0.447_584_15, lean(0.95), -10.0, 10.0, 0.222_761),
            // a 4-wide root 1.2 past; an edge along x 0.1 past; the step moved 3 along the edge; a 1-long step
            (1.9, 0.475, 1.2, lean(1.9), -10.0, 10.0, 0.167_314),
            (0.475, 0.95, 0.1, lean(0.475), -10.0, 10.0, 0.192_238),
            (0.95, 0.475, 0.394_268, lean(0.95), -13.0, 7.0, 0.130_212),
            (0.95, 0.475, 0.394_268, lean(0.95), -0.5, 0.5, 0.143_023),
            // on the edge, and a 1-wide root just past its reach
            (0.95, 0.475, 0.0, lean(0.95), -10.0, 10.0, 0.0),
            (0.475, 0.475, 0.48, lean(0.475), -10.0, 10.0, 0.0),
        ];
        for (fp, fa, d, np, lo, hi, studio) in cases {
            let got = edge_along(fp, fa, d, np, lo, hi);
            assert!((got - studio).abs() < 2e-6, "edge_along({fp}, {fa}, {d}, {np}, {lo}, {hi}) = {got}, Studio {studio}");
        }
    }

    /// Studio 0.749 HitNormals of a 2×2×1 root turned on a step's edge, its centre 0.394268 past it (probe-controller-o/
    /// edge-fit): the lean takes the footprint's reach back over the face, the sample ahead's while the root faces the face.
    #[test]
    fn an_edge_lean_reaches_to_the_sample_ahead_when_the_root_faces_the_face() {
        let cases = [
            (2.0, 0.202_739_9, 0.979_232_6),
            (5.0, 0.198_446_6, 0.980_111_7),
            (20.0, 0.186_227_6, 0.982_506_6),
            (30.0, 0.185_37, 0.982_668_8),
            (60.0, 0.220_107_7, 0.975_475_6),
            (80.0, 0.274_114_5, 0.961_697_1),
            (88.0, 0.270_409_2, 0.962_745_5),
            (92.0, 0.270_409_2, 0.962_745_5),
            (100.0, 0.274_114_5, 0.961_697_1),
            (135.0, 0.194_688_1, 0.980_865_2),
            (179.0, 0.204_332_6, 0.978_901_5),
            (181.0, 0.204_332_6, 0.978_901_5),
            (270.0, 0.388_057_1, 0.921_635_3),
        ];
        for (yaw, nx, ny) in cases {
            let (sin, cos) = f32::to_radians(yaw).sin_cos();
            let (right, back) = (Vec3::new(cos, 0.0, -sin) * 0.95, Vec3::new(sin, 0.0, cos) * 0.475);
            let (corners, reach) = edge_reach(right, back, Vec3::X, super::AHEAD);
            let lean = (Vec3::Y * reach + Vec3::X * super::EDGE_RISE).normalize();
            assert!((lean.x - nx).abs() < 1e-6 && (lean.y - ny).abs() < 1e-6, "yaw {yaw}: {lean} vs Studio ({nx}, {ny})");
            assert_eq!(reach > corners, (76.0..104.0).contains(&yaw), "yaw {yaw}: is the sample ahead the nearest?");
        }
    }
}
