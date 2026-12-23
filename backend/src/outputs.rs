//! Output visibility and DSP volume targets from the existing native graph.
use crate::native::{self, Graph, Node};
use crate::protocol::only;
use crate::routing::{self, Direction, NodeIndex};
use crate::storage::{self, FastMap, FastSet};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const TUNING: &str = "omarchy_speaker_tuning";
const F_MON: u8 = 1;
const F_PB_EP: u8 = 2;
const F_MON_OR_SINK: u8 = 4;
const F_REC_AVAIL: u8 = 8;
const F_UNIQUE_SINK: u8 = 16;
const F_REC_STREAM: u8 = 32;

fn sink(node: &Node) -> bool {
    node.class() == "Audio/Sink"
        && !node.is_fallback_output()
        && !node.state.is_empty()
        && !node.serial.is_empty()
        && storage::is_valid_id(&node.name, 160)
}

fn virtual_input(node: &Node) -> bool {
    node.class() == "Audio/Source/Virtual"
        && routing::endpoint_direction(node) == Some(Direction::Recording)
        && routing::is_u64_str(&node.serial)
        && storage::is_valid_id(&node.name, 160)
        && (!node.audio.volumes.is_empty() || node.audio.muted.is_some())
}

pub(crate) fn live_output(graph: &Graph, name: &str) -> bool {
    only(graph.nodes.values().filter(|n| n.name == name)).is_some_and(sink)
}

pub(crate) fn default_output_needs_refresh(graph: &Graph) -> bool {
    graph.ready
        && routing::default_name(graph, Direction::Playback)
            .is_some_and(|n| !live_output(graph, &n))
        && graph.nodes.values().any(sink)
}

#[derive(Clone, Default)]
enum Adj {
    #[default]
    Empty,
    One(u32),
    Many(Vec<u32>),
}
impl Adj {
    #[inline]
    fn push(&mut self, to: u32) {
        match self {
            Self::Empty => *self = Self::One(to),
            Self::One(p) if *p == to => (),
            Self::One(p) => *self = Self::Many(vec![*p, to]),
            Self::Many(v) if !v.contains(&to) => v.push(to),
            Self::Many(_) => (),
        }
    }
    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Empty => &[],
            Self::One(x) => std::slice::from_ref(x),
            Self::Many(v) => v,
        }
    }
}

fn is_direct_gain(output: &Node) -> bool {
    output.name.starts_with("alsa_output.")
        || storage::group_sink(&output.name)
        || output.properties.contains_key("device.id")
        || matches!(output.prop("node.virtual"), Some("false" | "0"))
}

struct View<'a> {
    index: NodeIndex<'a>,
    flags: Vec<u8>,
    sinks: FastMap<&'a str, usize>,
    raw_sinks: Vec<usize>,
    pb_streams: Vec<usize>,
    rec_streams: Vec<usize>,
    forward: Vec<Adj>,
    reverse_rec: Vec<Adj>,
    streams_by_name: Vec<(&'a str, &'a Node)>,
    streams_by_group: FastMap<&'a str, Vec<&'a Node>>,
    easyeffects_streams: Vec<&'a Node>,
}
impl<'a> View<'a> {
    fn build(graph: &'a Graph, need_master: bool) -> (Self, FastMap<&'a str, u32>) {
        let index = NodeIndex::build(graph);
        let n = index.nodes.len();
        let mut names = FastMap::default();
        names.reserve(n);
        let mut flags = vec![0u8; n];
        let (mut raw_sinks, mut pb_streams, mut rec_streams) = (Vec::new(), Vec::new(), Vec::new());
        let (mut has_virtual, mut streams_by_name, mut easyeffects_streams) =
            (false, Vec::new(), Vec::new());
        let mut streams_by_group: FastMap<&str, Vec<&Node>> = FastMap::default();
        for (i, &node) in index.nodes.iter().enumerate() {
            *names.entry(node.name.as_str()).or_default() += 1;
            let mut f = 0u8;
            match node.class() {
                "Audio/Sink" => {
                    f |= F_MON_OR_SINK;
                    if routing::endpoint_direction(node) == Some(Direction::Playback) {
                        f |= F_PB_EP;
                    }
                    if sink(node) {
                        raw_sinks.push(i);
                        has_virtual |= !is_direct_gain(node);
                    }
                }
                "Stream/Output/Audio" if !node.state.is_empty() => {
                    streams_by_name.push((node.name.as_str(), node));
                    if let Some(g) = node.prop("node.link-group").filter(|g| !g.is_empty()) {
                        streams_by_group.entry(g).or_default().push(node);
                    }
                    if node.prop_eq("application.name", "EasyEffects") {
                        easyeffects_streams.push(node);
                    }
                    if need_master && routing::stream_direction(node) == Some(Direction::Playback) {
                        pb_streams.push(i);
                    }
                }
                "Stream/Input/Audio" => {
                    if routing::monitor(node) {
                        f |= F_MON;
                    } else if need_master
                        && routing::stream_direction(node) == Some(Direction::Recording)
                    {
                        rec_streams.push(i);
                        f |= F_REC_STREAM;
                    }
                }
                "Audio/Source" | "Audio/Source/Virtual" => {
                    if node.is_monitor_endpoint() {
                        f |= F_MON_OR_SINK;
                    } else if need_master
                        && !node.serial.is_empty()
                        && routing::endpoint_available(graph, node, Direction::Recording)
                    {
                        f |= F_REC_AVAIL;
                    }
                }
                _ if node.is_monitor_endpoint() => f |= F_MON_OR_SINK,
                _ => (),
            }
            flags[i] = f;
        }
        let mut sinks = FastMap::default();
        sinks.reserve(raw_sinks.len().min(512));
        for &i in raw_sinks
            .iter()
            .filter(|&&i| names[index.nodes[i].name.as_str()] == 1)
            .take(512)
        {
            sinks.insert(index.nodes[i].name.as_str(), i);
            flags[i] |= F_UNIQUE_SINK;
        }
        if has_virtual {
            streams_by_name.sort_unstable_by_key(|(name, _)| *name);
        } else {
            streams_by_name.clear();
            streams_by_group.clear();
            easyeffects_streams.clear();
        }
        let mut forward = vec![Adj::Empty; n];
        let mut reverse_rec = vec![Adj::Empty; if need_master { n } else { 0 }];
        for link in graph.live_links() {
            let in_i = index.idx(link.input_node);
            if !in_i.is_some_and(|i| flags[i] & F_MON != 0) {
                if let Some(o) = index.idx(link.output_node) {
                    forward[o].push(link.input_node);
                }
            }
            if let Some(i) = in_i.filter(|&i| flags[i] & F_REC_STREAM != 0) {
                reverse_rec[i].push(link.output_node);
            }
        }
        (
            Self {
                index,
                flags,
                sinks,
                raw_sinks,
                pb_streams,
                rec_streams,
                forward,
                reverse_rec,
                streams_by_name,
                streams_by_group,
                easyeffects_streams,
            },
            names,
        )
    }

