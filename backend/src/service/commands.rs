//! Device, routing, output-group, policy, scene, and diagnostics RPC handlers.
use super::state::{bump_rev, enforce_snapshot_budget};
use super::{NoParams, Service};
use crate::files::{self, FileLock};
use crate::groups::{self, Change as GroupChange};
use crate::native::{
    self, AudioPatch, Graph, Handle, Identity, MetadataValue,
    metadata::{self, Batch, Change as MetaChange},
};
use crate::protocol::{OptExt, Request, ResExt, Result, fail, only};
use crate::storage::{self, Kind};
use crate::{defaults, routing};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) const PENDING_GROUP_ERROR: &str =
    "An output group change is pending while the group is in use";
const GROUP_RESTORE_ERROR: &str = "Some output groups could not be restored";

const POLICY_SETTINGS: &[&str] = &[
    "node.features.audio.mono",
    "linking.pause-playback",
    "device.routes.mute-on-alsa-playback-removed",
    "device.routes.mute-on-bluetooth-playback-removed",
    "monitor.alsa.autodetect-hdmi-channels",
    "device.routes.default-sink-volume",
    "device.routes.default-source-volume",
    "node.stream.default-playback-volume",
    "node.stream.default-capture-volume",
    "bluetooth.autoswitch-to-headset-profile",
    "bluetooth.profile-preference",
];

fn policy_valid(key: &str, value: &Value) -> bool {
    if !POLICY_SETTINGS.contains(&key) {
        return false;
    }
    if key.ends_with("-volume") {
        value.as_f64().is_some_and(|v| (0.0..=1.0).contains(&v))
    } else if key == "bluetooth.profile-preference" {
        matches!(value.as_str(), Some("quality" | "latency"))
    } else {
        value.is_boolean()
    }
}

fn policy_current(graph: &Graph, key: &str) -> Option<Value> {
    metadata::value(graph, "schema-sm-settings", key)?;
    let raw = &metadata::value(graph, "sm-settings", key)?.value;
    let value = serde_json::from_str(raw).unwrap_or_else(|_| json!(raw.trim()));
    policy_valid(key, &value).then_some(value)
}

pub(super) fn policy_snapshot(graph: &Graph) -> Value {
    let mut values = serde_json::Map::new();
    if graph.ready && graph.connected && graph.metadata_ids.contains_key("persistent-sm-settings") {
        for &key in POLICY_SETTINGS {
            if let Some(mut v) = policy_current(graph, key) {
                if key.ends_with("-volume") {
                    v = json!(v.as_f64().unwrap().cbrt());
                }
                values.insert(key.into(), v);
            }
        }
    }
    Value::Object(values)
}

pub(super) fn stream_gone(native: &Handle, id: &Identity) -> bool {
    native
        .snapshot()
        .nodes
        .get(&id.id)
        .is_none_or(|n| n.serial != id.serial)
}

fn resolved_levels(
    node: &native::Node,
    volume: Option<f64>,
    balance: Option<f64>,
) -> Result<Vec<f64>> {
    let mut levels = node.audio.volumes.clone();
    if let Some(volume) = volume {
        if levels.is_empty() {
            let count = if !node.audio.channels.is_empty() {
                node.audio.channels.len()
            } else {
                node.prop_u32("audio.channels")
                    .map(|c| c as usize)
                    .unwrap_or(1)
            }
            .clamp(1, 64);
            levels = vec![volume; count];
        } else {
            let peak = levels.iter().copied().fold(0.0, f64::max);
            for v in &mut levels {
                *v = if peak > 0.0 {
                    *v / peak * volume
                } else {
                    volume
                };
            }
        }
    }
    if balance.is_some_and(|b| !node.apply_balance(&mut levels, b)) {
        return fail("unsupported", "Node has no stereo channels");
    }
    Ok(levels)
}

struct Refreshing<'a> {
    service: &'a Service,
    active: bool,
}
impl Drop for Refreshing<'_> {
    fn drop(&mut self) {
        if self.active {
            self.service.update_state(|s| {
                if s["diagnostics"].is_object() {
                    s["diagnostics"]["refreshing"] = json!(false);
                }
            });
        }
    }
}

