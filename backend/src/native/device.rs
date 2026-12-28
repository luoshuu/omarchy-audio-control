//! Enumerate related device parameters as one batch and publish at a core barrier.
use super::{Device, Graph, Proxies, audio, catalog, copy_props};
use pipewire::{self as pw, spa};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

const PARAMS: [u32; 4] = [
    spa::sys::SPA_PARAM_EnumProfile,
    spa::sys::SPA_PARAM_Profile,
    spa::sys::SPA_PARAM_EnumRoute,
    spa::sys::SPA_PARAM_Route,
];

pub(super) struct OwnedDevice {
    _listener: pw::device::DeviceListener,
    pub device: pw::device::Device,
    flags: BTreeMap<u32, u32>,
    dirty: BTreeSet<u32>,
    inflight: BTreeSet<u32>,
    routes: BTreeMap<u32, audio::Route>,
    catalog: catalog::Catalog,
}
impl OwnedDevice {
    pub fn new(device: pw::device::Device, listener: pw::device::DeviceListener) -> Self {
        Self {
            _listener: listener,
            device,
            flags: BTreeMap::new(),
            dirty: BTreeSet::new(),
            inflight: BTreeSet::new(),
            routes: BTreeMap::new(),
            catalog: catalog::Catalog::default(),
        }
    }
    fn readable(&self, id: u32) -> bool {
        self.flags
            .get(&id)
            .is_some_and(|f| f & spa::sys::SPA_PARAM_INFO_READ != 0)
    }
    fn mark_dirty(&mut self, snapshot: &mut Device, id: u32) {
        if PARAMS.contains(&id) {
            self.dirty.insert(id);
            if id != spa::sys::SPA_PARAM_Route {
                snapshot.catalog_ready = false;
            }
        }
    }
    pub fn info(&mut self, snapshot: &mut Device, info: &pw::device::DeviceInfoRef) -> bool {
        let was_ready = snapshot.catalog_ready;
        let mut props_changed = false;
        let mask = pw::device::DeviceChangeMask::from_bits_truncate(info.as_raw().change_mask);
        if (mask.contains(pw::device::DeviceChangeMask::PROPS) && info.props().is_some())
            || snapshot.properties.is_empty()
        {
            let next = copy_props(info.props());
            if next != snapshot.properties {
                snapshot.properties = next;
                props_changed = true;
            }
        }
        if mask.contains(pw::device::DeviceChangeMask::PARAMS) {
            let writable = |pt| {
                info.params()
                    .iter()
                    .any(|p| p.id() == pt && p.flags().bits() & spa::sys::SPA_PARAM_INFO_WRITE != 0)
            };
            snapshot.profile_writable = writable(spa::param::ParamType::Profile);
            snapshot.route_writable = writable(spa::param::ParamType::Route);
            let old = std::mem::take(&mut self.flags);
            let mut changed = false;
            for p in info.params().iter().take(64) {
                let (id, flags) = (p.id().as_raw(), p.flags().bits());
                if self
                    .flags
                    .insert(id, flags)
                    .or_else(|| old.get(&id).copied())
                    != Some(flags)
                {
                    changed = true;
                    self.mark_dirty(snapshot, id);
                }
            }
            for id in old.into_keys() {
                if !self.flags.contains_key(&id) {
                    changed = true;
                    self.mark_dirty(snapshot, id);
                }
            }
            // Rapid updates can toggle SPA_PARAM_INFO_SERIAL twice before info() runs.
            if !changed {
                for id in PARAMS {
                    if self.readable(id) {
                        self.mark_dirty(snapshot, id);
                    }
                }
            }
        }
        if self.dirty.is_empty() && self.inflight.is_empty() {
            snapshot.catalog_ready = true;
        }
        props_changed || snapshot.catalog_ready != was_ready
    }
    pub fn param(&mut self, param: u32, index: u32, pod: Option<&spa::pod::Pod>) {
        if !self.inflight.contains(&param) {
            return;
        }
        if let Some(object) = pod.and_then(audio::decode_pod) {
            self.catalog.read(param, index, &object);
            if param == spa::sys::SPA_PARAM_Route {
                catalog::insert(&mut self.routes, index, 256, || audio::read_route(object));
            }
        }
    }
    pub fn commit(&mut self, snapshot: &mut Device) -> bool {
        let was_ready = snapshot.catalog_ready;
        snapshot.param_request = None;
        if !self.dirty.is_empty() {
            // A profile/port change may invalidate every part of this batch.
            self.dirty.append(&mut self.inflight);
            return false;
        }
        let mut changed = false;
        for param in std::mem::take(&mut self.inflight) {
            changed |= self.catalog.update(param, Some(&mut snapshot.catalog));
            if param == spa::sys::SPA_PARAM_Profile {
                snapshot.profile_revision = snapshot.profile_revision.wrapping_add(1);
            }
            if param == spa::sys::SPA_PARAM_Route {
                snapshot.routes = std::mem::take(&mut self.routes);
                snapshot.route_revision = snapshot.route_revision.wrapping_add(1);
            }
        }
        if changed {
            snapshot.revision += 1;
        }
        snapshot.catalog_ready = true;
        changed || !was_ready
    }
}

pub(super) fn refresh(
    id: u32,
    proxies: &Rc<RefCell<Proxies>>,
    graph: &Rc<RefCell<Graph>>,
    core: &pw::core::CoreRc,
    syncs: &Rc<RefCell<BTreeMap<i32, u32>>>,
) -> bool {
    let mut proxies = proxies.borrow_mut();
    let mut graph = graph.borrow_mut();
    let (Some(device), Some(snapshot)) = (proxies.devices.get_mut(&id), graph.devices.get_mut(&id))
    else {
        return true;
    };
    if device.dirty.is_empty() || snapshot.param_request.is_some() {
        return true;
    }
    device.inflight = std::mem::take(&mut device.dirty);
    for &param in &device.inflight {
        device.catalog.clear(param);
        if param == spa::sys::SPA_PARAM_Route {
            device.routes.clear();
        }
        if device.readable(param) {
            device
                .device
                .enum_params(0, Some(spa::param::ParamType::from_raw(param)), 0, 256);
        }
    }
    match core.sync(0) {
        Ok(done) => {
            snapshot.param_request = Some(done.raw());
            syncs.borrow_mut().insert(done.raw(), id);
            true
        }
        Err(_) => {
            device.dirty.append(&mut device.inflight);
            false
        }
    }
}
