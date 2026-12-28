//! Device profiles and endpoint ports derived from SPA parameters.
use super::{Device, Graph, Identity, Node};
use crate::protocol::only;
use crate::storage::{FastMap, FastSet, clean_label, is_valid_id};
use pipewire::spa;
use serde_json::{Value as Json, json};
use spa::pod::{Object, Value, ValueArray};
use spa::sys;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Catalog {
    profiles: BTreeMap<u32, Profile>,
    active_profile: BTreeMap<u32, i32>,
    ports: BTreeMap<u32, Port>,
    active_routes: BTreeMap<u32, (i32, i32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Profile {
    pub index: i32,
    pub name: String,
    label: String,
    priority: i32,
    available: bool,
    pub sinks: i32,
    pub sources: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Port {
    pub index: i32,
    pub name: String,
    label: String,
    direction: u32,
    priority: i32,
    available: bool,
    profiles: Vec<i32>,
    devices: Vec<i32>,
}

fn field(object: &Object, key: u32) -> Option<&Value> {
    only(object.properties.iter().filter(|p| p.key == key)).map(|p| &p.value)
}
fn integer(object: &Object, key: u32) -> Option<i32> {
    match field(object, key)? {
        Value::Int(v) if *v >= 0 => Some(*v),
        _ => None,
    }
}
fn text(object: &Object, key: u32) -> &str {
    match field(object, key) {
        Some(Value::String(v)) => v.as_str(),
        _ => "",
    }
}
fn indexes(object: &Object, key: u32) -> Vec<i32> {
    match field(object, key) {
        Some(Value::ValueArray(ValueArray::Int(v)))
            if v.len() <= 256 && v.iter().all(|i| *i >= 0) =>
        {
            v.clone()
        }
        _ => vec![],
    }
}
fn common_meta(
    o: &Object,
    k_idx: u32,
    k_name: u32,
    k_desc: u32,
    k_prio: u32,
    k_avail: u32,
) -> Option<(i32, String, String, i32, bool)> {
    let idx = integer(o, k_idx)?;
    let name = text(o, k_name);
    if !is_valid_id(name, 160) {
        return None;
    }
    let desc = clean_label(text(o, k_desc), 160);
    let label = if desc.is_empty() { name.into() } else { desc };
    let prio = integer(o, k_prio)
        .filter(|p| *p <= 1_000_000_000)
        .unwrap_or(0);
    let avail =
        !matches!(field(o, k_avail), Some(Value::Id(v)) if v.0 == sys::SPA_PARAM_AVAILABILITY_no);
    Some((idx, name.into(), label, prio, avail))
}

impl Catalog {
    pub(super) fn profile(&self) -> Option<i32> {
        self.active_profile.values().next().copied()
    }
    pub fn clear(&mut self, param: u32) {
        self.update(param, None);
    }
    /// Drain one parameter batch. Clone the shared catalog only for changed values.
    pub fn update(&mut self, param: u32, current: Option<&mut Arc<Self>>) -> bool {
        macro_rules! drain {
            ($field:ident) => {{
                let next = std::mem::take(&mut self.$field);
                let Some(catalog) = current else { return false };
                if catalog.$field == next {
                    return false;
                }
                Arc::make_mut(catalog).$field = next;
                true
            }};
        }
        match param {
            sys::SPA_PARAM_EnumProfile => drain!(profiles),
            sys::SPA_PARAM_Profile => drain!(active_profile),
            sys::SPA_PARAM_EnumRoute => drain!(ports),
            sys::SPA_PARAM_Route => drain!(active_routes),
            _ => false,
        }
    }

    pub fn read(&mut self, param: u32, index: u32, object: &Object) {
        if object.id != param {
            return;
        }
        let profile = object.type_ == sys::SPA_TYPE_OBJECT_ParamProfile;
        let route = object.type_ == sys::SPA_TYPE_OBJECT_ParamRoute;
        match param {
            sys::SPA_PARAM_Profile if profile => insert(&mut self.active_profile, index, 2, || {
                integer(object, sys::SPA_PARAM_PROFILE_index)
            }),
            sys::SPA_PARAM_Route if route => insert(&mut self.active_routes, index, 256, || {
                integer(object, sys::SPA_PARAM_ROUTE_index)
                    .zip(integer(object, sys::SPA_PARAM_ROUTE_device))
            }),
            sys::SPA_PARAM_EnumProfile if profile => {
                insert(&mut self.profiles, index, 256, || read_profile(object))
            }
            sys::SPA_PARAM_EnumRoute if route => {
                insert(&mut self.ports, index, 256, || read_port(object))
            }
            _ => (),
        }
    }
}

pub(super) fn insert<T>(
    table: &mut BTreeMap<u32, T>,
    index: u32,
    limit: usize,
    read: impl FnOnce() -> Option<T>,
) {
    if table.len() < limit || table.contains_key(&index) {
        if let Some(value) = read() {
            table.insert(index, value);
        }
    }
}

fn read_profile(o: &Object) -> Option<Profile> {
    let (index, name, label, priority, available) = common_meta(
        o,
        sys::SPA_PARAM_PROFILE_index,
        sys::SPA_PARAM_PROFILE_name,
        sys::SPA_PARAM_PROFILE_description,
        sys::SPA_PARAM_PROFILE_priority,
        sys::SPA_PARAM_PROFILE_available,
    )?;
    let (mut sinks, mut sources) = (0, 0);
    if let Some(Value::Struct(classes)) = field(o, sys::SPA_PARAM_PROFILE_classes) {
        for class in classes.iter().take(64) {
            let Value::Struct(values) = class else {
                continue;
            };
            if let [Value::String(kind), Value::Int(count), ..] = values.as_slice() {
                let count = if (0..=64).contains(count) { *count } else { 0 };
                match kind.as_str() {
                    "Audio/Sink" => sinks = count,
                    "Audio/Source" => sources = count,
                    _ => (),
                }
            }
        }
    }
    Some(Profile {
        index,
        name,
        label,
        priority,
        available,
        sinks,
        sources,
    })
}

fn read_port(o: &Object) -> Option<Port> {
    let (index, name, label, priority, available) = common_meta(
        o,
        sys::SPA_PARAM_ROUTE_index,
        sys::SPA_PARAM_ROUTE_name,
        sys::SPA_PARAM_ROUTE_description,
        sys::SPA_PARAM_ROUTE_priority,
        sys::SPA_PARAM_ROUTE_available,
    )?;
    let Value::Id(dir) = field(o, sys::SPA_PARAM_ROUTE_direction)? else {
        return None;
    };
    if dir.0 > 1 {
        return None;
    }
    Some(Port {
        index,
        name,
        label,
        priority,
        available,
        direction: dir.0,
        profiles: indexes(o, sys::SPA_PARAM_ROUTE_profiles),
        devices: indexes(o, sys::SPA_PARAM_ROUTE_devices),
    })
}

pub fn ready(graph: &Graph) -> bool {
    graph.ready && graph.devices.values().all(|d| d.catalog_ready)
}

pub(crate) fn bluetooth_input_loopback(node: &Node) -> bool {
    matches!(node.class(), "Audio/Source" | "Audio/Source/Virtual") && node.is_bluez_loopback()
}

fn bluetooth_loopback_card<'a>(graph: &'a Graph, node: &Node) -> Option<Card<'a>> {
    let device = graph
        .devices
        .get(&node.prop_u32("device.id")?)
        .filter(|d| d.catalog_ready)?;
    card(graph, device).filter(|c| c.bluetooth)
}

pub(crate) fn input_available(graph: &Graph, node: &Node) -> bool {
    !bluetooth_input_loopback(node)
        || bluetooth_loopback_card(graph, node)
            .and_then(|c| c.active)
            .is_some_and(|p| p.sources > 0)
}

pub(crate) fn input_route_available(graph: &Graph, node: &Node) -> bool {
    if !bluetooth_input_loopback(node) {
        return true;
    }
    let Some(card) = bluetooth_loopback_card(graph, node) else {
        return false;
    };
    let Some(active) = card.active else {
        return false;
    };
    active.sources > 0
        || (active.sinks > 0
            && super::metadata::value(
                graph,
                "sm-settings",
                "bluetooth.autoswitch-to-headset-profile",
            )
            .is_some_and(|s| s.value.trim() == "true")
            && card.choices.iter().any(|p| p.sources > 0))
}

fn input_loopbacks_matching(graph: &Graph, available: fn(&Graph, &Node) -> bool) -> Json {
    json!(
        graph
            .nodes
            .values()
            .filter(|n| !n.serial.is_empty() && bluetooth_input_loopback(n) && available(graph, n))
            .map(|n| (n.id, &n.serial))
            .collect::<BTreeMap<_, _>>()
    )
}
pub(crate) fn input_loopbacks(graph: &Graph) -> Json {
    input_loopbacks_matching(graph, input_available)
}
pub(crate) fn recording_route_loopbacks(graph: &Graph) -> Json {
    input_loopbacks_matching(graph, input_route_available)
}

// No ports, or an unknown availability, stays selectable as in PipeWire Pulse.
pub fn output_available(graph: &Graph, node: &Node) -> bool {
    let (Some(device), Some(pd)) = (
        node.prop_u32("device.id")
            .and_then(|id| graph.devices.get(&id))
            .filter(|d| d.catalog_ready),
        node.prop_i32("card.profile.device"),
    ) else {
        return true;
    };
    let mut ports = device
        .catalog
        .ports
        .values()
        .filter(|p| p.direction == sys::SPA_DIRECTION_OUTPUT && p.devices.contains(&pd))
        .peekable();
    ports.peek().is_none() || ports.any(|p| p.available)
}

pub(super) struct Endpoint<'a> {
    pub device: &'a Device,
    pub profile_device: i32,
    pub direction: &'static str,
    pub active: Option<&'a Port>,
    pub choices: Vec<&'a Port>,
}

