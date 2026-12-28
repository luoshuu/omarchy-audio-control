//! Whole-scene orchestration. The caller holds both the service transaction
//! barrier and the companion-compatible lock until verification completes.
use crate::files;
use crate::groups::{self, Change};
use crate::native::{self, AudioPatch, Graph, Handle, Node};
use crate::protocol::{Failure, OptExt, ResExt, Result, fail, only, unknown};
use crate::routing::{self, Direction};
use crate::storage::{self, Storage, normalize_scene};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

enum StepOutcome {
    Applied,
    Restored,
    Skipped,
    PersistenceFailed,
}

fn eligible(node: &Node, direction: &str) -> bool {
    let name = node.name.to_ascii_lowercase();
    let dir_ok = if direction == "output" {
        node.class() == "Audio/Sink" && !node.state.is_empty() && !node.is_fallback_output()
    } else {
        routing::endpoint_direction(node) == Some(Direction::Recording)
    };
    dir_ok
        && !node.serial.is_empty()
        && !node.audio.volumes.is_empty()
        && name != "quickshell"
        && !node.is_monitor_endpoint()
        && ![
            "omarchy_audio_test",
            "omarchy_speaker_tuning",
            "omarchy_audio_group_",
            "output.omarchy_audio_group_",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        && !node.prop_eq("application.id", "ssupt.audio-control")
}
fn resolve<'a>(graph: &'a Graph, direction: &str, name: &str) -> Option<&'a Node> {
    graph.ready.then(|| {
        only(graph.nodes.values().filter(|n| {
            n.name == name && eligible(n, direction) && native::catalog::input_available(graph, n)
        }))
    })?
}
fn physical_group_member(node: &Node) -> bool {
    routing::endpoint_direction(node) == Some(Direction::Playback)
        && !storage::group_sink(&node.name)
        && groups::physical_props(
            node.prop("application.id"),
            node.prop("node.virtual"),
            node.prop("device.class"),
            node.prop("factory.name"),
        )
}
fn group_members_ready(graph: &Graph, id: &str, sink_name: &str, rules: Option<&Value>) -> bool {
    let Some(members) = rules
        .and_then(|r| r["outputGroups"].as_array())
        .and_then(|gs| gs.iter().find(|g| g["id"] == id && g["sink"] == sink_name))
        .and_then(|g| g["members"].as_array())
        .filter(|m| m.len() >= 2)
    else {
        return false;
    };
    members.iter().all(|member| {
        member.as_str().is_some_and(|name| {
            only(
                graph
                    .nodes
                    .values()
                    .filter(|n| n.name == name && physical_group_member(n)),
            )
            .is_some()
        })
    })
}
fn owned_group_available(graph: &Graph, node: &Node, rules: Option<&Value>) -> bool {
    let Some(id) = node
        .name
        .strip_prefix("omarchy_audio_group_")
        .filter(|id| storage::group_id(id))
    else {
        return false;
    };
    let desc = node
        .prop("node.description")
        .or_else(|| node.prop("device.description"));
    groups::owned_group_props(
        id,
        node.prop("application.id"),
        node.prop("omarchy.audio.group.id"),
        node.prop("node.virtual"),
        desc,
    ) && group_members_ready(graph, id, &node.name, rules)
}
fn resolve_default<'a>(
    graph: &'a Graph,
    direction: &str,
    name: &str,
    rules: Option<&Value>,
) -> Option<&'a Node> {
    if !graph.ready || !graph.connected || name.is_empty() {
        return None;
    }
    let dir = match direction {
        "output" => Direction::Playback,
        "input" => Direction::Recording,
        _ => return None,
    };
    let node = only(graph.nodes.values().filter(|n| n.name == name))?;
    routing::endpoint(graph, &node.identity(graph), dir).ok()?;
    if storage::group_sink(&node.name) && !owned_group_available(graph, node, rules) {
        return None;
    }
    Some(node)
}
fn close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.015)
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn capture_device(graph: &Graph, node: &Node, overdrive: bool) -> Option<Value> {
    let (direction, muted) = if node.class() == "Audio/Sink" {
        ("output", false)
    } else {
        ("input", node.audio.muted?)
    };
    if resolve(graph, direction, &node.name)?.id != node.id {
        return None;
    }
    let balance = node
        .stereo()
        .map(|(l, r)| {
            let (l, r) = (node.audio.volumes[l], node.audio.volumes[r]);
            if l.max(r) == 0.0 {
                0.0
            } else {
                (r - l) / l.max(r)
            }
        })
        .unwrap_or(0.0);
    let limit = if direction == "output" && !overdrive {
        1.0
    } else {
        1.5
    };
    let peak = node.audio.volumes.iter().copied().fold(0.0_f64, f64::max);
    Some(json!({
        "name": node.name, "direction": direction, "volume": peak.min(limit),
        "muted": muted, "balance": balance
    }))
}

