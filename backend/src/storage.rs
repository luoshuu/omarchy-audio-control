use crate::files::{self, FileLock};
use crate::protocol::{Failure, OptExt, Request, Result, fail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Settings,
    Preferences,
    Rules,
    Scenes,
}
const SETTINGS: [(&str, bool); 4] = [
    ("outputOverdrive", false),
    ("captureNotifications", true),
    ("compactDevices", false),
    ("wheelAdjustsSliders", false),
];
impl Kind {
    pub const ALL: [Self; 4] = [Self::Settings, Self::Preferences, Self::Rules, Self::Scenes];
    pub fn key(self) -> &'static str {
        ["settings", "preferences", "rules", "scenes"][self as usize]
    }
    pub fn filename(self) -> &'static str {
        [
            "audio-control.json",
            "audio-preferences.json",
            "audio-rules.json",
            "audio-scenes.json",
        ][self as usize]
    }
    fn override_var(self) -> &'static str {
        [
            "OMARCHY_AUDIO_CONTROL_FILE",
            "OMARCHY_AUDIO_PREFERENCES_FILE",
            "OMARCHY_AUDIO_RULES_FILE",
            "OMARCHY_AUDIO_SCENES_FILE",
        ][self as usize]
    }
    fn limit(self) -> usize {
        if matches!(self, Self::Scenes) {
            2 << 20
        } else {
            1 << 20
        }
    }
}

pub(crate) struct FastHasher(u64);
impl Default for FastHasher {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}
impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0 ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0 ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}
pub(crate) type FastMap<K, V> =
    std::collections::HashMap<K, V, std::hash::BuildHasherDefault<FastHasher>>;
pub(crate) type FastSet<K> =
    std::collections::HashSet<K, std::hash::BuildHasherDefault<FastHasher>>;

