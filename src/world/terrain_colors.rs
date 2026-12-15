//! `Terrain:GetMaterialColor` and `SetMaterialColor`: the terrain materials' colours, kept as a place file holds them in the hidden
//! property `MaterialColors` (6 bytes that mean nothing, then red, green and blue for each of 21 materials), so a place's own
//! colours, a loopback client's copy and what is written back out are one value. Without it, Roblox's defaults.
//!
//! Measured in Studio 0.747, a playing client and its server alike, two captures of each (tools/parity/probes/
//! terrain_material_colors.luau, loopback/terrain_material_colors_place.luau):
//! - The 21 materials have a colour, each a byte per channel read back as `byte / 255`; Air and Water raise "Unsupported terrain
//!   material", every other Material "Invalid terrain material". The arguments are cast as a client casts them (lua/arguments.rs
//!   CHECKED_EMULATED: an item's name or value names it, the colour is cast before the material).
//! - A written channel keeps the low 8 bits of `floor(c * 256)`, at most 255 (0.5 keeps 128, 10.5 / 255 keeps 10, 0.998 and 2
//!   keep 255, -1 keeps 0, -0.001 keeps 255); an infinite, NaN or huge channel keeps 0, as an integer conversion that fails does.
//! - A write fires no Changed, and no script reads MaterialColors ("is not a valid member"). A place's colours are both sides'; a
//!   server's write reaches its clients.
use std::{rc::Rc, str::FromStr};

use mlua::prelude::*;
use rbx_dom_weak::types::{Color3, Color3uint8, MaterialColors, TerrainMaterials};
use rustc_hash::FxHashMap;

use super::terrain::MATERIALS;
use crate::{
    Engine, InstanceId, NameId, instance as core,
    lua::{Args, Flow, convert, none, raise, values},
    reflection::EnumItemId,
    services::MethodFn,
    value::{Str, Value},
};

struct Colors {
    /// The hidden property
    property: NameId,
    /// The terrain materials, each with its colour's place (None: Air and Water, which have none)
    materials: FxHashMap<EnumItemId, Option<TerrainMaterials>>,
}

impl Colors {
    fn of(engine: &Engine) -> Option<Colors> {
        let reflection = &engine.reflection;
        let materials = MATERIALS.iter().filter_map(|name| Some((reflection.enum_item("Material", name)?, TerrainMaterials::from_str(name).ok()))).collect();
        Some(Colors { property: reflection.name_id("MaterialColors")?, materials })
    }

    /// The material an argument names: an item, its name or its value (cast before: lua/arguments.rs CHECKED_EMULATED)
    fn material(&self, lua: &Lua, engine: &Engine, args: &Args) -> Result<TerrainMaterials, Flow> {
        let item = engine.reflection.enum_id("Material").and_then(|id| convert::coerce_enum_arg(lua, engine, id, args.get(1)));
        let Some(item) = item else { return raise("Argument 1 missing or nil") };
        match self.materials.get(&item) {
            Some(&Some(material)) => Ok(material),
            Some(None) => raise("Unsupported terrain material"),
            None => raise("Invalid terrain material"),
        }
    }

    fn read(&self, engine: &Engine, terrain: InstanceId) -> MaterialColors {
        match engine.state.borrow().dom.raw_get(terrain, self.property) {
            Some(Value::String(bytes)) => MaterialColors::decode(bytes.as_bytes()).unwrap_or_default(),
            _ => MaterialColors::new(),
        }
    }
}

/// The colour an argument gives (cast before: lua/arguments.rs CHECKED_EMULATED): a Color3, or text a client takes for one, three
/// numbers between commas or semicolons, each read as C's strtod reads its part's start ("1, 2, 3" keeps 255, 255, 255, measured),
/// or six hex digits after "#" or "0x" (not measured: each pair a byte)
fn color(args: &Args) -> Result<Color3, Flow> {
    let value = args.get(2);
    if let Value::Color3(color) = convert::from_lua(value) {
        return Ok(color);
    }
    let LuaValue::String(text) = value else { return raise("Argument 2 missing or nil") };
    let text = text.as_bytes();
    let hex = text.strip_prefix(b"#").or_else(|| text.strip_prefix(b"0x")).filter(|digits| digits.len() == 6);
    if let Some(digits) = hex {
        let byte = |at: usize| std::str::from_utf8(&digits[at..at + 2]).ok().and_then(|pair| u8::from_str_radix(pair, 16).ok()).unwrap_or(0);
        return Ok(Color3::from(Color3uint8::new(byte(0), byte(2), byte(4))));
    }
    let mut parts = text.split(|byte| matches!(byte, b',' | b';')).map(|part| {
        let read = &part[..crate::lua::arguments::number_length(part)];
        std::str::from_utf8(read).ok().and_then(|read| read.trim().parse::<f32>().ok()).unwrap_or(0.0)
    });
    let mut next = || parts.next().unwrap_or(0.0);
    Ok(Color3::new(next(), next(), next()))
}