pub fn capture(
    native: &Handle,
    rules: Option<&Value>,
    name: &str,
    overdrive: bool,
) -> Result<Value> {
    let graph = native.snapshot();
    if !native::catalog::ready(&graph) {
        return fail("busy", "Audio device information is updating");
    }
    let (profiles, ports) = native::catalog::snapshot(&graph);
    let devices: Vec<_> = graph
        .nodes
        .values()
        .filter_map(|n| capture_device(&graph, n, overdrive))
        .take(64)
        .collect();
    let ports: Vec<_> = ports
        .as_array()
        .or_fail("capture_failed", "Invalid port list")?
        .iter()
        .map(|p| json!({"direction": p["direction"], "endpoint": p["endpoint"], "value": p["activePort"]}))
        .collect();
    let profiles: Vec<_> = profiles
        .as_array()
        .or_fail("capture_failed", "Invalid profile list")?
        .iter()
        .map(|p| json!({"card": p["name"], "profile": p["activeProfile"]}))
        .collect();
    let mut defaults = json!({});
    for (dir_name, dir) in [
        ("output", Direction::Playback),
        ("input", Direction::Recording),
    ] {
        let def = routing::default_name(&graph, dir).unwrap_or_default();
        defaults[dir_name] = json!(
            if resolve_default(&graph, dir_name, &def, rules).is_some() {
                def
            } else {
                String::new()
            }
        );
    }
    normalize_scene(&json!({"name": name, "defaults": defaults, "devices": devices, "ports": ports, "profiles": profiles}))
        .or_fail("invalid_params", "A scene name is required")
}

pub async fn apply(
    native: &Handle,
    storage: Option<&Storage>,
    rules: Option<&Value>,
    raw: &Value,
    overdrive: bool,
    group_reconcile: &mut Option<Result<Value>>,
) -> Result<Value> {
    let scene = normalize_scene(raw).or_fail("invalid_params", "Invalid scene")?;
    let (mut applied, mut skipped, mut errors) = (0u32, Vec::new(), Vec::new());
    let mut outcome = "applied";
    let started = Instant::now();
    let defaults =
        ["output", "input"].map(|d| json!({"direction": d, "name": scene["defaults"][d]}));
    'scene: for (domain, name_key) in [
        ("profiles", "card"),
        ("ports", "endpoint"),
        ("devices", "name"),
        ("defaults", "name"),
    ] {
        let steps = scene[domain]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&defaults);
        for step in steps {
            if started.elapsed() > Duration::from_secs(75) {
                errors.push("Scene deadline reached; remaining steps were not started".into());
                break 'scene;
            }
            let name = text(step, name_key);
            if name.is_empty() {
                continue;
            }
            let skip_unavail = |e: Failure| {
                if e.code == "unavailable" {
                    Ok(StepOutcome::Skipped)
                } else {
                    Err(e)
                }
            };
            let outcome_of = |v: Value| {
                if v["outcome"] == "persistence_failed" {
                    StepOutcome::PersistenceFailed
                } else {
                    StepOutcome::Applied
                }
            };
            let change: Result<StepOutcome> = match domain {
                "devices" => device(native, step, overdrive).await,
                "profiles" => match native::catalog::profile_identity(&native.snapshot(), name) {
                    Some(id) => crate::profiles::select(native, storage, id, text(step, "profile"))
                        .await
                        .map(outcome_of)
                        .or_else(skip_unavail),
                    None => Ok(StepOutcome::Skipped),
                },
                "ports" => match native::catalog::port_identity(
                    &native.snapshot(),
                    text(step, "direction"),
                    name,
                ) {
                    Some(id) => native
                        .select_port(id, text(step, "value"))
                        .await
                        .map(|()| StepOutcome::Applied)
                        .or_else(skip_unavail),
                    None => Ok(StepOutcome::Skipped),
                },
                _ => {
                    let direction = text(step, "direction");
                    let mut graph = native.snapshot();
                    if direction == "output"
                        && resolve_default(&graph, direction, name, rules).is_none()
                        && started.elapsed() <= Duration::from_secs(70)
                    {
                        if let (Some(store), Some(gid)) = (
                            storage,
                            name.strip_prefix("omarchy_audio_group_")
                                .filter(|id| storage::group_id(id)),
                        ) {
                            if group_members_ready(&graph, gid, name, rules) {
                                let (n, s) = (native.clone(), store.clone());
                                let rec = files::blocking(
                                    "Output group reconcile stopped unexpectedly",
                                    false,
                                    move || groups::apply(&n, &s, Change::Reconcile),
                                )
                                .await;
                                let ok = rec.is_ok();
                                *group_reconcile = Some(rec);
                                if ok {
                                    let _ = native
                                        .wait_graph(Duration::from_secs(2), "", "", |g| {
                                            Ok(resolve_default(g, direction, name, rules)
                                                .map(|_| ()))
                                        })
                                        .await;
                                    graph = native.snapshot();
                                }
                            }
                        }
                    }
                    match resolve_default(&graph, direction, name, rules) {
                        None => Ok(StepOutcome::Skipped),
                        Some(node) => crate::defaults::select(
                            native,
                            storage,
                            crate::defaults::Set {
                                identity: node.identity(&graph),
                                previous: None,
                            },
                        )
                        .await
                        .map(outcome_of),
                    }
                }
            };
            match change {
                Ok(StepOutcome::Applied) => applied += 1,
                Ok(StepOutcome::Skipped) => skipped.push(name),
                Ok(StepOutcome::PersistenceFailed) => {
                    applied += 1;
                    errors.push(format!("{name}: preference could not be saved"));
                }
                Ok(StepOutcome::Restored) => errors.push(format!("{name}: change was restored")),
                Err(error) => {
                    errors.push(format!("{name}: change could not be verified"));
                    if error.outcome == "unknown" {
                        outcome = "unknown";
                        break 'scene;
                    }
                }
            }
        }
    }
    if outcome == "applied" && !errors.is_empty() {
        outcome = "partial";
    }
    Ok(
        json!({"name":scene["name"],"applied":applied,"skipped":skipped,"errors":errors,"outcome":outcome}),
    )
}

