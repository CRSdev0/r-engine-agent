//! Ports of runtime/tests/random.luau and the checks of runtime/tests/smoke.luau that
//! engine::tests does not already make (tests.rs covers smoke's bad assignment / member errors and
//! the deferred Changed order).
//!
//! Not ported: random.luau's cloneProxy block (a Lune native-host builtin, not an engine feature)
//! and Types.Is (the engine's typeof is the check); smoke.luau's project mount and vide require
//! (they need an external game checkout; the story / session tests mount projects).

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    Engine, Options,
    lua::{self as engine_lua, globals::CallOutcome},
};

#[inline(never)]
fn assert_script(source: &str) -> Vec<String> {
    let engine: Rc<Engine> = Engine::new(Options::default()).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let Err(message) = call.finish(&lua, &engine) {
        panic!("test script failed: {message}");
    }
    let lines: Vec<String> = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    let errors: Vec<&String> = lines.iter().filter(|l| l.starts_with("error")).collect();
    assert!(errors.is_empty(), "{errors:?}");
    lines
}

/// RaycastParams and OverlapParams compare by value, as a 0.747 playing client and server do: two are `==` when every member is,
/// a filter list item by item, and a write or another list makes them differ; one of each type never is.
#[test]
fn filter_params_are_equal_when_every_member_is() {
    let lines = assert_script(
        r#"
        local A, B = RaycastParams.new(), RaycastParams.new()
        local Written, Filtered, Same = RaycastParams.new(), RaycastParams.new(), RaycastParams.new()
        Written.IgnoreWater = true
        Filtered.FilterDescendantsInstances = { workspace }
        Same.FilterDescendantsInstances = { workspace }
        local Overlap = OverlapParams.new()
        Overlap.MaxParts = 3
        print(A == B, rawequal(A, B), A == Written, A == Filtered, Filtered == Same, OverlapParams.new() == OverlapParams.new(), OverlapParams.new() == Overlap, A == OverlapParams.new())
        "#,
    );
    assert_eq!(lines, ["print: true false false false true true false false"]);
}

