//! Profile transitions preserve endpoint levels and the mute state of live streams.
//! The caller retains the service transaction and companion mutation lock.
use crate::files;
use crate::native::profiles::{Guard, Selection};
use crate::native::{self, AudioPatch, Graph, Handle, Identity, Node};
use crate::protocol::{OptExt, ResExt, Result, fail, unknown};
use crate::storage::{Kind, Storage};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Saved {
    identity: Identity,
    node: Node,
}
fn saved_node(graph: &Graph, node: &Node, check_volumes: bool) -> Result<Saved> {
    if node.serial.is_empty() || node.audio.muted.is_none() {
        let what = if check_volumes { "endpoint" } else { "stream" };
        return fail("busy", format!("Audio {what} state is updating"));
    }
    if check_volumes
        && (node.audio.volumes.len() > 64
            || node
                .audio
                .volumes
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1.5).contains(v)))
    {
        return fail("unsupported", "Audio state cannot be safely restored");
    }
    Ok(Saved {
        identity: node.identity(graph),
        node: node.clone(),
    })
}
#[cfg(test)]
fn saved(graph: &Graph, node: &Node) -> Result<Saved> {
    saved_node(graph, node, true)
}
fn live_endpoints(graph: &Graph, guard: &Guard) -> Result<Vec<Identity>> {
    guard.inspect(graph)?;
    Ok(graph
        .nodes
        .values()
        .filter(|n| {
            n.prop_u32("device.id") == Some(guard.identity.id)
                && matches!(n.class(), "Audio/Sink" | "Audio/Source")
                && !n.serial.is_empty()
        })
        .map(|n| n.identity(graph))
        .collect())
}
fn endpoints(graph: &Graph, guard: &Guard) -> Result<Vec<Saved>> {
    guard.inspect(graph)?;
    let nodes = guard.active_endpoints(graph);
    if nodes.len() > 64
        || nodes
            .iter()
            .any(|n| n.name.is_empty() || nodes.iter().filter(|m| m.name == n.name).count() != 1)
    {
        return fail(
            "unsupported",
            "Audio endpoints are ambiguous or too numerous",
        );
    }
    nodes
        .into_iter()
        .map(|n| saved_node(graph, n, true))
        .collect()
}
fn streams(graph: &Graph, endpoints: &[Saved]) -> Result<Vec<Saved>> {
    let list: Vec<_> = graph
        .nodes
        .values()
        .filter(|n| {
            n.class() == "Stream/Output/Audio"
                && !n.prop_eq("application.id", "ssupt.audio-control")
                && graph.live_links().any(|l| {
                    l.output_node == n.id
                        && endpoints
                            .iter()
                            .any(|e| e.node.class() == "Audio/Sink" && e.node.id == l.input_node)
                })
        })
        .collect();
    if list.len() > 64 {
        return fail("unsupported", "Too many streams for a profile transition");
    }
    list.into_iter()
        .map(|n| saved_node(graph, n, false))
        .collect()
}
fn counts_ready(nodes: &[Saved], guard: &Guard) -> bool {
    [
        ("Audio/Sink", guard.profile.sinks),
        ("Audio/Source", guard.profile.sources),
    ]
    .into_iter()
    .all(|(cls, exp)| {
        let count = nodes
            .iter()
            .filter(|n| {
                n.node.class() == cls
                    && !(exp == 0 && cls == "Audio/Source" && n.node.is_bluez_loopback())
            })
            .count();
        if exp == 0 {
            count == 0
        } else {
            count >= exp as usize
        }
    })
}
fn restore_patch(src: &Saved, dst: &Saved) -> AudioPatch {
    let (sv, dv) = (&src.node.audio.volumes, &dst.node.audio.volumes);
    let volumes = if sv.is_empty() || dv.is_empty() {
        None
    } else if sv.len() == dv.len() {
        Some(sv.clone())
    } else {
        Some(vec![sv.iter().copied().fold(0.0_f64, f64::max); dv.len()])
    };
    AudioPatch {
        muted: src.node.audio.muted,
        volumes,
    }
}
fn restore_patches<'a>(old: &[Saved], new: &'a [Saved]) -> Vec<(&'a Saved, AudioPatch)> {
    let mut patches = Vec::new();
    for dir in ["Audio/Sink", "Audio/Source"] {
        let mut rem: Vec<_> = old.iter().filter(|n| n.node.class() == dir).collect();
        let eps: Vec<_> = new.iter().filter(|n| n.node.class() == dir).collect();
        // Reserve every name match before pairing the remaining endpoints in graph order.
        let exact: Vec<_> = eps
            .iter()
            .map(|n| {
                rem.iter()
                    .position(|s| s.node.name == n.node.name)
                    .map(|i| rem.remove(i))
            })
            .collect();
        let mut rem = rem.into_iter();
        patches.extend(eps.into_iter().zip(exact).map(|(n, src)| {
            let src = src.or_else(|| rem.next()).unwrap_or(n);
            (n, restore_patch(src, n))
        }));
    }
    patches
}

