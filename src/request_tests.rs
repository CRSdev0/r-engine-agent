//! What a harness answers for Roblox's services on a server (Context.OnRequest, lua/server.luau): the requests it sees of the data
//! stores, the memory stores, MessagingService and TeleportService, how long they take and how they fail; the stores' data it
//! changes as the run goes on (Context.SetClientProfile); and the engine events it fires with an enum item (Context.FireEvent).
//! What a failed teleport does beside its error is tools/parity's (teleport_requests, loopback/teleport_failed).

use crate::{
    launch::Host,
    record::run::{self, RecordArgs},
};

/// `r-engine run` of `harness` with `extra` arguments, play mode: its summary
#[inline(never)]
fn run_harness(name: &str, harness: &str, extra: &[&str]) -> serde_json::Value {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-requests-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let file = dir.join(format!("{name}.luau"));
    std::fs::write(&file, harness).unwrap();
    let mut words: Vec<String> = ["--harness", &file.to_string_lossy(), "--mount", &format!("ReplicatedStorage/Empty={}", dir.join("empty").display()), "--seconds", "60", "--mode", "play"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    words.extend(extra.iter().map(|s| s.to_string()));
    let result = run::parse(&words, false).and_then(|args: RecordArgs| run::run_only(&args, &Host::default()));
    let _ = std::fs::remove_dir_all(&dir);
    result.unwrap_or_else(|error| panic!("{error}"))
}

/// The output lines of a summary as `kind message`, but the `@done` that ends a run
#[inline(never)]
fn lines(summary: &serde_json::Value) -> Vec<String> {
    let line = |line: &serde_json::Value| format!("{} {}", line["kind"].as_str().unwrap_or("?"), line["message"].as_str().unwrap_or(""));
    summary["output"].as_array().unwrap().iter().map(line).filter(|line| line != "print @done").collect()
}

const SERVER: [&str; 2] = ["--run-context", "server"];

/// Each request reaches the handler with the store's, map's, queue's or topic's name, its scope and key
#[test]
fn a_harness_sees_each_request() {
    let summary = run_harness("sees", include_str!("request_tests/sees.luau"), &SERVER);
    assert_eq!(
        lines(&summary),
        [
            "print DataStoreService SetAsync Saves global k",
            "print DataStoreService GetAsync Saves slot k",
            "print DataStoreService UpdateAsync Saves global k",
            "print DataStoreService IncrementAsync Count global n",
            "print DataStoreService RemoveAsync Saves global k",
            "print DataStoreService ListVersionsAsync Saves global k",
            "print DataStoreService ListKeysAsync Saves global -",
            "print DataStoreService AdvanceToNextPageAsync Saves global -",
            "print DataStoreService GetSortedAsync Wins global -",
            "print DataStoreService ListDataStoresAsync - - -",
            "print MemoryStoreService SetAsync Lobby - open",
            "print MemoryStoreService GetRangeAsync Ranks - -",
            "print MemoryStoreService UpdateAsync Ranks - a",
            "print MemoryStoreService AddAsync Jobs - -",
            "print MemoryStoreService ReadAsync Jobs - -",
            "print MessagingService SubscribeAsync Topic - -",
            "print MessagingService PublishAsync Topic - -",
            "print TeleportService ReserveServer - - - 5 -",
            "print TeleportService TeleportAsync - - - 7 Ann,Ben true",
            "print seen 19 then none 19",
        ]
    );
}

/// A handler that yields takes that long, a string it returns is the error, raised without a position after the request's frame;
/// its own errors and what is no string are the harness's and fail nothing; without one a request takes its frame
#[test]
fn a_harness_delays_and_fails_requests() {
    let summary = run_harness("fails", include_str!("request_tests/fails.luau"), &SERVER);
    let lines = lines(&summary);
    let prints: Vec<&str> = lines.iter().filter_map(|line| line.strip_prefix("print ")).collect();
    assert_eq!(
        prints,
        [
            "plain 1 frames",
            "late true 5 after 0.5 s and a frame",
            "failed false 502: API Services rejected request with error. HTTP 500 1 frames",
            "kept 5",
            "memory false Code: InternalError, Error: down",
            "topic false no",
            "reserve false HTTP 403 (Forbidden)",
            "order late last, first",
            "handler raised true 5",
            "handler answered a number true 5",
            "cancelled false",
            "late item true",
            "then nil",
            "under way false All players in teleport request are already in progress or throttled.",
            "cancelled teleport true nil",
            "bad handler false Context.OnRequest: a function (or nil, for none) expected",
        ],
        "{lines:?}"
    );
    let errors: Vec<&String> = lines.iter().filter(|line| line.starts_with("error ")).collect();
    assert_eq!(errors.len(), 2, "{lines:?}");
    assert!(errors[0].contains("the harness's own") && errors[1].contains("the error the request fails with (a string), not number"), "{errors:?}");
}

/// A teleport the harness lets through: the result by where the options send the players (Roblox's documentation), the players
/// staying until the harness lets them go; a server run without a handler reports the calls not emulated
#[test]
fn a_harness_lets_teleports_through() {
    let summary = run_harness("teleports", include_str!("request_tests/teleports.luau"), &SERVER);
    assert_eq!(
        lines(&summary),
        [
            "missing TeleportService.TeleportAsync is not emulated",
            "missing TeleportService.ReserveServer is not emulated",
            "print unanswered nil nil",
            "print reserved reserved-server-1 00000000-0000-4000-8000-000000000001",
            "print no options nil",
            "print options nil",
            "print code TeleportAsyncResult 00000000-0000-4000-8000-000000000001 reserved-server-1",
            "print other code TeleportAsyncResult 00000000-0000-4000-8000-000000000002 elsewhere",
            "print same other code TeleportAsyncResult 00000000-0000-4000-8000-000000000002 elsewhere",
            "print id TeleportAsyncResult guid ",
            "print vip TeleportAsyncResult vip ",
            "print new TeleportAsyncResult 00000000-0000-4000-8000-000000000003 reserved-server-3",
            "print data 9 here true",
            "print left true",
            "print late failure Ann Enum.TeleportResult.GameFull full 7 TeleportOptions",
        ]
    );
}

/// The stores' data as a harness changes it: a key a script's store holds is written at once, a store made later starts with it, a
/// null removes a key, a queue's items are the list's
#[test]
fn a_harness_fills_the_stores_as_it_runs() {
    let profile = r#"{"data":{"dataStores":{"Saves":{"global":{"a":{"Coins":1,"Gems":2}}}},"memoryStores":{"queues":{"Jobs":["first"]}}}}"#;
    let summary = run_harness("data", include_str!("request_tests/data.luau"), &["--run-context", "server", "--client-profile", profile]);
    assert_eq!(
        lines(&summary),
        [
            "print start 1 2 nil",
            "print written 5 2 new 3",
            "print versions 2",
            "print removed nil nil",
            "print later 7 8 9",
            "print ordered 12 nil",
            "print memory true 5 second,third",
            "print memory removed nil",
            "print refused false Context.SetClientProfile: data.dataStores.Saves: null removes a key of a store (name the key)",
            "print bad false Context.SetClientProfile: data.dataStores: \"\" is no store name (1 to 50 bytes)",
            "print profile 7",
        ]
    );
    // (a client's stores are its server's)
    let client = run_harness("data-client", "return function(Context) print(pcall(Context.SetClientProfile, { data = { globalDataStore = { a = 1 } } })) print(Context.OnRequest) end", &[]);
    let client = lines(&client);
    assert!(client[0].starts_with("print false Context.SetClientProfile: data is set when the run starts"), "{client:?}");
    assert_eq!(client[1], "print nil");
}