crate::params!(
    NodeAudio { identity: Identity, patch: AudioPatch },
    NodeLevel { identity: Identity, volume: Option<f64>, balance: Option<f64>, muted: Option<bool> },
    CompatDefault { direction: String, id: u32, name: String, previous: String },
    ProfileSet { identity: Identity, profile: String },
    PortSet { identity: Identity, port: String },
    SceneApply { scene: Value },
    PolicySet { generation: String, key: String, value: Value },
);

impl Service {
    pub(super) async fn profile_request(&self, request: &Request) -> Result<Value> {
        let p: ProfileSet = request.params()?;
        let native = self.native()?;
        self.mutate("profile.set", true, || {
            crate::profiles::select(native, self.storage.as_ref(), p.identity, &p.profile)
        })
        .await
    }

    pub(super) async fn port_request(&self, request: &Request) -> Result<Value> {
        let p: PortSet = request.params()?;
        let native = self.native()?;
        self.mutate("port.set", false, || async {
            native.select_port(p.identity, &p.port).await?;
            Ok(json!({"outcome": "applied"}))
        })
        .await
    }

    pub(super) async fn audio_request(&self, request: &Request) -> Result<Value> {
        let native = self.native()?;
        let (identity, mut patch, volume, balance) = if request.method == "node.audio" {
            let NodeAudio { identity, patch } = request.params()?;
            (identity, patch, None, None)
        } else {
            let NodeLevel {
                identity,
                volume,
                balance,
                muted,
            } = request.params()?;
            if volume.is_some_and(|v| !(0.0..=1.5).contains(&v)) {
                return fail("invalid_params", "Invalid volume");
            }
            if balance.is_some_and(|v| !(-1.0..=1.0).contains(&v)) {
                return fail("invalid_params", "Invalid balance");
            }
            (identity, AudioPatch::mute(muted), volume, balance)
        };
        let _tx = self.transaction().await?;
        let _busy = self.busy("node.audio");
        let _lock = FileLock::mutation().await?;
        let graph = native.snapshot();
        let node = native::validate_identity(&graph, &identity)?;
        if volume.is_some() || balance.is_some() {
            patch.volumes = Some(resolved_levels(node, volume, balance)?);
        }
        if !native::catalog::input_available(&graph, node) {
            return fail(
                "unavailable",
                "The active Bluetooth profile has no microphone",
            );
        }
        let cls = node.class();
        if !cls.starts_with("Audio/") && !cls.starts_with("Stream/") {
            return fail("invalid_target", "Node is not an audio endpoint or stream");
        }
        let ceiling = if matches!(cls, "Audio/Sink" | "Stream/Output/Audio")
            && self.state.borrow()["stores"]["settings"]["outputOverdrive"] != true
        {
            1.0
        } else {
            1.5
        };
        if patch
            .volumes
            .as_ref()
            .is_some_and(|lv| lv.iter().any(|&v| v > ceiling))
        {
            return fail(
                "volume_limit",
                "Requested volume exceeds the configured limit",
            );
        }
        let mut ownership = if routing::stream_direction(node).is_some() && patch.muted.is_some() {
            Some(super::master_mute::StreamMutes::load_async(graph.clone()).await?)
        } else {
            None
        };
        native.patch(identity.clone(), patch).await?;
        if let Some(own) = &mut ownership {
            own.forget_async(&identity)
                .await
                .map_unknown("The stream changed but mute ownership could not be saved")?;
        }
        Ok(json!({"outcome": "applied"}))
    }

    pub(super) async fn scene_request(&self, request: &Request) -> Result<Value> {
        let native = self.native()?;
        self.mutate("transaction", true, || async {
            let _ = self.reload_stores().await;
            let snap = self.state.borrow().clone();
            let overdrive = snap["stores"]["settings"]["outputOverdrive"] == true;
            let rules = snap["stores"]["rules"]
                .is_object()
                .then_some(&snap["stores"]["rules"]);
            let mut group_reconcile = None;
            let res = if request.method == "scene.apply" {
                crate::scenes::apply(
                    native,
                    self.storage.as_ref(),
                    rules,
                    &request.params::<SceneApply>()?.scene,
                    overdrive,
                    &mut group_reconcile,
                )
                .await
            } else {
                crate::scenes::capture(
                    native,
                    rules,
                    &request.params::<storage::SceneName>()?.name,
                    overdrive,
                )
            };
            if let Some(rec) = group_reconcile {
                self.apply_reconcile_state(rec);
            }
            res
        })
        .await
    }

