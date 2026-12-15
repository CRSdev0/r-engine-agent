//! The place's Studio-only instances (project.rs `materialize`: the placeholders a Studio hierarchy snapshot adds below an
//! instance once something looks at its children) stay lazy on both sides of a loopback pair. The join copies what the
//! server has made, each copy keeping its hierarchy node and whether its Studio children were made; each side then makes
//! a copy's Studio children on its own when its scripts look, from the same snapshot, so the two sides' are the same
//! instances. The two are paired when a message first names one: by the instance it was made under (paired itself, or
//! paired the same way) and its node in the snapshot, the other side making that instance's Studio children first if it
//! has not. A server instance made this way under a sent one is replicated (its changes go to the client) and counts as
//! sent; one the client cannot make itself (a plan's) is sent as a script's new instance is.
//!
//! Manifest bundles (project::model_assets) stay lazy too, but only the server imports them (one source, one decode, one set
//! of instances): the join copies a waiting bundle's placeholder (or the folder its members go into) as it is, and the
//! client's copy notes that bundles wait for it. When the client finds, touches or looks inside the copy, the server's
//! instance imports them ([`import_on_server`]); when either side's import ends, the client's copy takes what it made at
//! once ([`bundle_imported`], replicate.rs `copy_import`), as the join would have copied it. A bundle nothing looked at is
//! never fetched or made on either side.

use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::{Endpoint, Side, bridge::Msg, replicate::Change, wire::Wire};
use crate::{
    Engine, InstanceId,
    dom::{StudioNode, flags},
};

/// What one side made of the snapshot after the join
#[derive(Default)]
pub struct Lazy {
    /// A made instance: the instance it was made under, its node
    origin: FxHashMap<InstanceId, (InstanceId, u32)>,
    /// (the instance made under, the node) to the made instance
    made: FxHashMap<(InstanceId, u32), InstanceId>,
    /// A pair that steps ahead ([`super::Bridge::ahead`]): the other side's `origin` as of the last boundary, which this side pairs
    /// from at its receive point ([`exchange`])
    other: FxHashMap<InstanceId, (InstanceId, u32)>,
    /// This side's `origin` entries since the last boundary, for the other side's `other`
    fresh: Vec<(InstanceId, (InstanceId, u32))>,
}

/// A boundary of a pair that steps ahead: each side learns what the other made of the snapshot since the last one
pub(super) fn exchange(server: &Endpoint, client: &Endpoint) {
    let from_server = std::mem::take(&mut server.lazy.borrow_mut().fresh);
    let from_client = std::mem::take(&mut client.lazy.borrow_mut().fresh);
    client.lazy.borrow_mut().other.extend(from_server);
    server.lazy.borrow_mut().other.extend(from_client);
}

/// A side on a thread of its own: what it made of the snapshot since the last boundary, for the other side ([`exchange`])
pub(super) fn take_fresh(end: &Endpoint) -> Vec<(InstanceId, (InstanceId, u32))> {
    std::mem::take(&mut end.lazy.borrow_mut().fresh)
}

/// What the other side made of the snapshot, taken at a boundary ([`take_fresh`])
pub(super) fn take_other(end: &Endpoint, fresh: Vec<(InstanceId, (InstanceId, u32))>) {
    end.lazy.borrow_mut().other.extend(fresh);
}

impl Lazy {
    /// How many instances this side made of the snapshot since the join
    pub fn made(&self) -> usize {
        self.made.len()
    }
}