fn endpoint_with<'a>(
    graph: &'a Graph,
    node: &Node,
    device: &'a Device,
    unique_name: bool,
    known_card: Option<&Card<'a>>,
) -> Option<Endpoint<'a>> {
    let catalog = &device.catalog;
    if catalog.active_profile.len() > 1 {
        return None;
    }
    let direction = match node.class() {
        "Audio/Sink" => "output",
        "Audio/Source" if !node.is_monitor_endpoint() => {
            let ok = if !bluetooth_input_loopback(node) {
                true
            } else if let Some(c) = known_card {
                device.catalog_ready && c.bluetooth && c.active.is_some_and(|p| p.sources > 0)
            } else {
                input_available(graph, node)
            };
            if ok { "input" } else { return None }
        }
        _ => return None,
    };
    if !is_valid_id(&node.name, 160) || !unique_name {
        return None;
    }
    let profile_device = node.prop_i32("card.profile.device").filter(|v| *v >= 0)?;
    let mut active_routes = catalog
        .active_routes
        .values()
        .filter(|(_, d)| *d == profile_device);
    let active_route = active_routes.next().map(|(r, _)| *r);
    if active_routes.next().is_some() {
        return None;
    }
    let expected_dir = if direction == "output" {
        sys::SPA_DIRECTION_OUTPUT
    } else {
        sys::SPA_DIRECTION_INPUT
    };
    let mut choices: Vec<_> = catalog
        .ports
        .values()
        .filter(|p| {
            p.direction == expected_dir
                && p.devices.contains(&profile_device)
                && (p.available || Some(p.index) == active_route)
        })
        .collect();
    choices.sort_by_key(|p| std::cmp::Reverse(p.priority));
    let (mut seen, mut route_ids) = (FastSet::default(), FastSet::default());
    if choices
        .iter()
        .any(|p| !seen.insert(p.name.as_str()) || !route_ids.insert(p.index))
    {
        return None;
    }
    let active = choices
        .iter()
        .find(|p| Some(p.index) == active_route)
        .copied();
    Some(Endpoint {
        device,
        profile_device,
        direction,
        active,
        choices,
    })
}

