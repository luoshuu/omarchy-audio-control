//! All libpipewire proxies and callbacks live on one dedicated thread. Only
//! owned snapshots and typed commands cross into the asynchronous control service.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use crate::protocol::{OptExt, ResExt, Result, fail, unknown};
use pipewire as pw;
use pw::spa;
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, oneshot, watch};

mod audio;
pub mod catalog;
mod default_output;
mod device;
use device::{OwnedDevice, refresh};
pub mod metadata;
mod ports;
pub(crate) mod profiles;
use audio::{patch_pod, read_audio, route_for};

type Properties = BTreeMap<String, String>;

pub(crate) const REV_CATALOG: usize = 0;
pub(crate) const REV_LINKS: usize = 1;
pub(crate) const REV_DEVICES: usize = 2;
pub(crate) const REV_METADATA: usize = 3;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Audio {
    pub muted: Option<bool>,
    /// Perceptual/cubic volumes, matching the UI. SPA stores their cubes.
    pub volumes: Vec<f64>,
    pub channels: Vec<u32>,
}
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: u32,
    pub serial: String,
    pub name: String,
    pub properties: Properties,
    pub state: String,
    pub audio: Audio,
}
impl Node {
    pub fn prop(&self, key: &str) -> Option<&str> {
        self.properties.get(key).map(String::as_str)
    }
    pub fn prop_eq(&self, key: &str, value: &str) -> bool {
        self.prop(key) == Some(value)
    }
    pub fn prop_bool(&self, key: &str) -> bool {
        matches!(self.prop(key), Some("true" | "1"))
    }
    pub fn prop_u32(&self, key: &str) -> Option<u32> {
        self.prop(key)?.parse().ok()
    }
    pub fn prop_i32(&self, key: &str) -> Option<i32> {
        self.prop(key)?.parse().ok()
    }
    pub fn class(&self) -> &str {
        self.prop("media.class").unwrap_or("")
    }
    pub fn is_bluez_loopback(&self) -> bool {
        self.prop_bool("bluez5.loopback")
    }
    pub fn is_monitor_endpoint(&self) -> bool {
        self.name.ends_with(".monitor")
            || self
                .prop("device.class")
                .is_some_and(|v| v.eq_ignore_ascii_case("monitor"))
    }
    pub fn is_fallback_output(&self) -> bool {
        self.name == "auto_null" || self.prop_bool("wireplumber.is-fallback")
    }
    pub fn identity(&self, graph: &Graph) -> Identity {
        Identity {
            generation: graph.generation.clone(),
            id: self.id,
            serial: self.serial.clone(),
        }
    }
    pub fn stereo(&self) -> Option<(usize, usize)> {
        let pos = |ch| self.audio.channels.iter().position(|&c| c == ch);
        match (pos(3), pos(4)) {
            (Some(l), Some(r)) if l.max(r) < self.audio.volumes.len() => Some((l, r)),
            _ if self.audio.volumes.len() == 2 => Some((0, 1)),
            _ => None,
        }
    }
    pub(crate) fn apply_balance(&self, volumes: &mut [f64], bal: f64) -> bool {
        let Some((l, r)) = self.stereo() else {
            return false;
        };
        let peak = volumes[l].max(volumes[r]);
        volumes[l] = peak * if bal > 0.0 { 1.0 - bal } else { 1.0 };
        volumes[r] = peak * if bal < 0.0 { 1.0 + bal } else { 1.0 };
        true
    }
}
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    #[serde(skip)]
    routes: BTreeMap<u32, audio::Route>,
    #[serde(skip)]
    param_request: Option<i32>,
    #[serde(skip)]
    catalog: Arc<catalog::Catalog>,
    #[serde(skip)]
    route_writable: bool,
    #[serde(skip)]
    route_revision: u64,
    #[serde(skip)]
    profile_writable: bool,
    #[serde(skip)]
    profile_revision: u64,
    pub catalog_ready: bool,
    pub id: u32,
    pub revision: u64,
    pub properties: Properties,
}
impl Device {
    pub fn prop(&self, key: &str) -> Option<&str> {
        self.properties.get(key).map(String::as_str)
    }
    pub fn serial(&self) -> Option<&str> {
        self.prop("object.serial").filter(|s| !s.is_empty())
    }
}
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub id: u32,
    pub output_node: u32,
    pub input_node: u32,
    pub state: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MetadataValue {
    pub subject: u32,
    pub key: String,
    pub value: String,
    pub type_: String,
}
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    #[serde(skip)]
    pub sequence: u64,
    #[serde(skip)]
    pub server_cookie: Option<u32>,
    #[serde(skip)]
    #[doc(hidden)]
    pub revs: [u64; 4],
    pub version: String,
    pub generation: String,
    pub revision: u64,
    pub connected: bool,
    pub ready: bool,
    pub nodes: BTreeMap<u32, Node>,
    pub devices: BTreeMap<u32, Device>,
    pub links: BTreeMap<u32, Link>,
    pub metadata: BTreeMap<String, BTreeMap<String, MetadataValue>>,
    #[serde(skip)]
    pub metadata_ids: BTreeMap<String, u32>,
    pub error: String,
}
impl Graph {
    pub(crate) fn live_links(&self) -> impl Iterator<Item = &Link> {
        self.links
            .values()
            .filter(|l| matches!(l.state.as_str(), "Active" | "Paused"))
    }
    pub(crate) fn bump(&mut self, i: usize) {
        self.revs[i] = self.revs[i].wrapping_add(1).max(1);
        if i >= REV_DEVICES {
            self.revs[REV_CATALOG] = self.revs[REV_CATALOG].wrapping_add(1).max(1);
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub generation: String,
    pub id: u32,
    pub serial: String,
}
impl Identity {
    fn validate_graph(&self, graph: &Graph) -> Result<()> {
        if graph.ready && graph.connected && graph.generation == self.generation {
            Ok(())
        } else {
            fail(
                "stale_graph",
                "Audio graph changed; refresh before retrying",
            )
        }
    }
    pub(crate) fn matches(&self, node: &Node) -> bool {
        self.id == node.id && self.serial == node.serial
    }
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPatch {
    pub muted: Option<bool>,
    pub volumes: Option<Vec<f64>>,
}

impl AudioPatch {
    pub(crate) fn mute(muted: Option<bool>) -> Self {
        Self {
            muted,
            volumes: None,
        }
    }
    pub(crate) fn levels(volumes: Vec<f64>) -> Self {
        Self {
            muted: Some(true),
            volumes: Some(volumes),
        }
    }
}

struct Completion {
    reply: oneshot::Sender<Result<()>>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
type Operation = Box<dyn FnOnce(&Graph, &Proxies) -> Result<()> + Send>;
enum Message {
    Run(Operation, Completion),
    Stop,
}
type SenderSlot = Arc<Mutex<Option<pw::channel::Sender<Message>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn quit(loop_weak: &pw::main_loop::MainLoopWeak) {
    if let Some(l) = loop_weak.upgrade() {
        l.quit();
    }
}

struct Inner {
    sender: SenderSlot,
    stopping: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    permits: Arc<Semaphore>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(sender) = lock(&self.sender).as_ref() {
            let _ = sender.send(Message::Stop);
        }
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
    state: watch::Receiver<Arc<Graph>>,
}
impl Handle {
    pub fn start() -> std::io::Result<Self> {
        let (tx, state) = watch::channel(Arc::new(Graph::default()));
        let (sender, stopping) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let inner = Arc::new(Inner {
            sender: sender.clone(),
            stopping: stopping.clone(),
            thread: Mutex::new(None),
            permits: Arc::new(Semaphore::new(32)),
        });
        let thread = std::thread::Builder::new()
            .name("audio-pipewire".into())
            .spawn(move || {
                pw::init();
                while !stopping.load(Ordering::Relaxed) {
                    let result = session(tx.clone(), sender.clone(), stopping.clone());
                    *lock(&sender) = None;
                    let mut disconnected = Graph {
                        sequence: next_graph_sequence(),
                        ..Graph::default()
                    };
                    if let Err(error) = result {
                        disconnected.error = error.to_string();
                    }
                    tx.send_replace(Arc::new(disconnected));
                    for _ in 0..10 {
                        if stopping.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            })?;
        *lock(&inner.thread) = Some(thread);
        Ok(Self { inner, state })
    }
    pub fn subscribe(&self) -> watch::Receiver<Arc<Graph>> {
        self.state.clone()
    }
    pub fn snapshot(&self) -> Arc<Graph> {
        self.state.borrow().clone()
    }
    async fn wait_loop<T>(
        state: &mut watch::Receiver<Arc<Graph>>,
        disconnect_msg: &str,
        mut check: impl FnMut(&Graph) -> Result<Option<T>>,
    ) -> Result<T> {
        loop {
            let graph = state.borrow_and_update().clone();
            if let Some(value) = check(&graph)? {
                return Ok(value);
            }
            state.changed().await.map_unknown(disconnect_msg)?;
        }
    }
    pub(crate) async fn wait_graph<T>(
        &self,
        duration: Duration,
        timeout_msg: &str,
        disconnect_msg: &str,
        check: impl FnMut(&Graph) -> Result<Option<T>>,
    ) -> Result<T> {
        let mut state = self.subscribe();
        tokio::time::timeout(duration, Self::wait_loop(&mut state, disconnect_msg, check))
            .await
            .map_unknown(timeout_msg)?
    }
    async fn send_and_wait(
        &self,
        apply: impl FnOnce(&Graph, &Proxies) -> Result<()> + Send + 'static,
        disconnect_msg: &str,
        timeout_msg: &str,
        mut confirmed: impl FnMut(&Graph) -> Result<bool>,
    ) -> Result<()> {
        let permit = self
            .inner
            .permits
            .clone()
            .try_acquire_owned()
            .map_fail("busy", "Native command queue is full")?;
        let sender = lock(&self.inner.sender)
            .clone()
            .or_fail("disconnected", "PipeWire is unavailable")?;
        let (reply, receive) = oneshot::channel();
        let mut state = self.subscribe();
        sender
            .send(Message::Run(
                Box::new(apply),
                Completion {
                    reply,
                    _permit: permit,
                },
            ))
            .map_fail("disconnected", "PipeWire is unavailable")?;
        drop(sender);
        tokio::time::timeout(Duration::from_secs(3), async {
            receive.await.map_unknown(disconnect_msg)??;
            Self::wait_loop(&mut state, disconnect_msg, |g| {
                Ok(confirmed(g)?.then_some(()))
            })
            .await
        })
        .await
        .map_unknown(timeout_msg)?
    }
    pub async fn patch(&self, identity: Identity, patch: AudioPatch) -> Result<()> {
        self.patch_guarded(identity, patch, None).await
    }
    pub(crate) async fn patch_guarded(
        &self,
        identity: Identity,
        patch: AudioPatch,
        guard: Option<profiles::Guard>,
    ) -> Result<()> {
        if let Some(guard) = &guard {
            let graph = self.snapshot();
            guard.inspect(&graph)?;
            if verify_patch(&graph, &identity, &patch).is_ok() {
                return Ok(());
            }
        }
        validate_identity(&self.snapshot(), &identity)?;
        validate_patch(&patch)?;
        let (expected_id, expected_patch, check_guard) =
            (identity.clone(), patch.clone(), guard.clone());
        self.send_and_wait(
            move |graph, proxies| apply_patch(graph, proxies, &identity, &patch, guard.as_ref()),
            "PipeWire disconnected during the command",
            "Audio change was not confirmed by PipeWire",
            move |graph| {
                validate_identity(graph, &expected_id)
                    .map_unknown("Audio node changed during the operation")?;
                if let Some(g) = &check_guard {
                    match g.inspect(graph) {
                        Ok(_) => (),
                        Err(e) if e.code == "busy" => return Ok(false),
                        Err(_) => return unknown("Audio profile changed during restoration"),
                    }
                }
                Ok(verify_patch(graph, &expected_id, &expected_patch).is_ok())
            },
        )
        .await
    }
}

pub fn validate_identity<'a>(graph: &'a Graph, identity: &Identity) -> Result<&'a Node> {
    identity.validate_graph(graph)?;
    graph
        .nodes
        .get(&identity.id)
        .filter(|n| !identity.serial.is_empty() && n.serial == identity.serial)
        .or_fail("stale_node", "Audio device or stream has been replaced")
}
fn validate_patch(patch: &AudioPatch) -> Result<()> {
    if patch.muted.is_none() && patch.volumes.is_none() {
        return fail("invalid_params", "Empty audio change");
    }
    if let Some(volumes) = &patch.volumes {
        if volumes.is_empty()
            || volumes.len() > 64
            || volumes
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1.5).contains(v))
        {
            return fail("invalid_params", "Invalid channel volumes");
        }
    }
    Ok(())
}

fn copy_props(props: Option<&spa::utils::dict::DictRef>) -> Properties {
    props
        .into_iter()
        .flat_map(|p| p.iter())
        .take(512)
        .filter(|(k, v)| k.len() <= 128 && v.len() <= 2048)
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
}
fn next_graph_sequence() -> u64 {
    static GRAPH_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    GRAPH_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1
}

fn publish(graph: &Rc<RefCell<Graph>>, tx: &watch::Sender<Arc<Graph>>) {
    let mut graph = graph.borrow_mut();
    graph.revision = graph.revision.wrapping_add(1);
    graph.sequence = next_graph_sequence();
    let mut snapshot = graph.clone();
    for node in snapshot.nodes.values_mut() {
        if let Some((_, route)) = route_for(&graph, node) {
            if route.audio.muted.is_some() {
                node.audio.muted = route.audio.muted;
            }
            if !route.audio.volumes.is_empty() {
                node.audio.volumes = route.audio.volumes.clone();
            }
            if !route.audio.channels.is_empty() {
                node.audio.channels = route.audio.channels.clone();
            }
        }
    }
    tx.send_replace(Arc::new(snapshot));
}
fn update_node(node: &mut Node, props: Properties) {
    node.properties = props;
    node.name = node.prop("node.name").unwrap_or("").into();
    node.serial = node.prop("object.serial").unwrap_or("").into();
}

#[derive(Default)]
struct Proxies {
    nodes: BTreeMap<u32, (pw::node::Node, pw::node::NodeListener)>,
    metadata: BTreeMap<
        u32,
        (
            pw::metadata::Metadata,
            pw::metadata::MetadataListener,
            String,
        ),
    >,
    devices: BTreeMap<u32, OwnedDevice>,
    links: BTreeMap<u32, (pw::link::Link, pw::link::LinkListener)>,
}

fn apply_patch(
    graph: &Graph,
    proxies: &Proxies,
    identity: &Identity,
    patch: &AudioPatch,
    guard: Option<&profiles::Guard>,
) -> Result<()> {
    let node = validate_identity(graph, identity)?;
    validate_patch(patch)?;
    if let Some(guard) = guard {
        guard.inspect(graph)?;
    }
    if node
        .prop_u32("device.id")
        .and_then(|id| graph.devices.get(&id))
        .is_some_and(|d| d.param_request.is_some())
    {
        return fail("busy", "Audio route is updating");
    }
    let route = route_for(graph, node);
    let data = patch_pod(patch, route.map(|(_, r)| r))?;
    let pod =
        spa::pod::Pod::from_bytes(&data).or_fail("encoding_error", "Invalid audio properties")?;
    if let Some((device_id, _)) = route {
        proxies
            .devices
            .get(&device_id)
            .or_fail("stale_node", "Audio device disappeared")?
            .device
            .set_param(spa::param::ParamType::Route, 0, pod);
    } else {
        proxies
            .nodes
            .get(&identity.id)
            .or_fail("stale_node", "Audio node disappeared")?
            .0
            .set_param(spa::param::ParamType::Props, 0, pod);
    }
    Ok(())
}

type Global<'a> = pw::registry::GlobalObject<&'a spa::utils::dict::DictRef>;
struct SessionCtx {
    graph: Rc<RefCell<Graph>>,
    proxies: std::rc::Weak<RefCell<Proxies>>,
    tx: watch::Sender<Arc<Graph>>,
    core: pw::core::CoreWeak,
    main_loop: pw::main_loop::MainLoopWeak,
    device_syncs: Rc<RefCell<BTreeMap<i32, u32>>>,
}
impl SessionCtx {
    fn publish(&self) {
        publish(&self.graph, &self.tx);
    }
    fn bind_global(self: &Rc<Self>, registry: &pw::registry::RegistryRc, global: &Global<'_>) {
        let id = global.id;
        {
            let g = self.graph.borrow();
            if g.nodes.len() + g.devices.len() + g.links.len() + g.metadata.len() >= 8192 {
                return;
            }
        }
        use pw::types::ObjectType;
        match global.type_ {
            ObjectType::Node => {
                if let Ok(node) = registry.bind(global) {
                    self.bind_node(id, node, copy_props(global.props));
                }
            }
            ObjectType::Metadata => {
                let name = copy_props(global.props)
                    .remove("metadata.name")
                    .unwrap_or_default();
                if !name.is_empty() && name.len() <= 128 {
                    if let Ok(meta) = registry.bind(global) {
                        self.bind_metadata(id, meta, name);
                    }
                }
            }
            ObjectType::Device => {
                if let Ok(device) = registry.bind(global) {
                    self.bind_device(id, device, copy_props(global.props));
                }
            }
            ObjectType::Link => {
                if let Ok(link) = registry.bind(global) {
                    self.bind_link(id, link);
                }
            }
            _ => return,
        }
        self.publish();
    }
    fn bind_node(self: &Rc<Self>, id: u32, node: pw::node::Node, props: Properties) {
        let mut snap = Node {
            id,
            ..Node::default()
        };
        update_node(&mut snap, props);
        {
            let mut g = self.graph.borrow_mut();
            g.nodes.insert(id, snap);
            g.bump(REV_CATALOG);
        }
        let (c1, c2) = (self.clone(), self.clone());
        let listener = node
            .add_listener_local()
            .info(move |info| {
                let mut g = c1.graph.borrow_mut();
                let mut cat = false;
                if let Some(node) = g.nodes.get_mut(&id) {
                    let mask =
                        pw::node::NodeChangeMask::from_bits_truncate(info.as_raw().change_mask);
                    if (mask.contains(pw::node::NodeChangeMask::PROPS) && info.props().is_some())
                        || node.properties.is_empty()
                    {
                        let next = copy_props(info.props());
                        if next != node.properties {
                            update_node(node, next);
                            cat = true;
                        }
                    }
                    let was_empty = node.state.is_empty();
                    node.state = format!("{:?}", info.state());
                    cat |= was_empty != node.state.is_empty();
                }
                if cat {
                    g.bump(REV_CATALOG);
                }
                drop(g);
                c1.publish();
            })
            .param(move |_, param, _, _, pod| {
                if let Some(pod) = pod.filter(|_| param == spa::param::ParamType::Props) {
                    if let Some(node) = c2.graph.borrow_mut().nodes.get_mut(&id) {
                        read_audio(&mut node.audio, pod);
                    }
                    c2.publish();
                }
            })
            .register();
        node.subscribe_params(&[spa::param::ParamType::Props]);
        if let Some(p) = self.proxies.upgrade() {
            p.borrow_mut().nodes.insert(id, (node, listener));
        }
    }
    fn bind_metadata(self: &Rc<Self>, id: u32, meta: pw::metadata::Metadata, name: String) {
        {
            let mut g = self.graph.borrow_mut();
            g.metadata_ids.insert(name.clone(), id);
            g.metadata.insert(name.clone(), BTreeMap::new());
            g.bump(REV_METADATA);
        }
        let (c, n) = (self.clone(), name.clone());
        let listener = meta
            .add_listener_local()
            .property(move |subject, key, type_, value| {
                {
                    let mut g = c.graph.borrow_mut();
                    if g.metadata_ids.get(&n) != Some(&id) {
                        return 0;
                    }
                    let store = g.metadata.entry(n.clone()).or_default();
                    let mut changed = false;
                    match (key, value) {
                        (Some(k), Some(v))
                            if k.len() <= 256 && v.len() <= 16384 && store.len() < 8192 =>
                        {
                            let mv = MetadataValue {
                                subject,
                                key: k.into(),
                                value: v.into(),
                                type_: type_.unwrap_or("").into(),
                            };
                            changed = store.insert(format!("{subject}:{k}"), mv.clone()).as_ref()
                                != Some(&mv);
                        }
                        (Some(k), None) => {
                            changed = store.remove(&format!("{subject}:{k}")).is_some();
                        }
                        (None, _) => {
                            let before = store.len();
                            store.retain(|_, v| v.subject != subject);
                            changed = store.len() != before;
                        }
                        _ => (),
                    }
                    if changed {
                        g.bump(REV_METADATA);
                    }
                }
                c.publish();
                0
            })
            .register();
        if let Some(p) = self.proxies.upgrade() {
            p.borrow_mut().metadata.insert(id, (meta, listener, name));
        }
    }
    fn update_device(
        &self,
        id: u32,
        check_ready: bool,
        update: impl FnOnce(&mut OwnedDevice, &mut Device) -> Option<bool>,
    ) {
        let Some(proxies) = self.proxies.upgrade() else {
            return;
        };
        {
            let mut ps = proxies.borrow_mut();
            let mut g = self.graph.borrow_mut();
            if let (Some(dev), Some(snap)) = (ps.devices.get_mut(&id), g.devices.get_mut(&id)) {
                match update(dev, snap) {
                    None => return,
                    Some(true) => g.bump(REV_DEVICES),
                    Some(false) => (),
                }
            }
        }
        if let Some(core) = self.core.upgrade() {
            if !refresh(id, &proxies, &self.graph, &core, &self.device_syncs) {
                return quit(&self.main_loop);
            }
        }
        if check_ready {
            self.check_ready(false);
        }
        self.publish();
    }
    fn check_ready(&self, initial: bool) {
        let mut g = self.graph.borrow_mut();
        let ready = g.devices.values().all(|d| d.param_request.is_none());
        if (initial || ready) && g.ready != ready {
            g.ready = ready;
            g.bump(REV_CATALOG);
        }
    }
    fn bind_device(self: &Rc<Self>, id: u32, device: pw::device::Device, props: Properties) {
        {
            let mut g = self.graph.borrow_mut();
            g.devices.insert(
                id,
                Device {
                    id,
                    properties: props,
                    ..Device::default()
                },
            );
            g.bump(REV_DEVICES);
        }
        let (c1, p2) = (self.clone(), self.proxies.clone());
        let listener = device
            .add_listener_local()
            .info(move |info| {
                c1.update_device(id, false, |dev, snap| Some(dev.info(snap, info)));
            })
            .param(move |_, param, index, _, pod| {
                if let Some(proxies) = p2.upgrade() {
                    if let Some(dev) = proxies.borrow_mut().devices.get_mut(&id) {
                        dev.param(param.as_raw(), index, pod);
                    }
                }
            })
            .register();
        if let Some(p) = self.proxies.upgrade() {
            p.borrow_mut()
                .devices
                .insert(id, OwnedDevice::new(device, listener));
        }
    }
    fn bind_link(self: &Rc<Self>, id: u32, link: pw::link::Link) {
        let c = self.clone();
        let listener = link
            .add_listener_local()
            .info(move |info| {
                {
                    let mut g = c.graph.borrow_mut();
                    g.links.insert(
                        id,
                        Link {
                            id,
                            output_node: info.output_node_id(),
                            input_node: info.input_node_id(),
                            state: format!("{:?}", info.state()),
                        },
                    );
                    g.bump(REV_LINKS);
                }
                c.publish();
            })
            .register();
        if let Some(p) = self.proxies.upgrade() {
            p.borrow_mut().links.insert(id, (link, listener));
        }
    }
    fn remove_global(&self, id: u32) {
        let Some(p_rc) = self.proxies.upgrade() else {
            return;
        };
        let mut proxies = p_rc.borrow_mut();
        let mut removed = proxies.nodes.remove(&id).is_some()
            | proxies.devices.remove(&id).is_some()
            | proxies.links.remove(&id).is_some();
        {
            let mut g = self.graph.borrow_mut();
            for (present, rev) in [
                (g.nodes.remove(&id).is_some(), REV_CATALOG),
                (g.devices.remove(&id).is_some(), REV_DEVICES),
                (g.links.remove(&id).is_some(), REV_LINKS),
            ] {
                if present {
                    removed = true;
                    g.bump(rev);
                }
            }
            if let Some((_, _, name)) = proxies.metadata.remove(&id) {
                removed = true;
                if g.metadata_ids.get(&name) == Some(&id) {
                    g.metadata.remove(&name);
                    g.metadata_ids.remove(&name);
                    g.bump(REV_METADATA);
                }
            }
        }
        if removed {
            self.publish();
        }
    }
}

fn session(
    tx: watch::Sender<Arc<Graph>>,
    sender: SenderSlot,
    stopping: Arc<AtomicBool>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let main_loop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main_loop, None)?;
    let core = context.connect_rc(Some(pw::properties::properties! {
        "application.name" => "Advanced Audio Control",
        "application.id" => "ssupt.audio-control",
        "media.category" => "Manager"
    }))?;
    let registry = core.get_registry_rc()?;
    let proxies = Rc::new(RefCell::new(Proxies::default()));
    let ctx = Rc::new(SessionCtx {
        graph: Rc::new(RefCell::new(Graph {
            generation: std::fs::read_to_string("/proc/sys/kernel/random/uuid")?
                .trim()
                .into(),
            connected: true,
            revs: [1; 4],
            ..Graph::default()
        })),
        proxies: Rc::downgrade(&proxies),
        tx,
        core: core.downgrade(),
        main_loop: main_loop.downgrade(),
        device_syncs: Rc::new(RefCell::new(BTreeMap::new())),
    });
    let pending = Rc::new(RefCell::new(BTreeMap::<i32, Completion>::new()));
    let initial = Rc::new(Cell::new(core.sync(0)?.raw()));
    let sync_round = Rc::new(Cell::new(0));
    let _core_listener = {
        let (ig, cd, ce, pend) = (
            ctx.graph.clone(),
            ctx.clone(),
            main_loop.downgrade(),
            pending.clone(),
        );
        core.add_listener_local()
            .info(move |info| {
                let mut g = ig.borrow_mut();
                g.version = info.version().to_owned();
                g.server_cookie = Some(info.cookie());
            })
            .done(move |id, seq| {
                if id != pw::core::PW_ID_CORE {
                    return;
                }
                if seq.raw() == initial.get() {
                    if sync_round.get() == 0 {
                        sync_round.set(1);
                        if let Some(core) = cd.core.upgrade() {
                            match core.sync(0) {
                                Ok(s) => initial.set(s.raw()),
                                Err(_) => return quit(&cd.main_loop),
                            }
                        }
                    } else {
                        sync_round.set(2);
                        cd.check_ready(true);
                        cd.publish();
                    }
                }
                let device = cd.device_syncs.borrow_mut().remove(&seq.raw());
                if let Some(id) = device {
                    cd.update_device(id, sync_round.get() == 2, |dev, snap| {
                        (snap.param_request == Some(seq.raw())).then(|| dev.commit(snap))
                    });
                }
                if let Some(done) = pend.borrow_mut().remove(&seq.raw()) {
                    let _ = done.reply.send(Ok(()));
                }
            })
            .error(move |id, _, res, _| {
                if id == pw::core::PW_ID_CORE
                    && matches!(
                        -res,
                        libc::EPIPE
                            | libc::ECONNRESET
                            | libc::ECONNABORTED
                            | libc::ENOTCONN
                            | libc::ESHUTDOWN
                            | libc::EIO
                            | libc::EPROTO
                    )
                {
                    quit(&ce);
                }
            })
            .register()
    };
    let _registry_listener = {
        let (reg, ca, cr) = (registry.downgrade(), ctx.clone(), ctx.clone());
        registry
            .add_listener_local()
            .global(move |global| {
                if let Some(registry) = reg.upgrade() {
                    ca.bind_global(&registry, global);
                }
            })
            .global_remove(move |id| cr.remove_global(id))
            .register()
    };
    let (command_tx, command_rx) = pw::channel::channel();
    let _commands = {
        let (c, proxies, pending) = (ctx.clone(), proxies.clone(), pending.clone());
        command_rx.attach(main_loop.loop_(), move |message| {
            let Message::Run(apply, completion) = message else {
                return quit(&c.main_loop);
            };
            let result = apply(&c.graph.borrow(), &proxies.borrow());
            let synced = result.and_then(|()| {
                let core = c.core.upgrade().or_unknown("Audio server disconnected")?;
                core.sync(0).map_err(|_| {
                    quit(&c.main_loop);
                    crate::protocol::Failure::unknown("Audio server disconnected")
                })
            });
            match synced {
                Ok(seq) => {
                    pending.borrow_mut().insert(seq.raw(), completion);
                }
                Err(error) => {
                    let _ = completion.reply.send(Err(error));
                }
            }
        })
    };
    let _default_output_probe = default_output::watch(
        main_loop.loop_(),
        &registry,
        ctx.graph.clone(),
        ctx.tx.clone(),
    );
    *lock(&sender) = Some(command_tx);
    ctx.publish();
    if !stopping.load(Ordering::Relaxed) {
        main_loop.run();
    }
    *lock(&sender) = None;
    Ok(())
}

pub(crate) fn verify_patch(graph: &Graph, identity: &Identity, patch: &AudioPatch) -> Result<()> {
    let node = validate_identity(graph, identity)
        .map_unknown("Audio node changed during the operation")?;
    if patch.muted.is_some() && node.audio.muted != patch.muted {
        return unknown("Audio mute change was not confirmed");
    }
    if let Some(volumes) = &patch.volumes {
        if volumes.len() != node.audio.volumes.len()
            || volumes
                .iter()
                .zip(&node.audio.volumes)
                .any(|(a, b)| (a - b).abs() > 0.015)
        {
            return unknown("Audio volume change was not confirmed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_serials_and_generations_cannot_target_successor_nodes() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "session".into(),
            ..Graph::default()
        };
        graph.nodes.insert(
            42,
            Node {
                id: 42,
                serial: "9007199254740993".into(),
                ..Node::default()
            },
        );
        let mut identity = Identity {
            id: 42,
            serial: "9007199254740993".into(),
            generation: "session".into(),
        };
        assert!(validate_identity(&graph, &identity).is_ok());
        identity.serial = "9007199254740992".into();
        assert!(validate_identity(&graph, &identity).is_err());
        identity.serial = "9007199254740993".into();
        identity.generation = "previous".into();
        assert!(validate_identity(&graph, &identity).is_err());
    }
    #[test]
    fn native_volume_encoding_preserves_perceptual_levels() {
        let patch = AudioPatch {
            muted: Some(true),
            volumes: Some(vec![0.2, 1.5]),
        };
        let bytes = patch_pod(&patch, None).unwrap();
        let mut audio = Audio::default();
        read_audio(&mut audio, spa::pod::Pod::from_bytes(&bytes).unwrap());
        assert_eq!(audio.muted, Some(true));
        assert!((audio.volumes[0] - 0.2).abs() < 0.0001);
        assert!((audio.volumes[1] - 1.5).abs() < 0.0001);
        assert!(
            validate_patch(&AudioPatch {
                volumes: Some(vec![f64::NAN]),
                muted: None
            })
            .is_err()
        );
    }
}
