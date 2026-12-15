//! Style transitions: a styled value that changes moves to its new value over a TweenInfo's time, stepped at each style pass.
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2; tools/parity/probes/style_transitions.luau,
//! style_motion.luau, twice on each side; reference/transition-samples.txt):
//!
//! - **Which TweenInfo.** Of the rules that match the instance (or its pseudo-instance), the last in cascade order that names the
//!   property in its transitions; where none names it, the last whose default (`*`) is set. That rule need not be the one whose
//!   value wins (a later rule with no transition taking the value over still moves on the earlier one's). A rule that stops
//!   matching takes its transition with it: the value jumps.
//! - **When.** From the pass that takes the change: there GetStyled still reads the start, and at each pass after it
//!   `start + (end - start) * ease((t - delay) / Time)` (TweenService's easing and interpolation, services/tween.rs), `t` the time since
//!   that pass; DelayTime holds the start that long. RepeatCount and Reverses are ignored (one run of Time). An instance entering
//!   a link's reach takes its values at once; one in reach that a rule starts matching moves from the value it had (the default,
//!   where no rule styled it). A value no rule sets any more moves to the default.
//! - **Time 0 and negative delays** (as CSS transitions; style_timing): Time 0 jumps at the pass that takes the change, whatever
//!   its DelayTime (0.1 held nothing). A negative DelayTime starts the transition that far in: the pass that takes the change
//!   reads `ease(-delay / Time)` (Time 0.2, delay -0.1: 50 % at once, the end 6 frames later), and one of at least Time jumps.
//!   A change while a positive delay runs starts over from the value held (to another value: the new delay and time; back to the
//!   start: nothing moves).
//! - **A change while one runs** (as CSS transitions do): back to where the running one started, it takes the time scaled by how far
//!   the running one had gone (its eased progress: 0.5 back after 6 of 12 frames took 6; Quad Out back after 4 of 12 took 0.111 s
//!   from 0.556), a negative delay scaled the same (Time 0.2, delay -0.1, back after 3 frames from 75 %: 0.15 s from 0.075 s in,
//!   so 37.5 % at once); to any other value, the whole time from where it is (0.5 to 0.75 after 6 frames took 12). The running one
//!   is where the last pass left it.
//! - **Easing:** every EasingStyle TweenInfo takes (Spring and Bezier it refuses) follows TweenService:GetValue each frame, in
//!   each direction. A client's frames are 1/60 s apart to within a few microseconds (a 0.2 s transition's last step falls on
//!   its 13th or 14th frame), so its values match to about 0.003 of the change.
//! - **What does not tween** (text, a bool, an enum) keeps its start until the eased progress passes one half, then takes the end.
//! - Every pass that moves a value fires StyledPropertiesChanged and the property's GetStyledPropertyChangedSignal (style_transitions).
//!
//! Cost: a transition steps only while it runs (the pass's `running` list); a frame with none does no transition work.

use super::codec::Transition;
use crate::{
    ClassId, Engine, InstanceId, NameId, Reflection,
    reflection::EnumItemId,
    scheduler::f32r,
    services::tween::{BlendSpec, EaseDirection, EaseStyle, blend_fast, blend_spec, ease_fast},
    value::Value,
};

/// A rule's transitions as a cascade reads them: by property (its target for the class is read per instance), and its default.
/// Each entry holds its pre-parsed [`Timing`] (`None` when `Time <= 0` or `-delay >= Time`, kept distinct from an absent entry
/// so a later rule's zero-time transition still overrides an earlier rule's).
#[derive(Clone, Debug, Default)]
pub(crate) struct Compiled {
    pub named: Box<[(NameId, Option<Timing>)]>,
    pub default: Option<Option<Timing>>,
}

impl Compiled {
    pub fn is_empty(&self) -> bool {
        self.named.is_empty() && self.default.is_none()
    }
}

/// The timing of a transition, its easing pre-parsed as TweenService reads it
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    pub time: f64,
    pub delay: f64,
    pub style: EaseStyle,
    pub direction: EaseDirection,
}

impl Timing {
    /// A rule's TweenInfo as a transition plays it; None where it plays none: no time (whatever the delay), or a negative delay
    /// that starts it at its end or past it (the value jumps)
    pub fn of(engine: &Engine, transition: &Transition) -> Option<Self> {
        let (time, delay) = (transition.time.max(0.0) as f64, transition.delay as f64);
        if time <= 0.0 || -delay >= time {
            return None;
        }
        let reflection = &engine.reflection;
        let item = |enum_name: &str, value: u32| -> Option<EnumItemId> {
            let id = reflection.enum_id(enum_name)?;
            let found = &reflection.enums[id as usize];
            found.by_value.get(&(value as i64)).copied().or_else(|| found.items.first().copied())
        };
        let style = EaseStyle::from_name(&reflection.enum_item_info(item("EasingStyle", transition.style)?).name);
        let direction = EaseDirection::from_name(&reflection.enum_item_info(item("EasingDirection", transition.direction)?).name);
        Some(Timing { time, delay, style, direction })
    }
}

/// A transition running: what it moves, between which values, how far it has gone
#[derive(Clone, Debug)]
pub(crate) struct Running {
    pub id: InstanceId,
    /// The pseudo-instance's class whose value it moves (None: the instance's own)
    pub pseudo: Option<ClassId>,
    /// The resolved class whose property moves (`pseudo` or the instance's class)
    class: ClassId,
    pub name: NameId,
    /// Pre-resolved interpolation descriptor for `(class, name)` (None: switches at midpoint)
    blend: Option<BlendSpec>,
    pub from: Value,
    /// The end (None: the property's default, where no rule styles it any more)
    pub to: Option<Value>,
    pub timing: Timing,
    /// CSS's reversing-adjusted start value and reversing shortening factor: a change back to `back` shortens the time
    pub back: Value,
    pub shortening: f64,
    /// Its eased progress at the last step (0 at the start)
    pub progress: f64,
    /// TweenService's stepper: the time played and waited, in float32 sums of each step's time, and the pass time last stepped to
    elapsed: f64,
    waited: f64,
    waiting: bool,
    last: f64,
}