pub(super) fn endpoint<'a>(graph: &'a Graph, node: &Node) -> Option<Endpoint<'a>> {
    let device = graph.devices.get(&node.prop_u32("device.id")?)?;
    let unique = graph.nodes.values().filter(|n| n.name == node.name).count() == 1;
    endpoint_with(graph, node, device, unique, None)
}

pub fn port_identity(graph: &Graph, direction: &str, name: &str) -> Option<Identity> {
    if !graph.ready || !graph.connected {
        return None;
    }
    graph.nodes.values().find_map(|node| {
        (node.name == name
            && !node.serial.is_empty()
            && endpoint(graph, node)?.direction == direction)
            .then(|| node.identity(graph))
    })
}

pub(super) struct Card<'a> {
    pub bluetooth: bool,
    pub active: Option<&'a Profile>,
    pub choices: Vec<&'a Profile>,
}

fn card_with(device: &Device, unique_name: bool) -> Option<Card<'_>> {
    let name = device.prop("device.name")?;
    if !is_valid_id(name, 160) || !unique_name {
        return None;
    }
    let catalog = &device.catalog;
    if catalog.active_profile.len() > 1 {
        return None;
    }
    let (mut ids, mut names) = (FastSet::default(), FastSet::default());
    if catalog
        .profiles
        .values()
        .any(|p| !ids.insert(p.index) || !names.insert(p.name.as_str()))
    {
        return None;
    }
    let active_idx = catalog.profile();
    let active = catalog
        .profiles
        .values()
        .find(|p| Some(p.index) == active_idx);
    let bluetooth = device.prop("device.api") == Some("bluez5");
    let mut port_dirs: FastMap<i32, u8> = FastMap::default();
    if !bluetooth && !catalog.profiles.is_empty() {
        for port in catalog.ports.values().filter(|p| p.priority > 0) {
            let bit = match port.direction {
                sys::SPA_DIRECTION_OUTPUT => 1u8,
                sys::SPA_DIRECTION_INPUT => 2u8,
                _ => 0,
            };
            if bit != 0 {
                for &prof in &port.profiles {
                    *port_dirs.entry(prof).or_default() |= bit;
                }
            }
        }
    }
    let choices = catalog
        .profiles
        .values()
        .filter(|p| {
            let is_active = Some(p.index) == active_idx;
            (is_active || p.available)
                && (is_active || p.name == "off" || bluetooth || {
                    let mask = port_dirs.get(&p.index).copied().unwrap_or(0);
                    (p.sinks == 0 || (mask & 1) != 0) && (p.sources == 0 || (mask & 2) != 0)
                })
        })
        .collect();
    Some(Card {
        bluetooth,
        active,
        choices,
    })
}

