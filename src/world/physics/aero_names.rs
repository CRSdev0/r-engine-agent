//! Property names that switch and tune aerodynamics (world/aero.rs).

use crate::{InstanceId, NameId, Reflection, State, reflection::EnumItemId};
use crate::world::{aero::Air, frame::vector_of};

#[derive(Clone, Copy)]
pub(super) struct Fluid {
    /// Workspace.FluidForces and its Experimental item.
    mode: Option<(NameId, EnumItemId)>,
    density: Option<NameId>,
    wind: Option<NameId>,
    /// BasePart.EnableFluidForces (default true).
    enable: Option<NameId>,
}

impl Fluid {
    pub fn resolve(r: &Reflection) -> Self {
        Self { mode: r.name_id("FluidForces").zip(r.enum_item("FluidForces", "Experimental")), density: r.name_id("AirDensity"),
            wind: r.name_id("GlobalWind"), enable: r.name_id("EnableFluidForces") }
    }

    /// Whether `world` simulates fluid forces (and R_ENGINE_AERO is not 0).
    pub fn active(&self, state: &State, world: InstanceId) -> bool {
        crate::world::aero::enabled() && self.mode.is_some_and(|(name, on)| state.dom.raw_get(world, name).and_then(crate::value::Value::as_enum) == Some(on))
    }

    pub fn air(&self, state: &State, workspace: InstanceId) -> Option<Air> {
        if !self.active(state, workspace) { return None; }
        let density = self.density.and_then(|name| state.dom.number(workspace, name)).map_or(0.0012, |d| d as f32);
        let wind = self.wind.and_then(|name| state.dom.raw_get(workspace, name)).and_then(vector_of).unwrap_or_default();
        Some(Air { density, wind })
    }

    pub fn part_enabled(&self, state: &State, part: InstanceId) -> bool {
        self.enable.and_then(|name| state.dom.boolean(part, name)) != Some(false)
    }
}
