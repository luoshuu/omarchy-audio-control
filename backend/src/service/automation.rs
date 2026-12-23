//! Subscription-owned reconciliation. Lock retries never replay uncertain changes.
use super::Service;
use super::commands::stream_gone;
use crate::automation::{self, PlannedRoute};
use crate::files::{self, FileLock};
use crate::native::{Graph, Handle};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

fn stopping(service: &Service, shutdown: &tokio::sync::watch::Receiver<bool>) -> bool {
    *shutdown.borrow() || service.draining.load(Ordering::SeqCst)
}

fn has_group_work(graph: &Graph, rules: &Value) -> bool {
    rules["outputGroups"]
        .as_array()
        .is_some_and(|g| !g.is_empty())
        || graph
            .nodes
            .values()
            .any(|n| crate::storage::group_sink(&n.name))
}

#[derive(Default)]
struct History {
    signature: String,
    groups: String,
    attempted: BTreeSet<String>,
    paused: bool,
}

impl History {
    fn rules<'a>(&mut self, snapshot: &'a Value) -> Option<&'a Value> {
        let rules = readable_rules(snapshot);
        self.paused |= rules.is_none();
        rules
    }
    fn plan(
        &mut self,
        service: &Service,
        native: &Handle,
    ) -> Option<(String, String, bool, Vec<PlannedRoute>)> {
        let snapshot = service.state.borrow().clone();
        let rules = self.rules(&snapshot)?;
        let graph = native.snapshot();
        if !graph.ready || *service.users.borrow() == 0 {
            return None;
        }
        let groups = automation::group_signature(&graph, rules);
        let work = has_group_work(&graph, rules);
        if !work {
            service.clear_pending_groups();
        }
        let reconcile = work && groups != self.groups;
        Some((
            automation::signature(&graph, rules),
            groups,
            reconcile,
            automation::routes(&graph, rules),
        ))
    }
}

impl Service {
    fn automation_error(&self, message: &str) {
        self.update_state(|s| s["automationError"] = json!(message));
    }
    pub(super) fn start_automation(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let (mut users, mut state, mut shutdown) = (
            self.users.subscribe(),
            self.subscribe(),
            self.shutdown.subscribe(),
        );
        tokio::spawn(async move {
            const QUIET: Duration = Duration::from_millis(600);
            let mut history = History::default();
            let mut deadline = None;
            let mut settling = None;
            while !*shutdown.borrow() {
                let elapsed = tokio::select! {
                    _ = shutdown.changed() => return,
                    r = users.changed() => if r.is_err() { return } else { false },
                    r = state.changed() => if r.is_err() { return } else { false },
                    _ = async { if let Some(t) = deadline { sleep_until(t).await } }, if deadline.is_some() => true,
                };
                if *users.borrow_and_update() == 0 {
                    history = History::default();
                    settling = None;
                    deadline = None;
                    continue;
                }
                let Some(service) = weak.upgrade().filter(|s| !stopping(s, &shutdown)) else {
                    return;
                };
                let Some(native) = &service.native else {
                    return;
                };
                let snap = state.borrow_and_update().clone();
                let Some(rules) = history.rules(&snap) else {
                    settling = None;
                    deadline = None;
                    continue;
                };
                let graph = native.snapshot();
                // Only inventory changes extend the quiet period, and never past three seconds.
                let settled = match &mut settling {
                    Some((previous, limit)) if !elapsed => {
                        let next = automation::group_signature(&graph, rules);
                        if next != *previous {
                            *previous = next;
                            deadline = Some((Instant::now() + QUIET).min(*limit));
                        }
                        continue;
                    }
                    _ => settling.take().is_some(),
                };
                deadline = None;
                if settled && std::mem::take(&mut history.paused) {
                    history.signature.clear();
                    history.groups.clear();
                }
                if !graph.ready {
                    continue;
                }
                let groups = automation::group_signature(&graph, rules);
                if !history.paused
                    && groups == history.groups
                    && automation::signature(&graph, rules) == history.signature
                {
                    continue;
                }
                if !settled {
                    let now = Instant::now();
                    settling = Some((groups, now + Duration::from_secs(3)));
                    deadline = Some(now + QUIET);
                    continue;
                }
                let _tx = service.mutation.lock().await;
                if *users.borrow() == 0 || stopping(&service, &shutdown) {
                    continue;
                }
                // A scene may have replaced nodes while we waited for the queue.
                let Some((signature, groups, reconcile, routes)) = history.plan(&service, native)
                else {
                    continue;
                };
                if all_routes_attempted(&routes, &mut history.attempted) && !reconcile {
                    (history.signature, history.groups) = (signature, groups);
                    continue;
                }
                let _lock = match FileLock::mutation().await {
                    Ok(l) => l,
                    Err(e) => {
                        if e.code == "busy" {
                            deadline = Some(Instant::now() + Duration::from_secs(1));
                        } else {
                            history.signature = signature;
                            service.automation_error(
                                "Automatic routing could not acquire audio control",
                            );
                        }
                        continue;
                    }
                };
                let idle = *users.borrow() == 0 || stopping(&service, &shutdown);
                if idle || service.reload_stores().await.is_err() {
                    continue;
                }
                let Some((signature, groups, reconcile, routes)) = history.plan(&service, native)
                else {
                    continue;
                };
                (history.signature, history.groups) = (signature, groups);
                let _busy = service.busy("transaction");
                if reconcile {
                    let res = service
                        .change_groups(crate::groups::Change::Reconcile)
                        .await;
                    service.apply_reconcile_state(res);
                }
                let started = std::time::Instant::now();
                let mut tracker = PendingClearTracker::default();
                let mut cleared_keys = Vec::new();
                let mut iter = routes.into_iter();
                for route in iter.by_ref() {
                    history.paused = readable_rules(&service.state.borrow()).is_none();
                    if history.paused
                        || *users.borrow() == 0
                        || stopping(&service, &shutdown)
                        || started.elapsed().as_secs() > 60
                    {
                        tracker.record_incomplete(route.clear_pending);
                        break;
                    }
                    if history.attempted.contains(&route.key) {
                        tracker.record_incomplete(route.clear_pending);
                        continue;
                    }
                    match crate::routing::set(native, &route.set).await {
                        Ok(()) => {
                            if route.clear_pending.is_some() {
                                cleared_keys.push(route.key);
                            }
                            tracker.record_success(route.clear_pending);
                        }
                        Err(e)
                            if e.code == "stale_node"
                                && stream_gone(native, &route.set.identity) => {}
                        Err(e) => {
                            tracker.record_incomplete(route.clear_pending);
                            history.attempted.insert(route.key);
                            service.automation_error("An application rule could not be applied");
                            if e.outcome == "unknown" {
                                break;
                            }
                        }
                    }
                }
                for rem in iter {
                    tracker.record_incomplete(rem.clear_pending);
                }
                let cleared = tracker.finish();
                if !cleared.is_empty() {
                    if let Some(storage) = service.storage.clone() {
                        let saved = files::blocking("Store writer stopped", false, move || {
                            storage.update(crate::storage::Kind::Rules, |s| {
                                for (a, d) in &cleared {
                                    crate::storage::set_pending_default(s, a, d, false);
                                }
                                Ok(())
                            })
                        })
                        .await;
                        if saved.is_err() {
                            history.attempted.extend(cleared_keys);
                            service.automation_error(
                                "Automatic routing could not save cleared default rules",
                            );
                        }
                        let _ = service.reload_stores().await;
                    }
                }
                let snap = service.state.borrow().clone();
                if let Some(rules) = history.rules(&snap) {
                    let graph = native.snapshot();
                    if graph.ready
                        && !history.paused
                        && all_routes_attempted(
                            &automation::routes(&graph, rules),
                            &mut history.attempted,
                        )
                    {
                        history.signature = automation::signature(&graph, rules);
                    }
                }
            }
        });
    }
}

