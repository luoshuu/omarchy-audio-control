//! Application targets use WirePlumber metadata; live links confirm the result.
use crate::native::metadata::{self, Batch, Change};
use crate::native::{self, Graph, Handle, Identity, MetadataValue, Node, catalog};
use crate::protocol::{FailExt, OptExt, Result, fail, unknown};
use crate::storage::{FastMap, is_valid_id};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Playback,
    Recording,
}
impl Direction {
    pub fn name(self) -> &'static str {
        ["playback", "recording"][self as usize]
    }
    pub fn preference(self) -> &'static str {
        ["output", "input"][self as usize]
    }
    pub fn default_key(self) -> &'static str {
        ["default.audio.sink", "default.audio.source"][self as usize]
    }
    pub fn configured_key(self) -> &'static str {
        [
            "default.configured.audio.sink",
            "default.configured.audio.source",
        ][self as usize]
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Override,
    Default,
}

crate::params!(pub Set { pub identity: Identity, pub target: Identity, pub mode: Mode });

pub fn identity(graph: &Graph, node: &Node) -> Identity {
    node.identity(graph)
}
pub(crate) fn is_u64_str(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s.len() < 20 || s.parse::<u64>().is_ok())
}
fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}
fn internal(node: &Node) -> bool {
    node.name.eq_ignore_ascii_case("quickshell")
        || starts_with_ci(&node.name, "omarchy_audio_test")
        || starts_with_ci(&node.name, "omarchy_speaker_tuning")
        || node.prop_eq("application.id", "ssupt.audio-control")
}
#[inline]
fn monitor_props(node: &Node) -> bool {
    node.prop_bool("stream.monitor") || node.prop_eq("media.category", "Monitor")
}
pub(crate) fn monitor(node: &Node) -> bool {
    node.class() == "Stream/Input/Audio" && monitor_props(node)
}
pub fn stream_direction(node: &Node) -> Option<Direction> {
    if node.state.is_empty() {
        return None;
    }
    let dir = match node.class() {
        "Stream/Output/Audio" => Direction::Playback,
        "Stream/Input/Audio" => Direction::Recording,
        _ => return None,
    };
    if (dir == Direction::Recording && monitor_props(node))
        || internal(node)
        || node.properties.contains_key("pulse.module.id")
        || node.name.starts_with("output.omarchy_audio_group_")
        || node.name.starts_with("omarchy_audio_group_")
    {
        return None;
    }
    Some(dir)
}
pub fn endpoint_direction(node: &Node) -> Option<Direction> {
    if node.state.is_empty() {
        return None;
    }
    let dir = match node.class() {
        "Audio/Sink" => Direction::Playback,
        "Audio/Source" | "Audio/Source/Virtual" => Direction::Recording,
        _ => return None,
    };
    if dir == Direction::Playback && node.is_fallback_output() {
        return None;
    }
    let keep = dir == Direction::Playback
        && (crate::storage::group_sink(&node.name) || node.name == "omarchy_speaker_tuning");
    if (internal(node) && !keep) || node.is_monitor_endpoint() {
        return None;
    }
    Some(dir)
}
pub(crate) fn endpoint_live(graph: &Graph, node: &Node, dir: Direction) -> bool {
    endpoint_direction(node) == Some(dir)
        && (dir == Direction::Playback || catalog::input_available(graph, node))
}
pub fn endpoint_available(graph: &Graph, node: &Node, dir: Direction) -> bool {
    endpoint_live(graph, node, dir)
        && (dir == Direction::Recording || catalog::output_available(graph, node))
}
pub fn route_available(graph: &Graph, node: &Node, dir: Direction, mode: Mode) -> bool {
    if mode == Mode::Override && dir == Direction::Recording {
        endpoint_direction(node) == Some(dir) && catalog::input_route_available(graph, node)
    } else {
        endpoint_available(graph, node, dir)
    }
}
pub fn endpoint<'a>(graph: &'a Graph, target: &Identity, dir: Direction) -> Result<&'a Node> {
    route_endpoint(graph, target, dir, Mode::Default)
}
pub fn route_endpoint<'a>(
    graph: &'a Graph,
    target: &Identity,
    dir: Direction,
    mode: Mode,
) -> Result<&'a Node> {
    let node = checked_endpoint(graph, target, dir)?;
    if !route_available(graph, node, dir, mode) {
        return fail(
            "invalid_target",
            "Audio endpoint is unavailable or ambiguous",
        );
    }
    Ok(node)
}
fn checked_endpoint<'a>(graph: &'a Graph, target: &Identity, dir: Direction) -> Result<&'a Node> {
    let node = native::validate_identity(graph, target)?;
    if endpoint_direction(node) != Some(dir)
        || !is_u64_str(&node.serial)
        || !is_valid_id(&node.name, 160)
        || graph.nodes.values().filter(|n| n.name == node.name).count() != 1
    {
        return fail(
            "invalid_target",
            "Audio endpoint is unavailable or ambiguous",
        );
    }
    Ok(node)
}
fn metadata_name(graph: &Graph, key: &str) -> Option<String> {
    let raw = metadata::value(graph, "default", key)?;
    serde_json::from_str::<Value>(&raw.value).ok()?["name"]
        .as_str()
        .map(str::to_owned)
}
pub fn default_name(graph: &Graph, dir: Direction) -> Option<String> {
    metadata_name(graph, dir.default_key())
}
pub fn configured_default_name(graph: &Graph, dir: Direction) -> Option<String> {
    metadata_name(graph, dir.configured_key())
}