/// After `id`'s children were made (lua/instance.rs `materialize`) on a linked engine: the children past `before` are new.
/// A server's new children of a replicated instance replicate: a Studio-only one under a sent instance is the client's to
/// make (lazily paired), any other is sent as a new instance.
pub fn materialized(engine: &Engine, id: InstanceId, before: usize) {
    let Some(endpoint) = engine.loopback.borrow().clone() else { return };
    let mut state = engine.state.borrow_mut();
    let Some(instance) = state.dom.get(id) else { return };
    if instance.children.len() <= before {
        return;
    }
    let made: Vec<InstanceId> = instance.children.iter().skip(before).copied().collect();
    let parent_flags = instance.flags;
    let server = endpoint.side == Side::Server;
    if server && parent_flags & flags::REPLICATED == 0 {
        return;
    }
    let shared = !server || parent_flags & flags::SENT != 0;
    let ahead = endpoint.bridge.ahead();
    let mut lazy = endpoint.lazy.borrow_mut();
    for child in made {
        let node = match state.dom.at(child).studio_node() {
            StudioNode::Node(node) if state.dom.at(child).flags & flags::STUDIO_ONLY != 0 => Some(node),
            _ => None,
        };
        match (shared, node) {
            (true, Some(node)) => {
                lazy.origin.insert(child, (id, node));
                lazy.made.insert((id, node), child);
                if ahead {
                    lazy.fresh.push((child, (id, node)));
                }
                if server {
                    state.dom.at_mut(child).flags |= flags::REPLICATED | flags::SENT;
                }
            }
            // (a bundle's instance the client has a copy of already: copy_import sent it)
            _ if server && state.dom.at(child).flags & flags::SENT != 0 => {}
            _ if server => {
                // (a parent not sent yet takes it along; otherwise it goes as a new instance)
                super::replicate::mark(&mut state, child, true, &[]);
                if parent_flags & flags::SENT != 0
                    && let Some(log) = state.loopback_log.as_mut()
                {
                    log.push(Change::Moved { id: child, parent: Some(id), inside: true, was: false, held: false, gone: false, by: None });
                }
            }
            _ => {}
        }
    }
}

/// The client's instance for the server's `id`: the paired one, or the one the client makes of the snapshot where the
/// server made `id` (paired now). None for an instance the client has no copy of.
pub fn to_client(client: &Engine, endpoint: &Endpoint, id: InstanceId) -> Option<InstanceId> {
    if let Some(copy) = endpoint.bridge.ids.borrow().to_client.get(id) {
        return Some(copy);
    }
    if endpoint.bridge.ahead() {
        return pair_here(client, endpoint, id, Side::Client);
    }
    let (_, server) = client.peer_server()?;
    let server_end = server.loopback()?;
    pair_lazily(&server, &server_end, client, endpoint, id, Side::Client)
}

/// The server's instance for the client's `id`: the paired one, or the one the server makes of the snapshot where the
/// client made `id` (paired now)
pub fn to_server(client: &Engine, endpoint: &Endpoint, id: InstanceId) -> Option<InstanceId> {
    if let Some(original) = endpoint.bridge.ids.borrow().to_server.get(id) {
        return Some(original);
    }
    let (_, server) = client.peer_server()?;
    let server_end = server.loopback()?;
    pair_lazily(client, endpoint, &server, &server_end, id, Side::Server)
}

/// The server's instance for its client's `id` at the server's receive point, in a pair that steps ahead: the paired one, or the one
/// the server makes of the snapshot where the client had made `id` by the last boundary (paired now). Elsewhere the paired one: a
/// client pairs what it sends as it sends it ([`pair_sent`]).
pub fn to_server_here(server: &Engine, server_end: &Endpoint, id: InstanceId) -> Option<InstanceId> {
    if let Some(original) = server_end.bridge.ids.borrow().view(Side::Server).to_server.get(id) {
        return Some(original);
    }
    if !server_end.bridge.ahead() {
        return None;
    }
    pair_here(server, server_end, id, Side::Server)
}

/// A pair that steps ahead: the other side's `id`, which it made of the snapshot (as this side learnt at the last boundary,
/// [`exchange`]), paired at this side's receive point with this side's instance of the same node under the counterpart of what it
/// was made under (made now if this side has not made it), never touching the other side
fn pair_here(engine: &Engine, end: &Endpoint, id: InstanceId, side: Side) -> Option<InstanceId> {
    let (under, node) = end.lazy.borrow().other.get(&id).copied()?;
    let under = match side {
        Side::Client => to_client(engine, end, under)?,
        Side::Server => to_server_here(engine, end, under)?,
    };
    crate::lua::instance::materialize(engine, under);
    let made = end.lazy.borrow().made.get(&(under, node)).copied()?;
    engine.state.borrow().dom.get(made)?;
    let mut ids = end.bridge.ids.borrow_mut();
    match side {
        Side::Client => ids.pair(id, made),
        Side::Server => ids.pair_on_server(made, id),
    }
    Some(made)
}

