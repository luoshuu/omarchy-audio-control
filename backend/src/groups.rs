//! Output-group transactions. Combine sinks belong to the server, not this process.
use crate::protocol::{Failure, ResExt, Result, fail, only, unknown};
use crate::{
    native,
    pulse::Session,
    storage::{self, Kind, Storage},
};
use libpulse_binding::context::introspect::SinkInfo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    io::Read,
    time::{Duration, Instant},
};

const OWNER: &str = "ssupt.audio-control";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub sink: String,
    pub members: Vec<String>,
}
crate::params!(
    pub Edit { pub generation: String, #[serde(default)] pub id: String, pub name: String, pub members: Vec<String> },
    pub Delete { pub generation: String, pub id: String },
);
pub enum Change {
    Create(Edit),
    Update(Edit),
    Delete(Delete),
    Reconcile,
}

fn conflict() -> Failure {
    Failure::new(
        "group_unavailable",
        "That output group is unavailable or still in use",
    )
}
fn invalid() -> Failure {
    Failure::new(
        "invalid_params",
        "Choose a name and two to eight physical outputs",
    )
}

impl Group {
    fn new(id: String, name: String, mut members: Vec<String>) -> Result<Self> {
        if !storage::group_id(&id)
            || !(2..=8).contains(&members.len())
            || members.iter().any(|m| !storage::group_member(m))
        {
            return Err(invalid());
        }
        members.sort();
        members.dedup();
        let name = storage::clean_label(&name, 48);
        if name.is_empty() || members.len() < 2 {
            return Err(invalid());
        }
        Ok(Self {
            sink: format!("omarchy_audio_group_{id}"),
            id,
            name,
            members,
        })
    }
    fn arguments(&self) -> String {
        format!(
            "sink_name={} sinks={} sink_properties=\"device.description=Omarchy_Output_Group application.id={} node.virtual=true omarchy.audio.group.id={}\" latency_compensate=true",
            self.sink,
            self.members.join(","),
            OWNER,
            self.id
        )
    }
}

pub fn apply(native: &native::Handle, storage: &Storage, change: Change) -> Result<Value> {
    let graph = native.snapshot();
    let generation = match &change {
        Change::Create(p) | Change::Update(p) => &p.generation,
        Change::Delete(p) => &p.generation,
        Change::Reconcile => &graph.generation,
    };
    if !graph.ready || graph.generation != *generation {
        return fail(
            "stale_target",
            "Audio devices changed; refresh and try again",
        );
    }
    let before = storage.read(Kind::Rules)?;
    let mut groups: Vec<Group> =
        serde_json::from_value(before["outputGroups"].clone()).map_err(|_| invalid())?;
    let mut server = Server {
        pulse: Session::connect()?,
        native,
        generation: generation.clone(),
    };
    if matches!(change, Change::Reconcile) {
        return server.reconcile(&groups);
    }
    let find = |id: &str| {
        groups
            .iter()
            .find(|g| g.id == id)
            .cloned()
            .ok_or_else(conflict)
    };
    let (old, new) = match change {
        Change::Create(p) => {
            if !p.id.is_empty() || groups.len() >= 16 {
                return Err(invalid());
            }
            let mut bytes = [0; 8];
            std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            let mut id = String::with_capacity(16);
            for b in bytes {
                let _ = write!(id, "{b:02x}");
            }
            let new = Group::new(id, p.name, p.members)?;
            if groups.iter().any(|g| g.id == new.id) || server.owned(&new)?.is_some() {
                return Err(conflict());
            }
            (None, Some(new))
        }
        Change::Update(p) => (
            Some(find(&p.id)?),
            Some(Group::new(p.id, p.name, p.members)?),
        ),
        Change::Delete(p) => {
            if !storage::group_id(&p.id) {
                return Err(invalid());
            }
            let old = find(&p.id)?;
            if before["appRules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["target"] == old.sink)
            {
                return Err(conflict());
            }
            (Some(old), None)
        }
        Change::Reconcile => unreachable!(),
    };
    if let Some(new) = &new {
        if groups.iter().any(|g| {
            g.id != new.id && (g.name.eq_ignore_ascii_case(&new.name) || g.members == new.members)
        }) {
            return Err(invalid());
        }
        server.require_members(new)?;
    }
    let id = old.as_ref().or(new.as_ref()).unwrap().id.clone();
    let previous = old.as_ref().map(|g| server.owned(g)).transpose()?.flatten();
    let mismatch = previous
        .as_ref()
        .zip(new.as_ref())
        .map(|(o, n)| server.destinations_match(o, n).map(|ok| !ok))
        .transpose()?
        .unwrap_or(false);
    let replacing = old
        .as_ref()
        .is_some_and(|o| new.as_ref().is_none_or(|n| n.members != o.members))
        || mismatch;
    if replacing {
        if let Some(old) = &old {
            server.remove(old, false)?;
        }
    }
    let mut created = false;
    let result: Result<Value> = (|| {
        if let Some(new) = &new {
            created = server.ensure(new)?;
            server.unmute_outputs(new)?;
        }
        groups.retain(|g| g.id != id);
        if let Some(new) = &new {
            groups.push(new.clone());
        }
        server.guard()?;
        storage.update(Kind::Rules, |rules| {
            if *rules != before {
                return fail("conflict", "Saved audio rules changed during the operation");
            }
            rules["outputGroups"] = json!(groups);
            if new.is_none() {
                let sink = &old.as_ref().unwrap().sink;
                storage::retain_device_refs(rules, |name| name != sink);
            }
            Ok(())
        })?;
        Ok(json!({"outcome": "applied", "id": id}))
    })();
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            // Never guess after an unconfirmed module request or server restart.
            let restore_err = "The output group changed and could not be fully restored";
            if error.outcome == "unknown" || server.guard().is_err() {
                return unknown(restore_err);
            }
            let rollback = (|| -> Result<()> {
                if created {
                    server.remove(new.as_ref().unwrap(), false)?;
                }
                if replacing {
                    if let Some(prev) = previous.as_ref() {
                        let mut restored = old.as_ref().unwrap().clone();
                        if let Some(actual) = module_members(&prev.argument) {
                            restored.members = actual;
                        }
                        server.ensure(&restored)?;
                        server.unmute_outputs(&restored)?;
                    }
                }
                Ok(())
            })();
            if rollback.is_err() {
                unknown(restore_err)
            } else {
                Err(error)
            }
        }
    }
}