enum IdTable {
    Dense(Vec<u32>),
    Sparse(FastMap<u32, u32>),
}

/// O(1) node-ID-to-dense-slot index shared by routing and outputs graph walks.
pub(crate) struct NodeIndex<'a> {
    pub(crate) nodes: Vec<&'a Node>,
    ids: IdTable,
}
impl<'a> NodeIndex<'a> {
    pub(crate) fn build(graph: &'a Graph) -> Self {
        let mut nodes = Vec::with_capacity(graph.nodes.len());
        let max_id = graph.nodes.keys().next_back().copied().unwrap_or(0);
        let ids = if max_id < 16384 {
            let mut tbl = vec![u32::MAX; max_id as usize + 1];
            for (&id, node) in &graph.nodes {
                tbl[id as usize] = nodes.len() as u32;
                nodes.push(node);
            }
            IdTable::Dense(tbl)
        } else {
            let mut map = FastMap::default();
            map.reserve(graph.nodes.len());
            for (&id, node) in &graph.nodes {
                map.insert(id, nodes.len() as u32);
                nodes.push(node);
            }
            IdTable::Sparse(map)
        };
        Self { nodes, ids }
    }
    #[inline]
    pub(crate) fn idx(&self, id: u32) -> Option<usize> {
        match &self.ids {
            IdTable::Dense(v) => v
                .get(id as usize)
                .copied()
                .filter(|&x| x != u32::MAX)
                .map(|x| x as usize),
            IdTable::Sparse(m) => m.get(&id).map(|&x| x as usize),
        }
    }
    #[inline]
    pub(crate) fn node(&self, id: u32) -> Option<&'a Node> {
        self.idx(id).map(|i| self.nodes[i])
    }
}

#[derive(Clone, Copy, Default)]
enum LinkSlot {
    #[default]
    Empty,
    One(u32),
    Many,
}
impl LinkSlot {
    fn resolve<T>(self, get: impl FnOnce(u32) -> Option<T>) -> Result<Option<T>> {
        match self {
            Self::Empty => Ok(None),
            Self::One(id) => Ok(get(id)),
            Self::Many => fail("unsupported", "Application has multiple audio targets"),
        }
    }
    #[inline]
    fn push(&mut self, target: u32) {
        *self = match *self {
            Self::Empty => Self::One(target),
            Self::One(prev) if prev == target => Self::One(prev),
            Self::One(_) | Self::Many => Self::Many,
        };
    }
}

#[inline]
fn meta_bits(key: &str, value: &str) -> u8 {
    if value == "-1" {
        return 1;
    }
    let bad = value.is_empty()
        || (!is_u64_str(value)
            && (key == "target.node" || value.parse::<f64>().is_ok() || !is_valid_id(value, 160)));
    if bad { 5 } else { 3 }
}