    fn renderers(&self, output: &Node) -> Vec<&'a Node> {
        let same = |n: &Node| match (output.prop("client.id"), n.prop("client.id")) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let mut out = Vec::new();
        let mut add = |n: &'a Node| {
            if same(n) && !out.iter().any(|e: &&Node| e.id == n.id) {
                out.push(n);
            }
        };
        let start = self
            .streams_by_name
            .partition_point(|(n, _)| *n < output.name.as_str());
        for &(name, node) in &self.streams_by_name[start..] {
            let Some(suf) = name.strip_prefix(&output.name) else {
                break;
            };
            if suf.starts_with(['_', '-', '.']) {
                add(node);
            }
        }
        if let Some(nodes) = output
            .prop("node.link-group")
            .filter(|g| !g.is_empty())
            .and_then(|g| self.streams_by_group.get(g))
        {
            for &n in nodes {
                add(n);
            }
        }
        if output.name == "easyeffects_sink" {
            for &n in &self.easyeffects_streams {
                add(n);
            }
        }
        out
    }

    fn volume(&self, output: &'a Node) -> &'a Node {
        if is_direct_gain(output) {
            return output;
        }
        let mut targets = BTreeSet::new();
        for r in self.renderers(output) {
            if let Some(ri) = self.index.idx(r.id) {
                for &id in self.forward[ri].as_slice() {
                    if self
                        .index
                        .idx(id)
                        .is_some_and(|i| self.flags[i] & F_UNIQUE_SINK != 0)
                    {
                        targets.insert(id);
                    }
                }
            }
        }
        if output.name == "easyeffects_sink"
            && !self.walk_effects(
                output.id,
                &mut FastSet::default(),
                &mut FastSet::default(),
                &mut targets,
                &mut 128,
            )
        {
            return output;
        }
        if targets.len() != 1 {
            return output;
        }
        self.index.node(*targets.first().unwrap()).unwrap_or(output)
    }

    fn mute_target(&self, sink: &'a Node) -> &'a Node {
        let vol = self.volume(sink);
        if vol.audio.muted.is_some() && !vol.serial.is_empty() {
            vol
        } else {
            sink
        }
    }

    fn walk_effects(
        &self,
        id: u32,
        vis: &mut FastSet<u32>,
        done: &mut FastSet<u32>,
        targets: &mut BTreeSet<u32>,
        budget: &mut usize,
    ) -> bool {
        if done.contains(&id) {
            return true;
        }
        if *budget == 0 || !vis.insert(id) {
            return false;
        }
        *budget -= 1;
        if let Some(idx) = self.index.idx(id) {
            for &next in self.forward[idx].as_slice() {
                let Some(ni) = self.index.idx(next) else {
                    return false;
                };
                if self.flags[ni] & F_UNIQUE_SINK != 0 {
                    targets.insert(next);
                } else if self.index.nodes[ni]
                    .prop_eq("application.id", "com.github.wwmm.easyeffects")
                    && !self.walk_effects(next, vis, done, targets, budget)
                {
                    return false;
                }
            }
        }
        vis.remove(&id);
        done.insert(id);
        true
    }
}

#[derive(Default)]
pub struct MasterTargets<'a> {
    pub outputs: BTreeMap<u32, &'a Node>,
    pub inputs: BTreeMap<u32, &'a Node>,
    pub unmutable_outputs: bool,
    pub unmutable_inputs: bool,
    pub default_output_unmutable: bool,
    pub default_input_unmutable: bool,
    pub recording_active: bool,
    pub recording_muted: bool,
}
impl<'a> MasterTargets<'a> {
    pub fn nodes(&self, include_outputs: bool) -> impl Iterator<Item = &'a Node> + '_ {
        self.outputs
            .values()
            .filter(move |_| include_outputs)
            .chain(self.inputs.values())
            .copied()
    }
    pub fn unsupported(&self, include_outputs: bool) -> bool {
        self.unmutable_inputs
            || self.default_input_unmutable
            || (include_outputs && (self.unmutable_outputs || self.default_output_unmutable))
    }
    pub fn any_audible(&self, include_outputs: bool) -> bool {
        (self.recording_active && !self.recording_muted)
            || (include_outputs && self.unmutable_outputs)
            || self
                .nodes(include_outputs)
                .any(|n| n.audio.muted == Some(false))
    }
}

