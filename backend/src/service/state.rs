//! Snapshot publication and persisted-store observation.
use super::Service;
use crate::files::{self, FileLock};
use crate::native::{self, REV_CATALOG, REV_DEVICES, REV_LINKS, REV_METADATA};
use crate::protocol::{
    self, MAX_FRAME_BYTES, MAX_SNAPSHOT_BYTES, OptExt, Request, ResExt, Response, Result, fail,
};
use crate::storage::{self, Kind};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

fn catalog_fingerprint(graph: &native::Graph) -> u64 {
    let mut h = DefaultHasher::new();
    (&graph.generation, graph.ready, graph.nodes.len()).hash(&mut h);
    for n in graph.nodes.values() {
        (n.id, &n.serial, &n.properties, !n.state.is_empty()).hash(&mut h);
    }
    graph.devices.len().hash(&mut h);
    for d in graph.devices.values() {
        (d.id, d.revision, d.catalog_ready, &d.properties).hash(&mut h);
    }
    graph.metadata.len().hash(&mut h);
    for (name, entries) in &graph.metadata {
        (name, entries.len()).hash(&mut h);
        for (k, v) in entries {
            (k, v.subject, &v.key, &v.value, &v.type_).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn bump_rev(target: &mut Value, key: &str) {
    let next = target[key]
        .as_str()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    target[key] = json!(next.to_string());
}

pub(super) fn enforce_snapshot_budget(state: &mut Value) {
    if protocol::encode(state).is_ok_and(|s| s.len() <= MAX_SNAPSHOT_BYTES) {
        return;
    }
    if let Some(r) = state.get_mut("diagnostics").and_then(Value::as_object_mut) {
        r.insert("snapshot".into(), Value::Null);
        r.insert(
            "error".into(),
            json!("Diagnostics snapshot omitted because total state exceeded the transfer limit"),
        );
    }
    if protocol::encode(state).is_ok_and(|s| s.len() <= MAX_SNAPSHOT_BYTES) {
        return;
    }
    for kind in [Kind::Scenes, Kind::Rules, Kind::Preferences] {
        let key = kind.key();
        if let Some(stores) = state.get_mut("stores").and_then(Value::as_object_mut) {
            stores.insert(key.into(), storage::normalize(kind, &json!({})));
        }
        if let Some(errors) = state.get_mut("storeErrors").and_then(Value::as_object_mut) {
            errors.insert(
                key.into(),
                json!(crate::protocol::Failure::new(
                    "snapshot_too_large",
                    "Audio configuration omitted because total state exceeded the transfer limit",
                )),
            );
        }
        if protocol::encode(state).is_ok_and(|s| s.len() <= MAX_SNAPSHOT_BYTES) {
            return;
        }
    }
}

impl Service {
    pub(super) fn update_state(&self, change: impl FnOnce(&mut Value)) {
        self.state.send_modify(|state| {
            let value = Arc::make_mut(state);
            change(value);
            bump_rev(value, "revision");
        });
    }

    pub(super) fn publish_graph(&self, graph: &native::Graph) {
        let tracked = graph.revs[REV_CATALOG] != 0;
        let fallback_fp = (!tracked).then(|| catalog_fingerprint(graph));
        // Keep the revision cache and the watch snapshot in publication order.
        let mut cat = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
        if graph.sequence != 0 && graph.sequence <= cat.last_sequence {
            return;
        }
        let same = cat.initialized
            && cat.generation == graph.generation
            && cat.ready == graph.ready
            && cat.connected == graph.connected;
        let changed = if let Some(fp) = fallback_fp {
            [!cat.initialized || cat.fingerprint != fp, true, true, true]
        } else {
            std::array::from_fn(|i| !same || cat.revs[i] != graph.revs[i])
        };
        let links = changed[REV_LINKS].then(|| json!(graph.links.values().collect::<Vec<_>>()));
        // Build expensive fields outside the watch lock.
        let routes = (changed[REV_CATALOG]
            || links
                .as_ref()
                .is_some_and(|l| tracked || self.state.borrow()["links"] != *l))
        .then(|| {
            (
                crate::routing::snapshot(graph),
                crate::outputs::snapshot(graph),
            )
        });
        let virtual_inputs = routes
            .is_none()
            .then(|| crate::outputs::virtual_inputs_snapshot(graph));
        let mut fields = Vec::with_capacity(16);
        if changed[REV_CATALOG] {
            let (profiles, ports) = native::catalog::snapshot(graph);
            fields.extend([
                ("profiles", profiles),
                ("ports", ports),
                ("inputLoopbacks", native::catalog::input_loopbacks(graph)),
                (
                    "recordingRouteLoopbacks",
                    native::catalog::recording_route_loopbacks(graph),
                ),
                ("pcmDevices", crate::pcm::snapshot(graph)),
            ]);
        }
        fields.extend([
            ("connected", json!(graph.connected)),
            ("graphReady", json!(graph.ready)),
            ("catalogReady", json!(native::catalog::ready(graph))),
            ("generation", json!(graph.generation)),
            ("error", json!(graph.error)),
            ("master", crate::outputs::master_snapshot(graph)),
            ("nodes", json!(graph.nodes.values().collect::<Vec<_>>())),
        ]);
        if changed[REV_DEVICES] {
            fields.push(("devices", json!(graph.devices.values().collect::<Vec<_>>())));
        }
        if let Some(links) = links {
            fields.push(("links", links));
        }
        if changed[REV_METADATA] {
            fields.push(("metadata", json!(graph.metadata)));
            fields.push(("policies", super::commands::policy_snapshot(graph)));
        }
        #[cfg(test)]
        tests::BEFORE_GRAPH_COMMIT.with(|before_commit| {
            if let Some(before_commit) = before_commit.take() {
                before_commit();
            }
        });
        self.update_state(|state| {
            if let Some((routes, outputs)) = routes {
                state["routes"] = routes;
                state["outputs"] = outputs;
            } else if let (Some(outputs), Some(virtual_inputs)) = (
                state.get_mut("outputs").and_then(Value::as_object_mut),
                virtual_inputs,
            ) {
                outputs.insert("virtualInputs".into(), virtual_inputs);
            }
            if changed[REV_CATALOG] {
                bump_rev(state, "catalogRevision");
            }
            for (key, value) in fields {
                state[key] = value;
            }
        });
        if graph.sequence != 0 {
            cat.last_sequence = graph.sequence;
        }
        if let Some(fp) = fallback_fp {
            cat.fingerprint = fp;
        }
        cat.initialized = true;
        cat.generation.clone_from(&graph.generation);
        cat.ready = graph.ready;
        cat.connected = graph.connected;
        cat.revs = graph.revs;
    }

    pub(super) async fn reload_stores(&self) -> Result<()> {
        let Some(storage) = self.storage.clone() else {
            return Ok(());
        };
        let _sync = self.store_sync.lock().await;
        let stores = tokio::task::spawn_blocking(move || {
            Kind::ALL.map(|k| {
                (
                    k,
                    storage.read(k).map(|doc| storage::snapshot_view(k, &doc)),
                )
            })
        })
        .await
        .map_fail("internal_error", "Store reader stopped")?;
        self.state.send_if_modified(|state| {
            let docs = &state["stores"];
            let errors = &state["storeErrors"];
            if docs.is_object()
                && errors.is_object()
                && stores.iter().all(|(kind, res)| {
                    let key = kind.key();
                    match res {
                        Ok(v) => docs.get(key) == Some(v) && errors.get(key).is_none(),
                        Err(e) => docs.get(key).is_some() && errors.get(key) == Some(&json!(e)),
                    }
                })
            {
                return false;
            }
            let value = Arc::make_mut(state);
            for k in ["stores", "storeErrors"] {
                if !value[k].is_object() {
                    value[k] = json!({});
                }
            }
            for (kind, res) in stores {
                let key = kind.key();
                match res {
                    Ok(doc) => {
                        value["stores"][key] = doc;
                        value["storeErrors"]
                            .as_object_mut()
                            .unwrap()
                            .shift_remove(key);
                    }
                    Err(err) => {
                        if value["stores"].get(key).is_none() {
                            value["stores"][key] = storage::normalize(kind, &json!({}));
                        }
                        value["storeErrors"][key] = json!(err);
                    }
                }
            }
            enforce_snapshot_budget(value);
            bump_rev(value, "revision");
            true
        });
        Ok(())
    }

    fn set_store_watch_error(&self, next: Value) {
        self.state.send_if_modified(|state| {
            if state.get("storeWatchError") == Some(&next) {
                return false;
            }
            let value = Arc::make_mut(state);
            value["storeWatchError"] = next;
            bump_rev(value, "revision");
            true
        });
    }

    pub(super) fn watch_stores(self: &Arc<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            while !*shutdown.borrow() {
                let s = storage.clone();
                let watcher = files::blocking("Store watcher stopped", false, move || {
                    let paths = Kind::ALL
                        .into_iter()
                        .map(|k| s.path(k))
                        .collect::<Result<Vec<_>>>()?;
                    crate::file_watch::Watcher::new(&paths).map_err(Into::into)
                })
                .await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                // Watches precede the read so replacement during startup is observed.
                let _ = service.reload_stores().await;
                service.set_store_watch_error(
                    watcher.as_ref().err().map_or(Value::Null, |e| json!(e)),
                );
                drop(service);
                if let Ok(watcher) = watcher {
                    loop {
                        let ev = tokio::select! {
                            _ = shutdown.changed() => return,
                            r = watcher.changed() => r,
                        };
                        if ev.is_err() {
                            break;
                        }
                        tokio::select! {
                            _ = shutdown.changed() => return,
                            _ = tokio::time::sleep(Duration::from_millis(40)) => (),
                        }
                        let Some(service) = weak.upgrade() else {
                            return;
                        };
                        let _ = service.reload_stores().await;
                    }
                }
                if weak.strong_count() == 0 || *shutdown.borrow() {
                    return;
                }
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => (),
                }
            }
        });
    }

    pub(super) async fn store_request(&self, request: &Request) -> Result<Value> {
        let storage = self
            .storage
            .clone()
            .or_fail("unavailable", "Stores are unavailable")?;
        let run = || {
            let (cmd, store) = (request.clone(), storage.clone());
            files::blocking("Store operation stopped unexpectedly", true, move || {
                store.handle(&cmd)
            })
        };
        if request.method == "store.read" {
            let value = run()
                .await?
                .or_fail("method_not_found", "Unknown store method")?;
            if protocol::encode(&Response::new(Some(&request.id), Ok(value.clone())))?.len() + 1
                > MAX_FRAME_BYTES
            {
                return fail(
                    "response_too_large",
                    "Audio store is too large for one reply; use state.subscribe",
                );
            }
            return Ok(value);
        }
        let forgetting = request.method == "devices.forget";
        let _tx = self.transaction().await?;
        let _external = if forgetting {
            Some(FileLock::mutation().await?)
        } else {
            None
        };
        let _busy = self.busy("transaction");
        let result = run().await;
        self.reload_stores().await?;
        if forgetting && result.is_ok() {
            if let Some(native) = self.native.clone() {
                if let Ok(rec) = tokio::task::spawn_blocking(move || {
                    crate::groups::apply(&native, &storage, crate::groups::Change::Reconcile)
                })
                .await
                {
                    self.apply_reconcile_state(rec);
                }
            }
        }
        result?.or_fail("method_not_found", "Unknown store method")?;
        Ok(json!({"outcome": "applied"}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Service;
    use crate::native::{Graph, Link, REV_LINKS};
    use serde_json::json;
    use std::cell::Cell;
    use std::sync::{TryLockError, mpsc};

    thread_local! {
        pub(super) static BEFORE_GRAPH_COMMIT: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    }

    #[test]
    fn publish_graph_ignores_older_sequence_snapshots() {
        let service = Service::new().unwrap();
        let newer = Graph {
            sequence: 5,
            connected: true,
            ready: true,
            generation: "gen-1".into(),
            ..Graph::default()
        };
        let older = Graph {
            sequence: 4,
            connected: false,
            ready: false,
            generation: "gen-0".into(),
            ..Graph::default()
        };
        service.publish_graph(&newer);
        service.publish_graph(&older);
        let state = service.state.borrow().clone();
        assert_eq!(state["connected"], true);
        assert_eq!(state["generation"], "gen-1");
    }

    #[test]
    fn publish_graph_serializes_concurrent_link_updates() {
        let service = Service::new().unwrap();
        let mut older = Graph {
            sequence: 1,
            connected: true,
            ready: true,
            generation: "gen-links".into(),
            revs: [1, 1, 1, 1],
            ..Graph::default()
        };
        older.links.insert(
            1,
            Link {
                id: 1,
                output_node: 10,
                input_node: 20,
                state: "Active".into(),
            },
        );
        let mut newer = older.clone();
        newer.sequence += 1;
        newer.revs[REV_LINKS] += 1;
        newer.links.clear();

        let (staged, staging) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        std::thread::scope(|scope| {
            let service = &service;
            scope.spawn(move || {
                BEFORE_GRAPH_COMMIT.set(Some(Box::new(move || {
                    staged.send(()).unwrap();
                    paused.recv().unwrap();
                })));
                service.publish_graph(&older);
            });
            staging.recv().unwrap();
            let locked = matches!(service.catalog.try_lock(), Err(TryLockError::WouldBlock));
            scope.spawn(|| service.publish_graph(&newer));
            resume.send(()).unwrap();
            assert!(locked, "Catalog lock was released before the watch commit");
        });
        assert_eq!(service.state.borrow()["links"], json!([]));

        // A later snapshot with the same link revision must retain the removal.
        newer.sequence += 1;
        service.publish_graph(&newer);
        assert_eq!(service.state.borrow()["links"], json!([]));
    }

    #[test]
    fn publish_graph_updates_virtual_inputs_on_props_only_changes() {
        use crate::native::Node;
        use std::collections::BTreeMap;

        let service = Service::new().unwrap();
        let mut graph = Graph {
            sequence: 1,
            connected: true,
            ready: true,
            generation: "gen-virt".into(),
            revs: [1, 1, 1, 1],
            ..Graph::default()
        };
        graph.nodes.insert(
            55,
            Node {
                id: 55,
                serial: "550".into(),
                name: "easyeffects_source".into(),
                state: "Idle".into(),
                properties: BTreeMap::from([("media.class".into(), "Audio/Source/Virtual".into())]),
                ..Node::default()
            },
        );
        service.publish_graph(&graph);
        assert_eq!(
            service.state.borrow()["outputs"]["virtualInputs"],
            serde_json::json!({})
        );

        // Props arrive without bumping catalog or link revisions.
        graph.sequence = 2;
        let node = graph.nodes.get_mut(&55).unwrap();
        node.audio.volumes = vec![0.65, 0.65];
        node.audio.channels = vec![3, 4];
        node.audio.muted = Some(false);
        service.publish_graph(&graph);
        let state = service.state.borrow().clone();
        assert_eq!(state["outputs"]["virtualInputs"]["55"]["volume"], 0.65);
        assert_eq!(state["outputs"]["virtualInputs"]["55"]["muted"], false);
        assert_eq!(state["outputs"]["virtualInputs"]["55"]["channelCount"], 2);

        // Subsequent volume/mute update also propagates without catalog rebuild.
        graph.sequence = 3;
        let node = graph.nodes.get_mut(&55).unwrap();
        node.audio.volumes = vec![0.3, 0.3];
        node.audio.muted = Some(true);
        service.publish_graph(&graph);
        let state = service.state.borrow().clone();
        assert_eq!(state["outputs"]["virtualInputs"]["55"]["volume"], 0.3);
        assert_eq!(state["outputs"]["virtualInputs"]["55"]["muted"], true);
    }

    #[test]
    fn publish_graph_republishes_policies_when_graph_becomes_ready() {
        use crate::native::MetadataValue;
        use std::collections::BTreeMap;

        let service = Service::new().unwrap();
        let entry = |key: &str, value: &str| {
            (
                format!("0:{key}"),
                MetadataValue {
                    subject: 0,
                    key: key.into(),
                    value: value.into(),
                    type_: "Spa:String:JSON".into(),
                },
            )
        };
        let mut graph = Graph {
            sequence: 1,
            connected: true,
            ready: false,
            generation: "gen-policy".into(),
            revs: [1, 1, 1, 1],
            metadata_ids: BTreeMap::from([
                ("schema-sm-settings".into(), 10),
                ("sm-settings".into(), 11),
                ("persistent-sm-settings".into(), 12),
            ]),
            metadata: BTreeMap::from([
                (
                    "schema-sm-settings".into(),
                    BTreeMap::from([entry("node.features.audio.mono", "{}")]),
                ),
                (
                    "sm-settings".into(),
                    BTreeMap::from([entry("node.features.audio.mono", "false")]),
                ),
                ("persistent-sm-settings".into(), BTreeMap::new()),
            ]),
            ..Graph::default()
        };
        service.publish_graph(&graph);
        assert_eq!(service.state.borrow()["policies"], serde_json::json!({}));

        // Graph becomes ready later without another metadata revision bump.
        graph.sequence = 2;
        graph.ready = true;
        graph.revs[0] = 2;
        service.publish_graph(&graph);
        assert_eq!(
            service.state.borrow()["policies"]["node.features.audio.mono"],
            serde_json::json!(false)
        );
    }
}