impl Running {
    /// A transition of `name` from `from` to `to` (None: the default) starting at the pass at time `now`
    #[allow(clippy::too_many_arguments)]
    pub fn new(reflection: &Reflection, id: InstanceId, pseudo: Option<ClassId>, class: ClassId, name: NameId, from: Value, to: Option<Value>, timing: Timing, now: f64) -> Running {
        let blend = reflection.class_property(class, name).and_then(blend_spec);
        Running {
            id,
            pseudo,
            class,
            name,
            blend,
            back: from.clone(),
            from,
            to,
            timing,
            shortening: 1.0,
            progress: 0.0,
            elapsed: head_start(timing.delay),
            waited: 0.0,
            waiting: timing.delay > 0.0,
            last: now,
        }
    }

    /// Steps it to the pass at time `now` as TweenService steps a tween (services/tween.rs: each step's time added in float32; the
    /// step that ends the delay plays nothing): its value then, and whether it has ended
    #[inline]
    pub fn step(&mut self, state: &crate::State, now: f64) -> (Value, bool) {
        let delta = f32r(now - self.last);
        self.last = now;
        if self.waiting {
            self.waited = f32r(self.waited + delta);
            if self.waited >= self.timing.delay {
                self.waiting = false;
            }
            return (self.from.clone(), false);
        }
        self.elapsed = f32r(self.elapsed + delta);
        let to_ref: &Value = match &self.to {
            Some(value) => value,
            None => state.dom.defaults.get(self.class, self.name).unwrap_or(&Value::Nil),
        };
        if self.timing.time <= 0.0 || self.elapsed >= self.timing.time {
            self.progress = 1.0;
            return (to_ref.clone(), true);
        }
        let alpha = f32r(self.elapsed / self.timing.time);
        let eased = ease_fast(alpha, self.timing.style, self.timing.direction);
        self.progress = eased;
        let value = match self.blend {
            Some(spec) => blend_fast(spec, &self.from, to_ref, eased),
            // (switched past the middle: measured for a TextLabel's Text and Visible over 12 frames, the end at the 7th)
            None if eased > 0.5 => to_ref.clone(),
            None => self.from.clone(),
        };
        (value, false)
    }

    /// With a negative delay, what it shows at the pass that starts it (CSS's: so far in) and whether it has ended there: `step`'s
    /// end at the time it starts from (a copy: `step` sharing one body with it made a running transition's step dearer)
    pub fn head(&mut self, state: &crate::State) -> (Value, bool) {
        let to_ref: &Value = match &self.to {
            Some(value) => value,
            None => state.dom.defaults.get(self.class, self.name).unwrap_or(&Value::Nil),
        };
        if self.timing.time <= 0.0 || self.elapsed >= self.timing.time {
            self.progress = 1.0;
            return (to_ref.clone(), true);
        }
        let alpha = f32r(self.elapsed / self.timing.time);
        let eased = ease_fast(alpha, self.timing.style, self.timing.direction);
        self.progress = eased;
        let value = match self.blend {
            Some(spec) => blend_fast(spec, &self.from, to_ref, eased),
            None if eased > 0.5 => to_ref.clone(),
            None => self.from.clone(),
        };
        (value, false)
    }

    /// The transition a change to `to` (`end_now` its value) starts while this one runs, from `current` at the pass at `now`
    /// (CSS's reversal rule: back to where this one started, the time scaled by how far it has gone)
    pub fn retarget(&self, current: Value, to: Option<Value>, end_now: &Value, mut timing: Timing, now: f64) -> Running {
        let reversed = end_now.same(&self.back);
        let (back, shortening) = if reversed {
            let shortening = (self.progress * self.shortening + 1.0 - self.shortening).abs().clamp(0.0, 1.0);
            timing.time = f32r(timing.time * shortening);
            if timing.delay < 0.0 {
                timing.delay *= shortening;
            }
            (self.to.clone().unwrap_or_else(|| end_now.clone()), shortening)
        } else {
            (current.clone(), 1.0)
        };
        Running {
            id: self.id,
            pseudo: self.pseudo,
            class: self.class,
            name: self.name,
            blend: self.blend,
            back,
            from: current,
            to,
            timing,
            shortening,
            progress: 0.0,
            elapsed: head_start(timing.delay),
            waited: 0.0,
            waiting: timing.delay > 0.0,
            last: now,
        }
    }
}

/// How far in a transition starts: a negative delay's length (CSS's), else nothing
#[inline]
fn head_start(delay: f64) -> f64 {
    if delay < 0.0 { f32r(-delay) } else { 0.0 }
}

/// The timing that moves property `name` of an instance of `class` matched by `rules` (in cascade order): the last that names
/// it, else the last default
pub(crate) fn pick<'a>(names: impl DoubleEndedIterator<Item = &'a Compiled> + Clone, target: impl Fn(NameId) -> Option<NameId>, name: NameId) -> Option<Timing> {
    for rule in names.clone().rev() {
        if let Some((_, timing)) = rule.named.iter().find(|(held, _)| target(*held) == Some(name)) {
            return *timing;
        }
    }
    names.rev().find_map(|rule| rule.default).flatten()
}