/// `id` of `from`, made of the snapshot, paired with `to`'s instance of the same node under the counterpart of what it was
/// made under (`to` makes that one's Studio children first)
fn pair_lazily(from: &Engine, from_end: &Endpoint, to: &Engine, to_end: &Endpoint, id: InstanceId, side: Side) -> Option<InstanceId> {
    let (under, node) = from_end.lazy.borrow().origin.get(&id).copied()?;
    let under = match side {
        Side::Client => to_client(to, to_end, under)?,
        Side::Server => to_server(from, from_end, under)?,
    };
    crate::lua::instance::materialize(to, under);
    let made = to_end.lazy.borrow().made.get(&(under, node)).copied()?;
    to.state.borrow().dom.get(made)?;
    // (the client's bridge: its pairs, in a session of several clients one of the server's)
    let bridge = match side {
        Side::Client => &to_end.bridge,
        Side::Server => &from_end.bridge,
    };
    let mut ids = bridge.ids.borrow_mut();
    match side {
        Side::Client => ids.pair_both(id, made),
        Side::Server => ids.pair_both(made, id),
    }
    Some(made)
}

/// A loopback client's copy `id` of a server instance where manifest bundles wait (project::model_assets: the join's copy of
/// a bundle's placeholder, or of the folder a bundle's roots or a loose one's members go into), about to be found, touched
/// or looked inside: the server's instance imports them, as the client's look would in a plain run (`own_only`: the bundle
/// it stands for, for a find or a touch; else the loose ones too, for a look inside), which gives the copy what the
/// import made at once ([`bundle_imported`]); then the copy waits for what still waits there. The server makes nothing a
/// script sees (a bundle is made as its scripts would find it), so a bundle nothing looked at is never fetched or made on
/// either side.
#[cfg(feature = "bundles")]
pub fn import_on_server(client: &Engine, id: InstanceId, own_only: bool) {
    if client.server_threaded() {
        return import_on_own_thread(client, id, own_only);
    }
    let original = client.loopback().and_then(|endpoint| endpoint.bridge.ids.borrow().to_server.get(id));
    let server = client.peer_server().map(|(_, server)| server);
    // (a destroyed server instance still imports for a destroyed copy: its root, which the copy takes; a copy that is not
    // destroyed has the bundles of the server's destroyed instance whole, imported below)
    let copy_destroyed = client.state.borrow().dom.get(id).is_some_and(|instance| instance.flags & flags::DESTROYED != 0);
    match (original, server) {
        (Some(original), Some(server)) if server.state.borrow().dom.get(original).is_some_and(|instance| copy_destroyed || instance.flags & flags::DESTROYED == 0) => {
            let endpoint = client.loopback();
            // (the server's side of the link: a split pair's server has a bridge of its own)
            let server_bridge = endpoint.as_ref().map(|endpoint| match server.loopback() {
                Some(server_end) if endpoint.bridge.split() => server_end.bridge.clone(),
                _ => endpoint.bridge.clone(),
            });
            let looking = server_bridge.as_ref().map(|bridge| bridge.looking.replace(true));
            if own_only {
                crate::project::model_assets::reveal(&server, original);
            } else {
                crate::project::model_assets::materialize(&server, original);
            }
            // (a pair that steps ahead: what the import made goes to the copies now, as the server's call returns)
            if let (Some(endpoint), Some(server_bridge), Some(looking)) = (&endpoint, &server_bridge, looking) {
                server_bridge.looking.set(looking);
                let imported = std::mem::take(&mut *server_bridge.imported.borrow_mut());
                for (at, import) in imported {
                    super::replicate::take_import(client, endpoint, at, import);
                }
            }
            // (an import that made nothing gave the copy nothing: it takes the flag and the waiting the server's has now)
            let (keys, placeholder) = {
                let state = server.state.borrow();
                (state.project.model_assets.waiting_keys(original).cloned(), state.dom.get(original).is_some_and(|instance| instance.has(flags::BUNDLE_ROOT)))
            };
            let mut state = client.state.borrow_mut();
            state.project.model_assets.set_remote(id, keys);
            if let Some(instance) = state.dom.get_mut(id)
                && !placeholder
            {
                instance.set_flag(flags::BUNDLE_ROOT, false);
            }
        }
        // (the server's instance is gone: the copy's bundles are its own now. A destroyed copy a script holds takes its own
        // bundle's root from the server's source, as the game's destroyed instance holds it; one that is not destroyed yet (its
        // server's Destroy on the way, or being applied) imports them from that source, as the game's client holds the whole
        // tree the server sent)
        _ => {
            let keys = {
                let mut state = client.state.borrow_mut();
                let keys = state.project.model_assets.waiting_keys(id).cloned().unwrap_or_default();
                state.project.model_assets.set_remote(id, None);
                keys
            };
            let (destroyed, alive) = match client.state.borrow().dom.get(id) {
                Some(instance) => (instance.flags & flags::DESTROYED != 0 && instance.has(flags::BUNDLE_ROOT), instance.flags & flags::DESTROYED == 0),
                None => (false, false),
            };
            match client.peer_server() {
                Some((_, server)) if destroyed => crate::project::model_assets::import_root(&server, client, id, &keys),
                Some((_, server)) if alive && !keys.is_empty() => crate::project::model_assets::import_from(&server, client, id, &keys),
                _ => {
                    if let Some(instance) = client.state.borrow_mut().dom.get_mut(id) {
                        instance.set_flag(flags::BUNDLE_ROOT, false);
                    }
                }
            }
        }
    }
}

