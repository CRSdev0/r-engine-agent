use super::{Bodies, Frame, H, State};
use super::super::physics::{broad::Broad, contact::Contacts, rows::Sources};
use super::super::super::{steady::BodyState, tests::{RIG, walking_scene}};
use crate::{InstanceId, RunContext, value::Value, world::tests::run};

#[derive(Debug, PartialEq)]
pub(super) struct Sample {
    connections: Vec<(InstanceId, [usize; 2])>,
    mask: u8,
    rows: Vec<([usize; 2], Option<InstanceId>, Vec<u32>)>,
    contacts: Vec<([usize; 2], Vec<u32>)>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Tick {
    gathers: u64,
    escaped: bool,
    rider: bool,
    piece: bool,
    states: Vec<Vec<u32>>,
}

pub(in crate::world::physics) fn capture(b: &Bodies, broad: &Broad, sources: &Sources, contacts: &Contacts, state: &State, frame: Frame<'_>, escaped: bool) {
    let schedule = frame.schedule;
    let Some(handle) = &state.humanoids.control else { return };
    if handle.borrow().walkers.mixed.trace.is_some() {
        let mut controls = handle.borrow_mut();
        let mut tick = Tick { gathers: b.pair_epoch, escaped, rider: false, piece: false, states: Vec::new() };
        for &i in &b.awake {
            let m = &b.meta[i];
            if !m.near || m.through != schedule.slice + 1 || m.through >= schedule.count || !(m.contact || m.constrained) { continue; }
            if broad.escaped(b, i, H, frame.gravity) {
                if controls.activity.only_rider(i).is_some() { tick.rider = true; } else { tick.piece = true; }
            }
        }
        for r in &controls.rigs {
            let i = r.binding.body.unwrap();
            let (p, q, v, w) = BodyState::read(b, i).bits();
            let mut bits = p.to_vec();
            bits.extend(q);
            bits.extend(v);
            bits.extend(w);
            bits.extend(r.turning.snapshot());
            let f = r.feedback;
            bits.extend([f.ground, f.sampled, f.ladder, f.ladder_due, f.seat.is_some()].map(u32::from));
            bits.extend([f.age, f.airborne, f.speed, f.spin, f.upright].map(f32::to_bits));
            bits.push(r.support_speed.map_or(u32::MAX, f32::to_bits));
            bits.push(b.meta[i].support.unwrap_or(usize::MAX) as u32);
            bits.push(b.meta[i].driven_rate.ceiling.unwrap_or(usize::MAX) as u32);
            tick.states.push(bits);
        }
        controls.walkers.mixed.trace.as_mut().unwrap().push(tick);
    }
    let Some((from, count)) = handle.borrow().walkers.mixed.force else { return };
    if schedule.slice < from { return; }
    let mask = sources.emission_mask(b, schedule);
    let mut controls = handle.borrow_mut();
    let released = &controls.rigs[..count];
    let mut sample = Sample {
        connections: sources.connections.iter().map(|edge| (edge.owner, edge.bodies)).collect(),
        mask,
        rows: Vec::new(),
        contacts: Vec::new(),
    };
    for row in &sources.rows {
        if !released.iter().any(|r| row.bodies.contains(&r.binding.body.unwrap())) { continue; }
        let mut bits = [row.target, row.compliance, row.min_impulse, row.max_impulse, row.impulse, row.impulse_dt].map(f32::to_bits).to_vec();
        for j in row.jacobian {
            bits.extend(j.linear.to_array().map(f32::to_bits));
            bits.extend(j.angular.to_array().map(f32::to_bits));
        }
        sample.rows.push((row.bodies, row.mechanism, bits));
    }
    for (pair, cache) in &contacts.current {
        let mut bits = cache.normal.to_array().map(f32::to_bits).to_vec();
        for point in &cache.points[..cache.len] {
            bits.extend([point.feature, point.normal.to_bits()]);
            bits.extend(point.tangent.to_array().map(f32::to_bits));
        }
        sample.contacts.push(([pair.0, pair.1], bits));
    }
    controls.walkers.mixed.samples.push(sample);
}

#[test]
fn walking_batch_releases_before_each_slice() {
    for (count, per_slice) in [(1, false), (3, false), (6, false), (1, true), (3, true), (6, true)] {
        for slice in 0..4 {
            let runs = [walking_scene(RunContext::Server), walking_scene(RunContext::Server)];
            for (index, (engine, lua)) in runs.iter().enumerate() {
                {
                    let state = engine.state.borrow();
                    let mut controls = state.humanoids.control.as_ref().unwrap().borrow_mut();
                    // Keep the existing per-row solver the same on both sides.
                    // Compare every emitted row with the older shortcut off,
                    // then compare with normal per-slice selection on both sides.
                    controls.walkers.mixed.enabled = index == 1;
                    controls.walkers.per_slice = per_slice;
                    controls.walkers.mixed.trace = Some(Vec::new());
                }
                run(lua, engine, &format!(r#"{RIG}
                    floor.Size = Vector3.new(512, 1, 512)
                    for i = 1, 5 do
                        local copy = model:Clone()
                        copy:PivotTo(CFrame.new(0, 3.05, i * 9))
                        copy.Parent = workspace
                        copy.Humanoid:Move(Vector3.xAxis)
                    end
                    h:Move(Vector3.xAxis)
                    part(workspace, "Drop", Vector3.one, Vector3.new(0, 600, 80), true)
                    part(workspace, "Contact", Vector3.one, Vector3.new(0, 0.5, 65), true)
                "#));
            }
            let name = |s| runs[0].0.reflection.name_id(s).unwrap();
            let cf = name("CFrame");
            let velocities = ["Velocity", "RotVelocity", "AssemblyLinearVelocity", "AssemblyAngularVelocity"].map(name);
            for frame in 1..=86 {
                for (engine, lua) in &runs {
                    engine.state.borrow().humanoids.control.as_ref().unwrap().borrow_mut().walkers.mixed.force =
                        (frame == 26).then_some((slice, count));
                    crate::scheduler::step(lua, engine, None).unwrap();
                }
                let a = runs[0].0.state.borrow();
                let b = runs[1].0.state.borrow();
                let left = a.humanoids.control.as_ref().unwrap().borrow();
                let right = b.humanoids.control.as_ref().unwrap().borrow();
                assert_eq!(left.walkers.mixed.trace.as_ref().unwrap().last_chunk::<4>(), right.walkers.mixed.trace.as_ref().unwrap().last_chunk::<4>(), "frame {frame}");
                if frame == 26 {
                    assert_eq!(right.walkers.mixed.released, count,
                        "slice {slice}, {} candidates, {} obstacles, {} awake", right.walkers.mixed.regions.len(),
                        right.walkers.mixed.obstacles.len(), b.physics.as_ref().unwrap().bodies.awake.len());
                    assert_eq!(right.walkers.mixed.samples.len(), 4 - slice);
                    assert_eq!(left.walkers.mixed.samples, right.walkers.mixed.samples, "slice {slice}");
                }
                let (l, r) = (&a.physics.as_ref().unwrap().bodies, &b.physics.as_ref().unwrap().bodies);
                for i in 0..l.pos.len() {
                    assert_eq!(BodyState::read(l, i).bits(), BodyState::read(r, i).bits(), "frame {frame}, body {i}");
                    assert_eq!(l.meta[i].support, r.meta[i].support);
                }
                for (x, y) in left.rigs.iter().zip(&right.rigs) {
                    assert_eq!(x.turning.snapshot(), y.turning.snapshot());
                    assert_eq!(x.support_speed.map(f32::to_bits), y.support_speed.map(f32::to_bits));
                }
                for &part in &l.parts {
                    let pose = |s: &State| s.dom.part_frame(part, cf).to_cols_array().map(f32::to_bits);
                    assert_eq!(pose(&a), pose(&b));
                    for property in velocities {
                        let bits = |s: &State| match s.dom.raw_get(part, property) {
                            Some(Value::Vector3(v)) => Some([v.x, v.y, v.z].map(f32::to_bits)),
                            _ => None,
                        };
                        assert_eq!(bits(&a), bits(&b));
                    }
                }
            }
        }
    }
}

#[test]
fn walking_batch_regathers_on_rider_and_piece_escapes() {
    check_regathers(false);
    check_regathers(true);
}

fn check_regathers(per_slice: bool) {
    // (the escapes are the mixed path's own: its scene of loose pieces among the riders would leave its frames ordinary, R_ENGINE_WALK_MIXED_CROWDED)
    let job = crate::env_track::Job::new([("R_ENGINE_WALK_MIXED_CROWDED", Some("0"))]).unwrap();
    let _here = crate::env_track::enter(Some(job));
    let runs = [walking_scene(RunContext::Server), walking_scene(RunContext::Server)];
    for (index, (engine, lua)) in runs.iter().enumerate() {
        {
            let state = engine.state.borrow();
            let mut controls = state.humanoids.control.as_ref().unwrap().borrow_mut();
            // Compare with ordinary rows and with the landed slice path.
            controls.walkers.enabled = per_slice || index == 1;
            controls.walkers.per_slice = per_slice;
            controls.walkers.mixed.enabled = index == 1;
            controls.walkers.mixed.trace = Some(Vec::new());
        }
        let stepping = engine.reflection.name_id("PhysicsSteppingMethod").unwrap();
        let fixed = engine.reflection.enum_item("PhysicsSteppingMethod", "Fixed").unwrap();
        engine.state.borrow_mut().dom.exchange(engine.world().workspace, stepping, Value::EnumItem(fixed));
        run(lua, engine, &format!(r#"{RIG}
            floor.Size = Vector3.new(512, 1, 512)
            h:Move(Vector3.xAxis)
            part(workspace, "Drop", Vector3.one, Vector3.new(0, 1000, 80), true)
            for i = 1, 8 do
                local ball = part(workspace, "Ball", Vector3.one, Vector3.new(0, 12 + i * 5, i * 6), true)
                ball.Shape = Enum.PartType.Ball
                ball.CustomPhysicalProperties = PhysicalProperties.new(1, 0.1, 0.95)
            end
        "#));
    }
    let mut cases = [0; 4];
    let mut previous = 0;
    for frame in 1..=144 {
        for (engine, lua) in &runs { crate::scheduler::step(lua, engine, None).unwrap(); }
        let a = runs[0].0.state.borrow();
        let b = runs[1].0.state.borrow();
        let left = a.humanoids.control.as_ref().unwrap().borrow();
        let right = b.humanoids.control.as_ref().unwrap().borrow();
        let l = left.walkers.mixed.trace.as_ref().unwrap().last_chunk::<4>();
        let r = right.walkers.mixed.trace.as_ref().unwrap().last_chunk::<4>();
        assert_eq!(l, r, "frame {frame}");
        if right.walkers.full_ticks > previous && let Some(ticks) = r {
            previous = right.walkers.full_ticks;
            for t in ticks {
                cases[t.rider as usize + 2 * t.piece as usize] += 1;
            }
        }
    }
    assert!(cases[1..].iter().all(|n| *n != 0), "escape cases {cases:?}");
}

#[test]
fn walking_batch_rejects_an_incoming_sweep_before_predicting() {
    let runs = [walking_scene(RunContext::Server), walking_scene(RunContext::Server)];
    for (index, (engine, lua)) in runs.iter().enumerate() {
        let handle = engine.state.borrow().humanoids.control.clone().unwrap();
        handle.borrow_mut().walkers.mixed.enabled = index == 1;
        run(lua, engine, &format!(r#"{RIG}
            floor.Size = Vector3.new(512, 1, 512)
            for i = 1, 5 do
                local copy = model:Clone()
                copy:PivotTo(CFrame.new(0, 3.05, i * 9))
                copy.Parent = workspace
                copy.Humanoid:Move(Vector3.xAxis)
            end
            h:Move(Vector3.xAxis)
            -- The beam passes above all six riders. Its falling body is
            -- initially clear, but its horizontal sweep crosses every sensor.
            local beam = part(workspace, "Beam", Vector3.new(64, 1, 54), Vector3.new(0, 600, -80), true)
            beam.AssemblyLinearVelocity = Vector3.zAxis * 180
        "#));
    }
    let mut before = 0;
    let mut held = 0;
    let mut rejected = false;
    for frame in 1..=100 {
        for (engine, lua) in &runs { crate::scheduler::step(lua, engine, None).unwrap(); }
        let a = runs[0].0.state.borrow();
        let b = runs[1].0.state.borrow();
        let controls = b.humanoids.control.as_ref().unwrap().borrow();
        let walkers = &controls.walkers;
        if walkers.mixed.screened - before == 6 {
            assert_eq!(walkers.full_ticks, held);
            rejected = true;
        }
        before = walkers.mixed.screened;
        held = walkers.full_ticks;
        let left = &a.physics.as_ref().unwrap().bodies;
        let right = &b.physics.as_ref().unwrap().bodies;
        for i in 0..left.pos.len() {
            assert_eq!(BodyState::read(left, i).bits(), BodyState::read(right, i).bits(), "frame {frame}, body {i}");
            assert_eq!(left.meta[i].support, right.meta[i].support);
        }
    }
    assert!(rejected && held > 0);
}