pub fn master_targets<'a>(graph: &'a Graph) -> MasterTargets<'a> {
    let mut result = MasterTargets::default();
    if !graph.ready || !graph.connected || graph.nodes.len() > 4096 || graph.links.len() > 8192 {
        return result;
    }
    let (view, names) = View::build(graph, true);
    let n = view.index.nodes.len();
    if let Some(name) = routing::default_name(graph, Direction::Playback) {
        if let Some(&i) = view.sinks.get(name.as_str()) {
            let vol = view.mute_target(view.index.nodes[i]);
            if !vol.serial.is_empty() {
                if vol.audio.muted.is_some() {
                    result.outputs.insert(vol.id, vol);
                } else {
                    result.default_output_unmutable = true;
                }
            }
        } else if names.get(name.as_str()).copied().unwrap_or(0) > 1
            && view
                .raw_sinks
                .iter()
                .any(|&i| view.index.nodes[i].name == name)
        {
            result.default_output_unmutable = true;
        }
    }
    let mut default_source = None;
    if let Some(name) = routing::default_name(graph, Direction::Recording) {
        let count = names.get(name.as_str()).copied().unwrap_or(0);
        if count == 1 {
            if let Some((_, &src)) = view
                .index
                .nodes
                .iter()
                .enumerate()
                .find(|(i, n)| n.name == name && view.flags[*i] & F_REC_AVAIL != 0)
            {
                default_source = Some(src);
                if src.audio.muted.is_some() {
                    result.inputs.insert(src.id, src);
                } else {
                    result.default_input_unmutable = true;
                }
            }
        } else if count > 1
            && view.index.nodes.iter().any(|n| {
                n.name == name && routing::endpoint_available(graph, n, Direction::Recording)
            })
        {
            result.default_input_unmutable = true;
        }
    }
    let mut sink_cache = vec![None; n];
    let (mut stamps, mut stamp, mut pending) = (vec![0u32; n], 0u32, Vec::with_capacity(8));
    for &si in &view.pb_streams {
        let stream = view.index.nodes[si];
        pending.clear();
        pending.push(stream.id);
        stamp += 1;
        let (mut found_sink, mut unresolved) = (false, false);
        while let Some(id) = pending.pop() {
            let Some(idx) = view.index.idx(id) else {
                unresolved = true;
                continue;
            };
            if stamps[idx] == stamp {
                continue;
            }
            stamps[idx] = stamp;
            if view.flags[idx] & F_PB_EP != 0 {
                found_sink = true;
                let tgt =
                    *sink_cache[idx].get_or_insert_with(|| view.mute_target(view.index.nodes[idx]));
                if tgt.audio.muted.is_some() && !tgt.serial.is_empty() {
                    result.outputs.insert(tgt.id, tgt);
                } else {
                    unresolved = true;
                }
            } else {
                let next = view.forward[idx].as_slice();
                if !next.is_empty() {
                    pending.extend_from_slice(next);
                } else if idx != si {
                    unresolved = true;
                }
            }
        }
        if !found_sink || unresolved {
            if stream.audio.muted.is_some() && !stream.serial.is_empty() {
                result.outputs.insert(stream.id, stream);
            } else if !view.forward[si].as_slice().is_empty() && stream.audio.muted != Some(true) {
                result.unmutable_outputs = true;
            }
        }
    }
    let mut all_silenced = true;
    for &si in &view.rec_streams {
        let stream = view.index.nodes[si];
        let mut monitor = stream.prop_bool("stream.capture.sink");
        let (mut found, mut unresolved, mut silent) = (false, false, true);
        for &id in view.reverse_rec[si].as_slice() {
            match view.index.idx(id) {
                Some(i) if view.flags[i] & F_MON_OR_SINK != 0 => monitor = true,
                Some(i) if view.flags[i] & F_REC_AVAIL != 0 => {
                    let source = view.index.nodes[i];
                    found = true;
                    if let Some(muted) = source.audio.muted {
                        result.inputs.insert(source.id, source);
                        silent &= muted;
                    } else {
                        unresolved = true;
                    }
                }
                _ => unresolved = true,
            }
        }
        if monitor && !found && !unresolved {
            continue;
        }
        result.recording_active = true;
        if !found || unresolved {
            silent = false;
            if !stream.serial.is_empty() && stream.audio.muted.is_some() {
                result.inputs.insert(stream.id, stream);
            } else if stream.audio.muted != Some(true) {
                result.unmutable_inputs = true;
            }
        }
        all_silenced &= stream.audio.muted == Some(true) || silent;
    }
    result.recording_muted = if result.recording_active {
        all_silenced
    } else {
        default_source.is_some_and(|n| n.audio.muted == Some(true))
    };
    result
}

