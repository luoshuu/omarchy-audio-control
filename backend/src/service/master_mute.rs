//! Master mute target execution and ownership of stream fallback mutes.
use super::Service;
use crate::files;
use crate::native::{self, AudioPatch, Graph, Handle, Identity, Node};
use crate::outputs;
use crate::protocol::{Failure, OptExt, Request, ResExt, Result, fail, unknown};
use crate::routing::{self, Direction};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const OWNERSHIP_LIMIT: usize = 512 * 1024;

pub(super) struct StreamMutes {
    path: PathBuf,
    cookie: u32,
    streams: BTreeMap<u32, String>,
}
impl StreamMutes {
    pub(super) async fn load_async(graph: Arc<Graph>) -> Result<Self> {
        files::blocking("Stream mute reader stopped", false, move || {
            let cookie = graph
                .server_cookie
                .or_fail("stale_graph", "PipeWire server identity is unavailable")?;
            let path = files::runtime_directory()?.join("omarchy-audio-master-mutes.json");
            let streams = match files::read_json(&path, OWNERSHIP_LIMIT)? {
                Some(mut saved) if saved["cookie"] == cookie => {
                    serde_json::from_value::<BTreeMap<u32, String>>(saved["streams"].take())
                        .map_fail("invalid_store", "Invalid stream mute ownership")?
                }
                _ => BTreeMap::new(),
            };
            let mut own = Self {
                path,
                cookie,
                streams,
            };
            if own.retain_live(&graph) {
                files::write_json(&own.path, &own.payload(), OWNERSHIP_LIMIT)?;
            }
            Ok(own)
        })
        .await
    }

    fn payload(&self) -> Value {
        json!({"version": 1, "cookie": self.cookie, "streams": self.streams})
    }
    fn retain_live(&mut self, graph: &Graph) -> bool {
        let before = self.streams.len();
        self.streams
            .retain(|id, serial| graph.nodes.get(id).is_some_and(|n| n.serial == *serial));
        self.streams.len() != before
    }
    async fn save_async(&self) -> Result<()> {
        let (path, payload) = (self.path.clone(), self.payload());
        files::blocking("Stream mute ownership writer stopped", true, move || {
            files::write_json(&path, &payload, OWNERSHIP_LIMIT)
        })
        .await
    }
    async fn record_async(&mut self, id: &Identity) -> Result<bool> {
        if self.streams.get(&id.id) == Some(&id.serial) {
            return Ok(false);
        }
        self.streams.insert(id.id, id.serial.clone());
        self.save_async().await?;
        Ok(true)
    }
    pub(super) async fn forget_async(&mut self, id: &Identity) -> Result<()> {
        if self.streams.get(&id.id) == Some(&id.serial) {
            self.streams.remove(&id.id);
            self.save_async().await?;
        }
        Ok(())
    }
    fn owned_nodes<'a>(&'a self, graph: &'a Graph) -> impl Iterator<Item = &'a Node> + 'a {
        self.streams
            .iter()
            .filter_map(|(id, serial)| graph.nodes.get(id).filter(|n| n.serial == *serial))
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum MasterScope {
    #[default]
    All,
    Inputs,
}

crate::params!(MasterMute {
    generation: String,
    muted: bool,
    #[serde(default)]
    scope: MasterScope
});

impl MasterMute {
    fn current(&self, g: &Graph) -> bool {
        g.ready && g.connected && g.generation == self.generation
    }
    fn supported_size(g: &Graph) -> bool {
        g.nodes.len() <= 4096 && g.links.len() <= 8192
    }
    fn include_outputs(&self) -> bool {
        self.scope == MasterScope::All
    }
    fn includes_stream(&self, n: &Node) -> bool {
        routing::stream_direction(n)
            .is_some_and(|d| self.include_outputs() || d == Direction::Recording)
    }

    fn changes(&self, graph: &Graph, own: &StreamMutes) -> Vec<(Identity, bool)> {
        let targets = outputs::master_targets(graph);
        let mut out: Vec<_> = targets
            .nodes(self.include_outputs())
            .filter_map(|n| {
                let is_stream = routing::stream_direction(n).is_some();
                ((self.muted || !is_stream) && n.audio.muted == Some(!self.muted))
                    .then(|| (n.identity(graph), is_stream))
            })
            .collect();
        if !self.muted {
            out.extend(
                own.owned_nodes(graph)
                    .filter(|n| self.includes_stream(n) && n.audio.muted.is_some())
                    .map(|n| (n.identity(graph), true)),
            );
        }
        out
    }

