//! On-demand diagnostics, bounded topology walk, and redacted support-report export.
use crate::{
    files,
    native::{self, Graph},
    protocol::{Failure, Result, fail},
    pulse,
    routing::{self, Direction},
    storage,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    os::unix::fs::PermissionsExt,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub async fn collect(native: &native::Handle) -> Result<Value> {
    let graph = native.snapshot();
    if !graph.ready {
        return fail("diagnostics_failed", "The audio graph is unavailable");
    }
    let devices_graph = graph.clone();
    let devices = tokio::task::spawn_blocking(move || endpoints(&devices_graph));
    let (top, units, version, devices) = tokio::join!(
        capture("pw-top", &["-b", "-n", "1"], 1_048_576),
        capture(
            "systemctl",
            &[
                "--user",
                "show",
                "pipewire.service",
                "wireplumber.service",
                "pipewire-pulse.service",
                "--property=Id,LoadState,ActiveState,SubState,NRestarts",
                "--no-pager",
            ],
            65_536,
        ),
        capture("wireplumber", &["--version"], 4096),
        devices,
    );
    let current = native.snapshot();
    if !current.ready || current.generation != graph.generation {
        return fail(
            "diagnostics_failed",
            "The audio graph changed during collection",
        );
    }
    let mut warnings = Vec::new();
    let stats = top.as_ref().ok().and_then(|text| statistics(text, &graph));
    if stats.is_none() {
        warnings.push("Live PipeWire processing statistics could not be read.");
    }
    let services = services(units.as_deref().unwrap_or(""));
    let services_ok = services.iter().all(|s| s["active"] == true);
    if !services_ok {
        warnings.push("One or more audio services are not running normally.");
    }
    let (devices, endpoints_ok) = match devices {
        Ok(Ok(d)) => (d, true),
        _ => {
            warnings.push("Audio device formats could not be inspected.");
            (Vec::new(), false)
        }
    };
    let output = routing::default_name(&graph, Direction::Playback).unwrap_or_default();
    let input = routing::default_name(&graph, Direction::Recording)
        .filter(|name| {
            graph.nodes.values().any(|n| {
                n.name == *name && routing::endpoint_available(&graph, n, Direction::Recording)
            })
        })
        .unwrap_or_default();
    if output.is_empty() {
        warnings.push("No default playback device is currently available.");
    }
    let (stats_ok, stats) = (stats.is_some(), stats.unwrap_or_default());
    if stats.errors > 0 {
        warnings.push("PipeWire reported XRUNs or processing errors.");
    }
    let setting = |key| {
        native::metadata::value(&graph, "settings", key)
            .and_then(|v| v.value.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let (rate, quantum) = if stats.rate > 0 {
        (stats.rate, stats.quantum)
    } else {
        (setting("clock.rate"), setting("clock.quantum"))
    };
    let manifest: Value =
        serde_json::from_str(include_str!("../../packaging/manifest.template.json")).unwrap();
    let latency = if rate > 0 {
        (f64::from(quantum) * 10000.0 / f64::from(rate)).round() / 10.0
    } else {
        0.0
    };
    let snapshot = json!({
        "version": 1, "generatedAt": timestamp(),
        "healthy": services_ok && endpoints_ok && !output.is_empty() && stats.errors == 0 && stats_ok,
        "versions": {
            "plugin": manifest["version"], "pipewire": graph.version,
            "wireplumber": version.ok().map(|s| version_number(&s)).unwrap_or_default(),
        },
        "graph": {
            "available": true, "active": stats.active > 0,
            "source": if stats.rate > 0 { "active" } else { "configured" },
            "rate": rate, "quantum": quantum, "latencyMs": latency,
            "loadPercent": stats.load, "errors": stats.errors, "activeNodes": stats.active,
        },
        "defaults": {"output": output, "input": input}, "services": services, "devices": devices,
        "routes": topology_routes(&graph), "warnings": warnings,
        "capabilities": {
            "speakerTest": !output.is_empty() && executable("speaker-test"),
            "supportReport": true, "clipboard": executable("wl-copy"),
            "recovery": executable("omarchy-restart-audio")
                && executable("omarchy-launch-floating-terminal-with-presentation"),
            "topology": true,
        }
    });
    if crate::protocol::encode(&snapshot)?.len() > crate::protocol::MAX_SNAPSHOT_BYTES / 4 {
        return fail(
            "diagnostics_too_large",
            "The diagnostics report is too large to display",
        );
    }
    Ok(snapshot)
}

async fn capture(program: &str, args: &[&str], limit: usize) -> Result<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    run(cmd, None, limit).await
}

fn passwd_user_and_home() -> (String, String) {
    let (mut pwd, mut buf, mut res) = (
        std::mem::MaybeUninit::<libc::passwd>::zeroed(),
        [0u8; 4096],
        std::ptr::null_mut(),
    );
    // SAFETY: buffers are valid for getpwuid_r; returned C strings live inside `buf`.
    let rc = unsafe {
        libc::getpwuid_r(
            files::euid(),
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut res,
        )
    };
    if rc != 0 || res.is_null() {
        return (String::new(), String::new());
    }
    let pwd = unsafe { pwd.assume_init() };
    let read = |p: *const libc::c_char| {
        if p.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(p) }
                .to_string_lossy()
                .into_owned()
        }
    };
    (read(pwd.pw_name), read(pwd.pw_dir))
}

