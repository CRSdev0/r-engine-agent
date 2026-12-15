//! What a session holds before a script makes anything (starting.rs): what a client, a server, edit mode and a loopback pair list and
//! find, what those instances refuse, and that a run's own instances are numbered the same whether it looks or not. Measured rules:
//! tools/parity/probes/starting_tree.luau, starting_place.luau, starting_terrain.luau, loopback/starting_replicators.luau.

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    Engine, Options, RunContext,
    lua::{self as engine_lua, globals::CallOutcome},
    loopback_tests::{lines, run_pair},
    scheduler,
};

fn play() -> Options {
    Options { mode: "play".into(), ..Options::default() }
}

fn server() -> Options {
    Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
}

fn start(options: Options) -> (Lua, Rc<Engine>) {
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` as a script of the engine to its end: the printed lines so far. A script error fails the test.
#[inline(never)]
fn run(lua: &Lua, engine: &Rc<Engine>, source: &str) -> Vec<String> {
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(lua, engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    let now = engine.state.borrow().sched.now;
    scheduler::run_until(lua, engine, now + 0.1).unwrap();
    if let Err(message) = call.finish(lua, engine) {
        panic!("test script failed: {message}");
    }
    let state = engine.state.borrow();
    state.output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect()
}

const LIST: &str = r##"
local function List(Parent)
    local Names = {}
    for _, Child in Parent:GetChildren() do
        table.insert(Names, Child.ClassName)
    end
    return table.concat(Names, " ")
end
"##;

/// A client lists the services it holds from the start in a client's order, then what GetService made; each holds what the engine or
/// the place puts in it, and a search from the DataModel finds it.
#[test]
fn a_client_lists_what_it_starts_with() {
    let (lua, engine) = start(play());
    let output = run(
        &lua,
        &engine,
        &format!(
            r##"{LIST}
            game:GetService("HapticService")
            local Services = game:GetChildren()
            print(#Services, Services[1], Services[2], Services[3], Services[4], Services[15], Services[16], Services[62], Services[#Services - 1], Services[#Services])
            print(List(workspace), "|", List(game:GetService("GuiService")), "|", List(game:GetService("NetworkClient")), "|", List(game.Players.LocalPlayer))
            print(List(game.StarterPlayer), "|", List(game:GetService("TextChatService")))
            print(List(game:GetService("Stats")), game.Stats.Network.ServerStatsItem["Data Ping"].ClassName, #game.Stats:GetDescendants())
            print(workspace:FindFirstChildWhichIsA("Terrain") == workspace.Terrain, game:FindFirstChildWhichIsA("Terrain", true) == workspace.Terrain, workspace:FindFirstChild("Terrain") == workspace.Terrain)
            for _, Class in {{ "BubbleChatConfiguration", "StarterPlayerScripts", "StarterCharacterScripts", "ScreenshotHud", "NetworkReplicator", "RunningAverageItemInt", "RunningAverageItemDouble", "TotalCountTimeIntervalItem", "StarterGear" }} do
                print(game:FindFirstChildWhichIsA(Class, true):GetFullName())
            end
            print(game:GetService("NetworkClient").ClientReplicator:GetPlayer() == game.Players.LocalPlayer, game:FindFirstChildWhichIsA("ServerReplicator", true), game.Name)
            print(game:GetService("JointsService").Archivable, game:GetService("Debris").Archivable)
            "##
        ),
    );
    assert_eq!(
        output,
        [
            "print: 81 Workspace Run Service GuiService Stats Players PointsService NetworkClient VideoService HapticService",
            "print: Camera Terrain | ScreenshotHud | ClientReplicator | PlayerScripts PlayerGui StarterGear Backpack",
            "print: StarterPlayerScripts StarterCharacterScripts | ChatWindowConfiguration ChatInputBarConfiguration BubbleChatConfiguration ChannelTabsConfiguration",
            "print: StatsItem StatsItem StatsItem StatsItem StatsItem StatsItem RunningAverageItemInt 839",
            "print: true true true",
            "print: TextChatService.BubbleChatConfiguration",
            "print: StarterPlayer.StarterPlayerScripts",
            "print: StarterPlayer.StarterCharacterScripts",
            "print: GuiService.ScreenshotHud",
            "print: NetworkClient.ClientReplicator",
            "print: Stats.Network.ServerStatsItem.Data Ping",
            "print: Stats.Network.ServerStatsItem.Received Stream Data.AvgReadTimePerItem",
            "print: Stats.Network.ServerStatsItem.Sent Data Packets.New Items Per Sec",
            "print: Players.Player.StarterGear",
            "print: true nil Place",
            "print: false true",
        ]
    );
}

/// What a session starts with takes no number of the run's: a script's instance has the serial it has in a run that never looks, and
/// nothing is made, nor any event fired, until something looks.
#[test]
fn what_is_there_from_the_start_takes_no_serial_and_is_made_when_looked_for() {
    let serial = |look: &str| {
        let (lua, engine) = start(play());
        let made = engine.state.borrow().dom.live_count();
        let output = run(
            &lua,
            &engine,
            &format!(
                r##"
                local Seen = {{}}
                for _, Container in {{ game, workspace }} do
                    Container.DescendantAdded:Connect(function(Child) table.insert(Seen, Child.ClassName) end)
                end
                {look}
                local Folder = Instance.new("Folder")
                Folder.Name = "Own"
                Folder.Parent = workspace
                task.wait()
                print(table.concat(Seen, " "))
                "##
            ),
        );
        assert_eq!(output, ["print: Folder Folder"], "{look}");
        let state = engine.state.borrow();
        let own = state.dom.find_child(engine.world().workspace, b"Own").expect("the script's folder");
        (state.dom.at(own).serial, state.dom.live_count() - made, state.dom.created())
    };
    let (untouched, kept, created) = serial("");
    assert_eq!(kept, 2, "the test's script and its folder");
    for (look, most) in [("local _ = #workspace:GetChildren()", 3), ("local _ = workspace.Terrain", 3), ("local _ = game.Players", 2), ("local _ = #game:GetDescendants()", 2000)] {
        let (looked, made, numbered) = serial(look);
        assert_eq!((looked, numbered), (untouched, created), "{look}");
        assert!(made >= kept && made <= most, "{look}: {made} instances");
    }
}

/// What a script parents to a container before anything listed it comes after what the session started with.
#[test]
fn what_a_script_adds_comes_after_what_was_there() {
    let (lua, engine) = start(play());
    let output = run(
        &lua,
        &engine,
        &format!(
            r##"{LIST}
            for _, Container in {{ workspace, game.StarterPlayer, game:GetService("TextChatService"), game:GetService("GuiService"), game.Players.LocalPlayer }} do
                Instance.new("Folder").Parent = Container
            end
            print(List(workspace), "|", List(game.StarterPlayer), "|", List(game:GetService("GuiService")), "|", List(game.Players.LocalPlayer))
            "##
        ),
    );
    assert_eq!(
        output,
        ["print: Camera Terrain Folder | StarterPlayerScripts StarterCharacterScripts Folder | ScreenshotHud Folder | PlayerScripts PlayerGui StarterGear Backpack Folder"]
    );
    // (and ClearAllChildren before any look takes out what was there, the last first, up to one that may not be destroyed)
    let (lua, engine) = start(play());
    let output = run(
        &lua,
        &engine,
        &format!(
            r##"{LIST}
            local Gui = game:GetService("GuiService")
            print(pcall(Gui.ClearAllChildren, Gui))
            print("gui", List(Gui))
            Instance.new("Folder").Parent = workspace
            print(pcall(workspace.ClearAllChildren, workspace))
            print(List(workspace))
            "##
        ),
    );
    assert_eq!(output, ["print: true", "print: gui ", "print: false Cannot Destroy() Terrain", "print: Camera Terrain"]);
}

/// What they refuse: a Parent write by class, Instance.new and Instance.fromExisting, Clone (nil, or refused by full name), Destroy;
/// the Stats' items take any but a copy, and their values lack a capability. A service's Clone is nil where a place does not save it.
#[test]
fn what_a_session_starts_with_refuses_what_a_client_refuses() {
    let (lua, engine) = start(play());
    let output = run(
        &lua,
        &engine,
        r##"
        local function Try(f, ...)
            local Ok, Result = pcall(f, ...)
            return if Ok then tostring(Result) else "!" .. tostring(Result)
        end
        local Chat = game:GetService("TextChatService")
        for _, Held in { game:GetService("GuiService").ScreenshotHud, game:GetService("NetworkClient").ClientReplicator, Chat.ChatWindowConfiguration, Chat.BubbleChatConfiguration, game.StarterPlayer.StarterPlayerScripts, workspace.Terrain, game.Stats.Network, } do
            print(Held, Try(function() Held.Parent = Held.Parent end), Try(Instance.new, Held.ClassName), Try(Instance.fromExisting, Held), Try(Held.Clone, Held), Try(function() Held:Destroy() return Held.Parent end))
        end
        local Item = game.Stats.Workspace.World
        Item.Name = "Renamed"
        print(Item:GetFullName(), Try(Item.GetValue, Item), Try(Item.GetValueString, Item), Try(function() return Item.DisplayName end))
        Item.Parent = workspace
        print(Item.Parent)
        print(Try(game.Clone, game), Try(game.Lighting.Clone, game.Lighting), Try(game.Stats.Clone, game.Stats), Try(game:GetService("RunService").Clone, game:GetService("RunService")), Try(game.TestService.Clone, game.TestService))
        print(Try(Instance.fromExisting, workspace), Try(Instance.fromExisting, game.StarterPlayer), Try(Instance.fromExisting, Instance.new("Folder")))
        "##,
    );
    assert_eq!(
        output,
        [
            "print: ScreenshotHud !Cannot change Parent of type ScreenshotHud !Unable to create an Instance of type \"ScreenshotHud\" !Unable to create an Instance of type \"ScreenshotHud\" nil nil",
            "print: ClientReplicator !Cannot change Parent of type ClientReplicator !Unable to create an Instance of type \"ClientReplicator\" !Unable to create an Instance of type \"ClientReplicator\" nil !The Parent property of NetworkClient.ClientReplicator is locked",
            "print: ChatWindowConfiguration !Cannot change Parent of type ChatWindowConfiguration !Unable to create an Instance of type \"ChatWindowConfiguration\" !Unable to create an Instance of type \"ChatWindowConfiguration\" !TextChatService.ChatWindowConfiguration cannot be cloned !The Parent property of TextChatService.ChatWindowConfiguration is locked",
            "print: BubbleChatConfiguration !Cannot change Parent of type BubbleChatConfiguration !Unable to create an Instance of type \"BubbleChatConfiguration\" !Unable to create an Instance of type \"BubbleChatConfiguration\" !TextChatService.BubbleChatConfiguration cannot be cloned nil",
            "print: StarterPlayerScripts !Cannot change Parent of type StarterPlayerScripts !Unable to create an Instance of type \"StarterPlayerScripts\" !Unable to create an Instance of type \"StarterPlayerScripts\" !StarterPlayer.StarterPlayerScripts cannot be cloned !The Parent property of StarterPlayer.StarterPlayerScripts is locked",
            "print: Terrain !Cannot change Parent of type Terrain !Unable to create an Instance of type \"Terrain\" !Unable to create an Instance of type \"Terrain\" !Cannot Clone() Terrain !Cannot Destroy() Terrain",
            "print: Network nil !Unable to create an Instance of type \"StatsItem\" !Unable to create an Instance of type \"StatsItem\" !Stats.Network cannot be cloned nil",
            "print: Stats.Workspace.Renamed !The current thread cannot call 'GetValue' (lacking capability Plugin) !The current thread cannot call 'GetValueString' (lacking capability Plugin) !The current thread cannot read 'DisplayName' (lacking capability Plugin)",
            "print: Workspace",
            "print: !Place cannot be cloned !Lighting cannot be cloned nil nil TestService",
            "print: !Unable to create an Instance of type \"Workspace\" !Unable to create an Instance of type \"StarterPlayer\" Folder",
        ]
    );
}

/// The Terrain keeps nothing of what a client's keeps nothing of, with no Changed; what it keeps changes, and a value that does not
/// cast is refused.
#[test]
fn the_terrain_keeps_nothing_of_some_writes() {
    let (lua, engine) = start(play());
    let output = run(
        &lua,
        &engine,
        r##"
        local Terrain, Fired = workspace.Terrain, {}
        Terrain.Changed:Connect(function(Property) table.insert(Fired, Property) end)
        Terrain.Name = "Other"
        Terrain.Anchored = false
        Terrain.Transparency = 1
        Terrain.Size = Vector3.one
        Terrain.Position = Vector3.one
        Terrain.CanCollide = false
        Terrain:PivotTo(CFrame.new(1, 2, 3))
        print(Terrain.Name, Terrain.Anchored, Terrain.Transparency, Terrain.Size, Terrain.Position, Terrain.CanCollide)
        print(pcall(function() Terrain.Size = {} end))
        Terrain.CanQuery = false
        Terrain.BrickColor = BrickColor.new("Bright blue")
        print(Terrain.CanQuery, Terrain.BrickColor)
        task.wait()
        print(table.concat(Fired, " "))
        "##,
    );
    assert_eq!(
        output,
        [
            "print: Terrain true 0 2044, 252, 2044 0, 0, 0 true",
            "print: false Unable to assign property Size. Vector3 expected, got table",
            "print: false Medium stone grey",
            "print: CanQuery",
        ]
    );
}

/// A server lists its own services, its DataModel named Game; a player's ServerReplicator and Stats items come before its PlayerAdded
/// and go after its leave.
#[test]
fn a_server_lists_its_services_and_a_replicator_a_player() {
    let (lua, engine) = start(server());
    let output = run(
        &lua,
        &engine,
        &format!(
            r##"{LIST}
            local Services = game:GetChildren()
            print(game.Name, #Services, Services[14], Services[15], game:FindFirstChild("NetworkClient"), game:FindFirstChild("ServerStorage"), game:FindFirstChild("ClusterPacketCache"))
            print(List(game:GetService("NetworkServer")), "|", List(game.Stats.Network), "|", List(workspace))
            print(#game.Stats:GetDescendants())
            "##
        ),
    );
    assert_eq!(
        output,
        ["print: Game 82 Players Script Context nil ServerStorage ClusterPacketCache", "print:  | StatsItem | Camera Terrain", "print: 611"]
    );
    let summary = run_pair(
        "replicators",
        r##"
local Players = game:GetService("Players")
return {
	Server = function(Context)
		local NetworkServer = game:GetService("NetworkServer")
		local Log = {}
		print("before", #NetworkServer:GetChildren(), #game:GetService("Stats").Network:GetChildren())
		NetworkServer.ChildAdded:Connect(function(Child) table.insert(Log, "added " .. Child.ClassName) end)
		NetworkServer.ChildRemoved:Connect(function(Child) table.insert(Log, `removed {Child:GetPlayer()} {Child.Parent} {#Players:GetPlayers()}`) end)
		Players.PlayerAdded:Connect(function(Player) table.insert(Log, `player {#NetworkServer:GetChildren()} {NetworkServer:GetChildren()[1]:GetPlayer() == Player}`) end)
		Players.PlayerRemoving:Connect(function(Player) table.insert(Log, "removing " .. Player.Name) end)
		task.wait(0.1)
		print(table.concat(Log, ", "))
		print(#game.Stats.Network:GetChildren(), NetworkServer.ServerReplicator:GetPlayer().Name)
		table.clear(Log)
		Players:GetPlayers()[1]:Kick("bye")
		task.wait(1.5)
		print(table.concat(Log, ", "))
		print(#game.Stats.Network:GetChildren(), #NetworkServer:GetChildren())
	end,
	Client = function()
		print(game:GetService("NetworkClient").ClientReplicator:GetPlayer() == Players.LocalPlayer, game:FindFirstChildWhichIsA("ServerReplicator", true))
		task.wait(1.8)
	end,
}
"##,
        None,
        &["--player", "Tester"],
    );
    let output = lines(&summary);
    for wanted in [
        "server print: before 0 1",
        "server print: added ServerReplicator, player 1 true",
        "server print: 2 Tester",
        "server print: removing Tester, removed Tester nil 0",
        "server print: 1 0",
        "client print: true nil",
    ] {
        assert!(output.iter().any(|line| line == wanted), "{wanted}: {output:?}");
    }
}

/// A loopback pair's client has the server's Terrain, starter folders and chat configurations as it has the rest of what the server
/// replicates: one of each, the same instance on both sides of a remote.
#[test]
fn a_loopback_pair_shares_what_the_place_holds() {
    let summary = run_pair(
        "shared",
        r##"
local Remote = game:GetService("ReplicatedStorage"):FindFirstChild("Shared")
return {
	Server = function()
		local Remote = Instance.new("RemoteEvent")
		Remote.Name = "Shared"
		Remote.Parent = game:GetService("ReplicatedStorage")
		local Marker = Instance.new("Folder")
		Marker.Name = "Marker"
		Marker.Parent = workspace.Terrain
		Remote.OnServerEvent:Connect(function(_, Terrain, Scripts, Window)
			print(Terrain == workspace.Terrain, Scripts == game.StarterPlayer.StarterPlayerScripts, Window == game:GetService("TextChatService").ChatWindowConfiguration)
		end)
		task.wait(0.5)
	end,
	Client = function()
		local Remote = game:GetService("ReplicatedStorage"):WaitForChild("Shared")
		local Terrains = 0
		for _, Child in workspace:GetChildren() do
			if Child:IsA("Terrain") then
				Terrains += 1
			end
		end
		print(Terrains, workspace.Terrain:WaitForChild("Marker").ClassName, #game.StarterPlayer:GetChildren(), #game:GetService("TextChatService"):GetChildren())
		Remote:FireServer(workspace.Terrain, game.StarterPlayer.StarterPlayerScripts, game:GetService("TextChatService").ChatWindowConfiguration)
		task.wait(0.3)
	end,
}
"##,
        None,
        &[],
    );
    let output = lines(&summary);
    for wanted in ["server print: true true true", "client print: 1 Folder 2 4"] {
        assert!(output.iter().any(|line| line == wanted), "{wanted}: {output:?}");
    }
}

/// Edit mode holds what Studio's edit session holds in its Workspace, StarterPlayer, GuiService and TextChatService.
#[test]
fn edit_mode_holds_the_places_own() {
    let (lua, engine) = start(Options::default());
    let output = run(
        &lua,
        &engine,
        &format!(
            r##"{LIST}
            print(List(workspace), "|", List(game.StarterPlayer), "|", List(game:GetService("GuiService")), "|", #game:GetService("TextChatService"):GetChildren())
            "##
        ),
    );
    assert_eq!(output, ["print: Camera Terrain | StarterPlayerScripts StarterCharacterScripts | ScreenshotHud | 4"]);
}
