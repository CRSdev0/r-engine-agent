//! Roblox's default player scripts in a loopback run (player_scripts.rs), from a stand-in Studio install each test writes:
//! the install's layout (the project files, the script files, a character's Animate) holding scripts of these tests' own,
//! never Roblox's.

use std::path::{Path, PathBuf};

use crate::{launch::Host, loopback_tests::lines, player_scripts, record::run};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-player-scripts-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A stand-in install in Studio's layout: the three project files (JSONC, as Studio's are), a PlayerModule whose CameraModule
/// holds children the server lists in its own order (ClassicCamera before BaseCamera, an unknown Extra last), a Folder of
/// utilities, the loader requiring the module, the sounds script with its module, and an R15 Animate
fn install(name: &str) -> PathBuf {
    let root = scratch(name);
    let scripts = "ExtraContent/scripts/PlayerScripts";
    write(&root, "RobloxStudioBeta.exe", "");
    write(
        &root,
        &format!("{scripts}/OldPlayerScripts.rbxp"),
        r#"{
	// the PlayerModule's tree
	"instanceHierarchy": { "tree": { "$className": "DataModel", "StarterPlayer": { "StarterPlayerScripts": { "$className": "StarterPlayerScripts",
		"PlayerModule": { "$className": "ModuleScript", "$path": "StarterPlayerScripts/PlayerModule.module.lua",
			"CameraModule": { "$className": "ModuleScript", "$path": [ "StarterPlayerScripts/PlayerModule.module/CameraModule.lua", "StarterPlayerScripts/PlayerModule.module/CameraModule" ], },
			"ControlModule": { "$className": "ModuleScript", "$path": "StarterPlayerScripts/PlayerModule.module/ControlModule.lua" },
			"CommonUtils": { "$className": "Folder", "$path": "StarterPlayerScripts/PlayerModule.module/CommonUtils" },
		} } } } }
}"#,
    );
    write(
        &root,
        &format!("{scripts}/PlayerScriptsLoader.rbxp"),
        r#"{ "instanceHierarchy": { "tree": { "$className": "DataModel", "StarterPlayer": { "StarterPlayerScripts": {
	"PlayerScriptsLoader": { "$className": "LocalScript", "$path": "StarterPlayerScripts/PlayerScriptsLoader.lua", },
}, } } } }"#,
    );
    write(
        &root,
        &format!("{scripts}/PlayerScriptsCommon.rbxp"),
        r#"{ "instanceHierarchy": { "tree": { "$className": "DataModel", "StarterPlayer": { "StarterPlayerScripts": {
	"RbxCharacterSounds": { "$className": "LocalScript", "$path": "StarterPlayerScriptsCommon/RbxCharacterSounds.lua",
		"AtomicBinding": { "$path": "StarterPlayerScriptsCommon/RbxCharacterSounds/AtomicBinding.lua", }, },
} } } } }"#,
    );
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module.lua"), "print('module', script.Parent.Name)\nreturn { cameras = require(script:WaitForChild('CameraModule')), controls = require(script.ControlModule) }\n");
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module/CameraModule.lua"), "return { name = 'camera', zoom = require(script.ZoomController) }\n");
    for (file, text) in [("BaseCamera.lua", "return 1"), ("ClassicCamera.lua", "return 2"), ("Extra.lua", "return 3"), ("ZoomController.lua", "return 'zoom'")] {
        write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module/CameraModule/{file}"), text);
    }
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module/ControlModule.lua"), "return { name = 'controls' }\n");
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module/CommonUtils/FlagUtil.lua"), "return {}\n");
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerModule.module/CommonUtils/CharacterUtil.lua"), "return {}\n");
    write(&root, &format!("{scripts}/StarterPlayerScripts/PlayerScriptsLoader.lua"), "local Module = require(script.Parent:WaitForChild('PlayerModule'))\nprint('loader', Module.cameras.name, Module.controls.name, Module.cameras.zoom)\n");
    write(&root, &format!("{scripts}/StarterPlayerScriptsCommon/RbxCharacterSounds.lua"), "print('sounds', require(script.AtomicBinding))\n");
    write(&root, &format!("{scripts}/StarterPlayerScriptsCommon/RbxCharacterSounds/AtomicBinding.lua"), "return 'binding'\n");
    write(&root, "content/avatar/scripts/humanoidAnimateR15.lua", "print('animate', script.Parent.Name, script:FindFirstChild('idle') ~= nil)\n");
    root
}