fn readable_rules(snapshot: &Value) -> Option<&Value> {
    let rules = &snapshot["stores"]["rules"];
    (rules.is_object() && snapshot["storeErrors"]["rules"].is_null()).then_some(rules)
}

#[derive(Default)]
struct PendingClearTracker {
    succeeded: BTreeSet<(String, String)>,
    incomplete: BTreeSet<(String, String)>,
}
impl PendingClearTracker {
    fn record_success(&mut self, entry: Option<(String, String)>) {
        self.succeeded.extend(entry);
    }
    fn record_incomplete(&mut self, entry: Option<(String, String)>) {
        self.incomplete.extend(entry);
    }
    fn finish(self) -> Vec<(String, String)> {
        self.succeeded
            .into_iter()
            .filter(|e| !self.incomplete.contains(e))
            .collect()
    }
}

fn all_routes_attempted(routes: &[PlannedRoute], attempted: &mut BTreeSet<String>) -> bool {
    let active: BTreeSet<_> = routes.iter().map(|r| r.key.as_str()).collect();
    attempted.retain(|k| active.contains(k.as_str()));
    active.len() == attempted.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Graph, MetadataValue, Node};
    use std::collections::BTreeMap;

    #[test]
    fn pending_clear_tracker_requires_every_stream_for_an_app_to_succeed() {
        let mut tracker = PendingClearTracker::default();
        tracker.record_success(Some(("firefox".into(), "playback".into())));
        tracker.record_incomplete(Some(("firefox".into(), "playback".into())));
        tracker.record_success(Some(("vlc".into(), "playback".into())));
        assert_eq!(tracker.finish(), vec![("vlc".into(), "playback".into())]);
    }

    #[test]
    fn route_attempts_expire_when_the_plan_no_longer_contains_them() {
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
                name: "vlc".into(),
                state: "Running".into(),
                properties: BTreeMap::from([
                    ("media.class".into(), "Stream/Output/Audio".into()),
                    ("application.name".into(), "VLC".into()),
                ]),
                ..Node::default()
            },
        );
        graph.metadata_ids.insert("default".into(), 10);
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
            "appRules": [{"app": "vlc", "direction": "playback", "target": "output_a"}],
            "outputGroups": []
        });
        let mut attempted = BTreeSet::new();
        let routes = crate::automation::routes(&graph, &rules);
        assert_eq!(routes.len(), 1);
        assert!(!all_routes_attempted(&routes, &mut attempted));
        attempted.insert(routes[0].key.clone());
        assert!(all_routes_attempted(&routes, &mut attempted));
        assert!(all_routes_attempted(&[], &mut attempted));
        assert!(!all_routes_attempted(&routes, &mut attempted));
    }
}