    pub(super) async fn routing_request(&self, request: &Request) -> Result<Value> {
        let native = self.native()?;
        self.mutate(&request.method, true, || async {
            match request.method.as_str() {
                "default.set" => {
                    defaults::select(native, self.storage.as_ref(), request.params()?).await
                }
                "default.compat" => self.compat_default(native, request.params()?).await,
                "rules.delete_app" => self.delete_app_rule(native, request.params()?).await,
                _ => self.route_application(native, request.params()?).await,
            }
        })
        .await
    }

    async fn compat_default(&self, native: &Handle, params: CompatDefault) -> Result<Value> {
        let dir = match params.direction.as_str() {
            "output" => routing::Direction::Playback,
            "input" => routing::Direction::Recording,
            _ => return fail("invalid_params", "Invalid audio direction"),
        };
        if !storage::is_valid_id(&params.name, 160)
            || (!params.previous.is_empty() && !storage::is_valid_id(&params.previous, 160))
        {
            return fail("invalid_params", "Invalid audio endpoint name");
        }
        let graph = native.snapshot();
        let target = graph
            .nodes
            .get(&params.id)
            .or_fail("unavailable", "Audio endpoint disappeared")?;
        if target.name != params.name || !routing::endpoint_available(&graph, target, dir) {
            return fail("conflict", "Audio endpoint changed before selection");
        }
        let current = routing::default_name(&graph, dir);
        if !params.previous.is_empty() && current.as_deref() != Some(&params.previous) {
            return fail("conflict", "The default audio device changed");
        }
        let previous = graph
            .nodes
            .values()
            .find(|n| {
                routing::endpoint_direction(n) == Some(dir)
                    && Some(n.name.as_str()) == current.as_deref()
            })
            .map(|n| n.identity(&graph));
        defaults::select(
            native,
            self.storage.as_ref(),
            defaults::Set {
                identity: target.identity(&graph),
                previous,
            },
        )
        .await
    }

    async fn route_application(&self, native: &Handle, params: routing::Set) -> Result<Value> {
        let graph = native.snapshot();
        let stream = native::validate_identity(&graph, &params.identity)?;
        let app = crate::automation::app(stream);
        let dir = routing::stream_direction(stream)
            .or_fail("invalid_target", "Node is not an application stream")?;
        let target = routing::route_endpoint(&graph, &params.target, dir, params.mode)?
            .name
            .clone();
        let storage = self.store("Application rules are unavailable")?;
        let reader = storage.clone();
        let rules = files::blocking("Could not read application rules", false, move || {
            reader.read(Kind::Rules)
        })
        .await?;
        let matches_app = |r: &Value| r["app"] == app && r["direction"] == dir.name();
        let previous_rule = rules["appRules"]
            .as_array()
            .and_then(|a| a.iter().find(|r| matches_app(r)))
            .cloned();
        let had_pending = rules["pendingDefaultRoutes"]
            .as_array()
            .is_some_and(|a| a.iter().any(matches_app));
        routing::set(native, &params).await?;
        if previous_rule.is_some() || had_pending {
            let post = native.snapshot();
            let has_pinned_siblings = params.mode == routing::Mode::Default
                && previous_rule.is_some()
                && post.nodes.values().any(|n| {
                    n.id != params.identity.id
                        && routing::stream_direction(n) == Some(dir)
                        && !n.serial.is_empty()
                        && crate::automation::app(n) == app
                        && routing::explicit(&post, n).unwrap_or(false)
                });
            let saved = files::blocking("Could not update application rule", false, move || {
                storage.update(Kind::Rules, |store| {
                    if let Some(prev) = previous_rule {
                        let rules = store["appRules"].as_array_mut().unwrap();
                        let same = |r: &Value| r["app"] == app && r["direction"] == dir.name();
                        if let Some(rule) = rules.iter_mut().find(|r| same(r)) {
                            if *rule != prev {
                                return fail("conflict", "Application rule changed during routing");
                            }
                            if params.mode == routing::Mode::Default {
                                rules.retain(|r| !same(r));
                            } else {
                                rule["target"] = json!(target);
                            }
                        }
                    }
                    storage::set_pending_default(store, &app, dir.name(), has_pinned_siblings);
                    Ok(())
                })
            })
            .await;
            if saved.is_err() {
                return Ok(json!({
                    "outcome": "persistence_failed",
                    "message": "Application route changed, but its saved rule could not be updated"
                }));
            }
        }
        Ok(json!({"outcome": "applied"}))
    }