/// [`import_on_server`] of a client whose server is on a thread of its own: the server's import in a call there, after its frame (a
/// bundle frame), what it made coming back in its Send form for the copies to take here; a server instance that is gone has the
/// copy import from the server's source, its plans read there
#[cfg(feature = "bundles")]
fn import_on_own_thread(client: &Engine, id: InstanceId, own_only: bool) {
    use super::sendable::{Making, SMsg};
    let Some(endpoint) = client.loopback() else { return };
    let original = endpoint.bridge.ids.borrow().to_server.get(id);
    let copy_destroyed = client.state.borrow().dom.get(id).is_some_and(|instance| instance.flags & flags::DESTROYED != 0);
    let answer = original.and_then(|original| {
        client
            .with_server(move |_, server| -> Option<(Vec<SMsg>, Option<Vec<String>>, bool)> {
                if !server.state.borrow().dom.get(original).is_some_and(|instance| copy_destroyed || instance.flags & flags::DESTROYED == 0) {
                    return None;
                }
                let bridge = server.loopback()?.bridge.clone();
                let looking = bridge.looking.replace(true);
                if own_only {
                    crate::project::model_assets::reveal(server, original);
                } else {
                    crate::project::model_assets::materialize(server, original);
                }
                bridge.looking.set(looking);
                let imported = std::mem::take(&mut *bridge.imported.borrow_mut());
                let imported = imported.into_iter().map(|(at, import)| SMsg::of(&Msg::Import { id: at, import: Box::new(import) })).collect();
                let state = server.state.borrow();
                let keys = state.project.model_assets.waiting_keys(original).cloned();
                let placeholder = state.dom.get(original).is_some_and(|instance| instance.has(flags::BUNDLE_ROOT));
                Some((imported, keys, placeholder))
            })
            .flatten()
    });
    match answer {
        Some((imported, keys, placeholder)) => {
            let made: Vec<Msg> = {
                let state = client.state.borrow();
                let mut making = Making::new(Some(&state));
                imported.iter().map(|message| message.made(&mut making)).collect()
            };
            for message in made {
                if let Msg::Import { id: at, import } = message {
                    super::replicate::take_import(client, &endpoint, at, *import);
                }
            }
            let mut state = client.state.borrow_mut();
            state.project.model_assets.set_remote(id, keys);
            if let Some(instance) = state.dom.get_mut(id)
                && !placeholder
            {
                instance.set_flag(flags::BUNDLE_ROOT, false);
            }
        }
        None => {
            let keys = {
                let mut state = client.state.borrow_mut();
                let keys = state.project.model_assets.waiting_keys(id).cloned().unwrap_or_default();
                state.project.model_assets.set_remote(id, None);
                keys
            };
            let (destroyed, alive) = match client.state.borrow().dom.get(id) {
                Some(instance) => (instance.flags & flags::DESTROYED != 0 && instance.has(flags::BUNDLE_ROOT), instance.flags & flags::DESTROYED == 0),
                None => (false, false),
            };
            if destroyed {
                let plans = client.with_server(move |_, server| crate::project::model_assets::root_plans(server, &keys)).flatten();
                crate::project::model_assets::import_root_plans(client, id, plans);
            } else if alive && !keys.is_empty() {
                crate::project::model_assets::clear_root(client, id);
                let plans = client.with_server(move |_, server| crate::project::model_assets::plans_in_order(server, &keys)).flatten();
                crate::project::model_assets::import_from_plans(client, id, plans);
            } else if let Some(instance) = client.state.borrow_mut().dom.get_mut(id) {
                instance.set_flag(flags::BUNDLE_ROOT, false);
            }
        }
    }
}

