use super::{Pair, Rows};
use super::distance::{idle_limit, upper_stop};

/// The Next Generation rope rule of a chain under load (CONSTRAINTS-B-O, Studio 0.749): the position stage targets 0.7 of
/// the excess at the rope's own PenaltyScaling 20 and, once the rope pulls, adds its curvature like a rod; the
/// velocity-stage penalty carries no lagged force (`nextgen`). R_ENGINE_ROPE_CHAIN=0 restores the earlier fit (the whole
/// excess at PenaltyScaling 2 with no curvature, penalty raised by the lagged force).
/// Whether NextGen keeps a row for a slack rope, as it does for an inactive limit (`idle_limit`): a fixed zero impulse
/// that moves nothing, one constraint with one linear row in the trace. Studio 0.749 nextgen-edge2/startup-slack-to-taut
/// solves its slack rope's island from f1 (1 constraint, 1 linear row, 0 unilateral) where r-engine first solved it at f12, and
/// nextgen-mech-games/bridge-hanger-loss counts all 46 ropes at solve 0 (70 constraints) where r-engine, with 16 ropes born at
/// their Length a rounding short, counted 54. R_ENGINE_IDLE_ROPE_ROWS=0 drops the row again.
pub fn idle_ropes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_IDLE_ROPE_ROWS, &ON, |value| value != Some("0"))
}

pub fn chain_rule() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ROPE_CHAIN, &ON, |value| value != Some("0"))
}

/// A passive rope that pulled nothing on the previous step solves its velocity row linear, without the second-order
/// distance geometry a rod and a pulling rope take (`nextgen`). R_ENGINE_ROPE_FRESH_LINEAR=0 gives it that geometry from its
/// first step again.
pub fn fresh_linear() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ROPE_FRESH_LINEAR, &ON, |v| v != Some("0"))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Winch {
    pub(super) goal: f32,
    pub(super) speed: f32,
    pub(super) force: f32,
    pub(super) response: f32,
}

impl Winch {
    pub fn running(self, length: f32) -> bool { self.speed > 0.0 && self.response > 0.0 && self.goal != length }

    fn gain(self, dt: f32) -> f32 {
        // At response 45 the two 0.749 slack-winch takes give 4.654/s
        // close to target at 60 Hz. At the speed cap the bound moves v*h.
        let r = self.response;
        (r / (3.999246 / (r * dt) + 4.03376 + 0.54 * r * (dt - 1.0 / 240.0).max(0.0))).min(dt.recip())
    }

    pub fn advance(self, length: &mut f32, dt: f32) -> f32 {
        let error = self.goal - *length;
        let speed = (self.gain(dt) * error).clamp(-self.speed, self.speed);
        *length += (speed * dt).clamp(error.min(0.0), error.max(0.0));
        speed
    }

    pub fn pulls(self) -> bool { self.force > 0.0 }
}

pub(super) fn emit(pair: &Pair, rows: &mut Rows<'_>, limit: f32, restitution: f32, winch: Option<Winch>, winch_speed: f32) {
    let Some((length, axis)) = pair.length_axis() else { return };
    if length < limit {
        // Studio 0.749 keeps a slack rope's row, idle until it pulls (`idle_ropes_on`): nextgen-edge2/startup-slack-to-taut
        // matches on all 45 solves, nextgen-mech-games/bridge-hanger-loss on f1 solve 0, and machines/rotor-pendulum keeps
        // its island whole when the rope slackens. A slack rope now joins its island, so the island is solved at its own
        // rate where r-engine skipped it before. A winch that isn't pulling (below) and coincident ends (no axis, above) are
        // unmeasured and push no row, as before.
        if pair.next_generation && idle_ropes_on() { rows.push(idle_limit(pair.point(axis), 0)); }
        return;
    }
    let mut row = pair.point(axis);
    row.warm_start_normal = true;
    if let Some(motor) = winch {
        if !motor.pulls() { return; }
        // In the 0.749 slack-winch free pairs, the residual speed after
        // a catch is (250/251)^27 / 251 times the previous speed change.
        let target = (winch_speed + motor.gain(pair.dt) * (limit - length)).max(-motor.speed);
        row = upper_stop(row, 0.0, target);
        row.max_impulse = motor.force * pair.dt;
        row.error = None;
    } else {
        // In rope-catch, either density removed 20/21 of the outward speed
        // on the first passive velocity iteration, beginning at contact.
        row.penalty_scale = Some(20.0);
        let target = -restitution * pair.velocity(&row).max(0.0);
        let excess = (length - limit - 0.05).max(0.0);
        if chain_rule() {
            // The position stage targets 0.7 of the excess over the allowance at PenaltyScaling 20 on the m^0.3 weights,
            // like a spring's travel stop. Studio's solver trace of zero-gravity ropes born stretched 0.1 and 0.2 past
            // L + 0.05 (probe-rope-pos, residue 2) logs a position-stage feasibility of 0.07 and 0.14, and one pass
            // moves a lone 0.216 cube 0.0666666 (0.7·20/21, the 2/3 measured before), an anchored equal-mass pair
            // 0.119087 (0.1191 from the 2x2 solve) and a 1000:1 pair 0.0748687 (0.07484), leaving 0.0119087 and 0.0334787
            // on the worst row (0.0119, 0.03349). In nextgen-mech/cable-12-load-1000 the first position step logs
            // feasibility 0.0029675 against an excess of 0.0042393.
            row = upper_stop(row, 0.7 * excess, target);
            // The rod's curvature k·|C|·∇²|p1 − p0| as well, on a rope that pulled on the previous step (`nextgen` drops it
            // from one that didn't). Studio 0.749 nextgen-mech/cable-12-load-1000 (residue 2): with it the 1000:1 load
            // follows Studio's rebound within 0.04 stud through frame 30, 4.8 stud off without.
            if pair.next_generation {
                row.position_arm = Some(pair.arms());
                row.position_span = Some(length * axis);
            }
        } else {
            row = upper_stop(row, excess, target);
            // The position iteration removes 2/3 of the excess over the allowance.
            row.position_penalty_scale = Some(2.0);
        }
        // Studio 0.749 rope-length-during-fall recovers 4.24685 studs
        // across four fine solves after the bound changes from 30 to 8.
        row.position_cap = Some(f32::INFINITY);
    }
    rows.push(row);
}