/// A colour's channel as the byte that is kept: `floor(c * 256)` as a 32-bit integer (i32::MIN where it is none: infinite, NaN,
/// 1e10), at most 255, its low 8 bits (measured: 2 keeps 255, -1 keeps 0, -0.001 keeps 255, inf and 1e10 keep 0)
fn byte(channel: f32) -> u8 {
    let scaled = (channel * 256.0).floor();
    let whole = if (-2147483648.0..2147483648.0).contains(&scaled) { scaled as i32 } else { i32::MIN };
    whole.min(255) as u8
}

pub fn install(engine: &Rc<Engine>) {
    let (Some(terrain), Some(colors)) = (engine.reflection.class_id("Terrain"), Colors::of(engine)) else { return };
    let colors = Rc::new(colors);
    let get: MethodFn = {
        let colors = colors.clone();
        Rc::new(move |lua, engine, id, args| {
            let material = colors.material(lua, engine, args)?;
            let color = colors.read(engine, id).get_color(material);
            Ok(values([convert::to_lua(lua, engine, &Value::Color3(Color3::from(color)))?]))
        })
    };
    let set: MethodFn = Rc::new(move |lua, engine, id, args| {
        let material = colors.material(lua, engine, args)?;
        let color = color(args)?;
        let mut all = colors.read(engine, id);
        all.set_color(material, Color3uint8::new(byte(color.r), byte(color.g), byte(color.b)));
        let hooks = engine.hooks.borrow();
        let mut state = engine.state.borrow_mut();
        core::raw_set_unsignalled(&mut state, &engine.reflection, &hooks, id, colors.property, Value::String(Str::new(&all.encode())));
        Ok(none())
    });
    let mut behaviors = engine.behaviors.borrow_mut();
    for (member, function) in [("GetMaterialColor", get), ("SetMaterialColor", set)] {
        if let Some(name) = engine.reflection.name_id(member) {
            behaviors.add_method(terrain, name, function);
        }
    }
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use super::*;
    use crate::{Options, mount::ProjectSpec};

    /// tools/parity/probes/terrain_material_colors.luau holds every material's answer; these are the rules.
    #[test]
    fn a_terrain_material_has_a_color_and_every_other_raises() {
        let (lua, engine) = super::super::tests::start();
        super::super::tests::run(
            &lua,
            &engine,
            r##"
            local Terrain = workspace.Terrain
            local Colored = {}
            for _, Material in Enum.Material:GetEnumItems() do
                local Ok, Result = pcall(Terrain.GetMaterialColor, Terrain, Material)
                if Ok then
                    assert(typeof(Result) == "Color3")
                    table.insert(Colored, Material.Name)
                else
                    assert(Result == "Invalid terrain material" or Result == "Unsupported terrain material", Result)
                end
            end
            assert(#Colored == 21, table.concat(Colored, " "))
            local Grass, Mud = Enum.Material.Grass, Enum.Material.Mud
            assert(Terrain:GetMaterialColor(Grass) == Color3.fromRGB(106, 127, 63))
            Terrain:SetMaterialColor(Grass, Color3.fromRGB(10, 20, 30))
            assert(Terrain:GetMaterialColor(Grass) == Color3.fromRGB(10, 20, 30))
            assert(Terrain:GetMaterialColor(Mud) == Color3.fromRGB(58, 46, 36))
            for Name, Expected in { Plastic = "Invalid", Air = "Unsupported", Water = "Unsupported" } do
                local Ok, Message = pcall(Terrain.SetMaterialColor, Terrain, Enum.Material[Name], Color3.new())
                assert(not Ok and Message == `{Expected} terrain material`, Message)
            end
            local function Kept(Color)
                Terrain:SetMaterialColor(Grass, Color)
                local Read = Terrain:GetMaterialColor(Grass)
                return `{math.round(Read.R * 255)} {math.round(Read.G * 255)} {math.round(Read.B * 255)}`
            end
            assert(Kept(Color3.new(0.5, 0.1234, 0.999)) == "128 31 255")
            assert(Kept(Color3.new(10.5 / 255, 11.5 / 255, 12.49 / 255)) == "10 11 12")
            assert(Kept(Color3.new(2, -1, 1.001)) == "255 0 255")
            assert(Kept(Color3.new(math.huge, -math.huge, 0 / 0)) == "0 0 0")
            assert(Kept(Color3.new(1e10, -0.001, 1 / 256)) == "0 255 1")
            -- an item's name and value; text for a colour
            Terrain:SetMaterialColor("Grass", "0.25, 0.5; 2")
            assert(Terrain:GetMaterialColor(1280) == Color3.fromRGB(64, 128, 255))
            Terrain:SetMaterialColor(Grass, "#0a141e")
            assert(Terrain:GetMaterialColor(Grass) == Color3.fromRGB(10, 20, 30))
            local Ok, Message = pcall(Terrain.GetMaterialColor, Terrain, 256)
            assert(not Ok and Message == "Invalid terrain material", Message)
            "##,
        );
    }

    fn own_colors() -> MaterialColors {
        let mut colors = MaterialColors::new();
        colors.set_color(TerrainMaterials::Grass, Color3uint8::new(10, 20, 30));
        colors.set_color(TerrainMaterials::Pavement, Color3uint8::new(1, 2, 3));
        colors
    }

    /// A binary and an XML place's MaterialColors are the colours scripts read, with the rest at Roblox's defaults.
    #[test]
    fn a_places_colors_are_the_terrains() {
        let mut tree = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = tree.insert(tree.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        tree.insert(workspace, InstanceBuilder::new("Terrain").with_name("Terrain").with_property("MaterialColors", own_colors()));
        let dir = std::env::temp_dir().join(format!("r-engine-terrain-colors-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".cache")).unwrap();
        let (mut binary, mut xml) = (Vec::new(), Vec::new());
        rbx_binary::to_writer(&mut binary, &tree, tree.root().children()).unwrap();
        rbx_xml::to_writer_default(&mut xml, &tree, tree.root().children()).unwrap();
        for (file, bytes) in [("place.rbxl", binary), ("place.rbxlx", xml)] {
            let place = dir.join(file);
            std::fs::write(&place, bytes).unwrap();
            let engine = Engine::new(Options { repo: dir.clone(), ..Options::default() }).unwrap();
            let spec = ProjectSpec { snapshots: vec![place.to_string_lossy().replace('\\', "/")], ..ProjectSpec::default() };
            let emulator = crate::Emulator::start(engine, &spec).unwrap();
            let call = emulator
                .run(
                    "Colors",
                    r##"
                    local Out = {}
                    for _, Name in { "Grass", "Pavement", "Mud" } do
                        local Color = workspace.Terrain:GetMaterialColor((Enum.Material :: any)[Name])
                        table.insert(Out, `{Name} {math.round(Color.R * 255)} {math.round(Color.G * 255)} {math.round(Color.B * 255)}`)
                    end
                    print(table.concat(Out, ", "))
                    "##,
                )
                .unwrap();
            assert!(call.is_finished().unwrap(), "{file}");
            let output: Vec<String> = emulator.output().into_iter().map(|line| line.message.to_string()).collect();
            assert_eq!(output, ["Grass 10 20 30, Pavement 1 2 3, Mud 58 46 36"], "{file}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a file held is written back out as it was.
    #[test]
    fn the_colors_are_written_back_out() {
        let engine = Engine::new(Options::default()).unwrap();
        let serialized = crate::record::encode::serialized_properties("Terrain");
        let (_, kind) = serialized.iter().find(|(name, _)| *name == "MaterialColors").expect("rbx-dom's descriptor");
        let held = crate::value::from_dom(&engine.reflection, &own_colors().into()).unwrap();
        let written = crate::record::encode::to_variant(&engine, &held, kind, &|_| None).unwrap();
        let rbx_dom_weak::types::Variant::MaterialColors(written) = written else { panic!("{written:?}") };
        assert_eq!(written.encode(), own_colors().encode());
    }
}
