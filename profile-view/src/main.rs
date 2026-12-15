//! `r-engine-profile-view view|render ...`: the profile viewer's binary, which `r-engine profile view|render` runs (lib.rs)

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(r_engine_profile_view::main("r-engine profile", &args));
}