#[inline]
fn check_explicit_bits(stream: &Node, bits: u8) -> Result<bool> {
    if bits & 4 != 0 {
        return fail("unsupported", "Application routing metadata is invalid");
    }
    if bits & 1 != 0 {
        return Ok(bits & 2 != 0);
    }
    Ok(["target.object", "node.target"]
        .iter()
        .any(|k| stream.prop(k).is_some_and(|v| !v.is_empty() && v != "-1")))
}

/// Single-pass O(N + L + M) index of active/paused stream link targets and explicit metadata.
pub(crate) struct LinkTargets<'a> {
    index: NodeIndex<'a>,
    targets: Vec<[LinkSlot; 2]>,
    explicit: Option<Vec<u8>>,
}
impl<'a> LinkTargets<'a> {
    pub(crate) fn build(graph: &'a Graph, with_explicit: bool) -> Self {
        let index = NodeIndex::build(graph);
        let n = index.nodes.len();
        let is_mon: Vec<bool> = index.nodes.iter().map(|node| monitor(node)).collect();
        let mut targets = vec![[LinkSlot::Empty; 2]; n];
        for link in graph.live_links() {
            let (out_i, in_i) = (index.idx(link.output_node), index.idx(link.input_node));
            if let Some(o) = out_i.filter(|_| !in_i.is_some_and(|i| is_mon[i])) {
                targets[o][Direction::Playback as usize].push(link.input_node);
            }
            if let Some(i) = in_i.filter(|_| !out_i.is_some_and(|o| is_mon[o])) {
                targets[i][Direction::Recording as usize].push(link.output_node);
            }
        }
        let explicit = (with_explicit && graph.metadata_ids.contains_key("default")).then(|| {
            let mut bits = vec![0u8; n];
            if let Some(entries) = graph.metadata.get("default") {
                for raw in entries.values() {
                    if matches!(raw.key.as_str(), "target.object" | "target.node") {
                        if let Some(i) = index.idx(raw.subject) {
                            bits[i] |= meta_bits(&raw.key, &raw.value);
                        }
                    }
                }
            }
            bits
        });
        Self {
            index,
            targets,
            explicit,
        }
    }
    #[inline]
    pub(crate) fn lookup(&self, id: u32, dir: Direction) -> Result<Option<&'a Node>> {
        let Some(i) = self.index.idx(id) else {
            return Ok(None);
        };
        self.targets[i][dir as usize].resolve(|id| self.index.node(id))
    }
    #[inline]
    pub(crate) fn is_explicit(&self, stream: &Node) -> Result<bool> {
        let exp = self
            .explicit
            .as_ref()
            .or_fail("unavailable", "Application routing metadata is unavailable")?;
        check_explicit_bits(stream, self.index.idx(stream.id).map_or(0, |i| exp[i]))
    }
}