pub async fn copy(snapshot: &Value) -> Result<()> {
    let (pw_user, pw_home) = passwd_user_and_home();
    let env_nonempty = |k| std::env::var(k).ok().filter(|v| !v.is_empty());
    let user = env_nonempty("USER")
        .or_else(|| env_nonempty("LOGNAME"))
        .unwrap_or(pw_user);
    let home = env_nonempty("HOME").unwrap_or(pw_home);
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let report = support_report_with_home(snapshot, &user, host.trim(), &home);
    let mut cmd = Command::new("wl-copy");
    cmd.args(["--type", "text/plain"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    run(cmd, Some(report.as_bytes()), 0).await.map(|_| ())
}

async fn run(mut cmd: Command, input: Option<&[u8]>, limit: usize) -> Result<String> {
    let err = || {
        Failure::new(
            "diagnostics_failed",
            "Could not complete the diagnostic action",
        )
    };
    cmd.kill_on_drop(true).process_group(0);
    let mut child = cmd.spawn().map_err(|_| err())?;
    let (stdout, stdin) = (child.stdout.take(), child.stdin.take());
    let work = async {
        let mut bytes = Vec::new();
        if let Some(mut stdin) = stdin {
            stdin.write_all(input.unwrap_or_default()).await?;
            stdin.shutdown().await?;
        }
        if let Some(stdout) = stdout {
            stdout
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .await?;
        }
        if bytes.len() > limit || !child.wait().await?.success() {
            return Err(std::io::Error::other("Diagnostic sample failed"));
        }
        String::from_utf8(bytes).map_err(std::io::Error::other)
    };
    match tokio::time::timeout(Duration::from_secs(3), work).await {
        Ok(Ok(text)) => Ok(text),
        _ => {
            if let Some(pid) = child.id() {
                // SAFETY: unreaped child process group.
                unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            }
            let _ = child.wait().await;
            Err(err())
        }
    }
}

fn executable(name: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|p| {
        p.join(name)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn endpoints(graph: &Graph) -> Result<Vec<Value>> {
    let mut session = pulse::Session::connect()?;
    let mut devices = Vec::new();
    macro_rules! endpoint {
        ($info:expr, $direction:expr, $default:expr) => {{
            let info = $info;
            let name = info.name.as_deref().unwrap_or("");
            if storage::is_valid_id(name, 160) {
                let prop = |keys: &[&str], limit| {
                    storage::clean_label(
                        &keys.iter().find_map(|k| info.proplist.get_str(k)).unwrap_or_default(),
                        limit,
                    )
                };
                devices.push(json!({
                    "direction": $direction, "name": name,
                    "label": storage::clean_label(info.description.as_deref().unwrap_or(name), 160),
                    "state": format!("{:?}", info.state).to_ascii_lowercase(),
                    "format": info.sample_spec.print().to_string(),
                    "channelMap": info.channel_map.print().to_string(),
                    "channels": info.sample_spec.channels,
                    "port": storage::clean_label(
                        info.active_port.as_ref().and_then(|p| p.description.as_deref().or(p.name.as_deref())).unwrap_or(""),
                        160
                    ),
                    "profile": prop(&["device.profile.description", "device.profile.name"], 160),
                    "codec": prop(&["bluetooth.codec", "api.bluez5.codec", "bluez5.codec"], 64),
                    "bluetooth": info.proplist.get_str("device.bus").as_deref() == Some("bluetooth")
                        || name.starts_with("bluez_"),
                    "default": Some(name) == $default.as_deref(),
                }));
            }
        }};
    }
    let output = routing::default_name(graph, Direction::Playback);
    let input = routing::default_name(graph, Direction::Recording);
    for info in session.sinks()?.iter().take(64) {
        endpoint!(info, "output", output);
    }
    for info in session
        .sources()?
        .iter()
        .filter(|s| {
            s.monitor_of_sink.is_none()
                && s.proplist.get_str("device.class").as_deref() != Some("monitor")
        })
        .take(64)
    {
        endpoint!(info, "input", input);
    }
    devices.sort_by_key(|d| {
        (
            d["direction"].as_str().unwrap().to_owned(),
            d["default"] != true,
            d["label"].as_str().unwrap().to_ascii_lowercase(),
        )
    });
    Ok(devices)
}

fn version_number(text: &str) -> String {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|v| v.contains('.') && v.len() <= 32 && v.split('.').all(|n| !n.is_empty()))
        .unwrap_or("")
        .into()
}

fn timestamp() -> String {
    // SAFETY: both C functions write only to initialized, correctly sized stack buffers.
    unsafe {
        let time = libc::time(std::ptr::null_mut());
        let (mut tm, mut buf) = (std::mem::zeroed(), [0u8; 32]);
        if libc::gmtime_r(&time, &mut tm).is_null() {
            return String::new();
        }
        let n = libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%Y-%m-%dT%H:%M:%SZ".as_ptr(),
            &tm,
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

fn services(text: &str) -> Vec<Value> {
    let units: BTreeMap<_, _> = text
        .split("\n\n")
        .filter_map(|b| {
            let f: BTreeMap<_, _> = b.lines().filter_map(|l| l.split_once('=')).collect();
            Some((*f.get("Id")?, f))
        })
        .collect();
    [
        ("pipewire.service", "PipeWire"),
        ("wireplumber.service", "WirePlumber"),
        ("pipewire-pulse.service", "PipeWire Pulse"),
    ]
    .iter()
    .map(|(name, label)| {
        let get = |k| {
            storage::clean_label(
                units.get(name).and_then(|u| u.get(k)).unwrap_or(&"unknown"),
                32,
            )
        };
        let (active, sub) = (get("ActiveState"), get("SubState"));
        json!({
            "name": name, "label": label, "loadState": get("LoadState"),
            "activeState": active, "subState": sub, "active": active == "active" && sub == "running",
            "restarts": get("NRestarts").parse::<u32>().ok().filter(|&n| n <= 1_000_000).unwrap_or(0),
        })
    })
    .collect()
}

struct Stats {
    rate: u32,
    quantum: u32,
    active: u32,
    load: f64,
    errors: u64,
}
impl Default for Stats {
    fn default() -> Self {
        Self {
            rate: 0,
            quantum: 0,
            active: 0,
            load: -1.0,
            errors: 0,
        }
    }
}

fn statistics(text: &str, graph: &Graph) -> Option<Stats> {
    let (mut stats, mut header) = (Stats::default(), false);
    for line in text.lines() {
        let f: Vec<_> = line.split_ascii_whitespace().take(10).collect();
        if f.get(1) == Some(&"ID") && f.get(7) == Some(&"B/Q") {
            header = true;
            continue;
        }
        let Some(node) = (header && f.len() >= 9)
            .then(|| f[1].parse::<u32>().ok().and_then(|id| graph.nodes.get(&id)))
            .flatten()
            .filter(|n| n.class().contains("Audio"))
        else {
            continue;
        };
        let _ = node;
        if matches!(f[0], "R" | "r" | "T" | "t") {
            stats.active += 1;
            if stats.rate == 0 {
                if let (Some(r), Some(q)) = (
                    f[3].parse::<u32>().ok().filter(|&r| r > 0),
                    f[2].parse::<u32>().ok().filter(|&q| q > 0),
                ) {
                    (stats.rate, stats.quantum) = (r, q);
                }
            }
        }
        if let Ok(load) = f[7].parse::<f64>() {
            if load.is_finite() && load >= 0.0 {
                stats.load = stats.load.max((load * 10000.0).round() / 100.0);
            }
        }
        stats.errors = stats.errors.saturating_add(f[8].parse().unwrap_or(0));
    }
    header.then_some(stats)
}

fn topology_routes(graph: &Graph) -> Vec<Value> {
    let (mut forward, mut reverse) = (BTreeMap::<u32, BTreeSet<u32>>::new(), BTreeMap::new());
    for link in graph
        .links
        .values()
        .take(8192)
        .filter(|l| matches!(l.state.as_str(), "Active" | "Paused"))
    {
        for (map, from, to) in [
            (&mut forward, link.output_node, link.input_node),
            (&mut reverse, link.input_node, link.output_node),
        ] {
            let nbrs = map.entry(from).or_default();
            if nbrs.len() < 16 {
                nbrs.insert(to);
            }
        }
    }
    let mut routes = BTreeMap::new();
    for (class, dir, adj) in [
        ("Stream/Output/Audio", "playback", forward),
        ("Stream/Input/Audio", "recording", reverse),
    ] {
        for node in graph
            .nodes
            .values()
            .take(4096)
            .filter(|n| {
                n.class() == class
                    && !routing::monitor(n)
                    && !n.prop_eq("application.id", "ssupt.audio-control")
            })
            .take(64)
        {
            let mut paths = Vec::new();
            walk_topology(node.id, &adj, &mut Vec::new(), &mut paths);
            for path in paths.into_iter().filter(|p| p.len() > 1) {
                let labels: Vec<_> = path
                    .iter()
                    .map(|id| {
                        let Some(n) = graph.nodes.get(id) else {
                            return "Unavailable audio node".into();
                        };
                        let stream = n.class().starts_with("Stream/");
                        let keys: &[&str] = if stream {
                            &["application.name"]
                        } else {
                            &["node.description", "node.nick"]
                        };
                        let raw = keys
                            .iter()
                            .find_map(|k| n.prop(k))
                            .filter(|l| stream || n.name.is_empty() || !l.contains(&n.name))
                            .unwrap_or(if stream {
                                "Audio application"
                            } else {
                                "Audio node"
                            });
                        storage::clean_label(raw, 160)
                    })
                    .collect();
                routes.insert(
                    (dir, labels.clone()),
                    json!({"direction": dir, "labels": labels}),
                );
                if routes.len() >= 64 {
                    return routes.into_values().collect();
                }
            }
        }
    }
    routes.into_values().collect()
}

fn walk_topology(
    id: u32,
    adj: &BTreeMap<u32, BTreeSet<u32>>,
    path: &mut Vec<u32>,
    paths: &mut Vec<Vec<u32>>,
) {
    if paths.len() >= 8 {
        return;
    }
    let stop = path.contains(&id) || path.len() >= 15;
    path.push(id);
    if stop || adj.get(&id).is_none_or(BTreeSet::is_empty) {
        paths.push(path.clone());
    } else {
        for &next in &adj[&id] {
            walk_topology(next, adj, path, paths);
            if paths.len() >= 8 {
                break;
            }
        }
    }
    path.pop();
}

pub fn support_report(snapshot: &Value, user: &str, host: &str) -> String {
    support_report_with_home(snapshot, user, host, "")
}

pub fn support_report_with_home(snapshot: &Value, user: &str, host: &str, home: &str) -> String {
    let home = (home.chars().count() >= 3).then(|| home.to_lowercase());
    let names = [
        (host, "[redacted-host]"),
        (host.split('.').next().unwrap_or(""), "[redacted-host]"),
        (user, "[redacted-user]"),
    ]
    .map(|(name, tag)| (name.to_lowercase(), name.chars().count() >= 3, tag));
    let push_s = |out: &mut String, raw: &str| {
        let cleaned = storage::clean_label(raw, 4096);
        let mut text = Cow::Borrowed(cleaned.as_str());
        if let Some(path) = &home {
            text = replace_ci(text, path, "[redacted-path]");
        }
        text = redact_home_paths(text);
        for (name, long, tag) in &names {
            if *long || text.eq_ignore_ascii_case(name) {
                text = replace_ci(text, name, tag);
            }
        }
        let redacted = redact_tokens(text);
        let end = redacted
            .char_indices()
            .nth(240)
            .map_or(redacted.len(), |(i, _)| i);
        out.push_str(&redacted[..end]);
    };
    let push_v = |out: &mut String, v: &Value| push_s(out, v.as_str().unwrap_or("unknown"));

    let mut text = String::with_capacity(4096);
    text.push_str("Advanced Audio Control support report\nGenerated: ");
    push_v(&mut text, &snapshot["generatedAt"]);
    text.push_str("\n\nVersions\n");
    for (k, l) in [
        ("plugin", "Advanced Audio Control"),
        ("pipewire", "PipeWire"),
        ("wireplumber", "WirePlumber"),
    ] {
        let _ = write!(text, "  {l}: ");
        push_v(&mut text, &snapshot["versions"][k]);
        text.push('\n');
    }
    let g = &snapshot["graph"];
    let _ = write!(
        text,
        "\nGraph\n  Health: {}\n  Rate / quantum (",
        if snapshot["healthy"] == true {
            "healthy"
        } else {
            "attention required"
        }
    );
    push_v(&mut text, &g["source"]);
    let _ = writeln!(
        text,
        "): {} Hz / {}\n  Scheduling latency: {} ms\n  Peak DSP load: {}\n  XRUNs/errors: {}",
        g["rate"].as_u64().unwrap_or(0),
        g["quantum"].as_u64().unwrap_or(0),
        g["latencyMs"].as_f64().unwrap_or(0.0),
        g["loadPercent"]
            .as_f64()
            .filter(|v| *v >= 0.0)
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "idle/unavailable".into()),
        g["errors"].as_u64().unwrap_or(0),
    );
    text.push_str("\nServices\n");
    for s in snapshot["services"].as_array().into_iter().flatten() {
        text.push_str("  ");
        push_v(&mut text, &s["label"]);
        text.push_str(": ");
        push_v(&mut text, &s["activeState"]);
        text.push('/');
        push_v(&mut text, &s["subState"]);
        let _ = writeln!(text, " (restarts {})", s["restarts"].as_u64().unwrap_or(0));
    }
    text.push_str("\nDevices\n");
    for d in snapshot["devices"].as_array().into_iter().flatten() {
        let (kind, fallback) = if d["direction"] == "output" {
            ("Output", "Unnamed output device")
        } else {
            ("Input", "Unnamed input device")
        };
        let name = d["name"].as_str().unwrap_or("");
        let lbl = d["label"]
            .as_str()
            .filter(|l| !l.is_empty() && (name.is_empty() || !l.contains(name)))
            .unwrap_or(fallback);
        let default = if d["default"] == true {
            " [default]"
        } else {
            ""
        };
        let _ = write!(text, "  {kind}{default}: ");
        push_s(&mut text, lbl);
        for (f, req) in [
            ("format", true),
            ("channelMap", true),
            ("profile", false),
            ("codec", false),
        ] {
            if req || d[f].as_str().is_some_and(|v| !v.is_empty()) {
                text.push_str(" · ");
                push_v(&mut text, &d[f]);
            }
        }
        text.push('\n');
    }
    text.push_str("\nActive routes\n");
    for r in snapshot["routes"].as_array().into_iter().flatten() {
        text.push_str("  ");
        push_v(&mut text, &r["direction"]);
        text.push_str(": ");
        for (i, l) in r["labels"].as_array().into_iter().flatten().enumerate() {
            if i > 0 {
                text.push_str(" -> ");
            }
            push_v(&mut text, l);
        }
        text.push('\n');
    }
    text.push_str("\nWarnings\n");
    for w in snapshot["warnings"].as_array().into_iter().flatten() {
        text.push_str("  ");
        push_v(&mut text, w);
        text.push('\n');
    }
    text.push_str("\nThis report omits logs, configuration files and internal device identifiers. Usernames, hostnames and hardware addresses are redacted.\n");
    text
}

fn scan_replace<'a>(
    text: Cow<'a, str>,
    mut hit: impl FnMut(&str, usize) -> Option<(usize, &'static str)>,
) -> Cow<'a, str> {
    let bytes = text.as_bytes();
    let (mut i, mut copied, mut out) = (0, 0, None::<String>);
    while i < bytes.len() {
        if let Some((len, repl)) = hit(&text, i) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[copied..i]);
            buf.push_str(repl);
            i += len;
            copied = i;
        } else {
            i += 1;
        }
    }
    if let Some(mut buf) = out {
        buf.push_str(&text[copied..]);
        Cow::Owned(buf)
    } else {
        text
    }
}

fn replace_ci<'a>(text: Cow<'a, str>, needle: &str, repl: &'static str) -> Cow<'a, str> {
    if needle.is_empty() {
        return text;
    }
    if needle.is_ascii() {
        let nb = needle.as_bytes();
        return scan_replace(text, |s, i| {
            let b = s.as_bytes();
            (i + nb.len() <= b.len() && b[i..i + nb.len()].eq_ignore_ascii_case(nb))
                .then_some((nb.len(), repl))
        });
    }
    scan_replace(text, |s, i| {
        let mut expected = needle.chars();
        for (pos, ch) in s.get(i..)?.char_indices() {
            for lower in ch.to_lowercase() {
                if expected.next()? != lower {
                    return None;
                }
            }
            if expected.as_str().is_empty() {
                return Some((pos + ch.len_utf8(), repl));
            }
        }
        None
    })
}

fn redact_home_paths(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.as_bytes().contains(&b'/') {
        return text;
    }
    scan_replace(text, |s, i| {
        let rest = &s.as_bytes()[i..];
        let plen = [b"/home/".as_slice(), b"/users/"]
            .into_iter()
            .find_map(|p| {
                (rest.len() >= p.len() && rest[..p.len()].eq_ignore_ascii_case(p))
                    .then_some(p.len())
            })?;
        let seg = rest[plen..]
            .iter()
            .take_while(|c| !c.is_ascii_whitespace() && !b"/:\"' )],".contains(c))
            .count();
        (seg > 0).then_some((plen + seg, "[redacted-path]"))
    })
}

fn match_addr_token(b: &[u8]) -> Option<usize> {
    if b.len() >= 36
        && matches!(b[8], b'-' | b'_')
        && !b.get(36).is_some_and(u8::is_ascii_hexdigit)
        && b[..36].iter().enumerate().all(|(i, &c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b[8]
            } else {
                c.is_ascii_hexdigit()
            }
        })
    {
        return Some(36);
    }
    if b.len() >= 17 && b[0].is_ascii_hexdigit() && b[1].is_ascii_hexdigit() {
        let (mut pairs, mut pos) = (1, 2);
        while pos + 2 < b.len()
            && b":_-".contains(&b[pos])
            && b[pos + 1].is_ascii_hexdigit()
            && b[pos + 2].is_ascii_hexdigit()
            && !b.get(pos + 3).is_some_and(u8::is_ascii_hexdigit)
        {
            pairs += 1;
            pos += 3;
        }
        if pairs >= 6 {
            return Some(pos);
        }
    }
    let len = b.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    (len >= 12 && !b.get(len).is_some_and(u8::is_ascii_alphabetic)).then_some(len)
}