/// After a manifest bundle import at a loopback server's instance `id` (project::model_assets, whichever side looked; `before`:
/// `id`'s children before it): what the import made there (its new children, nothing else changes there while it runs) is made
/// whole, and replicates as `id` does. When the client holds a copy of `id`, the copy takes it now (replicate.rs `copy_import`),
/// so the client finds the bundle as the server made it; when the copy is on its way (in a tree sealed before the import), it
/// takes it when it arrives; when `id` came into the containers in this frame, its tree takes it whole.
#[cfg(feature = "bundles")]
pub fn bundle_imported(server: &Engine, id: InstanceId, before: &[InstanceId]) {
    let Some(endpoint) = server.loopback() else { return };
    if endpoint.side != Side::Server {
        return;
    }
    let (made, removed, original) = {
        let mut state = server.state.borrow_mut();
        let Some(flags_of) = state.dom.get(id).map(|instance| instance.flags) else { return };
        // (an instance the client has a copy of, or will have: its own level the import left for later is made now, with it)
        if flags_of & (flags::REPLICATED | flags::SENT) != 0 && flags_of & flags::LAZY_PENDING != 0 {
            crate::project::materialize_lazy(&mut state, &server.reflection, id);
        }
        let instance = state.dom.at(id);
        let had: rustc_hash::FxHashSet<InstanceId> = before.iter().copied().collect();
        let made: Vec<InstanceId> = instance.children.iter().copied().filter(|child| !had.contains(child)).collect();
        let removed: Vec<InstanceId> = before.iter().copied().filter(|&child| state.dom.get(child).is_none_or(|child| child.parent != Some(id))).collect();
        (made, removed, instance.flags)
    };
    // (an instance the client has no copy of and will not have: nothing to send)
    if original & (flags::REPLICATED | flags::SENT) == 0 {
        return;
    }
    super::replicate::make_whole(server, &made);
    if original & flags::REPLICATED != 0 {
        let mut state = server.state.borrow_mut();
        for &root in &made {
            super::replicate::mark(&mut state, root, true, &[]);
        }
    }
    // (not sent yet: the tree that sends `id` takes them)
    if original & flags::SENT == 0 {
        return;
    }
    // each client's copy (a session of several clients has one a client)
    let hidden_bits = endpoint.hidden.borrow().any_bits(id);
    let links = endpoint.links.borrow().clone();
    if hidden_bits != 0 {
        let active = links.iter().filter(|bridge| !bridge.left.get()).fold(0u64, |mask, bridge| mask | bridge.bit.get());
        let bits = hidden_bits & active;
        if bits != 0 {
            let state = server.state.borrow();
            let mut hidden = endpoint.hidden.borrow_mut();
            for &root in &made {
                hidden.hide_tree(&state, root, bits, super::replicate::Hidden::Lacks);
            }
        }
    }
    for bridge in &links {
        if hidden_bits & bridge.bit.get() != 0 {
            continue;
        }
        imported_for(server, bridge, id, &made, &removed);
    }
}