pub fn target<'a>(graph: &'a Graph, stream: &Node, dir: Direction) -> Result<Option<&'a Node>> {
    let mut slot = LinkSlot::Empty;
    for l in graph.live_links() {
        let peer = match dir {
            Direction::Playback if l.output_node == stream.id => l.input_node,
            Direction::Recording if l.input_node == stream.id => l.output_node,
            _ => continue,
        };
        if !graph.nodes.get(&peer).is_some_and(monitor) {
            slot.push(peer);
            if matches!(slot, LinkSlot::Many) {
                break;
            }
        }
    }
    slot.resolve(|id| graph.nodes.get(&id))
}
pub fn explicit(graph: &Graph, stream: &Node) -> Result<bool> {
    if !graph.metadata_ids.contains_key("default") {
        return fail("unavailable", "Application routing metadata is unavailable");
    }
    let bits = ["target.object", "target.node"]
        .into_iter()
        .filter_map(|k| {
            metadata::subject_value(graph, "default", stream.id, k).map(|r| meta_bits(k, &r.value))
        })
        .fold(0u8, |a, b| a | b);
    check_explicit_bits(stream, bits)
}
pub fn movable(graph: &Graph, stream: &Node) -> Result<()> {
    if stream.prop_eq("node.dont-move", "true")
        || stream.prop_eq("node.dont-reconnect", "true")
        || metadata::value(graph, "sm-settings", "linking.allow-moving-streams")
            .is_some_and(|v| v.value == "false")
    {
        return fail(
            "unsupported",
            "This application does not allow audio routing changes",
        );
    }
    Ok(())
}
pub fn snapshot(graph: &Graph) -> Value {
    if !graph.ready || !graph.connected || !graph.metadata_ids.contains_key("default") {
        return json!({"playback": {}, "recording": {}, "error": "Application routes are unavailable"});
    }
    let links = LinkTargets::build(graph, true);
    let mut routes = [Map::new(), Map::new()];
    let mut error = "";
    for stream in graph.nodes.values() {
        let Some(dir) = stream_direction(stream).filter(|_| is_u64_str(&stream.serial)) else {
            continue;
        };
        let bucket = &mut routes[dir as usize];
        if bucket.len() >= 512 {
            error = "Too many application routes to display";
            continue;
        }
        match (links.lookup(stream.id, dir), links.is_explicit(stream)) {
            (Ok(Some(tgt)), Ok(pinned)) if endpoint_live(graph, tgt, dir) => {
                let mode = if pinned { "override" } else { "default" };
                bucket.insert(
                    stream.serial.clone(),
                    json!({"target":tgt.serial,"mode":mode}),
                );
            }
            (Err(_), _) | (_, Err(_)) => error = "Some application routes could not be read",
            _ => (),
        }
    }
    let [playback, recording] = routes;
    Value::Object(Map::from_iter([
        ("playback".into(), Value::Object(playback)),
        ("recording".into(), Value::Object(recording)),
        ("error".into(), error.into()),
    ]))
}
pub fn change(
    graph: &Graph,
    subject: u32,
    key: &str,
    value: Option<(&str, String)>,
) -> Result<Change> {
    Ok(Change {
        store: "default",
        id: *graph
            .metadata_ids
            .get("default")
            .or_fail("unavailable", "Audio routing metadata is unavailable")?,
        subject,
        key: key.into(),
        before: metadata::subject_value(graph, "default", subject, key).cloned(),
        after: value.map(|(type_, value)| MetadataValue {
            subject,
            key: key.into(),
            type_: type_.into(),
            value,
        }),
    })
}
pub fn route_changes(
    graph: &Graph,
    stream: &Node,
    target: &Node,
    mode: Mode,
) -> Result<Vec<Change>> {
    explicit(graph, stream)?;
    [
        ("target.object", target.serial.clone()),
        ("target.node", target.id.to_string()),
    ]
    .into_iter()
    .map(|(key, val)| {
        let v = if mode == Mode::Default {
            "-1".into()
        } else {
            val
        };
        change(graph, stream.id, key, Some(("Spa:Id", v)))
    })
    .collect()
}
pub async fn wait(native: &Handle, check: impl Fn(&Graph) -> Result<bool>) -> Result<()> {
    wait_for(native, Duration::from_secs(3), check).await
}
async fn wait_for(
    native: &Handle,
    duration: Duration,
    check: impl Fn(&Graph) -> Result<bool>,
) -> Result<()> {
    native
        .wait_graph(
            duration,
            "Audio routing change was not confirmed",
            "Audio disconnected during routing",
            |g| Ok(check(g)?.then_some(())),
        )
        .await
}
pub(crate) async fn apply_batch(
    native: &Handle,
    batch: &Batch,
    duration: Duration,
    check: impl Fn(&Graph) -> Result<bool>,
) -> Result<()> {
    native.metadata(batch.clone()).await?;
    wait_for(native, duration, check).await.to_unknown()
}