#[derive(Clone)]
pub struct Storage {
    pub directory: PathBuf,
}
crate::params!(
    Read { store: Kind },
    Setting { key: String, value: bool },
    DefaultPreference { direction: String, name: String },
    Profile { address: String, profile: String },
    Rule { app: String, direction: String, target: String },
    pub(crate) DeleteRule { pub app: String, pub direction: String },
    Forgotten { address: String },
    Alias { node: String, label: String },
    Flag { node: String, flag: String, value: bool },
    SaveScene { name: String, scene: Value },
    pub(crate) SceneName { pub name: String },
);
impl Storage {
    pub fn from_environment() -> Result<Self> {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
            .or_fail(
                "configuration_error",
                "No configuration directory is available",
            )?;
        if !dir.is_absolute() || dir.parent().is_none() {
            return fail(
                "configuration_error",
                "Configuration directory must be an absolute non-root path",
            );
        }
        Ok(Self {
            directory: dir.join("omarchy"),
        })
    }
    pub fn path(&self, kind: Kind) -> Result<PathBuf> {
        let path = std::env::var_os(kind.override_var())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.directory.join(kind.filename()));
        if !path.is_absolute() || path.parent().is_none() || path.file_name().is_none() {
            return fail(
                "unsafe_path",
                "Audio store path must be an absolute file path",
            );
        }
        Ok(path)
    }
    pub fn read(&self, kind: Kind) -> Result<Value> {
        let raw = files::read_json(&self.path(kind)?, kind.limit())?.unwrap_or_else(|| json!({}));
        Ok(normalize(kind, &raw))
    }
    pub fn update(
        &self,
        kind: Kind,
        change: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<Value> {
        let limit = kind.limit();
        let path = self.path(kind)?;
        std::fs::create_dir_all(
            path.parent()
                .or_fail("unsafe_path", "Missing store directory")?,
        )?;
        let path = files::resolve_parent(&path)?;
        let _lock = FileLock::acquire(&files::suffixed(&path, ".lock"))?;
        let raw = files::read_json(&path, limit)?.unwrap_or_else(|| json!({}));
        let mut value = normalize(kind, &raw);
        change(&mut value)?;
        files::write_json(&path, &value, limit)?;
        Ok(value)
    }
    pub fn handle(&self, request: &Request) -> Result<Option<Value>> {
        let value = match request.method.as_str() {
            "store.read" => self.read(request.params::<Read>()?.store)?,
            "settings.set" => {
                let p: Setting = request.params()?;
                if !SETTINGS.iter().any(|(key, _)| *key == p.key) {
                    return Err(invalid());
                }
                self.update(Kind::Settings, |s| {
                    s[&p.key] = json!(p.value);
                    Ok(())
                })?
            }
            "preferences.default" => {
                let p: DefaultPreference = request.params()?;
                require_direction(&p.direction, false)?;
                require_identifier(&p.name, 160)?;
                self.update(Kind::Preferences, |s| {
                    s["defaults"][&p.direction] = json!(p.name);
                    Ok(())
                })?
            }
            "preferences.profile" => {
                let p: Profile = request.params()?;
                let addr = strict_bluetooth_address(&p.address).ok_or_else(invalid)?;
                require_identifier(&p.profile, 160)?;
                self.update(Kind::Preferences, |s| {
                    upsert_bluetooth_profile(s, &addr, &p.profile)
                })?
            }
            "rules.set_app" => {
                let p: Rule = request.params()?;
                let app = clean_label(&p.app, 120).to_ascii_lowercase();
                if app.is_empty() {
                    return Err(invalid());
                }
                require_direction(&p.direction, true)?;
                require_identifier(&p.target, 160)?;
                self.update(Kind::Rules, |s| {
                    let item = json!({"app": app, "direction": p.direction, "target": p.target});
                    upsert(s["appRules"].as_array_mut().unwrap(), Some(item), 64, |r| {
                        r["app"] == app && r["direction"] == p.direction
                    });
                    set_pending_default(s, &app, &p.direction, false);
                    Ok(())
                })?
            }
            "rules.delete_app" => {
                let p: DeleteRule = request.params()?;
                self.delete_app_rule(&p.app, &p.direction)?.0
            }
            "devices.forget" => {
                let p: Forgotten = request.params()?;
                let addr = canonical_bluetooth_address(&p.address).ok_or_else(invalid)?;
                self.update(Kind::Rules, |s| {
                    forget_bluetooth_device(s, &addr);
                    Ok(())
                })?
            }
            "devices.alias" => {
                let p: Alias = request.params()?;
                require_identifier(&p.node, 160)?;
                let lbl = clean_label(&p.label, 80);
                self.update(Kind::Rules, |s| {
                    let aliases = s["devices"]["aliases"].as_object_mut().unwrap();
                    aliases.shift_remove(&p.node);
                    if !lbl.is_empty() {
                        aliases.insert(p.node, json!(lbl));
                    }
                    trim_map(aliases, 128);
                    Ok(())
                })?
            }
            "devices.flag" => {
                let p: Flag = request.params()?;
                require_identifier(&p.node, 160)?;
                let key = match p.flag.as_str() {
                    "favorite" => "favorites",
                    "hidden" => "hidden",
                    _ => return Err(invalid()),
                };
                self.update(Kind::Rules, |s| {
                    let item = p.value.then(|| json!(p.node));
                    upsert(s["devices"][key].as_array_mut().unwrap(), item, 64, |v| {
                        v == &p.node
                    });
                    Ok(())
                })?
            }
            "scenes.save" | "scenes.delete" => {
                let (name, scene) = if request.method == "scenes.save" {
                    let p: SaveScene = request.params()?;
                    (p.name, Some(p.scene))
                } else {
                    (request.params::<SceneName>()?.name, None)
                };
                let name = clean_label(&name, 48);
                if name.is_empty() {
                    return Err(invalid());
                }
                let scene = scene
                    .map(|mut scene| {
                        if !scene.is_object() {
                            return Err(invalid());
                        }
                        scene["name"] = json!(name);
                        normalize_scene(&scene).ok_or_else(invalid)
                    })
                    .transpose()?;
                self.update(Kind::Scenes, |s| {
                    upsert(s["scenes"].as_array_mut().unwrap(), scene, 24, |sc| {
                        sc["name"] == name
                    });
                    Ok(())
                })?
            }
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    pub fn delete_app_rule(&self, raw_app: &str, direction: &str) -> Result<(Value, bool)> {
        let app = clean_label(raw_app, 120).to_ascii_lowercase();
        if app.is_empty() {
            return Err(invalid());
        }
        require_direction(direction, true)?;
        let mut existed = false;
        let value = self.update(Kind::Rules, |s| {
            let rules = s["appRules"].as_array_mut().unwrap();
            let before = rules.len();
            rules.retain(|r| r["app"] != app || r["direction"] != direction);
            existed = rules.len() != before;
            if existed {
                set_pending_default(s, &app, direction, true);
            }
            Ok(())
        })?;
        Ok((value, existed))
    }
}

pub fn upsert_bluetooth_profile(store: &mut Value, address: &str, profile: &str) -> Result<()> {
    let address = strict_bluetooth_address(address).ok_or_else(invalid)?;
    require_identifier(profile, 160)?;
    let profiles = store["bluetoothProfiles"]
        .as_object_mut()
        .ok_or_else(invalid)?;
    profiles.shift_remove(&address);
    trim_map(profiles, 127);
    profiles.insert(address, json!(profile));
    Ok(())
}

fn trim_map(map: &mut Map<String, Value>, max: usize) {
    while map.len() > max {
        let oldest = map.keys().next().unwrap().clone();
        map.shift_remove(&oldest);
    }
}
fn invalid() -> Failure {
    Failure::new("invalid_params", "Invalid audio configuration change")
}
fn forbidden(ch: char) -> bool {
    matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
pub fn is_valid_id(s: &str, max: usize) -> bool {
    if s.is_empty() {
        return false;
    }
    if s.is_ascii() {
        return s.len() <= max && !s.bytes().any(|b| b <= 0x1f || b == 0x7f);
    }
    let mut n = 0;
    s.chars().all(|ch| {
        n += 1;
        n <= max && !forbidden(ch)
    })
}
pub fn identifier(value: &Value, max: usize) -> String {
    value
        .as_str()
        .filter(|s| is_valid_id(s, max))
        .unwrap_or("")
        .into()
}
pub fn require_identifier(value: &str, max: usize) -> Result<()> {
    if is_valid_id(value, max) {
        Ok(())
    } else {
        Err(invalid())
    }
}
pub fn push_clean_label(out: &mut String, input: &str, max: usize, lower: bool) {
    let start = out.len();
    // Common stream names are a single ASCII token and can be copied directly.
    if input.bytes().all(|b| b.is_ascii_graphic()) {
        out.push_str(&input[..input.len().min(max)]);
    } else {
        let separator = |c: char| {
            forbidden(c) || c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200d}' | '\u{feff}')
        };
        let mut words = input.split(separator).filter(|word| !word.is_empty());
        if let Some(first) = words.next() {
            let rest = words.flat_map(|word| std::iter::once(' ').chain(word.chars()));
            out.extend(first.chars().chain(rest).take(max));
        }
    }
    if lower {
        out[start..].make_ascii_lowercase();
    }
}
pub fn clean_label(input: &str, max: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max));
    push_clean_label(&mut out, input, max, false);
    out
}
pub fn label(value: &Value, max: usize) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::String(s) => clean_label(s, max),
        other => clean_label(&other.to_string(), max),
    }
}
pub fn bluetooth_address(value: &str) -> String {
    value
        .bytes()
        .filter(u8::is_ascii_hexdigit)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect()
}
fn parse_mac(value: &str, seps: &[u8], allow_compact: bool) -> Option<String> {
    let b = value.as_bytes();
    if allow_compact && b.len() == 12 && b.iter().all(u8::is_ascii_hexdigit) {
        return Some(value.to_ascii_lowercase());
    }
    (b.len() == 17
        && b.iter().enumerate().all(|(i, c)| {
            if (i + 1) % 3 == 0 {
                seps.contains(c)
            } else {
                c.is_ascii_hexdigit()
            }
        }))
    .then(|| bluetooth_address(value))
}
pub fn strict_bluetooth_address(value: &str) -> Option<String> {
    parse_mac(value, b":_-", true)
}
fn canonical_bluetooth_address(value: &str) -> Option<String> {
    parse_mac(value, b":", false)
}
fn bluetooth_node_matches(name: &str, address: &str) -> bool {
    name.strip_prefix("bluez_output.")
        .or_else(|| name.strip_prefix("bluez_input."))
        .and_then(|r| parse_mac(r.split('.').next().unwrap_or(""), b":_", false))
        .is_some_and(|mac| mac == address)
}
pub(crate) fn retain_device_refs(rules: &mut Value, keep: impl Fn(&str) -> bool) {
    rules["devices"]["aliases"]
        .as_object_mut()
        .unwrap()
        .retain(|n, _| keep(n));
    for flag in ["favorites", "hidden"] {
        rules["devices"][flag]
            .as_array_mut()
            .unwrap()
            .retain(|n| n.as_str().is_none_or(&keep));
    }
}
fn forget_bluetooth_device(rules: &mut Value, address: &str) {
    let mut removed_sinks = FastSet::default();
    rules["outputGroups"].as_array_mut().unwrap().retain(|g| {
        let hit = g["members"].as_array().is_some_and(|ms| {
            ms.iter().any(|m| {
                m.as_str()
                    .is_some_and(|n| bluetooth_node_matches(n, address))
            })
        });
        if hit {
            removed_sinks.extend(g["sink"].as_str().map(str::to_owned));
        }
        !hit
    });
    let mut removed_rules = Vec::new();
    let keep_name = |n: &str| !bluetooth_node_matches(n, address) && !removed_sinks.contains(n);
    rules["appRules"].as_array_mut().unwrap().retain(|r| {
        let keep = keep_name(r["target"].as_str().unwrap_or(""));
        if !keep {
            if let (Some(a), Some(d)) = (r["app"].as_str(), r["direction"].as_str()) {
                removed_rules.push((a.to_owned(), d.to_owned()));
            }
        }
        keep
    });
    for (app, dir) in removed_rules {
        set_pending_default(rules, &app, &dir, true);
    }
    retain_device_refs(rules, keep_name);
}
fn require_direction(value: &str, stream: bool) -> Result<()> {
    let valid = if stream {
        ["playback", "recording"]
    } else {
        ["output", "input"]
    };
    if valid.contains(&value) {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn array(value: &Value, max: usize) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten().take(max)
}
fn number(value: &Value, fallback: f64, min: f64, max: f64) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .filter(|v| v.is_finite())
        .unwrap_or(fallback)
        .clamp(min, max)
}
fn keep_last(values: &mut Vec<Value>, max: usize) {
    if values.len() > max {
        values.drain(..values.len() - max);
    }
}
fn upsert(values: &mut Vec<Value>, item: Option<Value>, max: usize, same: impl Fn(&Value) -> bool) {
    values.retain(|v| !same(v));
    if let Some(v) = item {
        values.push(v);
        keep_last(values, max);
    }
}
fn unique_last<K: Eq + std::hash::Hash>(
    values: impl Iterator<Item = (K, Value)>,
    max: usize,
) -> Vec<Value> {
    let items: Vec<_> = values.collect();
    let mut seen = FastSet::default();
    let mut res = Vec::with_capacity(items.len().min(max));
    for (k, v) in items.into_iter().rev() {
        if seen.insert(k) {
            res.push(v);
            if res.len() == max {
                break;
            }
        }
    }
    res.reverse();
    res
}
fn strings(value: &Value, max: usize) -> Value {
    Value::Array(unique_last(
        array(value, 256).filter_map(|v| {
            let s = v.as_str().filter(|s| is_valid_id(s, 160))?;
            Some((s, v.clone()))
        }),
        max,
    ))
}

