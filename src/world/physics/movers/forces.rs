use glam::Vec3;
use super::super::rows::Row;
use super::axes::{At, Axes, Frame, Pair};
use super::{Kind, properties::Props};

pub(super) enum Force {
    Vector { force: Vec3, frame: Frame, centre: bool },
    Torque { torque: Vec3, frame: Frame },
    Line { magnitude: f32, inverse_square: bool, max: f32, centre: bool, reaction: bool },
    Thrust { force: Vec3, location: Vec3 },
}

impl Force {
    pub fn read(kind: Kind, p: &Props<'_>) -> Self {
        let k = p.k;
        match kind {
            Kind::BodyForce => Self::Vector { force: p.vector(k.force), frame: Frame::World, centre: true },
            Kind::VectorForce => Self::Vector { force: p.vector(k.force), frame: p.frame(k.relative), centre: p.boolean(k.centre) },
            Kind::Torque => Self::Torque { torque: p.vector(k.torque), frame: p.frame(k.relative) },
            Kind::LineForce => Self::Line { magnitude: p.number(k.magnitude), inverse_square: p.boolean(k.inverse_square),
                max: p.number(k.max_force).max(0.0), centre: p.boolean(k.centre), reaction: p.boolean(k.reaction_force) },
            Kind::BodyThrust => Self::Thrust { force: p.vector(k.force), location: p.vector(k.location) },
            _ => unreachable!(),
        }
    }

    pub fn emit(&self, rows: &mut Vec<Row>, mut pair: Pair, dt: f32) {
        // Studio 0.747 applied-forces/legacy-movers: 16 on mass 8 gave 2 studs/s²; a one-stud
        // lever gave 3 rad/s². VectorForce rotates the command through RelativeTo; BodyForce is world-space.
        let (vector, mode, reaction) = match *self {
            Self::Vector { force, frame, centre } => (frame.basis(pair) * force, if centre { At::Centre } else { At::Points }, false),
            Self::Torque { torque, frame } => (frame.basis(pair) * torque, At::Angular, false),
            Self::Thrust { force, location } => {
                let pose = pair.driven.pose;
                pair.driven.pose.pos += pose.rot * location;
                (pose.rot * force, At::Points, false)
            }
            Self::Line { magnitude, inverse_square, max, centre, reaction } => {
                let Some(b) = pair.reference else { return };
                // Both reaction-offsets takes used the driven COM for the force direction and kept
                // Attachment1 as the reaction point. The 22 nominal steps had 0.000012 force RMS.
                if centre { pair.driven.pose.pos = pair.driven.centre; }
                let delta = b.pose.pos - pair.driven.pose.pos;
                let r2 = delta.length_squared();
                if !(r2 > 0.0 && r2.is_finite()) { return; }
                // applied-forces: constant 16 ignored MaxForce 8; inverse 128 at 4 and 8 studs
                // gave 8 and 2 force units, and a cap of 4 halved the nearer acceleration.
                let signed = if inverse_square { (magnitude / r2).clamp(-max, max) } else { magnitude };
                (delta * (signed / r2.sqrt()), At::Points, reaction)
            }
        };
        Axes { pair, at: mode, reaction }.apply_force(rows, vector * dt);
    }
}
