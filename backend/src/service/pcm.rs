//! Persist and apply exact per-node PCM rules in WirePlumber.
use super::Service;
use crate::files::{self, FileLock};
use crate::native::{self, Graph, Handle, Identity, Node};
use crate::pcm::{self, Mode};
use crate::protocol::{Failure, OptExt, Request, ResExt, Result, fail, unknown};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const MARKER: &str = "omarchy.audio-control.pcm-version";
const PENDING_RESETS: &str = "omarchy.audio-control.pcm-pending-resets";
const RULES_KEY: &str = "monitor.alsa.rules";
const FILE_LIMIT: usize = 32768;
type Rules = BTreeMap<String, Mode>;

#[derive(Clone, Default)]
struct Configuration {
    overrides: Rules,
    pending_resets: BTreeSet<String>,
}

fn render(config: &Configuration) -> Value {
    let rules: Vec<_> = config
        .overrides
        .iter()
        .map(|(name, mode)| {
            json!({
                "matches": [{"node.name": name}],
                "actions": {"update-props": {"audio.rate": mode.rate, "audio.format": mode.format.pipewire()}},
            })
        })
        .collect();
    let mut out = json!({MARKER: 1, RULES_KEY: rules});
    if !config.pending_resets.is_empty() {
        out[PENDING_RESETS] = json!(config.pending_resets);
    }
    out
}

fn invalid_rules() -> Failure {
    Failure::new(
        "invalid_store",
        "The PCM configuration contains rules this mixer does not manage",
    )
}
fn with_pcm_lock<T>(path: &Path, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let path = files::resolve_parent(path)?;
    let _lock = FileLock::acquire(&files::runtime_directory()?.join("omarchy-audio-pcm.lock"))?;
    work(&path)
}

fn read(path: &Path) -> Result<Configuration> {
    let value = match files::read_json_file(path, FILE_LIMIT)? {
        files::JsonFile::Missing => return Ok(Configuration::default()),
        files::JsonFile::Empty => return Err(invalid_rules()),
        files::JsonFile::Value(v) => v,
    };
    let mut cfg = Configuration::default();
    let entries = value[RULES_KEY].as_array().ok_or_else(invalid_rules)?;
    if entries.len() > 64 {
        return Err(invalid_rules());
    }
    for e in entries {
        let name = e["matches"][0]["node.name"]
            .as_str()
            .filter(|n| pcm::valid_name(n))
            .ok_or_else(invalid_rules)?;
        let p = &e["actions"]["update-props"];
        let mode: Mode =
            serde_json::from_value(json!({"rate": p["audio.rate"], "format": p["audio.format"]}))
                .map_err(|_| invalid_rules())?;
        if !mode.valid() || cfg.overrides.insert(name.into(), mode).is_some() {
            return Err(invalid_rules());
        }
    }
    if let Some(pending) = value.get(PENDING_RESETS) {
        cfg.pending_resets =
            serde_json::from_value(pending.clone()).map_err(|_| invalid_rules())?;
        if cfg.pending_resets.len() > 64
            || cfg
                .pending_resets
                .iter()
                .any(|n| !pcm::valid_name(n) || cfg.overrides.contains_key(n))
        {
            return Err(invalid_rules());
        }
    }
    if render(&cfg) != value {
        return Err(invalid_rules());
    }
    Ok(cfg)
}

fn save_with_previous(
    path: &Path,
    name: String,
    mode: Option<Mode>,
) -> Result<Option<Configuration>> {
    let parent = path.parent().or_fail(
        "configuration_error",
        "WirePlumber configuration path has no parent directory",
    )?;
    if mode.is_none() && !parent.exists() {
        return Ok(None);
    }
    std::fs::create_dir_all(parent)?;
    with_pcm_lock(path, |path| {
        let mut cfg = read(path)?;
        let prev = cfg.clone();
        if let Some(mode) = mode {
            if cfg.overrides.get(&name) == Some(&mode) && !cfg.pending_resets.contains(&name) {
                return Ok(None);
            }
            cfg.pending_resets.remove(&name);
            cfg.overrides.insert(name, mode);
            if cfg.overrides.len() > 64 {
                return fail("too_large", "Too many saved PCM overrides");
            }
        } else if cfg.overrides.remove(&name).is_some() {
            cfg.pending_resets.insert(name);
            if cfg.pending_resets.len() > 64 {
                return fail("too_large", "Too many pending PCM resets");
            }
        } else if cfg.pending_resets.contains(&name) {
            return Ok(Some(prev));
        } else {
            return Ok(None);
        }
        files::write_json(path, &render(&cfg), FILE_LIMIT)?;
        Ok(Some(prev))
    })
}

#[cfg(test)]
fn save(path: &Path, name: String, mode: Option<Mode>) -> Result<bool> {
    save_with_previous(path, name, mode).map(|prev| prev.is_some())
}