pub fn set_pending_default(store: &mut Value, app: &str, direction: &str, pending: bool) {
    let Some(obj) = store.as_object_mut() else {
        return;
    };
    let mut entries = match obj.get_mut("pendingDefaultRoutes").map(Value::take) {
        Some(Value::Array(entries)) => entries,
        _ => vec![],
    };
    upsert(
        &mut entries,
        pending.then(|| json!({"app": app, "direction": direction})),
        64,
        |e| e["app"] == app && e["direction"] == direction,
    );
    save_pending(obj, entries);
}
fn save_pending(obj: &mut Map<String, Value>, entries: Vec<Value>) {
    if entries.is_empty() {
        obj.shift_remove("pendingDefaultRoutes");
    } else {
        obj.insert("pendingDefaultRoutes".into(), Value::Array(entries));
    }
}

fn app_dir(entry: &Value) -> Option<(String, &str, String)> {
    let app = label(&entry["app"], 120).to_ascii_lowercase();
    let dir = entry["direction"].as_str()?;
    (!app.is_empty() && require_direction(dir, true).is_ok())
        .then(|| (format!("{dir}:{app}"), dir, app))
}

fn normalized_map(
    raw: &Value,
    limit: usize,
    entry: impl Fn(&str, &Value) -> Option<(String, String)>,
) -> Value {
    let mut result = Map::new();
    for (key, value) in raw.as_object().into_iter().flatten().take(limit) {
        if let Some((key, value)) = entry(key, value) {
            result.shift_remove(&key);
            result.insert(key, Value::String(value));
        }
    }
    trim_map(&mut result, 128);
    Value::Object(result)
}