/// A place whose server lists StarterPlayerScripts at its start, after its deferred work, as children come and at its first
/// resumption (with the module's tree), and whose own LocalScript lists the client's PlayerScripts
fn place(name: &str, extra: &[(&str, &str)]) -> PathBuf {
    let root = scratch(name);
    write(
        &root,
        "ServerScriptService/Probe.server.luau",
        r#"local SPS = game:GetService("StarterPlayer"):WaitForChild("StarterPlayerScripts")
local function List() local t = {} for _, x in SPS:GetChildren() do table.insert(t, x.Name) end return table.concat(t, ",") end
print("start", List())
task.defer(function() print("defer", List()) end)
SPS.ChildAdded:Connect(function(x) print("added", x.Name, x.ClassName) end)
task.wait()
print("wait1", List())
local Module = SPS:FindFirstChild("PlayerModule")
if Module then
	local t = {}
	for _, x in Module:GetDescendants() do table.insert(t, x.Name .. ":" .. x.ClassName) end
	print("tree", table.concat(t, ","))
end"#,
    );
    write(
        &root,
        "StarterPlayer/StarterPlayerScripts/AProbe.client.luau",
        "local t = {} for _, x in script.Parent:GetChildren() do table.insert(t, x.Name) end print('ps', table.concat(t, ','))",
    );
    write(
        &root,
        "StarterPlayer/StarterCharacterScripts/Sounds.client.luau",
        "task.wait(0.2) local n = 0 for _, x in script.Parent:WaitForChild('HumanoidRootPart'):GetChildren() do if x:IsA('Sound') then n += 1 end end print('character sounds', n)",
    );
    for (path, text) in extra {
        write(&root, path, text);
    }
    root
}

/// `r-engine run --run-context loopback` of the place `roots` with no harness (the place's own scripts) and `extra` arguments,
/// finding `install`, for 3 seconds (the character comes 2.1 s in, offline: server.luau R.AppearanceWait): its output lines
fn boot(roots: &Path, install: Option<&Path>, extra: &[&str]) -> Vec<String> {
    let mut words: Vec<String> = ["--roots", &roots.to_string_lossy(), "--seconds", "3", "--run-context", "loopback"].iter().map(|s| s.to_string()).collect();
    words.extend(extra.iter().map(|s| s.to_string()));
    let args = run::parse(&words, false).unwrap();
    let summary = player_scripts::tests::with_install(install.map(Path::to_path_buf), || run::run_only(&args, &Host::default()).unwrap());
    assert_eq!(summary["status"], "ok", "{:?}", lines(&summary));
    lines(&summary)
}

fn at(lines: &[String], wanted: &str) -> usize {
    lines.iter().position(|line| line == wanted).unwrap_or_else(|| panic!("{wanted}: {lines:?}"))
}