pub fn master_snapshot(graph: &Graph) -> Value {
    let t = master_targets(graph);
    json!({
        "hasOutput": !t.outputs.is_empty() || t.unmutable_outputs,
        "hasInput": !t.inputs.is_empty() || t.recording_active,
        "anyAudible": t.any_audible(true),
        "recordingActive": t.recording_active,
        "recordingMuted": t.recording_muted,
    })
}

fn build_virtual_inputs(graph: &Graph, names: &FastMap<&str, u32>) -> Value {
    let mut out = serde_json::Map::new();
    for node in graph.nodes.values() {
        if out.len() >= 64 {
            break;
        }
        if !virtual_input(node)
            || names.get(node.name.as_str()).copied() != Some(1)
            || !native::catalog::input_available(graph, node)
        {
            continue;
        }
        let volumes: Vec<f64> = node
            .audio
            .volumes
            .iter()
            .take(64)
            .map(|&v| if v.is_finite() && v > 0.0 { v } else { 0.0 })
            .collect();
        let volume = volumes.iter().copied().fold(0.0_f64, f64::max);
        let channels: Vec<u32> = node.audio.channels.iter().take(64).copied().collect();
        out.insert(
            node.id.to_string(),
            json!({
                "id": node.id,
                "serial": node.serial,
                "name": node.name,
                "generation": graph.generation,
                "volume": volume,
                "muted": node.audio.muted.unwrap_or(false),
                "volumes": volumes,
                "channels": channels,
                "channelCount": volumes.len(),
                "known": true,
            }),
        );
    }
    Value::Object(out)
}

pub fn virtual_inputs_snapshot(graph: &Graph) -> Value {
    if !graph.ready || !graph.connected || graph.nodes.len() > 4096 || graph.links.len() > 8192 {
        return json!({});
    }
    if !graph.nodes.values().any(virtual_input) {
        return json!({});
    }
    let mut names: FastMap<&str, u32> = FastMap::default();
    names.reserve(graph.nodes.len());
    for node in graph.nodes.values() {
        *names.entry(node.name.as_str()).or_default() += 1;
    }
    build_virtual_inputs(graph, &names)
}