pub(super) fn card<'a>(graph: &'a Graph, device: &'a Device) -> Option<Card<'a>> {
    let name = device.prop("device.name")?;
    let unique = graph
        .devices
        .values()
        .filter(|d| d.prop("device.name") == Some(name))
        .count()
        == 1;
    card_with(device, unique)
}

pub fn profile_identity(graph: &Graph, name: &str) -> Option<Identity> {
    if !graph.ready || !graph.connected {
        return None;
    }
    let device = graph
        .devices
        .values()
        .find(|d| d.prop("device.name") == Some(name))?;
    card(graph, device)?;
    Some(Identity {
        generation: graph.generation.clone(),
        id: device.id,
        serial: device.serial()?.to_owned(),
    })
}

pub fn snapshot(graph: &Graph) -> (Json, Json) {
    let mut dev_counts: FastMap<&str, u32> = FastMap::default();
    dev_counts.reserve(graph.devices.len());
    for d in graph.devices.values() {
        if let Some(n) = d.prop("device.name") {
            *dev_counts.entry(n).or_default() += 1;
        }
    }
    let any_ports = graph
        .devices
        .values()
        .take(128)
        .any(|d| d.catalog.ports.len() > 1);
    let (mut node_counts, mut by_device): (FastMap<&str, u32>, FastMap<u32, Vec<&Node>>) =
        (FastMap::default(), FastMap::default());
    if any_ports {
        node_counts.reserve(graph.nodes.len());
        for n in graph.nodes.values() {
            *node_counts.entry(n.name.as_str()).or_default() += 1;
            if let Some(dev_id) = n.prop_u32("device.id") {
                by_device.entry(dev_id).or_default().push(n);
            }
        }
    }
    let (mut cards, mut ports) = (Vec::new(), Vec::new());
    for device in graph.devices.values().take(128) {
        let Some(name) = device.prop("device.name") else {
            continue;
        };
        let Some(mut card) = card_with(device, dev_counts.get(name).copied() == Some(1)) else {
            continue;
        };
        if !card.choices.is_empty() {
            let mut profiles = std::mem::take(&mut card.choices);
            profiles.sort_by_key(|p| (std::cmp::Reverse(p.priority), p.label.to_lowercase()));
            let profiles: Vec<_> = profiles
                .into_iter()
                .take(64)
                .map(|p| json!({"value": p.name, "label": p.label, "sinks": p.sinks, "sources": p.sources}))
                .collect();
            let desc = device
                .prop("device.description")
                .or_else(|| device.prop("device.alias"))
                .map(|s| clean_label(s, 160))
                .unwrap_or_default();
            let addr = device
                .prop("api.bluez5.address")
                .or_else(|| device.prop("device.string"))
                .filter(|s| is_valid_id(s, 80))
                .unwrap_or("");
            cards.push(json!({
                "name": name,
                "identity": {"generation": graph.generation, "id": device.id, "serial": device.prop("object.serial").unwrap_or("")},
                "label": if desc.is_empty() { name } else { &desc },
                "bluetooth": card.bluetooth,
                "address": addr,
                "activeProfile": card.active.map(|p| p.name.as_str()).unwrap_or("off"),
                "profiles": profiles,
            }));
        }
        if device.catalog.ports.len() > 1 {
            for &node in by_device.get(&device.id).into_iter().flatten() {
                let unique = node_counts.get(node.name.as_str()).copied() == Some(1);
                let Some(ep) = endpoint_with(graph, node, device, unique, Some(&card))
                    .filter(|ep| ep.choices.len() > 1)
                else {
                    continue;
                };
                let desc = node
                    .prop("node.description")
                    .map(|s| clean_label(s, 160))
                    .unwrap_or_default();
                ports.push(json!({
                    "direction": ep.direction,
                    "endpoint": node.name,
                    "identity": node.identity(graph),
                    "label": if desc.is_empty() { &node.name } else { &desc },
                    "activePort": ep.active.map(|p| p.name.as_str()).unwrap_or(""),
                    "ports": ep.choices.iter().take(64).map(|p| json!({"value": p.name, "label": p.label})).collect::<Vec<_>>(),
                }));
            }
        }
    }
    cards.sort_by_key(|c| {
        (
            c["activeProfile"] == "off",
            c["label"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    cards.truncate(64);
    ports.sort_by_key(|p| p["direction"] == "input");
    ports.truncate(128);
    (Json::Array(cards), Json::Array(ports))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Device, Node};
    use spa::pod::Property;
    use std::sync::Arc;

    fn profile(index: i32, name: &str) -> Object {
        Object {
            type_: spa::sys::SPA_TYPE_OBJECT_ParamProfile,
            id: spa::sys::SPA_PARAM_EnumProfile,
            properties: vec![
                Property::new(spa::sys::SPA_PARAM_PROFILE_index, Value::Int(index)),
                Property::new(spa::sys::SPA_PARAM_PROFILE_name, Value::String(name.into())),
            ],
        }
    }
    fn graph(catalog: Catalog) -> Graph {
        Graph {
            ready: true,
            devices: BTreeMap::from([(
                42,
                Device {
                    id: 42,
                    catalog_ready: true,
                    catalog: Arc::new(catalog),
                    properties: BTreeMap::from([("device.name".into(), "card".into())]),
                    ..Device::default()
                },
            )]),
            ..Graph::default()
        }
    }
    #[test]
    fn profiles_reject_ambiguous_or_unsafe_identities() {
        let mut catalog = Catalog::default();
        for (index, value) in [
            profile(0, "off"),
            profile(1, "bad\u{202e}name"),
            profile(-1, "negative"),
        ]
        .iter()
        .enumerate()
        {
            catalog.read(spa::sys::SPA_PARAM_EnumProfile, index as u32, value);
        }
        let mut duplicate = profile(2, "duplicate");
        duplicate.properties.push(Property::new(
            spa::sys::SPA_PARAM_PROFILE_index,
            Value::Int(3),
        ));
        catalog.read(spa::sys::SPA_PARAM_EnumProfile, 3, &duplicate);
        assert_eq!(catalog.profiles.len(), 1);
        catalog.read(
            spa::sys::SPA_PARAM_EnumProfile,
            256,
            &profile(4, "sparse-cursor"),
        );
        assert!(catalog.profiles.contains_key(&256));
        assert_eq!(
            snapshot(&graph(catalog.clone())).0[0]["profiles"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        catalog.read(
            spa::sys::SPA_PARAM_EnumProfile,
            4,
            &profile(0, "same-index"),
        );
        assert_eq!(snapshot(&graph(catalog)).0, json!([]));

        let mut bounded = Catalog::default();
        for i in 0..256 {
            bounded.read(
                spa::sys::SPA_PARAM_EnumProfile,
                i * 4096,
                &profile(i as i32, &format!("profile-{i}")),
            );
        }
        bounded.read(
            spa::sys::SPA_PARAM_EnumProfile,
            u32::MAX,
            &profile(257, "extra"),
        );
        assert_eq!(bounded.profiles.len(), 256);
    }
    #[test]
    fn bluetooth_profiles_need_no_alsa_ports_and_labels_are_cleaned() {
        let mut catalog = Catalog::default();
        let mut object = profile(131074, "a2dp-sink-sbc_xq");
        object.properties.push(Property::new(
            spa::sys::SPA_PARAM_PROFILE_description,
            Value::String(" SBC-XQ\nHeadphones\u{202e} ".into()),
        ));
        object.properties.push(Property::new(
            spa::sys::SPA_PARAM_PROFILE_classes,
            Value::Struct(vec![Value::Struct(vec![
                Value::String("Audio/Sink".into()),
                Value::Int(1),
            ])]),
        ));
        catalog.read(spa::sys::SPA_PARAM_EnumProfile, 131074, &object);
        assert_eq!(snapshot(&graph(catalog.clone())).0, json!([]));
        let mut active = object.clone();
        active.id = spa::sys::SPA_PARAM_Profile;
        catalog.read(spa::sys::SPA_PARAM_Profile, 131074, &active);
        let mut graph = graph(catalog);
        graph
            .devices
            .get_mut(&42)
            .unwrap()
            .properties
            .insert("device.api".into(), "bluez5".into());
        let (cards, _) = snapshot(&graph);
        assert_eq!(cards[0]["bluetooth"], true);
        assert_eq!(cards[0]["profiles"][0]["label"], "SBC-XQ Headphones");
        assert_eq!(cards[0]["profiles"][0]["sinks"], 1);
        assert_eq!(cards[0]["activeProfile"], "a2dp-sink-sbc_xq");
    }

    #[test]
    fn bluetooth_loopback_can_trigger_capture_for_explicit_routes() {
        use crate::automation;
        use crate::routing::{self, Direction, Mode};

        let mut catalog = Catalog::default();
        let mut playback = profile(131074, "a2dp-sink-sbc_xq");
        playback.properties.push(Property::new(
            spa::sys::SPA_PARAM_PROFILE_classes,
            Value::Struct(vec![Value::Struct(vec![
                Value::String("Audio/Sink".into()),
                Value::Int(1),
            ])]),
        ));
        let mut headset = profile(3, "headset-head-unit");
        headset.properties.push(Property::new(
            spa::sys::SPA_PARAM_PROFILE_classes,
            Value::Struct(vec![Value::Struct(vec![
                Value::String("Audio/Source".into()),
                Value::Int(1),
            ])]),
        ));
        catalog.read(spa::sys::SPA_PARAM_EnumProfile, 131074, &playback);
        catalog.read(spa::sys::SPA_PARAM_EnumProfile, 3, &headset);
        let mut live_graph = graph(catalog);
        let device = live_graph.devices.get_mut(&42).unwrap();
        device
            .properties
            .insert("device.api".into(), "bluez5".into());
        live_graph.connected = true;
        let mut source = Node {
            id: 8,
            serial: "100".into(),
            name: "bluez_input.earbuds".into(),
            state: "Suspended".into(),
            properties: [
                ("media.class".into(), "Audio/Source".into()),
                ("bluez5.loopback".into(), "true".into()),
                ("device.id".into(), "42".into()),
            ]
            .into(),
            ..Node::default()
        };
        source.audio.muted = Some(false);
        live_graph.nodes.insert(source.id, source.clone());
        live_graph.nodes.insert(
            9,
            Node {
                id: 9,
                serial: "101".into(),
                name: "recorder".into(),
                state: "Running".into(),
                properties: [("media.class".into(), "Stream/Input/Audio".into())].into(),
                ..Node::default()
            },
        );
        let rules = json!({
            "appRules": [{"app": "recorder", "direction": "recording", "target": source.name}]
        });
        let key = "default.audio.source";
        live_graph
            .metadata
            .entry("default".into())
            .or_default()
            .insert(
                format!("0:{key}"),
                super::super::MetadataValue {
                    subject: 0,
                    key: key.into(),
                    value: json!({"name": source.name}).to_string(),
                    ..Default::default()
                },
            );
        assert!(!input_available(&live_graph, &source));
        let pending = json!({
            "pendingDefaultRoutes": [{"app": "recorder", "direction": "recording"}]
        });
        let mut pending_signatures = Vec::new();
        for (mut active, available) in [(playback, false), (headset, true)] {
            let device = live_graph.devices.get_mut(&42).unwrap();
            let catalog = Arc::make_mut(&mut device.catalog);
            active.id = spa::sys::SPA_PARAM_Profile;
            catalog.read(spa::sys::SPA_PARAM_Profile, 0, &active);
            assert_eq!(input_available(&live_graph, &source), available);
            assert_eq!(input_route_available(&live_graph, &source), available);
            assert_eq!(
                crate::outputs::master_targets(&live_graph)
                    .inputs
                    .contains_key(&source.id),
                available
            );
            assert_eq!(
                input_loopbacks(&live_graph),
                if available {
                    json!({"8": "100"})
                } else {
                    json!({})
                }
            );

            let key = "bluetooth.autoswitch-to-headset-profile";
            let before = automation::signature(&live_graph, &rules);
            assert_eq!(
                automation::routes(&live_graph, &rules).is_empty(),
                !available
            );
            let settings = live_graph.metadata.entry("sm-settings".into()).or_default();
            settings.insert(
                format!("0:{key}"),
                super::super::MetadataValue {
                    key: key.into(),
                    value: "true".into(),
                    ..Default::default()
                },
            );
            let identity = routing::identity(&live_graph, &source);
            assert!(
                routing::route_endpoint(
                    &live_graph,
                    &identity,
                    Direction::Recording,
                    Mode::Override
                )
                .is_ok()
            );
            assert_eq!(
                routing::endpoint(&live_graph, &identity, Direction::Recording).is_ok(),
                available
            );
            assert_eq!(recording_route_loopbacks(&live_graph), json!({"8": "100"}));
            let planned = automation::routes(&live_graph, &rules);
            assert_eq!(planned.len(), 1);
            assert_eq!(planned[0].set.target.id, source.id);
            // A pending default must wait until the headset input is live.
            pending_signatures.push(automation::signature(&live_graph, &pending));
            assert_eq!(
                automation::routes(&live_graph, &pending).len(),
                usize::from(available)
            );
            if !available {
                assert_ne!(before, automation::signature(&live_graph, &rules));
            }
            live_graph.metadata.remove("sm-settings");
        }
        assert_ne!(pending_signatures[0], pending_signatures[1]);
        live_graph.devices.get_mut(&42).unwrap().catalog_ready = false;
        assert!(!input_available(&live_graph, &source));
        source.properties.remove("bluez5.loopback");
        assert!(input_available(&live_graph, &source));
    }

    #[test]
    fn ports_exclude_monitors_and_ambiguous_targets() {
        let catalog = Catalog {
            ports: [(0, "mic"), (1, "line")]
                .map(|(i, name)| {
                    (
                        i,
                        Port {
                            index: i as i32,
                            name: name.into(),
                            label: name.into(),
                            direction: spa::sys::SPA_DIRECTION_INPUT,
                            priority: 1,
                            available: true,
                            profiles: vec![],
                            devices: vec![0],
                        },
                    )
                })
                .into(),
            ..Catalog::default()
        };
        let mut graph = graph(catalog);
        graph.nodes.insert(
            50,
            Node {
                id: 50,
                name: "source".into(),
                properties: BTreeMap::from([
                    ("media.class".into(), "Audio/Source".into()),
                    ("device.id".into(), "42".into()),
                    ("card.profile.device".into(), "0".into()),
                ]),
                ..Node::default()
            },
        );
        assert_eq!(snapshot(&graph).1.as_array().unwrap().len(), 1);
        graph
            .nodes
            .get_mut(&50)
            .unwrap()
            .properties
            .insert("device.class".into(), "Monitor".into());
        assert_eq!(snapshot(&graph).1, json!([]));
        graph
            .nodes
            .get_mut(&50)
            .unwrap()
            .properties
            .remove("device.class");
        graph.nodes.insert(51, graph.nodes[&50].clone());
        assert_eq!(snapshot(&graph).1, json!([]));
        graph.nodes.remove(&51);
        let catalog = Arc::make_mut(&mut graph.devices.get_mut(&42).unwrap().catalog);
        catalog.ports.get_mut(&1).unwrap().name = "mic".into();
        assert_eq!(snapshot(&graph).1, json!([]));
    }
    #[test]
    fn output_availability_uses_all_matching_ports_including_unknown() {
        let mut catalog = Catalog::default();
        for (i, direction, device, availability) in [
            (
                0,
                spa::sys::SPA_DIRECTION_OUTPUT,
                4,
                spa::sys::SPA_PARAM_AVAILABILITY_no,
            ),
            (
                1,
                spa::sys::SPA_DIRECTION_INPUT,
                4,
                spa::sys::SPA_PARAM_AVAILABILITY_yes,
            ),
            (
                2,
                spa::sys::SPA_DIRECTION_OUTPUT,
                9,
                spa::sys::SPA_PARAM_AVAILABILITY_yes,
            ),
        ] {
            catalog.read(
                spa::sys::SPA_PARAM_EnumRoute,
                i,
                &Object {
                    type_: spa::sys::SPA_TYPE_OBJECT_ParamRoute,
                    id: spa::sys::SPA_PARAM_EnumRoute,
                    properties: vec![
                        Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(i as i32)),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_name,
                            Value::String(format!("port-{i}")),
                        ),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_direction,
                            Value::Id(spa::utils::Id(direction)),
                        ),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_available,
                            Value::Id(spa::utils::Id(availability)),
                        ),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_devices,
                            Value::ValueArray(ValueArray::Int(vec![device])),
                        ),
                    ],
                },
            );
        }
        let mut graph = graph(catalog);
        let mut node = Node {
            properties: BTreeMap::from([
                ("device.id".into(), "42".into()),
                ("card.profile.device".into(), "4".into()),
            ]),
            ..Node::default()
        };
        assert!(!output_available(&graph, &node));
        node.properties
            .insert("card.profile.device".into(), "8".into());
        assert!(output_available(&graph, &node));
        node.properties
            .insert("card.profile.device".into(), "4".into());
        let catalog = Arc::make_mut(&mut graph.devices.get_mut(&42).unwrap().catalog);
        let mut unknown = Object {
            type_: spa::sys::SPA_TYPE_OBJECT_ParamRoute,
            id: spa::sys::SPA_PARAM_EnumRoute,
            properties: vec![
                Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(3)),
                Property::new(
                    spa::sys::SPA_PARAM_ROUTE_name,
                    Value::String("unknown-port".into()),
                ),
                Property::new(
                    spa::sys::SPA_PARAM_ROUTE_direction,
                    Value::Id(spa::utils::Id(spa::sys::SPA_DIRECTION_OUTPUT)),
                ),
                Property::new(
                    spa::sys::SPA_PARAM_ROUTE_devices,
                    Value::ValueArray(ValueArray::Int(vec![4])),
                ),
                Property::new(
                    spa::sys::SPA_PARAM_ROUTE_available,
                    Value::Id(spa::utils::Id(spa::sys::SPA_PARAM_AVAILABILITY_unknown)),
                ),
            ],
        };
        catalog.read(spa::sys::SPA_PARAM_EnumRoute, 3, &unknown);
        assert!(output_available(&graph, &node));
        unknown.properties.last_mut().unwrap().value =
            Value::Id(spa::utils::Id(spa::sys::SPA_PARAM_AVAILABILITY_no));
        Arc::make_mut(&mut graph.devices.get_mut(&42).unwrap().catalog).read(
            spa::sys::SPA_PARAM_EnumRoute,
            3,
            &unknown,
        );
        assert!(!output_available(&graph, &node));
    }
}
