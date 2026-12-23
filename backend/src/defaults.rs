//! Default selection preserves explicit routes and the saved device preference.
use crate::files::{self, FileLock};
use crate::native::metadata::Batch;
use crate::native::{self, Graph, Handle, Identity};
use crate::protocol::{FailExt, OptExt, Result, fail, unknown};
use crate::routing::{self, LinkTargets, Mode};
use crate::storage::{Kind, Storage};
use serde_json::{Value, json};
use std::time::Duration;

crate::params!(pub Set { pub identity: Identity, pub previous: Option<Identity> });

pub async fn select(native: &Handle, storage: Option<&Storage>, params: Set) -> Result<Value> {
    let storage = storage
        .or_fail("configuration_error", "Audio preferences are unavailable")?
        .clone();
    let graph = native.snapshot();
    let node = native::validate_identity(&graph, &params.identity)?;
    let dir = routing::endpoint_direction(node)
        .or_fail("invalid_target", "Node is not an audio endpoint")?;
    routing::endpoint(&graph, &params.identity, dir)?;
    // Share the directional preference lock with groups and the Bluetooth companion.
    let reader = storage.clone();
    let _pref_lock = files::blocking("Could not read audio preferences", false, move || {
        let path = reader.path(Kind::Preferences)?;
        let parent = path.parent().or_fail(
            "configuration_error",
            "Audio preferences path has no parent directory",
        )?;
        std::fs::create_dir_all(parent)?;
        let suffix = [".output.lock", ".input.lock"][dir as usize];
        let lock = FileLock::acquire(&files::suffixed(&path, suffix))?;
        reader.read(Kind::Preferences)?;
        Ok(lock)
    })
    .await?;
    let graph = native.snapshot();
    let node = routing::endpoint(&graph, &params.identity, dir)?;
    let name = node.name.clone();
    let prev_name = routing::default_name(&graph, dir);
    let conf_name = routing::configured_default_name(&graph, dir);
    let mut old_nodes = graph.nodes.values().filter(|n| {
        routing::endpoint_direction(n) == Some(dir) && Some(&n.name) == prev_name.as_ref()
    });
    let previous = old_nodes.next().map(|n| n.identity(&graph));
    if old_nodes.next().is_some() {
        return fail("invalid_target", "The previous default is ambiguous");
    }
    if let Some(exp) = &params.previous {
        native::validate_identity(&graph, exp)?;
        if previous
            .as_ref()
            .is_none_or(|p| exp.id != p.id || exp.serial != p.serial)
        {
            return fail(
                "conflict",
                "The default audio device changed before selection began",
            );
        }
    }
    let (mut followers, mut changes) = (Vec::new(), Vec::new());
    let effective_changed = prev_name.as_deref() != Some(&name);
    if effective_changed || conf_name.as_deref() != Some(&name) {
        if effective_changed {
            let links = LinkTargets::build(&graph, false);
            for stream in graph
                .nodes
                .values()
                .filter(|n| routing::stream_direction(n) == Some(dir))
            {
                if stream.prop_eq("application.name", "EasyEffects")
                    || routing::explicit(&graph, stream)?
                {
                    continue;
                }
                if links
                    .lookup(stream.id, dir)?
                    .is_some_and(|n| previous.as_ref().is_some_and(|p| n.id == p.id))
                {
                    routing::movable(&graph, stream)?;
                    followers.push(stream.identity(&graph));
                    changes.extend(routing::route_changes(&graph, stream, node, Mode::Default)?);
                }
            }
            if followers.len() > 512 {
                return fail(
                    "unsupported",
                    "Too many applications to change the default safely",
                );
            }
        }
        changes.push(routing::change(
            &graph,
            0,
            dir.configured_key(),
            Some(("Spa:String:JSON", json!({"name": name}).to_string())),
        )?);
        let mut nodes: Vec<_> = previous
            .iter()
            .filter(|p| p.id != params.identity.id)
            .cloned()
            .collect();
        nodes.extend(followers.iter().cloned());
        let batch = Batch {
            generation: graph.generation.clone(),
            changes,
            nodes,
            target_nodes: vec![params.identity.clone()],
            checks: vec![routing::change(&graph, 0, dir.default_key(), None)?],
        };
        let verify =
            |g: &Graph, batch: &Batch, expected: Option<&Identity>, expected_name: Option<&str>| {
                if let Some(exp) = expected {
                    native::validate_identity(g, exp)?;
                }
                if !batch.confirmed(g) || routing::default_name(g, dir).as_deref() != expected_name
                {
                    return Ok(false);
                }
                let links = LinkTargets::build(g, false);
                for follower in followers.iter().filter(|f| g.nodes.contains_key(&f.id)) {
                    let node = native::validate_identity(g, follower)?;
                    let cur = links.lookup(node.id, dir)?;
                    if cur.is_none_or(|n| expected.is_none_or(|e| !e.matches(n))) {
                        return Ok(false);
                    }
                }
                Ok(true)
            };
        let wait = Duration::from_secs(3);
        let applied = routing::apply_batch(native, &batch, wait, |g| {
            routing::endpoint(g, &params.identity, dir)?;
            verify(g, &batch, Some(&params.identity), Some(&name))
        })
        .await;
        if let Err(error) = applied {
            if error.outcome != "unknown" {
                return Err(error);
            }
            let graph = native.snapshot();
            let cur = routing::default_name(&graph, dir);
            if cur.as_deref() != Some(&name) && cur != prev_name {
                return unknown("Another client selected an audio default; rollback was skipped");
            }
            let links = LinkTargets::build(&graph, false);
            for follower in &followers {
                if let Ok(stream) = native::validate_identity(&graph, follower) {
                    if let Some(tgt) = links.lookup(stream.id, dir).to_unknown()? {
                        let known = params.identity.matches(tgt)
                            || previous.as_ref().is_some_and(|p| p.matches(tgt));
                        if !known {
                            return unknown(
                                "Another client rerouted an application; default rollback was skipped",
                            );
                        }
                    }
                }
            }
            let rollback = batch.rollback(&graph).to_unknown()?;
            let restored = routing::apply_batch(native, &rollback, wait, |g| {
                verify(g, &rollback, previous.as_ref(), prev_name.as_deref())
            })
            .await;
            return if restored.is_ok() {
                fail(
                    "not_applied",
                    "Default device change was not applied; its previous state was restored",
                )
            } else {
                unknown("Default device change could not be confirmed or restored")
            };
        }
    }
    let saved = files::blocking("Could not save audio preferences", false, move || {
        storage.update(Kind::Preferences, |s| {
            s["defaults"][dir.preference()] = json!(name);
            Ok(())
        })
    })
    .await;
    if saved.is_err() {
        return Ok(
            json!({"outcome": "persistence_failed", "message": "Default device changed, but its preference could not be saved"}),
        );
    }
    Ok(json!({"outcome": "applied"}))
}
