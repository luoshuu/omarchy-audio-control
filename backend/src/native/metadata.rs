//! Checked metadata writes on the existing PipeWire thread.
use super::{Graph, Handle, Identity, MetadataValue, Proxies, validate_identity};
use crate::protocol::{ResExt, Result, fail, unknown};
use std::io::Write;

#[derive(Clone)]
pub struct Change {
    pub store: &'static str,
    pub id: u32,
    pub subject: u32,
    pub key: String,
    pub before: Option<MetadataValue>,
    pub after: Option<MetadataValue>,
}

#[derive(Clone)]
pub struct Batch {
    pub generation: String,
    pub changes: Vec<Change>,
    pub nodes: Vec<Identity>,
    /// Admission-only destination identities that must exist on forward apply,
    /// but may vanish before rollback (ID reuse with a different serial is still rejected).
    pub target_nodes: Vec<Identity>,
    /// Compare at admission only; the operation may change these values.
    pub checks: Vec<Change>,
}

pub fn value<'a>(graph: &'a Graph, store: &str, key: &str) -> Option<&'a MetadataValue> {
    subject_value(graph, store, 0, key)
}

pub fn subject_value<'a>(
    graph: &'a Graph,
    store: &str,
    subject: u32,
    key: &str,
) -> Option<&'a MetadataValue> {
    let map = graph.metadata.get(store)?;
    if key.len() <= 256 {
        let mut buf = [0u8; 272];
        let mut cur = std::io::Cursor::new(&mut buf[..]);
        if write!(cur, "{subject}:{key}").is_ok() {
            let n = cur.position() as usize;
            if let Ok(k) = std::str::from_utf8(&buf[..n]) {
                return map.get(k);
            }
        }
    }
    map.get(&format!("{subject}:{key}"))
}

impl Batch {
    fn validate_inner(&self, graph: &Graph, allow_vanished_targets: bool) -> Result<()> {
        if !graph.ready
            || !graph.connected
            || graph.generation != self.generation
            || self
                .changes
                .iter()
                .chain(&self.checks)
                .any(|c| graph.metadata_ids.get(c.store) != Some(&c.id))
        {
            return fail(
                "stale_graph",
                "Audio settings changed; refresh before retrying",
            );
        }
        for id in &self.nodes {
            if graph.nodes.contains_key(&id.id)
                || !self
                    .changes
                    .iter()
                    .any(|c| c.subject == id.id && c.subject != 0)
            {
                validate_identity(graph, id)?;
            }
        }
        for id in &self.target_nodes {
            if !allow_vanished_targets || graph.nodes.contains_key(&id.id) {
                validate_identity(graph, id)?;
            }
        }
        Ok(())
    }

    fn validate(&self, graph: &Graph) -> Result<()> {
        self.validate_inner(graph, false)
    }

    fn active(c: &Change, graph: &Graph) -> bool {
        c.subject == 0 || graph.nodes.contains_key(&c.subject)
    }

    pub(super) fn apply(&self, graph: &Graph, proxies: &Proxies) -> Result<()> {
        self.validate(graph)?;
        for c in self
            .changes
            .iter()
            .chain(&self.checks)
            .filter(|c| Self::active(c, graph))
        {
            if subject_value(graph, c.store, c.subject, &c.key) != c.before.as_ref() {
                return fail(
                    "conflict",
                    "Audio setting changed before the operation started",
                );
            }
            if !proxies.metadata.contains_key(&c.id) {
                return fail("stale_graph", "Audio settings disappeared");
            }
        }
        for c in self
            .changes
            .iter()
            .filter(|c| Self::active(c, graph) && c.before != c.after)
        {
            proxies.metadata[&c.id].0.set_property(
                c.subject,
                &c.key,
                c.after.as_ref().map(|v| v.type_.as_str()),
                c.after.as_ref().map(|v| v.value.as_str()),
            );
        }
        Ok(())
    }

    pub fn confirmed(&self, graph: &Graph) -> bool {
        self.validate(graph).is_ok()
            && self
                .changes
                .iter()
                .filter(|c| Self::active(c, graph))
                .all(|c| subject_value(graph, c.store, c.subject, &c.key) == c.after.as_ref())
    }

    pub fn rollback(&self, graph: &Graph) -> Result<Self> {
        self.validate_inner(graph, true)?;
        let mut rb = self.clone();
        for c in &mut rb.checks {
            c.before = subject_value(graph, c.store, c.subject, &c.key).cloned();
            c.after = c.before.clone();
        }
        rb.changes.retain(|c| Self::active(c, graph));
        rb.nodes.retain(|n| graph.nodes.contains_key(&n.id));
        rb.target_nodes.clear();
        for c in &mut rb.changes {
            let current = subject_value(graph, c.store, c.subject, &c.key).cloned();
            if current != c.before && current != c.after {
                return unknown("Another client changed the audio setting; rollback was skipped");
            }
            c.after = c.before.take();
            c.before = current;
        }
        Ok(rb)
    }
}