pub fn snapshot(graph: &Graph) -> Value {
    if !graph.ready || !graph.connected || graph.nodes.len() > 4096 || graph.links.len() > 8192 {
        return json!({"availability": {}, "volume": null, "virtualInputs": {}});
    }
    let (view, names) = View::build(graph, false);
    let mut availability: BTreeMap<&str, bool> = view
        .raw_sinks
        .iter()
        .take(512)
        .map(|&i| {
            let n = view.index.nodes[i];
            (
                n.name.as_str(),
                names[n.name.as_str()] == 1 && native::catalog::output_available(graph, n),
            )
        })
        .collect();
    if let Some(&ti) = view.sinks.get(TUNING) {
        let tuning = view.index.nodes[ti];
        let rs = view.renderers(tuning);
        let declared = (rs.len() == 1)
            .then(|| {
                rs[0].prop("target.object").and_then(|v| {
                    only(
                        view.sinks
                            .values()
                            .map(|&i| view.index.nodes[i])
                            .filter(|n| n.name == v || n.serial == v),
                    )
                })
            })
            .flatten();
        let fronted = declared.unwrap_or_else(|| view.volume(tuning));
        if fronted.id != tuning.id {
            availability.insert(&fronted.name, false);
        }
    }
    let volume = routing::default_name(graph, Direction::Playback)
        .and_then(|name| view.sinks.get(name.as_str()).map(|&i| view.index.nodes[i]))
        .map(|src| json!({"source": src.identity(graph), "target": view.volume(src).identity(graph)}));
    let virtual_inputs = build_virtual_inputs(graph, &names);
    json!({"availability": availability, "volume": volume, "virtualInputs": virtual_inputs})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Link, MetadataValue};

    fn add(graph: &mut Graph, id: u32, name: &str, class: &str) {
        graph.nodes.insert(
            id,
            Node {
                id,
                serial: (id + 100).to_string(),
                name: name.into(),
                state: "Running".into(),
                properties: BTreeMap::from([
                    ("media.class".into(), class.into()),
                    ("client.id".into(), "1".into()),
                ]),
                ..Node::default()
            },
        );
    }
    fn select(graph: &mut Graph, name: &str) {
        graph.metadata.entry("default".into()).or_default().insert(
            "0:default.audio.sink".into(),
            MetadataValue {
                subject: 0,
                key: "default.audio.sink".into(),
                type_: "Spa:String:JSON".into(),
                value: json!({"name":name}).to_string(),
            },
        );
    }
    fn link(graph: &mut Graph, from: u32, to: u32) {
        let id = graph.links.len() as u32;
        graph.links.insert(
            id,
            Link {
                id,
                output_node: from,
                input_node: to,
                state: "Paused".into(),
            },
        );
    }
    fn graph() -> Graph {
        let mut graph = Graph {
            ready: true,
            connected: true,
            generation: "test".into(),
            ..Graph::default()
        };
        add(&mut graph, 1, "alsa_output.speakers", "Audio/Sink");
        add(&mut graph, 2, "headphones", "Audio/Sink");
        add(&mut graph, 3, TUNING, "Audio/Sink");
        add(
            &mut graph,
            4,
            "omarchy_speaker_tuning_output",
            "Stream/Output/Audio",
        );
        graph
            .nodes
            .get_mut(&4)
            .unwrap()
            .properties
            .insert("target.object".into(), "alsa_output.speakers".into());
        select(&mut graph, TUNING);
        graph
    }
    #[test]
    fn idle_tuning_hides_its_pinned_output_but_volume_follows_live_links_and_default() {
        let mut g = graph();
        assert_eq!(snapshot(&g)["availability"]["alsa_output.speakers"], false);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 3);
        link(&mut g, 4, 1);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 1);
        select(&mut g, "headphones");
        assert_eq!(snapshot(&g)["volume"]["source"]["id"], 2);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 2);
        g.nodes.remove(&3);
        assert_eq!(snapshot(&g)["availability"]["alsa_output.speakers"], true);
    }
    #[test]
    fn groups_ambiguous_targets_and_foreign_renderers_keep_their_own_gain() {
        let mut g = graph();
        link(&mut g, 4, 1);
        link(&mut g, 4, 2);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 3);
        g.links.remove(&1);
        g.nodes
            .get_mut(&4)
            .unwrap()
            .properties
            .insert("client.id".into(), "2".into());
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 3);
        let name = "omarchy_audio_group_0123456789abcdef";
        add(&mut g, 5, name, "Audio/Sink");
        add(&mut g, 6, &format!("{name}_output"), "Stream/Output/Audio");
        link(&mut g, 6, 1);
        select(&mut g, name);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 5);
    }
    #[test]
    fn replacement_duplicate_names_and_disconnect_invalidate_old_targets() {
        let mut g = graph();
        link(&mut g, 4, 1);
        g.nodes.get_mut(&1).unwrap().serial = "new-serial".into();
        assert_eq!(snapshot(&g)["volume"]["target"]["serial"], "new-serial");
        add(&mut g, 5, "alsa_output.speakers", "Audio/Sink");
        assert_eq!(snapshot(&g)["availability"]["alsa_output.speakers"], false);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 3);
        g.connected = false;
        assert_eq!(
            snapshot(&g),
            json!({"availability": {}, "volume": null, "virtualInputs": {}})
        );
    }
    #[test]
    fn easyeffects_native_filter_links_are_bounded_and_reject_cycles() {
        let mut g = graph();
        add(&mut g, 5, "easyeffects_sink", "Audio/Sink");
        select(&mut g, "easyeffects_sink");
        for id in 6..10 {
            add(&mut g, id, &format!("ee_{id}"), "Audio/Filter");
            g.nodes.get_mut(&id).unwrap().properties.insert(
                "application.id".into(),
                "com.github.wwmm.easyeffects".into(),
            );
            link(&mut g, id - 1, id);
        }
        link(&mut g, 9, 1);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 1);
        link(&mut g, 9, 6);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 5);
        g.links.clear();
        // A graph with many reconverging paths must not grow exponential work.
        for from in 5..9 {
            for to in from + 1..10 {
                link(&mut g, from, to);
            }
        }
        link(&mut g, 9, 1);
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 1);
        g.links.values_mut().for_each(|l| l.state = "Error".into());
        assert_eq!(snapshot(&g)["volume"]["target"]["id"], 5);
    }
    #[test]
    fn master_targets_cover_pinned_playback_and_recording_destinations() {
        let mut g = graph();
        select(&mut g, "alsa_output.speakers");
        add(&mut g, 10, "mic_default", "Audio/Source");
        add(&mut g, 11, "mic_pinned", "Audio/Source");
        add(&mut g, 12, "recorder", "Stream/Input/Audio");
        add(&mut g, 13, "player", "Stream/Output/Audio");
        g.metadata.entry("default".into()).or_default().insert(
            "0:default.audio.source".into(),
            MetadataValue {
                subject: 0,
                key: "default.audio.source".into(),
                type_: "Spa:String:JSON".into(),
                value: json!({"name":"mic_default"}).to_string(),
            },
        );
        // Mute default output and default mic; leave pinned mic and pinned output live.
        g.nodes.get_mut(&1).unwrap().audio.muted = Some(true);
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(true);
        g.nodes.get_mut(&2).unwrap().audio.muted = Some(false);
        g.nodes.get_mut(&11).unwrap().audio.muted = Some(false);
        link(&mut g, 11, 12);
        link(&mut g, 13, 2);

        let targets = master_targets(&g);
        assert!(targets.outputs.contains_key(&1));
        assert!(targets.outputs.contains_key(&2));
        assert!(targets.inputs.contains_key(&10));
        assert!(targets.inputs.contains_key(&11));
        assert!(targets.recording_active);
        assert!(!targets.recording_muted);
        assert_eq!(master_snapshot(&g)["anyAudible"], true);
        assert_eq!(master_snapshot(&g)["recordingMuted"], false);

        g.nodes.get_mut(&11).unwrap().audio.muted = Some(true);
        assert_eq!(master_snapshot(&g)["recordingMuted"], true);
        assert_eq!(master_snapshot(&g)["anyAudible"], true);

        g.nodes.get_mut(&2).unwrap().audio.muted = Some(true);
        assert_eq!(master_snapshot(&g)["anyAudible"], false);
    }

    #[test]
    fn master_mute_follows_filtered_playback_to_a_nondefault_sink() {
        let mut g = graph();
        select(&mut g, "alsa_output.speakers");
        add(&mut g, 10, "player", "Stream/Output/Audio");
        add(&mut g, 11, "filter", "Audio/Filter");
        g.nodes.get_mut(&1).unwrap().audio.muted = Some(true);
        g.nodes.get_mut(&2).unwrap().audio.muted = Some(false);
        link(&mut g, 10, 11);
        link(&mut g, 11, 2);
        for link in g.links.values_mut() {
            link.state = "Active".into();
        }

        let targets = master_targets(&g);
        assert!(targets.outputs.contains_key(&2));
        assert!(!targets.unsupported(true));
        assert_eq!(master_snapshot(&g)["anyAudible"], true);

        g.nodes.get_mut(&2).unwrap().audio.muted = Some(true);
        assert_eq!(master_snapshot(&g)["anyAudible"], false);

        g.nodes.get_mut(&2).unwrap().audio.muted = None;
        assert!(master_targets(&g).unsupported(true));
        assert_eq!(master_snapshot(&g)["anyAudible"], true);
    }

    #[test]
    fn master_mute_ignores_peak_taps_on_muted_playback_paths() {
        let mut g = graph();
        select(&mut g, "alsa_output.speakers");
        add(&mut g, 10, "player", "Stream/Output/Audio");
        add(&mut g, 11, "peak-meter", "Stream/Input/Audio");
        g.nodes.get_mut(&1).unwrap().audio.muted = Some(true);
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(false);
        g.nodes
            .get_mut(&11)
            .unwrap()
            .properties
            .insert("stream.monitor".into(), "true".into());
        link(&mut g, 10, 1);
        link(&mut g, 10, 11);

        assert!(!master_targets(&g).outputs.contains_key(&10));
        assert_eq!(master_snapshot(&g)["anyAudible"], false);

        add(&mut g, 12, "filter", "Audio/Filter");
        link(&mut g, 10, 12);
        link(&mut g, 12, 11);
        assert!(master_targets(&g).outputs.contains_key(&10));
        assert_eq!(master_snapshot(&g)["anyAudible"], true);
    }

    #[test]
    fn master_mute_requires_control_for_unresolved_playback_branches() {
        let mut g = graph();
        select(&mut g, "alsa_output.speakers");
        add(&mut g, 10, "player", "Stream/Output/Audio");
        add(&mut g, 11, "filter", "Audio/Filter");
        g.nodes.get_mut(&1).unwrap().audio.muted = Some(true);
        link(&mut g, 10, 1);
        link(&mut g, 10, 11);

        assert!(master_targets(&g).unsupported(true));
        assert!(!master_targets(&g).unsupported(false));
        assert_eq!(master_snapshot(&g)["anyAudible"], true);

        g.nodes.get_mut(&10).unwrap().audio.muted = Some(false);
        let targets = master_targets(&g);
        assert!(targets.outputs.contains_key(&10));
        assert!(!targets.unsupported(true));
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(true);
        assert_eq!(master_snapshot(&g)["anyAudible"], false);
    }

    #[test]
    fn master_targets_skip_sink_monitor_capture_and_fall_back_on_unmutable_sources() {
        let mut g = graph();
        select(&mut g, "alsa_output.speakers");
        add(&mut g, 10, "mic_default", "Audio/Source");
        add(&mut g, 11, "alsa_output.speakers.monitor", "Audio/Source");
        add(&mut g, 12, "desktop_capture", "Stream/Input/Audio");
        g.nodes.get_mut(&1).unwrap().audio.muted = Some(true);
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(false);
        g.nodes.get_mut(&12).unwrap().audio.muted = Some(false);
        // Desktop capture linked to a .monitor source without stream.capture.sink=true.
        link(&mut g, 11, 12);

        let targets = master_targets(&g);
        assert!(!targets.recording_active);
        assert!(!targets.inputs.contains_key(&12));

        // Individually muted recording stream on a muteable source must NOT enter inputs.
        add(&mut g, 13, "voice_chat", "Stream/Input/Audio");
        g.nodes.get_mut(&13).unwrap().audio.muted = Some(true);
        link(&mut g, 10, 13);
        let targets = master_targets(&g);
        assert!(targets.recording_active);
        assert!(targets.recording_muted);
        assert!(targets.inputs.contains_key(&10));
        assert!(!targets.inputs.contains_key(&13));

        // Unknown mute state on an idle default sink must not pin anyAudible to true.
        g.nodes.get_mut(&1).unwrap().audio.muted = None;
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(true);
        assert_eq!(master_snapshot(&g)["anyAudible"], false);

        // Source without a mute flag falls back to its linked recording streams when muteable.
        add(&mut g, 14, "voice_live", "Stream/Input/Audio");
        g.nodes.get_mut(&14).unwrap().audio.muted = Some(false);
        g.nodes.get_mut(&10).unwrap().audio.muted = None;
        link(&mut g, 10, 14);
        let targets = master_targets(&g);
        assert!(!targets.inputs.contains_key(&10));
        assert!(targets.inputs.contains_key(&13));
        assert!(targets.inputs.contains_key(&14));
        assert!(!targets.unmutable_inputs);
        assert!(targets.recording_active);
        assert!(!targets.recording_muted);
        assert_eq!(master_snapshot(&g)["anyAudible"], true);
        assert_eq!(master_snapshot(&g)["recordingMuted"], false);

        // When neither source nor recording stream exposes mute, capture is marked unmutable.
        g.nodes.get_mut(&14).unwrap().audio.muted = None;
        let targets = master_targets(&g);
        assert!(targets.unmutable_inputs);
        assert!(targets.recording_active);
        assert!(!targets.recording_muted);
        assert_eq!(master_snapshot(&g)["anyAudible"], true);
        assert_eq!(master_snapshot(&g)["recordingMuted"], false);
    }

    #[test]
    fn master_mute_requires_recorder_fallback_for_unresolved_input_branches() {
        let mut g = graph();
        add(&mut g, 10, "microphone", "Audio/Source");
        add(&mut g, 11, "recorder", "Stream/Input/Audio");
        add(&mut g, 12, "filter", "Audio/Filter");
        add(&mut g, 13, "speakers.monitor", "Audio/Source");
        g.nodes.get_mut(&10).unwrap().audio.muted = Some(true);
        link(&mut g, 10, 11);
        link(&mut g, 13, 11);
        let targets = master_targets(&g);
        assert!(targets.recording_muted);
        assert!(!targets.inputs.contains_key(&11));

        for unresolved in [12, 14] {
            link(&mut g, unresolved, 11);
            g.nodes.get_mut(&11).unwrap().audio.muted = None;
            let targets = master_targets(&g);
            assert!(targets.unsupported(false));
            assert!(targets.any_audible(false));
            assert!(!targets.recording_muted);

            g.nodes.get_mut(&11).unwrap().audio.muted = Some(false);
            let targets = master_targets(&g);
            assert!(targets.inputs.contains_key(&10));
            assert!(targets.inputs.contains_key(&11));
            assert!(!targets.unsupported(false));
            assert!(!targets.recording_muted);

            g.nodes.get_mut(&11).unwrap().audio.muted = Some(true);
            assert!(master_targets(&g).recording_muted);
            g.links.retain(|_, l| l.output_node != unresolved);
        }

        g.links.clear();
        link(&mut g, 13, 11);
        g.nodes
            .get_mut(&11)
            .unwrap()
            .properties
            .insert("stream.capture.sink".into(), "true".into());
        assert!(!master_targets(&g).recording_active);

        link(&mut g, 14, 11);
        g.nodes.get_mut(&11).unwrap().audio.muted = Some(false);
        let targets = master_targets(&g);
        assert!(targets.recording_active);
        assert!(targets.inputs.contains_key(&11));
        assert!(!targets.recording_muted);
    }

    #[test]
    fn virtual_inputs_snapshot_exposes_levels_and_excludes_invalid_nodes() {
        let mut g = graph();
        // Stereo virtual source with known perceptual levels and mute.
        add(&mut g, 20, "easyeffects_source", "Audio/Source/Virtual");
        {
            let n = g.nodes.get_mut(&20).unwrap();
            n.audio.volumes = vec![0.4, 0.75];
            n.audio.channels = vec![3, 4];
            n.audio.muted = Some(false);
        }
        // Virtual source with known mute only (no channelVolumes yet).
        add(&mut g, 21, "platform_mic_muted", "Audio/Source/Virtual");
        g.nodes.get_mut(&21).unwrap().audio.muted = Some(true);
        // Regular typed source must not appear in virtualInputs.
        add(&mut g, 22, "alsa_input.usb", "Audio/Source");
        g.nodes.get_mut(&22).unwrap().audio.volumes = vec![0.9];
        g.nodes.get_mut(&22).unwrap().audio.muted = Some(false);
        // Unknown audio state (neither volumes nor mute) is excluded.
        add(&mut g, 23, "virtual_unknown", "Audio/Source/Virtual");
        // Monitor virtual sources are excluded (by suffix or device.class).
        add(&mut g, 24, "sink.monitor", "Audio/Source/Virtual");
        g.nodes.get_mut(&24).unwrap().audio.muted = Some(false);
        add(&mut g, 25, "monitor_class_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&25).unwrap().audio.muted = Some(false);
        g.nodes
            .get_mut(&25)
            .unwrap()
            .properties
            .insert("device.class".into(), "monitor".into());
        // Internal nodes are excluded.
        add(&mut g, 26, "quickshell", "Audio/Source/Virtual");
        g.nodes.get_mut(&26).unwrap().audio.muted = Some(false);
        add(&mut g, 27, "internal_app_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&27).unwrap().audio.muted = Some(false);
        g.nodes
            .get_mut(&27)
            .unwrap()
            .properties
            .insert("application.id".into(), "ssupt.audio-control".into());
        // Duplicate names are excluded.
        add(&mut g, 28, "dup_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&28).unwrap().audio.muted = Some(false);
        add(&mut g, 29, "dup_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&29).unwrap().audio.muted = Some(false);
        // Unready node (empty state) and non-numeric serial are excluded.
        add(&mut g, 30, "unready_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&30).unwrap().audio.muted = Some(false);
        g.nodes.get_mut(&30).unwrap().state.clear();
        add(&mut g, 31, "bad_serial_virtual", "Audio/Source/Virtual");
        g.nodes.get_mut(&31).unwrap().audio.muted = Some(false);
        g.nodes.get_mut(&31).unwrap().serial = "not-digits".into();

        let snap = snapshot(&g);
        let vi = &snap["virtualInputs"];
        assert_eq!(vi, &virtual_inputs_snapshot(&g));
        let obj = vi.as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert_eq!(
            vi["20"],
            json!({
                "id": 20,
                "serial": "120",
                "name": "easyeffects_source",
                "generation": "test",
                "volume": 0.75,
                "muted": false,
                "volumes": [0.4, 0.75],
                "channels": [3, 4],
                "channelCount": 2,
                "known": true,
            })
        );
        assert_eq!(
            vi["21"],
            json!({
                "id": 21,
                "serial": "121",
                "name": "platform_mic_muted",
                "generation": "test",
                "volume": 0.0,
                "muted": true,
                "volumes": [],
                "channels": [],
                "channelCount": 0,
                "known": true,
            })
        );

        g.ready = false;
        assert_eq!(virtual_inputs_snapshot(&g), json!({}));
    }

    #[test]
    fn virtual_inputs_snapshot_caps_entries_at_64() {
        let mut g = graph();
        for id in 100..180 {
            add(
                &mut g,
                id,
                &format!("virtual_mic_{id}"),
                "Audio/Source/Virtual",
            );
            let n = g.nodes.get_mut(&id).unwrap();
            n.audio.volumes = vec![0.5];
            n.audio.muted = Some(false);
        }
        let snap = snapshot(&g);
        assert_eq!(snap["virtualInputs"].as_object().unwrap().len(), 64);
        assert_eq!(snap["virtualInputs"], virtual_inputs_snapshot(&g));
    }
}
