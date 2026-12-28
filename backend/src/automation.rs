//! Event-driven rule and output-group reconciliation. A UI subscription is a
//! lease: disabling the plugin prevents new automatic changes.
use crate::native::{Graph, Node, catalog};
use crate::routing::{self, Direction, LinkTargets, Mode};
use crate::storage::{self, FastMap};
use serde::Serialize;
use serde_json::Value;

fn app_raw(node: &Node) -> &str {
    [
        "application.name",
        "node.description",
        "media.name",
        "node.name",
    ]
    .iter()
    .find_map(|k| node.prop(k).filter(|v| !v.is_empty()))
    .unwrap_or(&node.name)
}
pub fn app(node: &Node) -> String {
    let mut out = String::new();
    storage::push_clean_label(&mut out, app_raw(node), 120, true);
    out
}

fn node_name_counts(graph: &Graph) -> FastMap<&str, usize> {
    let mut counts = FastMap::default();
    counts.reserve(graph.nodes.len());
    // WirePlumber targets must be unambiguous across all classes, even unbound nodes.
    for node in graph.nodes.values() {
        *counts.entry(node.name.as_str()).or_default() += 1;
    }
    counts
}

// Keep the cache and planner in sync. Standby headset inputs accept overrides only.
fn eligible_target(
    graph: &Graph,
    node: &Node,
    counts: &FastMap<&str, usize>,
) -> Option<(Direction, bool)> {
    let dir = routing::endpoint_direction(node)?;
    if counts.get(node.name.as_str()) != Some(&1)
        || !routing::is_u64_str(&node.serial)
        || !storage::is_valid_id(&node.name, 160)
    {
        return None;
    }
    let live = routing::endpoint_available(graph, node, dir);
    (live || (dir == Direction::Recording && catalog::input_route_available(graph, node)))
        .then_some((dir, live))
}

pub fn signature(graph: &Graph, rules: &Value) -> String {
    let apps = rules["appRules"].as_array();
    let pending = rules["pendingDefaultRoutes"]
        .as_array()
        .is_some_and(|p| !p.is_empty());
    let has_routes = pending || apps.is_some_and(|a| !a.is_empty());
    let routes = has_routes.then(|| {
        let counts = node_name_counts(graph);
        let mut streams = Vec::new();
        let mut targets = Vec::new();
        for node in graph.nodes.values() {
            if node.class().starts_with("Stream/") {
                if let Some(dir) = routing::stream_direction(node) {
                    streams.push((node.id, &node.serial, dir.name(), app(node)));
                }
            } else if let Some((dir, live)) = eligible_target(graph, node, &counts) {
                targets.push((node.id, &node.serial, &node.name, dir.name(), live));
            }
        }
        (streams, targets, routing::snapshot(graph))
    });
    let defaults = pending.then(|| {
        [Direction::Playback, Direction::Recording].map(|d| routing::default_name(graph, d))
    });
    serde_json::to_string(&(
        &graph.generation,
        graph.ready,
        routes,
        &rules["appRules"],
        &rules["pendingDefaultRoutes"],
        defaults,
        &rules["outputGroups"],
    ))
    .unwrap()
}

pub fn group_signature(graph: &Graph, rules: &Value) -> String {
    let default = routing::default_name(graph, Direction::Playback);
    let (mut nodes, mut usage, mut slaves) = (Vec::new(), Vec::new(), Vec::new());
    let (mut sinks, mut outputs) = (FastMap::default(), FastMap::default());
    for n in graph.nodes.values() {
        let class = n.class();
        let slave =
            class == "Stream/Output/Audio" && n.name.starts_with("output.omarchy_audio_group_");
        if class == "Audio/Sink" || slave {
            nodes.push((n.id, &n.serial, &n.name, !n.state.is_empty()));
        }
        if storage::group_sink(&n.name) {
            sinks.insert(n.id, usage.len());
            usage.push((n.id, default.as_ref() == Some(&n.name), Vec::new()));
        }
        if slave {
            outputs.insert(n.id, slaves.len());
            slaves.push((n.id, Vec::new()));
        }
    }
    // Preserve node and link order while collecting dependencies in one pass.
    if !usage.is_empty() || !slaves.is_empty() {
        for link in graph.live_links() {
            if let Some(&i) = sinks.get(&link.input_node) {
                usage[i].2.push(link.output_node);
            }
            if let Some(&i) = outputs.get(&link.output_node) {
                slaves[i].1.push(link.input_node);
            }
        }
    }
    serde_json::to_string(&(
        &graph.generation,
        nodes,
        &rules["outputGroups"],
        usage,
        slaves,
    ))
    .unwrap()
}

pub struct PlannedRoute {
    pub key: String,
    pub set: routing::Set,
    pub clear_pending: Option<(String, String)>,
}