/// [`bundle_imported`] for one client (its bridge): a client that left has no copy to take what the import made; one whose view
/// `id` is out of (another player's PlayerGui) was already noted in [`Endpoint::hidden`] above
#[cfg(feature = "bundles")]
fn imported_for(server: &Engine, bridge: &super::Bridge, id: InstanceId, made: &[InstanceId], removed: &[InstanceId]) {
    if bridge.left.get() {
        return;
    }
    // (a pair that steps ahead: the server never writes into the client's DataModel. What the import made, as it is now, goes to
    // the copy at once when the client's look made it (the client takes it as the server's call returns: import_on_server), else
    // in its place among the server's changes)
    if bridge.ahead() {
        let Some(filter) = bridge.filter.borrow().clone() else { return };
        let import = super::replicate::snapshot_import(server, &filter, id, made, removed.to_vec());
        let mut state = server.state.borrow_mut();
        super::replicate::mark_sent(&mut state, id, made);
        if bridge.looking.get() {
            bridge.imported.borrow_mut().push((id, import));
        } else if let Some(log) = state.loopback_log.as_mut() {
            log.push(super::replicate::Change::Message(Msg::Import { id, import: Box::new(import) }, super::replicate::To::All));
        }
        return;
    }
    let Some(client) = bridge.client.borrow().upgrade() else { return };
    let Some(client_end) = client.loopback() else { return };
    let copy = to_client(&client, &client_end, id);
    match copy {
        Some(copy) => {
            let destroyed = match client.state.borrow().dom.get(copy) {
                None => return,
                Some(instance) => instance.flags & flags::DESTROYED != 0,
            };
            // (a destroyed copy a script holds takes the root alone, as the game's destroyed instance holds it)
            let (made, removed): (&[InstanceId], &[InstanceId]) = if destroyed { (&[], &[]) } else { (made, removed) };
            crate::timing::time("loopback: a bundle's copy", || super::replicate::copy_import(server, &client, bridge, id, copy, made, removed));
        }
        None => {
            // (the client's copy is in a tree on its way: it takes them as they are now when it arrives, and the server's changes
            // to them after this follow as messages)
            let Some(filter) = bridge.filter.borrow().clone() else { return };
            let snapshot = super::replicate::snapshot_import(server, &filter, id, made, removed.to_vec());
            super::replicate::mark_sent(&mut server.state.borrow_mut(), id, made);
            let mut deferred = bridge.deferred.borrow_mut();
            match deferred.get_mut(&id) {
                // (a second import there before the copy arrived: the root as the first import left it, which the server's
                // writes since then follow as messages, and what waits there now; the instances of both)
                Some(earlier) => {
                    earlier.root.waits = snapshot.root.waits;
                    let offset = earlier.nodes.len() as u32;
                    earlier.nodes.extend(snapshot.nodes.into_iter().map(|mut node| {
                        node.parent = node.parent.map(|parent| parent + offset);
                        node
                    }));
                    earlier.groups.extend(snapshot.groups.into_iter().map(|(index, groups)| (index + offset, groups)));
                    earlier.removed.extend(snapshot.removed);
                }
                None => {
                    deferred.insert(id, snapshot);
                }
            }
        }
    }
}

/// A loopback client's CollectionService lookup by tag (`tag`; any: None, project::model_assets `import_tagged`): the server's
/// waiting bundles that carry it and that the client holds copies of import, and the copies take them
#[cfg(feature = "bundles")]
pub fn import_tagged_on_server(client: &Engine, tag: Option<&str>) {
    let Some(endpoint) = client.loopback() else { return };
    // (only the server's instances the client holds copies of: one under a container that does not replicate to it is not its)
    let sent = |state: &crate::State, id: InstanceId| state.dom.at(id).flags & flags::SENT != 0;
    let originals = if client.server_threaded() {
        let tag = tag.map(str::to_string);
        client.with_server(move |_, server| crate::project::model_assets::tagged_waiting(server, tag.as_deref(), &sent)).unwrap_or_default()
    } else {
        let Some((_, server)) = client.peer_server() else { return };
        crate::project::model_assets::tagged_waiting(&server, tag, &sent)
    };
    for original in originals {
        let copy = endpoint.bridge.ids.borrow().to_client.get(original);
        // (a copy out of the client's DataModel, or destroyed, is not one its lookup lists)
        let listed = copy.is_some_and(|copy| {
            let state = client.state.borrow();
            state.project.model_assets.waits_remotely(copy) && state.dom.get(copy).is_some_and(|instance| instance.flags & flags::DESTROYED == 0) && crate::services::in_data_model(&state, copy)
        });
        if let Some(copy) = copy.filter(|_| listed) {
            import_on_server(client, copy, false);
        }
    }
}

/// A client's message about to go: every instance it names that the client made of the snapshot is paired with the
/// server's now (the server's mapping reads only the pairs)
pub fn pair_sent(client: &Engine, endpoint: &Rc<Endpoint>, message: &Msg) {
    // (a pair that steps ahead pairs at the server's receive point: to_server_here)
    if endpoint.side != Side::Client || endpoint.bridge.ahead() || endpoint.lazy.borrow().origin.is_empty() {
        return;
    }
    let mut pair = |id: InstanceId| {
        let _ = to_server(client, endpoint, id);
    };
    match message {
        Msg::Event { remote, args } | Msg::Invoke { remote, args, .. } => {
            pair(*remote);
            args.iter().for_each(|wire| each_instance(wire, &mut pair));
        }
        Msg::Return { result: Ok(results), .. } => results.iter().for_each(|wire| each_instance(wire, &mut pair)),
        _ => {}
    }
}

fn each_instance(wire: &Wire, f: &mut dyn FnMut(InstanceId)) {
    match wire {
        Wire::Instance(id) => f(*id),
        Wire::Table(entries) => entries.iter().for_each(|(_, item)| each_instance(item, f)),
        _ => {}
    }
}