/// Extract only the audio-control schema fields for IPC state snapshots so
/// large companion-plugin blobs stay on disk without exhausting snapshot limits.
pub fn snapshot_view(kind: Kind, normalized: &Value) -> Value {
    let mut out = Map::new();
    out.insert("version".into(), json!(1));
    let copy = |dst: &mut Map<String, Value>, key: &str| {
        if let Some(v) = normalized.get(key) {
            dst.insert(key.into(), v.clone());
        }
    };
    match kind {
        Kind::Settings => {
            for (k, _) in SETTINGS {
                copy(&mut out, k);
            }
        }
        Kind::Preferences => {
            copy(&mut out, "defaults");
            copy(&mut out, "bluetoothProfiles");
        }
        Kind::Rules => {
            for k in [
                "appRules",
                "outputGroups",
                "devices",
                "pendingDefaultRoutes",
            ] {
                copy(&mut out, k);
            }
        }
        Kind::Scenes => copy(&mut out, "scenes"),
    }
    Value::Object(out)
}

pub fn normalize(kind: Kind, raw: &Value) -> Value {
    // Retain extension keys and their order without cloning entire arrays we replace.
    let mut value = Value::Object(
        raw.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                let rebuilt = matches!(kind, Kind::Rules)
                    && matches!(
                        k.as_str(),
                        "appRules" | "pendingDefaultRoutes" | "outputGroups" | "devices"
                    );
                (k.clone(), if rebuilt { Value::Null } else { v.clone() })
            })
            .collect(),
    );
    value["version"] = json!(1);
    match kind {
        Kind::Settings => {
            for (k, def) in SETTINGS {
                value[k] = json!(if def { raw[k] != false } else { raw[k] == true });
            }
        }
        Kind::Preferences => {
            let profiles = normalized_map(&raw["bluetoothProfiles"], 512, |k, v| {
                let address = strict_bluetooth_address(k)?;
                let profile = v.as_str().filter(|s| is_valid_id(s, 160))?;
                Some((address, profile.into()))
            });
            value["defaults"] = json!({
                "output": identifier(&raw["defaults"]["output"], 160),
                "input": identifier(&raw["defaults"]["input"], 160),
            });
            value["bluetoothProfiles"] = profiles;
        }
        Kind::Rules => {
            let rules = unique_last(
                array(&raw["appRules"], 256).filter_map(|r| {
                    let (key, dir, app) = app_dir(r)?;
                    let target = r["target"].as_str().filter(|s| is_valid_id(s, 160))?;
                    Some((key, json!({"app": app, "direction": dir, "target": target})))
                }),
                64,
            );
            let rule_keys: FastSet<(&str, &str)> = rules
                .iter()
                .filter_map(|r| Some((r["direction"].as_str()?, r["app"].as_str()?)))
                .collect();
            let aliases = normalized_map(&raw["devices"]["aliases"], 256, |k, v| {
                if !is_valid_id(k, 160) {
                    return None;
                }
                let name = label(v, 80);
                (!name.is_empty()).then(|| (k.into(), name))
            });
            let pending = unique_last(
                array(&raw["pendingDefaultRoutes"], 256).filter_map(|e| {
                    let (key, dir, app) = app_dir(e)?;
                    (!rule_keys.contains(&(dir, app.as_str())))
                        .then(|| (key, json!({"app": app, "direction": dir})))
                }),
                64,
            );
            value["appRules"] = Value::Array(rules);
            value["outputGroups"] = Value::Array(normalize_groups(&raw["outputGroups"]));
            value["devices"] = json!({
                "aliases": aliases,
                "favorites": strings(&raw["devices"]["favorites"], 64),
                "hidden": strings(&raw["devices"]["hidden"], 64),
            });
            save_pending(value.as_object_mut().unwrap(), pending);
        }
        Kind::Scenes => {
            value["scenes"] = Value::Array(unique_last(
                array(&raw["scenes"], 96)
                    .filter_map(normalize_scene)
                    .map(|sc| (sc["name"].as_str().unwrap().to_owned(), sc)),
                24,
            ));
        }
    }
    value
}

