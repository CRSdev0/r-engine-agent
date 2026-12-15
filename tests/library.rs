//! The engine's tests through its library API that need a binary of their own rather than the crate's unit tests: the
//! counting allocator's (alloc_counts), the patched Luau VM's (luau_vm), what a library user wrote against the public API
//! (public_api) and a library host's worker paths (host_worker). One binary, so a build links them once. The tests that
//! set process-wide state a test beside them would see have binaries of their own: host_registration and reflection_init;
//! so has the loopback bench, which times the engine on the allocator `r-engine` runs on.

#[path = "library/alloc_counts.rs"]
mod alloc_counts;

#[path = "library/luau_vm.rs"]
mod luau_vm;

#[path = "library/public_api.rs"]
mod public_api;

// (the CLI's build, with bundles: the host's worker hands off animation assets)
#[cfg(all(feature = "cli", feature = "bundles"))]
#[path = "library/host_worker.rs"]
mod host_worker;