    async fn delete_app_rule(&self, native: &Handle, params: storage::DeleteRule) -> Result<Value> {
        let app = storage::clean_label(&params.app, 120).to_ascii_lowercase();
        let dir = match params.direction.as_str() {
            "playback" if !app.is_empty() => routing::Direction::Playback,
            "recording" if !app.is_empty() => routing::Direction::Recording,
            _ => return fail("invalid_params", "Invalid audio configuration change"),
        };
        let storage = self.store("Application rules are unavailable")?;
        let (app_del, writer) = (app.clone(), storage.clone());
        let (_, had_rule) =
            files::blocking("Store operation stopped unexpectedly", true, move || {
                writer.delete_app_rule(&app_del, dir.name())
            })
            .await?;
        let graph = native.snapshot();
        if graph.ready && graph.connected {
            let default_target = routing::default_name(&graph, dir).and_then(|name| {
                only(graph.nodes.values().filter(|n| n.name == name))
                    .filter(|n| routing::endpoint_available(&graph, n, dir) && !n.serial.is_empty())
                    .map(|t| t.identity(&graph))
            });
            let streams: Vec<_> = graph
                .nodes
                .values()
                .filter(|n| {
                    routing::stream_direction(n) == Some(dir)
                        && !n.serial.is_empty()
                        && crate::automation::app(n) == app
                })
                .map(|n| n.identity(&graph))
                .collect();
            if let Some(target) = default_target.filter(|_| !streams.is_empty()) {
                let (mut cleared_any, mut all_cleared) = (false, true);
                for stream in streams {
                    let set = routing::Set {
                        identity: stream.clone(),
                        target: target.clone(),
                        mode: routing::Mode::Default,
                    };
                    match routing::set(native, &set).await {
                        Ok(()) => cleared_any = true,
                        Err(e) if e.code == "stale_node" && stream_gone(native, &stream) => (),
                        Err(_) => all_cleared = false,
                    }
                }
                if cleared_any && all_cleared && had_rule {
                    let _ =
                        files::blocking("Store operation stopped unexpectedly", false, move || {
                            storage.update(Kind::Rules, |s| {
                                storage::set_pending_default(s, &app, dir.name(), false);
                                Ok(())
                            })
                        })
                        .await;
                }
            }
        }
        Ok(json!({"outcome": "applied"}))
    }

    pub(super) fn apply_reconcile_state(&self, result: Result<Value>) {
        match result {
            Ok(value) => {
                let pending = value
                    .get("pendingGroups")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let has_pending = pending.as_array().is_some_and(|i| !i.is_empty());
                let failed = value["failed"] == true;
                self.update_state(|s| {
                    s["pendingGroups"] = pending;
                    if failed {
                        s["automationError"] = json!(GROUP_RESTORE_ERROR);
                    } else if has_pending {
                        s["automationError"] = json!(PENDING_GROUP_ERROR);
                    } else if s["automationError"] == PENDING_GROUP_ERROR
                        || s["automationError"] == GROUP_RESTORE_ERROR
                    {
                        s["automationError"] = json!("");
                    }
                });
            }
            Err(_) => self.update_state(|s| s["automationError"] = json!(GROUP_RESTORE_ERROR)),
        }
    }