/// A loopback run booting the place's own scripts gets the defaults as a 0.747 session does: its server appends them to
/// StarterPlayerScripts after its scripts' first resumption and their deferred work, before the first frame's resumptions,
/// PlayerModule then PlayerScriptsLoader then RbxCharacterSounds (each ChildAdded), the module's children in the server's
/// order; the client copies them into PlayerScripts after the place's own and starts them after it (the loader requiring
/// the module); the character's Animate runs the install's Animate, with its values
#[test]
fn a_session_gets_the_default_player_scripts() {
    let install = install("install");
    let roots = place("place", &[]);
    let lines = boot(&roots, Some(&install), &[]);
    let order = [
        "server print: start AProbe",
        "server print: defer AProbe",
        "server print: added PlayerModule ModuleScript",
        "server print: added PlayerScriptsLoader LocalScript",
        "server print: added RbxCharacterSounds LocalScript",
        "server print: wait1 AProbe,PlayerModule,PlayerScriptsLoader,RbxCharacterSounds",
    ];
    for pair in order.windows(2) {
        assert!(at(&lines, pair[0]) < at(&lines, pair[1]), "{pair:?}: {lines:?}");
    }
    assert!(lines.contains(&"server print: tree CameraModule:ModuleScript,ClassicCamera:ModuleScript,BaseCamera:ModuleScript,ZoomController:ModuleScript,Extra:ModuleScript,CommonUtils:Folder,CharacterUtil:ModuleScript,FlagUtil:ModuleScript,ControlModule:ModuleScript".to_string()), "{lines:?}");
    let client = ["client print: ps AProbe,PlayerModule,PlayerScriptsLoader,RbxCharacterSounds", "client print: module PlayerScripts", "client print: loader camera controls zoom"];
    for pair in client.windows(2) {
        assert!(at(&lines, pair[0]) < at(&lines, pair[1]), "{pair:?}: {lines:?}");
    }
    assert_eq!(lines.iter().filter(|line| *line == "client print: animate Player true").count(), 1, "{lines:?}");
    // (RbxCharacterSounds comes without its code: r-engine's own character sounds stand in for it, nine Sounds)
    assert!(!lines.iter().any(|line| line.starts_with("client print: sounds")) && has(&lines, "client print: character sounds 9"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("server print: animate") || line.starts_with("server print: loader")), "{lines:?}");
    let _ = std::fs::remove_dir_all(&install);
    let _ = std::fs::remove_dir_all(&roots);
}

/// `summary.boot.playerScripts` says the defaults were loaded from the install and which names the server inserted
#[test]
fn boot_summary_reports_loaded_defaults_and_inserted_names() {
    let install = install("install-boot-status");
    let roots = place("place-boot-status", &[]);
    let words: Vec<String> = ["--roots", &roots.to_string_lossy(), "--seconds", "0.2", "--run-context", "loopback"]
        .iter()
        .map(|word| word.to_string())
        .collect();
    let args = run::parse(&words, false).unwrap();
    let summary = player_scripts::tests::with_install(Some(install.clone()), || run::run_only(&args, &Host::default()).unwrap());
    assert_eq!(summary["status"], "ok", "{summary}");
    let player_scripts = &summary["boot"]["playerScripts"];
    assert_eq!(player_scripts["wanted"], true, "{player_scripts}");
    assert_eq!(player_scripts["status"], "loaded", "{player_scripts}");
    assert_eq!(player_scripts["inserted"], serde_json::json!(["PlayerModule", "PlayerScriptsLoader", "RbxCharacterSounds"]), "{player_scripts}");
    let _ = std::fs::remove_dir_all(&install);
    let _ = std::fs::remove_dir_all(&roots);
}

/// A place's own child of a default's name, of any class, keeps that default out (measured: a ModuleScript PlayerModule, a
/// Folder PlayerScriptsLoader); its own Animate keeps the character's default code out
#[test]
fn a_place_of_its_own_keeps_a_default_out() {
    let install = install("install-own");
    let roots = place(
        "place-own",
        &[
            ("StarterPlayer/StarterPlayerScripts/PlayerModule.luau", "print('own module') return {}"),
            ("StarterPlayer/StarterPlayerScripts/PlayerScriptsLoader/Keep.txt", "kept"),
            ("StarterPlayer/StarterCharacterScripts/Animate.client.luau", "print('own animate')"),
        ],
    );
    let lines = boot(&roots, Some(&install), &[]);
    assert!(has(&lines, "server print: added RbxCharacterSounds LocalScript"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("server print: added Player")), "{lines:?}");
    assert!(has(&lines, "server print: wait1 AProbe,PlayerModule,PlayerScriptsLoader,RbxCharacterSounds"), "{lines:?}");
    assert!(has(&lines, "client print: character sounds 9") && has(&lines, "client print: own animate"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("client print: loader") || line.starts_with("client print: animate") || line == "client print: own module"), "{lines:?}");
    let _ = std::fs::remove_dir_all(&install);
    let _ = std::fs::remove_dir_all(&roots);
}