struct Owned {
    sink: SinkInfo<'static>,
    module: u32,
    argument: String,
}
struct Server<'a> {
    pulse: Session,
    native: &'a native::Handle,
    generation: String,
}
impl Server<'_> {
    fn guard(&self) -> Result<()> {
        let g = self.native.snapshot();
        if g.ready && g.generation == self.generation {
            Ok(())
        } else {
            unknown("The audio server changed during the output group operation")
        }
    }
    fn members_present(&mut self, group: &Group) -> Result<bool> {
        self.guard()?;
        let sinks = self.pulse.sinks()?;
        Ok(group.members.iter().all(|name| {
            only(sinks.iter().filter(|s| s.name.as_deref() == Some(name))).is_some_and(physical)
        }))
    }
    fn require_members(&mut self, group: &Group) -> Result<()> {
        if self.members_present(group)? {
            Ok(())
        } else {
            Err(conflict())
        }
    }
    fn owned(&mut self, group: &Group) -> Result<Option<Owned>> {
        self.guard()?;
        let (sinks, modules) = (self.pulse.sinks()?, self.pulse.modules()?);
        let mut named = sinks
            .into_iter()
            .filter(|s| s.name.as_deref() == Some(&group.sink));
        let sink = named.next();
        if named.next().is_some() {
            return Err(conflict());
        }
        let owned: Vec<_> = modules
            .iter()
            .filter(|m| {
                m.name.as_deref() == Some("module-combine-sink")
                    && module_owned(m.argument.as_deref().unwrap_or(""), group)
            })
            .collect();
        match sink {
            None if owned.is_empty() => Ok(None),
            Some(sink)
                if owned.len() == 1
                    && sink.owner_module == Some(owned[0].index)
                    && sink
                        .proplist
                        .get_str("pulse.module.id")
                        .and_then(|v| v.parse().ok())
                        == sink.owner_module
                    && sink_owned(&sink, group) =>
            {
                Ok(Some(Owned {
                    sink,
                    module: owned[0].index,
                    argument: owned[0].argument.as_deref().unwrap_or("").to_owned(),
                }))
            }
            _ => Err(conflict()),
        }
    }
    fn destinations_match(&mut self, owned: &Owned, group: &Group) -> Result<bool> {
        if module_members(&owned.argument).as_deref() != Some(group.members.as_slice()) {
            return Ok(false);
        }
        self.guard()?;
        let sinks = self.pulse.sinks()?;
        let names: BTreeMap<u32, &str> = sinks
            .iter()
            .filter_map(|s| Some((s.index, s.name.as_deref()?)))
            .collect();
        let inputs: Vec<_> = self
            .pulse
            .sink_inputs()?
            .into_iter()
            .filter(|i| i.owner_module == Some(owned.module))
            .collect();
        if inputs.len() != group.members.len() {
            return Ok(false);
        }
        let actual: BTreeSet<&str> = inputs
            .iter()
            .filter_map(|i| names.get(&i.sink).copied())
            .collect();
        let expected: BTreeSet<&str> = group.members.iter().map(String::as_str).collect();
        Ok(actual == expected)
    }
    fn ensure(&mut self, group: &Group) -> Result<bool> {
        self.require_members(group)?;
        if let Some(owned) = self.owned(group)? {
            return if self.destinations_match(&owned, group)? {
                Ok(false)
            } else {
                Err(conflict())
            };
        }
        self.guard()?;
        let module = self.pulse.load(&group.arguments())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(owned)) = self.owned(group) {
                if owned.module == module && self.destinations_match(&owned, group).unwrap_or(false)
                {
                    return Ok(true);
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        self.guard()?;
        let modules = self
            .pulse
            .modules()
            .map_unknown("Could not verify ownership of the new output group")?;
        if let Some(m) = modules.iter().find(|m| m.index == module) {
            if !module_owned(m.argument.as_deref().unwrap_or(""), group) {
                return unknown("Could not verify ownership of the new output group");
            }
            self.pulse.unload(module)?;
            self.absent(group, module)
                .map_unknown("Could not verify cleanup of the new output group")?;
        }
        fail("group_failed", "Could not create the output group")
    }
    fn unmute_outputs(&mut self, group: &Group) -> Result<()> {
        let module = self.owned(group)?.map(|o| o.module).ok_or_else(conflict)?;
        for input in self.pulse.sink_inputs()? {
            if input.owner_module != Some(module) || !input.mute {
                continue;
            }
            let target = input.proplist.get_str("target.object");
            if group.members.iter().any(|m| target.as_deref() == Some(m)) {
                self.guard()?;
                self.pulse.unmute_sink_input(input.index)?;
            }
        }
        Ok(())
    }
    fn remove(&mut self, group: &Group, degraded: bool) -> Result<()> {
        let Some(owned) = self.owned(group)? else {
            return Ok(());
        };
        // Recheck identity immediately before unloading, including the sink serial.
        let current = self.owned(group)?.ok_or_else(conflict)?;
        if current.sink.index != owned.sink.index
            || current.module != owned.module
            || current.sink.proplist.get_str("object.serial")
                != owned.sink.proplist.get_str("object.serial")
        {
            return Err(conflict());
        }
        let blocked = if degraded {
            self.members_present(group)?
        } else {
            self.pulse.in_use(&current.sink)?
        };
        if blocked {
            return Err(conflict());
        }
        self.guard()?;
        self.pulse.unload(owned.module)?;
        self.absent(group, owned.module)
            .map_unknown("Could not verify output group removal")
    }
    fn absent(&mut self, group: &Group, module: u32) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            self.guard()?;
            if !self
                .pulse
                .sinks()?
                .iter()
                .any(|s| s.name.as_deref() == Some(&group.sink))
                && !self.pulse.modules()?.iter().any(|m| m.index == module)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return unknown("Could not verify output group removal");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    fn restore_group(&mut self, group: &Group, pending: &mut Vec<String>) -> Result<()> {
        if let Some(owned) = self.owned(group)? {
            if self.destinations_match(&owned, group)? {
                return self.unmute_outputs(group);
            }
            if self.pulse.in_use(&owned.sink)? {
                pending.push(group.id.clone());
                return Ok(());
            }
            self.remove(group, false)?;
        }
        self.ensure(group)?;
        self.unmute_outputs(group)
    }
    fn reconcile(&mut self, groups: &[Group]) -> Result<Value> {
        let (mut failed, mut pending) = (false, Vec::new());
        for group in groups {
            let res: Result<()> = if !self.members_present(group)? {
                self.remove(group, true)
            } else {
                self.restore_group(group, &mut pending)
            };
            if let Err(e) = res {
                if e.outcome == "unknown" {
                    return Err(e);
                }
                failed = true;
            }
        }
        let ids: BTreeSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        for sink in self.pulse.sinks()? {
            let Some(name) = sink.name.as_deref() else {
                continue;
            };
            let Some(id) = name
                .strip_prefix("omarchy_audio_group_")
                .filter(|id| storage::group_id(id) && !ids.contains(id))
            else {
                continue;
            };
            let group = Group {
                id: id.into(),
                sink: name.into(),
                name: String::new(),
                members: Vec::new(),
            };
            if sink_owned(&sink, &group) && self.owned(&group).is_ok_and(|s| s.is_some()) {
                if let Err(e) = self.remove(&group, false) {
                    if e.outcome == "unknown" {
                        return Err(e);
                    }
                }
            }
        }
        let outcome = if failed {
            "partial"
        } else if !pending.is_empty() {
            "pending"
        } else {
            "applied"
        };
        Ok(json!({"outcome": outcome, "pendingGroups": pending, "failed": failed}))
    }
}

