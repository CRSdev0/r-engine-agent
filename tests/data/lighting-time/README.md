Lighting's time of day (services/clock.rs), measured in Roblox 0.747 on 2026-11-30: a Rojo-built place whose Lighting
stores TimeOfDay 13:42:36, played by a server and a client. The server's Script ran `probeN.luau`'s `Run` and logged each line;
the client then ran the same steps itself. `simN.txt` is what the session printed (the server's lines `s`, the client's `c`;
the client's start line reads the server's last write, replicated). `lighting_time_matches_the_sim` (server_tests.rs) runs
each probe in r-engine on a server and a client and compares the lines.
