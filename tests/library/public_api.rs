//! What a library user wrote against main's public API keeps compiling: an exhaustive `ScriptSource` literal (its six fields) and
//! moving `options` out of an owned `Engine` (nothing the engine keeps for itself makes it a type with a drop of its own).

use r_engine::{Engine, Options, dom::ScriptSource};

/// An owned Engine gives up its options by a move
fn options_of(engine: Engine) -> Options {
    engine.options
}

#[test]
fn mains_public_expressions_still_compile() {
    let source = ScriptSource { source: None, pinned_source: None, pinned_file: None, pinned_hash: None, source_path: None, stand_in: None };
    assert!(source.source.is_none() && source.stand_in.is_none());
    let engine = Engine::new(Options::default()).unwrap();
    let engine = std::rc::Rc::try_unwrap(engine).ok().expect("the only reference");
    assert_eq!(options_of(engine).identity, Options::default().identity);
}