fn finish_reset(path: &Path, name: &str) -> Result<()> {
    with_pcm_lock(path, |path| {
        let mut cfg = read(path)?;
        if cfg.overrides.contains_key(name) {
            return fail("conflict", "The PCM override changed during reset");
        }
        if cfg.pending_resets.remove(name) {
            files::write_json(path, &render(&cfg), FILE_LIMIT)?;
        }
        Ok(())
    })
}

crate::params!(
    Read { #[serde(default, rename = "includePending")] include_pending: bool },
    Probe { identity: Identity },
    Set { name: String, identity: Option<Identity>, mode: Option<Mode> },
);

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    files::blocking("PCM operation stopped unexpectedly", false, work).await
}

impl Service {
    fn pcm_path(&self) -> Result<PathBuf> {
        self.storage
            .as_ref()
            .and_then(|s| s.directory.parent())
            .map(|c| c.join("wireplumber/wireplumber.conf.d/90-omarchy-audio-control-pcm.conf"))
            .or_fail(
                "configuration_error",
                "WirePlumber configuration is unavailable",
            )
    }

    pub(super) async fn pcm_request(&self, request: &Request) -> Result<Value> {
        let path = self.pcm_path()?;
        if request.method == "pcm.read" {
            let Read { include_pending } = request.params()?;
            let cfg = blocking(move || read(&path)).await?;
            return Ok(if include_pending {
                json!({"overrides": cfg.overrides, "pendingResets": cfg.pending_resets})
            } else {
                json!(cfg.overrides)
            });
        }
        let native = self.native()?;
        let _tx = self.transaction().await?;
        let _lock = FileLock::mutation().await?;
        if request.method == "pcm.probe" {
            let Probe { identity } = request.params()?;
            return Ok(json!(probe(native, &identity, None).await?));
        }
        let Set {
            name,
            identity,
            mode,
        } = request.params()?;
        if !pcm::valid_name(&name) || mode.is_some_and(|m| !m.valid()) {
            return fail("invalid_params", "Invalid ALSA device or PCM setting");
        }
        if let Some(m) = mode {
            let id = identity
                .as_ref()
                .or_fail("invalid_target", "Select a live ALSA endpoint")?;
            if !probe(native, id, Some(&name)).await?.contains(&m) {
                return fail(
                    "unsupported",
                    "The device does not support this PCM setting",
                );
            }
        }
        let previous = live_node(&native.snapshot(), &name).map(|n| n.serial.clone());
        if mode.is_some() && identity.as_ref().map(|i| &i.serial) != previous.as_ref() {
            return fail("stale_node", "The ALSA device changed before saving");
        }
        let _busy = self.busy("pcm.set");
        let (p, n) = (path.clone(), name.clone());
        let Some(prev_cfg) = blocking(move || save_with_previous(&p, n, mode)).await? else {
            return Ok(json!({"outcome": "applied"}));
        };
        let restore_prev = |p: PathBuf, c: Configuration| {
            blocking(move || with_pcm_lock(&p, |p| files::write_json(p, &render(&c), FILE_LIMIT)))
        };
        if let Err(err) = restart().await {
            if err.outcome == "unknown" {
                return Err(err);
            }
            if mode.is_some() && restore_prev(path.clone(), prev_cfg).await.is_ok() {
                return fail(
                    "not_applied",
                    "WirePlumber could not restart; the previous PCM setting was restored",
                );
            }
            let msg = if mode.is_none() {
                "PCM reset pending. WirePlumber could not restart."
            } else {
                "PCM setting saved. WirePlumber could not restart."
            };
            return Ok(json!({"outcome": "saved", "message": msg}));
        }
        if let Some(prev_serial) = previous {
            if !confirm(native, &name, &prev_serial, mode).await {
                if mode.is_some() {
                    let restored = restore_prev(path.clone(), prev_cfg).await.is_ok()
                        && restart().await.is_ok();
                    return if restored {
                        fail(
                            "not_applied",
                            "The device did not confirm the PCM change; the previous setting was restored",
                        )
                    } else {
                        unknown(
                            "The device did not confirm the PCM change and rollback did not complete",
                        )
                    };
                }
                return Ok(json!({
                    "outcome": "saved",
                    "message": "PCM reset pending. WirePlumber restarted, but the device did not return."
                }));
            }
        }
        if mode.is_none() {
            blocking(move || finish_reset(&path, &name)).await?;
        }
        Ok(json!({"outcome": "applied"}))
    }
}

fn live_node<'a>(graph: &'a Graph, name: &str) -> Option<&'a Node> {
    let node = graph.nodes.values().find(|n| n.name == name)?;
    pcm::endpoint(graph, node).map(|_| node)
}