    pub(super) fn clear_pending_groups(&self) {
        if !self
            .state
            .borrow()
            .get("pendingGroups")
            .and_then(Value::as_array)
            .is_some_and(|i| !i.is_empty())
        {
            return;
        }
        self.update_state(|s| {
            s["pendingGroups"] = json!([]);
            if s["automationError"] == PENDING_GROUP_ERROR {
                s["automationError"] = json!("");
            }
        });
    }

    pub(super) async fn group_request(&self, request: &Request) -> Result<Value> {
        let change = match request.method.as_str() {
            "groups.create" => GroupChange::Create(request.params()?),
            "groups.update" => GroupChange::Update(request.params()?),
            "groups.delete" => GroupChange::Delete(request.params()?),
            _ => return fail("method_not_found", "Unknown output group operation"),
        };
        self.mutate(&request.method, true, || async {
            let result = self.change_groups(change).await;
            if let Some(id) = result.as_ref().ok().and_then(|v| v["id"].as_str()) {
                self.update_state(|s| {
                    let cleared = s["pendingGroups"].as_array_mut().is_some_and(|p| {
                        let before = p.len();
                        p.retain(|item| item != id);
                        before != p.len() && p.is_empty()
                    });
                    if cleared && s["automationError"] == PENDING_GROUP_ERROR {
                        s["automationError"] = json!("");
                    }
                });
            }
            result
        })
        .await
    }

    pub(super) async fn change_groups(&self, change: GroupChange) -> Result<Value> {
        let (native, storage) = (
            self.native()?.clone(),
            self.store("Audio rules are unavailable")?,
        );
        files::blocking(
            "Output group verification did not finish",
            true,
            move || groups::apply(&native, &storage, change),
        )
        .await
    }