/// runtime/tests/random.luau: golden PCG32 vectors and streams, range boundaries, per-object
/// state, Clone, seed edges, the deterministic no-seed sequence and the locked userdata.
#[test]
fn random_streams_ranges_identity_and_seeds() {
    assert_script(
        r#"
-- Independent integer PCG32 oracle: uint64 state = state*6364136223846793005+105,
-- two uint32 draws per double (low first), multiply-high range reduction for up to 2^32 - 2 values;
-- from 2^32 - 1 values two draws as one 64-bit x and the high half of count * x without the low halves' product, as
-- a playing client gives them (Studio 0.747, tools/parity/expected/random.txt Random-test-vectors and Random-test-streams).
local Vectors = {
	{ 0, { 0.5514556904749074, 0.01723102436113014, 0.883376920906403, 73, 72384586732 } },
	{ 7, { 0.8737085924861333, 0.4321572161309693, 0.3089922198934871, 5, 482964445447 } },
	{ -3, { 0.23554798859579634, 0.32381286642224644, 0.14705557445875167, 28, -493285887951 } },
	{ 1.9, { 0.9484344206192203, 0.061285879733742145, 0.8770159548057006, 9, -497511649161 } },
	{ -1.9, { 0.0037155688242635435, 0.5469862230236278, 0.31011551315193603, 67, 1062967531246 } },
	{ 4294967303, { 0.9971430285879401, 0.5584106571948971, 0.05136057646030647, 58, -943718980274 } },
	{ 9007199254740991, { 0.027684032073451197, 0.09103798432822455, 0.9869885996197573, 53, 502533245394 } },
	{ -9007199254740991, { 0.22788703655698744, 0.9425859688069043, 0.06775640206431996, 38, -518359285893 } },
}
local function CheckVectors()
	for _, Case in Vectors do
		local R = Random.new(Case[1])
		for Index = 1, 3 do
			assert(R:NextNumber() == Case[2][Index], `seed {Case[1]} double {Index}`)
		end
		assert(R:NextInteger(1, 100) == Case[2][4], `seed {Case[1]} integer`)
		assert(R:NextInteger(-1099511627776, 1099511628776) == Case[2][5], `seed {Case[1]} wide integer`)
	end
end
CheckVectors()
CheckVectors() -- warm seeds must return the original initial states
local A, B = Random.new(7), Random.new(7)
-- (== compares what they would generate, as a 0.747 playing client's does: tools/parity/probes/datatype_errors.luau)
assert(A == B and not rawequal(A, B) and type(A) == "userdata" and typeof(A) == "Random")
assert(A:NextNumber() == Vectors[2][2][1])
assert(A:NextNumber() == Vectors[2][2][2])
assert(B:NextNumber() == Vectors[2][2][1], "same-seed objects shared their mutable state")
local Clone = A:Clone()
assert(Clone == A and not rawequal(Clone, A) and typeof(Clone) == "Random")
for _ = 1, 100 do
	assert(A:NextInteger(-1000000, 1000000) == Clone:NextInteger(-1000000, 1000000))
end
local Held = Random.new(7)
Held:NextNumber()
for Seed = 10000, 20000 do
	Random.new(Seed):NextNumber()
end
assert(Held:NextNumber() == Vectors[2][2][2], "cache eviction mutated a live stream")
CheckVectors()
assert(Random.new(-0.0):NextNumber() == Random.new(0):NextNumber())
for _, Seed in { 4294967295, 4294967296, 4294967297, 1e20, -1e20 } do
	local First, Second = Random.new(Seed), Random.new(Seed)
	for _ = 1, 20 do
		assert(First:NextNumber() == Second:NextNumber())
	end
end
-- Non-finite seeds as a playing client takes them (Studio 0.747, tools/parity/expected/random.txt Random-seeds-*: an
-- infinity as 0, NaN as 0x8000000000000000), and the deterministic no-seed sequence.
assert(Random.new(math.huge):NextNumber() == 0.55145569047490739)
assert(Random.new(-math.huge):NextNumber() == 0.55145569047490739)
assert(Random.new(0 / 0):NextNumber() == 0.20012743358005303)
for _, Expected in { 0.15903319831126075, 0.6648808275887605, 0.7537480905786614 } do
	assert(Random.new():NextNumber() == Expected, "no-seed sequence")
end
assert(not pcall(function()
	Random.new("bad" :: any)
end))
local Ok, Error = pcall(function()
	(A :: any).Anything = 1
end)
-- (a Random has no properties: any key is no member, as a 0.747 playing client says, tools/parity/probes/datatype_errors.luau)
assert(not Ok and Error == "Anything is not a valid member of Random", tostring(Error))
assert(getmetatable(A) == "The metatable is locked")
assert(getmetatable(B) == getmetatable(A) and A.NextNumber ~= B.NextNumber) -- (a method read as a value is a new function at every read, as a 0.747 client's: method_values.luau)
local UnknownOk, UnknownError = pcall(function() return A.UnknownMember end)
assert(not UnknownOk and string.find(tostring(UnknownError), "UnknownMember is not a valid member of Random", 1, true))

-- 256 draws of a range of 2^32 - 1 values per seed (two draws each), as a playing client gives them (Studio 0.747,
-- tools/parity/expected/random.txt Random-test-streams).
local StreamChecks = {
	{ 0, 0x23c03fd5 },
	{ 1, 0x676e3a3a },
	{ -1, 0xaafe0ccb },
	{ 65535, 0x2673851b },
	{ 65536, 0x73f93d13 },
	{ 65537, 0x0a109933 },
	{ 4294967295, 0x447b33a0 },
	{ 4294967296, 0xb3d9556d },
	{ 4294967297, 0xaebb2b36 },
	{ -4294967295, 0xa6e408ac },
	{ -4294967296, 0xd9a8e22a },
	{ -4294967297, 0x65c39b14 },
	{ 9007199254740991, 0x92355b16 },
	{ -9007199254740991, 0xf4d878bb },
	{ 8279140260984440, 0xcb6f0655 },
	{ -3446241584225153, 0x34d53ccd },
	{ 7966395542197526, 0x6b2df047 },
	{ -5430052476903239, 0x09e46562 },
	{ 2935106855172324, 0x540b9179 },
	{ -6384148386864253, 0x81ba6f11 },
	{ 7162472545633634, 0x6a14bed7 },
	{ -4177724348780707, 0x73914a93 },
	{ 5977007115012624, 0x31d8b0f6 },
	{ -7192467481081145, 0xfd4ece73 },
	{ 8863833131590254, 0x2f566c68 },
	{ -1769047220330431, 0x9bfd1d2b },
	{ 3184271431751164, 0x1717b94d },
	{ -77273909666229, 0x73ddb9d5 },
	{ 7432852227569722, 0xaefc9801 },
	{ -7968050973091995, 0xc2e0624b },
	{ 5541507801188520, 0x549db012 },
	{ -188557386145265, 0x299fc9e4 },
	{ 7918227809178310, 0x0610a8c8 },
	{ -556657445603127, 0x0dd12fbc },
	{ 131636434112020, 0xd27e08a7 },
	{ -5830691134858733, 0x06fedd02 },
	{ 617780101152274, 0xc0221d7d },
	{ -6276599599929235, 0xdeb3b3ff },
	{ 6028669383217728, 0xf46c911a },
	{ -4391824743921065, 0x6e05d8af },
	{ 2734820613752350, 0x1b38e070 },
	{ -2778718176081327, 0x78b760b5 },
	{ 2780458655416620, 0x19dba424 },
	{ -4009636752066853, 0xa7f2cd8c },
	{ 1564623516530410, 0xac733dca },
	{ -6651977796910475, 0xee509b77 },
	{ 924297076672216, 0x7599e1a4 },
	{ -119958211812449, 0x3dee9f48 },
}
for _, Case in StreamChecks do
	local Generator = Random.new(Case[1])
	local Checksum = 0
	for _ = 1, 256 do
		Checksum = bit32.bxor(bit32.lrotate(Checksum, 5), Generator:NextInteger(0, 4294967294))
	end
	assert(Checksum == Case[2], `PCG32 stream mismatch for seed {Case[1]}`)
end
-- The exact-product boundary, signed/fractional bounds (toward zero), and reversed bounds, as a playing client gives
-- them (Studio 0.747, tools/parity/expected/random.txt Random-test-ranges).
local RangeChecks = {
	{ 0, 0, 0x00000000 },
	{ 1, 12, 0xe9473863 },
	{ -1.9, 1.9, 0x81b3e3b4 },
	{ 10.9, -4.2, 0xdf0cbdb8 },
	{ 0, 2097150, 0xd866f5e9 },
	{ 0, 2097151, 0x619d6445 },
	{ 0, 2097152, 0xc3fcced7 },
	{ -1048576, 1048575, 0xa06b9405 },
	{ -1048576, 1048576, 0x020a3e97 },
	{ 4294967296, 4294967306, 0x27f60369 },
}
for _, Case in RangeChecks do
	local Generator = Random.new(7)
	local Checksum = 0
	for _ = 1, 256 do
		Checksum = bit32.bxor(bit32.lrotate(Checksum, 5), Generator:NextInteger(Case[1], Case[2]))
	end
	assert(Checksum == Case[3], `PCG32 range mismatch for {Case[1]}, {Case[2]}`)
end
"#,
    );
}

/// Random's number arguments take numeric strings, hex and spaces included, as a playing client does (Studio 0.747,
/// tools/parity/expected/random.txt Random-strings and Random-string-seeds).
#[test]
fn random_reads_numeric_strings() {
    assert_script(
        r#"
local function Seven()
	return Random.new(7)
end
assert(Seven():NextInteger("5", "10") == 10)
assert(Seven():NextInteger("0x10", "20") == 20)
assert(Seven():NextInteger(" 5 ", 10) == 10 and Seven():NextInteger(5, "1e1") == 10)
assert(Seven():NextInteger("-1.5", "-1.5") == -1)
assert(Seven():NextNumber("2", "3") == 2.8737085924861336)
assert(Seven():NextNumber(" 2 ", "0x3") == 2.8737085924861336)
assert(Random.new("5"):NextNumber() == 0.83407240584658338)
assert(Random.new("0x10"):NextNumber() == 0.53618507228538281)
assert(Random.new(" 7 "):NextNumber() == 0.87370859248613331)
assert(Random.new("1e3"):NextNumber() == 0.7092995380612015)
assert(not pcall(function()
	return Seven():NextInteger("abc", 1)
end))
assert(not pcall(function()
	return Random.new("abc")
end))
"#,
    );
}

/// Random's argument errors as a playing client raises them (Studio 0.747, tools/parity/expected/random.txt
/// Random-arguments-*, Random-self and Random-new-arguments): Luau's own messages, self counted as #1, at the calling line,
/// the method named in a `.` call only; NextNumber with one argument; a wrong self. A failed call draws nothing.
#[test]
fn random_raises_luaus_argument_errors() {
    assert_script(
        r#"
local G = Random.new(7)
local function Fails(Pattern, Function, ...)
	local Ok, Message = pcall(Function, ...)
	assert(not Ok and string.find(tostring(Message), Pattern) ~= nil, tostring(Message))
end
-- `.` through pcall: no position
Fails("^missing argument #2 to 'NextInteger' %(number expected%)$", G.NextInteger, G)
Fails("^missing argument #3 to 'NextInteger' %(number expected%)$", G.NextInteger, G, 1)
Fails("^invalid argument #2 to 'NextInteger' %(number expected, got nil%)$", G.NextInteger, G, nil, 5)
Fails("^invalid argument #3 to 'NextInteger' %(number expected, got string%)$", G.NextInteger, G, 1, "abc")
Fails("^invalid argument #2 to 'NextInteger' %(number expected, got Vector3%)$", G.NextInteger, G, Vector3.zero, 1)
Fails("^invalid argument #2 to 'NextInteger' %(number expected, got Instance%)$", G.NextInteger, G, game, 1)
Fails("^Random:NextNumber requires 0 or 2 arguments$", G.NextNumber, G, nil)
Fails("^invalid argument #2 to 'NextNumber' %(number expected, got nil%)$", G.NextNumber, G, nil, 5)
Fails("^missing argument #2 to 'Shuffle' %(table expected%)$", G.Shuffle, G)
Fails("^invalid argument #2 to 'Shuffle' %(table expected, got number%)$", G.Shuffle, G, 5)
Fails("^invalid argument #1 to 'NextInteger' %(Random expected, got nil%)$", G.NextInteger, nil, 1, 2)
Fails("^missing argument #1 to 'Clone' %(Random expected%)$", G.Clone)
Fails("^invalid argument #1 to 'NextUnitVector' %(Random expected, got table%)$", G.NextUnitVector, {})
Fails("^invalid argument #1 to 'new' %(number expected, got Vector3%)$", Random.new, Vector3.zero)
-- from a function: at the calling line; a `:` call leaves the method's name out
Fails("^Test:%d+: invalid argument #2 to 'NextInteger' %(number expected, got string%)$", function()
	return G.NextInteger(G, "abc", 1)
end)
Fails("^Test:%d+: invalid argument #2 %(number expected, got string%)$", function()
	return G:NextInteger("abc", 1)
end)
Fails("^Test:%d+: missing argument #3 %(number expected%)$", function()
	return G:NextInteger(1)
end)
Fails("^Test:%d+: Random:NextNumber requires 0 or 2 arguments$", function()
	return G:NextNumber(5)
end)
Fails("^Test:%d+: missing argument #2 %(table expected%)$", function()
	return G:Shuffle()
end)
Fails("^Test:%d+: invalid argument #1 to 'new' %(number expected, got string%)$", function()
	return Random.new("abc")
end)
Fails("^Attempted to shuffle table containing nil values", function()
	G:Shuffle({ 1, nil, 3 })
end)
Fails("^Foo is not a valid member of Random$", function()
	return (G :: any):Foo()
end)
-- nothing was drawn; a third bound is ignored
assert(G:NextNumber(1, 2, 3) == Random.new(7):NextNumber(1, 2))
assert(G:Clone():NextInteger(1, 100) == G:NextInteger(1, 100))
"#,
    );
}

/// runtime/tests/smoke.luau's instance checks (its printed values as assertions): Frame
/// defaults, assignment, the two-argument Instance.new, number-to-string Text, full names.
#[test]
fn smoke_frame_defaults_and_parenting() {
    assert_script(
        r#"
local Frame = Instance.new("Frame")
assert(Frame.Size == UDim2.new(0, 0, 0, 0))
assert(Frame.BackgroundColor3 == Color3.fromRGB(163, 162, 165))
assert(Frame.BorderSizePixel == 1 and Frame.ClassName == "Frame" and Frame.Name == "Frame")
Frame.Size = UDim2.new(0, 100, 0, 50)
assert(Frame.Size == UDim2.new(0, 100, 0, 50) and typeof(Frame.Size) == "UDim2" and typeof(Frame) == "Instance")
local Label = Instance.new("TextLabel", Frame)
Label.Text = 5
assert(Label.Text == "5" and Label.Parent == Frame)
assert(Label:GetFullName() == "Frame.TextLabel" and Frame:FindFirstChild("TextLabel") == Label)
"#,
    );
}

/// Constructor rules the engine enforces as Roblox does: sequence keypoints (Studio's messages where
/// the developer forum records them), the envelope, NumberRange, BrickColor's zero-based palette and
/// default, PhysicalProperties' clamps, 16-bit overflow, Content, Font.fromEnum and DateTime ranges.
#[test]
fn datatype_constructors_follow_roblox_rules() {
    assert_script(
        r#"
local function Fails(Expected, Function, ...)
	local Ok, Message = pcall(Function, ...)
	assert(not Ok, `no error, expected "{Expected}"`)
	assert(tostring(Message) == Expected, `got "{Message}", expected "{Expected}"`)
end
local function Near(A, B)
	return math.abs(A - B) < 1e-6
end

local function NK(Time, Value, Envelope)
	return NumberSequenceKeypoint.new(Time, Value, Envelope)
end
local function Evenly(Count, Make)
	local Keypoints = {}
	for Index = 0, Count - 1 do
		table.insert(Keypoints, Make(Index / (Count - 1)))
	end
	return Keypoints
end
assert(#NumberSequence.new(Evenly(20, function(Time) return NK(Time, 0) end)).Keypoints == 20)
Fails("NumberSequence.new(): table is too long.", NumberSequence.new, Evenly(21, function(Time) return NK(Time, 0) end))
Fails("NumberSequence: requires at least 2 keypoints", NumberSequence.new, { NK(0, 1) })
Fails("NumberSequence: requires at least 2 keypoints", NumberSequence.new, {})
Fails("NumberSequence: all keypoints must be ordered by time", NumberSequence.new, { NK(0, 1), NK(0.6, 1), NK(0.5, 1), NK(1, 1) })
Fails("NumberSequence must start at time=0.0", NumberSequence.new, { NK(0.1, 1), NK(1, 1) })
Fails("NumberSequence must end at time=1.0", NumberSequence.new, { NK(0, 1), NK(0.9, 1) })
Fails("NumberSequence.new(): table of NumberSequenceKeypoints expected.", NumberSequence.new, NK(0, 1))
Fails("NumberSequence.new(): expected 'NumberSequenceKeypoint' at index 1", NumberSequence.new, { 0, 1 })
Fails("NumberSequence.new(): expected 'NumberSequenceKeypoint' at index 2", NumberSequence.new, { NK(0, 1), ColorSequenceKeypoint.new(0.5, Color3.new()), NK(1, 1) })
-- both ends wrong: the start is named (Studio 0.747)
Fails("NumberSequence must start at time=0.0", NumberSequence.new, { NK(0.1, 1), NK(0.9, 1) })
Fails("NumberSequence must start at time=0.0", NumberSequence.new, { NK(0.0002, 1), NK(0.9998, 1) })
Fails("NumberSequence must end at time=1.0", NumberSequence.new, { NK(0.0001, 1), NK(0.9999, 1) })
assert(#NumberSequence.new({ NK(0, 1), NK(0.5, 2), NK(0.5, 3), NK(1, 4) }).Keypoints == 4, "equal times are in order")
local Snapped = NumberSequence.new({ NK(0.00005, 1), NK(0.99995, 2) }).Keypoints
assert(Snapped[1].Time == 0 and Snapped[2].Time == 1, "ends within the tolerance snap to 0 and 1")
assert(NumberSequence.new(1, 2).Keypoints[2].Value == 2 and #NumberSequence.new(3).Keypoints == 2)

local Red = Color3.new(1, 0, 0)
local function CK(Time)
	return ColorSequenceKeypoint.new(Time, Red)
end
assert(#ColorSequence.new(Evenly(20, CK)).Keypoints == 20)
Fails("ColorSequence.new(): table is too long.", ColorSequence.new, Evenly(21, CK))
Fails("ColorSequence: requires at least 2 keypoints", ColorSequence.new, { CK(0) })
Fails("ColorSequence: all keypoints must be ordered by time", ColorSequence.new, { CK(0), CK(0.6), CK(0.5), CK(1) })
-- The developer forum's case: times 0..7 are in order and end at 7
Fails("ColorSequence must end at time=1.0", ColorSequence.new, { CK(0), CK(1), CK(2), CK(7) })
Fails("ColorSequence must start at time=0.0", ColorSequence.new, { CK(0.5), CK(1) })
Fails("ColorSequence.new(): table expected.", ColorSequence.new)
Fails("ColorSequence.new(): expected 'ColorSequenceKeypoint' at index 2.", ColorSequence.new, { CK(0), 1 })
Fails("ColorSequence must start at time=0.0", ColorSequence.new, { CK(0.1), CK(0.9) })
assert(ColorSequence.new(Red, Color3.new(0, 0, 1)).Keypoints[2].Value == Color3.new(0, 0, 1))

assert(NK(0, 1, -0.5).Envelope == -0.5, "a negative envelope is kept (Studio 0.747)")
assert(NK(0.5, 1, 0).Envelope == 0 and NK(0.5, 1).Envelope == 0 and Near(NK(0.5, 1, 0.25).Envelope, 0.25))
assert(NK(2, 1).Time == 2, "a keypoint's time is checked by the sequence, not the keypoint")

Fails("NumberRange: invalid range", NumberRange.new, 2, 1)
-- every datatype's metatable is locked (Studio 0.747, datatype_edges_more.luau `metatable`)
for _, Value in { CFrame.new(), Color3.new(), Vector2.new(), UDim2.new(), UDim.new(), Rect.new(), BrickColor.new(), NumberRange.new(1),
	NumberSequence.new(1), NumberSequenceKeypoint.new(0, 1), ColorSequence.new(Color3.new()), ColorSequenceKeypoint.new(0, Color3.new()),
	PhysicalProperties.new(1, 1, 1), Ray.new(Vector3.zero, Vector3.one), Region3.new(Vector3.zero, Vector3.one), Vector2int16.new(),
	Vector3int16.new(), Region3int16.new(Vector3int16.new(), Vector3int16.new()) } do
	assert(getmetatable(Value) == "The metatable is locked", typeof(Value))
end
local Range = NumberRange.new(1, 2)
assert(Range.Min == 1 and Range.Max == 2 and NumberRange.new(3).Min == 3 and NumberRange.new(1, 1).Max == 1)

assert(BrickColor.palette(0).Name == "Earth green" and BrickColor.palette(127).Number == 1003, "palette indices are zero-based")
-- (a 0.747 playing client's message, tools/parity/probes/datatype_errors.luau)
Fails("palette index out of bounds (128)", BrickColor.palette, 128)
Fails("palette index out of bounds (-1)", BrickColor.palette, -1)
assert(BrickColor.new("Not a colour").Name == "Medium stone grey" and BrickColor.new(9999).Name == "Medium stone grey")
assert(BrickColor.new("Bright red").Number == 21)
-- three numbers are 0-1 components (the nearest by summed channel differences), as is a Color3
assert(BrickColor.new(1, 0, 0).Name == "Really red" and BrickColor.new(0, 1, 0).Name == "Lime green")
assert(BrickColor.new(0.502, 0.734, 0.859).Name == "Pastel Blue", "Roblox's documented example")
assert(BrickColor.new(Color3.new(1, 0, 0)).Name == "Really red" and BrickColor.new(Color3.fromRGB(128, 187, 219)).Name == "Pastel Blue")
assert(BrickColor.new(0, 0, 0).Name == "Really black" and BrickColor.new(21).Name == "Bright red")
-- the nearest colour in float32 against each colour's Color (its bytes times 1/255), the lowest number on a tie; a part
-- reads its BrickColor from the bytes it stores, a GUI object as BrickColor.new (Studio 0.747, datatype_edges.luau
-- `brickcolor-`, brickcolor_views.luau)
local function Middle(A, B)
	local P, Q = BrickColor.palette(A).Color, BrickColor.palette(B).Color
	return Color3.new((P.R + Q.R) / 2, (P.G + Q.G) / 2, (P.B + Q.B) / 2)
end
assert(BrickColor.new(Middle(0, 47)).Number == 301 and BrickColor.new(Middle(0, 67)).Number == 154 and BrickColor.new(Middle(0, 68)).Number == 192)
local Viewer, Frame = Instance.new("Part"), Instance.new("Frame")
Viewer.Color = Middle(0, 1)
assert(Viewer.BrickColor.Number == 364, Viewer.BrickColor.Number)
Viewer.Color = Middle(0, 21)
assert(Viewer.BrickColor.Number == 306, Viewer.BrickColor.Number)
Viewer.Color = Color3.new(1.5, -0.5, 2)
Frame.BackgroundColor3 = Color3.new(1.5, -0.5, 2)
assert(Viewer.BrickColor.Number == 1006 and Frame.BackgroundColor.Number == 1032)
Viewer.Color = Color3.new(0 / 0, 0.5, 0.5)
Frame.BackgroundColor3 = Color3.new(0 / 0, 0.5, 0.5)
assert(Viewer.BrickColor.Number == 107 and Frame.BackgroundColor.Number == 194)

local Clamped = PhysicalProperties.new(-1, 5, 2, 200, -3)
assert(Near(Clamped.Density, 0.0001) and Clamped.Friction == 2 and Clamped.Elasticity == 1, "clamped")
assert(Clamped.FrictionWeight == 100 and Clamped.ElasticityWeight == 0, "weights clamped")
local Plain = PhysicalProperties.new(0.7, 0.3, 0.5)
assert(Near(Plain.Density, 0.7) and Near(Plain.Friction, 0.3) and Plain.FrictionWeight == 1)

local Wrapped = Vector3int16.new(32768, 40000, -32769)
assert(Wrapped.X == -32768 and Wrapped.Y == -25536 and Wrapped.Z == 32767, "components overflow 16 bits")
-- (truncated toward zero, as a playing client measures: Studio 0.744; the documentation says rounded down)
local Truncated = Vector2int16.new(1.9, -1.5)
assert(Truncated.X == 1 and Truncated.Y == -1, "components are truncated toward zero")
assert(Vector3int16.new(1, 2, 3) + Vector3int16.new(32767, 0, 0) == Vector3int16.new(-32768, 2, 3), "sums overflow 16 bits")
assert(Vector3int16.new().X == 0 and tostring(Vector3int16.new(5, 6, 7)) == "5, 6, 7")

-- a Vector3 component by a key known only at run time (the compiler folds constant keys)
local Axes = { "X", "y", "Z" }
local Point = Vector3.new(4, 5, 6)
for Index, Axis in Axes do
	assert(Point[Axis] == ({ 4, 5, 6 })[Index], Axis)
end
local Ok, Message = pcall(function() return Point[Axes[1] .. "Nope"] end)
assert(not Ok and string.find(tostring(Message), "XNope is not a valid member of Vector3", 1, true), tostring(Message))

-- (Studio 0.747, tools/parity/probes/datatype_edges.luau and datatype_edges_more.luau: ids round half away from zero to
-- 64 bits, 0 is an id too, an Instance is no Object)
assert(Content.fromAssetId(0).Uri == "rbxassetid://0" and Content.fromAssetId(12).Uri == "rbxassetid://12")
assert(Content.fromAssetId(1.5).Uri == "rbxassetid://2" and Content.fromAssetId(-2.5).Uri == "rbxassetid://-3" and Content.fromAssetId("5").Uri == "rbxassetid://5")
assert(Content.fromAssetId(1e20).Uri == "rbxassetid://0" and Content.fromAssetId(2 ^ 63).Uri == "rbxassetid://-9223372036854775808")
Fails("Invalid id. Expected a finite value.", Content.fromAssetId, math.huge)
Fails("Invalid id. Expected a finite value.", Content.fromAssetId, 0 / 0)
Fails("Invalid number of arguments.", Content.fromAssetId)
Fails("Expected Object, got nil.", Content.fromObject, nil)
Fails("Invalid number of arguments.", Content.fromObject)
local Image = game:GetService("AssetService"):CreateEditableImage({ Size = Vector2.new(4, 4) })
assert(Content.fromObject(Image).SourceType == Enum.ContentSourceType.Object)
local function Raises(Pattern, Function)
	local Ok, Message = pcall(Function)
	assert(not Ok and string.find(tostring(Message), Pattern), `got "{Message}", expected "{Pattern}"`)
end
Raises(":%d+: invalid argument #1 to 'fromObject' %(Object expected, got Instance%)$", function() return Content.fromObject(Instance.new("Folder")) end)
Raises(":%d+: invalid argument #1 to 'fromAssetId' %(number expected, got string%)$", function() return Content.fromAssetId("abc") end)

Raises(":%d+: Enum.Font.Unknown can't be passed to Font.fromEnum$", function() return Font.fromEnum(Enum.Font.Unknown) end)
Fails("Invalid value for enum 'Font'", Font.fromEnum, 5)
Fails("Invalid value for enum 'Font'", Font.fromEnum, "Arial")
Fails("Invalid type 'Material' for enum 'Font'", Font.fromEnum, Enum.Material.Wood)
assert(Font.fromEnum(Enum.Font.Gotham).Family == "rbxasset://fonts/families/GothamSSm.json")

assert(DateTime.fromUnixTimestamp(253402300799):ToIsoDate() == "9999-12-31T23:59:59Z")
assert(DateTime.fromUnixTimestamp(-17987443200):ToIsoDate() == "1400-01-01T00:00:00Z")
-- the messages a playing client raises (Studio 0.744, tools/parity/probes/datetime.luau; 0.747, datatype_edges.luau)
local OutOfRange = "Error interpreting timestamp as a precise point in time. Fields out of range. UnixTimestamp should be between -17987443200 and 253402300799."
local NoDate = "Error interpreting year, month, day, hour, minute, second as a precise point in time. Fields out of range."
Fails(OutOfRange, DateTime.fromUnixTimestamp, 253402300800)
Fails(OutOfRange, DateTime.fromUnixTimestamp, -17987443201)
Fails(OutOfRange, DateTime.fromUnixTimestamp, 0 / 0)
Fails("Error interpreting timestampMillis as a precise point in time. Fields out of range. UnixTimestampMillis should be between -17987443200000 and 253402300799999.", DateTime.fromUnixTimestampMillis, 253402300800000)
assert(DateTime.fromUnixTimestampMillis(253402300799999).UnixTimestampMillis == 253402300799999)
Fails(NoDate, DateTime.fromUniversalTime, 2023, 2, 29)
Fails(NoDate, DateTime.fromUniversalTime, 2023, 1, 32)
Fails(NoDate, DateTime.fromLocalTime, 2023, 13, 1)
Fails(NoDate, DateTime.fromUniversalTime, -1, 1, 1)
Fails("Over the max DateTime supported: 9999-12-31T23:59:59Z", DateTime.fromUniversalTime, 10000, 1, 1)
-- units are 32-bit fields: rolling below 1400, a year past the range, milliseconds as microseconds and the other units
-- at i32::MIN (Studio 0.747, datatype_edges.luau `rolled`, datatype_edges_more.luau `rolled-`)
Fails("Below the min DateTime supported: 1400-01-01T00:00:00Z", DateTime.fromUniversalTime, 1400, 1, 1, -1)
Fails(NoDate, DateTime.fromUniversalTime, 2147483648, 1, 1)
Fails(NoDate, DateTime.fromUniversalTime, math.huge, 1, 1)
assert(DateTime.fromUniversalTime(2000, 1, 1, 0, 0, 0, -19008000000000).UnixTimestampMillis == 946682652516)
assert(DateTime.fromUniversalTime(2000, 1, 1, 0, 0, 0, -2147483.648).UnixTimestampMillis == 946682652517)
assert(DateTime.fromUniversalTime(2000, 1, 1, 0, 0, 0, -0.5).UnixTimestampMillis == 946684800000)
assert(DateTime.fromUniversalTime(2000, 1, 1, 0, 0, 3e9).UnixTimestampMillis == 3094168448000)
assert(DateTime.fromUniversalTime(2000, 1, 1, 0, 0 / 0).UnixTimestampMillis == 129795703680000)
assert(DateTime.fromUniversalTime(2021.5, 1.5, 1.5).UnixTimestampMillis == 1609459200000, "units are truncated")
-- timestamps are truncated toward zero; UnixTimestamp too, while the calendar fields count down from the instant
assert(DateTime.fromUnixTimestamp(-1.5).UnixTimestampMillis == -1000 and DateTime.fromUnixTimestamp(1.999).UnixTimestampMillis == 1000)
local Before = DateTime.fromUnixTimestampMillis(-1.5)
assert(Before.UnixTimestampMillis == -1 and Before.UnixTimestamp == 0 and Before:ToUniversalTime().Second == 59)
assert(tostring(DateTime.fromUnixTimestampMillis(-0.5)) == "0" and tostring(DateTime.fromUnixTimestamp(-0.5)) == "0")
-- ISO 8601 as a playing client reads it
assert(DateTime.fromIsoDate("2020-02-29T12:34:56.789+02:00").UnixTimestampMillis == 1582972496789)
assert(DateTime.fromIsoDate(" 2020-02-29 12:34:56.1234z").UnixTimestampMillis == 1582979696123)
assert(DateTime.fromIsoDate("2020-02-29").UnixTimestampMillis == 1582934400000 and DateTime.fromIsoDate("2020-02-29T12:34").UnixTimestampMillis == 1582979640000)
assert(DateTime.fromIsoDate("2020-02-29T24:00:00Z").UnixTimestampMillis == 1583020800000, "hour 24 is the next day")
assert(DateTime.fromIsoDate("2020-02-29T12:34:56+0200") == nil and DateTime.fromIsoDate("20200229T123456Z") == nil)
-- its leniency (Studio 0.747, datatype_edges.luau and datatype_edges_more.luau `iso`)
local function Iso(Text)
	local Time = DateTime.fromIsoDate(Text)
	return Time and Time.UnixTimestampMillis
end
assert(Iso("2020-02-29T12:34:56Zjunk") == 1582979696000 and Iso("2020-02-29T12:34:56+02:00x") == nil and Iso("2020-02-29junk") == nil)
assert(Iso("2020/01/01") == 1577836800000 and Iso("2020-1-01") == 1577836800000 and Iso("2020-01-1") == nil and Iso("2020") == 1577836800000)
assert(Iso("2020-02-29T99:00:00Z") == 1583290800000 and Iso("2020-02-29T23:59:61Z") == 1583020801000)
assert(Iso("2020-02-29T12:34:56+14:00") == 1582929296000 and Iso("2020-02-29T12:34:56+14:01") == nil and Iso("2020-02-29T12:34:56-13:00") == nil)
assert(Iso("2020-02-29T12:34:56,5") == 1582961696000 and Iso("2020-02-29T12:34:56Z+01:00") == 1582976096000 and Iso("2020-02-29T12:34:56Z +01:00") == 1582979696000)
assert(Iso("1400-01-01T00:00:00+01:00") == nil and Iso("9999-12-31T23:59:59-01:00") == nil)
-- formats: no ordinals, `SSSS` is milliseconds then tenths, the locale must be a string
local Instant = DateTime.fromUnixTimestampMillis(1700000000123)
assert(Instant:FormatUniversalTime("Do SSSS d [YYYY] LLLL", "en-us") == "14o 1231 2 YYYY Tuesday, November 14, 2023 10:13 PM")
Fails("invalid argument #3 to 'FormatUniversalTime' (string expected, got nil)", Instant.FormatUniversalTime, Instant, "LL", nil)
-- (none passed is a missing argument: a 0.747 playing client, tools/parity/probes/datatype_errors.luau)
Fails("missing argument #3 to 'FormatUniversalTime' (string expected)", Instant.FormatUniversalTime, Instant, "LL")
-- os.date and os.time are Luau's, with its plain messages
Fails("invalid argument #1 to 'date' (invalid conversion specifier)", os.date, "!%D", 0)
Fails("invalid argument #1 to 'time' (table expected, got number)", os.time, 5)
assert(os.date("!%c", 1700000000) == "Tue Nov 14 22:13:20 2023" and os.date("!%Y", -1) == "1969")
Fails("invalid argument #1 to 'fromUniversalTime' (number expected, got table)", DateTime.fromUniversalTime, {})
assert(DateTime.fromUniversalTime(2024, 2, 29):ToIsoDate() == "2024-02-29T00:00:00Z")
assert(DateTime.fromUniversalTime(2023, 1, 1, 0, 90, -10):ToIsoDate() == "2023-01-01T01:29:50Z", "time units roll over")
assert(DateTime.fromUniversalTime().UnixTimestamp == 0 and DateTime.fromUniversalTime("2000").UnixTimestamp == 946684800)
assert(DateTime.fromIsoDate("2023-02-30T00:00:00Z") == nil and DateTime.fromIsoDate("2023-02-28T00:00:00Z") ~= nil)
"#,
    );
}

/// Vector3 Magnitude and Unit are answered by the VM (patches/luau/05-vector-members.patch, luaV_vectormember) and are what the single
/// precision sums of squares give: Magnitude is `sqrtf(x*x + y*y + z*z)` widened to a double and Unit scales each component
/// by `1.0f / sqrtf(...)`, bit for bit, as the `vector` library computes them.
#[test]
fn vector3_magnitude_and_unit_are_single_precision_to_the_bit() {
    let lines = assert_script(
        r#"
        local Generator = Random.new(42)
        local Cases = {}
        for Index = 1, 600 do
            local Scale = 10 ^ Generator:NextInteger(-3, 4)
            Cases[Index] = Vector3.new(Generator:NextNumber(-1, 1) * Scale, Generator:NextNumber(-1, 1) * Scale, Generator:NextNumber(-1, 1) * Scale)
        end
        Cases[#Cases + 1] = Vector3.new(0, 0, 0)
        Cases[#Cases + 1] = Vector3.new(3, 4, 0)
        Cases[#Cases + 1] = Vector3.new(1e20, 1e20, 1e20)
        for _, V in Cases do
            assert(V.Magnitude == vector.magnitude(V) and V.magnitude == V.Magnitude, "Magnitude is vector.magnitude")
            local U = V.Unit
            local Want = vector.normalize(V)
            assert(U == Want or (U ~= U and Want ~= Want), "Unit is vector.normalize")
            assert(V.unit == U or U ~= U)
            -- the zero vector's Unit is NaN, which prints differently on each host
            if V.Magnitude > 0 then
                print(string.format("%.17g %.17g %.17g %.17g %.17g %.17g %.17g", V.X, V.Y, V.Z, V.Magnitude, U.X, U.Y, U.Z))
            end
        end
        "#,
    );
    let rows: Vec<Vec<f64>> = lines.iter().filter_map(|line| line.strip_prefix("print: ")).map(|row| row.split(' ').map(|n| n.parse().unwrap()).collect()).collect();
    assert_eq!(rows.len(), 602);
    for row in &rows {
        let (x, y, z) = (row[0] as f32, row[1] as f32, row[2] as f32);
        let length = (x * x + y * y + z * z).sqrt();
        assert_eq!(row[3].to_bits(), (length as f64).to_bits(), "Magnitude of ({x}, {y}, {z})");
        let inverse = 1.0f32 / length;
        for (axis, component) in [x, y, z].into_iter().enumerate() {
            let want = component * inverse;
            let got = row[4 + axis] as f32;
            assert!(got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()), "Unit.{axis} of ({x}, {y}, {z}): {got} against {want}");
        }
    }
}

/// A Vector3 answers its components by a key known only at run time, its methods from a table, and any other member with
/// Studio's error raised at the line that read it (level 2), whether it is read, called or indexed by a number (the
/// metatable's `__index` used to be a function of the engine's Luau; it is a table now and the VM answers the rest).
#[test]
fn vector3_members_methods_and_errors_follow_studio() {
    assert_script(
        r#"
        local V, W = Vector3.new(3, 4, 12), Vector3.new(1, 2, 3)
        local Keys = { "x", "Y", "z" }
        for Index, Key in Keys do
            assert(V[Key] == ({ 3, 4, 12 })[Index], Key)
        end
        assert(V.Magnitude == 13 and V.magnitude == 13 and V["Magnitude"] == 13 and V[("Magn" .. "itude")] == 13)
        assert(math.abs(V.Unit.Y - 4 / 13) < 1e-6)
        assert(V:Dot(W) == 3 + 8 + 36 and V.Dot ~= W.Dot) -- (a new function at every read, as a 0.747 client's: method_values.luau)
        assert(V:Cross(W) == Vector3.new(-12, 3, 2))
        assert(V:Max(W) == Vector3.new(3, 4, 12) and V:Min(W) == W and V:Lerp(W, 0.5) == Vector3.new(2, 3, 7.5))
        assert(V:FuzzyEq(V + Vector3.new(1e-6, 0, 0)) and not V:FuzzyEq(W))
        assert(math.abs(V:Angle(W) - math.acos(V:Dot(W) / (V.Magnitude * W.Magnitude))) < 1e-6)
        assert(getmetatable(V) == "The metatable is locked")
        for _, Case in {
            { "Nope", function() return V.Nope end },
            { "Nope", function() return V:Nope() end },
            { "nope", function() local Key = "nope" return V[Key] end },
            { "Magnitudes", function() return V.Magnitudes end },
        } do
            local Ok, Message = pcall(Case[2])
            assert(not Ok and string.find(tostring(Message), "^" .. Case[1] .. " is not a valid member of Vector3$"), tostring(Message))
        end
        -- a key that is no string is the client's Luau check, from the calling line (a 0.747 playing client,
        -- tools/parity/probes/datatype_errors.luau; a 0.744 headless one had said "1 is not a valid member of Vector3")
        local Ok, Message = pcall(function() return V[1] end)
        assert(not Ok and string.find(tostring(Message), "^Test:%d+: invalid argument #2 %(string expected, got number%)$"), tostring(Message))
        "#,
    );
}

/// A vector is a Vector3 in the VM's and the libraries' errors (measured in a playing client, Studio 0.748: operators, loops and
/// argument errors all say Vector3), while `type` still answers "vector".
#[test]
fn errors_name_a_vector_vector3() {
    assert_script(
        r#"
        local V = Vector3.new(1, 2, 3) :: any
        assert(type(V) == "vector" and typeof(V) == "Vector3")
        for _, Case in {
            { "attempt to get length of a Vector3 value", function() return #V end },
            { "attempt to perform arithmetic (add) on Vector3 and number", function() return V + 1 end },
            { "attempt to perform arithmetic (add) on number and Vector3", function() return 1 + V end },
            { "attempt to concatenate Vector3 with string", function() return V .. "x" end },
            { "attempt to compare Vector3 < number", function() return V < 1 end },
            { "attempt to call a Vector3 value", function() return V() end },
            { "attempt to iterate over a Vector3 value", function() for _ in V do end end },
            { "invalid 'for' initial value (number expected, got Vector3)", function() for _ = V, 1 do end end },
            { "invalid argument #1 to 'floor' (number expected, got Vector3)", function() return math.floor(V) end },
            { "invalid argument #1 to 'rawget' (table expected, got Vector3)", function() return rawget(V, "X") end },
            { "invalid argument #2 to 'format' (string expected, got Vector3)", function() return string.format("%s", V) end },
        } do
            local Ok, Message = pcall(Case[2])
            assert(not Ok and string.gsub(tostring(Message), "^[^:]*:%d+: ", "") == Case[1], tostring(Message))
        end
        "#,
    );
}

/// A datatype library is a frozen plain table that holds its members as keys, with no metatable (measured, Studio 0.750: `for k, v in
/// pairs(Library)` over each, rawget, getmetatable, table.isfrozen): a script that copies a library with `for k, v in Library` (Adonis
/// does at its start) gets every member, and `rawget(Vector3, "new")` is `Vector3.new`.
#[test]
fn datatype_libraries_hold_their_members_as_keys() {
    let lines = assert_script(
        r#"
        -- each library's members as Studio 0.750 listed them
        local Studio = {
            Axes = "new", BrickColor = "Black,Blue,DarkGray,Gray,Green,New,Random,Red,White,Yellow,new,palette,random",
            CFrame = "Angles,fromAxisAngle,fromEulerAngles,fromEulerAnglesXYZ,fromEulerAnglesYXZ,fromMatrix,fromOrientation,fromRotationBetweenVectors,identity,lookAlong,lookAt,new",
            Color3 = "fromHSV,fromHex,fromRGB,new,toHSV", ColorSequence = "new", ColorSequenceKeypoint = "new", Faces = "new", NumberRange = "new",
            NumberSequence = "new", NumberSequenceKeypoint = "new", PhysicalProperties = "new", Ray = "new", Rect = "new", Region3 = "new",
            Region3int16 = "new", UDim = "new", UDim2 = "fromOffset,fromScale,new",
            Vector3 = "FromAxis,FromNormalId,fromAxis,fromNormalId,max,min,new,one,xAxis,yAxis,zAxis,zero", Vector2int16 = "new", Vector3int16 = "new",
        }
        local Names = {}
        for Name in Studio do
            table.insert(Names, Name)
        end
        table.sort(Names)
        for _, Name in Names do
            local Library = getfenv()[Name]
            local Keys = {}
            for Key, Value in pairs(Library) do
                assert(rawget(Library, Key) == Value and Library[Key] == Value, Name .. "." .. Key)
                table.insert(Keys, Key)
            end
            table.sort(Keys)
            assert(table.concat(Keys, ",") == Studio[Name], Name .. ": " .. table.concat(Keys, ","))
            assert(getmetatable(Library) == nil and table.isfrozen(Library), Name)
            print(Name, select(2, pcall(function() Library.Extra = 1 end)), Library.Unknown)
        end
        -- (Vector2's min and max are not emulated: what it holds are Studio's)
        local Vector2Keys = {}
        for Key in Vector2 do
            table.insert(Vector2Keys, Key)
        end
        table.sort(Vector2Keys)
        assert(table.concat(Vector2Keys, ",") == "new,one,xAxis,yAxis,zero", table.concat(Vector2Keys, ","))
        assert(getmetatable(Vector2) == nil and table.isfrozen(Vector2))
        -- the members are the ones scripts call
        local Copy = {}
        for Key, Value in BrickColor do
            Copy[Key] = Value
        end
        assert(typeof(Copy.random()) == "BrickColor" and Copy.new("Bright red") == BrickColor.new("Bright red"))
        assert(rawget(Vector3, "new") == Vector3.new and rawget(Vector3, "new")(1, 2, 3) == Vector3.new(1, 2, 3) and rawget(Vector3, "zero") == Vector3.zero)
        assert(rawget(CFrame, "identity") == CFrame.identity and rawget(Color3, "fromRGB")(255, 0, 0) == Color3.new(1, 0, 0))
        "#,
    );
    assert_eq!(lines.len(), 20);
    for line in &lines {
        assert!(line.ends_with(" Test:26: attempt to modify a readonly table nil"), "{line}");
    }
}

/// The lowercase names a client's datatypes answer and those it does not (a headless playing client, Studio 0.744: every member
/// of every datatype by its other first-letter case; tools/parity/probes/camelcase.luau): no rule as instances have, a list per type.
#[test]
fn datatypes_answer_the_lowercase_names_a_client_lists() {
    assert_script(
        r#"
        local CF = CFrame.new(1, 2, 3) * CFrame.Angles(0.1, 0.2, 0.3)
        assert(CF.x == CF.X and CF.y == CF.Y and CF.z == CF.Z)
        local function Same(F, G)
            local A, B = { F() }, { G() }
            return #A == 3 and table.concat(A, ",") == table.concat(B, ",")
        end
        assert(Same(function() return CF:toOrientation() end, function() return CF:ToOrientation() end))
        assert(Same(function() return CF:toEulerAnglesYXZ() end, function() return CF:ToEulerAnglesYXZ() end))
        local C3 = Color3.new(0.25, 0.5, 0.75)
        assert(C3.r == C3.R and C3.g == C3.G and C3.b == C3.B)
        assert(C3:lerp(Color3.new(1, 1, 1), 0.5) == C3:Lerp(Color3.new(1, 1, 1), 0.5))
        local V2 = Vector2.new(3, 4)
        assert(V2:lerp(Vector2.zero, 0.5) == V2:Lerp(Vector2.zero, 0.5))
        local U2 = UDim2.new(0.5, 10, 0.25, 20)
        assert(U2:lerp(UDim2.new(), 0.5) == U2:Lerp(UDim2.new(), 0.5))
        local R = Ray.new(Vector3.zero, Vector3.new(0, 0, 2))
        assert(R.unit.Direction == R.Unit.Direction and R.unit.Direction.Z == 1)
        local I3, I2 = Vector3int16.new(1, 2, 3), Vector2int16.new(4, 5)
        assert(I3.x == 1 and I3.y == 2 and I3.z == 3 and I2.x == 4 and I2.y == 5)
        local Bricks = BrickColor.new("Bright red")
        assert(Bricks.name == "Bright red" and Bricks.number == 21 and Bricks.r == Bricks.Color.R)
        assert(BrickColor.New("Bright red") == Bricks)
        -- (BrickColor answers r / g / b in lower case only)
        for _, Key in { "R", "G", "B" } do
            assert(not pcall(function() return Bricks[Key] end), Key)
        end
        local Connection = game.Changed:connect(function() end)
        assert(Connection.connected == true)
        Connection:disconnect()
        assert(Connection.connected == false and Connection.Connected == false)
        assert(typeof(game.Changed.connectParallel) == "function" and typeof(game.Changed.wait) == "function")
        -- and the names a client refuses
        assert(not pcall(function() return game.Changed:once(function() end) end))
        assert(not pcall(function() return Vector3.new(1, 2, 3):dot(Vector3.one) end))
        "#,
    );
}

/// CFrame:ToAxisAngle where the angle's cosine is a float step or two from 1 or -1: lines a Studio 0.747 playing client
/// printed (tools/parity/probes/axis_angle_small.luau). The angle is as coarse as acosf of that cosine, a half turn takes
/// its axis from the diagonal, and skew terms that are all zero give the axis 0, 0, 0.
#[test]
fn cframe_to_axis_angle_near_the_identity_and_a_half_turn_is_a_playing_clients() {
    assert_script(
        r#"
local function Line(C)
	local Axis, Angle = C:ToAxisAngle()
	return string.format("%.9g %.9g %.9g %.17g", Axis.X, Axis.Y, Axis.Z, Angle)
end
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
Is(Line(CFrame.identity), "1 0 0 0")
-- a 0.0003 rad turn reads 0, and the next angles are 2^-11 and 0.00069
Is(Line(CFrame.Angles(0, 0.0003, 0)), "1 0 0 0")
Is(Line(CFrame.Angles(0, 0.0005, 0)), "0 1 0 0.00048828125")
Is(Line(CFrame.Angles(0, 0.0007, 0)), "0 1 0 0.00069053395418450236")
Is(Line(CFrame.new(0, 0, 0, 0.99999994, 0, 0, 0, 1, 0, 0, 0, 1)), "1 0 0 0")
Is(Line(CFrame.new(0, 0, 0, 0.99999994, 0, 0, 0, 0.99999994, 0, 0, 0, 0.99999994)), "0 0 0 0.00048828125")
Is(Line(CFrame.Angles(math.pi - 0.0003, 0, 0)), "1 0 0 3.1412472724914551")
-- a half turn: the axis from the largest diagonal term
Is(Line(CFrame.Angles(math.pi - 1e-8, 0, 0)), "1 -0 0 3.1415927410125732")
Is(Line(CFrame.Angles(0, math.pi, 0)), "0 1 0 3.1415927410125732")
Is(Line(CFrame.new(0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, -1)), "0.707106769 0.707106769 0 3.1415927410125732")
Is(Line(CFrame.fromAxisAngle(Vector3.new(1, 2, -3), math.pi - 0.0001)), "-0.267227888 -0.534539104 0.801783741 3.1415927410125732")
Is(Line(CFrame.fromAxisAngle(Vector3.new(1, 2, -3), math.pi - 0.0006)), "0.267225772 0.534550846 -0.801776648 3.1411044597625732")
"#,
    );
}

/// CFrame, Vector2 and Color3 compute in a playing client's float order (types::float32): values a Studio 0.744
/// playing client printed (tools/parity/probes/datatypes.luau, cframe_order.luau; tests/parity.rs guards every
/// matching line of those probes).
#[test]
fn cframe_and_colour_math_follow_a_playing_clients_float_order() {
    assert_script(
        r#"
local function F(...)
	local Out = {}
	for _, Value in { ... } do
		table.insert(Out, string.format("%.9g", Value))
	end
	return table.concat(Out, " ")
end
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
Is(F(CFrame.Angles(0, 0.753655374, 0):GetComponents()), "0 0 0 0.729192317 -0 0.684308827 0 1 -0 -0.684308827 0 0.729192317")
Is(tostring(CFrame.Angles(0.1, 0.2, 0.3)), "0, 0, 0, 0.936293423, -0.289629489, 0.198669329, 0.312991828, 0.944702566, -0.0978434011, -0.159345075, 0.153791994, 0.975170374")
local Order = CFrame.fromEulerAngles(0.7, -1.3, 2.1, Enum.RotationOrder.XZY)
Is(F(Order:GetComponents()), "0 0 0 -0.135045752 -0.863209426 0.486448526 -0.444133341 -0.386127561 -0.808486938 0.885724723 -0.325230747 -0.33123523")
Is(F(Order:ToEulerAngles(Enum.RotationOrder.XZY)), "-2.44159269 1.84159267 1.04159284")
-- lookAlong takes the direction itself; lookAt(at, at + direction) rounds the sum far from the origin
local Far, Direction = Vector3.new(1000.123, -2000.5, 3000.25), Vector3.new(0.3, 0.2, -0.9)
Is(F(CFrame.lookAlong(Far, Direction):GetComponents()), "1000.12299 -2000.5 3000.25 0.948683321 -0.0652328208 -0.309426397 -0 0.9784922 -0.20628427 0.316227794 0.19569844 0.928279161")
Is(F(CFrame.lookAt(Far, Far + Direction):GetComponents()), "1000.12299 -2000.5 3000.25 0.948676825 -0.0652278885 -0.30944714 -0 0.978498042 -0.206256106 0.316247076 0.195670381 0.928278446")
Is(F(CFrame.lookAt(Vector3.zero, Vector3.new(0, 10, 0)):GetComponents()), "0 0 0 0 1 -0 0 -0 -1 -1 0 -0")
-- the up vector is made a unit vector first; looking along it falls back to X, then to Y; the fallback starts below
-- |look x up| 5e-7; fromMatrix's missing Z column stays as the cross product unless its square is above 1e-12
-- (Studio 0.747, datatype_edges.luau and datatype_edges_more.luau `lookat`, `frommatrix`)
local Eye = Vector3.new(1, 2, 3)
Is(F(CFrame.lookAt(Eye, Vector3.new(4, 6, 8), Vector3.new(1, 1, 0)):GetComponents()), "1 2 3 -0.700139999 0.574285567 -0.424264073 0.700139999 0.435664922 -0.565685451 -0.140027985 -0.693103254 -0.707106829")
Is(F(CFrame.lookAt(Eye, Eye + Vector3.xAxis, Vector3.xAxis):GetComponents()), "1 2 3 0 0 -1 0 1 -0 1 0 -0")
Is(F(CFrame.lookAt(Eye, Eye + Vector3.zAxis, Vector3.zAxis):GetComponents()), "1 2 3 0 1 -0 1 0 -0 0 0 -1")
local Zero = CFrame.lookAt(Eye, Vector3.new(4, 6, 8), Vector3.zero)
assert(Zero.RightVector.X ~= Zero.RightVector.X and Zero.UpVector.Y ~= Zero.UpVector.Y, "a zero up vector is not-a-number")
Is(F(Zero.LookVector.X, Zero.LookVector.Y, Zero.LookVector.Z), "0.424264073 0.565685451 0.707106829")
Is(F(CFrame.lookAlong(Vector3.zero, Vector3.new(4.9999994e-7, 0, 1), Vector3.zAxis).RightVector.Y), "1")
Is(F(CFrame.lookAlong(Vector3.zero, Vector3.new(5e-7, 0, 1), Vector3.zAxis).RightVector.Y), "-1")
Is(F(CFrame.fromMatrix(Eye, Vector3.xAxis, Vector3.xAxis * 2):GetComponents()), "1 2 3 1 2 0 0 0 0 0 0 0")
Is(F(CFrame.fromMatrix(Eye, Vector3.new(1e-6, 0, 0), Vector3.yAxis).ZVector.Z), "9.99999997e-07")
Is(F(CFrame.fromMatrix(Eye, Vector3.new(1e-3, 0, 0), Vector3.new(0, 1e-3, 0)).ZVector.Z), "1")
-- Euler angles at gimbal lock: the first axis takes the free rotation, the last is +0 (G3D's toEulerAngles*)
Is(F(CFrame.fromEulerAnglesXYZ(0.3, math.pi / 2, 0.2):ToEulerAnglesXYZ()), "0.5 1.57079637 0")
Is(F(CFrame.fromEulerAnglesXYZ(0.3, -math.pi / 2, 0.2):ToEulerAnglesXYZ()), "0.100000001 -1.57079637 0")
Is(F(CFrame.fromEulerAnglesYXZ(math.pi / 2, 0.3, 0.2):ToOrientation()), "1.57079637 0.100000001 0")
Is(F(CFrame.fromEulerAngles(0.3, 0.2, math.pi / 2, Enum.RotationOrder.XZY):ToEulerAngles(Enum.RotationOrder.XZY)), "0.100000001 0 1.57079637")
Is(F(CFrame.new(0, 0, 0, 0, -1, 0, 1, 0, 0, 0, 0, 1):ToEulerAngles(Enum.RotationOrder.YZX)), "0 0 1.57079637")
Is(F(CFrame.new(0, 0, 0, 0, 0, 1, 0, 1, 0, -1, 0, 0):ToEulerAngles(Enum.RotationOrder.ZYX)), "0 1.57079637 -0")
local NanX, NanY, NanZ = CFrame.new(0, 0, 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0, 0 / 0):ToEulerAnglesXYZ()
assert(NanX ~= NanX, "not-a-number takes the lock branch")
Is(F(NanY, NanZ), "1.57079637 0")
-- Color3.fromRGB divides by 255, BrickColor multiplies by 1/255; pure red's hue is 1; fromHSV clamps the hue
Is(F(Color3.fromRGB(196, 40, 3).R, Color3.fromRGB(196, 40, 3).G, Color3.fromRGB(98, 37, 209).B), "0.768627465 0.156862751 0.819607854")
Is(F(BrickColor.new("Bright red").Color.R), "0.768627524")
Is(F(Color3.new(1, 0, 0):ToHSV()), "1 1 1")
Is(F(Color3.fromHSV(1, 1, 1).R, Color3.fromHSV(1.5, 1, 1).G, Color3.fromHSV(-0.25, 1, 1).B), "1 0 0")
"#,
    );
}

/// CFrame:Lerp blends the quaternions of rotations within about 2.2 degrees and slerps those farther apart, as a Studio
/// 0.746 playing client does (the components it printed; it switches between quaternion dots 0.99980998, which slerped,
/// and 0.99981022, which blended). Lerp between equal rotations was not-a-number for every alpha but 0 and 1, so a
/// tween of a part's CFrame to a goal with its own rotation turned the part not-a-number.
#[test]
fn cframe_lerp_blends_rotations_that_nearly_agree() {
    assert_script(
        r#"
local function F(...)
	local Out = {}
	for _, Value in { ... } do
		table.insert(Out, string.format("%.9g", Value))
	end
	return table.concat(Out, " ")
end
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
local Base = CFrame.Angles(0.3, 0.7, 0.2)
Is(F(Base:GetComponents()), "0 0 0 0.749596298 -0.151950687 0.64421767 0.376380503 0.898470879 -0.226026341 -0.544465959 0.411899477 0.730681717")
-- the same rotation comes back through its quaternion, a float step off
Is(F(Base:Lerp(Base, 0.3):GetComponents()), "0 0 0 0.749596238 -0.151950702 0.64421773 0.376380503 0.898470819 -0.226026326 -0.544466019 0.411899477 0.730681658")
Is(F(Base:Lerp(Base, -0.1):GetComponents()), "0 0 0 0.749596238 -0.151950657 0.64421767 0.376380444 0.898470879 -0.226026312 -0.544465959 0.411899447 0.730681658")
-- 0.03898 radians apart blends and 0.039 slerps: far outside 0..1, the two forms differ by 4e-5
local Near, Past = Base * CFrame.Angles(0, 0.03898, 0), Base * CFrame.Angles(0, 0.039, 0)
Is(F(Near:GetComponents()), "0 0 0 0.723921657 -0.151950687 0.672940195 0.384902894 0.898470879 -0.21118705 -0.572527111 0.411899477 0.708908796")
Is(F(Base:Lerp(Near, -2):GetComponents()), "0 0 0 0.797448635 -0.151950747 0.583940625 0.357652992 0.898470819 -0.254626215 -0.485962987 0.411899447 0.770829976")
Is(F(Base:Lerp(Near, 3):GetComponents()), "0 0 0 0.669367254 -0.151950628 0.727226496 0.400167853 0.898470819 -0.180598542 -0.62594974 0.411899447 0.662212729")
Is(F(Past:GetComponents()), "0 0 0 0.723908186 -0.151950687 0.672954679 0.384907097 0.898470879 -0.211179346 -0.572541296 0.411899477 0.708897352")
Is(F(Base:Lerp(Past, -2):GetComponents()), "0 0 0 0.797515154 -0.151950657 0.583849788 0.357623935 0.898470819 -0.254666984 -0.48587516 0.411899447 0.770885348")
Is(F(Base:Lerp(Past, 3):GetComponents()), "0 0 0 0.669270039 -0.151950687 0.727316082 0.400191993 0.898470879 -0.180545002 -0.626038373 0.411899418 0.662129045")
"#,
    );
}

/// CFrame.fromRotationBetweenVectors builds its rotation from the vectors as given, as a 0.747 playing client does to the
/// bit (the components it printed; tools/parity/probes/cframe_rotation_between.luau): the quaternion from the cross
/// product and sqrtf(|a|^2 |b|^2) + a . b, a half turn once that is below 1e-5 of the lengths' product, made unit twice.
/// It was nil.
#[test]
fn cframe_from_rotation_between_vectors_is_a_playing_clients() {
    assert_script(
        r#"
local function F(...)
	local Out = {}
	for _, Value in { ... } do
		table.insert(Out, string.format("%.17g", Value))
	end
	return table.concat(Out, " ")
end
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
local Between = CFrame.fromRotationBetweenVectors
-- X to Y: the second normalization shows in the last bit
Is(F(Between(Vector3.new(1, 0, 0), Vector3.new(0, 1, 0)):GetComponents()), "0 0 0 -1.1920928955078125e-07 -1.0000001192092896 0 1.0000001192092896 -1.1920928955078125e-07 0 0 0 1")
-- the vectors are not made unit first
Is(F(Between(Vector3.new(5, -1, 2), Vector3.new(5, -1, 2.001)):GetComponents()), "0 0 0 1 2.776740393173327e-09 -0.00016662759298924357 2.776740393173327e-09 1 3.3328698918921873e-05 0.00016662759298924357 -3.3328698918921873e-05 1")
Is(F(Between(Vector3.new(-0.352783203125, -1.8609619140625, 8.59466552734375), Vector3.new(5.274658203125, -6.84051513671875, -4.91058349609375)):GetComponents()), "0 0 0 0.58208644390106201 0.4637712836265564 0.66790091991424561 0.74346202611923218 0.02909928560256958 -0.66814488172531128 -0.32930189371109009 0.88547700643539429 -0.32785797119140625")
-- opposite: a half turn about (0, -a.z, a.y), since |a.x| <= |a.y|
Is(F(Between(Vector3.new(1, 2, 3), Vector3.new(-1, -2, -3)):GetComponents()), "0 0 0 -1.0000002384185791 -0 0 0 0.38461536169052124 -0.92307692766189575 0 -0.92307692766189575 -0.38461554050445557")
-- either side of the cutoff: 0.00445 rad from opposite is a half turn about Z, 0.004475 rad a rotation
Is(F(Between(Vector3.new(1, 0, 0), Vector3.new(-0.99999010562896729, -0.0044499854557216167, 0)):GetComponents()), "0 0 0 -1 -0 0 0 -1 0 -0 0 1")
Is(F(Between(Vector3.new(1, 0, 0), Vector3.new(-0.99998998641967773, -0.00447498494759202, 0)):GetComponents()), "0 0 0 -0.99998998641967773 0.0044753360562026501 -0 -0.0044753360562026501 -0.99998998641967773 0 0 0 1")
-- a zero vector: not-a-number
local Zero = { Between(Vector3.zero, Vector3.new(1, 0, 0)):GetComponents() }
for Index = 4, 12 do
	assert(Zero[Index] ~= Zero[Index], `component {Index} is {Zero[Index]}`)
end
"#,
    );
}

/// CFrame:AngleBetween answers in doubles from the stored floats, as a 0.747 playing client does to the bit
/// (tools/parity/probes/cframe_angle_between.luau): atan2(sqrt(1 - x^2), x) of the clamped cosine (trace(A^T B) - 1) / 2,
/// summed column by column, with the client's argument errors. It was a missing method.
#[test]
fn cframe_angle_between_is_a_playing_clients() {
    assert_script(
        r#"
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
local function Angle(A, B)
	return string.format("%.17g", A:AngleBetween(B))
end
local function M(...)
	return CFrame.new(0, 0, 0, ...)
end
Is(Angle(CFrame.identity, CFrame.Angles(0.5, 0, 0)), "0.50000002469944416")
-- a rotation against itself: its trace reads 2.15e-8 past 3 here, so the clamp gives 0 (not-a-number without it)
local Past = M(0.68016672134399414, 0.68180555105209351, 0.26928511261940002, 0.69895857572555542, -0.49245211482048035, -0.51860177516937256, -0.22097551822662354, 0.5409548282623291, -0.81150335073471069)
Is(Angle(Past, Past), "0")
-- and 8.1e-8 short of 3 here: atan2, where acos reads 0.0002853810724680844
local Short = M(0.76375752687454224, -0.44085046648979187, 0.47151371836662292, 0.18491798639297485, -0.55041778087615967, -0.81415331363677979, 0.61844944953918457, 0.7090071439743042, -0.3388645350933075)
Is(Angle(Short, Short), "0.00028538107245560946")
-- positions do not count; a matrix that is not a rotation goes through the same steps
Is(Angle(CFrame.new(1, 2, 3) * CFrame.Angles(0.3, 1.1, -0.4), CFrame.new(-5, 0, 9) * CFrame.Angles(0.2, 1.1, -0.4)), "0.099999571943821294")
Is(Angle(M(0, 0, 0, 0, 0, 0, 0, 0, 0), CFrame.identity), "2.0943951023931957")
Is(Angle(M(2, 0, 0, 0, 2, 0, 0, 0, 2), CFrame.identity), "0")
-- the client's errors: the count without a position, a wrong argument at the calling line
local Ok, Message = pcall(function()
	return CFrame.identity:AngleBetween()
end)
Is(Ok, false)
Is(Message, "Invalid number of arguments. CFrame:AngleBetween expected 2, got 1.")
Ok, Message = pcall(function()
	return CFrame.identity:AngleBetween(CFrame.identity, 1)
end)
Is(Message, "Invalid number of arguments. CFrame:AngleBetween expected 2, got 3.")
Ok, Message = pcall(function()
	return CFrame.identity:AngleBetween(Vector3.zero)
end)
assert(string.match(Message, ":%d+: invalid argument #2 %(CFrame expected, got Vector3%)$"), Message)
Ok, Message = pcall(function()
	return CFrame.identity.AngleBetween(5, CFrame.identity)
end)
assert(string.match(Message, ":%d+: invalid argument #1 to 'AngleBetween' %(CFrame expected, got number%)$"), Message)
"#,
    );
}

/// CFrame.new(x, y, z, qx, qy, qz, qw) makes the quaternion unit before the matrix, as a 0.747 playing client does to the
/// bit (tools/parity/probes/cframe_new_quat.luau; types::float32 rot_from_quat, Lerp's). It took the quaternion as unit:
/// a non-unit one gave a scaled matrix ((1, 2, 3, 4) read R00 -25), a zero one the identity, and a unit one could read
/// a float step off.
#[test]
fn cframe_new_from_a_quaternion_makes_it_unit_as_a_playing_client_does() {
    assert_script(
        r#"
local function F(...)
	local Out = {}
	for _, Value in { ... } do
		table.insert(Out, string.format("%.17g", Value))
	end
	return table.concat(Out, " ")
end
local function Is(Got, Want)
	assert(Got == Want, `got "{Got}", expected "{Want}"`)
end
Is(F(CFrame.new(1, 2, 3, 1, 2, 3, 4):GetComponents()), "1 2 3 0.13333332538604736 -0.66666668653488159 0.7333332896232605 0.93333333730697632 0.33333331346511841 0.13333335518836975 -0.33333331346511841 0.66666662693023682 0.66666668653488159")
Is(F(CFrame.new(1, 2, 3, 0, 0, 1, 1):GetComponents()), "1 2 3 5.9604644775390625e-08 -0.99999994039535522 0 0.99999994039535522 5.9604644775390625e-08 0 0 0 1")
-- a unit quaternion is made unit again: 90 degrees about Z reads a float step past 1
Is(F(CFrame.new(1, 2, 3, 0, 0, 0.70710676908493042, 0.70710676908493042):GetComponents()), "1 2 3 -1.1920928955078125e-07 -1.0000001192092896 0 1.0000001192092896 -1.1920928955078125e-07 0 0 0 1")
Is(F(CFrame.new(1, 2, 3, -0, -0, -0.70710676908493042, -0.70710676908493042):GetComponents()), "1 2 3 -1.1920928955078125e-07 -1.0000001192092896 0 1.0000001192092896 -1.1920928955078125e-07 0 0 0 1")
Is(F(CFrame.new(90.521240234375, -85.29052734375, 24.566650390625, -0.2734495997428894, 0.62109988927841187, -0.66557836532592773, -0.3105892539024353):GetComponents()), "90.521240234375 -85.29052734375 24.566650390625 -0.65751934051513672 -0.75312197208404541 -0.021809607744216919 0.073763936758041382 -0.035538434982299805 -0.99664229154586792 0.74981820583343506 -0.65692025423049927 0.078920483589172363")
-- a squared length past the float range scales the quaternion to zero: the identity
Is(F(CFrame.new(0, 0, 0, -6.2588892878193584e+29, 2.3618013992074302e+28, 2.2817638041885361e+29, -7.4541315783132245e+29):GetComponents()), "0 0 0 1 0 -0 -0 1 0 0 0 1")
-- a zero quaternion: not-a-number
local Zero = { CFrame.new(1, 2, 3, 0, 0, 0, 0):GetComponents() }
Is(F(Zero[1], Zero[2], Zero[3]), "1 2 3")
for Index = 4, 12 do
	assert(Zero[Index] ~= Zero[Index], `component {Index} is {Zero[Index]}`)
end
"#,
    );
}

/// Every CFrame constructor, member, method, deprecated alias and operator gives the same bits run after run
/// (cframe_golden/ops.txt, printed with %.17g), and a misuse gives the same error text. The misuse texts are a playing
/// client's since 2026-11-21 (Studio 0.747, tools/parity/probes/datatype_errors.luau: `invalid argument #2 (Vector3
/// expected, got number)`, `Unable to cast double to CoordinateFrame`, `Invalid number of arguments: 4`; they were
/// mlua's conversion errors); err2 asks for five arguments, since CFrame.new("a", 2, 3) reads "a" as 0, as a client does.
/// The values are a playing client's order of float operations since 2026-11-07 (types::float32; 22 lines moved in
/// their last digits from glam's quaternion and 4x4 forms: the Euler and look constructors, Inverse, Lerp,
/// Orthonormalize, the spaces and the decompositions).
#[test]
fn cframe_operations_keep_their_values_bit_for_bit() {
    let lines = assert_script(include_str!("cframe_golden/ops.luau"));
    let expected: Vec<String> = include_str!("cframe_golden/ops.txt").lines().map(|line| format!("print: {line}")).collect();
    for (index, (got, want)) in lines.iter().zip(&expected).enumerate() {
        assert_eq!(got, want, "line {}", index + 1);
    }
    assert_eq!(lines.len(), expected.len());
}

/// The work-clock profile (`R_INTERFACE_LUAU_PROFILE_CLOCK=work`) weighs stacks by what the work clock charged, not by
/// the host's time: a CFrame member read costs the 15 ns host call the model fitted to Studio, plus its
/// instructions, however long the emulator's Rust takes, and the weights add up to the charge. (The host-time
/// profile put a CFrame operation at 350-1,400 ns before CFrame was native.)
#[test]
fn the_work_clock_profile_weighs_stacks_by_the_charge() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("r-engine-work-profile-{}-{stamp}", std::process::id()));
    let engine: Rc<Engine> = Engine::new(Options::default()).expect("engine");
    let lua = Lua::new();
    crate::luau_profile::begin_time_at(path.clone(), true, true);
    let guard = crate::luau_profile::ProfileGuard;
    engine_lua::start(&lua, &engine).expect("start");
    crate::luau_profile::install(&lua);
    engine_lua::modules::interpret_all(&lua, &engine);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let source = r#"
        local Frame = CFrame.new(1, 2, 3)
        local Sink
        local function Reads()
            for _ = 1, 20000 do
                Sink = Frame * Frame
            end
        end
        local function Adds()
            for Index = 1, 20000 do
                Sink = Index + 1
            end
        end
        Reads()
        Adds()
    "#;
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    match call.outcome().unwrap() {
        CallOutcome::Failed(message, _) => panic!("test script failed: {message}"),
        // (what it charged is read now: a script that waited would leave what follows its wait unmeasured)
        CallOutcome::Pending => panic!("the measured script waits"),
        CallOutcome::Finished(_) => {}
    }
    let charged = {
        let state = engine.state.borrow();
        let counters = unsafe { &*state.sched.vm_counters.expect("VM counters") };
        (state.sched.work.get() + state.sched.work_drained.get() + crate::cost::luau(counters)) * 1e6
    };
    drop(guard);
    let text = std::fs::read_to_string(&path).expect("profile");
    let _ = std::fs::remove_file(&path);
    let weight = |name: &str| -> f64 {
        text.lines()
            .filter(|line| line.contains(&format!(";{name} Test:")))
            .map(|line| line.rsplit_once(' ').unwrap().1.parse::<f64>().unwrap())
            .sum()
    };
    let total: f64 = text.lines().map(|line| line.rsplit_once(' ').unwrap().1.parse::<f64>().unwrap()).sum();
    assert!((total - charged).abs() <= charged * 0.02, "{total} microseconds profiled, {charged} charged");
    // a loop step is about 1.5 ns of instructions (cost.rs INTERPRETED_OPS: 0.48 an ADD or FORNLOOP); the product adds the 21 ns of
    // cframe.rs price::MUL_CFRAME: 20-35 ns a step, whatever the host takes
    let (reads, adds) = (weight("Reads") / 20.0, weight("Adds") / 20.0); // nanoseconds a step
    assert!((20.0..35.0).contains(&reads), "a CFrame * CFrame charges {reads} ns\n{text}");
    assert!((1.0..3.0).contains(&adds), "an addition step charges {adds} ns\n{text}");
}

/// CFrame math is native code, as in Roblox: reading a member, calling a method or an operator runs no
/// instruction of the engine's own Luau (it used to run about four per operation: an __index function and a
/// converting wrapper). The work clock charges the script what Studio spends on each (cframe.rs `price`,
/// nanoseconds beyond the instructions that reach it; it charged one or two flat host calls of
/// cost.rs LUAU_HOSTCALL before).
#[test]
fn cframe_operations_run_natively_and_keep_their_work_clock_charge() {
    let engine: Rc<Engine> = Engine::new(Options::default()).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    engine_lua::modules::interpret_all(&lua, &engine);
    let counters = || {
        let pointer = engine.state.borrow().sched.vm_counters.expect("VM counters");
        let counters = unsafe { &*pointer };
        (counters.hostnanos, crate::cost::host_instructions(counters))
    };
    let run = |loops: u32| {
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
        };
        let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
        let source = format!(
            r#"
            local A = CFrame.new(1, 2, 3) * CFrame.Angles(0.3, 0.4, 0.5)
            local B = CFrame.new(-4.5, 0.25, 6)
            local P = Vector3.new(0.5, -1.25, 2)
            local Sink
            for _ = 1, {loops} do
                Sink = A.Position
                Sink = A.LookVector
                Sink = A * B
                Sink = A * P
                Sink = A + P
                Sink = A:Inverse()
                Sink = A:ToAxisAngle()
                Sink = A:PointToWorldSpace(P)
                Sink = A:ToWorldSpace(B)
                Sink = A:Lerp(B, 0.5)
            end
            "#
        );
        let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
        let before = counters();
        let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
        match call.outcome().unwrap() {
            CallOutcome::Failed(message, _) => panic!("test script failed: {message}"),
            CallOutcome::Pending => panic!("the measured script waits"),
            CallOutcome::Finished(_) => {}
        }
        let after = counters();
        (after.0 - before.0, after.1 - before.1)
    };
    run(0); // (the libraries resolve their members on first use)
    let (none_calls, none_ops) = run(0);
    let (hundred_calls, hundred_ops) = run(100);
    // 100 rounds of: Position and LookVector (1 each), a product of CFrames (21), of a CFrame and a vector (11), a sum (21),
    // Inverse (26), ToAxisAngle (10), PointToWorldSpace (8), ToWorldSpace (10) and Lerp (66): the parity bench's prices where it has a
    // row outside its held-out third (cframe.rs `price`), the rig frame's for the others
    assert_eq!(hundred_calls - none_calls, 100 * (1 + 1 + 21 + 11 + 21 + 26 + 10 + 8 + 10 + 66));
    assert_eq!(hundred_ops - none_ops, 0, "a CFrame operation ran engine Luau");
}

/// ColorSequence, Axes and PathWaypoint as a playing client makes and compares them (Roblox 0.747;
/// tools/parity/probes/loopback/remote_datatypes.luau sends each): two colours are kept within 0 to 1 (NaN as it is), a
/// keypoint's colour outside them is refused after the count and order checks and before the end times'; an Axes given a face
/// holds its axis and both of the axis's faces; two PathWaypoints are equal when their Position and Action are, whatever their
/// Labels.
#[test]
fn colour_sequences_axes_and_waypoints_are_a_playing_clients() {
    assert_script(
        r#"
        local Keys = ColorSequence.new(Color3.new(0 / 0, 2, -3), Color3.new(math.huge, -math.huge, 0.5)).Keypoints
        local First, Last = Keys[1].Value, Keys[2].Value
        assert(First.R ~= First.R and First.G == 1 and First.B == 0, tostring(First))
        assert(Last == Color3.new(1, 0, 0.5), tostring(Last))
        local CK = ColorSequenceKeypoint.new
        local function Fails(Message, Keypoints)
            local Ok, Problem = pcall(ColorSequence.new, Keypoints)
            assert(not Ok and string.find(tostring(Problem), Message, 1, true), tostring(Problem))
        end
        local Over, White = Color3.new(2, 0, 0), Color3.new(1, 1, 1)
        Fails("ColorSequence: color value out of range", { CK(0, Color3.new(-0.5, 0, 0)), CK(1, White) })
        Fails("ColorSequence: color value out of range", { CK(0.5, Over), CK(1, White) })
        Fails("ColorSequence: all keypoints must be ordered by time", { CK(0, White), CK(0.5, Over), CK(0.4, White), CK(1, White) })
        Fails("ColorSequence: requires at least 2 keypoints", { CK(0, Over) })
        local Turned = Axes.new(Enum.Axis.X, Enum.NormalId.Top)
        local On = {}
        for _, Name in { "X", "Y", "Z", "Top", "Bottom", "Left", "Right", "Back", "Front" } do
            if Turned[Name] then
                table.insert(On, Name)
            end
        end
        assert(table.concat(On, ",") == "X,Y,Top,Bottom,Left,Right", table.concat(On, ","))
        local Jump, Walk = Enum.PathWaypointAction.Jump, Enum.PathWaypointAction.Walk
        local Waypoint = PathWaypoint.new(Vector3.new(1, 2, 3), Jump, "l")
        assert(Waypoint == PathWaypoint.new(Vector3.new(1, 2, 3), Jump, "m"), "the label is not compared")
        assert(Waypoint ~= PathWaypoint.new(Vector3.new(1, 2, 3), Walk, "l") and Waypoint ~= PathWaypoint.new(Vector3.new(1, 2, 4), Jump, "l"))
        assert(Waypoint ~= PathWaypoint.new() and PathWaypoint.new() == PathWaypoint.new())
        "#,
    );
}

/// tostring of each datatype, Color3's hex and arithmetic, and the constructors whose results it shows, as a playing client
/// prints them (Studio 0.744, tools/parity/probes/tostring.luau): 9 significant digits for UDim, Vector2, CFrame, Rect, Ray,
/// Region3 and PhysicalProperties, 6 for Color3, NumberRange, the sequences and TweenInfo's times, Faces by NormalId value,
/// Axes by axis only, a DateTime as its milliseconds.
#[test]
fn datatypes_print_as_a_playing_client_does() {
    assert_script(
        r##"
        local function Is(Value, Text)
            local Got = tostring(Value)
            assert(Got == Text, `{Text} printed as {Got}`)
        end
        local Third = 1 / 3
        Is(UDim.new(Third, 7), "0.333333343, 7")
        Is(UDim2.new(Third, 7, -2.5, -9), "{0.333333343, 7}, {-2.5, -9}")
        Is(UDim2.new(1e-7, 0, -0, 1), "{1.00000001e-07, 0}, {-0, 1}")
        Is(Vector2.new(1e-7, 1e20), "1.00000001e-07, 1.00000002e+20")
        Is(Vector3int16.new(1.5, -1.5, 2.7), "1, -1, 2")
        Is(Vector3int16.new(32768, -32769, 65537), "-32768, 32767, 1")
        Is(CFrame.new(Third, -2.5, 1e20), "0.333333343, -2.5, 1.00000002e+20, 1, 0, 0, 0, 1, 0, 0, 0, 1")
        Is(Color3.new(Third, 0.1, 2 / 3), "0.333333, 0.1, 0.666667")
        Is(Color3.new(1e-7, 0.123456789, 1e-20), "1e-07, 0.123457, 1e-20")
        Is(Rect.new(Third, -2.5, 0.1, 1e20), "0.100000001, -2.5, 0.333333343, 1.00000002e+20")
        Is(NumberRange.new(Third, 2.5), "0.333333 2.5 ")
        Is(NumberSequence.new({ NumberSequenceKeypoint.new(0, Third, 0.1), NumberSequenceKeypoint.new(1, -2.5, 0) }), "0 0.333333 0.1 1 -2.5 0 ")
        Is(NumberSequenceKeypoint.new(0.25, Third, 0.5), "0.25 0.333333 0.5 ")
        Is(ColorSequence.new({ ColorSequenceKeypoint.new(0, Color3.new(Third, 0.1, 2 / 3)), ColorSequenceKeypoint.new(1, Color3.new(1, 0, 0.25)) }),
            "0 0.333333 0.1 0.666667 0 1 1 0 0.25 0 ")
        Is(Ray.new(Vector3.new(Third, -2.5, 0.1), Vector3.new(1e20, -0, 1e-7)), "{0.333333343, -2.5, 0.100000001}, {1.00000002e+20, -0, 1.00000001e-07}")
        Is(Region3.new(Vector3.new(-Third, -2.5, 0), Vector3.new(1, 2.25, 0.1)), "0.333333313, -0.125, 0.0500000007, 1, 0, 0, 0, 1, 0, 0, 0, 1; 1.33333337, 4.75, 0.100000001")
        Is(Region3int16.new(Vector3int16.new(-1, 2, 3), Vector3int16.new(4, 5, 6)), "-1, 2, 3; 4, 5, 6")
        Is(TweenInfo.new(0.1, Enum.EasingStyle.Sine, Enum.EasingDirection.In, -1, true, Third), "Time:0.1 DelayTime:0.333333 RepeatCount:-1 Reverses:True EasingDirection:In EasingStyle:Sine")
        Is(Axes.new(Enum.NormalId.Left, Enum.NormalId.Top), "X, Y")
        Is(Faces.new(Enum.NormalId.Top, Enum.NormalId.Left, Enum.NormalId.Back), "Top, Back, Left")
        Is(PhysicalProperties.new(Enum.Material.Wood), "0.349999994, 0.479999989, 0.200000003, 1, 1, 0.25")
        Is(PhysicalProperties.new(Third, 0.1, 0.25, 2, 3), "0.333333343, 0.100000001, 0.25, 2, 3, 1")
        Is(DateTime.fromUnixTimestampMillis(1700000000123), "1700000000123")
        Is(PathWaypoint.new(Vector3.new(Third, 2, 3), Enum.PathWaypointAction.Jump, "label"), "{0.333333343, 2, 3}, Jump, label")
        Is(PathWaypoint.new(), "{0, 0, 0}, Walk, ")
        local Params = RaycastParams.new()
        Params.FilterDescendantsInstances = { workspace }
        Params.IgnoreWater = true
        Is(Params, "RaycastParams{IgnoreWater=true, Margin=0, SizeGradient=0, BruteForceAllSlow=false, RespectCanCollide=false, CollisionGroup=Default, FilterDescendantsInstances={Workspace}}")
        local Overlap = OverlapParams.new()
        Overlap.FilterDescendantsInstances = { workspace, workspace }
        Is(Overlap, "OverlapParams{MaxParts=0, Tolerance=0, BruteForceAllSlow=false, RespectCanCollide=false, CollisionGroup=Default, FilterDescendantsInstances={2 instances...}}")
        Is(CatalogSearchParams.new(), "CatalogSearchParams{SearchKeyword=, CategoryFilter=None, SortType=Relevance, SortAggregation=AllTime, SalesTypeFilter=All, CreatorName=, Limit=30, CreatorType=All, BundleTypes=, AssetTypes=, IncludeOffSale=false}")
        Is(Path2DControlPoint.new(), "Path2DControlPoint { Position = {0, 0}, {0, 0}, LeftTangent = {0, 0}, {0, 0}, RightTangent = {0, 0}, {0, 0} }")
        -- Color3: lower-case hex rounded half away from zero, one message for every malformed hex string, no arithmetic
        local Hexes = {}
        for _, Color in { Color3.new(0.5, 0.5, 0.5), Color3.new(Third, 2 / 3, 1), Color3.new(-0.1, 1.5, 0.5), Color3.new(0.5 / 255, 1.5 / 255, 2.5 / 255) } do
            table.insert(Hexes, Color:ToHex())
        end
        assert(table.concat(Hexes, " ") == "808080 55aaff 00ff80 010203", table.concat(Hexes, " "))
        for _, Text in { "ZZZ", "#12", "1234567", "", " #ABC", "#GGGGGG", "\195\132BC" } do
            local Ok, Message = pcall(Color3.fromHex, Text)
            assert(not Ok and Message == "Unable to convert characters to hex value", tostring(Message))
        end
        for _, Case in { { "add", function(A, B) return A + B end }, { "sub", function(A, B) return A - B end }, { "mul", function(A, B) return A * B end } } do
            local Ok, Message = pcall(Case[2], Color3.new(0.5, 0.25, 1), Color3.new(0.25, 0.5, 0))
            assert(not Ok and string.find(tostring(Message), `attempt to perform arithmetic %({Case[1]}%) on Color3$`), tostring(Message))
        end
        assert(not pcall(function() return -Color3.new() end) and not pcall(function() return Color3.new() * 2 end))
        "##,
    );
}

/// `CFrame:FuzzyEq(other, eps = 1e-5)` answers as a client does (measured in a playing client, Studio 0.744; the parity probe
/// cframe_fuzzyeq keeps the rules): position component by component within `|eps| * (|a| + 1)` of self's component `a`, rotation
/// by `sqrt(sum of (Ra^T Rb - I)^2) / sqrt(2) <= |eps|` in single precision, eps checked to be at most 0.1 in size, and the
/// client's argument errors. The near pairs are ones the client decided where the same formula in double precision, or on
/// the plain difference of the matrices, decides the other way.
#[test]
fn cframe_fuzzy_eq_answers_as_a_client_does() {
    assert_script(
        r##"
        local I = CFrame.identity
        -- position: the default eps is 1e-5 as a float, and the tolerance grows with self's component only
        assert(CFrame.new(1e-5, 0, 0):FuzzyEq(I) and I:FuzzyEq(CFrame.new(0, 1e-5, 0)))
        assert(CFrame.new(1.0000001e-5, 0, 0):FuzzyEq(I), "self's 1e-5 widens its own tolerance")
        assert(not I:FuzzyEq(CFrame.new(0, 1.0000001e-5, 0)), "the other's does not")
        assert(CFrame.new(1, 0, 0):FuzzyEq(CFrame.new(1.125, 0, 0), 0.0625) and not CFrame.new(1, 0, 0):FuzzyEq(CFrame.new(1.125 + 2 ^ -23, 0, 0), 0.0625))
        assert(CFrame.new(1e10, 0, 0):FuzzyEq(CFrame.new(1e10 + 1000, 0, 0), 0.1), "relative to the component's size")
        assert(CFrame.new(math.huge, 0, 0):FuzzyEq(CFrame.new(math.huge, 0, 0)) and not CFrame.new(math.huge, 0, 0):FuzzyEq(I, 0.1))
        assert(CFrame.new(0.0099, 0.0099, 0.0099):FuzzyEq(I, 0.01), "component by component, not a distance")
        assert(not CFrame.new(0 / 0, 0, 0):FuzzyEq(CFrame.new(0 / 0, 0, 0)))
        -- eps: a float, its size, NaN fails, 0 still takes equal CFrames
        assert(CFrame.new(0.01, 0, 0):FuzzyEq(I, 0.0099999997), "0.0099999997 is 0.01 as a float")
        assert(CFrame.new(1e-6, 0, 0):FuzzyEq(I, -0.0001) and I:FuzzyEq(I, 0) and not CFrame.new(1e-6, 0, 0):FuzzyEq(I, 0))
        assert(not I:FuzzyEq(I, 0 / 0) and I:FuzzyEq(I, 0.1000000001) and I:FuzzyEq(I, -0.1))
        -- rotation: the angle between them (2 asin(eps / 2) exactly), and a plain distance for matrices that are not rotations
        local W = 10 ^ 7
        local function Turn(X, Y, Z)
            local N = W * W + X * X + Y * Y + Z * Z
            return CFrame.new(0, 0, 0, (W * W + X * X - Y * Y - Z * Z) / N, 2 * (X * Y - W * Z) / N, 2 * (X * Z + W * Y) / N,
                2 * (X * Y + W * Z) / N, (W * W - X * X + Y * Y - Z * Z) / N, 2 * (Y * Z - W * X) / N,
                2 * (X * Z - W * Y) / N, 2 * (Y * Z + W * X) / N, (W * W - X * X - Y * Y + Z * Z) / N)
        end
        assert(Turn(500623, 0, 0):FuzzyEq(I, 0.1) and not Turn(500628, 0, 0):FuzzyEq(I, 0.1), "0.1 turns at 1.00042 eps")
        assert(I:FuzzyEq(Turn(0, 500623, 0), 0.1) and not I:FuzzyEq(Turn(0, 0, 500628), 0.1), "either way round, any axis")
        assert(CFrame.new(0, 0, 0, 1.141421, 0, 0, 0, 1, 0, 0, 0, 1):FuzzyEq(I, 0.1) and not CFrame.new(0, 0, 0, 1.141422, 0, 0, 0, 1, 0, 0, 0, 1):FuzzyEq(I, 0.1))
        assert(CFrame.new(0, 0, 0, 1, 0.14142, 0, 0, 1, 0, 0, 0, 1):FuzzyEq(I, 0.1) and not CFrame.new(0, 0, 0, 1, 0.141422, 0, 0, 1, 0, 0, 0, 1):FuzzyEq(I, 0.1))
        for _, Case in {
            { false, 0.05, { 1, 0, 0, 0, 1, 0, 0, 0, 1 }, { 0.999878824, -0.00312961265, -0.0152577423, 0.0038508235, 0.998865187, 0.0474706739, 0.0150918644, -0.0475236662, 0.998756111 } },
            { false, 0.05, { 1, 0, 0, 0, 1, 0, 0, 0, 1 }, { 0.999878705, -0.00312961289, -0.0152577423, 0.00385082304, 0.998865187, 0.0474706739, 0.0150918607, -0.0475236699, 0.998756111 } },
            { true, 0.05, { 1, 0, 0, 0, 1, 0, 0, 0, 1 }, { 0.999878526, -0.00312961242, -0.0152577441, 0.0038508235, 0.998865366, 0.0474706739, 0.0150918635, -0.0475236699, 0.998755991 } },
            { true, 0.05, { 1, 0, 0, 0, 1, 0, 0, 0, 1 }, { 0.999878705, -0.00312961242, -0.0152577423, 0.0038508235, 0.998865187, 0.0474706739, 0.0150918635, -0.0475236662, 0.998755991 } },
            { true, 0.05, { -0.0691823885, 0.0880503133, -0.993710697, 0.968553483, -0.232704401, -0.0880503133, -0.238993704, -0.968553483, -0.0691823885 }, { -0.0645823926, 0.137504831, -0.988393366, 0.96857965, -0.229741171, -0.0952492356, -0.240171924, -0.963489175, -0.118347161 } },
            { true, 0.05, { -0.0691823885, 0.0880503133, -0.993710697, 0.968553483, -0.232704401, -0.0880503133, -0.238993704, -0.968553483, -0.0691823885 }, { -0.0645823926, 0.137504846, -0.988393426, 0.968579531, -0.229741171, -0.0952492133, -0.24017188, -0.963489175, -0.118347161 } },
            { false, 0.05, { -0.360000014, -0.864000022, -0.351999998, 0.479999989, 0.151999995, -0.864000022, 0.800000012, -0.479999989, 0.360000014 }, { -0.32706365, -0.871845067, -0.364575863, 0.516429842, 0.158191398, -0.841591179, 0.79140985, -0.463531762, 0.398508191 } },
            { false, 0.05, { -0.360000014, -0.864000022, -0.351999998, 0.479999989, 0.151999995, -0.864000022, 0.800000012, -0.479999989, 0.360000014 }, { -0.32706365, -0.871845067, -0.364575893, 0.516429842, 0.158191383, -0.841591179, 0.79140985, -0.463531703, 0.398508161 } },
        } do
            local A, B = CFrame.new(0, 0, 0, table.unpack(Case[3])), CFrame.new(0, 0, 0, table.unpack(Case[4]))
            -- (as self:FuzzyEq(other): this close, the sum of squares runs over the matrix the other way round from the other side, and can
            -- land a float step apart)
            assert(A:FuzzyEq(B, Case[2]) == Case[1], "a near pair the client decided " .. tostring(Case[1]))
        end
        -- the client's errors: argument errors from the calling line, the count and range ones without it
        local function Fails(Pattern, Function)
            local Ok, Message = pcall(Function)
            assert(not Ok and type(Message) == "string" and string.find(Message, Pattern), tostring(Message))
        end
        Fails("^Invalid number of arguments: 1, CFrame%.FuzzyEq expects 2 or 3%.$", function() return I:FuzzyEq() end)
        Fails("^Invalid number of arguments: 0, CFrame%.FuzzyEq expects 2 or 3%.$", function() return I.FuzzyEq() end)
        Fails("^Test:%d+: invalid argument #1 to 'FuzzyEq' %(CFrame expected, got number%)$", function() return I.FuzzyEq(5, I, "x") end)
        Fails("^Test:%d+: invalid argument #2 %(CFrame expected, got nil%)$", function() return I:FuzzyEq(nil, 5) end)
        Fails("^Test:%d+: invalid argument #2 %(CFrame expected, got Vector3%)$", function() return I:FuzzyEq(Vector3.zero) end)
        Fails("^Test:%d+: invalid argument #2 %(CFrame expected, got Instance%)$", function() return I:FuzzyEq(Instance.new("Folder")) end)
        Fails("^Test:%d+: invalid argument #3 %(number expected, got nil%)$", function() return I:FuzzyEq(I, nil) end)
        Fails("^Test:%d+: invalid argument #3 %(number expected, got string%)$", function() return I:FuzzyEq(I, "abc") end)
        Fails("^The eps value provided to FuzzyEq should be a small positive value <= 0%.1$", function() return I:FuzzyEq(I, "5") end)
        Fails("^The eps value provided to FuzzyEq should be a small positive value <= 0%.1$", function() return I:FuzzyEq(I, -0.10000001) end)
        Fails("^The eps value provided to FuzzyEq should be a small positive value <= 0%.1$", function() return I:FuzzyEq(I, math.huge) end)
        assert(CFrame.new(1e-6, 0, 0):FuzzyEq(I, "0.01") and I:FuzzyEq(I, 0.01, "extra") and select("#", I:FuzzyEq(I)) == 1)
        assert(CFrame.FuzzyEq == nil and type(I.FuzzyEq) == "function")
        "##,
    );
}

/// The proxy value types (RaycastParams, OverlapParams, RaycastResult, Axes, Faces, CatalogSearchParams, Path2DControlPoint,
/// PathWaypoint, DockWidgetPluginGuiInfo, SecurityCapabilities, ValueCurveKey) raise for a key they have no member for, as a
/// 0.747 playing client and server do (tools/parity/probes/proxy_values.luau): a read names a string key quoted, or unquoted
/// for RaycastParams, OverlapParams and SecurityCapabilities, which take no number key either; a write names the key unquoted
/// and a member a script may only read as read-only; any other key raises Luau's argument error at the script's line. The
/// members a script may use keep working, with their defaults.
#[test]
fn proxy_values_raise_for_keys_they_have_no_member_for() {
    assert_script(
        r#"
        local Box = Instance.new("Part")
        Box.Anchored = true
        Box.Size = Vector3.new(4, 1, 4)
        Box.Position = Vector3.new(0, 900, 0)
        Box.Parent = workspace
        local Params = RaycastParams.new()
        Params.FilterType = Enum.RaycastFilterType.Include
        Params.FilterDescendantsInstances = { Box }
        local Hit = workspace:Raycast(Vector3.new(0, 950, 0), Vector3.new(0, -100, 0), Params)
        assert(typeof(Hit) == "RaycastResult")
        local function Fails(Expected, Function)
            local Ok, Message = pcall(Function)
            assert(not Ok and Message == Expected, tostring(Message) .. " (expected " .. Expected .. ")")
        end
        local function FailsHere(Pattern, Function)
            local Ok, Message = pcall(Function)
            assert(not Ok and string.find(tostring(Message), "^Test:%d+: " .. Pattern .. "$"), tostring(Message))
        end
        for _, Case in {
            { "RaycastParams", RaycastParams.new(), false },
            { "OverlapParams", OverlapParams.new(), false },
            { "SecurityCapabilities", SecurityCapabilities.new(), false },
            { "RaycastResult", Hit, true },
            { "Axes", Axes.new(Enum.Axis.X), true },
            { "Faces", Faces.new(Enum.NormalId.Top), true },
            { "CatalogSearchParams", CatalogSearchParams.new(), true },
            { "Path2DControlPoint", Path2DControlPoint.new(), true },
            { "PathWaypoint", PathWaypoint.new(), true },
            { "DockWidgetPluginGuiInfo", DockWidgetPluginGuiInfo.new(), true },
            { "ValueCurveKey", ValueCurveKey.new(0, 1), true },
        } do
            local Name, Value, Quoted = Case[1], Case[2], Case[3]
            if Quoted then
                Fails(`'Nope' is not a valid member of {Name}`, function() return Value.Nope end)
                Fails(`'Nope' is not a valid member of {Name}`, function() return Value:Nope() end)
                Fails(`'1.5' is not a valid member of {Name}`, function() return Value[1.5] end)
            else
                Fails(`Nope is not a valid member of {Name}`, function() return Value.Nope end)
                Fails(`Nope is not a valid member of {Name}`, function() return Value:Nope() end)
                FailsHere("invalid argument #2 %(string expected, got number%)", function() return Value[1.5] end)
            end
            FailsHere("invalid argument #2 %(string expected, got boolean%)", function() return Value[true] end)
            Fails(`Nope is not a valid member of {Name}`, function() Value.Nope = 1 end)
            Fails(`1 is not a valid member of {Name}`, function() Value[1] = 1 end)
            FailsHere("invalid argument #2 %(string expected, got boolean%)", function() Value[true] = 1 end)
        end
        Fails("Distance member of RaycastResult is read-only and cannot be assigned to", function() Hit.Distance = 1 end)
        Fails("X member of Axes is read-only and cannot be assigned to", function() Axes.new().X = true end)
        Fails("Front member of Faces is read-only and cannot be assigned to", function() Faces.new().Front = true end)
        Fails("Label member of PathWaypoint is read-only and cannot be assigned to", function() PathWaypoint.new().Label = "x" end)
        Fails("AddToFilter is not a valid member of RaycastParams", function() RaycastParams.new().AddToFilter = 1 end)
        Fails("'InitialDockState' is not a valid member of DockWidgetPluginGuiInfo", function() return DockWidgetPluginGuiInfo.new().InitialDockState end)
        -- the members a script uses, with their defaults
        local Raycast = RaycastParams.new()
        assert(Raycast.FilterType == Enum.RaycastFilterType.Exclude and Raycast.Margin == 0 and Raycast.SizeGradient == 0 and Raycast.BruteForceAllSlow == false)
        assert(Raycast.ExcludeInstances == nil and Raycast.IncludeInstances == nil and #Raycast.FilterDescendantsInstances == 0 and type(Raycast.AddToFilter) == "function")
        Raycast.Margin = 2
        assert(Raycast.Margin == 2)
        local Overlap = OverlapParams.new()
        assert(Overlap.FilterType == Enum.RaycastFilterType.Exclude and Overlap.MaxParts == 0 and Overlap.Tolerance == 0 and Overlap.BruteForceAllSlow == false)
        local Catalog = CatalogSearchParams.new()
        assert(Catalog.MinPrice == 0 and Catalog.MaxPrice == 2147483647 and Catalog.CreatorId == 0 and Catalog.Limit == 30)
        Catalog.SearchKeyword = "hat"
        assert(Catalog.SearchKeyword == "hat")
        assert(Hit.Instance == Box and Hit.Distance == 49.5 and Hit.Material == Enum.Material.Plastic)
        "#,
    );
}

/// RaycastResult and DockWidgetPluginGuiInfo print and compare as a 0.747 playing client's (tools/parity/probes/proxy_values.luau):
/// a result names its part and its vectors with 9 significant digits; a dock info prints its seven fields and checks each
/// argument it is given.
#[test]
fn raycast_results_and_dock_widget_infos_print_and_compare_as_a_client_does() {
    assert_script(
        r#"
        local Box = Instance.new("Part")
        Box.Name = "Probe Box"
        Box.Anchored = true
        Box.Size = Vector3.new(4, 1, 4)
        Box.Position = Vector3.new(1 / 3, 900, -2.25)
        Box.Parent = workspace
        local Params = RaycastParams.new()
        Params.FilterType = Enum.RaycastFilterType.Include
        Params.FilterDescendantsInstances = { Box }
        local function Cast(X)
            return workspace:Raycast(Vector3.new(X, 950, -2.25), Vector3.new(0, -100, 0), Params)
        end
        local Hit = Cast(1 / 3)
        assert(tostring(Hit) == "RaycastResult{Probe Box @ 0.333333343, 900.5, -2.25; normal = 0, 1, 0; material = Plastic}", tostring(Hit))
        assert(tostring(Cast(0.1)) == "RaycastResult{Probe Box @ 0.100000001, 900.5, -2.25; normal = 0, 1, 0; material = Plastic}", tostring(Cast(0.1)))
        assert(Hit == Cast(1 / 3) and Hit ~= Cast(1) and Hit ~= Params)
        local S = Enum.InitialDockState
        local function Dock(...)
            return tostring(DockWidgetPluginGuiInfo.new(...))
        end
        assert(Dock() == "InitialDockState:Right InitialEnabled:0 InitialEnabledShouldOverrideRestore:0 FloatingXSize:0 FloatingYSize:0 MinWidth:0 MinHeight:0", Dock())
        assert(Dock(S.Float, true, false, 200.5, 300, -0.5, 3e9) == "InitialDockState:Float InitialEnabled:1 InitialEnabledShouldOverrideRestore:0 FloatingXSize:200 FloatingYSize:300 MinWidth:0 MinHeight:-2147483648")
        assert(Dock(2.5) == Dock(S.Left) and Dock(-0.5) == Dock(S.Top))
        assert(DockWidgetPluginGuiInfo.new(1) == DockWidgetPluginGuiInfo.new(S.Bottom) and DockWidgetPluginGuiInfo.new(S.Left) ~= DockWidgetPluginGuiInfo.new())
        local function Fails(Expected, ...)
            local Ok, Message = pcall(DockWidgetPluginGuiInfo.new, ...)
            assert(not Ok and Message == "DockWidgetPluginGuiInfo.new " .. Expected, tostring(Message))
        end
        Fails("first argument expects InitialDockState input", 5)
        Fails("first argument expects InitialDockState input", "Top")
        Fails("second arg should be a boolean for InitialEnabled.", S.Top, nil)
        Fails("third arg should be a boolean for InitialEnabledShouldOverrideRestore.", S.Top, true, 1)
        Fails("fourth argument expects an int for FloatingXSize.", S.Top, true, true, "12")
        Fails("seventh argument expects an int for MinHeight.", S.Top, true, true, 1, 2, 3, nil)
        assert(not pcall(function() DockWidgetPluginGuiInfo.Nope = 1 end))
        "#,
    );
}

/// The User library and its values as a 0.747 playing client and server have them in a place with no GameId
/// (tools/parity/probes/user_values.luau; a game's, client_profile_script_tests users_follow_the_games_id). r-engine had no User.
#[test]
fn users_follow_a_client() {
    assert_script(
        r#"
        local Experience, OAuth = Enum.DomainType:FromValue(1), Enum.DomainType:FromValue(3)
        local function Fails(Text, Function, ...)
            local Ok, Message = pcall(Function, ...)
            assert(not Ok and Message == Text, tostring(Message))
        end
        local function FailsAt(Pattern, Function)
            local Ok, Message = pcall(Function)
            assert(not Ok and string.find(tostring(Message), "^Test:%d+: " .. Pattern .. "$"), tostring(Message))
        end
        assert(type(User) == "table" and table.isfrozen(User) and User.new == nil)
        local Made = User.fromId(156, OAuth, 5)
        assert(typeof(Made) == "User" and type(Made) == "userdata" and tostring(Made) == "U1.AwAAAAAAAAAFAAAAAAAAAJw" and `{Made}` == Made:ToString())
        assert(Made.Id == 156 and Made.DomainId == 5 and Made.DomainType == OAuth and User.fromId(1, Experience, 2).DomainType == Experience)
        assert(Made == User.fromId(156, OAuth, 5) and not rawequal(Made, User.fromId(156, OAuth, 5)) and Made ~= User.fromId(156, Experience, 5) and Made ~= User.fromId(156, OAuth, 6) and Made ~= User.fromId(155, OAuth, 5) and Made ~= 156)
        assert(User.fromId(-1.5, OAuth, "0x10") == User.fromId(-1, OAuth, 16) and User.fromId(0 / 0, OAuth, 1e20).Id == -2 ^ 63 and User.fromId(0, OAuth, 1e20).DomainId == -2 ^ 63)
        assert(tostring(User.fromId(156, Experience, -1)) == "U1.Af__________AAAAAAAAAJw" and tostring(User.fromId(-5, OAuth, 7)) == "U1.AwAAAAAAAAAH__________s")
        assert(User.fromString(tostring(Made)) == Made and User.fromString("U1.AwAAAAAAAAAFAAAAAAAAAJw=ignored") == Made and User.fromString("U1.!!AwAAAAAAAAAFAAAAAAAAAJw") == Made)
        local Counts = "Invalid number of arguments. Expected either (domainUserId) or (domainUserId, domainType, domainId)."
        Fails(Counts, User.fromId)
        Fails(Counts, User.fromId, "x", "y")
        Fails(Counts, User.fromId, 5, OAuth, 5, 5)
        assert(User.fromId(5) == User.fromId(5, Experience, 0) and tostring(User.fromId(5)) == "U1.AQAAAAAAAAAAAAAAAAAAAAU")
        FailsAt("invalid argument #1 to 'fromId' %(number expected, got string%)", function() User.fromId("x", "y", "z") end)
        Fails("Invalid value for enum 'DomainType'", User.fromId, 5, 3, "z")
        Fails("Invalid type 'Material' for enum 'DomainType'", User.fromId, 5, Enum.Material.Plastic, 5)
        FailsAt("invalid argument #3 to 'fromId' %(number expected, got nil%)", function() User.fromId(5, OAuth, nil) end)
        Fails("User string is missing required prefix", User.fromString)
        Fails("User string is missing required prefix", User.fromString, 5)
        Fails("User string has invalid payload length", User.fromString, "U1.A")
        Fails("User string has invalid domain type", User.fromString, "U1.AgAAAAAAAAAFAAAAAAAAAJw")
        FailsAt("invalid argument #1 to 'fromString' %(string expected, got table%)", function() User.fromString({}) end)
        Fails("UserId is not a valid member of User", function() return Made.UserId end)
        Fails("Id is not a valid member of User", function() return Made:Id() end)
        Fails("Id member of User is read-only and cannot be assigned to", function() Made.Id = 5 end)
        Fails("ToString is not a valid member of User", function() Made.ToString = 5 end)
        FailsAt("invalid argument #2 %(string expected, got number%)", function() return Made[1] end)
        FailsAt("missing argument #1 to 'ToString' %(User expected%)", function() return Made.ToString() end)
        FailsAt("invalid argument #1 to 'ToString' %(User expected, got Instance%)", function() return Made.ToString(workspace) end)
        FailsAt("attempt to compare User < User", function() return Made < Made end)
        assert(Made.ToString ~= Made.ToString and debug.info(Made.ToString, "n") == "ToString" and debug.info(Made.ToString, "s") == "[C]")
        assert(getmetatable(Made) == "The metatable is locked" and game:GetService("HttpService"):JSONEncode({ Made }) == "[null]")
        Fails("User is not a supported attribute type", function() workspace:SetAttribute("User", Made) end)
        Fails("Users can not be stored in a SharedTable", function() SharedTable.new().User = Made end)
        Fails("Unable to assign property Position. Vector3 expected, got User", function() Instance.new("Part").Position = Made end)
        local Bindable = Instance.new("BindableFunction")
        Bindable.OnInvoke = function(...)
            return ...
        end
        local Copy, Table = Bindable:Invoke(Made), Bindable:Invoke({ Made })
        assert(Copy == Made and not rawequal(Copy, Made) and Table[1] == Made and not rawequal(Table[1], Made) and next(Bindable:Invoke({ [Made] = 1 })) == "<User> (U1.AwAAAAAAAAAFAAAAAAAAAJw)")
        local Players = game:GetService("Players")
        local function Taken(Value)
            return string.match(Players:GetUserThumbnailAsync(Value, Enum.ThumbnailType.HeadShot, Enum.ThumbnailSize.Size48x48), "id=(%-?%d+)")
        end
        assert(Taken(Made) == "156" and Taken(Bindable:Invoke(Made)) == "156" and Taken(User.fromString(tostring(Made))) == "0" and Taken(User.fromId(556755813888, OAuth, 1)) == "0" and Taken(-5.5) == "-5" and Taken(true) == "1" and Taken(" 7 ") == "7")
        for Name, Value in { double = "x", null = newproxy(), CoordinateFrame = CFrame.identity, Rect2D = Rect.new(), InstanceRef = InstanceHandle.new(), Array = {}, Dictionary = { a = 1 }, Instance = workspace, DomainType = OAuth, EventInstance = workspace.Changed } do
            Fails(`Unable to cast {if Name == "double" then "string" else Name} to User`, function() return Players:GetPlayerByUserId(Value) end)
            Fails(`Unable to cast {if Name == "double" then "string" else Name} to User`, function() return Taken(Value) end)
        end
        "#,
    );
}

/// SecurityCapabilities and ValueCurveKey are emulated as a 0.747 playing client and server have them
/// (tools/parity/probes/proxy_values.luau): a capability set in the client's own order, its methods and errors; a curve key's
/// members, writes, copies of a table value and equality.
#[test]
fn security_capabilities_and_value_curve_keys_follow_a_client() {
    assert_script(
        r#"
        local SC = Enum.SecurityCapability
        assert(typeof(SecurityCapabilities.new()) == "SecurityCapabilities" and tostring(SecurityCapabilities.new()) == "")
        assert(tostring(SecurityCapabilities.new(SC.Network, SC.RunClientScript, SC.Basic, SC.Network)) == "RunClientScript | Basic | Network")
        assert(tostring(SecurityCapabilities.new(SC.AssetRequire, SC.Avatar, SC.Plugin)) == "Plugin | LoadUnownedAsset | AvatarAppearance")
        local Current = tostring(SecurityCapabilities.fromCurrent())
        assert(string.sub(Current, 1, 54) == "RunClientScript | RunServerScript | AccessOutsideWrite" and string.sub(Current, -16) == "| AvatarBehavior", Current)
        local Set = SecurityCapabilities.new(SC.Network, SC.UI)
        assert(Set:Contains(SC.Network) and not Set:Contains(SC.Network, SC.Physics) and Set:Contains())
        assert(tostring(Set:Add(SC.Physics)) == "Network | Physics | UI" and tostring(Set) == "Network | UI" and tostring(Set:Remove(SC.UI)) == "Network")
        assert(Set == SecurityCapabilities.new(SC.UI, SC.Network) and Set ~= SecurityCapabilities.new(SC.UI))
        local function Fails(Pattern, Function)
            local Ok, Message = pcall(Function)
            assert(not Ok and string.find(tostring(Message), Pattern), tostring(Message))
        end
        Fails("^Invalid value for enum 'SecurityCapability'$", function() return SecurityCapabilities.new("Network") end)
        Fails("^Invalid type 'Material' for enum 'SecurityCapability'$", function() return Set:Contains(Enum.Material.Plastic) end)
        Fails("^Test:%d+: invalid argument #1 to 'Add' %(SecurityCapabilities expected, got number%)$", function() return Set.Add(5, SC.UI) end)
        Fails("^Test:%d+: attempt to modify a readonly table$", function() SecurityCapabilities.Nope = 1 end)

        local KI = Enum.KeyInterpolationMode
        local Key = ValueCurveKey.new(1 / 3, Vector3.new(1, 2, 3))
        assert(typeof(Key) == "ValueCurveKey" and tostring(Key) == "" and Key.Time == 0.3333333432674408 and Key.Value == Vector3.new(1, 2, 3))
        assert(Key.Interpolation == KI.Constant and Key.LeftTangent == nil and Key.RightTangent == nil and ValueCurveKey.new("0x10", 1).Time == 16)
        Fails("^ValueCurveKey.new expects 2 or 3 input arguments$", function() return ValueCurveKey.new(0) end)
        Fails("^Failed to get value for second argument in ValueCurveKey$", function() return ValueCurveKey.new(0, nil, KI.Linear) end)
        Fails("^Invalid value for enum 'KeyInterpolationMode'$", function() return ValueCurveKey.new(0, 1, "Linear") end)
        Fails("^tables cannot be cyclic$", function() local T = {} T.T = T return ValueCurveKey.new(0, T) end)
        Key.LeftTangent = "2"
        Key.LeftTangent = nil
        assert(Key.LeftTangent == 2)
        Key.LeftTangent = "x"
        assert(Key.LeftTangent ~= Key.LeftTangent)
        Fails("^Attempting to set a right tangent value on a curve key for which the interpolation mode is not Cubic$", function() Key.RightTangent = 1 end)
        Key.Interpolation = KI.Cubic
        Key.RightTangent = 1.5
        Key.Interpolation = KI.Linear
        assert(Key.RightTangent == nil)
        Key.Time = "x"
        assert(Key.Time == nil and Key == Key and Key ~= ValueCurveKey.new(0, Vector3.new(1, 2, 3), KI.Linear))
        local Source = { 1, 2, Name = "dropped" }
        local Copy = ValueCurveKey.new(0, Source)
        Source[1] = 10
        assert(Copy.Value[1] == 1 and Copy.Value.Name == nil and not rawequal(Copy.Value, Copy.Value) and Copy == Copy and Copy ~= ValueCurveKey.new(0, Source))
        assert(ValueCurveKey.new(0, 1, KI.Linear) == ValueCurveKey.new(0, 1, KI.Linear) and ValueCurveKey.new(0, 1) ~= ValueCurveKey.new(0, "1"))
        "#,
    );
}

/// The VM's and the libraries' messages name a proxy value type as a client names it (a 0.747 playing client and server,
/// tools/parity/probes/proxy_values.luau): "attempt to get length of a RaycastParams value", "got RaycastParams", where an
/// unpatched VM says "userdata" (patches/luau/06-typeof-names.patch, luaT_objtypename). A registered table (SharedTable) is
/// named too; an unregistered newproxy value stays a userdata.
#[test]
fn errors_name_proxy_values_by_their_type() {
    assert_script(
        r#"
        local function Message(Function)
            local Ok, Problem = pcall(Function)
            assert(not Ok)
            return (string.gsub(tostring(Problem), "^[^:]*:%d+: ", ""))
        end
        for _, Case in {
            { "RaycastParams", RaycastParams.new() },
            { "OverlapParams", OverlapParams.new() },
            { "Axes", Axes.new(Enum.Axis.X) },
            { "Faces", Faces.new(Enum.NormalId.Top) },
            { "CatalogSearchParams", CatalogSearchParams.new() },
            { "Path2DControlPoint", Path2DControlPoint.new() },
            { "PathWaypoint", PathWaypoint.new() },
            { "DockWidgetPluginGuiInfo", DockWidgetPluginGuiInfo.new() },
            { "SecurityCapabilities", SecurityCapabilities.new() },
            { "ValueCurveKey", ValueCurveKey.new(0, 1) },
        } do
            local Name, Value = Case[1], Case[2]
            for _, Expected in {
                { `attempt to get length of a {Name} value`, function() return #Value end },
                { `attempt to perform arithmetic (add) on {Name} and number`, function() return Value + 1 end },
                { `attempt to perform arithmetic (unm) on {Name}`, function() return -Value end },
                { `attempt to compare {Name} < {Name}`, function() return Value < Value end },
                { `attempt to concatenate {Name} with string`, function() return Value .. "s" end },
                { `attempt to call a {Name} value`, function() return Value() end },
                { `attempt to iterate over a {Name} value`, function() for _ in Value do end end },
                { `invalid argument #1 to 'floor' (number expected, got {Name})`, function() return math.floor(Value) end },
                { `invalid argument #1 to 'pairs' (table expected, got {Name})`, function() return pairs(Value) end },
            } do
                local Got = Message(Expected[2])
                assert(Got == Expected[1], Got .. " (expected " .. Expected[1] .. ")")
            end
        end
        assert(Message(function() return SharedTable.new() + 1 end) == "attempt to perform arithmetic (add) on SharedTable and number")
        assert(Message(function() return #newproxy() end) == "attempt to get length of a userdata value")
        assert(type(RaycastParams.new()) == "userdata" and typeof(RaycastParams.new()) == "RaycastParams")
        "#,
    );
}

/// A wrong operand, argument or self of a datatype raises a playing client's own one-line string (Studio 0.747,
/// tools/parity/probes/datatype_errors.luau): from the calling line where its Luau checks raise it, without a position
/// where its reflection does, never mlua's conversion error (which named Rust types and carried a traceback), and no
/// callback error a script catches carries a traceback in its text.
#[test]
fn datatype_argument_errors_are_a_playing_clients() {
    assert_script(
        r#"
local function Fails(Pattern, Function, ...)
	local Ok, Message = pcall(Function, ...)
	assert(not Ok, "no error, expected " .. Pattern)
	assert(type(Message) == "string" and string.find(Message, Pattern) ~= nil, tostring(Message))
	assert(not string.find(Message, "traceback", 1, true), Message)
end
local V2 = Vector2.new(1, 2)
-- operators: Luau checks from the calling line, whichever side the value is on; Vector2's * its own message
Fails("^Test:%d+: invalid argument #2 %(Vector2 expected, got number%)$", function() return V2 + 1 end)
Fails("^Test:%d+: invalid argument #1 %(Vector2 expected, got Instance%)$", function() return game + V2 end)
Fails("^attempt to multiply a Vector2 with an incompatible value type or nil$", function() return V2 * "x" end)
assert(V2 * "2" == Vector2.new(2, 4) and 2 / V2 == Vector2.new(2, 1))
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got Vector2%)$", function() return CFrame.identity * V2 end)
Fails("^Test:%d+: invalid argument #1 %(CFrame expected, got number%)$", function() return 1 + CFrame.identity end)
Fails("^Test:%d+: invalid argument #2 %(UDim expected, got number%)$", function() return UDim.new() - 1 end)
Fails("^Test:%d+: invalid argument #2 %(Vector3int16 expected, got Vector3%)$", function() return Vector3int16.new() + Vector3.one end)
-- methods: the Luau-checked ones name the method for self, a reflected one says what it could not cast
Fails("^Test:%d+: invalid argument #1 to 'Abs' %(Vector2 expected, got number%)$", function() return V2.Abs(5) end)
Fails("^Test:%d+: invalid argument #2 %(Vector2 expected, got nil%)$", function() return V2:Max(nil) end)
Fails("^Invalid number of arguments: 1, Vector2%.Angle expects 2 or 3%.$", function() return V2:Angle() end)
Fails("^Unable to cast double to Vector2$", function() return V2:Dot(1) end)
Fails("^Argument 3 missing or nil$", function() return V2:Lerp(1) end)
Fails("^Unable to cast CoordinateFrame to Vector2$", function() return V2:Lerp(CFrame.identity, 0.5) end)
assert(V2:Lerp(Vector2.zero, true) == Vector2.zero and V2:Lerp(Vector2.zero, "0x0") == V2)
Fails("^Unable to cast double to CoordinateFrame$", function() return CFrame.identity:Lerp(5, 1) end)
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got number%)$", function() return CFrame.identity:PointToWorldSpace(5) end)
Fails("^Invalid type 'KeyCode' for enum 'RotationOrder'$", function() return CFrame.identity:ToEulerAngles(Enum.KeyCode.A) end)
assert(CFrame.new(1, 2, 3):ToWorldSpace() == CFrame.new(1, 2, 3))
Fails("^Test:%d+: missing argument #2 %(Vector3 expected%)$", function() return Ray.new(Vector3.zero, Vector3.one):ClosestPoint() end)
Fails("^Unable to cast string to float$", function() return Region3.new(Vector3.zero, Vector3.one):ExpandToGrid("x") end)
Fails("^Test:%d+: invalid argument #1 to 'ToHex' %(Color3 expected, got nil%)$", function() return Color3.new().ToHex(nil) end)
Fails("^Test:%d+: invalid argument #1 to 'Abs' %(Vector3 expected, got number%)$", function() return Vector3.one.Abs(5) end)
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got number%)$", function() return Vector3.one:Dot(1) end)
Fails("^Test:%d+: missing argument #3 %(number expected%)$", function() return Vector3.one:Lerp(Vector3.zero) end)
Fails("^Invalid number of arguments: 1, Vector3%.Angle expect 2 or 3$", function() return Vector3.one:Angle() end)
Fails("^Unable to cast double to DateTime$", function() return DateTime.now().ToIsoDate(5) end)
assert(DateTime.now().ToIsoDate("86400") == "1970-01-01T00:01:26Z")
-- constructors
Fails("^Test:%d+: invalid argument #1 to 'new' %(Vector3 expected, got string%)$", function() return CFrame.new("x") end)
Fails("^Invalid number of arguments: 4$", function() return CFrame.new(1, 2, 3, 4) end)
assert(CFrame.new(1, 2, "x") == CFrame.new(1, 2, 0))
Fails("^Argument 3 missing or nil$", function() return CFrame.Angles(1, 2) end)
Fails("^Test:%d+: missing argument #2 to 'lookAt' %(Vector3 expected%)$", function() return CFrame.lookAt(Vector3.one) end)
Fails("^Invalid number of arguments: 1$", function() return Rect.new("x") end)
assert(Rect.new(3, 4, 1, 2) == Rect.new(1, 2, 3, 4))
Fails("^Test:%d+: missing argument #1 to 'new' %(number expected%)$", function() return NumberRange.new() end)
Fails("^Color3%.fromHSV requires three arguments$", function() return Color3.fromHSV(1) end)
Fails("^Unable to cast string to NormalId$", function() return Vector3.FromNormalId("x") end)
assert(Vector3.FromNormalId(1) == Vector3.yAxis and Vector3.FromAxis(2) == Vector3.zAxis)
Fails("^Unable to cast string to int$", function() return BrickColor.palette("x") end)
Fails("^Test:%d+: invalid argument #1 to 'fromUnixTimestamp' %(number expected, got nil%)$", function() return DateTime.fromUnixTimestamp(nil, 1) end)
Fails("^Invalid value for enum 'FontWeight'$", function() return Font.new("x", "y") end)
assert(Vector3int16.new("x", "2") == Vector3int16.new(0, 2, 0))
-- a `.` call through pcall itself has no calling line
Fails("^invalid argument #1 to 'Abs' %(Vector2 expected, got number%)$", V2.Abs, 5)
-- any other callback's error a script catches reads without mlua's traceback
local Ok, Error = pcall(function() return Enum.KeyCode.GetEnumItems(5) end)
assert(not Ok and string.find(tostring(Error), "calling member function", 1, true) and not string.find(tostring(Error), "traceback", 1, true), tostring(Error))
"#,
    );
}

/// A member a datatype lacks raises a playing client's error (Studio 0.747, tools/parity/probes/datatype_errors.luau):
/// `Nope is not a valid member of Vector2` in a type with methods, `'Nope' is not a valid member of UDim`, the key quoted
/// and a number key too, in one without, and `invalid argument #2 (string expected, got number)` from the calling line for
/// another key. Lune's types read nil (Vector2, CFrame, UDim2, Color3, Region3, Ray) or raised mlua's "attempt to get an
/// unknown field"; the members a type has read as before.
#[test]
fn unknown_datatype_members_raise_a_playing_clients_errors() {
    assert_script(
        r#"
local function Fails(Pattern, Function)
	local Ok, Message = pcall(Function)
	assert(not Ok and type(Message) == "string" and string.find(Message, Pattern) ~= nil, tostring(Message))
end
Fails("^Nope is not a valid member of Vector2$", function() return Vector2.one.Nope end)
Fails("^Test:%d+: invalid argument #2 %(string expected, got number%)$", function() return Vector2.one[1] end)
Fails("^nope is not a valid member of CFrame$", function() return CFrame.identity.nope end)
Fails("^Nope is not a valid member of CFrame$", function() return CFrame.identity:Nope() end)
Fails("^x is not a valid member of UDim2$", function() return UDim2.new().x end)
Fails("^Nope is not a valid member of Ray$", function() return Ray.new(Vector3.zero, Vector3.one).Nope end)
Fails("^'Nope' is not a valid member of UDim$", function() return UDim.new().Nope end)
Fails("^'1' is not a valid member of Rect$", function() return Rect.new()[1] end)
Fails("^Test:%d+: invalid argument #2 %(string expected, got boolean%)$", function() return Vector3int16.new()[true] end)
Fails("^'Nope' is not a valid member of TweenInfo$", function() return TweenInfo.new().Nope end)
Fails("^Test:%d+: invalid argument #2 %(string expected, got number%)$", function() return DateTime.now()[1] end)
Fails("^Test:%d+: invalid argument #2 %(string expected, got nil%)$", function() return Vector3.one[nil :: any] end)
assert(Vector2.one.x == 1 and CFrame.identity.p == Vector3.zero and UDim.new(1, 2).Offset == 2 and Rect.new(1, 2, 3, 4).Width == 2)
assert(CFrame.identity.FuzzyEq and Region3.new(Vector3.zero, Vector3.one).Size == Vector3.one and Color3.new(0.5, 0, 0).r == 0.5)
"#,
    );
}

/// An assignment to a datatype raises a playing client's error (Studio 0.747, tools/parity/probes/datatype_errors.luau):
/// `X member of Vector2 is read-only and cannot be assigned to` for a property, `Nope is not a valid member of UDim`
/// (unquoted on every type) for a method, a key the type lacks or a number key, `invalid argument #2 (string expected, got
/// boolean)` from the calling line for another key; a Vector3 says `X cannot be assigned to` for any key, and a library is
/// a frozen table. r-engine raised the VM's "attempt to index Vector2 with 'X'" or "X cannot be assigned to".
#[test]
fn datatype_assignments_raise_a_playing_clients_errors() {
    assert_script(
        r#"
local function Fails(Pattern, Function)
	local Ok, Message = pcall(Function)
	assert(not Ok and type(Message) == "string" and string.find(Message, Pattern) ~= nil, tostring(Message))
end
local V2, U = Vector2.one, UDim.new(1, 2)
Fails("^X member of Vector2 is read%-only and cannot be assigned to$", function() (V2 :: any).X = 1 end)
Fails("^x member of Vector2 is read%-only and cannot be assigned to$", function() (V2 :: any).x = 1 end)
Fails("^Abs is not a valid member of Vector2$", function() (V2 :: any).Abs = 1 end)
Fails("^1 is not a valid member of Vector2$", function() (V2 :: any)[1] = 1 end)
Fails("^Test:%d+: invalid argument #2 %(string expected, got boolean%)$", function() (V2 :: any)[true] = 1 end)
Fails("^p member of CFrame is read%-only and cannot be assigned to$", function() (CFrame.identity :: any).p = 1 end)
Fails("^FuzzyEq is not a valid member of CFrame$", function() (CFrame.identity :: any).FuzzyEq = 1 end)
Fails("^Scale member of UDim is read%-only and cannot be assigned to$", function() (U :: any).Scale = 1 end)
Fails("^Nope is not a valid member of UDim$", function() (U :: any).Nope = 1 end)
Fails("^Time member of TweenInfo is read%-only and cannot be assigned to$", function() (TweenInfo.new() :: any).Time = 1 end)
Fails("^ToIsoDate is not a valid member of DateTime$", function() (DateTime.now() :: any).ToIsoDate = 1 end)
Fails("^X cannot be assigned to$", function() (Vector3.one :: any).X = 1 end)
Fails("^1 cannot be assigned to$", function() (Vector3.one :: any)[1] = 1 end)
Fails("^Test:%d+: attempt to modify a readonly table$", function() (Vector2 :: any).new = 1 end)
local Face = Font.new("x")
Face.Family = 1 :: any
assert(Face.Family == "1")
"#,
    );
}

/// The operators a client's datatypes have and lack (Studio 0.747, tools/parity/probes/datatype_errors.luau): Rect has no
/// arithmetic and DateTime no < or <= (the VM's errors), and Vector3int16 and Vector2int16 read an operand of another kind
/// as 0 and raise "Divide by zero exception" for an integer division by 0. r-engine's Rect negated and added, its DateTime
/// compared, and its int16 vectors raised mlua's conversion error.
#[test]
fn datatype_operators_are_a_playing_clients() {
    assert_script(
        r#"
local function Fails(Pattern, Function)
	local Ok, Message = pcall(Function)
	assert(not Ok and type(Message) == "string" and string.find(Message, Pattern) ~= nil, tostring(Message))
end
local R = Rect.new(1, 2, 3, 4)
Fails("^Test:%d+: attempt to perform arithmetic %(unm%) on Rect$", function() return -R end)
Fails("^Test:%d+: attempt to perform arithmetic %(add%) on Rect and number$", function() return R + 1 end)
Fails("^Test:%d+: invalid argument #2 %(Vector2 expected, got Rect%)$", function() return Vector2.one + R end)
Fails("^Test:%d+: attempt to compare DateTime < DateTime$", function() return DateTime.now() < DateTime.now() end)
Fails("^Test:%d+: attempt to compare DateTime <= DateTime$", function() return DateTime.now() <= DateTime.now() end)
assert(DateTime.fromUnixTimestamp(5) == DateTime.fromUnixTimestamp(5))
local function Text(V)
	return if typeof(V) == "Vector3int16" then `{V.X} {V.Y} {V.Z}` else `{V.X} {V.Y}`
end
local A, B = Vector3int16.new(10, -10, 7), Vector2int16.new(10, -10)
assert(Text(A * "x") == "0 0 0" and Text(A * 1.5) == "10 -10 7" and Text(2.5 * A) == "20 -20 14" and Text(A * 1e10) == "0 0 0")
assert(Text(A / 2) == "5 -5 3" and Text(A / 0.5) == "20 -20 14" and Text(A / 0) == "0 0 0" and Text(100 / A) == "10 -10 14")
Fails("^Divide by zero exception$", function() return A / Vector3int16.new(0, 1, 1) end)
assert(Text(B * 1.5) == "15 -15" and Text(B * 4000) == "-25536 25536" and Text(nil * B) == "0 0")
Fails("^Divide by zero exception$", function() return B / 0 end)
Fails("^Divide by zero exception$", function() return B / "x" end)
"#,
    );
}

/// A datatype's argument error names a prelude proxy (Axes, RaycastParams) as typeof does, as a client names it (Studio
/// 0.747, tools/parity/probes/datatype_errors.luau: `Vector2.one + Axes.new()` raises "invalid argument #2 (Vector2
/// expected, got Axes)"), where it said "userdata".
#[test]
fn datatype_errors_name_proxy_values_as_typeof_does() {
    assert_script(
        r#"
local Ok, Message = pcall(function() return Vector2.one + Axes.new() end)
assert(not Ok and string.find(Message, "invalid argument #2 %(Vector2 expected, got Axes%)$"), tostring(Message))
Ok, Message = pcall(function() return CFrame.identity * RaycastParams.new() end)
assert(not Ok and string.find(Message, "invalid argument #2 %(Vector3 expected, got RaycastParams%)$"), tostring(Message))
Ok, Message = pcall(function() return Vector2.one:Dot(Faces.new()) end)
assert(not Ok and Message == "Unable to cast Faces to Vector2", tostring(Message))
"#,
    );
}

/// Rules measured once the datatype errors were fixed (Studio 0.747, tools/parity/probes/datatype_errors.luau "gaps"):
/// CFrame.new reads three Vector3s as numbers (the identity: there is no look form with an up), an enum cast truncates a
/// number and takes an item's name, BrickColor.palette names an index out of range, and two Randoms are == when they
/// would generate the same.
#[test]
fn datatype_rules_the_gap_probe_measured() {
    assert_script(
        r#"
assert(CFrame.new(Vector3.new(1, 2, 3), Vector3.new(4, 5, 7), Vector3.yAxis) == CFrame.identity)
assert(Vector3.FromNormalId(1.5) == Vector3.yAxis and Vector3.FromNormalId("Top") == Vector3.yAxis and Vector3.FromAxis("Y") == Vector3.yAxis)
local Ok, Message = pcall(BrickColor.palette, 200)
assert(not Ok and Message == "palette index out of bounds (200)", tostring(Message))
local A = Random.new(1)
assert(A == Random.new(1) and A ~= Random.new(2))
A:NextNumber()
assert(A ~= Random.new(1))
"#,
    );
}

/// Datatype __namecall vs `.` method calls, Ray f64 ClosestPoint/Distance, CFrame:Inverse zero signs,
/// uppercase NaN/Inf in 9-digit datatype tostring, BrickColor.new forms, PhysicalProperties.new forms,
/// and DateTime locale formatting (Studio 0.747, tools/parity/probes/datatype_errors.luau, datetime.luau).
#[test]
fn datatype_namecall_constructors_precision_and_locales_follow_client() {
    assert_script(
        r#"
local function Fails(Pattern, Function, ...)
	local Ok, Message = pcall(Function, ...)
	assert(not Ok and type(Message) == "string" and string.find(Message, Pattern) ~= nil, `got "{Message}" for {Pattern}`)
end

-- `.` names the method in argument errors; `:` omits it; calling a property with `:` says not a valid member
local V2, V3, CF = Vector2.one, Vector3.one, CFrame.identity
local R = Ray.new(Vector3.zero, Vector3.new(1, 2, 3))
local DT = DateTime.fromUnixTimestamp(1700000000)

Fails("^Test:%d+: invalid argument #2 to 'Max' %(Vector2 expected, got number%)$", function() return V2.Max(V2, 1) end)
Fails("^Test:%d+: invalid argument #2 %(Vector2 expected, got number%)$", function() return V2:Max(1) end)
Fails("^Test:%d+: invalid argument #2 to 'Cross' %(Vector3 expected, got number%)$", function() return V3.Cross(V3, 1) end)
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got number%)$", function() return V3:Cross(1) end)
Fails("^Test:%d+: invalid argument #2 to 'Lerp' %(Vector3 expected, got number%)$", function() return V3.Lerp(V3, 1, 0.5) end)
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got number%)$", function() return V3:Lerp(1, 0.5) end)
Fails("^Test:%d+: invalid argument #2 to 'AngleBetween' %(CFrame expected, got string%)$", function() return CF.AngleBetween(CF, "x") end)
Fails("^Test:%d+: invalid argument #2 %(CFrame expected, got string%)$", function() return CF:AngleBetween("x") end)
Fails("^Test:%d+: invalid argument #2 to 'ClosestPoint' %(Vector3 expected, got number%)$", function() return R.ClosestPoint(R, 1) end)
Fails("^Test:%d+: invalid argument #2 %(Vector3 expected, got number%)$", function() return R:ClosestPoint(1) end)
Fails("^Test:%d+: invalid argument #3 to 'FormatUniversalTime' %(string expected, got boolean%)$", function() return DT.FormatUniversalTime(DT, "LL", true :: any) end)
Fails("^Test:%d+: invalid argument #3 %(string expected, got boolean%)$", function() return DT:FormatUniversalTime("LL", true :: any) end)

Fails("^X is not a valid member of Vector2$", function() return (V2 :: any):X() end)
Fails("^X is not a valid member of Vector3$", function() return (V3 :: any):X() end)
Fails("^Position is not a valid member of CFrame$", function() return (CF :: any):Position() end)
Fails("^Origin is not a valid member of Ray$", function() return (R :: any):Origin() end)
Fails("^R is not a valid member of Color3$", function() return (Color3.new() :: any):R() end)
Fails("^X is not a valid member of UDim2$", function() return (UDim2.new() :: any):X() end)
Fails("^UnixTimestamp is not a valid member of DateTime$", function() return (DT :: any):UnixTimestamp() end)

-- Ray:ClosestPoint and Ray:Distance clamp t >= 0 and compute in f64 along non-unit directions (Studio 0.747)
local NonUnit = Ray.new(Vector3.new(1, 2, 3), Vector3.new(3, 4, 5))
local Behind = Vector3.new(5, -1, 2)
assert(NonUnit:ClosestPoint(Behind) == Vector3.new(1, 2, 3), tostring(NonUnit:ClosestPoint(Behind)))
assert(string.format("%.17g", NonUnit:Distance(Behind)) == "5.0990195135927845", string.format("%.17g", NonUnit:Distance(Behind)))
local Ahead = Vector3.new(5, 6, 8)
local Closest = NonUnit:ClosestPoint(Ahead)
assert(Closest == Vector3.new(4.18, 6.24, 8.3), tostring(Closest))
assert(string.format("%.17g", NonUnit:Distance(Ahead)) == "0.90553851381374217", string.format("%.17g", NonUnit:Distance(Ahead)))
assert(NonUnit:ClosestPoint(Vector3.new(10, 14, 18)) == Vector3.new(10, 14, 18))
assert(NonUnit:Distance(Vector3.new(10, 14, 18)) == 0)
assert(Ray.new(Vector3.new(1, 2, 3), Vector3.zero):ClosestPoint(Ahead) == Vector3.new(1, 2, 3))
assert(string.format("%.17g", Ray.new(Vector3.new(1, 2, 3), Vector3.zero):Distance(Ahead)) == "7.5498344352707498")

-- CFrame:Inverse keeps +0 on zero position components; NaN/Inf print uppercase
assert(tostring(CFrame.identity:Inverse()) == "0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", tostring(CFrame.identity:Inverse()))
assert(tostring(CFrame.new(0 / 0, math.huge, -math.huge)) == "NAN, INF, -INF, 1, 0, 0, 0, 1, 0, 0, 0, 1", tostring(CFrame.new(0 / 0, math.huge, -math.huge)))

-- BrickColor.new forms
assert(BrickColor.new().Name == "Really black" and BrickColor.new().Number == 1003)
assert(BrickColor.new("1").Name == "White" and BrickColor.new(1.9).Name == "White")
assert(BrickColor.new(1, 0).Name == "Really red" and BrickColor.new("x", "y").Name == "Really black")
Fails("^Test:%d+: invalid argument #1 to 'new' %(Color3 expected, got boolean%)$", function() return BrickColor.new(true :: any) end)

-- PhysicalProperties.new forms and default sentinel
local Def = PhysicalProperties.new(nil :: any)
assert(tostring(Def) == "default" and Def.Density == 0 and Def == PhysicalProperties.new(1 :: any))
assert(Def ~= PhysicalProperties.new(0, 0, 0, 0, 0))
Fails("^PhysicalProperties%.new with 1 argument expects Enum%.Material inputs$", PhysicalProperties.new, Enum.KeyCode.A :: any)
Fails("^Invalid number of arguments: 0", PhysicalProperties.new)
Fails("^Invalid number of arguments: 2", PhysicalProperties.new, 1, 2)

-- DateTime locale formatting
assert(DT:FormatUniversalTime("LL", "en-gb") == "14 November 2023")
assert(DT:FormatUniversalTime("llll", "fr-fr") == "mar. 14 nov. 2023 22:13")
assert(DT:FormatUniversalTime("LLLL", "fr-fr") == "mardi 14 novembre 2023 22:13")
assert(DT:FormatUniversalTime("LLLL", "ja-jp") == "2023年11月14日 火曜日 22:13")
assert(DT:FormatUniversalTime("lll", "de-de") == "14. Nov. 2023 22:13")
"#
    );
}

/// What follows a wait in a test script runs and is checked: the helper steps frames until the script ends (an assert after a
/// task.wait() used to pass unchecked, the call left waiting).
#[test]
#[should_panic(expected = "checked after the wait")]
fn a_test_script_is_checked_after_it_waits() {
    assert_script("task.wait() assert(false, 'checked after the wait')");
}

/// Every rbx-dom Lune datatype stored on an instance (including Axes and Faces, which the prelude replaces
/// in `Datatypes` with its own FlagSet proxies) reads repeatedly with its real Lune metatable intact.
#[test]
fn dom_lune_datatypes_including_axes_and_faces_read_repeatedly_with_metatables() {
    use rbx_dom_weak::types as dom;
    let engine = Engine::new(Options::default()).unwrap();
    let lua = Lua::new();
    crate::lua::start(&lua, &engine).unwrap();
    let reflection = engine.reflection.clone();
    let workspace = engine.world().workspace;
    {
        let mut state = engine.state.borrow_mut();
        let handles_class = reflection.class_id("Handles").unwrap();
        let handles = crate::instance::create_named(&mut state, &reflection, handles_class, "TestHandles");
        let faces_prop = reflection.name_id("Faces").unwrap();
        crate::instance::raw_set_silent(
            &mut state,
            &reflection,
            handles,
            faces_prop,
            crate::value::Value::Dom(Rc::new(dom::Variant::Faces(dom::Faces::from_bits(dom::Faces::TOP.bits() | dom::Faces::LEFT.bits()).unwrap()))),
        );
        state.dom.attach(handles, workspace);

        let arc_class = reflection.class_id("ArcHandles").unwrap();
        let arc = crate::instance::create_named(&mut state, &reflection, arc_class, "TestArcHandles");
        let axes_prop = reflection.name_id("Axes").unwrap();
        crate::instance::raw_set_silent(
            &mut state,
            &reflection,
            arc,
            axes_prop,
            crate::value::Value::Dom(Rc::new(dom::Variant::Axes(dom::Axes::from_bits(dom::Axes::X.bits() | dom::Axes::Z.bits()).unwrap()))),
        );
        state.dom.attach(arc, workspace);
    }

    // Exercise every DOM-only Lune variant through `dom_to_lua` twice to ensure lazy registration
    // registers the real metatable and does not leave a broken cache bit behind.
    let dom_samples = [
        dom::Variant::Axes(dom::Axes::from_bits(dom::Axes::X.bits() | dom::Axes::Y.bits()).unwrap()),
        dom::Variant::BrickColor(dom::BrickColor::BrightRed),
        dom::Variant::CFrame(dom::CFrame::identity()),
        dom::Variant::Faces(dom::Faces::from_bits(dom::Faces::RIGHT.bits() | dom::Faces::BACK.bits()).unwrap()),
        dom::Variant::Ray(dom::Ray::new(dom::Vector3::new(0.0, 0.0, 0.0), dom::Vector3::new(0.0, 1.0, 0.0))),
        dom::Variant::Region3(dom::Region3::new(dom::Vector3::new(0.0, 0.0, 0.0), dom::Vector3::new(1.0, 1.0, 1.0))),
        dom::Variant::Region3int16(dom::Region3int16::new(dom::Vector3int16::new(0, 0, 0), dom::Vector3int16::new(1, 1, 1))),
        dom::Variant::UniqueId(dom::UniqueId::new(1, 2, 3)),
        dom::Variant::Vector2int16(dom::Vector2int16::new(1, 2)),
        dom::Variant::Vector3int16(dom::Vector3int16::new(1, 2, 3)),
        dom::Variant::PhysicalProperties(dom::PhysicalProperties::Custom(dom::CustomPhysicalProperties::new(1.0, 0.5, 0.5, 1.0, 1.0, 1.0))),
    ];
    for sample in &dom_samples {
        for pass in 0..2 {
            let value = crate::lua::convert::dom_to_lua(&lua, sample)
                .unwrap_or_else(|e| panic!("dom_to_lua failed for {sample:?} pass {pass}: {e}"));
            assert!(matches!(value, LuaValue::UserData(_)), "expected userdata for {sample:?}");
        }
    }

    let script = r#"
        local H = workspace:FindFirstChild("TestHandles")
        local F1 = H.Faces
        local F2 = H.Faces
        assert(F1.Top and F1.Left and not F1.Right and not F1.Bottom, tostring(F1))
        assert(F2.Top and F2.Left and not F2.Right and not F2.Bottom, tostring(F2))
        assert(F1 == F2)

        local A = workspace:FindFirstChild("TestArcHandles")
        local X1 = A.Axes
        local X2 = A.Axes
        assert(X1.X and X1.Z and not X1.Y, tostring(X1))
        assert(X2.X and X2.Z and not X2.Y, tostring(X2))
        assert(X1 == X2)
    "#;
    let output = run_in_engine(&lua, &engine, script);
    assert!(output.iter().all(|line| !line.starts_with("error")), "{output:?}");
}

/// Typed `lua_fn` callbacks preserve mlua's `bad argument #N: ` prefix on argument conversion errors.
#[test]
fn typed_lua_callbacks_keep_bad_argument_prefix() {
    assert_script(
        r#"
        local Ok1, Err1 = pcall(function()
            return (Enum.Material :: any).FromName("Plastic")
        end)
        assert(not Ok1, "expected FromName('Plastic') to fail")
        assert(string.find(tostring(Err1), "bad argument #1: error converting Lua string to userdata", 1, true), tostring(Err1))
        "#,
    );
}

/// Lowercase `:lerp` and `.lerp` on Color3 and the other datatypes that list it match a playing client (Studio 0.747,
/// tools/parity/probes/datatype_lowercase_lerp.luau): the library table has no `lerp` / `Lerp`, instance reads give a
/// distinct `[C]` function named `lerp` (not `rawequal` to `Lerp`), Color3:lerp matches Lerp on values and reflected
/// errors, and Vector3.lerp names `'lerp'` in dotted argument errors.
#[test]
fn lowercase_lerp_matches_client_reads_calls_and_errors() {
    assert_script(
        r#"
        local function Info(Fn)
            local S, L, N, A, V = debug.info(Fn, "slna")
            return `{S}|{L}|{N}|{A}|{V}`
        end
        local function Fails(Expected, Fn)
            local Ok, Message = pcall(Fn)
            assert(not Ok and tostring(Message) == Expected, `expected {Expected}, got {Ok} {Message}`)
        end
        local function FailsSuffix(Suffix, Fn)
            local Ok, Message = pcall(Fn)
            assert(not Ok and string.sub(tostring(Message), -#Suffix) == Suffix, `expected suffix {Suffix}, got {Ok} {Message}`)
        end

        -- Library tables do not expose lerp / Lerp
        assert((Color3 :: any).lerp == nil and (Color3 :: any).Lerp == nil)
        assert((Vector3 :: any).lerp == nil and (Vector3 :: any).Lerp == nil)
        assert((Vector2 :: any).lerp == nil and (Vector2 :: any).Lerp == nil)
        assert((UDim2 :: any).lerp == nil and (UDim2 :: any).Lerp == nil)
        assert((CFrame :: any).lerp == nil and (CFrame :: any).Lerp == nil)

        local C1, C2 = Color3.new(0.25, 0.5, 0.75), Color3.new(0.75, 0.25, 0.5)
        local V1, V2 = Vector3.new(1, 2, 3), Vector3.new(4, 5, 6)
        local Samples: { any } = { C1, V1, Vector2.new(1, 2), UDim2.new(0, 1, 0, 2), CFrame.new(1, 2, 3) }
        for _, Sample in Samples do
            assert(Info(Sample.lerp) == "[C]|-1|lerp|0|true", typeof(Sample) .. ": " .. Info(Sample.lerp))
            assert(Info(Sample.Lerp) == "[C]|-1|Lerp|0|true", typeof(Sample) .. ": " .. Info(Sample.Lerp))
            assert(not rawequal(Sample.lerp, Sample.Lerp), typeof(Sample) .. " lerp must not rawequal Lerp")
        end

        -- Color3:lerp / .lerp values and errors
        assert(C1:lerp(C2, 0.5) == C1:Lerp(C2, 0.5))
        assert(C1.lerp(C1, C2, 0.5) == C1:Lerp(C2, 0.5))
        assert(C1:lerp(C2, -0.5) == Color3.new(0, 0.625, 0.875))
        assert(C1:lerp(C2, 1.5) == Color3.new(1, 0.125, 0.375))
        assert(C1:lerp(C2, "0.5" :: any) == C1:Lerp(C2, 0.5))
        assert(C1:lerp(C2, true :: any) == C2)
        assert(C1:lerp(C2, false :: any) == C1)
        assert((C1.lerp :: any)(C1, C2, 0.5, "extra") == C1:Lerp(C2, 0.5))
        Fails("Argument 3 missing or nil", function() return (C1 :: any):lerp() end)
        Fails("Argument 3 missing or nil", function() return (C1 :: any):lerp(C2) end)
        Fails("Unable to cast double to Color3", function() return (C1 :: any):lerp(1, 0.5) end)
        Fails("Unable to cast string to float", function() return (C1 :: any):lerp(C2, "bad") end)
        Fails("Argument 1 missing or nil", function() return (C1.lerp :: any)() end)
        Fails("lerp is not a valid member of Color3", function() (C1 :: any).lerp = 1 end)

        -- Vector3.lerp dotted errors name 'lerp', colon errors omit method name after arg 1
        assert(V1:lerp(V2, 0.5) == V1:Lerp(V2, 0.5))
        assert(V1.lerp(V1, V2, 0.5) == V1:Lerp(V2, 0.5))
        FailsSuffix("missing argument #1 to 'lerp' (Vector3 expected)", function() return (V1.lerp :: any)() end)
        FailsSuffix("invalid argument #1 to 'lerp' (Vector3 expected, got number)", function() return (V1.lerp :: any)(1) end)
        FailsSuffix("missing argument #2 to 'lerp' (Vector3 expected)", function() return (V1.lerp :: any)(V1) end)
        FailsSuffix("invalid argument #2 to 'lerp' (Vector3 expected, got number)", function() return (V1.lerp :: any)(V1, 1) end)
        FailsSuffix("missing argument #3 to 'lerp' (number expected)", function() return (V1.lerp :: any)(V1, V2) end)
        FailsSuffix("invalid argument #3 to 'lerp' (number expected, got string)", function() return (V1.lerp :: any)(V1, V2, "x") end)
        FailsSuffix("missing argument #2 (Vector3 expected)", function() return (V1 :: any):lerp() end)
        FailsSuffix("invalid argument #2 (Vector3 expected, got number)", function() return (V1 :: any):lerp(1) end)
        FailsSuffix("missing argument #3 (number expected)", function() return (V1 :: any):lerp(V2) end)
        FailsSuffix("invalid argument #3 (number expected, got string)", function() return (V1 :: any):lerp(V2, "x") end)
        "#,
    );
}

#[inline(never)]
fn run_in_engine(lua: &Lua, engine: &Rc<Engine>, source: &str) -> Vec<String> {
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(lua, engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    if let Err(message) = call.finish(lua, engine) {
        panic!("test script failed: {message}");
    }
    engine.state.borrow().output.entries.iter().map(|entry| format!("{}: {}", entry.kind, entry.message)).collect()
}