struct Transition<'a> {
    native: &'a Handle,
    deadline: Instant,
}
impl<'a> Transition<'a> {
    fn new(native: &'a Handle) -> Self {
        Self {
            native,
            deadline: Instant::now() + Duration::from_secs(40),
        }
    }
    async fn patch_id(&self, id: Identity, patch: AudioPatch, guard: Option<&Guard>) -> Result<()> {
        if Instant::now() >= self.deadline {
            return unknown("Audio profile restoration deadline reached");
        }
        self.native.patch_guarded(id, patch, guard.cloned()).await
    }
    async fn patch(&self, node: &Saved, patch: AudioPatch, guard: Option<&Guard>) -> Result<()> {
        self.patch_id(node.identity.clone(), patch, guard).await
    }
    async fn mute(&self, nodes: &[Saved], guard: &Guard) -> Result<()> {
        for n in nodes {
            self.patch(n, AudioPatch::mute(Some(true)), Some(guard))
                .await?;
        }
        let graph = self.native.snapshot();
        guard.inspect(&graph)?;
        for n in nodes {
            if native::validate_identity(&graph, &n.identity)?.audio.muted != Some(true) {
                return unknown("Audio could not be muted before changing the profile");
            }
        }
        Ok(())
    }
    async fn restore_mutes(&self, nodes: &[Saved]) -> bool {
        let mut ok = true;
        for n in nodes {
            let graph = self.native.snapshot();
            match native::validate_identity(&graph, &n.identity) {
                Ok(live) if live.audio.muted == n.node.audio.muted => continue,
                Ok(_) => (),
                Err(e) if e.code == "stale_node" => continue,
                Err(_) => {
                    ok = false;
                    continue;
                }
            }
            ok &= self
                .patch(n, AudioPatch::mute(n.node.audio.muted), None)
                .await
                .is_ok();
        }
        ok
    }
    async fn restore_mutes_for_profile(&self, old: &[Saved], guard: &Guard) -> bool {
        let graph = self.native.snapshot();
        let Ok(ids) = live_endpoints(&graph, guard) else {
            return self.restore_mutes(old).await;
        };
        let mut rem: Vec<&Saved> = old.iter().collect();
        let mut ok = true;
        for id in ids {
            let Some(live) = graph.nodes.get(&id.id) else {
                continue;
            };
            let matched = rem
                .iter()
                .position(|s| s.identity.matches(live))
                .or_else(|| {
                    rem.iter().position(|s| {
                        s.node.class() == live.class()
                            && !s.node.name.is_empty()
                            && s.node.name == live.name
                    })
                })
                .map(|i| rem.remove(i));
            if let Some(src) = matched.filter(|s| live.audio.muted != s.node.audio.muted) {
                ok &= self
                    .patch_id(id, AudioPatch::mute(src.node.audio.muted), Some(guard))
                    .await
                    .is_ok();
            }
        }
        ok
    }
    async fn settle(&self, guard: &Guard) -> Result<Vec<Saved>> {
        let mut state = self.native.subscribe();
        let mut observed: Vec<Saved> = Vec::new();
        let mut ready = None;
        let available = |g: &Graph| match endpoints(g, guard) {
            Ok(nodes) => Ok(Some(nodes)),
            Err(e) if e.code == "busy" => Ok(None),
            Err(e) => Err(e),
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let graph = state.borrow_and_update().clone();
                let mut live = None;
                if let Some(nodes) = available(&graph)? {
                    let mut transient = false;
                    for n in &nodes {
                        if !observed.iter().any(|p| p.identity == n.identity) {
                            observed.push(n.clone());
                        }
                        if n.node.audio.muted != Some(true) {
                            match self.patch(n, AudioPatch::mute(Some(true)), Some(guard)).await {
                                Err(e) if matches!(e.code.as_str(), "stale_node" | "busy") => transient = true,
                                r => r?,
                            }
                        }
                    }
                    if !transient && counts_ready(&nodes, guard) {
                        live = available(&self.native.snapshot())?;
                    }
                }
                if let Some(nodes) = live.filter(|l| {
                    counts_ready(l, guard) && l.iter().all(|n| n.node.audio.muted == Some(true))
                }) {
                    let signature: Vec<_> = nodes.iter()
                        .map(|n| (n.identity.id, n.identity.serial.clone()))
                        .collect();
                    match &ready {
                        Some((prev, since)) if *prev == signature => {
                            if Instant::elapsed(since) >= Duration::from_millis(100) {
                                return Ok(nodes.into_iter().map(|n| {
                                    observed.iter().find(|f| f.identity == n.identity)
                                        .cloned().unwrap_or(n)
                                }).collect());
                            }
                        }
                        _ => ready = Some((signature, Instant::now())),
                    }
                } else { ready = None; }
                tokio::select! {
                    c = state.changed() => c.map_unknown("Audio disconnected while waiting for endpoints")?,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => (),
                }
            }
        })
        .await
        .map_unknown("Audio endpoints did not settle after the profile change")?
    }
    async fn restore(&self, old: &[Saved], new: &[Saved], guard: &Guard) -> Result<()> {
        self.mute(new, guard).await?;
        let patches = restore_patches(old, new);
        for (n, p) in &patches {
            if let Some(vols) = &p.volumes {
                self.patch(n, AudioPatch::levels(vols.clone()), Some(guard))
                    .await?;
            }
        }
        // Every endpoint's level is restored before any endpoint is unmuted.
        for (n, p) in &patches {
            self.patch(n, AudioPatch::mute(p.muted), Some(guard))
                .await?;
        }
        let graph = self.native.snapshot();
        guard.inspect(&graph)?;
        for (n, p) in patches {
            native::verify_patch(&graph, &n.identity, &p)?;
        }
        Ok(())
    }
    async fn rollback(&self, sel: &Selection, old: &[Saved]) -> Result<()> {
        let current = self
            .native
            .wait_graph(
                Duration::from_secs(3),
                "Audio profile did not settle before rollback",
                "Audio disconnected during profile rollback",
                |g| {
                    let (after, before) = (sel.after.inspect(g), sel.before.inspect(g));
                    if after.is_ok() {
                        Ok(Some(sel.after.clone()))
                    } else if before.is_ok() {
                        Ok(Some(sel.before.clone()))
                    } else if after.is_err_and(|e| e.code == "busy")
                        || before.is_err_and(|e| e.code == "busy")
                    {
                        Ok(None)
                    } else {
                        unknown("Audio device or profile changed externally; rollback was skipped")
                    }
                },
            )
            .await?;
        let mut prepared = Vec::new();
        if let Ok(ids) = live_endpoints(&self.native.snapshot(), &current) {
            for id in ids {
                if Instant::now() >= self.deadline {
                    break;
                }
                if self
                    .patch_id(id.clone(), AudioPatch::mute(Some(true)), Some(&current))
                    .await
                    .is_ok()
                {
                    prepared.push(id);
                }
            }
        }
        // Reissue even if the cached profile is the original: a silent write may have landed.
        self.native
            .switch_profile(current, sel.before.clone(), prepared, false)
            .await?;
        let restored = self.settle(&sel.before).await?;
        self.restore(old, &restored, &sel.before).await
    }
}