fn has(lines: &[String], wanted: &str) -> bool {
    lines.iter().any(|line| line == wanted)
}

/// With no install a session runs as before and says once that the defaults are missing; a profile's `playerScripts` false
/// keeps them out of a session that would get them
#[test]
fn no_install_or_a_profile_that_says_no_leaves_them_out() {
    let roots = place("place-none", &[]);
    let lines = boot(&roots, None, &[]);
    assert_eq!(lines.iter().filter(|line| line.contains(player_scripts::MISSING)).count(), 1, "{lines:?}");
    assert!(has(&lines, "server print: wait1 AProbe") && has(&lines, "client print: ps AProbe") && has(&lines, "client print: character sounds 9"), "{lines:?}");
    let install = install("install-no");
    let lines = boot(&roots, Some(&install), &["--client-profile", r#"{"playerScripts": false}"#]);
    assert!(has(&lines, "server print: wait1 AProbe") && !lines.iter().any(|line| line.contains(player_scripts::MISSING) || line.contains("loader")), "{lines:?}");
    let _ = std::fs::remove_dir_all(&install);
    let _ = std::fs::remove_dir_all(&roots);
}

/// A harness's loopback run gets the defaults only when its profile says `playerScripts`: its server puts them in after the
/// harness's first resumption, and its client starts its copies in PlayerScripts before the harness's Client runs; with no
/// field nothing changes
#[test]
fn a_harness_run_gets_them_when_its_profile_asks() {
    let install = install("install-harness");
    let harness = r#"return {
	Server = function(Context)
		local t = {}
		for _, x in game:GetService("StarterPlayer").StarterPlayerScripts:GetChildren() do table.insert(t, x.Name) end
		print("server first", table.concat(t, ","))
	end,
	Client = function(Context)
		local t = {}
		for _, x in game:GetService("Players").LocalPlayer:WaitForChild("PlayerScripts"):GetChildren() do table.insert(t, x.Name) end
		print("client ps", table.concat(t, ","))
	end,
}"#;
    let run = |extra: &[&str]| player_scripts::tests::with_install(Some(install.clone()), || lines(&crate::loopback_tests::run_pair("player-scripts", harness, None, extra)));
    let lines = run(&["--client-profile", r#"{"playerScripts": true}"#]);
    assert!(has(&lines, "server print: server first "), "{lines:?}");
    assert!(at(&lines, "client print: loader camera controls zoom") < at(&lines, "client print: client ps PlayerModule,PlayerScriptsLoader,RbxCharacterSounds"), "{lines:?}");
    let lines = run(&[]);
    assert!(has(&lines, "client print: client ps ") && !lines.iter().any(|line| line.contains("loader") || line.contains(player_scripts::MISSING)), "{lines:?}");
    let _ = std::fs::remove_dir_all(&install);
}

/// `playerScripts` is a boolean of the profile's root, and a run other than a loopback one refuses it (no server gives a
/// client run the scripts)
#[test]
fn the_profile_field_is_a_boolean_of_loopback_runs() {
    let profile = crate::client_profile::ClientProfile::parse(r#"{"playerScripts": true}"#).unwrap();
    assert_eq!(profile.player_scripts, Some(true));
    assert_eq!(profile.to_json(), serde_json::json!({ "playerScripts": true }));
    assert_eq!(crate::client_profile::ClientProfile::parse(r#"{"playerScripts": 1}"#).unwrap_err(), "playerScripts: expected true or false, got 1");
    let dir = scratch("refused");
    let harness = dir.join("Probe.luau");
    std::fs::write(&harness, "return function() end").unwrap();
    let words: Vec<String> = ["--harness", &harness.to_string_lossy(), "--roots", &dir.to_string_lossy(), "--seconds", "0.1", "--client-profile", r#"{"playerScripts": true}"#].iter().map(|s| s.to_string()).collect();
    let error = run::parse(&words, false).and_then(|args| run::run_only(&args, &Host::default()).map(|_| ())).unwrap_err();
    assert!(error.contains("playerScripts") && error.contains("--run-context loopback"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The install is the parent of R_INTERFACE_ROBLOX_CONTENT's content folder when it holds the player scripts, else the newest
/// Windows install that does; never one without them
#[test]
fn the_install_is_found_as_r_interface_finds_studio() {
    let base = scratch("find");
    let old = base.join("Roblox/Versions/version-a");
    let new = base.join("Roblox/Versions/version-b");
    for root in [&old, &new] {
        write(root, "RobloxStudioBeta.exe", "");
        std::fs::create_dir_all(root.join("ExtraContent/scripts/PlayerScripts")).unwrap();
    }
    let bare = base.join("Roblox/Versions/version-c");
    write(&bare, "RobloxStudioBeta.exe", "");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let _ = std::fs::write(new.join("touch"), "");
    let set = |content: Option<PathBuf>| {
        let base = base.clone();
        move |name: &str| match name {
            "R_INTERFACE_ROBLOX_CONTENT" => content.clone().map(PathBuf::into_os_string),
            "LOCALAPPDATA" => Some(base.clone().into_os_string()),
            _ => None,
        }
    };
    assert_eq!(player_scripts::install_with(&set(Some(old.join("content"))), "windows"), Some(old.clone()));
    let found = player_scripts::install_with(&set(None), "windows").unwrap();
    assert!(found == new || found == old, "{found:?}");
    assert_ne!(found, bare);
    assert_eq!(player_scripts::install_with(&set(Some(bare.join("content"))), "linux"), None);
    let _ = std::fs::remove_dir_all(&base);
}

/// A host's own client (r-interface's stories: `record::run::begin_server`) gets them only when its profile asks: the server puts them in,
/// and the client starts its copies once the player has joined, before the host's story runs
#[test]
fn a_hosts_client_gets_them_when_its_profile_asks() {
    use crate::{Emulator, Engine, Options, RunContext, loopback, mount::ProjectSpec};
    let install = install("install-host");
    let dir = scratch("host");
    let harness = dir.join("Host.luau");
    std::fs::write(&harness, "return { Server = function(Context) print('server up') end }").unwrap();
    let printed = |asks: Option<bool>| {
        let mut options = Options { mode: "play".into(), run_context: RunContext::Loopback, ..Options::default() };
        options.profile.player_scripts = asks;
        player_scripts::tests::with_install(Some(install.clone()), || {
            let server = loopback::start_server(&Engine::new, &options, &ProjectSpec::default(), &|_| {}).unwrap();
            let engine = Engine::new(loopback::side_options(&options, loopback::Side::Client)).unwrap();
            loopback::ready_client(&engine);
            let client = Emulator::start(engine, &ProjectSpec::default()).unwrap();
            loopback::link(server, &client.lua, &client.engine, loopback::Spec::default()).unwrap();
            run::begin_server(&client.lua, &client.engine, Some(&harness), 1.0 / 60.0, 600).unwrap();
            let lines: Vec<String> = client.engine.state.borrow().output.entries.iter().map(|entry| entry.message.clone()).collect();
            lines
        })
    };
    let lines = printed(Some(true));
    assert!(lines.iter().any(|line| line == "loader camera controls zoom"), "{lines:?}");
    let lines = printed(None);
    assert!(lines.iter().any(|line| line == "server up") && !lines.iter().any(|line| line.contains("loader") || line.contains(player_scripts::MISSING)), "{lines:?}");
    let _ = std::fs::remove_dir_all(&install);
    let _ = std::fs::remove_dir_all(&dir);
}