    fn confirm(&self, graph: &Graph, own: &StreamMutes) -> Result<()> {
        if !self.current(graph) || !Self::supported_size(graph) {
            return unknown("Audio graph changed before the mute change was confirmed");
        }
        let targets = outputs::master_targets(graph);
        if !self.muted {
            if own
                .owned_nodes(graph)
                .any(|n| self.includes_stream(n) && n.audio.muted.is_some())
            {
                return unknown("A stream could not be confirmed unmuted");
            }
            if targets
                .nodes(self.include_outputs())
                .any(|n| routing::stream_direction(n).is_none() && n.audio.muted == Some(true))
            {
                return unknown("Audio could not be confirmed unmuted");
            }
            return Ok(());
        }
        if targets.unsupported(self.include_outputs()) {
            return fail(
                "unsupported",
                "Active audio capture or playback could not be muted",
            );
        }
        if targets.any_audible(self.include_outputs()) {
            return fail("not_applied", "Audio could not be confirmed muted");
        }
        Ok(())
    }

    async fn apply(&self, native: &Handle, mut graph: Arc<Graph>) -> Result<()> {
        let mut own = StreamMutes::load_async(graph.clone()).await?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut attempted = BTreeSet::new();
        let (mut mutated_any, mut failed) = (false, None::<Failure>);
        for _ in 0..if self.muted { 2 } else { 1 } {
            if !self.current(&graph) || !Self::supported_size(&graph) {
                break;
            }
            for (id, is_stream) in self.changes(&graph, &own) {
                if !attempted.insert((id.id, id.serial.clone())) {
                    continue;
                }
                if Instant::now() >= deadline {
                    return unknown("Audio change was not confirmed by PipeWire");
                }
                let current = native.snapshot();
                let node = match native::validate_identity(&current, &id) {
                    Ok(n) => n,
                    Err(e) if e.code == "stale_node" => continue,
                    Err(_) => return self.confirm(&current, &own),
                };
                if !(is_stream && !self.muted) && node.audio.muted == Some(self.muted) {
                    continue;
                }
                let new_owner = if is_stream && self.muted {
                    own.record_async(&id).await?
                } else {
                    false
                };
                let patch = AudioPatch::mute(Some(self.muted));
                let res = timeout_at(deadline, native.patch(id.clone(), patch))
                    .await
                    .map_unknown("Audio change was not confirmed by PipeWire")?;
                let gone = res.is_err()
                    && native::validate_identity(&native.snapshot(), &id)
                        .is_err_and(|e| e.code == "stale_node");
                let release = match &res {
                    Ok(()) => {
                        mutated_any = true;
                        !self.muted
                    }
                    Err(e) => {
                        mutated_any |= e.outcome == "unknown";
                        gone || (new_owner && e.outcome == "rejected")
                    }
                };
                if is_stream && release {
                    own.forget_async(&id)
                        .await
                        .map_unknown("Stream mute ownership could not be saved")?;
                }
                if let Err(e) = res {
                    if !gone && (failed.is_none() || e.outcome == "unknown") {
                        failed = Some(e);
                    }
                }
            }
            graph = native.snapshot();
        }
        if self.current(&graph) && own.retain_live(&graph) {
            own.save_async()
                .await
                .map_unknown("Stream mute ownership could not be saved")?;
        }
        match failed {
            Some(e) if mutated_any && e.outcome != "unknown" => unknown(e.message),
            Some(e) => Err(e),
            None => self.confirm(&graph, &own),
        }
    }
}

impl Service {
    pub(super) async fn master_mute_request(&self, request: &Request) -> Result<Value> {
        let params: MasterMute = request.params()?;
        let native = self.native()?;
        self.mutate("audio.mute_all", false, || async {
            let graph = native.snapshot();
            if !params.current(&graph) {
                return fail(
                    "stale_graph",
                    "Audio graph changed. Refresh before retrying",
                );
            }
            if !MasterMute::supported_size(&graph) {
                return fail("too_large", "Audio graph is too large to mute safely");
            }
            let result = params.apply(native, graph).await;
            self.publish_graph(&native.snapshot());
            result?;
            Ok(json!({"outcome": "applied"}))
        })
        .await
    }
}