fn located(
    graph: &Graph,
    stream: &Identity,
    expected: Option<&Identity>,
    dir: Direction,
    confirm_available: bool,
) -> Result<bool> {
    let node = native::validate_identity(graph, stream)?;
    if let Some(exp) = expected {
        let ep = checked_endpoint(graph, exp, dir)?;
        let ok = if confirm_available {
            endpoint_available(graph, ep, dir)
        } else {
            endpoint_live(graph, ep, dir)
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(match (target(graph, node, dir)?, expected) {
        (Some(n), Some(e)) => e.matches(n),
        (None, None) => true,
        _ => false,
    })
}
pub async fn set(native: &Handle, params: &Set) -> Result<()> {
    let graph = native.snapshot();
    let stream = native::validate_identity(&graph, &params.identity)?;
    let dir = stream_direction(stream)
        .or_fail("invalid_target", "Node is not an application audio stream")?;
    let ep = route_endpoint(&graph, &params.target, dir, params.mode)?;
    let wait_time = Duration::from_secs(if endpoint_available(&graph, ep, dir) {
        3
    } else {
        8
    });
    movable(&graph, stream)?;
    let previous = target(&graph, stream, dir)?.map(|n| n.identity(&graph));
    let mut changes = route_changes(&graph, stream, ep, params.mode)?;
    if params.mode == Mode::Default {
        if default_name(&graph, dir).as_deref() != Some(&ep.name) {
            return fail(
                "conflict",
                "The default audio device changed before routing began",
            );
        }
        let mut guard = change(&graph, 0, dir.default_key(), None)?;
        guard.after = guard.before.clone();
        changes.push(guard);
    }
    let batch = Batch {
        generation: graph.generation.clone(),
        nodes: vec![params.identity.clone()],
        target_nodes: vec![params.target.clone()],
        checks: vec![],
        changes,
    };
    let result = apply_batch(native, &batch, wait_time, |g| {
        if !batch.confirmed(g) {
            return unknown("Application target changed during routing");
        }
        located(g, &params.identity, Some(&params.target), dir, true)
    })
    .await;
    if let Err(error) = result {
        if error.outcome != "unknown" && error.code != "stale_node" {
            return Err(error);
        }
        let graph = native.snapshot();
        if let Ok(stream) = native::validate_identity(&graph, &params.identity) {
            if let Some(cur) = target(&graph, stream, dir).to_unknown()? {
                let known =
                    params.target.matches(cur) || previous.as_ref().is_some_and(|p| p.matches(cur));
                if !known {
                    return unknown(
                        "Another client rerouted the application; rollback was skipped",
                    );
                }
            }
        }
        let rollback = batch.rollback(&graph).to_unknown()?;
        let restored = apply_batch(native, &rollback, Duration::from_secs(3), |g| {
            if !g.nodes.contains_key(&params.identity.id) {
                return Ok(true);
            }
            Ok(rollback.confirmed(g)
                && located(g, &params.identity, previous.as_ref(), dir, false)?)
        })
        .await;
        if restored.is_err() {
            return unknown("Application route could not be confirmed or restored");
        }
        let post = native.snapshot();
        if post.generation == params.identity.generation
            && post
                .nodes
                .get(&params.identity.id)
                .is_none_or(|n| n.serial != params.identity.serial)
        {
            return fail("stale_node", "Audio device or stream has been replaced");
        }
        return fail(
            "not_applied",
            "Application route was not applied; its previous state was restored",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Link;

    fn graph() -> Graph {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        for (id, name, class) in [
            (1, "app", "Stream/Output/Audio"),
            (2, "speakers", "Audio/Sink"),
            (3, "headphones", "Audio/Sink"),
        ] {
            graph.nodes.insert(
                id,
                Node {
                    id,
                    name: name.into(),
                    serial: (id + 100).to_string(),
                    state: "Idle".into(),
                    properties: [("media.class".into(), class.into())].into(),
                    ..Node::default()
                },
            );
        }
        graph.metadata_ids.insert("default".into(), 10);
        graph.metadata.insert("default".into(), Default::default());
        graph.links.insert(
            20,
            Link {
                id: 20,
                output_node: 1,
                input_node: 2,
                state: "Paused".into(),
            },
        );
        graph
    }
    fn metadata(graph: &mut Graph, key: &str, value: &str) {
        graph.metadata.get_mut("default").unwrap().insert(
            format!("1:{key}"),
            MetadataValue {
                subject: 1,
                key: key.into(),
                value: value.into(),
                type_: "Spa:Id".into(),
            },
        );
    }
    #[test]
    fn route_snapshot_uses_links_and_keeps_a_pin_on_the_current_default() {
        let mut graph = graph();
        assert_eq!(
            snapshot(&graph)["playback"]["101"],
            json!({"target":"102", "mode":"default"})
        );
        graph
            .nodes
            .get_mut(&1)
            .unwrap()
            .properties
            .insert("target.object".into(), "speakers".into());
        assert_eq!(snapshot(&graph)["playback"]["101"]["mode"], "override");
        metadata(&mut graph, "target.object", "102");
        assert_eq!(snapshot(&graph)["playback"]["101"]["mode"], "override");
        metadata(&mut graph, "target.object", "-1");
        metadata(&mut graph, "target.node", "-1");
        assert_eq!(snapshot(&graph)["playback"]["101"]["mode"], "default");
        metadata(&mut graph, "target.object", "-2");
        assert!(explicit(&graph, &graph.nodes[&1]).is_err());
        assert_ne!(snapshot(&graph)["error"], "");
    }
    #[test]
    fn duplicate_channels_are_one_target_but_multiple_endpoints_are_ambiguous() {
        let mut graph = graph();
        graph.links.insert(
            21,
            Link {
                id: 21,
                ..graph.links[&20].clone()
            },
        );
        assert_eq!(
            target(&graph, &graph.nodes[&1], Direction::Playback)
                .unwrap()
                .unwrap()
                .id,
            2
        );
        graph.links.get_mut(&21).unwrap().input_node = 3;
        assert!(target(&graph, &graph.nodes[&1], Direction::Playback).is_err());
        assert!(snapshot(&graph)["playback"].as_object().unwrap().is_empty());
    }
    #[test]
    fn monitor_taps_do_not_replace_or_ambiguate_application_targets() {
        for (key, value) in [
            ("stream.monitor", "true"),
            ("stream.monitor", "1"),
            ("media.category", "Monitor"),
        ] {
            let mut graph = graph();
            graph.nodes.insert(
                4,
                Node {
                    id: 4,
                    serial: "104".into(),
                    name: "level-meter".into(),
                    state: "Running".into(),
                    properties: [
                        ("media.class".into(), "Stream/Input/Audio".into()),
                        (key.into(), value.into()),
                    ]
                    .into(),
                    ..Node::default()
                },
            );
            graph.links.insert(
                21,
                Link {
                    id: 21,
                    output_node: 1,
                    input_node: 4,
                    state: "Active".into(),
                },
            );
            assert_eq!(
                snapshot(&graph)["playback"]["101"],
                json!({"target":"102", "mode":"default"})
            );
            assert!(stream_direction(&graph.nodes[&4]).is_none());
            graph.links.get_mut(&20).unwrap().input_node = 3;
            assert_eq!(snapshot(&graph)["playback"]["101"]["target"], "103");
            graph.links.remove(&20);
            assert!(
                target(&graph, &graph.nodes[&1], Direction::Playback)
                    .unwrap()
                    .is_none()
            );
            // Unmarked processing peers still count; do not hide ambiguous routes.
            graph.nodes.get_mut(&4).unwrap().properties.remove(key);
            graph.links.insert(
                20,
                Link {
                    id: 20,
                    output_node: 1,
                    input_node: 2,
                    state: "Paused".into(),
                },
            );
            assert!(target(&graph, &graph.nodes[&1], Direction::Playback).is_err());
        }
    }
    #[test]
    fn routing_waits_for_full_node_properties() {
        let mut graph = graph();
        graph.nodes.get_mut(&1).unwrap().state.clear();
        graph.nodes.get_mut(&2).unwrap().state.clear();
        assert!(stream_direction(&graph.nodes[&1]).is_none());
        assert!(endpoint_direction(&graph.nodes[&2]).is_none());
        assert!(snapshot(&graph)["playback"].as_object().unwrap().is_empty());
    }
    #[test]
    fn internal_streams_and_monitor_sources_are_not_manual_targets() {
        let mut graph = graph();
        graph
            .nodes
            .get_mut(&1)
            .unwrap()
            .properties
            .insert("pulse.module.id".into(), "42".into());
        assert!(stream_direction(&graph.nodes[&1]).is_none());
        assert!(snapshot(&graph)["playback"].as_object().unwrap().is_empty());
        let mut monitor = graph.nodes[&2].clone();
        monitor.name = "speakers.monitor".into();
        monitor
            .properties
            .insert("media.class".into(), "Audio/Source".into());
        assert!(endpoint_direction(&monitor).is_none());
        let mut group = graph.nodes[&2].clone();
        group.name = "omarchy_audio_group_0123456789abcdef".into();
        group
            .properties
            .insert("application.id".into(), "ssupt.audio-control".into());
        assert_eq!(endpoint_direction(&group), Some(Direction::Playback));
        group
            .properties
            .insert("media.class".into(), "Stream/Output/Audio".into());
        assert!(stream_direction(&group).is_none());
    }
}