fn match_ip(b: &[u8]) -> Option<usize> {
    if b[0].is_ascii_digit() {
        let n = b
            .iter()
            .take(15)
            .take_while(|c| c.is_ascii_digit() || **c == b'.')
            .count();
        if n >= 7
            && !b
                .get(n)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'.')
            && std::str::from_utf8(&b[..n])
                .ok()
                .is_some_and(|s| s.parse::<std::net::Ipv4Addr>().is_ok())
        {
            return Some(n);
        }
    }
    let bracketed = b[0] == b'[';
    let inner = usize::from(bracketed);
    let pos = inner
        + b[inner..]
            .iter()
            .take_while(|c| c.is_ascii_hexdigit() || matches!(c, b':' | b'.'))
            .count();
    let slice = &b[inner..pos];
    if slice.iter().filter(|&&c| c == b':').count() < 2
        || std::str::from_utf8(slice)
            .ok()?
            .parse::<std::net::Ipv6Addr>()
            .is_err()
    {
        return None;
    }
    let mut end = pos;
    if b.get(end) == Some(&b'%') {
        let z = b[end + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || b".-_".contains(c))
            .count();
        if z > 0 {
            end += 1 + z;
        }
    }
    if bracketed {
        (b.get(end) == Some(&b']')).then_some(end + 1)
    } else {
        (!b.get(end).is_some_and(u8::is_ascii_alphanumeric)).then_some(end)
    }
}

