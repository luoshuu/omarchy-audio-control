//! Profile writes use the existing device proxy and wait for fresh SPA state.
use super::{Device, Graph, Handle, Identity, Node, Proxies, audio, catalog, validate_identity};
use crate::protocol::{OptExt, Result, fail, unknown};
use pipewire::spa::{
    self,
    pod::{Property, Value},
};

#[derive(Clone, Debug)]
pub(crate) struct Guard {
    pub identity: Identity,
    pub profile: catalog::Profile,
}

pub(crate) fn device<'a>(graph: &'a Graph, identity: &Identity) -> Result<&'a Device> {
    identity.validate_graph(graph)?;
    let dev = graph
        .devices
        .get(&identity.id)
        .filter(|d| !identity.serial.is_empty() && d.serial() == Some(identity.serial.as_str()))
        .or_fail("stale_device", "Audio device disappeared or was replaced")?;
    if !dev.catalog_ready || dev.param_request.is_some() {
        return fail("busy", "Audio profiles are updating");
    }
    Ok(dev)
}
impl Guard {
    pub fn inspect<'a>(&self, graph: &'a Graph) -> Result<&'a Device> {
        let dev = device(graph, &self.identity)?;
        let card = catalog::card(graph, dev)
            .or_fail("unavailable", "Audio profiles are unavailable or ambiguous")?;
        if !card
            .active
            .is_some_and(|p| p.index == self.profile.index && p.name == self.profile.name)
        {
            return fail("conflict", "Another client changed the audio profile");
        }
        Ok(dev)
    }
    pub(crate) fn active_endpoints<'a>(&self, graph: &'a Graph) -> Vec<&'a Node> {
        graph
            .nodes
            .values()
            .filter(|n| {
                let inactive_bt = self.profile.sources == 0
                    && n.class() == "Audio/Source"
                    && n.is_bluez_loopback()
                    && n.state != "Running";
                !inactive_bt
                    && n.prop_u32("device.id") == Some(self.identity.id)
                    && matches!(n.class(), "Audio/Sink" | "Audio/Source")
            })
            .collect()
    }
}

pub(crate) struct Selection {
    pub before: Guard,
    pub after: Guard,
    pub address: Option<String>,
}
impl Selection {
    pub fn new(graph: &Graph, identity: Identity, profile: &str) -> Result<Self> {
        if !crate::storage::is_valid_id(profile, 160) {
            return fail("invalid_params", "Invalid audio profile");
        }
        let dev = device(graph, &identity)?;
        if !dev.profile_writable {
            return fail("unsupported", "This device does not allow profile changes");
        }
        let card = catalog::card(graph, dev)
            .or_fail("unavailable", "Audio profiles are unavailable or ambiguous")?;
        let before = card
            .active
            .or_fail("unsupported", "The current audio profile is unknown")?;
        let after = card
            .choices
            .iter()
            .find(|p| p.name == profile)
            .or_fail("unavailable", "That audio profile is no longer available")?;
        let address = card
            .bluetooth
            .then(|| {
                dev.prop("api.bluez5.address")
                    .or_else(|| dev.prop("device.string"))
                    .and_then(|raw| {
                        crate::storage::strict_bluetooth_address(
                            raw.strip_prefix("bluez_card.").unwrap_or(raw),
                        )
                    })
                    .or_fail("unavailable", "Bluetooth device address is unavailable")
            })
            .transpose()?;
        Ok(Self {
            before: Guard {
                identity: identity.clone(),
                profile: before.clone(),
            },
            after: Guard {
                identity,
                profile: (*after).clone(),
            },
            address,
        })
    }
}

#[derive(Clone)]
struct Change {
    before: Guard,
    after: Guard,
    observed: u64,
    prepared: Vec<Identity>,
    require_prepared: bool,
}
impl Change {
    fn validate(&self, graph: &Graph) -> Result<u32> {
        let dev = self.before.inspect(graph)?;
        if !dev.profile_writable || dev.profile_revision != self.observed {
            return fail(
                "conflict",
                "Audio profile changed before the operation started",
            );
        }
        let card = catalog::card(graph, dev).unwrap();
        if !card
            .choices
            .iter()
            .any(|p| p.index == self.after.profile.index && p.name == self.after.profile.name)
        {
            return fail("unavailable", "That audio profile is no longer available");
        }
        if self.require_prepared {
            for id in &self.prepared {
                let node = validate_identity(graph, id)?;
                let muted = audio::route_for(graph, node)
                    .and_then(|(_, r)| r.audio.muted)
                    .or(node.audio.muted);
                if muted != Some(true) {
                    return fail("conflict", "Audio changed during profile preparation");
                }
            }
            if self
                .before
                .active_endpoints(graph)
                .into_iter()
                .any(|n| !self.prepared.iter().any(|id| id.matches(n)))
            {
                return fail(
                    "conflict",
                    "Audio endpoints changed during profile preparation",
                );
            }
        }
        Ok(dev.id)
    }
    fn apply(&self, graph: &Graph, proxies: &Proxies) -> Result<()> {
        let device_id = self.validate(graph)?;
        let data = profile_pod(self.after.profile.index)?;
        audio::set_device_pod(
            proxies,
            device_id,
            "stale_device",
            spa::param::ParamType::Profile,
            &data,
            "audio profile parameters",
        )
    }
}