// Only overrides have a trailing availability bit in the comparison key.
#[derive(Serialize)]
struct RouteKey<'a>(
    &'a str,
    u32,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    u32,
    &'a str,
    &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] Option<bool>,
);

pub fn routes(graph: &Graph, rules: &Value) -> Vec<PlannedRoute> {
    let mut plans = FastMap::default();
    let mut endpoints = FastMap::default();
    let mut streams = Vec::new();
    let apps = rules["appRules"].as_array().map_or(&[][..], Vec::as_slice);
    let pending = rules["pendingDefaultRoutes"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if apps.is_empty() && pending.is_empty() {
        return Vec::new();
    }
    let name_counts = node_name_counts(graph);
    for node in graph
        .nodes
        .values()
        .filter(|n| !n.serial.is_empty() && !n.state.is_empty())
    {
        if node.class().starts_with("Stream/") {
            if let Some(dir) = routing::stream_direction(node) {
                streams.push((node, dir));
            }
        } else if let Some((dir, live)) = eligible_target(graph, node, &name_counts) {
            let name = node.name.as_str();
            endpoints.insert((dir.name(), name, Mode::Override as usize), (node, live));
            if live {
                endpoints.insert((dir.name(), name, Mode::Default as usize), (node, live));
            }
        }
    }
    // Resolve each rule once for all matching streams. An unavailable override
    // still shadows later rules and pending defaults for the same application.
    let defaults =
        [Direction::Playback, Direction::Recording].map(|dir| routing::default_name(graph, dir));
    for (mode, records) in [(Mode::Override, apps), (Mode::Default, pending)] {
        for entry in records {
            let (Some(app), Some(dir)) = (entry["app"].as_str(), entry["direction"].as_str())
            else {
                continue;
            };
            let name = match mode {
                Mode::Override => entry["target"].as_str(),
                Mode::Default => defaults[usize::from(dir == "recording")].as_deref(),
            };
            let target = name
                .and_then(|name| endpoints.get(&(dir, name, mode as usize)))
                .copied();
            plans.entry((app, dir)).or_insert((mode, target));
        }
    }
    let links = LinkTargets::build(graph, true);
    let mut result = Vec::with_capacity(streams.len());
    let mut app = String::with_capacity(64);
    for (stream, dir) in streams {
        app.clear();
        storage::push_clean_label(&mut app, app_raw(stream), 120, true);
        let Some(&(mode, Some((target, live)))) = plans.get(&(app.as_str(), dir.name())) else {
            continue;
        };
        let pinned = mode == Mode::Override;
        if pinned
            && live
            && links
                .lookup(stream.id, dir)
                .ok()
                .flatten()
                .is_some_and(|n| n.id == target.id && n.serial == target.serial)
            && links.is_explicit(stream).unwrap_or(false)
        {
            continue;
        }
        let key = RouteKey(
            &graph.generation,
            stream.id,
            &stream.serial,
            &app,
            dir.name(),
            if pinned { "override" } else { "default" },
            target.id,
            &target.serial,
            &target.name,
            pinned.then_some(live),
        );
        result.push(PlannedRoute {
            key: serde_json::to_string(&key).unwrap(),
            set: routing::Set {
                identity: stream.identity(graph),
                target: target.identity(graph),
                mode,
            },
            clear_pending: (!pinned).then(|| (app.clone(), dir.name().into())),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::MetadataValue;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn pending_default_routes_plan_follow_default_when_app_appears() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        graph.nodes.insert(
            1,
            Node {
                id: 1,
                serial: "101".into(),
                name: "output_a".into(),
                state: "Idle".into(),
                properties: BTreeMap::from([("media.class".into(), "Audio/Sink".into())]),
                ..Node::default()
            },
        );
        graph.nodes.insert(
            2,
            Node {
                id: 2,
                serial: "102".into(),
                name: "player".into(),
                state: "Running".into(),
                properties: BTreeMap::from([
                    ("media.class".into(), "Stream/Output/Audio".into()),
                    ("application.name".into(), "Player".into()),
                ]),
                ..Node::default()
            },
        );
        graph.metadata.insert(
            "default".into(),
            BTreeMap::from([(
                "0:default.audio.sink".into(),
                MetadataValue {
                    subject: 0,
                    key: "default.audio.sink".into(),
                    type_: "Spa:String:JSON".into(),
                    value: json!({"name": "output_a"}).to_string(),
                },
            )]),
        );
        let rules = json!({
            "appRules": [],
            "pendingDefaultRoutes": [{"app": "player", "direction": "playback"}]
        });
        let planned = routes(&graph, &rules);
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].set.mode, crate::routing::Mode::Default);
        assert_eq!(planned[0].set.target.id, 1);
        assert_eq!(
            planned[0].clear_pending,
            Some(("player".into(), "playback".into()))
        );
    }
}
