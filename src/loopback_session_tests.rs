//! A loopback session of several clients (src/loopback, a `--client-profile` roster): each roster entry a real client of its
//! own linked to the one server. Each test runs a harness through `record::run` as `r-engine run --run-context loopback` does.

use std::path::{Path, PathBuf};

use crate::{
    launch::Host,
    loopback_tests::run_pair,
    record::run,
};

/// The output lines of a summary as `side[userId] kind: message`
fn lines(summary: &serde_json::Value) -> Vec<String> {
    summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let user = line["userId"].as_i64().map_or(String::new(), |id| format!("[{id}]"));
            format!("{}{user} {}: {}", line["side"].as_str().unwrap_or("-"), line["kind"].as_str().unwrap_or("?"), line["message"].as_str().unwrap_or(""))
        })
        .collect()
}

fn has(lines: &[String], wanted: &str) -> bool {
    lines.iter().any(|line| line == wanted)
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-session-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Each roster entry is a client of its own: the server's harness runs once and each client's once; each client's player is its
/// entry's (its user id, an unset one the lowest free, an unset name `Player<n>`); each client's lines carry its user id, and the
/// summary lists each client's counts in roster order
#[test]
fn a_roster_starts_a_client_for_each_entry() {
    let summary = run_pair(
        "roster",
        r##"
local Players = game:GetService("Players")
return {
	Server = function(Context)
		print("server starts", Context.Player.UserId)
		task.wait()
		local Ids = {}
		for _, Player in Players:GetPlayers() do
			table.insert(Ids, Player.Name .. "=" .. Player.UserId)
		end
		print("players", table.concat(Ids, " "))
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer
		print("client", Me.Name, Me.UserId, #Players:GetPlayers(), Context.Side)
		task.wait(0.1)
		if Me.UserId == 41 then
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":41}},{"identity":{"userId":93,"name":"Bea"}},{}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: server starts 41"), "{lines:?}");
    assert!(has(&lines, "server print: players Player=41 Bea=93 Player3=1"), "{lines:?}");
    assert!(has(&lines, "client[41] print: client Player 41 3 client"), "{lines:?}");
    assert!(has(&lines, "client[93] print: client Bea 93 3 client"), "{lines:?}");
    assert!(has(&lines, "client[1] print: client Player3 1 3 client"), "{lines:?}");
    assert_eq!(lines.iter().filter(|line| line.starts_with("server print: server starts")).count(), 1, "{lines:?}");
    let clients = summary["loopback"]["clients"].as_array().unwrap();
    let ids: Vec<i64> = clients.iter().map(|client| client["userId"].as_i64().unwrap()).collect();
    assert_eq!(ids, [41, 93, 1]);
    assert!(clients.iter().all(|client| client["joinedAt"] == 0), "{clients:?}");
    let created: u64 = clients.iter().map(|client| client["replicated"]["created"].as_u64().unwrap()).sum();
    assert_eq!(summary["loopback"]["replicated"]["created"].as_u64(), Some(created));
}

/// In a session of several clients a client's Kick of its own player cuts off that client alone, the first of the roster or
/// another: the others hear the server and reach it as before and see the kicked player leave; the kicked one goes on seeing them all.
/// Kicking another player raises and does nothing (measured: tools/parity/probes/loopback/client_kick.luau).
#[test]
fn a_client_kicking_itself_leaves_the_other_clients_connected() {
    for kicked in [1, 2] {
        let harness = r##"
local Players = game:GetService("Players")
local Storage = game:GetService("ReplicatedStorage")
return {
	Server = function(Context)
		local Talk = Instance.new("RemoteEvent")
		Talk.Name = "Talk"
		Talk.OnServerEvent:Connect(function(Player, Label) print("heard", Player.UserId, Label) end)
		Players.PlayerRemoving:Connect(function(Player) print("removing", Player.UserId, #Players:GetPlayers()) end)
		Talk.Parent = Storage
		task.wait(1)
		Talk:FireAllClients()
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer
		local Talk = Storage:WaitForChild("Talk")
		local Heard, Seen = 0, {}
		Talk.OnClientEvent:Connect(function() Heard += 1 end)
		Players.PlayerRemoving:Connect(function(Player) table.insert(Seen, Player.UserId) end)
		task.wait(0.2)
		if Me.UserId == KICKED then
			for _, Player in Players:GetPlayers() do
				if Player ~= Me then print("other", pcall(Player.Kick, Player, "out")) break end
			end
			task.wait(0.2)
			print("before", #Players:GetPlayers(), #Seen)
			Me:Kick("bye")
		end
		task.wait(1.2)
		Talk:FireServer("end")
		print("end", Heard, #Players:GetPlayers(), table.concat(Seen, " "))
		task.wait(0.2)
		if Me.UserId == 3 then print("@done") end
	end,
}
"##
        .replace("KICKED", &kicked.to_string());
        let summary = run_pair("own-kick-roster", &harness, None, &["--client-profile", r#"[{"identity":{"userId":1}},{"identity":{"userId":2}},{"identity":{"userId":3}}]"#]);
        let lines = lines(&summary);
        let staying: Vec<i32> = [1, 2, 3].into_iter().filter(|&id| id != kicked).collect();
        let mut wanted = vec![
            format!("client[{kicked}] print: other false Cannot kick a non-local Player from a LocalScript"),
            format!("client[{kicked}] print: before 3 0"),
            format!("client[{kicked}] print: end 0 3 "),
            format!("server print: removing {kicked} 2"),
        ];
        for id in staying {
            wanted.push(format!("client[{id}] print: end 1 2 {kicked}"));
            wanted.push(format!("server print: heard {id} end"));
        }
        for wanted in wanted {
            assert!(has(&lines, &wanted), "{wanted}: {lines:#?}");
        }
        assert!(!has(&lines, &format!("server print: heard {kicked} end")), "{lines:#?}");
        assert_eq!(lines.iter().filter(|line| line.contains("removing")).count(), 1, "{lines:#?}");
    }
}

/// A roster of one is a run of one client: its lines and summary keep their shape
#[test]
fn a_roster_of_one_keeps_a_lone_clients_shape() {
    let summary = run_pair(
        "roster-one",
        "return { Client = function() print('one', game:GetService('Players').LocalPlayer.UserId) print('@done') end }",
        None,
        &["--client-profile", r#"[{"identity":{"userId":7}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "client print: one 7"), "{lines:?}");
    assert!(summary["loopback"].get("clients").is_none(), "{summary}");
}

/// What a roster cannot be is refused before anything boots, naming the entry and the field
#[test]
fn roster_mistakes_are_refused_before_the_run() {
    let refused = |extra: &[&str], record: bool| -> String {
        let mut words: Vec<String> = ["--harness", "x.luau", "--run-context", "loopback"].iter().map(|s| s.to_string()).collect();
        if record {
            words.extend(["--out".to_string(), "out".to_string()]);
        }
        words.extend(extra.iter().map(|s| s.to_string()));
        match run::parse(&words, record) {
            Err(error) => error,
            Ok(args) => match crate::launch::prepare(&args.engine, Path::new(".")) {
                Err(error) => error,
                Ok(_) => String::from("accepted"),
            },
        }
    };
    let error = refused(&["--client-profile", r#"[{"identity":{"userId":5}},{"identity":{"userId":5}}]"#], false);
    assert!(error.contains("roster entries 1 and 2 are both user 5"), "{error}");
    let error = refused(&["--client-profile", "[]"], false);
    assert!(error.contains("roster lists one client profile or more"), "{error}");
    let error = refused(&["--client-profile", "[{}]", "--client-profile", "[{}]"], false);
    assert!(error.contains("a second roster"), "{error}");
    let error = refused(&["--client-profile", r#"[{},{"data":{}}]"#], false);
    assert!(error.contains("roster entry 2: data is the server's"), "{error}");
    let error = refused(&["--client-profile", r#"[{},{"identity":{"userId":1.5}}]"#], false);
    assert!(error.contains("roster entry 2: identity.userId"), "{error}");
    let words: Vec<String> = ["--harness", "x.luau", "--client-profile", "[{},{}]"].iter().map(|s| s.to_string()).collect();
    let args = run::parse(&words, false).unwrap();
    let error = crate::launch::prepare(&args.engine, Path::new(".")).map(|_| ()).unwrap_err();
    assert!(error.contains("pass --run-context loopback"), "{error}");
    let error = refused(&["--record-side", "client:x"], true);
    assert!(error.contains("--record-side client:<userId>"), "{error}");
    let error = refused(&["--record-side", "client:7"], false);
    assert!(error.contains("a loopback recording's"), "{error}");
    // (a profile's own layers still split around a roster's brackets and semicolons)
    let parts = crate::client_profile::split_spec(r#"phone;[{"identity":{"name":"a;b"}},{}];{"device":{"kind":"touch"}}"#);
    assert_eq!(parts, ["phone", r#"[{"identity":{"name":"a;b"}},{}]"#, r#"{"device":{"kind":"touch"}}"#]);
}

/// One client fires, the server acts, another hears it: FireClient reaches the client of its player alone, FireAllClients each
/// client; calls each client makes at once (each numbering its own from the same start) come back to their callers; the server's
/// calls to each client come back from that client
#[test]
fn one_client_fires_and_another_hears() {
    let summary = run_pair(
        "relay",
        r##"
local Storage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
return {
	Server = function(Context)
		local Relay = Instance.new("RemoteEvent")
		Relay.Name = "Relay"
		Relay.Parent = Storage
		local Ask = Instance.new("RemoteFunction")
		Ask.Name = "Ask"
		Ask.Parent = Storage
		Relay.OnServerEvent:Connect(function(Player, To)
			local Target = Players:GetPlayerByUserId(To)
			Relay:FireClient(Target, "from", Player)
			Relay:FireAllClients("all", Player.UserId)
		end)
		Ask.OnServerInvoke = function(Player, Delay)
			task.wait(Delay)
			return Player.UserId * 10
		end
		task.wait(0.5)
		for _, Player in Players:GetPlayers() do
			task.spawn(function()
				print("InvokeClient", Player.UserId, Ask:InvokeClient(Player))
			end)
		end
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		local Relay = Storage:WaitForChild("Relay")
		local Ask = Storage:WaitForChild("Ask")
		Ask.OnClientInvoke = function()
			return Me + 1000
		end
		local Heard = {}
		Relay.OnClientEvent:Connect(function(Kind, Value)
			table.insert(Heard, Kind .. " " .. (if typeof(Value) == "Instance" then Value.Name .. "#" .. Value.UserId else tostring(Value)))
		end)
		if Me == 1 then
			Relay:FireServer(2)
		end
		local Answers = {}
		task.spawn(function()
			table.insert(Answers, "slow " .. Ask:InvokeServer(0.2))
		end)
		table.insert(Answers, "fast " .. Ask:InvokeServer(0.05))
		task.wait(1)
		print("heard", table.concat(Heard, "; "), "answers", table.concat(Answers, "; "))
		if Me == 1 then
			task.wait(0.1)
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":1,"name":"A"}},{"identity":{"userId":2,"name":"B"}},{"identity":{"userId":3,"name":"C"}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "client[1] print: heard all 1 answers fast 10; slow 10"), "{lines:?}");
    assert!(has(&lines, "client[2] print: heard from A#1; all 1 answers fast 20; slow 20"), "{lines:?}");
    assert!(has(&lines, "client[3] print: heard all 1 answers fast 30; slow 30"), "{lines:?}");
    for user in 1..=3 {
        assert!(has(&lines, &format!("server print: InvokeClient {user} {}", user + 1000)), "{lines:?}");
    }
}

/// Another player's PlayerGui is out of a client's view (measured, clients_private.luau): a client has no copy of it; what the
/// server moves in leaves the client's DataModel as for a move out of the containers, misses what changes there and comes back
/// as the same instance holding the server's values and attributes; one made there arrives new when it comes out
#[test]
fn another_players_gui_is_out_of_a_clients_view() {
    let summary = run_pair(
        "private",
        r##"
local Storage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
return {
	Server = function(Context)
		task.wait()
		local One = Players:GetPlayerByUserId(1)
		local Marker = Instance.new("Folder")
		Marker.Name = "Marker"
		Marker.Parent = One.PlayerGui
		local Pack = Instance.new("Folder")
		Pack.Name = "Pack"
		Pack.Parent = One.Backpack
		local Roamer = Instance.new("StringValue")
		Roamer.Name = "Roamer"
		Roamer.Value = "start"
		Roamer.Parent = Storage
		task.wait(0.3)
		Roamer.Parent = One.PlayerGui
		task.wait(0.1)
		Roamer.Value = "written"
		Roamer:SetAttribute("Step", 1)
		task.wait(0.1)
		Roamer.Parent = Storage
		task.wait(0.1)
		local Made = Instance.new("Folder")
		Made.Name = "Made"
		Made.Parent = One.PlayerGui
		task.wait(0.1)
		Made.Parent = Storage
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		local Held = Storage:WaitForChild("Roamer")
		Held:SetAttribute("Seen", true)
		local One = Players:GetPlayerByUserId(1)
		local Names = {}
		for _, Child in One:GetChildren() do
			table.insert(Names, Child.Name)
		end
		table.sort(Names)
		print("player1 has", table.concat(Names, ","), "pack", One:WaitForChild("Backpack"):FindFirstChild("Pack") ~= nil)
		local Log = {}
		Held.Changed:Connect(function(Value)
			table.insert(Log, "value " .. tostring(Value))
		end)
		Held.AncestryChanged:Connect(function(_, Parent)
			table.insert(Log, "ancestry " .. tostring(Parent and Parent.Name))
		end)
		task.wait(0.35)
		print("in gui", tostring(Held.Parent and Held.Parent.Name))
		task.wait(0.2)
		print("back", Storage:FindFirstChild("Roamer") == Held, Held.Value, Held:GetAttribute("Step"), Held:GetAttribute("Seen"), table.concat(Log, ","))
		task.wait(0.3)
		print("made", Storage:FindFirstChild("Made") ~= nil)
		if Me == 2 then
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "client[1] print: player1 has Backpack,PlayerGui,PlayerScripts,StarterGear pack true"), "{lines:?}");
    assert!(has(&lines, "client[2] print: player1 has Backpack,StarterGear pack true"), "{lines:?}");
    assert!(has(&lines, "client[1] print: in gui PlayerGui"), "{lines:?}");
    assert!(has(&lines, "client[2] print: in gui nil"), "{lines:?}");
    assert!(has(&lines, "client[1] print: back true written 1 true ancestry PlayerGui,value written,ancestry ReplicatedStorage"), "{lines:?}");
    assert!(has(&lines, "client[2] print: back true written 1 nil ancestry nil,value written,ancestry ReplicatedStorage"), "{lines:?}");
    assert!(has(&lines, "client[1] print: made true") && has(&lines, "client[2] print: made true"), "{lines:?}");
}

/// The PlayerGui of a player a harness lets in with no client of its own (Context.Join(profile)), before the join or after it, is
/// out of every client's view as another client's player's is: a lone client's as a roster's (backlog LB-ONE-CLIENT-GUIS: a lone
/// client was sent it whole, at the join and after)
#[test]
fn a_player_with_no_client_keeps_its_gui_from_every_client() {
    let harness = r##"
local Storage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
local function Mark(Name, Parent)
	local Folder = Instance.new("Folder")
	Folder.Name = Name
	Folder.Parent = Parent
	return Folder
end
return {
	Server = function(Context)
		local Early = Context.Join({ identity = { userId = 7 } })
		Mark("EarlyMarker", Early.PlayerGui)
		local Roamer = Instance.new("StringValue")
		Roamer.Name = "Roamer"
		Roamer.Value = "start"
		Roamer.Parent = Storage
		task.wait()
		local Late = Context.Join({ identity = { userId = 8 } })
		Mark("LateMarker", Late.PlayerGui)
		task.wait(0.3)
		Roamer.Parent = Late.PlayerGui
		task.wait(0.1)
		Roamer.Value = "written"
		Mark("Inside", Late.PlayerGui)
		task.wait(0.1)
		Roamer.Parent = Storage
		task.wait(0.1)
		local Made = Mark("Made", Late.PlayerGui)
		Mark("Below", Made)
		task.wait(0.1)
		Made.Parent = Storage
	end,
	Client = function(Context)
		local Held = Storage:WaitForChild("Roamer")
		while not Players:GetPlayerByUserId(8) do
			task.wait()
		end
		for _, Id in { 7, 8 } do
			local Names = {}
			for _, Child in Players:GetPlayerByUserId(Id):GetChildren() do
				table.insert(Names, Child.Name)
			end
			table.sort(Names)
			print("player" .. Id .. " has", table.concat(Names, ","))
		end
		local Log = {}
		Held.Changed:Connect(function(Value)
			table.insert(Log, "value " .. tostring(Value))
		end)
		Held.AncestryChanged:Connect(function(_, Parent)
			table.insert(Log, "ancestry " .. tostring(Parent and Parent.Name))
		end)
		task.wait(0.35)
		print("in gui", tostring(Held.Parent and Held.Parent.Name))
		task.wait(0.2)
		print("back", Storage:FindFirstChild("Roamer") == Held, Held.Value, table.concat(Log, ","))
		task.wait(0.3)
		local Made = Storage:FindFirstChild("Made")
		print("made", Made ~= nil, Made ~= nil and Made:FindFirstChild("Below") ~= nil, game:FindFirstChild("Inside", true) == nil)
		if Players.LocalPlayer.UserId == Context.Last then
			print("@done")
		end
	end,
}
"##;
    for (roster, users) in [(None, &[1][..]), (Some(r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#), &[1, 2][..])] {
        let last = users[users.len() - 1].to_string();
        let mut extra = vec!["--context", &*format!(r#"{{"Last":{last}}}"#)].into_iter().map(str::to_string).collect::<Vec<_>>();
        if let Some(roster) = roster {
            extra.extend(["--client-profile".to_string(), roster.to_string()]);
        }
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let summary = run_pair("no-client-gui", harness, None, &extra);
        let lines = lines(&summary);
        for &user in users {
            let side = if roster.is_some() { format!("client[{user}]") } else { "client".to_string() };
            for wanted in [
                "player7 has Backpack,StarterGear",
                "player8 has Backpack,StarterGear",
                "in gui nil",
                "back true written ancestry nil,value written,ancestry ReplicatedStorage",
                "made true true true",
            ] {
                assert!(has(&lines, &format!("{side} print: {wanted}")), "{side} {wanted}: {lines:?}");
            }
        }
    }
}

/// A client its harness lets go (Context.Leave(player)) steps no more and the server's calls waiting on it raise; the others go
/// on, their calls answered and the server's events reaching them
#[test]
fn a_client_that_leaves_lets_the_others_go_on() {
    let summary = run_pair(
        "leave",
        r##"
local Storage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
return {
	Server = function(Context)
		local Ask = Instance.new("RemoteFunction")
		Ask.Name = "Ask"
		Ask.Parent = Storage
		local Talk = Instance.new("RemoteEvent")
		Talk.Name = "Talk"
		Talk.Parent = Storage
		task.wait(0.1)
		for _, User in { 1, 2 } do
			task.spawn(function()
				print("InvokeClient", User, pcall(Ask.InvokeClient, Ask, Players:GetPlayerByUserId(User)))
			end)
		end
		task.wait(0.05)
		Context.Leave(Players:GetPlayerByUserId(2))
		task.wait(0.5)
		print("players", #Players:GetPlayers())
		Talk:FireAllClients("after")
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		local Ask = Storage:WaitForChild("Ask")
		Storage:WaitForChild("Talk").OnClientEvent:Connect(function(Label)
			print("heard", Label)
		end)
		Ask.OnClientInvoke = function()
			task.wait(if Me == 2 then 5 else 0.2)
			return "answer" .. Me
		end
		task.wait(1)
		print("still here", Me)
		if Me == 1 then
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":1,"name":"One"}},{"identity":{"userId":2,"name":"Two"}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: InvokeClient 2 false Player Two disconnected during remote call to ReplicatedStorage.Ask"), "{lines:?}");
    assert!(has(&lines, "server print: InvokeClient 1 true answer1"), "{lines:?}");
    assert!(has(&lines, "server print: players 1"), "{lines:?}");
    assert!(has(&lines, "client[1] print: heard after") && has(&lines, "client[1] print: still here 1"), "{lines:?}");
    assert!(!has(&lines, "client[2] print: still here 2") && !has(&lines, "client[2] print: heard after"), "{lines:?}");
}

/// A held join holds the whole roster, Join() lets them all in at the frame's end, and a player a harness lets in with a profile
/// of its own never takes a client's user id, nor one it names (a waiting client's included)
#[test]
fn a_held_join_holds_the_roster_and_keeps_its_ids() {
    let summary = run_pair(
        "held",
        r##"
local Players = game:GetService("Players")
return {
	Server = function(Context)
		Context.HoldJoin()
		local Guest = Context.Join({ identity = { name = "Guest" } })
		print("guest", Guest.UserId)
		print("taken", pcall(Context.Join, { identity = { name = "Copy", userId = 2 } }))
		task.wait(0.1)
		print("before", #Players:GetPlayers())
		print("joined", Context.Join().UserId)
		task.wait()
		print("after", #Players:GetPlayers())
	end,
	Client = function(Context)
		print("client", Players.LocalPlayer.UserId, #Players:GetPlayers())
		task.wait(0.1)
		if Players.LocalPlayer.UserId == 1 then
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: guest 3"), "{lines:?}");
    assert!(lines.iter().any(|line| line.starts_with("server print: taken false") && line.contains("user 2 is a client of the run")), "{lines:?}");
    assert!(has(&lines, "server print: before 1") && has(&lines, "server print: joined 1") && has(&lines, "server print: after 3"), "{lines:?}");
    assert!(has(&lines, "client[1] print: client 1 3") && has(&lines, "client[2] print: client 2 3"), "{lines:?}");
    let clients = summary["loopback"]["clients"].as_array().unwrap();
    assert!(clients.iter().all(|client| client["joinedAt"].as_u64().is_some_and(|frame| frame > 0)), "{clients:?}");
}

/// `--record-side client:<userId>` records the world of the client whose player is that user, wherever it is in the roster;
/// events.json's client lines carry each client's user id
#[test]
fn record_side_names_a_client_by_its_user() {
    let dir = scratch("record");
    let harness = dir.join("Recorded.luau");
    std::fs::write(
        &harness,
        r##"
return {
	Client = function()
		local Me = game:GetService("Players").LocalPlayer.UserId
		local Own = Instance.new("Part")
		Own.Name = "Mine" .. Me
		Own.Parent = workspace
		print("made", Own.Name)
	end,
}
"##,
    )
    .unwrap();
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let record = |out: &Path, roster: &str| {
        let words: Vec<String> = [
            "--harness", &harness.to_string_lossy(), "--roots", &empty.to_string_lossy(), "--seconds", "0.2", "--run-context", "loopback", "--out", &out.to_string_lossy(),
            "--client-profile", roster, "--record-side", "client:93",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let args = run::parse(&words, true).unwrap();
        run::record(&args, &Host::default()).unwrap()
    };
    let has_name = |root: &Path, name: &str| {
        let bytes = std::fs::read(root.join("scene.rbxm")).unwrap();
        bytes.windows(name.len()).any(|window| window == name.as_bytes())
    };
    for (label, roster) in [("first", r#"[{"identity":{"userId":41}},{"identity":{"userId":93}}]"#), ("second", r#"[{"identity":{"userId":93}},{"identity":{"userId":41}}]"#)] {
        let out = dir.join(label);
        let summary = record(&out, roster);
        assert!(has_name(&out, "Mine93") && !has_name(&out, "Mine41"), "{label}: the recording is client 93's world");
        let events = std::fs::read_to_string(out.join("events.json")).unwrap();
        assert!(events.contains("\"userId\": 41") && events.contains("\"userId\": 93"), "{events}");
        assert_eq!(summary["loopback"]["clients"].as_array().map(Vec::len), Some(2));
    }
    let words: Vec<String> = ["--harness", &harness.to_string_lossy(), "--roots", &empty.to_string_lossy(), "--run-context", "loopback", "--out", &dir.join("none").to_string_lossy(), "--client-profile", "[{},{}]", "--record-side", "client:93"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let error = run::record(&run::parse(&words, true).unwrap(), &Host::default()).unwrap_err();
    assert!(error.contains("no client of the run is user 93"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// At `--identity 4` each client's harness runs in its own client's Studio VM (lua/vms.rs), as the server's runs in the server's:
/// one module the server makes in ReplicatedStorage, required by the tooling and the game on the server and on two clients, is
/// six results, each VM's own, and `_G` is each VM's own
#[test]
fn each_client_has_a_studio_vm_of_its_own() {
    let summary = run_pair(
        "studio-vms",
        r##"
local RS = game:GetService("ReplicatedStorage")
return {
	Server = function(Context)
		_G.Mark = "server"
		local Module = Instance.new("ModuleScript")
		Module.Name = "Shared"
		Module.Source = "return {}"
		Module.Parent = RS
		require(Module).Marked = "server"
		local Game = Instance.new("Script")
		Game.Source = 'print("server game", _G.Mark, require(game:GetService("ReplicatedStorage").Shared).Marked)'
		Game.Parent = game:GetService("ServerScriptService")
		task.wait(0.5)
		print("server tool", _G.Mark, require(Module).Marked)
	end,
	Client = function(Context)
		local Me = game:GetService("Players").LocalPlayer.UserId
		_G.Mark = Me
		local Module = RS:WaitForChild("Shared")
		require(Module).Marked = Me
		local Game = Instance.new("LocalScript")
		Game.Source = 'print("client game", game:GetService("Players").LocalPlayer.UserId, _G.Mark, require(game:GetService("ReplicatedStorage").Shared).Marked)'
		Game.Parent = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui")
		task.wait(0.5)
		print("client tool", Me, _G.Mark, require(Module).Marked)
	end,
}
"##,
        None,
        &["--identity", "4", "--client-profile", r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#],
    );
    let mut lines: Vec<String> = lines(&summary).into_iter().filter(|line| line.contains(" print: ")).collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            "client[1] print: client game 1 nil nil",
            "client[1] print: client tool 1 1 1",
            "client[2] print: client game 2 nil nil",
            "client[2] print: client tool 2 2 2",
            "server print: server game nil nil",
            "server print: server tool server server",
        ],
        "{lines:?}"
    );
}

/// Edge cases of per-client visibility and hidden tracking: a PlayerGui under ReplicatedStorage is shared (not private),
/// interleaved shared and private writes in one frame reach only their audiences, a hidden item moved into a shared container
/// arrives whole, re-entering after hiding updates properties and attributes cleanly, destroying Lacks/Stale hidden items leaves
/// no stray copies, and mixed reliable/unreliable/targeted remotes in the same frame arrive with intact table/buffer/string payloads.
#[test]
fn views_and_hidden_edge_cases() {
    let summary = run_pair(
        "views-hidden",
        r##"
local Storage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
return {
	Server = function()
		-- A Folder named PlayerGui under ReplicatedStorage is shared (not a Player's PlayerGui).
		local SharedGui = Instance.new("Folder")
		SharedGui.Name = "PlayerGui"
		SharedGui.Parent = Storage
		local SharedVal = Instance.new("IntValue")
		SharedVal.Name = "SharedVal"
		SharedVal.Value = 10
		SharedVal.Parent = SharedGui

		local Rel = Instance.new("RemoteEvent")
		Rel.Name = "Rel"
		Rel.Parent = Storage
		local Unrel = Instance.new("UnreliableRemoteEvent")
		Unrel.Name = "Unrel"
		Unrel.Parent = Storage

		task.wait(0.1)
		local P1 = Players:GetPlayerByUserId(1)
		local P2 = Players:GetPlayerByUserId(2)
		local G1 = P1:WaitForChild("PlayerGui")
		local G2 = P2:WaitForChild("PlayerGui")

		-- Interleaved shared + P1 private + P2 private writes in one frame
		local Priv1 = Instance.new("IntValue")
		Priv1.Name = "Priv1"
		Priv1.Value = 101
		Priv1.Parent = G1
		SharedVal.Value = 20
		local Priv2 = Instance.new("IntValue")
		Priv2.Name = "Priv2"
		Priv2.Value = 202
		Priv2.Parent = G2

		-- Never-seen (Lacks for P2) item born in G1, then moved to Storage
		local BornPrivate = Instance.new("StringValue")
		BornPrivate.Name = "BornPrivate"
		BornPrivate.Value = "secret"
		BornPrivate.Parent = G1

		-- Item to destroy while Lacks for P2
		local DoomedLacks = Instance.new("StringValue")
		DoomedLacks.Name = "DoomedLacks"
		DoomedLacks.Value = "lacks"
		DoomedLacks.Parent = G1

		-- Item to visit G1 (Stale for P2) and be destroyed while hidden
		local DoomedStale = Instance.new("StringValue")
		DoomedStale.Name = "DoomedStale"
		DoomedStale.Value = "stale0"
		DoomedStale.Parent = Storage

		-- Mixed reliable + targeted + unreliable with shared tables/buffers/strings/instances in one frame
		local Payload = { tag = "hello", nums = { 1, 2, 3 }, buf = buffer.fromstring("ABCD"), ref = SharedVal }
		Rel:FireAllClients("all", Payload)
		Rel:FireClient(P2, "only2", Payload)
		Unrel:FireAllClients("unrel", { k = "v", b = buffer.fromstring("XY") })

		task.wait(0.15)
		-- Move BornPrivate out to Storage (P2 transitions Lacks -> visible)
		BornPrivate.Value = "public"
		BornPrivate:SetAttribute("Stage", 1)
		BornPrivate.Parent = Storage
		-- Move DoomedStale into G1 (P2 transitions visible -> Stale)
		DoomedStale.Parent = G1
		DoomedStale.Value = "stale1"
		-- Destroy DoomedLacks while still Lacks for P2
		DoomedLacks:Destroy()

		task.wait(0.15)
		-- Move BornPrivate back to G1 (P2 -> Stale), mutate, then back to Storage next frame
		BornPrivate.Parent = G1
		BornPrivate.Value = "hidden-edit"
		BornPrivate:SetAttribute("Stage", 2)
		-- Destroy DoomedStale while Stale for P2
		DoomedStale:Destroy()

		task.wait(0.15)
		-- Re-entry of BornPrivate into Storage (P2 transitions Stale -> visible with fresh props+attrs)
		BornPrivate.Parent = Storage
	end,
	Client = function()
		local Me = Players.LocalPlayer.UserId
		local MyGui = Players.LocalPlayer:WaitForChild("PlayerGui")
		local SharedGui = Storage:WaitForChild("PlayerGui")
		local SharedVal = SharedGui:WaitForChild("SharedVal")
		local Rel = Storage:WaitForChild("Rel")
		local Unrel = Storage:WaitForChild("Unrel")
		local Events = {}
		Rel.OnClientEvent:Connect(function(Kind, T)
			-- Mutating T must not leak to another client
			T.tag = "mutated-" .. Me
			table.insert(Events, Kind .. ":" .. T.nums[3] .. ":" .. buffer.tostring(T.buf) .. ":" .. tostring(T.ref == SharedVal))
		end)
		Unrel.OnClientEvent:Connect(function(Kind, T)
			table.insert(Events, Kind .. ":" .. T.k .. ":" .. buffer.tostring(T.b))
		end)
		task.wait(0.2)
		local p1 = MyGui:FindFirstChild("Priv1")
		local p2 = MyGui:FindFirstChild("Priv2")
		print("t1", SharedVal.Value, p1 and p1.Value or -1, p2 and p2.Value or -1, table.concat(Events, "|"))
		task.wait(0.2)
		local bp = Storage:FindFirstChild("BornPrivate")
		print("t2", bp and bp.Value or "nil", bp and bp:GetAttribute("Stage") or -1, Storage:FindFirstChild("DoomedStale") ~= nil)
		task.wait(0.35)
		local bp2 = Storage:FindFirstChild("BornPrivate")
		print("t3", bp2 and bp2.Value or "nil", bp2 and bp2:GetAttribute("Stage") or -1, MyGui:FindFirstChild("DoomedLacks") ~= nil, MyGui:FindFirstChild("DoomedStale") ~= nil)
		if Me == 2 then
			print("@done")
		end
	end,
}
"##,
        None,
        &["--client-profile", r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "client[1] print: t1 20 101 -1 all:3:ABCD:true|unrel:v:XY"), "{lines:?}");
    assert!(has(&lines, "client[2] print: t1 20 -1 202 all:3:ABCD:true|only2:3:ABCD:true|unrel:v:XY"), "{lines:?}");
    assert!(has(&lines, "client[1] print: t2 public 1 false"), "{lines:?}");
    assert!(has(&lines, "client[2] print: t2 public 1 false"), "{lines:?}");
    assert!(has(&lines, "client[1] print: t3 hidden-edit 2 false false"), "{lines:?}");
    assert!(has(&lines, "client[2] print: t3 hidden-edit 2 false false"), "{lines:?}");
}

/// A swing of the right arm, made for this test: 0.6 s, the arm turned 1.2 rad at 0.3 s (served as an asset id by `--animations`; the characters load at about 0.9 s)
const ATTACK: &str = r#"<roblox version="4">
	<Item class="KeyframeSequence" referent="RBX0">
		<Properties>
			<string name="Name">Attack</string>
			<bool name="Loop">false</bool>
			<token name="Priority">2</token>
		</Properties>
		@KEYFRAMES@
	</Item>
</roblox>"#;

fn attack_clip() -> String {
    let keyframe = |index: usize, time: f64, angle: f64| {
        let (sin, cos) = angle.sin_cos();
        format!(
            r#"<Item class="Keyframe" referent="K{index}"><Properties><string name="Name">Keyframe</string><float name="Time">{time}</float></Properties>
<Item class="Pose" referent="K{index}a"><Properties><string name="Name">HumanoidRootPart</string><float name="Weight">0</float></Properties>
<Item class="Pose" referent="K{index}b"><Properties><string name="Name">LowerTorso</string><float name="Weight">0</float></Properties>
<Item class="Pose" referent="K{index}c"><Properties><string name="Name">UpperTorso</string><float name="Weight">0</float></Properties>
<Item class="Pose" referent="K{index}d"><Properties><string name="Name">RightUpperArm</string>
<CoordinateFrame name="CFrame"><X>0</X><Y>0</Y><Z>0</Z><R00>1</R00><R01>0</R01><R02>0</R02><R10>0</R10><R11>{cos}</R11><R12>{}</R12><R20>0</R20><R21>{sin}</R21><R22>{cos}</R22></CoordinateFrame>
<float name="Weight">1</float></Properties></Item></Item></Item></Item></Item>"#,
            -sin
        )
    };
    ATTACK.replace("@KEYFRAMES@", &[keyframe(0, 0.0, 0.0), keyframe(1, 0.3, 1.2), keyframe(2, 0.6, 0.0)].join("\n"))
}

/// Another player's animation is in a client's recording (measured in Roblox 0.747 sessions of a server and two clients:
/// animation_replication_owner.luau): the second client swings the arm of its own R15 character, the server's and the first
/// client's copies of the track play on their copies of that character, and the first client's recording has the arm move
#[test]
fn another_players_attack_is_in_a_clients_recording() {
    let dir = scratch("attack");
    let animations = dir.join("animations");
    std::fs::create_dir_all(&animations).unwrap();
    std::fs::write(animations.join("77001.rbxmx"), attack_clip()).unwrap();
    let harness = dir.join("Attack.luau");
    std::fs::write(
        &harness,
        r##"
local Players = game:GetService("Players")
local function Character(UserId)
	local Player = Players:GetPlayerByUserId(UserId)
	while not (Player and Player.Character and Player.Character:FindFirstChild("Humanoid")) do
		task.wait()
		Player = Players:GetPlayerByUserId(UserId)
	end
	return Player.Character
end
local function Swing(Rig)
	local Attack = Instance.new("Animation")
	Attack.AnimationId = "rbxassetid://77001"
	Rig.Humanoid:WaitForChild("Animator", 2):LoadAnimation(Attack):Play(0)
end
-- (the attack's: B's client plays its own character's mood too, world/character_mood.rs)
local function Tracks(Rig)
	local Count = 0
	for _, Track in Rig.Humanoid:WaitForChild("Animator", 2):GetPlayingAnimationTracks() do
		if Track.Animation.AnimationId == "rbxassetid://77001" then
			Count += 1
		end
	end
	return Count
end
return {
	Server = function()
		Players.PlayerAdded:Connect(function(Player)
			Player.CharacterAdded:Connect(function(Rig)
				Rig:WaitForChild("HumanoidRootPart").Anchored = true
			end)
		end)
		local B = Character(2)
		task.wait(0.4)
		print("tracks of B", Tracks(B))
	end,
	Client = function()
		local Me = Players.LocalPlayer.UserId
		local B = Character(2)
		task.wait(0.1)
		if Me == 2 then
			Swing(B)
		end
		task.wait(0.3)
		print("tracks of B", Tracks(B))
	end,
}
"##,
    )
    .unwrap();
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = dir.join("out");
    let words: Vec<String> = [
        "--harness", &harness.to_string_lossy(), "--roots", &empty.to_string_lossy(), "--seconds", "3", "--run-context", "loopback", "--offline", "--out", &out.to_string_lossy(),
        "--animations", &animations.to_string_lossy(), "--client-profile", r#"[{"identity":{"userId":1,"name":"A"}},{"identity":{"userId":2,"name":"B"}}]"#, "--record-side", "client:1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    run::record(&run::parse(&words, true).unwrap(), &Host::default()).unwrap();
    let events: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("events.json")).unwrap()).unwrap();
    let lines = lines(&events);
    // the server and the first client play the second client's track
    assert!(has(&lines, "server print: tracks of B 1"), "{lines:?}");
    assert!(has(&lines, "client[1] print: tracks of B 1"), "{lines:?}");
    assert!(has(&lines, "client[2] print: tracks of B 1"), "{lines:?}");
    // the first client's recording: B's arm swings
    let playback: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("playback.json")).unwrap()).unwrap();
    let arm = playback["motion"].as_array().unwrap().iter().find(|motion| motion["target"] == "B.RightUpperArm").unwrap_or_else(|| panic!("B's arm never moved: {}", playback["motion"]));
    let keys: Vec<Vec<f64>> = arm["keys"].as_array().unwrap().iter().map(|key| key["cframe"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()).collect();
    let swing = keys.iter().map(|key| key.iter().zip(&keys[0]).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max)).fold(0.0, f64::max);
    assert!(swing > 0.3, "B's arm moved {swing}: {arm}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A player's own tool is gripped by its client (services/tools.rs "Who makes it"): the server's copy of the client's grip is paired
/// with it, so the owner holds one grip and takes the server's writes to it, and the session's other clients take the copy whole;
/// the tool leaving takes every side's grip away
#[test]
fn a_clients_own_grip_reaches_its_server_and_the_other_clients() {
    let summary = run_pair(
        "grips",
        r##"
local Players = game:GetService("Players")
local function Grips(Model)
	local Found = {}
	for _, X in Model:GetDescendants() do
		if X.Name == "RightGrip" then
			table.insert(Found, X.Parent.Name .. ">" .. tostring(X.Part1 and X.Part1.Parent) .. " " .. X.C1.Y)
		end
	end
	return #Found .. (if #Found > 0 then " " .. table.concat(Found, "; ") else "")
end
local function Character(UserId)
	local Player = Players:GetPlayerByUserId(UserId)
	while not (Player and Player.Character and Player.Character:FindFirstChild("RightHand")) do
		task.wait()
		Player = Players:GetPlayerByUserId(UserId)
	end
	return Player.Character
end
return {
	Server = function(Context)
		local Shared = Instance.new("IntValue")
		Shared.Name = "Step"
		Shared.Parent = game:GetService("ReplicatedStorage")
		local C = Character(1)
		Character(2)
		task.wait(0.05)
		local Tool = Instance.new("Tool")
		Tool.Name = "Held"
		local Handle = Instance.new("Part")
		Handle.Name = "Handle"
		Handle.Parent = Tool
		Tool.Parent = Players:GetPlayerByUserId(1):FindFirstChildOfClass("Backpack")
		task.wait(0.05)
		C:FindFirstChildOfClass("Humanoid"):EquipTool(Tool)
		print("at the call", Grips(C))
		task.wait(0.1)
		print("held", Grips(C))
		C.RightHand.RightGrip.C1 = CFrame.new(0, 2, 0)
		task.wait(0.1)
		Shared.Value = 1
		task.wait(0.1)
		C:FindFirstChildOfClass("Humanoid"):UnequipTools()
		task.wait(0.1)
		print("unequipped", Grips(C))
		Shared.Value = 2
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		local Step = game:GetService("ReplicatedStorage"):WaitForChild("Step")
		local C = Character(1)
		while Step.Value < 1 do
			task.wait()
		end
		print("held", Me, Grips(C))
		while Step.Value < 2 do
			task.wait()
		end
		task.wait(0.05)
		print("unequipped", Me, Grips(C))
		if Me == 1 then
			task.wait(0.05)
			print("@done")
		end
	end,
}
"##,
        None,
        &["--seconds", "4", "--client-profile", r#"[{"identity":{"userId":1,"name":"A"}},{"identity":{"userId":2,"name":"B"}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: at the call 0"), "{lines:?}");
    assert!(has(&lines, "server print: held 1 RightHand>Held 0"), "{lines:?}");
    assert!(has(&lines, "client[1] print: held 1 1 RightHand>Held 2"), "{lines:?}");
    assert!(has(&lines, "client[2] print: held 2 1 RightHand>Held 2"), "{lines:?}");
    assert!(has(&lines, "server print: unequipped 0"), "{lines:?}");
    assert!(has(&lines, "client[1] print: unequipped 1 0"), "{lines:?}");
    assert!(has(&lines, "client[2] print: unequipped 2 0"), "{lines:?}");
}

/// A client's own moves of its tools (services/tools.rs "A client's own tools"): its equip reaches its server and the session's
/// other client, its unequip the frame after comes after it and is not undone by its own move sent back, and the server's Activated
/// fires for its Activate
#[test]
fn a_clients_own_tool_moves_reach_its_server_and_the_other_clients() {
    let summary = run_pair(
        "client-tools",
        r##"
local Players = game:GetService("Players")
local function Character(UserId)
	local Player = Players:GetPlayerByUserId(UserId)
	while not (Player and Player.Character and Player.Character:FindFirstChild("RightHand")) do
		task.wait()
		Player = Players:GetPlayerByUserId(UserId)
	end
	return Player.Character
end
local function Where(Tool)
	return if Tool.Parent then Tool.Parent.ClassName else "nil"
end
return {
	Server = function(Context)
		local Shared = Instance.new("IntValue")
		Shared.Name = "Step"
		Shared.Parent = game:GetService("ReplicatedStorage")
		Character(1)
		Character(2)
		local Tool = Instance.new("Tool")
		Tool.Name = "Held"
		Tool.RequiresHandle = false
		Tool.Parent = Players:GetPlayerByUserId(1):FindFirstChildOfClass("Backpack")
		local Seen = {}
		Tool.Activated:Connect(function()
			table.insert(Seen, "activated")
		end)
		local C = Character(1)
		C.ChildAdded:Connect(function(X)
			table.insert(Seen, "in " .. X.Name)
		end)
		C.ChildRemoved:Connect(function(X)
			table.insert(Seen, "out " .. X.Name)
		end)
		task.wait(0.1)
		Shared.Value = 1
		task.wait(0.3)
		print("seen", table.concat(Seen, " "), "now in", Where(Tool))
		Shared.Value = 2
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		local Step = game:GetService("ReplicatedStorage"):WaitForChild("Step")
		while Step.Value < 1 do
			task.wait()
		end
		local C = Character(1)
		if Me == 1 then
			local Tool = Players.LocalPlayer:FindFirstChildOfClass("Backpack"):WaitForChild("Held")
			local Moves = {}
			C.ChildAdded:Connect(function(X)
				table.insert(Moves, "in " .. X.Name)
			end)
			C.ChildRemoved:Connect(function(X)
				table.insert(Moves, "out " .. X.Name)
			end)
			C:FindFirstChildOfClass("Humanoid"):EquipTool(Tool)
			Tool:Activate()
			game:GetService("RunService").Heartbeat:Wait()
			C:FindFirstChildOfClass("Humanoid"):UnequipTools()
			while Step.Value < 2 do
				task.wait()
			end
			print("own moves", table.concat(Moves, " "), "now in", Where(Tool))
			task.wait(0.05)
			print("@done")
		else
			local Seen = {}
			C.ChildAdded:Connect(function(X)
				table.insert(Seen, "in " .. X.Name)
			end)
			C.ChildRemoved:Connect(function(X)
				table.insert(Seen, "out " .. X.Name)
			end)
			while Step.Value < 2 do
				task.wait()
			end
			print("seen", table.concat(Seen, " "))
		end
	end,
}
"##,
        None,
        &["--seconds", "4", "--client-profile", r#"[{"identity":{"userId":1,"name":"A"}},{"identity":{"userId":2,"name":"B"}}]"#],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: seen in Held activated out Held now in Backpack"), "{lines:?}");
    assert!(has(&lines, "client[1] print: own moves in Held out Held now in Backpack"), "{lines:?}");
    assert!(has(&lines, "client[2] print: seen in Held out Held"), "{lines:?}");
}

/// A host that makes its own first client (r-interface's stories): the server started alone, the host's client linked, then the roster's
/// other clients started and linked after it (`start_others`: a client that cannot start is named by its place in the roster and
/// its user id); `begin_session` starts the server's part of the harness and joins the players, then each client's part, the
/// others' before the first's; the entries' calls stay with the host to its last frame, so an entry that fails after a yield (a
/// late assertion on another client) still fails the run, its error line on that client's side
#[test]
fn a_host_starts_its_own_session_and_keeps_its_entries_to_the_end() {
    use crate::{Emulator, Engine, Options, loopback, mount::ProjectSpec, scheduler};
    let dir = scratch("host-session");
    let harness = dir.join("Session.luau");
    std::fs::write(
        &harness,
        r##"
local Players = game:GetService("Players")
return {
	Server = function(Context)
		print("server", #Players:GetPlayers())
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer.UserId
		print("client", Me, #Players:GetPlayers())
		task.wait(0.1)
		if Me == 93 then
			error("late on 93")
		end
		print("still fine", Me)
	end,
}
"##,
    )
    .unwrap();
    let words: Vec<String> = ["--harness", "x.luau", "--mode", "play", "--run-context", "loopback", "--client-profile", r#"[{"identity":{"userId":41}},{"identity":{"userId":93}},{"identity":{"userId":7}}]"#]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let args = run::parse(&words, false).unwrap();
    let options: Options = crate::launch::prepare(&args.engine, Path::new(".")).unwrap().options;
    assert_eq!(options.roster.len(), 2, "the clients after the first");
    let first = |options: &Options| {
        let server = loopback::start_server(&Engine::new, options, &ProjectSpec::default(), &|_| {}).unwrap();
        let engine = Engine::new(loopback::side_options(options, loopback::Side::Client)).unwrap();
        loopback::ready_client(&engine);
        let client = Emulator::start(engine, &ProjectSpec::default()).unwrap();
        loopback::link(server, &client.lua, &client.engine, loopback::Spec::default()).unwrap();
        client
    };
    // (a client that cannot start: its place in the roster and its user id)
    let client = first(&options);
    let failing = |options: Options| if options.profile.identity.user_id() == 7.0 { Err("no engine for this one".to_string()) } else { Engine::new(options) };
    let error = loopback::start_others(&failing, &options, &client.engine, 1, &|_, _| {}).unwrap_err();
    assert_eq!(error, "roster entry 3 (user 7): no engine for this one");
    drop(client);
    let client = first(&options);
    loopback::start_others(&Engine::new, &options, &client.engine, 1, &|_, _| {}).unwrap();
    let others: Vec<f64> = client.engine.other_clients().iter().map(|(_, engine)| engine.options.profile.identity.user_id()).collect();
    assert_eq!(others, [93.0, 7.0], "the others in roster order");
    let calls = run::begin_session(&client.lua, &client.engine, Some(&harness), 1.0 / 60.0, 600).unwrap();
    assert!(client.engine.loopback().unwrap().bridge.joined.get(), "the players joined");
    for _ in 0..12 {
        scheduler::step(&client.lua, &client.engine, None).unwrap();
    }
    let failure = calls.finish().unwrap();
    assert_eq!(failure.as_deref().map(|message| message.contains("late on 93")), Some(true), "{failure:?}");
    let printed: Vec<String> = client
        .engine
        .state
        .borrow()
        .output
        .entries
        .iter()
        .map(|entry| format!("{}{} {}: {}", entry.side.unwrap_or("-"), entry.user_id.map_or(String::new(), |id| format!("[{id}]")), entry.kind, entry.message))
        .collect();
    let at = |wanted: &str| printed.iter().position(|line| line.starts_with(wanted)).unwrap_or_else(|| panic!("no {wanted}: {printed:?}"));
    // (the server's part first, before the join, then the others' in roster order, then the first's)
    assert!(at("server print: server 0") < at("client[93] print: client 93 3"), "{printed:?}");
    assert!(at("client[93] print: client 93 3") < at("client[7] print: client 7 3"), "{printed:?}");
    assert!(at("client[7] print: client 7 3") < at("client[41] print: client 41 3"), "{printed:?}");
    // (the late failure's line on its own client's side, written once the host checks its entries)
    assert!(at("client[41] print: still fine 41") < at("client[93] error: "), "{printed:?}");
    assert!(printed[at("client[93] error: ")].contains("late on 93"), "{printed:?}");
    assert!(!printed.iter().any(|line| line.starts_with("client[93] print: still fine")), "{printed:?}");
    drop(client);
    // (a join the server's harness never lets in fails the session)
    let holding = dir.join("Holding.luau");
    std::fs::write(&holding, "return { Server = function(Context) Context.HoldJoin() end }").unwrap();
    let client = first(&options);
    loopback::start_others(&Engine::new, &options, &client.engine, 1, &|_, _| {}).unwrap();
    let error = run::begin_session(&client.lua, &client.engine, Some(&holding), 1.0 / 60.0, 5).map(|_| ()).unwrap_err();
    assert!(error.contains("held the join") && error.contains("5 frames"), "{error}");
    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A client's Player:Move on its own character reaches the server's Humanoid, which walks it, and the motion replicates back.
/// The echo of the client's own command does not overwrite a newer one.
#[test]
fn a_clients_player_move_walks_its_character_on_the_server() {
    let summary = run_pair(
        "player-move-walk",
        r##"
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
return {
    Server = function()
        local floor = Instance.new("SpawnLocation")
        floor.Size, floor.CFrame, floor.Duration, floor.Anchored = Vector3.new(512, 1, 512), CFrame.new(0, -.5, 0), 0, true
        floor.Parent = workspace
        local player = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
        local character = player.Character or player.CharacterAdded:Wait()
        local h = character:WaitForChild("Humanoid")
        local root = character:WaitForChild("HumanoidRootPart")
        while h.MoveDirection.X ~= 1 do RunService.Heartbeat:Wait() end
        task.wait(.5)
        assert(math.abs(root.AssemblyLinearVelocity.X - h.WalkSpeed) < .5, "server did not walk the character: " .. tostring(root.AssemblyLinearVelocity))
        while h.MoveDirection.Z ~= -1 do RunService.Heartbeat:Wait() end
        print("verified server")
    end,
    Client = function()
        local player = Players.LocalPlayer
        local character = player.Character or player.CharacterAdded:Wait()
        local h = character:WaitForChild("Humanoid")
        local root = character:WaitForChild("HumanoidRootPart")
        task.wait(.5)
        local from = root.Position
        for _ = 1, 60 do
            player:Move(Vector3.xAxis)
            RunService.Heartbeat:Wait()
        end
        assert(root.Position.X - from.X > 5, "the client's copy did not move: " .. tostring(root.Position - from))
        h:Move(-Vector3.zAxis)
        for _ = 1, 10 do
            RunService.Heartbeat:Wait()
            assert(h.MoveDirection.Z == -1, "the client received its earlier move as a new command")
        end
        print("verified client")
    end,
}
"##,
        None,
        &["--physics", "on", "--seconds", "4", "--latency", "3"],
    );
    let lines = lines(&summary);
    for marker in ["server print: verified server", "client print: verified client"] {
        assert!(has(&lines, marker), "{lines:?}");
    }
}

/// A server's seating reaches the client whole: SeatPart and Occupant with their events, in the order a real client hears
/// them (Studio 0.747, tools/parity/probes/loopback/seat_replication.luau), Seated naming the seat; standing clears both. A
/// remote the server fires right after Sit finds them set.
#[test]
fn a_servers_seating_and_standing_reach_its_client() {
    let summary = run_pair(
        "seat-replication",
        r##"
local Players = game:GetService("Players")
local Storage = game:GetService("ReplicatedStorage")
local Names = { "SeatSit", "VehicleSit", "SeatTouch", "VehicleTouch" }
return {
    Server = function()
        local player = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
        local step = Instance.new("RemoteEvent")
        step.Name = "Step"
        step.Parent = Storage
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(400, 2, 40), Vector3.new(1000, -1, 0), workspace
        local seats = {}
        for i, name in Names do
            local seat = Instance.new(if string.sub(name, 1, 4) == "Seat" then "Seat" else "VehicleSeat")
            seat.Name, seat.Anchored, seat.Size = name, true, Vector3.new(2, 1, 2)
            seat.Position, seat.Parent = Vector3.new(900 + i * 40, .5, 0), workspace
            seats[name] = seat
        end
        local model = player.Character or player.CharacterAdded:Wait()
        local root, h = model:WaitForChild("HumanoidRootPart"), model:WaitForChild("Humanoid")
        local function stand(x, y)
            root.CFrame = CFrame.new(x, y or 3.5, 0)
            root.AssemblyLinearVelocity = Vector3.zero
        end
        stand(880)
        step.OnServerEvent:Wait()
        for i, name in Names do
            local seat = seats[name]
            if string.sub(name, -3) == "Sit" then
                stand(895 + i * 40)
                task.wait(.5)
                seat:Sit(h)
                step:FireClient(player, "sat", name)
            else
                stand(900 + i * 40, 4.5)
            end
            task.wait(2)
            assert(h.SeatPart == seat and seat.Occupant == h, name .. " did not seat on the server")
            if name == "VehicleTouch" then
                seat.Disabled = true
            else
                h.Jump = true
            end
            task.wait(.5)
            stand(880)
            task.wait(1)
            step:FireClient(player, "stood", name)
            task.wait(.5)
        end
    end,
    Client = function()
        local player = Players.LocalPlayer
        local model = player.Character or player.CharacterAdded:Wait()
        local h = model:WaitForChild("Humanoid")
        local step = Storage:WaitForChild("Step")
        local log = {}
        local function note(text) table.insert(log, text) end
        h.Changed:Connect(function(key)
            if key == "SeatPart" or key == "Sit" then note(key) end
        end)
        h:GetPropertyChangedSignal("SeatPart"):Connect(function()
            note("part=" .. (if h.SeatPart then h.SeatPart.Name else "nil"))
        end)
        h.Seated:Connect(function(on, seat) note(`Seated({on},{if seat then seat.Name else "nil"})`) end)
        for _, name in Names do
            local seat = workspace:WaitForChild(name)
            seat.Changed:Connect(function(key)
                if key == "Occupant" then note(key) end
            end)
            seat:GetPropertyChangedSignal("Occupant"):Connect(function() note(`occupied={seat.Occupant == h}`) end)
            seat.ChildAdded:Connect(function() note("+weld") end)
            seat.ChildRemoved:Connect(function() note("-weld") end)
        end
        step.OnClientEvent:Connect(function(what, name)
            local seat = workspace[name]
            if what == "sat" then
                print("remote", name, h.SeatPart == seat, seat.Occupant == h)
                return
            end
            print(name, table.concat(log, " "))
            print(name, "end", h.SeatPart, seat.Occupant, h.Sit)
            table.clear(log)
        end)
        step:FireServer()
    end,
}
"##,
        None, &["--physics", "on", "--seconds", "25"],
    );
    let lines = lines(&summary);
    for name in ["SeatSit", "VehicleSit", "SeatTouch", "VehicleTouch"] {
        let sat = format!("client print: {name} Sit Occupant occupied=true SeatPart part={name} +weld Seated(true,{name}) ");
        let events = lines.iter().find(|line| line.starts_with(&sat)).unwrap_or_else(|| panic!("{name}: {lines:#?}"));
        let stood = &events[sat.len()..];
        // (a Disabled seat's release comes in an order of its own: only what it names)
        if name == "VehicleTouch" {
            for wanted in ["part=nil", "occupied=false", "-weld", "Seated(false,nil)"] {
                assert!(stood.contains(wanted), "{name}: no {wanted} in {stood}");
            }
        } else {
            assert_eq!(stood, "SeatPart part=nil Sit -weld Occupant occupied=false Seated(false,nil)", "{name}");
        }
        assert!(has(&lines, &format!("client print: {name} end nil nil false")), "{name}: {lines:#?}");
    }
    for name in ["SeatSit", "VehicleSit"] {
        assert!(has(&lines, &format!("client print: remote {name} true true")), "{name}: {lines:#?}");
    }
}

/// The server senses support for a client-driven rider and creates the seat weld when it touches.
#[test]
fn the_server_senses_the_local_characters_floor_and_seats_it() {
    let summary = run_pair(
        "character-owner-seat",
        r##"
local Players = game:GetService("Players")
return {
    Server = function()
        local player = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
        Players.CharacterAutoLoads = false
        local floor = Instance.new("Part")
        floor.Anchored = true
        floor.Size = Vector3.new(128, 1, 128)
        floor.Position = Vector3.new(0, -.5, 0)
        floor.Material = Enum.Material.Concrete
        floor.Parent = workspace
        player:LoadCharacter()
        local model = player.Character
        local root = model.HumanoidRootPart
        local h = model.Humanoid
        task.wait(1.5)
        assert(root:GetNetworkOwner() == player and h.FloorMaterial == Enum.Material.Concrete, "server did not sense the owner's floor")
        local chair = Instance.new("Seat")
        chair.Anchored = true
        chair.Size = Vector3.new(8, 1, 8)
        chair.Position = Vector3.new(root.Position.X, -.5, root.Position.Z)
        chair.Parent = workspace
        floor:Destroy()
        task.wait(.5)
        assert(chair.Occupant == h and h.SeatPart == chair and chair:FindFirstChild("SeatWeld"), "owner reached seat without a server weld")
        h.Sit = false
        chair:Destroy()
        h.BreakJointsOnDeath = false
        local deaths = 0
        h.Died:Connect(function() deaths += 1 end)
        h.Health = 0
        task.wait(.5)
        assert(h:GetState() == Enum.HumanoidStateType.Dead and deaths == 1, "late movement changed the dead character's state")
        print("verified floor, seat and death")
    end,
    Client = function() end,
}
"##,
        None, &["--physics", "on", "--seconds", "6", "--latency", "3"],
    );
    let lines = lines(&summary);
    assert!(has(&lines, "server print: verified floor, seat and death"), "{lines:?}");
}

/// `--receive-buffer`: a client shows a body the server simulates some frames late, and the server one the client
/// simulates; without it each side shows the other's motion a frame or so after it was sent.
#[test]
fn a_receive_buffer_shows_the_other_sides_bodies_late() {
    let harness = r##"
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
-- (frames from `from` until `part` has moved in this side's view)
local function framesUntilMoved(part, from)
    local frames = 0
    while part.Position == from do
        RunService.Heartbeat:Wait()
        frames += 1
    end
    return frames
end
return {
    Server = function()
        local player = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
        workspace.Gravity = 0
        local go = Instance.new("RemoteEvent")
        go.Name = "Go"
        go.Parent = workspace
        local function part(name, x)
            local made = Instance.new("Part")
            made.Name = name
            made.Position = Vector3.new(x, 50, 0)
            made.Parent = workspace
            return made
        end
        local servers, clients = part("Servers", 0), part("Clients", 20)
        servers:SetNetworkOwner(nil)
        clients:SetNetworkOwner(player)
        task.wait(1)
        go:FireAllClients()
        servers.AssemblyLinearVelocity = Vector3.new(6, 0, 0)
        go.OnServerEvent:Wait()
        print("server saw the client's body move after " .. framesUntilMoved(clients, clients.Position))
    end,
    Client = function()
        local go = workspace:WaitForChild("Go")
        local servers, clients = workspace:WaitForChild("Servers"), workspace:WaitForChild("Clients")
        go.OnClientEvent:Wait()
        print("client saw the server's body move after " .. framesUntilMoved(servers, servers.Position))
        clients.AssemblyLinearVelocity = Vector3.new(6, 0, 0)
        go:FireServer()
    end,
}
"##;
    let seen = |extra: &[&str]| {
        let lines = lines(&run_pair("receive-buffer", harness, None, &[&["--physics", "on", "--seconds", "3"], extra].concat()));
        let after = |prefix: &str| {
            let line = lines.iter().find(|line| line.contains(prefix)).unwrap_or_else(|| panic!("{prefix}: {lines:?}"));
            line.rsplit(' ').next().unwrap().parse::<u32>().unwrap()
        };
        (after("client saw the server's body move after"), after("server saw the client's body move after"))
    };
    // (the event comes a frame after the server's step; the client then shows that step 9 frames after it arrived, and
    // the server shows the client's 13 frames after it arrived, a frame after the client sent it)
    assert_eq!(seen(&[]), (2, 2));
    assert_eq!(seen(&["--receive-buffer"]), (11, 15));
}

/// Automatic ownership by distance: a new part near a player's character goes to the player some frames after it is made, one
/// far away stays the server's, and a server write of the near part's velocity takes it back for a while.
#[test]
fn a_part_near_a_character_goes_to_its_player() {
    let lines = lines(&run_pair(
        "auto-owner-distance",
        r##"
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
-- (PreSimulation steps until `check` holds: the phase the physics scenes note in)
local function frames(check)
    local count = 0
    while not check() do
        RunService.PreSimulation:Wait()
        count += 1
    end
    return count
end
return {
    Server = function()
        local player = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
        Players.CharacterAutoLoads = false
        local floor = Instance.new("Part")
        floor.Anchored = true
        floor.Size = Vector3.new(256, 1, 256)
        floor.Position = Vector3.new(0, -.5, 0)
        floor.Parent = workspace
        player:LoadCharacter()
        local root = player.Character.HumanoidRootPart
        -- (the character spawns high above the floor: the parts go next to it once it stands)
        repeat RunService.Heartbeat:Wait() until root.Position.Y < 4
        task.wait(.2)
        RunService.PreSimulation:Wait()
        local function part(name, x)
            local made = Instance.new("Part")
            made.Name = name
            made.Size = Vector3.new(2, 1, 2)
            made.Position = Vector3.new(root.Position.X + x, .5, root.Position.Z)
            made.Parent = workspace
            return made
        end
        local near, far = part("Near", 8), part("Far", 60)
        local given = frames(function() return near:GetNetworkOwner() == player end)
        print("near went to the player after " .. given .. ", far stays the server's: " .. tostring(far:GetNetworkOwner() == nil))
        near.AssemblyLinearVelocity = Vector3.new(0, 5, 0)
        local taken = near:GetNetworkOwner() == nil
        local back = frames(function() return near:GetNetworkOwner() == player end)
        print("a velocity write took it back: " .. tostring(taken) .. ", the player's again after " .. back)
    end,
    Client = function() end,
}
"##,
        None, &["--physics", "on", "--seconds", "8"],
    ));
    assert!(has(&lines, "server print: near went to the player after 8, far stays the server's: true"), "{lines:?}");
    assert!(has(&lines, "server print: a velocity write took it back: true, the player's again after 181"), "{lines:?}");
}

/// A local character can send motion upstream. The other client's write to the same copy must stay local.
#[test]
fn the_characters_owner_drives_its_server_and_observer_copies() {
    let summary = run_pair(
        "character-owner",
        r##"
local Players = game:GetService("Players")
local function moving(Root)
    return Root.Position.X > 1 and math.abs(Root.AssemblyLinearVelocity.X - 8) < .01
end
return {
    Server = function()
        workspace.Gravity = 0
        Players.CharacterAutoLoads = false
        local Owner = Players:GetPlayerByUserId(41) or Players.PlayerAdded:Wait()
        local Model = Instance.new("Model")
        Model.Name = "OwnedTest"
        local Root = Instance.new("Part")
        Root.Name = "HumanoidRootPart"
        Root.CanCollide = false
        Root.Position = Vector3.new(0, 100, 0)
        Root.Parent = Model
        Model.PrimaryPart = Root
        local Carrier = Instance.new("Part")
        Carrier.Name = "Carrier"
        Carrier.Size = Root.Size
        Carrier.CFrame = Root.CFrame
        Carrier.CanCollide = false
        Carrier.RootPriority = 127
        Carrier.Parent = Model
        local Weld = Instance.new("WeldConstraint")
        Weld.Part0 = Carrier
        Weld.Part1 = Root
        Weld.Parent = Model
        local H = Instance.new("Humanoid")
        H.RequiresNeck = false
        H.EvaluateStateMachine = false
        H.Parent = Model
        Model.Parent = workspace
        Owner.Character = Model
        task.wait(.25)
        assert(Root.AssemblyRootPart == Carrier and Root:GetNetworkOwnershipAuto() and Root:GetNetworkOwner() == Owner)
        task.wait(1)
        assert(moving(Root), "server did not receive the owner's motion")
        assert(H.MoveDirection.Z == -1, "server did not receive the owner's last move")
        Carrier.CFrame += Vector3.new(0, 0, 24)
        task.wait(.5)
        assert(math.abs(Root.Position.Z - 24) < .01, "a queued owner pose undid the server teleport")
        Root:SetNetworkOwner(nil)
        Root.AssemblyLinearVelocity = Vector3.zero
        local X = Root.Position.X
        task.wait(.5)
        assert(math.abs(Root.Position.X - X) < .01 and Root.AssemblyLinearVelocity.X == 0, "former owner overwrote the handoff")
        print("verified server")
    end,
    Client = function()
        local Root = workspace:WaitForChild("OwnedTest"):WaitForChild("HumanoidRootPart")
        task.wait(.35)
        local Mine = Players.LocalPlayer.UserId == 41
        Root.AssemblyLinearVelocity = Vector3.new(if Mine then 8 else -60, 0, 0)
        if Mine then
            local H = Root.Parent.Humanoid
            H:Move(Vector3.xAxis)
            game:GetService("RunService").Heartbeat:Wait()
            H:Move(-Vector3.zAxis)
            for _ = 1, 10 do
                game:GetService("RunService").Heartbeat:Wait()
                assert(H.MoveDirection.Z == -1, "the owner received its earlier move as a new command")
            end
        end
        task.wait(if Mine then .5 else .7)
        assert(moving(Root), "observer or owner disagrees with the moving root")
        task.wait(.55)
        assert(math.abs(Root.Position.Z - 24) < .01, "server teleport was lost in pose replication")
        task.wait(.45)
        Root.AssemblyLinearVelocity = Vector3.new(-40, 0, 0)
        task.wait(.4)
        assert(math.abs(Root.AssemblyLinearVelocity.X) < .01, "server ownership did not restore the replica velocity")
        print("verified client")
    end,
}
"##,
        None,
        &["--physics", "on", "--seconds", "4", "--latency", "4", "--client-profile", r#"[{"identity":{"userId":41}},{"identity":{"userId":93}}]"#],
    );
    let lines = lines(&summary);
    for marker in ["server print: verified server", "client[41] print: verified client", "client[93] print: verified client"] {
        assert!(has(&lines, marker), "{lines:?}");
    }
}

/// Workspace:GetNumAwakeParts counts what each side simulates (Studio 0.749, tools/physics/scenarios/loopback-ownership): the
/// server its own assemblies, a client those it owns and its local parts, never another owner's. An assembly handed to another
/// owner still counts on the frame of the handover, on the server and on the client it reaches, and drops at the next; one taken
/// over counts at once.
#[test]
fn each_side_counts_the_awake_parts_it_simulates() {
    let summary = run_pair(
        "awake-owners",
        r##"
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
-- `count` 1-stud cubes welded in a row at lane z, drifting at 3 stud/s (awake), owned by `owner`
local function group(count, z, owner)
    local root
    for i = 1, count do
        local Part = Instance.new("Part")
        Part.Size, Part.Position, Part.Parent = Vector3.one, Vector3.new(i * 1.5, 20, z), workspace
        if root then
            local Weld = Instance.new("WeldConstraint")
            Weld.Part0, Weld.Part1, Weld.Parent = root, Part, root
        else
            root = Part
        end
    end
    root.AssemblyLinearVelocity = Vector3.new(3, 0, 0)
    root:SetNetworkOwner(owner)
    return root
end
local function step(n)
    while workspace:GetAttribute("Step") ~= n do RunService.Heartbeat:Wait() end
end
return {
    Server = function()
        workspace.Gravity = 0
        Players.CharacterAutoLoads = false
        while not (Players:GetPlayerByUserId(41) and Players:GetPlayerByUserId(93)) do RunService.Heartbeat:Wait() end
        local First, Second = Players:GetPlayerByUserId(41), Players:GetPlayerByUserId(93)
        local Mine = group(1, 0, nil)
        group(2, 20, First)
        group(4, 40, Second)
        task.wait(.25)
        assert(workspace:GetNumAwakeParts() == 1, "the server counts only its own assembly")
        workspace:SetAttribute("Step", 1)
        task.wait(.25)
        -- (the changes come before a frame's physics, like the handler of a client's request)
        RunService.PreSimulation:Wait()
        Mine:SetNetworkOwner(First)
        workspace:SetAttribute("Step", 2)
        RunService.Heartbeat:Wait()
        assert(workspace:GetNumAwakeParts() == 1, "the server still steps a handed-over assembly on the frame of the handover")
        RunService.Heartbeat:Wait()
        assert(workspace:GetNumAwakeParts() == 0, "a handed-over assembly leaves the server at the end of that frame")
        task.wait(.25)
        RunService.PreSimulation:Wait()
        Mine:SetNetworkOwner(nil)
        workspace:SetAttribute("Step", 3)
        RunService.Heartbeat:Wait()
        assert(workspace:GetNumAwakeParts() == 1, "an assembly taken back counts at once")
        print("verified server")
    end,
    Client = function()
        local First = Players.LocalPlayer.UserId == 41
        local Local = Instance.new("Part")
        Local.Position, Local.Parent = Vector3.new(0, 20, 60), workspace
        Local.AssemblyLinearVelocity = Vector3.new(3, 0, 0)
        step(1)
        assert(workspace:GetNumAwakeParts() == (if First then 3 else 5), `{workspace:GetNumAwakeParts()}: owned and local parts only`)
        step(2)
        assert(workspace:GetNumAwakeParts() == (if First then 4 else 5), "a handover counts on the frame it arrives")
        step(3)
        assert(workspace:GetNumAwakeParts() == (if First then 4 else 5), "the client still steps a taken-back assembly on the frame the change arrives")
        RunService.Heartbeat:Wait()
        assert(workspace:GetNumAwakeParts() == (if First then 3 else 5), "a taken-back assembly leaves the client at the end of that frame")
        print("verified client")
    end,
}
"##,
        None,
        &["--physics", "on", "--seconds", "2", "--client-profile", r#"[{"identity":{"userId":41}},{"identity":{"userId":93}}]"#],
    );
    let lines = lines(&summary);
    for marker in ["server print: verified server", "client[41] print: verified client", "client[93] print: verified client"] {
        assert!(has(&lines, marker), "{lines:?}");
    }
}