pub fn group_id(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn group_sink(value: &str) -> bool {
    value
        .strip_prefix("omarchy_audio_group_")
        .is_some_and(group_id)
}
pub fn group_member(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && !group_sink(value)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}
fn normalize_groups(raw: &Value) -> Vec<Value> {
    let (mut ids, mut names, mut combos) =
        (FastSet::default(), FastSet::default(), FastSet::default());
    array(raw, 64)
        .filter_map(|g| {
            let id = g["id"].as_str()?;
            let name = label(&g["name"], 48);
            let sink = format!("omarchy_audio_group_{id}");
            let members: BTreeSet<_> = array(&g["members"], 32)
                .filter_map(Value::as_str)
                .filter(|v| group_member(v))
                .collect();
            let lower = name.to_ascii_lowercase();
            if !group_id(id)
                || name.is_empty()
                || g["sink"] != sink
                || !(2..=8).contains(&members.len())
                || ids.contains(id)
                || names.contains(&lower)
                || combos.contains(&members)
            {
                return None;
            }
            ids.insert(id);
            names.insert(lower);
            let group = json!({"id": id, "name": name, "sink": sink, "members": members});
            combos.insert(members);
            Some(group)
        })
        .take(16)
        .collect()
}

pub fn normalize_scene(raw: &Value) -> Option<Value> {
    let name = raw
        .is_object()
        .then(|| label(&raw["name"], 48))
        .filter(|n| !n.is_empty())?;
    let devices = unique_last(
        array(&raw["devices"], 256).filter_map(|d| {
            let n = d["name"].as_str().filter(|s| is_valid_id(s, 160))?;
            let dir = d["direction"].as_str().unwrap_or("");
            require_direction(dir, false).ok()?;
            let muted = dir == "input" && d.get("muted") != Some(&Value::Bool(false));
            Some((
                format!("{dir}:{n}"),
                json!({"name": n, "direction": dir, "volume": number(&d["volume"], 1.0, 0.0, 1.5),
                    "muted": muted, "balance": number(&d["balance"], 0.0, -1.0, 1.0)}),
            ))
        }),
        64,
    );
    let ports = unique_last(
        array(&raw["ports"], 256).filter_map(|p| {
            let ep = p["endpoint"].as_str().filter(|s| is_valid_id(s, 160))?;
            let val = p["value"].as_str().filter(|s| is_valid_id(s, 160))?;
            let dir = p["direction"].as_str().unwrap_or("");
            require_direction(dir, false).ok()?;
            Some((
                format!("{dir}:{ep}"),
                json!({"endpoint": ep, "value": val, "direction": dir}),
            ))
        }),
        64,
    );
    let profiles = unique_last(
        array(&raw["profiles"], 256).filter_map(|p| {
            let card = p["card"].as_str().filter(|s| is_valid_id(s, 160))?;
            let prof = p["profile"]
                .as_str()
                .filter(|s| is_valid_id(s, 160) && *s != "off")?;
            Some((card.to_owned(), json!({"card": card, "profile": prof})))
        }),
        64,
    );
    Some(json!({
        "name": name, "savedAt": label(&raw["savedAt"], 32),
        "defaults": {"output": identifier(&raw["defaults"]["output"], 160), "input": identifier(&raw["defaults"]["input"], 160)},
        "devices": devices, "ports": ports, "profiles": profiles
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scene_storage_replaces_deletes_and_bounds_saved_setups() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        let request = |method: &str, params: Value| {
            storage.handle(&Request {
                version: 1,
                id: "scene-test".into(),
                method: method.into(),
                params,
            })
        };
        for scene in [Value::Null, json!([]), json!("{}")] {
            assert!(request("scenes.save", json!({"name":"Desk", "scene":scene})).is_err());
        }
        assert!(request("scenes.save", json!({"name":"", "scene":{}})).is_err());
        assert!(request("scenes.delete", json!({"name":""})).is_err());
        request(
            "scenes.save",
            json!({"name":"Desk", "scene":{"name":"Wrong", "defaults":{"output":"speakers"}}}),
        )
        .unwrap();
        request("scenes.save", json!({"name":"Headset", "scene":{}})).unwrap();
        request(
            "scenes.save",
            json!({"name":"Desk", "scene":{"defaults":{"output":"headphones"}}}),
        )
        .unwrap();
        let stored = storage.read(Kind::Scenes).unwrap();
        assert_eq!(stored["scenes"].as_array().unwrap().len(), 2);
        assert_eq!(stored["scenes"][1]["name"], "Desk");
        assert_eq!(stored["scenes"][1]["defaults"]["output"], "headphones");
        let path = storage.path(Kind::Scenes).unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        request("scenes.delete", json!({"name":"Headset"})).unwrap();
        assert_eq!(
            storage.read(Kind::Scenes).unwrap()["scenes"],
            json!([stored["scenes"][1]])
        );
        for index in 0..25 {
            request(
                "scenes.save",
                json!({"name":format!("Scene {index}"), "scene":{}}),
            )
            .unwrap();
        }
        let stored = storage.read(Kind::Scenes).unwrap();
        let names: Vec<_> = stored["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        let expected: Vec<_> = (1..25).map(|i| format!("Scene {i}")).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn scenes_preserve_microphone_privacy_and_cannot_power_off_outputs() {
        let value = normalize_scene(&json!({"name":"Desk", "devices":[
            {"name":"speaker","direction":"output","muted":true,"volume":9},
            {"name":"mic","direction":"input","muted":true}],
            "profiles":[{"card":"test","profile":"off"}]}))
        .unwrap();
        assert_eq!(value["devices"][0]["muted"], false);
        assert_eq!(value["devices"][0]["volume"], 1.5);
        assert_eq!(value["devices"][1]["muted"], true);
        assert_eq!(value["profiles"], json!([]));
    }
    #[test]
    fn identifiers_are_never_silently_renamed() {
        assert_eq!(identifier(&json!("  exact name  "), 160), "  exact name  ");
        assert_eq!(identifier(&json!("spoof\u{202e}name"), 160), "");
        assert_eq!(label(&json!("\n Display   Name \t"), 80), "Display Name");
    }
    #[test]
    fn mixer_controls_are_opt_in_boolean_settings() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        let request = |key: &str, value: bool| {
            storage.handle(&Request {
                version: 1,
                id: "settings-test".into(),
                method: "settings.set".into(),
                params: json!({"key": key, "value": value}),
            })
        };
        for key in ["compactDevices", "wheelAdjustsSliders"] {
            assert_eq!(normalize(Kind::Settings, &json!({}))[key], false);
            assert_eq!(
                normalize(Kind::Settings, &json!({(key): "yes"}))[key],
                false
            );
            request(key, true).unwrap();
            assert_eq!(storage.read(Kind::Settings).unwrap()[key], true);
            request(key, false).unwrap();
            assert_eq!(storage.read(Kind::Settings).unwrap()[key], false);
        }
        assert!(request("unknownLayout", true).is_err());
    }
    #[test]
    fn bluetooth_profile_preferences_evict_oldest_past_limit() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        for index in 0..130u32 {
            let address = format!("AA:BB:CC:DD:{:02X}:{:02X}", index / 256, index % 256);
            storage
                .handle(&Request {
                    version: 1,
                    id: format!("bt-{index}"),
                    method: "preferences.profile".into(),
                    params: json!({"address": address, "profile": format!("a2dp-sink-{index}")}),
                })
                .unwrap();
        }
        let saved = storage.read(Kind::Preferences).unwrap();
        let profiles = saved["bluetoothProfiles"].as_object().unwrap();
        assert_eq!(profiles.len(), 128);
        assert!(!profiles.contains_key("aabbccdd0000"));
        assert!(!profiles.contains_key("aabbccdd0001"));
        assert_eq!(profiles["aabbccdd0081"], "a2dp-sink-129");
    }
    #[test]
    fn forgetting_bluetooth_removes_only_that_devices_saved_routes() {
        let mut rules = normalize(
            Kind::Rules,
            &json!({
                "appRules": [
                    {"app":"music","direction":"playback","target":"bluez_output.AA_BB_CC_DD_EE_FF.1"},
                    {"app":"call","direction":"recording","target":"bluez_input.AA:BB:CC:DD:EE:FF"},
                    {"app":"video","direction":"playback","target":"omarchy_audio_group_0123456789abcdef"},
                    {"app":"other","direction":"playback","target":"bluez_output.11_22_33_44_55_66.1"}
                ],
                "outputGroups": [{"id":"0123456789abcdef","name":"Desk",
                    "sink":"omarchy_audio_group_0123456789abcdef",
                    "members":["alsa_output.speakers","bluez_output.AA_BB_CC_DD_EE_FF.1"]}],
                "devices": {"aliases":{"bluez_output.AA_BB_CC_DD_EE_FF.1":"Old",
                    "bluez_output.11_22_33_44_55_66.1":"Still paired"},
                    "favorites":["bluez_output.AA_BB_CC_DD_EE_FF.1"],
                    "hidden":["bluez_output.11_22_33_44_55_66.1"]}
            }),
        );
        let unchanged = rules.clone();
        forget_bluetooth_device(&mut rules, "aabbccddeeff");
        assert_eq!(rules["appRules"].as_array().unwrap().len(), 1);
        assert_eq!(rules["appRules"][0]["app"], "other");
        let pending = rules["pendingDefaultRoutes"].as_array().unwrap();
        assert_eq!(pending.len(), 3);
        assert!(pending.contains(&json!({"app":"music","direction":"playback"})));
        assert!(pending.contains(&json!({"app":"call","direction":"recording"})));
        assert!(pending.contains(&json!({"app":"video","direction":"playback"})));
        assert!(rules["outputGroups"].as_array().unwrap().is_empty());
        assert_eq!(rules["devices"]["aliases"].as_object().unwrap().len(), 1);
        assert_eq!(
            rules["devices"]["hidden"][0],
            "bluez_output.11_22_33_44_55_66.1"
        );
        assert_eq!(
            canonical_bluetooth_address("AA:BB:CC:DD:EE:FF"),
            Some("aabbccddeeff".into())
        );
        assert!(canonical_bluetooth_address("AA:BB:CC:DD:EE:FF;rm").is_none());
        assert_ne!(rules, unchanged);
    }
    #[test]
    fn deleting_app_rule_records_pending_default_and_setting_clears_it() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        let request = |method: &str, params: Value| {
            storage.handle(&Request {
                version: 1,
                id: "rule-test".into(),
                method: method.into(),
                params,
            })
        };
        request(
            "rules.set_app",
            json!({"app":"Firefox", "direction":"playback", "target":"speakers"}),
        )
        .unwrap();
        request(
            "rules.delete_app",
            json!({"app":"FIREFOX", "direction":"playback"}),
        )
        .unwrap();
        let stored = storage.read(Kind::Rules).unwrap();
        assert_eq!(stored["appRules"], json!([]));
        assert_eq!(
            stored["pendingDefaultRoutes"],
            json!([{"app":"firefox", "direction":"playback"}])
        );
        // Deleting a non-existent rule must not create a spurious pending reset.
        request(
            "rules.delete_app",
            json!({"app":"missing", "direction":"playback"}),
        )
        .unwrap();
        let stored = storage.read(Kind::Rules).unwrap();
        assert_eq!(
            stored["pendingDefaultRoutes"],
            json!([{"app":"firefox", "direction":"playback"}])
        );
        // Re-pinning clears the pending default reset.
        request(
            "rules.set_app",
            json!({"app":"firefox", "direction":"playback", "target":"headphones"}),
        )
        .unwrap();
        let stored = storage.read(Kind::Rules).unwrap();
        assert!(stored.get("pendingDefaultRoutes").is_none());
    }
    #[test]
    fn invalid_or_future_configuration_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        for kind in Kind::ALL {
            let path = directory.path().join(kind.filename());
            for original in ["{broken", "{\"version\":2}", "{} {}"] {
                std::fs::write(&path, original).unwrap();
                assert!(storage.update(kind, |_| Ok(())).is_err());
                assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            }
        }
    }
    #[test]
    fn configuration_directory_symlinks_preserve_the_target_and_lock() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::process::Command;
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("dotfiles");
        std::fs::create_dir(&target).unwrap();
        let link = directory.path().join("omarchy");
        symlink(&target, &link).unwrap();
        let storage = Storage {
            directory: link.clone(),
        };
        let path = target.join(Kind::Settings.filename());
        std::fs::write(&path, "{\"version\":1,\"custom\":42}").unwrap();
        storage
            .update(Kind::Settings, |value| {
                value["outputOverdrive"] = json!(true);
                Ok(())
            })
            .unwrap();
        assert!(link.is_symlink());
        let value = files::read_json(&path, 1048576).unwrap().unwrap();
        assert_eq!(value["custom"], 42);
        assert_eq!(value["outputOverdrive"], true);
        // Helpers and Rust must lock the same inode through either spelling.
        let lock = files::suffixed(&link.join(Kind::Settings.filename()), ".lock");
        let guard = FileLock::acquire(&lock).unwrap();
        let common =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/.audio-common");
        let acquire = || {
            Command::new("bash")
                .args([
                    "-c",
                    "source \"$1\"; audio_open_lock_path \"$2\" 9 busy 0",
                    "_",
                ])
                .arg(&common)
                .arg(files::suffixed(&path, ".lock"))
                .output()
                .unwrap()
        };
        assert!(!acquire().status.success());
        drop(guard);
        assert!(acquire().status.success());
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(storage.update(Kind::Settings, |_| Ok(())).is_err());
        assert_eq!(files::read_json(&path, 1048576).unwrap().unwrap(), value);
    }
    #[test]
    fn configuration_edit_stays_on_the_locked_directory() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original");
        let replacement = directory.path().join("replacement");
        let link = directory.path().join("omarchy");
        std::fs::create_dir(&original).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        symlink(&original, &link).unwrap();
        let storage = Storage {
            directory: link.clone(),
        };
        storage
            .update(Kind::Settings, |value| {
                std::fs::remove_file(&link).unwrap();
                symlink(&replacement, &link).unwrap();
                value["outputOverdrive"] = json!(true);
                Ok(())
            })
            .unwrap();
        assert!(original.join(Kind::Settings.filename()).is_file());
        assert!(!replacement.join(Kind::Settings.filename()).exists());
    }
    #[test]
    fn configuration_replacement_is_private_and_rejects_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        let path = directory.path().join(Kind::Settings.filename());
        storage
            .update(Kind::Settings, |value| {
                value["outputOverdrive"] = json!(true);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_file(&path).unwrap();
        symlink(directory.path().join("other"), &path).unwrap();
        assert!(storage.update(Kind::Settings, |_| Ok(())).is_err());
        assert!(!directory.path().join("other").exists());
    }
    #[test]
    fn preferences_preserve_companion_fields_and_validate_macs() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage {
            directory: directory.path().into(),
        };
        let path = directory.path().join(Kind::Preferences.filename());
        std::fs::write(
            &path,
            r#"{"version":1,"bluetoothAudioPolicies":{"aabbccddeeff":{"mode":"a2dp"}}}"#,
        )
        .unwrap();
        let req = Request {
            version: 1,
            id: "1".into(),
            method: "preferences.profile".into(),
            params: json!({"address": "AA:BB:CC:DD:EE:FF", "profile": "a2dp-sink"}),
        };
        storage.handle(&req).unwrap();
        let stored = storage.read(Kind::Preferences).unwrap();
        assert_eq!(stored["bluetoothProfiles"]["aabbccddeeff"], "a2dp-sink");
        assert_eq!(
            stored["bluetoothAudioPolicies"]["aabbccddeeff"]["mode"],
            "a2dp"
        );
        let bad = Request {
            version: 1,
            id: "2".into(),
            method: "preferences.profile".into(),
            params: json!({"address": "bad-AA:BB:CC:DD:EE:FF-junk", "profile": "a2dp-sink"}),
        };
        assert_eq!(storage.handle(&bad).unwrap_err().code, "invalid_params");
    }
}
