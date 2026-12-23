//! Port selection and rollback on the existing PipeWire connection.
use super::{Graph, Handle, Identity, Proxies, audio, catalog, validate_identity};
use crate::protocol::{OptExt, ResExt, Result, fail, unknown};
use pipewire::spa;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Port {
    index: i32,
    name: String,
}
impl Port {
    fn matches(&self, port: &catalog::Port) -> bool {
        self.index == port.index && self.name == port.name
    }
}
impl From<&catalog::Port> for Port {
    fn from(p: &catalog::Port) -> Self {
        Self {
            index: p.index,
            name: p.name.clone(),
        }
    }
}

#[derive(Clone)]
struct Change {
    identity: Identity,
    pub(super) device_id: u32,
    device_serial: String,
    profile_device: i32,
    profile: Option<i32>,
    observed: u64,
    before: Port,
    after: Port,
}

fn endpoint<'a>(graph: &'a Graph, identity: &Identity) -> Result<catalog::Endpoint<'a>> {
    let node = validate_identity(graph, identity)?;
    let ep = catalog::endpoint(graph, node)
        .or_fail("unavailable", "Audio ports are unavailable or ambiguous")?;
    if !ep.device.catalog_ready || ep.device.param_request.is_some() {
        return fail("busy", "Audio ports are updating");
    }
    if !ep.device.route_writable {
        return fail("unsupported", "This device does not allow port changes");
    }
    Ok(ep)
}

impl Change {
    fn new(graph: &Graph, identity: Identity, port: &str) -> Result<Self> {
        if !crate::storage::is_valid_id(port, 160) {
            return fail("invalid_params", "Invalid audio port");
        }
        let ep = endpoint(graph, &identity)?;
        let before = ep
            .active
            .or_fail("unsupported", "The current audio port is unknown")?;
        let after = ep
            .choices
            .iter()
            .find(|p| p.name == port)
            .or_fail("unavailable", "That audio port is no longer available")?;
        let device_serial = ep
            .device
            .serial()
            .or_fail("unsupported", "Audio device identity is unavailable")?;
        Ok(Self {
            identity,
            device_id: ep.device.id,
            device_serial: device_serial.to_owned(),
            profile_device: ep.profile_device,
            profile: ep.device.catalog.profile(),
            observed: ep.device.route_revision,
            before: before.into(),
            after: (*after).into(),
        })
    }

    fn inspect<'a>(&self, graph: &'a Graph) -> Result<catalog::Endpoint<'a>> {
        let ep = endpoint(graph, &self.identity)?;
        if ep.device.id != self.device_id
            || ep.device.serial() != Some(self.device_serial.as_str())
            || ep.profile_device != self.profile_device
            || ep.device.catalog.profile() != self.profile
        {
            return fail(
                "stale_node",
                "Audio device or profile changed during port selection",
            );
        }
        Ok(ep)
    }

    fn apply(&self, graph: &Graph, proxies: &Proxies) -> Result<()> {
        let ep = self.inspect(graph)?;
        if ep.device.route_revision != self.observed
            || !ep.active.is_some_and(|p| self.before.matches(p))
        {
            return fail(
                "conflict",
                "Audio port changed before the operation started",
            );
        }
        if !ep.choices.iter().any(|p| self.after.matches(p)) {
            return fail("unavailable", "That audio port is no longer available");
        }
        // Omit Props so the session manager restores the destination port's own volume/mute.
        audio::set_device_param(
            proxies,
            self.device_id,
            "stale_node",
            spa::param::ParamType::Route,
            spa::sys::SPA_TYPE_OBJECT_ParamRoute,
            audio::route_properties(self.after.index, self.profile_device, None),
            "audio port parameters",
        )
    }

    fn confirmed(&self, graph: &Graph) -> Result<bool> {
        let ep = self.inspect(graph)?;
        Ok(ep.device.route_revision != self.observed
            && ep.active.is_some_and(|p| self.after.matches(p)))
    }

    fn rollback(&self, graph: &Graph) -> Result<Self> {
        let ep = self.inspect(graph)?;
        let current = ep.active.map(Port::from);
        if current.as_ref() != Some(&self.before) && current.as_ref() != Some(&self.after) {
            return unknown("Another client changed the audio port; rollback was skipped");
        }
        if !ep.choices.iter().any(|p| self.before.matches(p)) {
            return unknown("The previous audio port is no longer available");
        }
        Ok(Self {
            before: current.unwrap(),
            after: self.before.clone(),
            observed: ep.device.route_revision,
            ..self.clone()
        })
    }
}

impl Handle {
    /// Caller owns the service transaction and companion-compatible mutation lock.
    pub async fn select_port(&self, identity: Identity, port: &str) -> Result<()> {
        let change = Change::new(&self.snapshot(), identity, port)?;
        if change.before == change.after {
            return Ok(());
        }
        if let Err(error) = self.port_change(change.clone()).await {
            if error.outcome != "unknown" {
                return Err(error);
            }
            const UNSAFE_ROLLBACK: &str =
                "Audio port could not be confirmed; its previous port cannot be safely restored";
            let rollback = self
                .wait_graph(
                    Duration::from_secs(3),
                    UNSAFE_ROLLBACK,
                    "PipeWire disconnected during port rollback",
                    |graph| match change.rollback(graph) {
                        Ok(rb) => Ok(Some(rb)),
                        Err(e) if e.code == "busy" => Ok(None),
                        Err(e) => Err(e),
                    },
                )
                .await
                .map_unknown(UNSAFE_ROLLBACK)?;
            self.port_change(rollback)
                .await
                .map_unknown("Audio port could not be confirmed or restored")?;
            return fail(
                "not_applied",
                "Audio port change was not confirmed; its previous port was restored",
            );
        }
        Ok(())
    }