impl Handle {
    pub async fn metadata(&self, batch: Batch) -> Result<()> {
        batch.validate(&self.snapshot())?;
        let expected = batch.clone();
        self.send_and_wait(
            move |graph, proxies| batch.apply(graph, proxies),
            "PipeWire disconnected during the setting change",
            "Audio setting change was not confirmed",
            move |graph| {
                expected
                    .validate(graph)
                    .map_unknown("Audio settings disappeared during the change")?;
                Ok(expected.confirmed(graph))
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_metadata_and_concurrent_writes_are_not_rolled_back() {
        let before = MetadataValue {
            subject: 0,
            key: "test".into(),
            value: "false".into(),
            type_: "Spa:String:JSON".into(),
        };
        let after = MetadataValue {
            value: "true".into(),
            ..before.clone()
        };
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "session".into(),
            ..Graph::default()
        };
        graph.metadata_ids.insert("sm-settings".into(), 10);
        graph
            .metadata
            .entry("sm-settings".into())
            .or_default()
            .insert("0:test".into(), after.clone());
        let batch = Batch {
            generation: "session".into(),
            nodes: vec![],
            target_nodes: vec![],
            checks: vec![],
            changes: vec![Change {
                store: "sm-settings",
                id: 10,
                subject: 0,
                key: "test".into(),
                before: Some(before.clone()),
                after: Some(after),
            }],
        };
        assert!(batch.confirmed(&graph));
        assert_eq!(
            batch.rollback(&graph).unwrap().changes[0].after,
            Some(before)
        );
        graph
            .metadata
            .get_mut("sm-settings")
            .unwrap()
            .get_mut("0:test")
            .unwrap()
            .value = "external".into();
        assert!(batch.rollback(&graph).is_err());
        assert_eq!(
            batch.apply(&graph, &Proxies::default()).unwrap_err().code,
            "conflict"
        );
        graph.metadata_ids.insert("sm-settings".into(), 11);
        assert_eq!(batch.validate(&graph).unwrap_err().code, "stale_graph");
        assert!(!batch.confirmed(&graph));
    }
    #[test]
    fn node_identity_guards_reject_reuse_and_skip_vanished_stream_subjects() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        graph.metadata_ids.insert("default".into(), 10);
        graph.nodes.insert(
            20,
            super::super::Node {
                id: 20,
                serial: "100".into(),
                ..Default::default()
            },
        );
        let batch = Batch {
            generation: "test".into(),
            nodes: vec![Identity {
                generation: "test".into(),
                id: 20,
                serial: "100".into(),
            }],
            target_nodes: vec![],
            checks: vec![],
            changes: vec![Change {
                store: "default",
                id: 10,
                subject: 20,
                key: "target.object".into(),
                before: None,
                after: None,
            }],
        };
        assert!(batch.confirmed(&graph));
        graph.nodes.get_mut(&20).unwrap().serial = "101".into();
        assert_eq!(
            batch.apply(&graph, &Proxies::default()).unwrap_err().code,
            "stale_node"
        );
        assert!(batch.rollback(&graph).is_err());
        graph.nodes.remove(&20);
        assert!(batch.apply(&graph, &Proxies::default()).is_ok());
        assert!(batch.rollback(&graph).unwrap().changes.is_empty());
    }
    #[test]
    fn admission_checks_reject_a_new_default_without_writing_metadata() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        graph.metadata_ids.insert("default".into(), 10);
        let value = MetadataValue {
            subject: 0,
            key: "default.audio.sink".into(),
            value: "old".into(),
            type_: "Spa:String:JSON".into(),
        };
        let batch = Batch {
            generation: "test".into(),
            nodes: vec![],
            target_nodes: vec![],
            changes: vec![],
            checks: vec![Change {
                store: "default",
                id: 10,
                subject: 0,
                key: value.key.clone(),
                before: Some(value.clone()),
                after: None,
            }],
        };
        graph.metadata.entry("default".into()).or_default().insert(
            "0:default.audio.sink".into(),
            MetadataValue {
                value: "external".into(),
                ..value
            },
        );
        assert_eq!(
            batch.apply(&graph, &Proxies::default()).unwrap_err().code,
            "conflict"
        );
    }

    #[test]
    fn rollback_allows_vanished_target_node_but_rejects_target_id_reuse() {
        let mut graph = Graph {
            connected: true,
            ready: true,
            generation: "test".into(),
            ..Graph::default()
        };
        graph.metadata_ids.insert("default".into(), 10);
        graph.nodes.insert(
            30,
            super::super::Node {
                id: 30,
                serial: "300".into(),
                ..Default::default()
            },
        );
        let before = MetadataValue {
            subject: 0,
            key: "default.configured.audio.sink".into(),
            value: r#"{"name":"old"}"#.into(),
            type_: "Spa:String:JSON".into(),
        };
        let after = MetadataValue {
            value: r#"{"name":"new"}"#.into(),
            ..before.clone()
        };
        graph
            .metadata
            .entry("default".into())
            .or_default()
            .insert("0:default.configured.audio.sink".into(), after.clone());
        let batch = Batch {
            generation: "test".into(),
            nodes: vec![],
            target_nodes: vec![Identity {
                generation: "test".into(),
                id: 30,
                serial: "300".into(),
            }],
            checks: vec![],
            changes: vec![Change {
                store: "default",
                id: 10,
                subject: 0,
                key: "default.configured.audio.sink".into(),
                before: Some(before.clone()),
                after: Some(after),
            }],
        };
        // Target ID reused by a different node must fail rollback.
        graph.nodes.get_mut(&30).unwrap().serial = "301".into();
        assert_eq!(batch.rollback(&graph).err().unwrap().code, "stale_node");
        // Vanished target device must still allow rollback to restore prior metadata.
        graph.nodes.remove(&30);
        assert_eq!(
            batch.apply(&graph, &Proxies::default()).unwrap_err().code,
            "stale_node"
        );
        let rollback = batch.rollback(&graph).unwrap();
        assert!(rollback.target_nodes.is_empty());
        assert_eq!(rollback.changes[0].after, Some(before));
    }
}
