//! The rule lists of StyleSheets and StyleRules, and a StyleSheet's derives.
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2; tools/parity/probes/style_cascade.luau,
//! style_nesting.luau, twice on each side):
//!
//! - A rule is in the list of its nearest ancestor that is no Folder, when that is a StyleSheet or a StyleRule ([`base_of`]): a
//!   rule in a Folder in a sheet, or in a Folder under a rule, counts; one under a StyleLink does not.
//! - GetStyleRules is that list ordered by Priority (stable), ties in the order the rules entered it: a rule taken out and put back
//!   goes last among its Priority, a rename changes nothing ([`rules_of`]). A rule entered with the tree it came in (a model file,
//!   a clone) ranks there in the tree's order.
//! - StyleRulesChanged fires, deferred, once for each rule that enters or leaves the list, and for a change of a listed rule's
//!   Priority. InsertStyleRule and SetStyleRules fire it once a call, when the call moved a rule or changed one's Priority, and not
//!   at all when they changed neither (style_api_edges.luau: a new rule's insert, a listed or stray child's insert with another
//!   Priority, one with the same, SetStyleRules of new rules, of the rules listed already, of stray children given new
//!   Priorities, of the same; ST1's five inserts of a listed rule with five Priorities fired five times).
//! - InsertStyleRule(rule, n) sets the rule's Priority to n (nil: 0) and parents it to the sheet or rule; anything but a StyleRule
//!   raises `InsertStyleRule(): Expected StyleRule, got nil`.
//! - SetStyleRules(list) empties the list, warns `Unparenting existing styles in SetStyles().` when a rule of the list is not in the
//!   new one and unparents those, then gives each new rule its index as Priority and parents it. A rule that was in the list and is
//!   in the new one stays a child (it is not unparented) but is out of the list, as one that is a child already and not in the list
//!   stays out of it (it enters a list only by moving): the list after `{N1, N3}` from `{N1, N2}` is N3 alone, and after `{A8, A8}`
//!   from `{A8}` it is empty. An entry that is no StyleRule raises `Expected StyleRule at index <i>, got <nil|ClassName>` (from 0)
//!   before anything changes.
//! - A StyleSheet's derives are its StyleDerive children, ordered as rules are; GetDerives gives their sheets. One in a Folder in
//!   the sheet is none of them, as GetDerives and the cascade read it (style_api_edges.luau, one or two Folders down). SetDerives(list)
//!   destroys them and makes one StyleDerive (named StyleDerive) for each sheet given, its index as Priority; an entry that is no
//!   StyleSheet raises `Expected StyleSheet at index <i>, got <nil|ClassName>`.

use std::rc::Rc;

use mlua::prelude::*;

use super::Names;
use crate::{
    ClassId, Engine, InstanceId, State,
    instance as core,
    lua::{Args, Flow, instance::set_parent, instance::set_property, instance_value, none, raise, values},
    services::{Behaviors, method},
    value::Value,
};

/// The StyleSheet or StyleRule whose list a rule (or derive) under `parent` is in: `parent`, past the Folders above it, if it is one
pub(crate) fn base_of(state: &State, names: &Names, mut parent: Option<InstanceId>) -> Option<InstanceId> {
    while let Some(at) = parent {
        let instance = state.dom.at(at);
        if instance.class == names.folder {
            parent = instance.parent;
            continue;
        }
        return (instance.class == names.rule || instance.class == names.sheet).then_some(at);
    }
    None
}