    async fn port_change(&self, change: Change) -> Result<()> {
        let expected = change.clone();
        self.send_and_wait(
            move |graph, proxies| change.apply(graph, proxies),
            "PipeWire disconnected during port selection",
            "Audio port change was not confirmed",
            move |graph| match expected.confirmed(graph) {
                Ok(done) => Ok(done),
                Err(e) if e.code == "busy" => Ok(false),
                Err(_) => unknown("Audio device or port changed during selection"),
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Device, Node};
    use super::*;
    use spa::pod::{Object, Property, Value, ValueArray};
    use std::{collections::BTreeMap, sync::Arc};

    fn active(graph: &mut Graph, index: i32) {
        let device = graph.devices.get_mut(&10).unwrap();
        Arc::make_mut(&mut device.catalog).read(
            spa::sys::SPA_PARAM_Route,
            0,
            &Object {
                type_: spa::sys::SPA_TYPE_OBJECT_ParamRoute,
                id: spa::sys::SPA_PARAM_Route,
                properties: vec![
                    Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(index)),
                    Property::new(spa::sys::SPA_PARAM_ROUTE_device, Value::Int(4)),
                ],
            },
        );
        device.route_revision += 1;
    }

    fn fixture() -> (Graph, Identity) {
        let mut catalog = catalog::Catalog::default();
        for index in 0..3 {
            catalog.read(
                spa::sys::SPA_PARAM_EnumRoute,
                index,
                &Object {
                    type_: spa::sys::SPA_TYPE_OBJECT_ParamRoute,
                    id: spa::sys::SPA_PARAM_EnumRoute,
                    properties: vec![
                        Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(index as i32)),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_name,
                            Value::String(format!("port{index}")),
                        ),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_direction,
                            Value::Id(spa::utils::Id(spa::sys::SPA_DIRECTION_OUTPUT)),
                        ),
                        Property::new(
                            spa::sys::SPA_PARAM_ROUTE_devices,
                            Value::ValueArray(ValueArray::Int(vec![4])),
                        ),
                    ],
                },
            );
        }
        let identity = Identity {
            generation: "session".into(),
            id: 20,
            serial: "200".into(),
        };
        let mut graph = Graph {
            generation: identity.generation.clone(),
            connected: true,
            ready: true,
            devices: [(
                10,
                Device {
                    id: 10,
                    properties: [("object.serial".into(), "100".into())].into(),
                    catalog: Arc::new(catalog),
                    catalog_ready: true,
                    route_writable: true,
                    ..Device::default()
                },
            )]
            .into(),
            nodes: [(
                20,
                Node {
                    id: 20,
                    serial: identity.serial.clone(),
                    name: "speaker".into(),
                    properties: BTreeMap::from([
                        ("media.class".into(), "Audio/Sink".into()),
                        ("device.id".into(), "10".into()),
                        ("card.profile.device".into(), "4".into()),
                    ]),
                    ..Node::default()
                },
            )]
            .into(),
            ..Graph::default()
        };
        active(&mut graph, 0);
        (graph, identity)
    }

    #[test]
    fn rollback_requires_fresh_state_and_preserves_other_clients() {
        let (mut graph, identity) = fixture();
        let change = Change::new(&graph, identity, "port1").unwrap();
        assert!(!change.confirmed(&graph).unwrap());
        let rollback = change.rollback(&graph).unwrap();
        assert!(
            !rollback.confirmed(&graph).unwrap(),
            "Cached original port is not rollback confirmation"
        );
        active(&mut graph, 0);
        assert!(rollback.confirmed(&graph).unwrap());
        active(&mut graph, 1);
        assert!(change.confirmed(&graph).unwrap());
        assert_eq!(change.rollback(&graph).unwrap().after.name, "port0");
        active(&mut graph, 2);
        assert!(change.rollback(&graph).is_err());
        assert_eq!(
            change.apply(&graph, &Proxies::default()).unwrap_err().code,
            "conflict"
        );
        graph
            .devices
            .get_mut(&10)
            .unwrap()
            .properties
            .insert("object.serial".into(), "replacement".into());
        assert!(change.rollback(&graph).is_err());
        assert!(change.confirmed(&graph).is_err());
    }

    #[test]
    fn port_changes_reject_read_only_pending_and_monitor_devices() {
        let (mut graph, identity) = fixture();
        assert!(graph.nodes[&20].audio.volumes.is_empty());
        assert_eq!(
            catalog::port_identity(&graph, "output", "speaker")
                .unwrap()
                .serial,
            identity.serial
        );
        assert!(catalog::port_identity(&graph, "input", "speaker").is_none());
        graph.devices.get_mut(&10).unwrap().route_writable = false;
        assert_eq!(
            Change::new(&graph, identity.clone(), "port1")
                .err()
                .unwrap()
                .code,
            "unsupported"
        );
        graph.devices.get_mut(&10).unwrap().route_writable = true;
        graph.devices.get_mut(&10).unwrap().param_request = Some(1);
        assert_eq!(
            Change::new(&graph, identity.clone(), "port1")
                .err()
                .unwrap()
                .code,
            "busy"
        );
        graph.devices.get_mut(&10).unwrap().param_request = None;
        graph.nodes.get_mut(&20).unwrap().properties.extend([
            ("media.class".into(), "Audio/Source".into()),
            ("device.class".into(), "monitor".into()),
        ]);
        assert_eq!(
            Change::new(&graph, identity, "port1").err().unwrap().code,
            "unavailable"
        );
    }
}