fn device_step_plan(node: &Node, step: &Value, overdrive: bool) -> Result<(Vec<f64>, bool, bool)> {
    let original_muted = node
        .audio
        .muted
        .or_fail("not_applied", "Audio device mute state is unavailable")?;
    let limit = if text(step, "direction") == "output" && !overdrive {
        1.0
    } else {
        1.5
    };
    let mut levels = vec![step["volume"].as_f64().unwrap().min(limit); node.audio.volumes.len()];
    node.apply_balance(&mut levels, step["balance"].as_f64().unwrap());
    let muted =
        text(step, "direction") == "input" && step.get("muted") != Some(&Value::Bool(false));
    Ok((levels, muted, original_muted))
}

async fn apply_levels(
    native: &Handle,
    id: &native::Identity,
    vols: Vec<f64>,
    muted: bool,
) -> Result<()> {
    native.patch(id.clone(), AudioPatch::levels(vols)).await?;
    native
        .patch(id.clone(), AudioPatch::mute(Some(muted)))
        .await
}

async fn device(native: &Handle, step: &Value, overdrive: bool) -> Result<StepOutcome> {
    let (direction, name) = (text(step, "direction"), text(step, "name"));
    let (id, node) = match native
        .wait_graph(
            Duration::from_millis(500),
            "Audio device mute state is unavailable",
            "PipeWire disconnected while waiting for device mute state",
            |g| match resolve(g, direction, name) {
                None => Ok(Some(None)),
                Some(n) if n.audio.muted.is_some() => Ok(Some(Some((n.identity(g), n.clone())))),
                Some(_) => Ok(None),
            },
        )
        .await
    {
        Ok(Some(pair)) => pair,
        Ok(None) => return Ok(StepOutcome::Skipped),
        Err(e) if e.outcome == "unknown" && e.message.contains("unavailable") => {
            return fail("not_applied", "Audio device mute state is unavailable");
        }
        Err(e) => return Err(e),
    };
    let (levels, muted, original_muted) = device_step_plan(&node, step, overdrive)?;
    if apply_levels(native, &id, levels.clone(), muted)
        .await
        .is_ok()
    {
        return Ok(StepOutcome::Applied);
    }
    let current = native.snapshot();
    let live = native::validate_identity(&current, &id)
        .map_unknown("Audio device changed during scene recovery")?;
    if !close(&live.audio.volumes, &levels) && !close(&live.audio.volumes, &node.audio.volumes) {
        return unknown("Device changed externally during scene recovery");
    }
    let orig: Vec<f64> = node
        .audio
        .volumes
        .iter()
        .map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1.5)
            } else {
                0.0
            }
        })
        .collect();
    apply_levels(native, &id, orig, original_muted)
        .await
        .map_unknown("Audio device state could not be restored")?;
    Ok(StepOutcome::Restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn node(id: u32, name: &str, class: &str) -> Node {
        Node {
            id,
            serial: (id + 100).to_string(),
            name: name.into(),
            state: "Idle".into(),
            properties: BTreeMap::from([("media.class".into(), class.into())]),
            ..Node::default()
        }
    }

    #[test]
    fn capture_saves_verified_sources_with_known_mutes() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            ..Graph::default()
        };
        let mut mic = node(1, "usb", "Audio/Source");
        mic.audio.volumes = vec![0.8];
        graph.nodes.insert(1, mic);
        let mut virtual_mic = node(2, "processed-mic", "Audio/Source/Virtual");
        virtual_mic.audio.volumes = vec![0.6];
        virtual_mic.audio.muted = Some(true);
        graph.nodes.insert(2, virtual_mic);
        let mut internal = node(3, "processed-mic", "Audio/Source/Virtual");
        internal.audio.volumes = vec![0.2];
        internal.audio.muted = Some(false);
        internal
            .properties
            .insert("application.id".into(), "ssupt.audio-control".into());
        graph.nodes.insert(3, internal);

        let captured: Vec<_> = graph
            .nodes
            .values()
            .filter_map(|node| capture_device(&graph, node, false))
            .collect();
        assert_eq!(
            captured,
            vec![
                json!({"name": "processed-mic", "direction": "input", "volume": 0.6,
                "muted": true, "balance": 0.0})
            ]
        );
        let mic = graph.nodes.get_mut(&1).unwrap();
        mic.audio.muted = Some(false);
        assert_eq!(
            capture_device(&graph, &graph.nodes[&1], false).unwrap()["muted"],
            false
        );
    }

    #[test]
    fn device_step_rejects_missing_mute_readback_before_mutating() {
        let mut mic = node(5, "alsa_input.usb", "Audio/Source");
        mic.audio.volumes = vec![0.8];
        mic.audio.muted = None;
        let step = json!({
            "kind": "device",
            "direction": "input",
            "name": "alsa_input.usb",
            "volume": 0.5,
            "balance": 0.0,
            "muted": false
        });
        let err = device_step_plan(&mic, &step, false).unwrap_err();
        assert_eq!(err.code, "not_applied");
        assert_eq!(err.outcome, "rejected");

        mic.audio.muted = Some(false);
        let (levels, muted, original_muted) = device_step_plan(&mic, &step, false).unwrap();
        assert_eq!(levels, vec![0.5]);
        assert!(!muted);
        assert!(!original_muted);

        // Missing or null mute on an input device must fail closed to muted.
        let omitted = json!({
            "kind": "device",
            "direction": "input",
            "name": "alsa_input.usb",
            "volume": 0.5,
            "balance": 0.0
        });
        let (_, muted, _) = device_step_plan(&mic, &omitted, false).unwrap();
        assert!(muted);
    }

    #[test]
    fn scene_defaults_accept_owned_healthy_groups_and_reject_foreign_or_degraded_ones() {
        let group_id = "0123456789abcdef";
        let group_sink = format!("omarchy_audio_group_{group_id}");
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        graph.nodes.insert(1, node(1, "left", "Audio/Sink"));
        graph.nodes.insert(2, node(2, "right", "Audio/Sink"));
        let mut group = node(3, &group_sink, "Audio/Sink");
        group
            .properties
            .insert("application.id".into(), "ssupt.audio-control".into());
        group
            .properties
            .insert("omarchy.audio.group.id".into(), group_id.into());
        group
            .properties
            .insert("node.virtual".into(), "true".into());
        graph.nodes.insert(3, group);

        let rules = json!({
            "outputGroups": [{
                "id": group_id,
                "name": "Desk",
                "sink": group_sink,
                "members": ["left", "right"]
            }]
        });
        assert!(resolve_default(&graph, "output", &group_sink, Some(&rules)).is_some());
        // Missing rules must fail closed instead of accepting an unverified group sink.
        assert!(resolve_default(&graph, "output", &group_sink, None).is_none());
        // Physical device-volume capture still excludes the virtual group sink.
        assert!(resolve(&graph, "output", &group_sink).is_none());

        // Virtual/null-sink member does not qualify as a healthy physical group member.
        graph
            .nodes
            .get_mut(&2)
            .unwrap()
            .properties
            .insert("factory.name".into(), "support.null-audio-sink".into());
        assert!(resolve_default(&graph, "output", &group_sink, Some(&rules)).is_none());
        graph
            .nodes
            .get_mut(&2)
            .unwrap()
            .properties
            .remove("factory.name");

        // Missing member degrades the group, so scene default skips it.
        graph.nodes.remove(&2);
        assert!(resolve_default(&graph, "output", &group_sink, Some(&rules)).is_none());

        // Foreign node with the reserved name is never accepted as an owned group.
        graph.nodes.insert(2, node(2, "right", "Audio/Sink"));
        graph
            .nodes
            .get_mut(&3)
            .unwrap()
            .properties
            .remove("application.id");
        assert!(resolve_default(&graph, "output", &group_sink, Some(&rules)).is_none());
    }
}
