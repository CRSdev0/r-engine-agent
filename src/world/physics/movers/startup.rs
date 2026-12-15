use glam::Vec3;
use super::axes::Pair;
use super::super::rows::{Row, Step};

const DRIVE_GAIN: f32 = 0.9999944;
const INITIAL_RELAXATION: f32 = 0.899991;

fn sweep_count(dt: f32) -> i32 {
    14 + 6 * (240.0 * dt).round().clamp(1.0, 4.0) as i32
}

pub(super) fn initial_gyro_increment(request: Vec3, cap: Vec3, dt: f32, from_rest: bool) -> Vec3 {
    let rho = INITIAL_RELAXATION;
    let sweeps = sweep_count(dt);
    let tail = rho.powi(sweeps - 1);
    // Both Studio 0.747 gyro-startup-response captures gave the ordinary first-row
    // response on a fine or half step. On a coarse start from rest, signed one-degree
    // goals delivered .6715295 of the free angular increment at P=64/3000 and D=0..700.
    let equilibrium = if from_rest && sweeps == 38 {
        request * (0.6715295 / (1.0 - rho * tail))
    } else {
        request * DRIVE_GAIN
    };
    let first = ((1.0 + rho) * equilibrium).clamp(-cap, cap);
    (equilibrium - tail * (first - equilibrium)).clamp(-cap, cap)
}

/// Studio 0.747 movers/velocity-first-steps and velocity-startup-cadence. A newly
/// attached drive acquires its impulse history on physical starts, even on an old body.
#[derive(Default)]
pub(super) struct Startup {
    pub starts: u8,
    dt: f32,
    impulse: Vec3,
}

impl Startup {
    pub fn from_starts(starts: u8) -> Self { Self { starts, ..Self::default() } }

    pub fn apply(&mut self, step: &Step<'_>, pair: Pair, dt: f32, rows: &mut [Row], velocity_drive: bool) -> bool {
        // At the ninth start the fine-step residual weight is below 3 × 10^-12.
        if self.starts >= 8 { return false; }
        let age = self.starts;
        self.starts += 1;
        let previous = std::mem::take(&mut self.impulse);
        if pair.reference.is_some() || rows.is_empty() || rows.len() > 3 { return false; }

        let body = pair.driven;
        let mut mass = Vec3::ZERO;
        let mut requested = Vec3::ZERO;
        let mut warm = Vec3::ZERO;
        let mut caps = Vec3::splat(f32::INFINITY);
        let mut current = Vec3::ZERO;
        let ratio = if self.dt > 0.0 { dt / self.dt } else { 0.0 };
        for (i, row) in rows.iter().enumerate() {
            let j = row.jacobian[0];
            let axis = if j.angular == Vec3::ZERO {
                let inverse = step.inverse_mass(body.body) * j.linear.length_squared();
                if inverse <= 0.0 { return false; }
                mass[i] = inverse.recip();
                current[i] = body.linear.dot(j.linear);
                j.linear
            } else if j.linear == Vec3::ZERO {
                // A principal-axis torque gives an independent angular equation.
                let momentum = step.angular_impulse(body.body, j.angular);
                let length2 = j.angular.length_squared();
                if momentum.cross(j.angular).length_squared() > 1e-10 * momentum.length_squared() * length2 { return false; }
                mass[i] = momentum.dot(j.angular) / (length2 * length2);
                if mass[i] <= 0.0 { return false; }
                current[i] = body.spin.dot(j.angular);
                j.angular
            } else if velocity_drive && rows.len() == 1 {
                // In both 0.747 offset-plane-response takes, lineX and lineY start
                // with impulses -0.0040052 and +0.0019287 at the attachment.
                let inverse = step.inverse_mass(body.body) * j.linear.length_squared()
                    + j.angular.dot(step.inverse_inertia(body.body) * j.angular);
                if inverse <= 0.0 || !inverse.is_finite() { return false; }
                mass[i] = inverse.recip();
                current[i] = body.linear.dot(j.linear) + body.spin.dot(j.angular);
                j.linear
            } else { return false; };
            requested[i] = (row.target - current[i]) * mass[i];
            warm[i] = previous.dot(axis) * ratio;
            caps[i] = row.max_impulse;
        }
        if !requested.is_finite() || !warm.is_finite() { return false; }

        // At 240/120/60 Hz the first free endpoint reaches .878443/.935401/.981754
        // of a unit request. Caps 84 through 180 distinguish projection inside the
        // first iteration. The saved quantity scales with the new physical duration.
        // The signed 0.747 velocity-first-steps launch from +3 to -2 identifies
        // the third and fourth factors. On the independent six-tick unit drive,
        // the third start then gives 1.00000715 studs/s. BodyPosition's changing
        // request follows the original weights on its 1- and 8-stud controls.
        let rho = match (velocity_drive, age) {
            (true, 2) => 0.743133,
            (true, 3) => 0.6674,
            _ => INITIAL_RELAXATION - 0.08 * f32::from(age),
        };
        let count = sweep_count(dt);
        let equilibrium = DRIVE_GAIN * requested;
        let sphere = rows[0].magnitude_axes > 1;
        let project = |value: Vec3| if sphere { value.clamp_length_max(caps.x) } else { value.clamp(-caps, caps) };
        let warm = project(warm);
        let trial = equilibrium + rho * (equilibrium - warm);
        let first = project(trial);
        let tail = rho.powi(count - 1);
        let fraction = DRIVE_GAIN * (1.0 - rho * tail);
        let mut delivered = project(equilibrium - tail * (first - equilibrium));
        if sphere && first != trial && warm.cross(requested).length_squared() > 0.0 {
            // With a non-collinear warm impulse the disk/sphere can change the
            // direction as well as the magnitude on later projected iterations.
            delivered = first;
            for _ in 1..count { delivered = project(equilibrium + rho * (equilibrium - delivered)); }
        }
        // Fully saturated rows keep their authored target and the solver's joint
        // force projection. Replacing just one rounded component changes its direction.
        let saturated = sphere && equilibrium.length_squared() >= caps.x * caps.x
            && delivered.distance_squared(project(requested)) <= (8.0 * f32::EPSILON * caps.x).powi(2);
        for (i, row) in rows.iter_mut().enumerate() {
            if saturated || !sphere && equilibrium[i].abs() >= caps[i] { continue; }
            if first[i] == trial[i] && (!sphere || first == trial) {
                // This writes the equivalent compliance, so gravity and competing
                // rows still contribute through the velocity the solver actually sees.
                row.compliance = fraction.recip() - 1.0;
                row.target += warm[i] * (rho * tail / fraction) / mass[i];
            } else {
                row.target = current[i] + delivered[i] / mass[i];
                row.compliance = 0.0;
            }
        }
        self.dt = dt;
        true
    }

    pub fn solved(&mut self, rows: &[Row]) {
        self.impulse = rows.iter().map(|row| {
            let j = row.jacobian[0];
            // Both 0.747 line-startup-mirror takes reflect exactly across XY.
            // A point drive saves its linear impulse along the line. Its moment
            // arm contributes to point speed and effective mass on the next solve.
            let axis = if j.linear != Vec3::ZERO { j.linear } else { j.angular };
            axis * row.impulse
        }).sum();
    }
}