fn match_mdns_host(b: &[u8]) -> Option<usize> {
    let len = b
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        .count();
    let t = (len > 6)
        .then(|| std::str::from_utf8(&b[..len]).ok())??
        .trim_end_matches('.');
    if t.len() <= 6 || !t[t.len() - 6..].eq_ignore_ascii_case(".local") {
        return None;
    }
    let pre = &t[..t.len() - 6];
    (!pre.is_empty()
        && !pre.starts_with('.')
        && !pre.ends_with('.')
        && pre.bytes().any(|c| c.is_ascii_alphanumeric()))
    .then_some(t.len())
}

fn redact_tokens(text: Cow<'_, str>) -> Cow<'_, str> {
    scan_replace(text, |s, i| {
        let (prefix, bytes) = s.as_bytes().split_at(i);
        let c = bytes[0];
        let prev = prefix.last().copied();
        if prev.is_some_and(|p| p.is_ascii_alphanumeric())
            || !(c.is_ascii_alphanumeric() || b"[:-.".contains(&c))
        {
            return None;
        }
        if c.is_ascii_hexdigit() {
            if let Some(n) = match_addr_token(bytes) {
                return Some((n, "[redacted-address]"));
            }
        }
        if prev == Some(b'.') {
            return None;
        }
        if c.is_ascii_hexdigit() || matches!(c, b'[' | b':') {
            if let Some(n) = match_ip(bytes) {
                return Some((n, "[redacted-address]"));
            }
        }
        if prev == Some(b'-') {
            return None;
        }
        match_mdns_host(bytes).map(|n| (n, "[redacted-host]"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(text: &str, user: &str, host: &str) -> String {
        let s = serde_json::json!({"warnings": [text]});
        support_report(&s, user, host)
            .lines()
            .skip_while(|l| *l != "Warnings")
            .nth(1)
            .unwrap_or("")
            .trim_start_matches("  ")
            .to_owned()
    }

    #[test]
    fn statistics_use_processing_time_and_ignore_foreign_nodes() {
        let mut graph = Graph::default();
        graph.nodes.insert(
            40,
            native::Node {
                properties: BTreeMap::from([("media.class".into(), "Audio/Sink".into())]),
                ..Default::default()
            },
        );
        let text = include_str!("../../test/fixtures/diagnostics/pw-top.txt");
        let stats = statistics(text, &graph).unwrap();
        assert_eq!(
            (stats.rate, stats.quantum, stats.active, stats.errors),
            (48000, 256, 1, 2)
        );
        assert_eq!(stats.load, 3.0);
        assert!(statistics("invalid", &graph).is_none());
    }

    #[test]
    fn missing_services_are_never_healthy() {
        assert!(services("").iter().all(|s| s["active"] == false));
        let result = services(
            "Id=pipewire.service\nActiveState=active\nSubState=running\nLoadState=loaded\nNRestarts=2\n",
        );
        assert_eq!(result[0]["active"], true);
        assert_eq!(result[0]["restarts"], 2);
        assert_eq!(result[1]["active"], false);
    }

    #[test]
    fn dense_cycles_have_bounded_paths() {
        let adjacency = (0..32).map(|i| (i, (0..32).collect())).collect();
        let mut paths = Vec::new();
        walk_topology(0, &adjacency, &mut Vec::new(), &mut paths);
        assert_eq!(paths.len(), 8);
        assert!(paths.iter().all(|p| p.len() <= 16));
    }

    #[test]
    fn report_redacts_identifiers_and_ignores_unselected_fields() {
        let snapshot = json!({"devices":[
            {"name":"raw-node", "label":"raw-node", "direction":"output"},
            {"name":"bt", "label":"Alice's AirPods on LAPTOP (00:11:22:33:44:55:66:77)", "direction":"output"}
        ],
            "routes":[{"direction":"playback", "labels":[
                "alice@workstation AA:BB:cc:DD:ee:ff aabbccddeeff 0123456789abcdef 550e8400-e29b-41d4-a716-446655440000",
                "raop://192.168.1.42 [fe80::1%wlan0] studio-mac.local /home/li/audio Browser\u{202e}\nplaying"
            ]}],
            "logs":"private logs", "media.title":"private title"});
        let report = support_report(&snapshot, "alice", "laptop.corp.example");
        for forbidden in [
            "raw-node",
            "alice",
            "Alice",
            "laptop",
            "LAPTOP",
            "AA:BB",
            "aabbcc",
            "66:77",
            "cdef",
            "446655440000",
            "192.168.1.42",
            "fe80::1",
            "wlan0",
            "studio-mac.local",
            "/home/li",
            "private logs",
            "private title",
            "\u{202e}",
        ] {
            assert!(
                !report.contains(forbidden),
                "{forbidden} leaked in:\n{report}"
            );
        }
        assert!(report.contains("[redacted-address]"));
        assert!(report.contains("[redacted-host]"));
        assert!(report.contains("[redacted-path]"));
        assert!(report.contains("Unnamed output device"));
        assert_eq!(redact("a DAC", "a", ""), "a DAC");
    }
}