async fn probe(native: &Handle, id: &Identity, name: Option<&str>) -> Result<Vec<Mode>> {
    let g = native.snapshot();
    let n = native::validate_identity(&g, id)?;
    let ep = pcm::endpoint(&g, n)
        .filter(|_| name.is_none_or(|x| x == n.name))
        .or_fail("invalid_target", "Select a live ALSA endpoint")?;
    let modes = blocking(move || pcm::probe(ep)).await?;
    let g = native.snapshot();
    if pcm::endpoint(&g, native::validate_identity(&g, id)?) != Some(ep) {
        return fail(
            "stale_node",
            "The ALSA device changed during the format check",
        );
    }
    Ok(modes)
}

async fn restart() -> Result<()> {
    let status = timeout(
        Duration::from_secs(12),
        Command::new("systemctl")
            .args(["--user", "restart", "wireplumber.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .map_unknown("WirePlumber restart timed out")??;
    if status.success() {
        Ok(())
    } else {
        fail("not_applied", "Could not restart WirePlumber")
    }
}

async fn confirm(native: &Handle, name: &str, previous: &str, mode: Option<Mode>) -> bool {
    native
        .wait_graph(Duration::from_secs(8), "", "", |g| {
            Ok(live_node(g, name)
                .is_some_and(|n| confirms(n, previous, mode))
                .then_some(()))
        })
        .await
        .is_ok()
}

fn confirms(node: &Node, previous: &str, mode: Option<Mode>) -> bool {
    node.serial != previous
        && mode.is_none_or(|m| {
            node.prop_u32("audio.rate") == Some(m.rate)
                && node.prop("audio.format") == Some(m.format.pipewire())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcm::Format;

    #[test]
    fn exact_rules_round_trip_and_reset_one_endpoint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("managed.conf");
        let mode = Mode {
            rate: 96000,
            format: Format::S24Packed,
        };
        assert!(read(&path).unwrap().overrides.is_empty());
        save(&path, "alsa_output.speakers".into(), Some(mode)).unwrap();
        save(&path, "alsa_input.mic".into(), Some(mode)).unwrap();
        let data = files::read_json(&path, FILE_LIMIT).unwrap().unwrap();
        assert_eq!(
            data[RULES_KEY][0]["matches"][0]["node.name"],
            "alsa_input.mic"
        );
        assert_eq!(
            data[RULES_KEY][0]["actions"]["update-props"]["audio.format"],
            "S24LE"
        );
        assert!(save(&path, "alsa_input.mic".into(), None).unwrap());
        assert_eq!(
            read(&path).unwrap().overrides,
            Rules::from([("alsa_output.speakers".into(), mode)])
        );
        assert!(save(&path, "alsa_output.speakers".into(), None).unwrap());
        assert!(read(&path).unwrap().overrides.is_empty());
    }

    #[test]
    fn reset_retries_until_confirmed_and_then_becomes_a_noop() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("managed.conf");
        let name = "alsa_output.speakers";
        let mode = Mode {
            rate: 48000,
            format: Format::S16LE,
        };
        assert!(!save(&path, name.into(), None).unwrap());
        assert!(!path.exists());
        assert!(save(&path, name.into(), Some(mode)).unwrap());
        assert!(save(&path, name.into(), None).unwrap());
        let config = read(&path).unwrap();
        assert!(!config.overrides.contains_key(name));
        assert!(config.pending_resets.contains(name));
        let before_retry = std::fs::read(&path).unwrap();
        assert!(save(&path, name.into(), None).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), before_retry);
        finish_reset(&path, name).unwrap();
        assert!(!save(&path, name.into(), None).unwrap());
        assert!(read(&path).unwrap().pending_resets.is_empty());
    }

    #[test]
    fn auto_confirmation_requires_recreation_and_accepts_identical_values() {
        let node = Node {
            serial: "102".into(),
            properties: [
                ("audio.rate".into(), "48000".into()),
                ("audio.format".into(), "S16LE".into()),
            ]
            .into(),
            ..Node::default()
        };
        let mode = Mode {
            rate: 48000,
            format: Format::S16LE,
        };
        assert!(!confirms(&node, "102", None));
        assert!(confirms(&node, "101", None));
        assert!(confirms(&node, "101", Some(mode)));
        assert!(!confirms(&node, "102", Some(mode)));
        assert!(!confirms(
            &node,
            "101",
            Some(Mode {
                rate: 96000,
                ..mode
            })
        ));
    }

    #[test]
    fn foreign_rules_are_preserved() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("existing.conf");
        let old = r#"{"monitor.alsa.rules":[{"matches":[{"node.name":"prefix"}],"actions":{}}]}"#;
        std::fs::write(&path, old).unwrap();
        assert!(save(&path, "alsa_output.speakers".into(), None).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), old);
    }

    #[test]
    fn identical_pcm_mode_is_noop_and_empty_file_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("managed.conf");
        let mode = Mode {
            rate: 96000,
            format: Format::S24Packed,
        };
        assert!(save(&path, "alsa_output.speakers".into(), Some(mode)).unwrap());
        assert!(!save(&path, "alsa_output.speakers".into(), Some(mode)).unwrap());
        std::fs::write(&path, "").unwrap();
        assert!(read(&path).is_err());
    }
}