/// The instances of `class` (rules or derives) in `base`'s list, in the tree's order, each with when it entered the list: the latest
/// move of it and of the Folders between it and the base (a rule's list reaches through Folders, a sheet's derives do not)
fn listed(state: &State, class: ClassId, base: InstanceId) -> Vec<(InstanceId, u64)> {
    fn walk(state: &State, names: &Names, class: ClassId, at: InstanceId, entered: u64, out: &mut Vec<(InstanceId, u64)>) {
        let styles = &state.styles;
        for &child in state.dom.at(at).children.iter() {
            let kind = state.dom.at(child).class;
            if kind != class && (kind != names.folder || class == names.derive) {
                continue;
            }
            let entry = styles.entered.get(&child).map_or(entered, |&moved| moved.max(entered));
            if kind == names.folder {
                walk(state, names, class, child, entry, out);
            } else if !styles.stray.contains(&child) {
                out.push((child, entry));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(names) = state.styles.names {
        walk(state, &names, class, base, 0, &mut out);
    }
    out
}

/// A rule's or derive's Priority
fn priority(state: &State, names: &Names, id: InstanceId) -> f64 {
    state.dom.raw_get(id, names.priority).and_then(Value::as_number).unwrap_or(0.0)
}

/// [`listed`] in the list's order: by Priority, then by entry, then in the tree's order
fn ordered(state: &State, class: ClassId, base: InstanceId) -> Vec<InstanceId> {
    let Some(names) = state.styles.names else { return Vec::new() };
    let mut found: Vec<(f64, u64, InstanceId)> = listed(state, class, base).into_iter().map(|(id, entry)| (priority(state, &names, id), entry, id)).collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    found.into_iter().map(|(_, _, id)| id).collect()
}

/// A StyleSheet's or StyleRule's rule list, as GetStyleRules gives it (the order a cascade reads a base's rules in, each before
/// its own nested rules)
pub(crate) fn rules_of(state: &State, base: InstanceId) -> Vec<InstanceId> {
    match state.styles.names {
        Some(names) => ordered(state, names.rule, base),
        None => Vec::new(),
    }
}

/// A StyleSheet's StyleDerives in derive order (each one's StyleSheet is a sheet it derives from; a derive without one derives from
/// nothing)
pub(crate) fn derives_of(state: &State, sheet: InstanceId) -> Vec<InstanceId> {
    match state.styles.names {
        Some(names) if state.dom.at(sheet).class == names.sheet => ordered(state, names.derive, sheet),
        _ => Vec::new(),
    }
}

fn stamp(state: &mut State, id: InstanceId) {
    let styles = &mut state.styles;
    styles.moves += 1;
    styles.entered.insert(id, styles.moves);
}

/// StyleRulesChanged on `base`'s list, if there is one (an InsertStyleRule or SetStyleRules call changing it fires its own once)
fn list_changed(state: &mut State, names: &Names, base: Option<InstanceId>) {
    if let Some(base) = base
        && state.styles.quiet != Some(base)
    {
        core::fire_event(state, base, names.rules_changed, Vec::new());
    }
}

/// Runs a list call's changes to `base` with its StyleRulesChanged held, then fires it once if `changed` (the call moved a rule or
/// changed one's Priority)
fn one_change(engine: &Engine, names: &Names, base: InstanceId, changed: bool, call: impl FnOnce() -> Result<(), Flow>) -> Result<(), Flow> {
    let held = engine.state.borrow_mut().styles.quiet.replace(base);
    let done = call();
    let mut state = engine.state.borrow_mut();
    state.styles.quiet = held;
    if changed && done.is_ok() {
        list_changed(&mut state, names, Some(base));
    }
    done
}

/// The hierarchy hook: a rule or a derive that moved entered a list now (or left one); a Folder that moved into or out of a sheet or
/// rule (past the Folders above it) took the rules below it along. Anything else costs a class test, a Folder elsewhere the walk up
/// its Folders.
pub(super) fn moved(state: &mut State, id: InstanceId, old: Option<InstanceId>, new: Option<InstanceId>) {
    let Some(names) = state.styles.names else { return };
    let class = state.dom.at(id).class;
    if class == names.rule {
        stamp(state, id);
        // (its SelectorError is set at the next pass if it is in the DataModel, link or none: resolve.rs selector_errors)
        state.styles.pass.selectors.insert(id);
        let stray = state.styles.stray.remove(&id);
        let from = if stray { None } else { base_of(state, &names, old) };
        let to = base_of(state, &names, new);
        list_changed(state, &names, from);
        list_changed(state, &names, to);
    } else if class == names.derive {
        stamp(state, id);
    } else if class == names.folder {
        if state.dom.tracked_count(names.sheet) == 0 && state.dom.tracked_count(names.rule) == 0 {
            return;
        }
        let (from, to) = (base_of(state, &names, old), base_of(state, &names, new));
        if from.is_none() && to.is_none() {
            return;
        }
        stamp(state, id);
        // (the rules below it, through Folders: each left one list and entered another, its SelectorError checked again)
        let rules = listed(state, names.rule, id);
        state.styles.pass.selectors.extend(rules.iter().map(|&(rule, _)| rule));
        for _ in 0..rules.len() {
            list_changed(state, &names, from);
            list_changed(state, &names, to);
        }
    }
}

/// The Priority hook: a listed rule's change of Priority reorders its list
pub(super) fn priority_changed(state: &mut State, id: InstanceId, _name: crate::NameId) {
    let Some(names) = state.styles.names else { return };
    if state.dom.at(id).class != names.rule || state.styles.stray.contains(&id) {
        return;
    }
    let base = base_of(state, &names, state.dom.at(id).parent);
    list_changed(state, &names, base);
}

/// The instance an argument names if it is one of `class` (exactly), else the text an entry check names it by ("nil" or its class)
fn of_class(engine: &Engine, value: &LuaValue, class: ClassId) -> Result<InstanceId, String> {
    let found = crate::lua::instance_id(value).and_then(|id| engine.state.borrow().dom.get(id).map(|instance| (id, instance.class)));
    match found {
        Some((id, kind)) if kind == class => Ok(id),
        Some((_, kind)) => Err(engine.reflection.class(kind).name.to_string()),
        None => Err("nil".into()),
    }
}

/// A list argument's entries, each one of `class` (`label` its name in the error): the list a client takes, or the error it raises
/// for the first that is not
fn entries(engine: &Engine, list: &LuaValue, class: ClassId, label: &str) -> Result<Vec<InstanceId>, Flow> {
    // (lua/arguments.rs checked the table and its entries' types already)
    let LuaValue::Table(list) = list else { return raise(format!("Expected table argument, got {}", list.type_name())) };
    let mut out = Vec::with_capacity(list.raw_len());
    for index in 1..=list.raw_len() {
        match of_class(engine, &list.raw_get::<LuaValue>(index)?, class) {
            Ok(id) => out.push(id),
            Err(got) => return raise(format!("Expected {label} at index {}, got {got}", index - 1)),
        }
    }
    Ok(out)
}

/// An int argument as a client casts one: a number rounds half away from zero, and one that is no int32 (infinity and NaN
/// included) is the least; a string reads as a number, true is 1; nil is 0
fn int_arg(lua: &Lua, value: &LuaValue) -> Result<i32, Flow> {
    let number = match value {
        LuaValue::Nil => return Ok(0),
        LuaValue::Number(number) => *number,
        LuaValue::Integer(number) => *number as f64,
        LuaValue::Boolean(on) => *on as u8 as f64,
        other => lua.coerce_number(other.clone())?.unwrap_or(0.0),
    };
    let rounded = number.round();
    Ok(if rounded >= i32::MIN as f64 && rounded <= i32::MAX as f64 { rounded as i32 } else { i32::MIN })
}

fn instances(lua: &Lua, engine: &Engine, ids: impl IntoIterator<Item = InstanceId>) -> LuaResult<LuaValue> {
    let table = lua.create_table()?;
    for id in ids {
        table.raw_push(instance_value(lua, engine, id)?)?;
    }
    Ok(LuaValue::Table(table))
}

pub(super) fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors, names: &Names, base: ClassId) {
    let reflection = engine.reflection.clone();
    let names = *names;
    // (each method's arguments are checked first as a client checks them: lua/arguments.rs, the measured texts of
    // tools/parity/expected/argument_checks_members.txt)
    let mut add = |class: ClassId, name: &str, function: crate::services::MethodFn| {
        if let Some(name) = reflection.name_id(name) {
            behaviors.add_method(class, name, function);
            behaviors.check_arguments(class, name);
        }
    };

    add(base, "GetStyleRules", method(|lua, engine, id, _| {
        let rules = rules_of(&engine.state.borrow(), id);
        Ok(values([instances(lua, engine, rules)?]))
    }));

    add(base, "InsertStyleRule", method(move |lua, engine, id, args: &Args| {
        let Ok(rule) = of_class(engine, args.get(1), names.rule) else { return raise("InsertStyleRule(): Expected StyleRule, got nil") };
        let priority = int_arg(lua, args.get(2))?;
        let changed = {
            let state = engine.state.borrow();
            state.dom.at(rule).parent != Some(id) || self::priority(&state, &names, rule) != priority as f64
        };
        one_change(engine, &names, id, changed, || {
            set_property(engine, rule, names.priority, Value::Number(priority as f64));
            set_parent(engine, rule, Some(id))
        })?;
        Ok(none())
    }));

    add(base, "SetStyleRules", method(move |_, engine, id, args: &Args| {
        let given = entries(engine, args.get(1), names.rule, "StyleRule")?;
        // (the list is emptied: each rule in it is out of it, whether it stays a child or goes)
        let (old, moved_in) = {
            let mut state = engine.state.borrow_mut();
            let old = rules_of(&state, id);
            for &rule in &old {
                state.styles.stray.insert(rule);
            }
            let moved_in = given.iter().enumerate().any(|(index, &rule)| state.dom.at(rule).parent != Some(id) || self::priority(&state, &names, rule) != index as f64);
            (old, moved_in)
        };
        let going: Vec<InstanceId> = old.iter().copied().filter(|rule| !given.contains(rule)).collect();
        if !going.is_empty() {
            engine.output("warn", "Unparenting existing styles in SetStyles().", None);
        }
        one_change(engine, &names, id, moved_in || !going.is_empty(), || {
            for rule in going {
                set_parent(engine, rule, None)?;
            }
            for (index, &rule) in given.iter().enumerate() {
                set_property(engine, rule, names.priority, Value::Number(index as f64));
                set_parent(engine, rule, Some(id))?;
            }
            Ok(())
        })?;
        Ok(none())
    }));

    add(names.sheet, "GetDerives", method(move |lua, engine, id, _| {
        let sheets: Vec<InstanceId> = {
            let state = engine.state.borrow();
            derives_of(&state, id).into_iter().filter_map(|derive| state.dom.raw_get(derive, names.style_sheet).and_then(Value::as_instance)).filter(|&sheet| state.dom.get(sheet).is_some()).collect()
        };
        Ok(values([instances(lua, engine, sheets)?]))
    }));

    add(names.sheet, "SetDerives", method(move |lua, engine, id, args: &Args| {
        let given = entries(engine, args.get(1), names.sheet, "StyleSheet")?;
        let old = derives_of(&engine.state.borrow(), id);
        for derive in old {
            crate::lua::instance::destroy(lua, engine, derive)?;
        }
        for (index, &sheet) in given.iter().enumerate() {
            let derive = {
                let mut state = engine.state.borrow_mut();
                let derive = core::create(&mut state, &engine.reflection, names.derive);
                core::raw_set_silent(&mut state, &engine.reflection, derive, names.priority, Value::Number(index as f64));
                core::raw_set_silent(&mut state, &engine.reflection, derive, names.style_sheet, Value::Instance(sheet));
                derive
            };
            set_parent(engine, derive, Some(id))?;
        }
        Ok(none())
    }));
}