pub async fn select(
    native: &Handle,
    storage: Option<&Storage>,
    identity: Identity,
    profile: &str,
) -> Result<Value> {
    let sel = Selection::new(&native.snapshot(), identity, profile)?;
    if sel.address.is_some() {
        let store = storage
            .cloned()
            .or_fail("unavailable", "Audio preferences are unavailable")?;
        files::blocking("Could not read audio preferences", false, move || {
            store.read(Kind::Preferences)
        })
        .await?;
    }
    if sel.before.profile.index != sel.after.profile.index {
        let graph = native.snapshot();
        let old = endpoints(&graph, &sel.before)?;
        let strms = streams(&graph, &old)?;
        let tr = Transition::new(native);
        let prep = async {
            tr.mute(&old, &sel.before).await?;
            tr.mute(&strms, &sel.before).await
        }
        .await;
        if let Err(err) = prep {
            let clean = Transition::new(native);
            let eps_ok = clean.restore_mutes(&old).await;
            let streams_ok = clean.restore_mutes(&strms).await;
            return if eps_ok && streams_ok {
                fail("not_applied", format!("Profile unchanged: {err}"))
            } else {
                unknown("Profile preparation failed and mute state could not be fully restored")
            };
        }
        let prepared = old
            .iter()
            .chain(&strms)
            .map(|n| n.identity.clone())
            .collect();
        let switch = native
            .switch_profile(sel.before.clone(), sel.after.clone(), prepared, true)
            .await;
        let changed = switch.is_ok();
        let res = async {
            switch?;
            let new = tr.settle(&sel.after).await?;
            tr.restore(&old, &new, &sel.after).await
        }
        .await;
        if let Err(err) = res {
            let clean = Transition::new(native);
            let recovered = if changed || err.outcome == "unknown" {
                let rolled = clean.rollback(&sel, &old).await.is_ok();
                if !rolled && sel.before.inspect(&native.snapshot()).is_ok() {
                    let _ = clean.restore_mutes_for_profile(&old, &sel.before).await;
                }
                rolled
            } else {
                clean.restore_mutes(&old).await
            };
            let streams_ok = clean.restore_mutes(&strms).await;
            return if recovered && streams_ok {
                fail(
                    "not_applied",
                    format!("{err}; the previous audio state was restored"),
                )
            } else {
                unknown(
                    "Profile change failed and the previous audio state could not be fully restored",
                )
            };
        }
        if !tr.restore_mutes(&strms).await {
            return unknown(
                "Audio profile changed, but stream mute state could not be fully restored",
            );
        }
    }
    sel.after
        .inspect(&native.snapshot())
        .map_unknown("Audio profile changed during restoration")?;
    if let Some(address) = sel.address {
        let (store, profile) = (storage.unwrap().clone(), sel.after.profile.name);
        let saved = files::blocking("Could not save audio preferences", false, move || {
            store.update(Kind::Preferences, |s| {
                crate::storage::upsert_bluetooth_profile(s, &address, &profile)
            })
        })
        .await;
        if saved.is_err() {
            return Ok(
                json!({"outcome": "persistence_failed", "message": "Audio profile changed, but its preference could not be saved"}),
            );
        }
    }
    Ok(json!({"outcome": "applied"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Audio;
    use std::collections::BTreeMap;
    fn node(name: &str, direction: &str, volumes: &[f64], muted: bool) -> Saved {
        saved(
            &Graph {
                generation: "test".into(),
                ..Graph::default()
            },
            &Node {
                id: 1,
                serial: "1".into(),
                name: name.into(),
                audio: Audio {
                    volumes: volumes.into(),
                    muted: Some(muted),
                    ..Audio::default()
                },
                properties: BTreeMap::from([("media.class".into(), direction.into())]),
                ..Node::default()
            },
        )
        .unwrap()
    }
    #[test]
    fn restore_matches_names_before_order_and_preserves_direction_and_channels() {
        let old = vec![
            node("speaker", "Audio/Sink", &[0.2, 0.3], false),
            node("other-speaker", "Audio/Sink", &[0.9], true),
            node("mic-a", "Audio/Source", &[0.4], false),
            node("mic-b", "Audio/Source", &[0.7], true),
        ];
        let new = vec![
            node("mic-b", "Audio/Source", &[1., 1.], false),
            node("mic-c", "Audio/Source", &[1.], true),
            node("headphones", "Audio/Sink", &[1.], false),
            node("speaker", "Audio/Sink", &[1.], true),
            node("mic-d", "Audio/Source", &[0.6], true),
        ];
        let patches: Vec<_> = restore_patches(&old, &new)
            .into_iter()
            .map(|(node, patch)| {
                (
                    node.node.name.as_str(),
                    patch.volumes.unwrap(),
                    patch.muted.unwrap(),
                )
            })
            .collect();
        assert_eq!(
            patches,
            vec![
                ("headphones", vec![0.9], true),
                ("speaker", vec![0.3], false),
                ("mic-b", vec![0.7, 0.7], true),
                ("mic-c", vec![0.4], false),
                ("mic-d", vec![0.6], true),
            ]
        );
    }
    #[test]
    fn rollback_live_endpoints_include_nodes_with_out_of_range_volumes() {
        let (mut graph, identity) = crate::native::profiles::tests::graph();
        graph.nodes.insert(
            42,
            Node {
                id: 42,
                serial: "420".into(),
                name: "bt_headset_sink".into(),
                audio: Audio {
                    volumes: vec![2.0],
                    muted: Some(false),
                    ..Audio::default()
                },
                properties: BTreeMap::from([
                    ("device.id".into(), "7".into()),
                    ("media.class".into(), "Audio/Sink".into()),
                ]),
                ..Node::default()
            },
        );
        let guard = Selection::new(&graph, identity, "headset").unwrap().before;
        assert_eq!(endpoints(&graph, &guard).unwrap_err().code, "unsupported");
        let live = live_endpoints(&graph, &guard).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, 42);
        assert_eq!(live[0].serial, "420");
        // Missing mute flag must also still be returned for best-effort rollback.
        graph.nodes.get_mut(&42).unwrap().audio.muted = None;
        assert_eq!(live_endpoints(&graph, &guard).unwrap().len(), 1);
    }
}