fn profile_pod(index: i32) -> Result<Vec<u8>> {
    audio::encode_pod(
        spa::sys::SPA_TYPE_OBJECT_ParamProfile,
        spa::sys::SPA_PARAM_Profile,
        vec![
            Property::new(spa::sys::SPA_PARAM_PROFILE_index, Value::Int(index)),
            Property::new(spa::sys::SPA_PARAM_PROFILE_save, Value::Bool(true)),
        ],
        "encoding_error",
        "Could not encode audio profile parameters",
    )
}
impl Handle {
    /// Rollback must be able to leave a broken target even when muting failed.
    pub(crate) async fn switch_profile(
        &self,
        before: Guard,
        after: Guard,
        prepared: Vec<Identity>,
        require_prepared: bool,
    ) -> Result<()> {
        let observed = before.inspect(&self.snapshot())?.profile_revision;
        let change = Change {
            before,
            after,
            observed,
            prepared,
            require_prepared,
        };
        let expected = change.clone();
        self.send_and_wait(
            move |graph, proxies| change.apply(graph, proxies),
            "PipeWire disconnected during profile selection",
            "Audio profile change was not confirmed",
            move |graph| match device(graph, &expected.after.identity) {
                Ok(dev)
                    if dev.profile_revision != observed
                        && expected.after.inspect(graph).is_ok() =>
                {
                    Ok(true)
                }
                Ok(dev)
                    if dev.profile_revision != observed
                        && expected.before.inspect(graph).is_err() =>
                {
                    unknown("Another client changed the audio profile")
                }
                Ok(_) => Ok(false),
                Err(e) if e.code == "busy" => Ok(false),
                Err(_) => unknown("Audio device changed during profile selection"),
            },
        )
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use spa::pod::{Object, Property, Value};
    use std::{collections::BTreeMap, sync::Arc};

    pub(crate) fn graph() -> (Graph, Identity) {
        let identity = Identity {
            generation: "test".into(),
            id: 7,
            serial: "70".into(),
        };
        let mut catalog = catalog::Catalog::default();
        for (index, name) in [(0, "off"), (1, "HiFi"), (2, "headset")] {
            catalog.read(
                spa::sys::SPA_PARAM_EnumProfile,
                index as u32,
                &Object {
                    type_: spa::sys::SPA_TYPE_OBJECT_ParamProfile,
                    id: spa::sys::SPA_PARAM_EnumProfile,
                    properties: vec![
                        Property::new(spa::sys::SPA_PARAM_PROFILE_index, Value::Int(index)),
                        Property::new(spa::sys::SPA_PARAM_PROFILE_name, Value::String(name.into())),
                    ],
                },
            );
        }
        catalog.read(
            spa::sys::SPA_PARAM_Profile,
            0,
            &Object {
                type_: spa::sys::SPA_TYPE_OBJECT_ParamProfile,
                id: spa::sys::SPA_PARAM_Profile,
                properties: vec![Property::new(
                    spa::sys::SPA_PARAM_PROFILE_index,
                    Value::Int(1),
                )],
            },
        );
        (
            Graph {
                generation: "test".into(),
                connected: true,
                ready: true,
                devices: BTreeMap::from([(
                    7,
                    Device {
                        id: 7,
                        catalog_ready: true,
                        profile_writable: true,
                        catalog: Arc::new(catalog),
                        properties: BTreeMap::from([
                            ("device.name".into(), "test-card".into()),
                            ("object.serial".into(), "70".into()),
                            ("device.api".into(), "bluez5".into()),
                            ("api.bluez5.address".into(), "AA:BB:CC:DD:EE:FF".into()),
                        ]),
                        ..Device::default()
                    },
                )]),
                ..Graph::default()
            },
            identity,
        )
    }
    #[test]
    fn profile_selection_requires_live_unambiguous_writable_identity() {
        let (mut graph, identity) = graph();
        let selection = Selection::new(&graph, identity.clone(), "headset").unwrap();
        assert_eq!(selection.address.as_deref(), Some("aabbccddeeff"));
        assert_eq!(selection.before.profile.name, "HiFi");
        assert_eq!(selection.after.profile.index, 2);
        for profile in ["", "bad\nprofile", "unknown"] {
            assert!(Selection::new(&graph, identity.clone(), profile).is_err());
        }
        let mut stale = identity.clone();
        stale.serial = "71".into();
        assert!(Selection::new(&graph, stale, "headset").is_err());
        graph.generation = "reconnected".into();
        assert!(Selection::new(&graph, identity.clone(), "headset").is_err());
        graph.generation = identity.generation.clone();
        graph.devices.get_mut(&7).unwrap().profile_writable = false;
        assert!(Selection::new(&graph, identity.clone(), "headset").is_err());
        graph.devices.get_mut(&7).unwrap().profile_writable = true;
        let mut duplicate = graph.devices[&7].clone();
        duplicate.id = 8;
        graph.devices.insert(8, duplicate);
        assert!(Selection::new(&graph, identity, "headset").is_err());
    }
    #[test]
    fn profile_guard_rejects_external_changes_and_incomplete_catalogs() {
        let (mut graph, identity) = graph();
        let selection = Selection::new(&graph, identity, "headset").unwrap();
        assert!(selection.before.inspect(&graph).is_ok());
        assert!(selection.after.inspect(&graph).is_err());
        graph.devices.get_mut(&7).unwrap().catalog_ready = false;
        assert_eq!(selection.before.inspect(&graph).unwrap_err().code, "busy");
        graph.devices.get_mut(&7).unwrap().catalog_ready = true;
        Arc::make_mut(&mut graph.devices.get_mut(&7).unwrap().catalog)
            .clear(spa::sys::SPA_PARAM_Profile);
        assert!(selection.before.inspect(&graph).is_err());
    }
    #[test]
    fn profile_request_saves_only_the_profile_index() {
        let bytes = profile_pod(2).unwrap();
        let (_, Value::Object(object)) =
            spa::pod::deserialize::PodDeserializer::deserialize_any_from(&bytes).unwrap()
        else {
            panic!()
        };
        assert_eq!(object.type_, spa::sys::SPA_TYPE_OBJECT_ParamProfile);
        assert_eq!(object.id, spa::sys::SPA_PARAM_Profile);
        assert_eq!(object.properties.len(), 2);
        assert!(
            object
                .properties
                .iter()
                .any(|p| p.key == spa::sys::SPA_PARAM_PROFILE_index && p.value == Value::Int(2))
        );
        assert!(
            object
                .properties
                .iter()
                .any(|p| p.key == spa::sys::SPA_PARAM_PROFILE_save && p.value == Value::Bool(true))
        );
    }
    #[test]
    fn forward_profile_switch_requires_prepared_endpoints_while_rollback_allows_fallback() {
        let (mut graph, identity) = graph();
        let selection = Selection::new(&graph, identity, "headset").unwrap();
        graph.nodes.insert(
            99,
            super::super::Node {
                id: 99,
                serial: "99".into(),
                name: "headset_sink".into(),
                audio: super::super::Audio {
                    volumes: vec![2.0],
                    muted: Some(false),
                    ..super::super::Audio::default()
                },
                properties: BTreeMap::from([
                    ("device.id".into(), "7".into()),
                    ("media.class".into(), "Audio/Sink".into()),
                ]),
                ..super::super::Node::default()
            },
        );
        let forward = Change {
            before: selection.before.clone(),
            after: selection.after.clone(),
            observed: 0,
            prepared: Vec::new(),
            require_prepared: true,
        };
        assert_eq!(forward.validate(&graph).unwrap_err().code, "conflict");

        let rollback = Change {
            before: selection.before.clone(),
            after: selection.after.clone(),
            observed: 0,
            prepared: Vec::new(),
            require_prepared: false,
        };
        assert_eq!(rollback.validate(&graph).unwrap(), 7);

        let stale_rollback = Change {
            observed: 1,
            ..rollback
        };
        assert_eq!(
            stale_rollback.validate(&graph).unwrap_err().code,
            "conflict"
        );
    }
    #[test]
    fn bluetooth_profile_selection_enforces_strict_mac_and_bluez_card_prefix() {
        let (mut graph, identity) = graph();
        let dev = graph.devices.get_mut(&7).unwrap();
        dev.properties.remove("api.bluez5.address");
        dev.properties.insert(
            "device.string".into(),
            "bluez_card.AA_BB_CC_DD_EE_FF".into(),
        );
        let sel = Selection::new(&graph, identity.clone(), "headset").unwrap();
        assert_eq!(sel.address.as_deref(), Some("aabbccddeeff"));

        let dev = graph.devices.get_mut(&7).unwrap();
        dev.properties
            .insert("device.string".into(), "hw:00:11:22:33:44:55".into());
        assert_eq!(
            Selection::new(&graph, identity, "headset")
                .err()
                .unwrap()
                .code,
            "unavailable"
        );
    }
}