    pub(super) async fn policy_request(&self, request: &Request) -> Result<Value> {
        let params: PolicySet = request.params()?;
        if !policy_valid(&params.key, &params.value) {
            return fail("invalid_params", "Invalid audio policy or value");
        }
        let native = self.native()?;
        let _tx = self.transaction().await?;
        let _lock = FileLock::mutation().await?;
        let _settings_lock = FileLock::settings().await?;
        let graph = native.snapshot();
        if !graph.ready || graph.generation != params.generation {
            return fail(
                "stale_graph",
                "Audio graph changed before the setting change",
            );
        }
        policy_current(&graph, &params.key)
            .or_fail("unsupported", "This audio policy is unavailable")?;
        let value = if params.key.ends_with("-volume") {
            json!(params.value.as_f64().unwrap().powi(3))
        } else {
            params.value
        };
        let after = MetadataValue {
            subject: 0,
            key: params.key.clone(),
            type_: "Spa:String:JSON".into(),
            value: value.to_string(),
        };
        let changes = ["sm-settings", "persistent-sm-settings"]
            .into_iter()
            .map(|store| {
                let id = *graph
                    .metadata_ids
                    .get(store)
                    .or_fail("unsupported", "Saved audio settings are unavailable")?;
                Ok(MetaChange {
                    store,
                    id,
                    subject: 0,
                    key: params.key.clone(),
                    before: metadata::value(&graph, store, &params.key).cloned(),
                    after: Some(after.clone()),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let batch = Batch {
            generation: params.generation,
            changes,
            nodes: vec![],
            target_nodes: vec![],
            checks: vec![],
        };
        if batch.confirmed(&graph) {
            return Ok(json!({"outcome": "applied"}));
        }
        let _busy = self.busy("transaction");
        if let Err(error) = native.metadata(batch.clone()).await {
            if error.outcome != "unknown" {
                return Err(error);
            }
            let rollback = batch
                .rollback(&native.snapshot())
                .map_unknown("Audio settings changed during the operation; rollback was skipped")?;
            native
                .metadata(rollback)
                .await
                .map_unknown("Audio setting could not be confirmed or restored")?;
            return fail(
                "not_applied",
                "Audio setting was not applied; its previous value was restored",
            );
        }
        Ok(json!({"outcome": "applied"}))
    }

    pub(super) async fn refresh_diagnostics(&self, request: &Request) -> Result<Value> {
        request.params::<NoParams>()?;
        let mut sample = tokio::time::timeout(Duration::from_secs(10), self.diagnostics.lock())
            .await
            .map_fail("busy", "Diagnostics refresh is already running")?;
        if sample
            .as_ref()
            .is_some_and(|s| s.elapsed() < Duration::from_secs(5))
        {
            return Ok(json!({"cached": true}));
        }
        self.update_state(|s| {
            if !s["diagnostics"].is_object() {
                s["diagnostics"] = json!({"revision": "0"});
            }
            s["diagnostics"]["refreshing"] = json!(true);
        });
        let mut guard = Refreshing {
            service: self,
            active: true,
        };
        let snapshot = match &self.native {
            Some(native) => crate::diagnostics::collect(native).await,
            None => fail("diagnostics_failed", "The audio graph is unavailable"),
        };
        let result = snapshot.as_ref().map(|_| ()).map_err(Clone::clone);
        guard.active = false;
        self.update_state(|s| {
            let report = &mut s["diagnostics"];
            bump_rev(report, "revision");
            report["refreshing"] = json!(false);
            match snapshot {
                Ok(snap) => {
                    report["snapshot"] = snap;
                    report["error"] = json!("");
                }
                Err(err) => report["error"] = json!(err.message),
            }
            enforce_snapshot_budget(s);
        });
        *sample = result.is_ok().then(Instant::now);
        result.map(|()| json!({"cached": false}))
    }

    pub(super) async fn copy_diagnostics(&self, request: &Request) -> Result<Value> {
        self.refresh_diagnostics(request).await?;
        let snapshot = self.state.borrow()["diagnostics"]["snapshot"].clone();
        crate::diagnostics::copy(&snapshot).await?;
        Ok(json!({"copied": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_success_preserves_unrelated_automation_error() {
        let service = Service::new().unwrap();
        service.update_state(|s| {
            s["automationError"] = json!("An application rule could not be applied");
        });
        service.apply_reconcile_state(Ok(json!({"pendingGroups": [], "failed": false})));
        assert_eq!(
            service.state.borrow()["automationError"],
            "An application rule could not be applied"
        );
        service.update_state(|s| {
            s["automationError"] = json!(PENDING_GROUP_ERROR);
        });
        service.apply_reconcile_state(Ok(json!({"pendingGroups": [], "failed": false})));
        assert_eq!(service.state.borrow()["automationError"], "");
    }

    #[test]
    fn resolved_levels_handles_virtual_inputs_with_and_without_initial_volumes() {
        let mut node = native::Node {
            id: 55,
            serial: "550".into(),
            name: "easyeffects_source".into(),
            state: "Idle".into(),
            properties: [("media.class".into(), "Audio/Source/Virtual".into())].into(),
            ..native::Node::default()
        };
        // Empty initial volumes falls back to mono when no channel metadata exists.
        assert_eq!(resolved_levels(&node, Some(0.6), None).unwrap(), vec![0.6]);

        // Empty initial volumes uses audio.channels property when present.
        node.properties.insert("audio.channels".into(), "2".into());
        assert_eq!(
            resolved_levels(&node, Some(0.6), None).unwrap(),
            vec![0.6, 0.6]
        );

        // Empty initial volumes prefers explicit SPA channel map count.
        node.audio.channels = vec![3, 4, 5];
        assert_eq!(
            resolved_levels(&node, Some(0.5), None).unwrap(),
            vec![0.5, 0.5, 0.5]
        );

        // Existing channel volumes preserve balance when scaling and accept stereo balance.
        node.audio.channels = vec![3, 4];
        node.audio.volumes = vec![0.4, 0.8];
        let scaled = resolved_levels(&node, Some(0.5), None).unwrap();
        assert!((scaled[0] - 0.25).abs() < 1e-9);
        assert!((scaled[1] - 0.5).abs() < 1e-9);

        let balanced = resolved_levels(&node, None, Some(0.5)).unwrap();
        assert!((balanced[0] - 0.4).abs() < 1e-9);
        assert!((balanced[1] - 0.8).abs() < 1e-9);

        // Mono virtual input rejects balance changes.
        node.audio.channels = vec![2];
        node.audio.volumes = vec![0.8];
        assert!(resolved_levels(&node, None, Some(0.25)).is_err());
    }
}