fn module_members(arguments: &str) -> Option<Vec<String>> {
    let value = only(arguments.split_ascii_whitespace().filter_map(|w| {
        w.trim_matches(['\'', '"'])
            .strip_prefix("sinks=")
            .map(|v| v.trim_matches(['\'', '"']))
    }))
    .filter(|v| !v.is_empty())?;
    let raw: Vec<&str> = value.split(',').collect();
    if !(2..=8).contains(&raw.len()) || raw.iter().any(|m| !storage::group_member(m)) {
        return None;
    }
    let mut members: Vec<String> = raw.iter().map(|&s| s.to_owned()).collect();
    members.sort();
    members.dedup();
    (members.len() == raw.len()).then_some(members)
}

fn module_owned(arguments: &str, group: &Group) -> bool {
    [
        format!("sink_name={}", group.sink),
        format!("application.id={OWNER}"),
        format!("omarchy.audio.group.id={}", group.id),
    ]
    .iter()
    .all(|exp| {
        arguments
            .split_ascii_whitespace()
            .any(|w| w.trim_matches(['\'', '"']) == exp)
    })
}
pub(crate) fn owned_group_props(
    id: &str,
    owner: Option<&str>,
    group_prop: Option<&str>,
    virt: Option<&str>,
    desc: Option<&str>,
) -> bool {
    let (owner, gp) = (owner.unwrap_or(""), group_prop.unwrap_or(""));
    let is_virt = matches!(virt, Some("true" | "1"));
    let fallback = owner.is_empty() && gp.is_empty() && desc == Some("Omarchy_Output_Group");
    is_virt && ((owner == OWNER && gp == id) || fallback)
}
pub(crate) fn physical_props(
    app_id: Option<&str>,
    virt: Option<&str>,
    dev_class: Option<&str>,
    factory: Option<&str>,
) -> bool {
    app_id != Some(OWNER)
        && !matches!(virt, Some("true" | "1"))
        && !matches!(dev_class, Some("filter" | "monitor"))
        && !matches!(factory, Some("support.null-audio-sink" | "filter-chain"))
}
fn sink_owned(sink: &SinkInfo<'_>, group: &Group) -> bool {
    owned_group_props(
        &group.id,
        sink.proplist.get_str("application.id").as_deref(),
        sink.proplist.get_str("omarchy.audio.group.id").as_deref(),
        sink.proplist.get_str("node.virtual").as_deref(),
        sink.description.as_deref(),
    )
}
fn physical(sink: &SinkInfo<'_>) -> bool {
    physical_props(
        sink.proplist.get_str("application.id").as_deref(),
        sink.proplist.get_str("node.virtual").as_deref(),
        sink.proplist.get_str("device.class").as_deref(),
        sink.proplist.get_str("factory.name").as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_members_and_module_ownership() {
        let id = "0123456789abcdef".to_string();
        assert!(Group::new(id.clone(), "Desk".into(), vec!["a".into(), "a".into()]).is_err());
        assert!(
            Group::new(
                id.clone(),
                "Desk".into(),
                vec!["a".into(), "bad name".into()]
            )
            .is_err()
        );
        let group = Group::new(id, " Desk\n ".into(), vec!["b".into(), "a".into()]).unwrap();
        assert_eq!(group.name, "Desk");
        assert_eq!(group.members, ["a", "b"]);
        assert!(module_owned(&group.arguments(), &group));
        assert!(!module_owned(
            &group
                .arguments()
                .replace(OWNER, "ssupt.audio-control.foreign"),
            &group
        ));
        assert!(!module_owned(
            &group.arguments().replace("sink_name=", "other_sink_name="),
            &group
        ));
        assert_eq!(
            module_members(&group.arguments()).as_deref(),
            Some(["a".to_string(), "b".to_string()].as_slice())
        );
        assert_eq!(
            module_members(&group.arguments().replace("sinks=a,b", "sinks=a,c")).as_deref(),
            Some(["a".to_string(), "c".to_string()].as_slice())
        );
        assert_eq!(
            module_members(&group.arguments().replace("sinks=a,b", "sinks=\"a,c\"")).as_deref(),
            Some(["a".to_string(), "c".to_string()].as_slice())
        );
        assert!(module_members(&group.arguments().replace("sinks=a,b", "sinks=a,a")).is_none());
        assert!(module_members(&group.arguments().replace("sinks=a,b", "sinks=a")).is_none());
        assert!(owned_group_props(
            &group.id,
            None,
            None,
            Some("true"),
            Some("Omarchy_Output_Group")
        ));
        assert!(!owned_group_props(
            &group.id,
            None,
            None,
            None,
            Some("Omarchy_Output_Group")
        ));
        assert!(!owned_group_props(
            &group.id,
            Some("untrusted.application"),
            None,
            Some("true"),
            Some("Omarchy_Output_Group")
        ));
    }
}
