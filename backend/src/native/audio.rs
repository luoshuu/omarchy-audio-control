//! Hardware endpoints use device Route properties; virtual nodes use node Props.
use super::{Audio, AudioPatch, Graph, Node, Proxies};
use crate::protocol::{OptExt, ResExt, Result};
use pipewire::spa::{
    self,
    pod::{Object, Property, Value, ValueArray},
};
use std::io::Cursor;

#[derive(Clone, Debug)]
pub(super) struct Route {
    pub index: i32,
    pub device: i32,
    pub audio: Audio,
}

pub(super) fn decode_pod(pod: &spa::pod::Pod) -> Option<Object> {
    if pod.as_bytes().len() > 65536 {
        return None;
    }
    match spa::pod::deserialize::PodDeserializer::deserialize_any_from(pod.as_bytes())
        .ok()?
        .1
    {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

pub(super) fn encode_pod(
    type_: u32,
    id: u32,
    properties: Vec<Property>,
    code: &str,
    msg: &str,
) -> Result<Vec<u8>> {
    let value = Value::Object(Object {
        type_,
        id,
        properties,
    });
    spa::pod::serialize::PodSerializer::serialize(Cursor::new(Vec::new()), &value)
        .map(|(out, _)| out.into_inner())
        .map_fail(code, msg)
}

pub(super) fn set_device_pod(
    proxies: &Proxies,
    device_id: u32,
    stale_code: &str,
    param: spa::param::ParamType,
    data: &[u8],
    what: &str,
) -> Result<()> {
    let proxy = proxies
        .devices
        .get(&device_id)
        .or_fail(stale_code, "Audio device disappeared")?;
    let pod =
        spa::pod::Pod::from_bytes(data).or_fail("encoding_error", &format!("Invalid {what}"))?;
    proxy.device.set_param(param, 0, pod);
    Ok(())
}

pub(super) fn set_device_param(
    proxies: &Proxies,
    device_id: u32,
    stale_code: &str,
    param: spa::param::ParamType,
    type_: u32,
    properties: Vec<Property>,
    what: &str,
) -> Result<()> {
    let data = encode_pod(
        type_,
        param.as_raw(),
        properties,
        "encoding_error",
        &format!("Could not encode {what}"),
    )?;
    set_device_pod(proxies, device_id, stale_code, param, &data, what)
}

pub(super) fn route_for<'a>(graph: &'a Graph, node: &Node) -> Option<(u32, &'a Route)> {
    let (device_id, profile_device) = (
        node.prop_u32("device.id")?,
        node.prop_i32("card.profile.device")?,
    );
    graph
        .devices
        .get(&device_id)?
        .routes
        .values()
        .find(|r| r.device == profile_device)
        .map(|r| (device_id, r))
}

pub(super) fn read_route(object: Object) -> Option<Route> {
    if object.type_ != spa::sys::SPA_TYPE_OBJECT_ParamRoute
        || object.id != spa::sys::SPA_PARAM_Route
    {
        return None;
    }
    let (mut index, mut device, mut audio) = (None, None, None);
    for p in object.properties {
        match (p.key, p.value) {
            (spa::sys::SPA_PARAM_ROUTE_index, Value::Int(v)) if v >= 0 => index = Some(v),
            (spa::sys::SPA_PARAM_ROUTE_device, Value::Int(v)) if v >= 0 => device = Some(v),
            (spa::sys::SPA_PARAM_ROUTE_props, Value::Object(props)) => {
                let mut v = Audio::default();
                read_properties(&mut v, props);
                if !v.volumes.is_empty() || v.muted.is_some() {
                    audio = Some(v);
                }
            }
            _ => (),
        }
    }
    Some(Route {
        index: index?,
        device: device?,
        audio: audio?,
    })
}

pub(super) fn read_audio(audio: &mut Audio, pod: &spa::pod::Pod) {
    if let Some(object) = decode_pod(pod) {
        read_properties(audio, object);
    }
}

fn read_properties(audio: &mut Audio, object: Object) {
    for p in object.properties {
        match (p.key, p.value) {
            (spa::sys::SPA_PROP_mute, Value::Bool(m)) => audio.muted = Some(m),
            (spa::sys::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(vols)))
                if vols.len() <= 64 && vols.iter().all(|v| v.is_finite() && *v >= 0.0) =>
            {
                audio.volumes = vols.into_iter().map(|v| f64::from(v).cbrt()).collect();
            }
            (spa::sys::SPA_PROP_channelMap, Value::ValueArray(ValueArray::Id(ch)))
                if ch.len() <= 64 =>
            {
                audio.channels = ch.into_iter().map(|id| id.0).collect();
            }
            _ => (),
        }
    }
}

pub(super) fn route_properties(index: i32, device: i32, props: Option<Value>) -> Vec<Property> {
    let mut fields = vec![
        Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(index)),
        Property::new(spa::sys::SPA_PARAM_ROUTE_device, Value::Int(device)),
    ];
    if let Some(props) = props {
        fields.push(Property::new(spa::sys::SPA_PARAM_ROUTE_props, props));
    }
    fields.push(Property::new(
        spa::sys::SPA_PARAM_ROUTE_save,
        Value::Bool(true),
    ));
    fields
}

pub(super) fn patch_pod(patch: &AudioPatch, route: Option<&Route>) -> Result<Vec<u8>> {
    let mut props = Vec::new();
    if let Some(m) = patch.muted {
        props.push(Property::new(spa::sys::SPA_PROP_mute, Value::Bool(m)));
    }
    if let Some(vols) = &patch.volumes {
        props.push(Property::new(
            spa::sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(
                vols.iter().map(|v| v.powi(3) as f32).collect(),
            )),
        ));
    }
    let (ty, id, props) = if let Some(r) = route {
        let nested = Value::Object(Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Props,
            id: spa::param::ParamType::Props.as_raw(),
            properties: props,
        });
        (
            spa::sys::SPA_TYPE_OBJECT_ParamRoute,
            spa::param::ParamType::Route.as_raw(),
            route_properties(r.index, r.device, Some(nested)),
        )
    } else {
        (
            spa::sys::SPA_TYPE_OBJECT_Props,
            spa::param::ParamType::Props.as_raw(),
            props,
        )
    };
    encode_pod(
        ty,
        id,
        props,
        "invalid_params",
        "Could not encode audio properties",
    )
}
