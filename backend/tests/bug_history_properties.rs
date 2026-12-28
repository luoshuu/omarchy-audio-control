//! Property-based regression tests encoding invariants from historical bug fixes.
//!
//! Each property generates randomized inputs from a deterministic seed and
//! shrinks failing cases to a minimal counterexample before reporting failure.

use omarchy_audio_service::automation;
use omarchy_audio_service::diagnostics::support_report;
use omarchy_audio_service::file_watch::Watcher;
use omarchy_audio_service::files::{self, FileLock, JsonFile};
use omarchy_audio_service::native::metadata::{Batch, Change};
use omarchy_audio_service::native::{self, Audio, Graph, Identity, Link, MetadataValue, Node};
use omarchy_audio_service::outputs;
use omarchy_audio_service::protocol::{self, MAX_FRAME_BYTES, Request, Response};
use omarchy_audio_service::routing::{self, Direction, Mode};
use omarchy_audio_service::server;
use omarchy_audio_service::service::Service;
use omarchy_audio_service::storage::{self, Kind, Storage};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

// ---------------------------------------------------------------------------
// Zero-dependency seeded PRNG, generators, and counterexample shrinker
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Rng {
    state: u64,
}

impl Rng {
    fn from_seed(seed: u64) -> Self {
        let base = std::env::var("BUG_PROP_SEED")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0x5EED_A0D1_0000_0904);
        Self {
            state: base ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn gen_inclusive(&mut self, low: usize, high: usize) -> usize {
        if high <= low {
            low
        } else {
            low + self.gen_range(high - low + 1)
        }
    }

    fn gen_f64_range(&mut self, low: f64, high: f64) -> f64 {
        let unit = ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64);
        low + unit * (high - low)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.gen_range(items.len())]
    }

    fn gen_hex(&mut self, len: usize, uppercase: bool) -> String {
        let alphabet: &[u8] = if uppercase {
            b"0123456789ABCDEF"
        } else {
            b"0123456789abcdef"
        };
        (0..len)
            .map(|_| alphabet[self.gen_range(alphabet.len())] as char)
            .collect()
    }

    fn gen_ascii_ident(&mut self, min_len: usize, max_len: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_.-:";
        let len = self.gen_inclusive(min_len, max_len);
        (0..len)
            .map(|_| CHARS[self.gen_range(CHARS.len())] as char)
            .collect()
    }

    fn gen_alpha(&mut self, min_len: usize, max_len: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let len = self.gen_inclusive(min_len, max_len);
        (0..len)
            .map(|_| CHARS[self.gen_range(CHARS.len())] as char)
            .collect()
    }

    fn gen_dirty_text(&mut self, max_len: usize) -> String {
        const PIECES: &[&str] = &[
            "a", "B", "7", " ", "  ", "\t", "\n", "\r", "\x00", "\x1b", "\x7f", "\u{200b}",
            "\u{200e}", "\u{200f}", "\u{202a}", "\u{202e}", "\u{2066}", "\u{2069}", "\u{feff}",
            "-", "_", ".", ":", "Audio", "Mic", "é",
        ];
        let count = self.gen_inclusive(0, max_len);
        let mut out = String::new();
        for _ in 0..count {
            out.push_str(PIECES[self.gen_range(PIECES.len())]);
        }
        out
    }

    fn gen_mac_parts(&mut self) -> [u8; 6] {
        let mut bytes = [0u8; 6];
        for byte in &mut bytes {
            *byte = (self.next_u64() & 0xff) as u8;
        }
        bytes
    }

    fn format_mac(&mut self, bytes: [u8; 6], sep: Option<char>, mixed_case: bool) -> String {
        let mut out = String::with_capacity(17);
        for (idx, b) in bytes.iter().enumerate() {
            if idx > 0 {
                if let Some(ch) = sep {
                    out.push(ch);
                }
            }
            let part = if mixed_case && self.gen_bool() {
                format!("{b:02X}")
            } else {
                format!("{b:02x}")
            };
            out.push_str(&part);
        }
        out
    }
}

trait Shrink: Clone + Debug {
    fn shrink(&self) -> Vec<Self>;
}

impl Shrink for bool {
    fn shrink(&self) -> Vec<Self> {
        if *self { vec![false] } else { Vec::new() }
    }
}

impl Shrink for u32 {
    fn shrink(&self) -> Vec<Self> {
        if *self == 0 {
            return Vec::new();
        }
        let mut out = vec![0];
        let half = *self / 2;
        if half > 0 && half < *self {
            out.push(half);
        }
        if *self > 1 {
            out.push(*self - 1);
        }
        out
    }
}

fn shrink_u32_toward(value: u32, min_val: u32) -> Vec<u32> {
    if value <= min_val {
        return Vec::new();
    }
    let mut out = vec![min_val];
    let mid = min_val + (value - min_val) / 2;
    if mid > min_val && mid < value {
        out.push(mid);
    }
    if value > min_val + 1 {
        out.push(value - 1);
    }
    out
}

fn shrink_usize_toward(value: usize, min_val: usize) -> Vec<usize> {
    if value <= min_val {
        return Vec::new();
    }
    let mut out = vec![min_val];
    let mid = min_val + (value - min_val) / 2;
    if mid > min_val && mid < value {
        out.push(mid);
    }
    if value > min_val + 1 {
        out.push(value - 1);
    }
    out
}

fn shrink_nonempty_suffix(
    prefix: &str,
    value: &str,
    suffix: &str,
    min_stem_len: usize,
) -> Vec<String> {
    let Some(rest) = value.strip_prefix(prefix) else {
        return Vec::new();
    };
    let Some(stem) = rest.strip_suffix(suffix) else {
        return Vec::new();
    };
    let chars: Vec<char> = stem.chars().collect();
    let minimal = "a".repeat(min_stem_len);
    if chars.len() <= min_stem_len {
        if stem == minimal {
            return Vec::new();
        }
        return vec![format!("{prefix}{minimal}{suffix}")];
    }
    let mut out = Vec::new();
    if stem != minimal {
        out.push(format!("{prefix}{minimal}{suffix}"));
    }
    let half = (chars.len() / 2).max(min_stem_len);
    if half < chars.len() {
        let shrunk: String = chars[..half].iter().collect();
        out.push(format!("{prefix}{shrunk}{suffix}"));
    }
    let one_less: String = chars[..chars.len() - 1].iter().collect();
    if one_less != minimal && one_less.chars().count() != half {
        out.push(format!("{prefix}{one_less}{suffix}"));
    }
    out
}

fn shrink_hex_fixed(hex: &str) -> Vec<String> {
    let mut out = Vec::new();
    let zeros = "0".repeat(hex.len());
    if hex != zeros {
        out.push(zeros);
    }
    for (idx, byte) in hex.bytes().enumerate() {
        if byte != b'0' {
            let mut next = hex.as_bytes().to_vec();
            next[idx] = b'0';
            if let Ok(s) = String::from_utf8(next) {
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            if out.len() >= 4 {
                break;
            }
        }
    }
    out
}

impl Shrink for usize {
    fn shrink(&self) -> Vec<Self> {
        if *self == 0 {
            return Vec::new();
        }
        let mut out = vec![0];
        let half = *self / 2;
        if half > 0 && half < *self {
            out.push(half);
        }
        if *self > 1 {
            out.push(*self - 1);
        }
        out
    }
}

impl Shrink for i32 {
    fn shrink(&self) -> Vec<Self> {
        if *self == 0 {
            return Vec::new();
        }
        let mut out = vec![0];
        if *self < 0 {
            out.push(self.saturating_neg());
        }
        let half = *self / 2;
        if half != 0 && half != *self {
            out.push(half);
        }
        let toward = if *self > 0 { *self - 1 } else { *self + 1 };
        if toward != 0 && toward != half {
            out.push(toward);
        }
        out
    }
}

impl Shrink for String {
    fn shrink(&self) -> Vec<Self> {
        let chars: Vec<char> = self.chars().collect();
        if chars.is_empty() {
            return Vec::new();
        }
        let mut out = vec![String::new()];
        if chars.len() > 1 {
            let mid = chars.len() / 2;
            out.push(chars[..mid].iter().collect());
            out.push(chars[mid..].iter().collect());
            for i in 0..chars.len().min(8) {
                let mut dropped = chars.clone();
                dropped.remove(i);
                out.push(dropped.into_iter().collect());
            }
        }
        out
    }
}

impl<T: Shrink> Shrink for Vec<T> {
    fn shrink(&self) -> Vec<Self> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut out = vec![Vec::new()];
        if self.len() > 1 {
            let mid = self.len() / 2;
            out.push(self[..mid].to_vec());
            out.push(self[mid..].to_vec());
        }
        for i in 0..self.len().min(12) {
            let mut dropped = self.clone();
            dropped.remove(i);
            out.push(dropped);
        }
        for i in 0..self.len().min(6) {
            for smaller in self[i].shrink().into_iter().take(3) {
                let mut mutated = self.clone();
                mutated[i] = smaller;
                out.push(mutated);
            }
        }
        out
    }
}

impl<A: Shrink, B: Shrink> Shrink for (A, B) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for a in self.0.shrink() {
            out.push((a, self.1.clone()));
        }
        for b in self.1.shrink() {
            out.push((self.0.clone(), b));
        }
        out
    }
}

fn shrink_counterexample<T: Shrink>(
    initial: T,
    initial_err: String,
    mut predicate: impl FnMut(&T) -> Result<(), String>,
) -> (T, String, usize) {
    let mut best = initial;
    let mut best_err = initial_err;
    let mut steps = 0usize;
    const MAX_SHRINK_STEPS: usize = 128;

    while steps < MAX_SHRINK_STEPS {
        let mut improved = false;
        for candidate in best.shrink() {
            if let Err(err) = predicate(&candidate) {
                best = candidate;
                best_err = err;
                steps += 1;
                improved = true;
                break;
            }
        }
        if !improved {
            break;
        }
    }
    (best, best_err, steps)
}

fn check_property<T: Shrink>(
    name: &str,
    seed: u64,
    cases: usize,
    mut generator: impl FnMut(&mut Rng) -> T,
    mut predicate: impl FnMut(&T) -> Result<(), String>,
) {
    let mut rng = Rng::from_seed(seed);
    for case_idx in 0..cases {
        let input = generator(&mut rng);
        if let Err(err) = predicate(&input) {
            let (minimal, minimal_err, steps) =
                shrink_counterexample(input.clone(), err, predicate);
            panic!(
                "Property `{name}` failed at case {case_idx}/{cases} (seed={seed:#x}, shrink_steps={steps})\n\
                 Error: {minimal_err}\n\
                 Minimal counterexample: {minimal:?}\n\
                 Original failing input: {input:?}"
            );
        }
    }
}

async fn check_async_property<T, F, Fut>(
    name: &str,
    seed: u64,
    cases: usize,
    mut generator: impl FnMut(&mut Rng) -> T,
    mut predicate: F,
) where
    T: Shrink,
    F: FnMut(&T) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut rng = Rng::from_seed(seed);
    for case_idx in 0..cases {
        let input = generator(&mut rng);
        if let Err(err) = predicate(&input).await {
            let mut best = input.clone();
            let mut best_err = err;
            let mut steps = 0usize;
            while steps < 64 {
                let mut improved = false;
                for candidate in best.shrink() {
                    if let Err(cand_err) = predicate(&candidate).await {
                        best = candidate;
                        best_err = cand_err;
                        steps += 1;
                        improved = true;
                        break;
                    }
                }
                if !improved {
                    break;
                }
            }
            panic!(
                "Async property `{name}` failed at case {case_idx}/{cases} (seed={seed:#x}, shrink_steps={steps})\n\
                 Error: {best_err}\n\
                 Minimal counterexample: {best:?}\n\
                 Original failing input: {input:?}"
            );
        }
    }
}

fn contains_forbidden_identifier_char(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{0}'..='\u{1f}'
                | '\u{7f}'..='\u{9f}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
    })
}

fn contains_forbidden_control_or_bidi(text: &str) -> bool {
    text.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{feff}'
            )
    })
}

fn make_graph(generation: &str) -> Graph {
    let mut graph = Graph {
        connected: true,
        ready: true,
        generation: generation.into(),
        ..Graph::default()
    };
    graph.metadata_ids.insert("default".into(), 100);
    graph
}

fn make_node(id: u32, serial: &str, name: &str, media_class: &str, state: &str) -> Node {
    Node {
        id,
        serial: serial.into(),
        name: name.into(),
        state: state.into(),
        properties: BTreeMap::from([("media.class".into(), media_class.into())]),
        audio: Audio {
            muted: Some(false),
            volumes: vec![0.5, 0.5],
            channels: vec![3, 4],
        },
    }
}

fn set_metadata(graph: &mut Graph, subject: u32, key: &str, value: &str, type_: &str) {
    graph.metadata.entry("default".into()).or_default().insert(
        format!("{subject}:{key}"),
        MetadataValue {
            subject,
            key: key.into(),
            type_: type_.into(),
            value: value.into(),
        },
    );
}

// ---------------------------------------------------------------------------
// 1. Shrinker self-check
// ---------------------------------------------------------------------------

#[test]
fn prop_shrinker_minimizes_counterexamples() {
    let mut rng = Rng::from_seed(0x01);
    for _ in 0..64 {
        let len = rng.gen_inclusive(4, 24);
        let mut values: Vec<i32> = (0..len).map(|_| rng.gen_inclusive(0, 100) as i32).collect();
        let pivot = rng.gen_range(len);
        values[pivot] = rng.gen_inclusive(50, 200) as i32;
        let text = format!("prefix-{}-suffix", rng.gen_alpha(4, 12));
        let input = (values, text);

        let (shrunk, _err, steps) =
            shrink_counterexample(input, "contains >= 50".into(), |(v, _s)| {
                if v.iter().any(|&x| x >= 50) {
                    Err("contains >= 50".into())
                } else {
                    Ok(())
                }
            });
        assert!(steps > 0, "shrinker must make progress");
        assert_eq!(shrunk.0, vec![50], "vector should shrink to minimal [50]");
        assert_eq!(
            shrunk.1, "",
            "irrelevant string component should shrink to empty"
        );
    }

    // Verify domain-preserving shrinkers actually make progress without leaving domain.
    let node_state = (
        "alsa_output.longsink".to_owned(),
        "alsa_output.othercfg".to_owned(),
        true,
        true,
    );
    let (ns_min, _, ns_steps) = shrink_counterexample(node_state, "fail".into(), |c| {
        assert!(c.0.starts_with("alsa_output.") && c.0.len() > "alsa_output.".len());
        assert!(c.1.starts_with("alsa_output.") && c.1.len() > "alsa_output.".len());
        Err("always".into())
    });
    assert!(ns_steps > 0 && ns_min.0 == "alsa_output.a" && !ns_min.2 && !ns_min.3);

    let rb = RollbackCase {
        mutation: 3,
        before_val: "{\"name\":\"old_abcdef\"}".into(),
        after_val: "{\"name\":\"new_ghijkl\"}".into(),
        third_val: "{\"name\":\"ext_mnopqr\"}".into(),
        target_id: 77,
    };
    let (rb_min, _, rb_steps) = shrink_counterexample(rb, "fail".into(), |c| {
        assert!(c.target_id >= 20 && c.before_val != c.after_val && c.third_val != c.after_val);
        Err("always".into())
    });
    assert!(rb_steps > 0 && rb_min.target_id == 20 && rb_min.mutation == 0);

    let watch = WatchCase {
        op: 2,
        filename: "store-longname.json".into(),
    };
    let (w_min, _, w_steps) = shrink_counterexample(watch, "fail".into(), |c| {
        assert!(c.filename.starts_with("store-") && c.filename.ends_with(".json"));
        Err("always".into())
    });
    assert!(w_steps > 0 && w_min.op == 0 && w_min.filename == "store-a.json");

    let ident = IdentityCase {
        connected: false,
        ready: false,
        same_gen: false,
        node_present: false,
        same_serial: false,
        empty_serial: true,
        node_id: 420,
    };
    let (id_min, _, id_steps) = shrink_counterexample(ident, "fail".into(), |c| {
        assert!(c.node_id >= 1);
        if !c.connected || c.empty_serial {
            Err("invalid".into())
        } else {
            Ok(())
        }
    });
    assert!(id_steps > 0 && id_min.node_id == 1 && !id_min.connected && !id_min.empty_serial);

    let jf = JsonFileCase {
        kind: 5,
        future_ver: 99,
    };
    let (jf_min, _, jf_steps) = shrink_counterexample(jf, "fail".into(), |c| {
        assert!(c.future_ver >= 2);
        Err("always".into())
    });
    assert!(jf_steps > 0 && jf_min.kind == 0 && jf_min.future_ver == 2);
}

// ---------------------------------------------------------------------------
// 2. Scene normalization: output mutes stripped, "off" profiles dropped,
//    input mutes fail closed, ports independent of device volumes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SceneCase {
    name: String,
    devices: Vec<(String, String, f64, f64, u8)>, // (name, dir, vol, bal, mute_kind)
    ports: Vec<(String, String, String)>,         // (endpoint, value, dir)
    profiles: Vec<(String, String)>,              // (card, profile)
}

impl Shrink for SceneCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for n in shrink_nonempty_suffix("Scene ", &self.name, "", 1) {
            out.push(Self {
                name: n,
                ..self.clone()
            });
        }
        for d in self.devices.shrink() {
            out.push(Self {
                devices: d,
                ..self.clone()
            });
        }
        for p in self.ports.shrink() {
            out.push(Self {
                ports: p,
                ..self.clone()
            });
        }
        if !self.profiles.is_empty() {
            out.push(Self {
                profiles: Vec::new(),
                ..self.clone()
            });
            if self.profiles.len() > 1 {
                let mid = self.profiles.len() / 2;
                out.push(Self {
                    profiles: self.profiles[..mid].to_vec(),
                    ..self.clone()
                });
                out.push(Self {
                    profiles: self.profiles[mid..].to_vec(),
                    ..self.clone()
                });
            }
            for i in 0..self.profiles.len().min(10) {
                let mut dropped = self.profiles.clone();
                dropped.remove(i);
                out.push(Self {
                    profiles: dropped,
                    ..self.clone()
                });
            }
            for i in 0..self.profiles.len().min(6) {
                let (card, prof) = &self.profiles[i];
                for c in shrink_nonempty_suffix("card_", card, "", 1) {
                    let mut mutated = self.profiles.clone();
                    mutated[i] = (c, prof.clone());
                    out.push(Self {
                        profiles: mutated,
                        ..self.clone()
                    });
                }
                for p in shrink_nonempty_suffix("HiFi-", prof, "", 1) {
                    let mut mutated = self.profiles.clone();
                    mutated[i] = (card.clone(), p);
                    out.push(Self {
                        profiles: mutated,
                        ..self.clone()
                    });
                }
            }
        }
        out
    }
}

impl Shrink for (String, String, f64, f64, u8) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.2 != 0.0 {
            out.push((self.0.clone(), self.1.clone(), 0.0, self.3, self.4));
        }
        if self.3 != 0.0 {
            out.push((self.0.clone(), self.1.clone(), self.2, 0.0, self.4));
        }
        if self.4 > 0 {
            out.push((self.0.clone(), self.1.clone(), self.2, self.3, 0));
            if self.4 > 1 {
                out.push((self.0.clone(), self.1.clone(), self.2, self.3, self.4 - 1));
            }
        }
        for dname in shrink_nonempty_suffix("alsa_", &self.0, "", 1) {
            out.push((dname, self.1.clone(), self.2, self.3, self.4));
        }
        out
    }
}

impl Shrink for (String, String, String) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for ep in shrink_nonempty_suffix("ep_", &self.0, "", 1) {
            out.push((ep, self.1.clone(), self.2.clone()));
        }
        for val in shrink_nonempty_suffix("port-", &self.1, "", 1) {
            out.push((self.0.clone(), val, self.2.clone()));
        }
        out
    }
}

#[test]
fn prop_scene_strips_output_mutes_and_off_profiles_while_failing_closed_on_inputs() {
    check_property(
        "scene_normalization_invariants",
        0x02,
        256,
        |rng| {
            let name = if rng.gen_range(10) == 0 {
                rng.gen_dirty_text(12)
            } else {
                format!("Scene {}", rng.gen_alpha(1, 20))
            };
            let n_dev = rng.gen_inclusive(0, 12);
            let mut devices = Vec::with_capacity(n_dev);
            for i in 0..n_dev {
                let dname = if rng.gen_range(6) == 0 {
                    format!("dev_{}", i % 2)
                } else {
                    format!("alsa_{}_{}", i, rng.gen_ascii_ident(2, 12))
                };
                let dir = (*rng.pick(&["output", "input", "invalid"])).to_owned();
                let vol = rng.gen_f64_range(-1.0, 3.0);
                let bal = rng.gen_f64_range(-2.5, 2.5);
                let mute_kind = rng.gen_range(6) as u8;
                devices.push((dname, dir, vol, bal, mute_kind));
            }
            let n_ports = rng.gen_inclusive(0, 10);
            let mut ports = Vec::with_capacity(n_ports);
            for i in 0..n_ports {
                ports.push((
                    format!("ep_{i}_{}", rng.gen_ascii_ident(2, 8)),
                    format!("port-{}", rng.gen_ascii_ident(2, 8)),
                    (*rng.pick(&["output", "input", "bogus"])).to_owned(),
                ));
            }
            let n_profiles = rng.gen_inclusive(0, 10);
            let mut profiles = Vec::with_capacity(n_profiles);
            for i in 0..n_profiles {
                let prof = if rng.gen_range(3) == 0 {
                    "off".to_owned()
                } else {
                    format!("HiFi-{}", rng.gen_ascii_ident(2, 8))
                };
                profiles.push((format!("card_{i}"), prof));
            }
            SceneCase {
                name,
                devices,
                ports,
                profiles,
            }
        },
        |case| {
            let mut raw_devices = Vec::new();
            let mut last_input_explicit_unmuted: BTreeMap<String, bool> = BTreeMap::new();
            for (name, dir, vol, bal, mute_kind) in &case.devices {
                let mut obj = Map::new();
                obj.insert("name".into(), json!(name));
                obj.insert("direction".into(), json!(dir));
                obj.insert("volume".into(), json!(vol));
                obj.insert("balance".into(), json!(bal));
                match mute_kind {
                    0 => {
                        obj.insert("muted".into(), json!(false));
                    }
                    1 => {
                        obj.insert("muted".into(), json!(true));
                    }
                    2 => {} // omitted
                    3 => {
                        obj.insert("muted".into(), Value::Null);
                    }
                    4 => {
                        obj.insert("muted".into(), json!("false"));
                    }
                    _ => {
                        obj.insert("muted".into(), json!(0));
                    }
                }
                if dir == "input" && !storage::identifier(&json!(name), 160).is_empty() {
                    last_input_explicit_unmuted.insert(name.clone(), *mute_kind == 0);
                }
                raw_devices.push(Value::Object(obj));
            }
            let raw_ports: Vec<Value> = case
                .ports
                .iter()
                .map(|(ep, val, dir)| json!({"endpoint": ep, "value": val, "direction": dir}))
                .collect();
            let raw_profiles: Vec<Value> = case
                .profiles
                .iter()
                .map(|(card, prof)| json!({"card": card, "profile": prof}))
                .collect();
            let raw = json!({
                "name": case.name,
                "devices": raw_devices,
                "ports": raw_ports,
                "profiles": raw_profiles,
            });

            let cleaned_name = storage::label(&json!(case.name), 48);
            let normalized = storage::normalize_scene(&raw);
            if cleaned_name.is_empty() {
                if normalized.is_some() {
                    return Err("empty cleaned scene name must return None".into());
                }
                return Ok(());
            }
            let scene = normalized.ok_or("valid scene name returned None")?;
            if scene["name"] != cleaned_name {
                return Err(format!("scene name mismatch: {:?}", scene["name"]));
            }
            if contains_forbidden_control_or_bidi(scene["name"].as_str().unwrap_or("")) {
                return Err("normalized scene name retained control/bidi chars".into());
            }
            for dev in scene["devices"].as_array().ok_or("devices not array")? {
                let dir = dev["direction"].as_str().ok_or("missing dir")?;
                let muted = dev["muted"].as_bool().ok_or("missing muted")?;
                let vol = dev["volume"].as_f64().ok_or("missing vol")?;
                let bal = dev["balance"].as_f64().ok_or("missing bal")?;
                if !(0.0..=1.5).contains(&vol) {
                    return Err(format!("volume out of bounds: {vol}"));
                }
                if !(-1.0..=1.0).contains(&bal) {
                    return Err(format!("balance out of bounds: {bal}"));
                }
                if dir == "output" && muted {
                    return Err("output device kept muted=true in normalized scene".into());
                }
                if dir == "input" {
                    let dname = dev["name"].as_str().unwrap();
                    let expected_unmuted = last_input_explicit_unmuted
                        .get(dname)
                        .copied()
                        .unwrap_or(false);
                    if muted == expected_unmuted {
                        return Err(format!(
                            "input mute fail-closed violated for {dname}: got {muted}, expected {}",
                            !expected_unmuted
                        ));
                    }
                }
            }
            for prof in scene["profiles"].as_array().ok_or("profiles not array")? {
                if prof["profile"] == "off" {
                    return Err("off profile survived scene normalization".into());
                }
            }
            // Ports with valid direction survive even when devices list is empty.
            let expected_valid_ports: BTreeSet<String> = case
                .ports
                .iter()
                .filter(|(ep, val, dir)| {
                    (dir == "output" || dir == "input")
                        && !storage::identifier(&json!(ep), 160).is_empty()
                        && !storage::identifier(&json!(val), 160).is_empty()
                })
                .map(|(ep, _, dir)| format!("{dir}:{ep}"))
                .collect();
            let got_ports: BTreeSet<String> = scene["ports"]
                .as_array()
                .ok_or("ports not array")?
                .iter()
                .map(|p| {
                    format!(
                        "{}:{}",
                        p["direction"].as_str().unwrap(),
                        p["endpoint"].as_str().unwrap()
                    )
                })
                .collect();
            if got_ports != expected_valid_ports {
                return Err(format!(
                    "port set mismatch: got {got_ports:?}, expected {expected_valid_ports:?}"
                ));
            }
            // Idempotence.
            if storage::normalize_scene(&scene).as_ref() != Some(&scene) {
                return Err("normalize_scene is not idempotent".into());
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 3. Output group identity and rules normalization
// ---------------------------------------------------------------------------

#[test]
fn prop_output_group_identity_and_normalization() {
    check_property(
        "output_group_identity_and_normalization",
        0x03,
        256,
        |rng| {
            let count = rng.gen_inclusive(0, 22);
            let mut entries = Vec::with_capacity(count);
            for i in 0..count {
                let id = match rng.gen_range(5) {
                    0 => rng.gen_hex(16, true),                  // invalid uppercase
                    1 => rng.gen_hex(15, false),                 // too short
                    2 => format!("0123456789abcd{:02x}", i % 3), // deliberate dupes
                    _ => rng.gen_hex(16, false),
                };
                let sink = if rng.gen_range(6) == 0 {
                    format!("omarchy_audio_group_{}", rng.gen_hex(16, false))
                } else {
                    format!("omarchy_audio_group_{id}")
                };
                let name = if rng.gen_range(5) == 0 {
                    format!("Group {}", i % 3)
                } else {
                    format!("Desk {}", rng.gen_alpha(2, 10))
                };
                let mcount = rng.gen_inclusive(0, 10);
                let mut members = Vec::with_capacity(mcount);
                for m in 0..mcount {
                    let member = match rng.gen_range(6) {
                        0 => format!("omarchy_audio_group_{}", rng.gen_hex(16, false)), // recursive
                        1 => "bad member with space".to_owned(),
                        2 => format!("alsa_output.sink_{}", m % 2), // duplicate
                        _ => format!("alsa_output.dev_{}", rng.gen_range(12)),
                    };
                    members.push(member);
                }
                entries.push((id, name, sink, members));
            }
            entries
        },
        |entries| {
            let raw_groups: Vec<Value> = entries
               .iter()
               .map(|(id, name, sink, members)| {
                    json!({"id": id, "name": name, "sink": sink, "members": members})
                })
               .collect();
            let raw = json!({"version": 1, "outputGroups": raw_groups});
            let normalized = storage::normalize(Kind::Rules, &raw);
            let groups = normalized["outputGroups"]
                .as_array()
                .ok_or("outputGroups not array")?;

            if groups.len() > 16 {
                return Err(format!("too many groups: {}", groups.len()));
            }
            let mut seen_ids = BTreeSet::new();
            let mut seen_names = BTreeSet::new();
            let mut seen_combos = BTreeSet::new();
            for group in groups {
                let id = group["id"].as_str().ok_or("missing id")?;
                let name = group["name"].as_str().ok_or("missing name")?;
                let sink = group["sink"].as_str().ok_or("missing sink")?;
                if !storage::group_id(id) {
                    return Err(format!("invalid group id survived: {id}"));
                }
                if !storage::group_sink(sink) || sink != format!("omarchy_audio_group_{id}") {
                    return Err(format!("mismatched group sink: {sink} vs {id}"));
                }
                if !seen_ids.insert(id.to_owned()) {
                    return Err(format!("duplicate group id: {id}"));
                }
                if name.is_empty() || !seen_names.insert(name.to_ascii_lowercase()) {
                    return Err(format!("empty or duplicate group name: {name}"));
                }
                let members: Vec<String> = group["members"]
                    .as_array()
                    .ok_or("members not array")?
                    .iter()
                    .map(|m| m.as_str().unwrap_or("").to_owned())
                    .collect();
                if !(2..=8).contains(&members.len()) {
                    return Err(format!("member count out of range: {}", members.len()));
                }
                let mut sorted = members.clone();
                sorted.sort();
                sorted.dedup();
                if sorted != members {
                    return Err("members must be sorted and deduplicated".into());
                }
                if members
                    .iter()
                    .any(|m| !storage::group_member(m) || storage::group_sink(m))
                {
                    return Err(format!("invalid or recursive group member: {members:?}"));
                }
                if !seen_combos.insert(members) {
                    return Err("duplicate member combination survived".into());
                }
            }
            if storage::normalize(Kind::Rules, &normalized) != normalized {
                return Err("rules normalization not idempotent".into());
            }
            Ok(())
        },
    );
}

impl Shrink for (String, String, String, Vec<String>) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if !self.3.is_empty() {
            out.push((self.0.clone(), self.1.clone(), self.2.clone(), Vec::new()));
            if self.3.len() > 1 {
                let mid = self.3.len() / 2;
                out.push((
                    self.0.clone(),
                    self.1.clone(),
                    self.2.clone(),
                    self.3[..mid].to_vec(),
                ));
                out.push((
                    self.0.clone(),
                    self.1.clone(),
                    self.2.clone(),
                    self.3[mid..].to_vec(),
                ));
            }
            for i in 0..self.3.len().min(10) {
                let mut dropped = self.3.clone();
                dropped.remove(i);
                out.push((self.0.clone(), self.1.clone(), self.2.clone(), dropped));
            }
            for i in 0..self.3.len().min(6) {
                let member = &self.3[i];
                let shrunk_members = if member.starts_with("alsa_output.dev_") {
                    shrink_nonempty_suffix("alsa_output.dev_", member, "", 1)
                } else if member.starts_with("alsa_output.sink_") {
                    shrink_nonempty_suffix("alsa_output.sink_", member, "", 1)
                } else if let Some(hex) = member.strip_prefix("omarchy_audio_group_") {
                    shrink_hex_fixed(hex)
                        .into_iter()
                        .map(|h| format!("omarchy_audio_group_{h}"))
                        .collect()
                } else {
                    Vec::new()
                };
                for m in shrunk_members.into_iter().take(3) {
                    let mut mutated = self.3.clone();
                    mutated[i] = m;
                    out.push((self.0.clone(), self.1.clone(), self.2.clone(), mutated));
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 4. Pending default routes lifecycle and automation planning
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RuleOp {
    Set(String, bool, String), // app, is_recording, target
    Delete(String, bool),      // app, is_recording
}

impl Shrink for RuleOp {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        match self {
            RuleOp::Set(app, rec, target) => {
                if *rec {
                    out.push(RuleOp::Set(app.clone(), false, target.clone()));
                }
                if app != "Firefox" {
                    out.push(RuleOp::Set("Firefox".into(), *rec, target.clone()));
                }
                if target != "alsa_output.speakers" {
                    out.push(RuleOp::Set(
                        app.clone(),
                        *rec,
                        "alsa_output.speakers".into(),
                    ));
                }
            }
            RuleOp::Delete(app, rec) => {
                if *rec {
                    out.push(RuleOp::Delete(app.clone(), false));
                }
                if app != "Firefox" {
                    out.push(RuleOp::Delete("Firefox".into(), *rec));
                }
            }
        }
        out
    }
}

#[test]
fn prop_pending_default_routes_lifecycle_and_planning() {
    check_property(
        "pending_default_routes_lifecycle_and_planning",
        0x04,
        256,
        |rng| {
            let apps = ["Firefox", "VLC", "Spotify", "OBS", "Discord", "Zoom"];
            let targets = [
                "alsa_output.speakers",
                "alsa_output.headphones",
                "alsa_input.mic",
            ];
            let n = rng.gen_inclusive(1, 20);
            (0..n)
                .map(|_| {
                    let app = (*rng.pick(&apps)).to_owned();
                    let rec = rng.gen_bool();
                    if rng.gen_bool() {
                        RuleOp::Set(app, rec, (*rng.pick(&targets)).to_owned())
                    } else {
                        RuleOp::Delete(app, rec)
                    }
                })
                .collect::<Vec<_>>()
        },
        |ops| {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let storage = Storage {
                directory: dir.path().into(),
            };
            let mut model_rules: BTreeMap<(String, String), String> = BTreeMap::new();
            let mut model_pending: BTreeSet<(String, String)> = BTreeSet::new();

            for (idx, op) in ops.iter().enumerate() {
                match op {
                    RuleOp::Set(app, rec, target) => {
                        let direction = if *rec { "recording" } else { "playback" };
                        let req = Request {
                            version: 1,
                            id: format!("op-{idx}"),
                            method: "rules.set_app".into(),
                            params: json!({"app": app, "direction": direction, "target": target}),
                        };
                        storage.handle(&req).map_err(|e| e.message)?;
                        let key = (direction.to_owned(), app.to_ascii_lowercase());
                        model_rules.insert(key.clone(), target.clone());
                        model_pending.remove(&key);
                    }
                    RuleOp::Delete(app, rec) => {
                        let direction = if *rec { "recording" } else { "playback" };
                        let req = Request {
                            version: 1,
                            id: format!("op-{idx}"),
                            method: "rules.delete_app".into(),
                            params: json!({"app": app, "direction": direction}),
                        };
                        storage.handle(&req).map_err(|e| e.message)?;
                        let key = (direction.to_owned(), app.to_ascii_lowercase());
                        if model_rules.remove(&key).is_some() {
                            model_pending.insert(key);
                        }
                    }
                }
            }

            let stored = storage.read(Kind::Rules).map_err(|e| e.message)?;
            let got_pending: BTreeSet<(String, String)> = stored
                .get("pendingDefaultRoutes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|e| {
                    (
                        e["direction"].as_str().unwrap_or("").to_owned(),
                        e["app"].as_str().unwrap_or("").to_owned(),
                    )
                })
                .collect();
            if model_pending.is_empty() && stored.get("pendingDefaultRoutes").is_some() {
                return Err("pendingDefaultRoutes key must be omitted when empty".into());
            }
            if got_pending != model_pending {
                return Err(format!(
                    "pendingDefaultRoutes mismatch: got {got_pending:?}, expected {model_pending:?}"
                ));
            }

            // Build a PipeWire graph with streams for every app in both directions
            // and verify automation::routes plans Override for rules and Default+clear_pending
            // for every pendingDefaultRoutes entry.
            let mut graph = make_graph("gen-pending");
            graph.nodes.insert(
                1,
                make_node(1, "101", "alsa_output.speakers", "Audio/Sink", "Idle"),
            );
            graph.nodes.insert(
                2,
                make_node(2, "102", "alsa_output.headphones", "Audio/Sink", "Idle"),
            );
            graph.nodes.insert(
                3,
                make_node(3, "103", "alsa_input.mic", "Audio/Source", "Idle"),
            );
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": "alsa_output.speakers"}).to_string(),
                "Spa:String:JSON",
            );
            set_metadata(
                &mut graph,
                0,
                "default.audio.source",
                &json!({"name": "alsa_input.mic"}).to_string(),
                "Spa:String:JSON",
            );
            let mut next_id = 10u32;
            for app in ["Firefox", "VLC", "Spotify", "OBS", "Discord", "Zoom"] {
                for (cls, suffix) in [
                    ("Stream/Output/Audio", "play"),
                    ("Stream/Input/Audio", "rec"),
                ] {
                    let mut stream = make_node(
                        next_id,
                        &(next_id + 1000).to_string(),
                        &format!("{app}-{suffix}"),
                        cls,
                        "Running",
                    );
                    stream
                        .properties
                        .insert("application.name".into(), app.into());
                    graph.nodes.insert(next_id, stream);
                    next_id += 1;
                }
            }

            let planned = automation::routes(&graph, &stored);
            for route in &planned {
                if route.set.mode == Mode::Default {
                    let Some((app, dir)) = &route.clear_pending else {
                        return Err("Default planned route missing clear_pending".into());
                    };
                    if !model_pending.contains(&(dir.clone(), app.clone())) {
                        return Err(format!("spurious Default route for {dir}:{app}"));
                    }
                } else if route.clear_pending.is_some() {
                    return Err("Override planned route must not set clear_pending".into());
                }
            }
            for (dir, app) in &model_pending {
                let found = planned.iter().any(|r| {
                    r.set.mode == Mode::Default
                        && r.clear_pending.as_ref() == Some(&(app.clone(), dir.clone()))
                });
                if !found {
                    return Err(format!("missing planned Default route for {dir}:{app}"));
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 5. Bluetooth forget isolation and dependent pending default marking
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ForgetApp {
    app: String,
    is_recording: bool,
}

impl Shrink for ForgetApp {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.is_recording {
            out.push(Self {
                is_recording: false,
                ..self.clone()
            });
        }
        if let Some(prefix) = ["targetapp", "keepapp"]
            .iter()
            .copied()
            .find(|p| self.app.starts_with(p))
        {
            for app in shrink_nonempty_suffix(prefix, &self.app, "", 1) {
                out.push(Self {
                    app,
                    ..self.clone()
                });
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
struct ForgetCase {
    target_mac: [u8; 6],
    bystander_mac: [u8; 6],
    target_apps: Vec<ForgetApp>,
    bystander_apps: Vec<ForgetApp>,
    group_apps: Vec<String>,
}

impl Shrink for ForgetCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for a in self.target_apps.shrink() {
            out.push(Self {
                target_apps: a,
                ..self.clone()
            });
        }
        for b in self.bystander_apps.shrink() {
            out.push(Self {
                bystander_apps: b,
                ..self.clone()
            });
        }
        if !self.group_apps.is_empty() {
            out.push(Self {
                group_apps: Vec::new(),
                ..self.clone()
            });
            if self.group_apps.len() > 1 {
                let mid = self.group_apps.len() / 2;
                out.push(Self {
                    group_apps: self.group_apps[..mid].to_vec(),
                    ..self.clone()
                });
                out.push(Self {
                    group_apps: self.group_apps[mid..].to_vec(),
                    ..self.clone()
                });
            }
            for i in 0..self.group_apps.len().min(12) {
                let mut dropped = self.group_apps.clone();
                dropped.remove(i);
                out.push(Self {
                    group_apps: dropped,
                    ..self.clone()
                });
            }
            for i in 0..self.group_apps.len().min(6) {
                for shrunk in shrink_nonempty_suffix("groupapp", &self.group_apps[i], "", 1) {
                    if !self
                        .group_apps
                        .iter()
                        .enumerate()
                        .any(|(j, existing)| j != i && *existing == shrunk)
                    {
                        let mut mutated = self.group_apps.clone();
                        mutated[i] = shrunk;
                        out.push(Self {
                            group_apps: mutated,
                            ..self.clone()
                        });
                    }
                }
            }
        }
        out
    }
}

#[test]
fn prop_forget_bluetooth_device_isolates_and_marks_pending_defaults() {
    check_property(
        "forget_bluetooth_device_isolation",
        0x05,
        200,
        |rng| {
            let target_mac = rng.gen_mac_parts();
            let mut bystander_mac = rng.gen_mac_parts();
            if bystander_mac == target_mac {
                bystander_mac[5] ^= 0x01;
            }
            let n_t = rng.gen_inclusive(1, 4);
            let n_b = rng.gen_inclusive(1, 4);
            let n_g = rng.gen_inclusive(1, 3);
            ForgetCase {
                target_mac,
                bystander_mac,
                target_apps: (0..n_t)
                    .map(|i| ForgetApp {
                        app: format!("targetapp{i}"),
                        is_recording: rng.gen_bool(),
                    })
                    .collect(),
                bystander_apps: (0..n_b)
                    .map(|i| ForgetApp {
                        app: format!("keepapp{i}"),
                        is_recording: rng.gen_bool(),
                    })
                    .collect(),
                group_apps: (0..n_g).map(|i| format!("groupapp{i}")).collect(),
            }
        },
        |case| {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let storage = Storage {
                directory: dir.path().into(),
            };
            let t_colon = format!(
                "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                case.target_mac[0],
                case.target_mac[1],
                case.target_mac[2],
                case.target_mac[3],
                case.target_mac[4],
                case.target_mac[5]
            );
            let t_under = t_colon.replace(':', "_");
            let b_under = format!(
                "{:02X}_{:02X}_{:02X}_{:02X}_{:02X}_{:02X}",
                case.bystander_mac[0],
                case.bystander_mac[1],
                case.bystander_mac[2],
                case.bystander_mac[3],
                case.bystander_mac[4],
                case.bystander_mac[5]
            );
            let target_out = format!("bluez_output.{t_under}.1");
            let target_in = format!("bluez_input.{t_under}.1");
            let keep_out = format!("bluez_output.{b_under}.1");
            let keep_in = format!("bluez_input.{b_under}.1");
            let doomed_group_sink = "omarchy_audio_group_0123456789abcdef";
            let keep_group_sink = "omarchy_audio_group_fedcba9876543210";

            let mut app_rules = Vec::new();
            for ForgetApp { app, is_recording } in &case.target_apps {
                app_rules.push(json!({
                    "app": app,
                    "direction": if *is_recording { "recording" } else { "playback" },
                    "target": if *is_recording { &target_in } else { &target_out }
                }));
            }
            for ForgetApp { app, is_recording } in &case.bystander_apps {
                app_rules.push(json!({
                    "app": app,
                    "direction": if *is_recording { "recording" } else { "playback" },
                    "target": if *is_recording { &keep_in } else { &keep_out }
                }));
            }
            for app in &case.group_apps {
                app_rules.push(json!({
                    "app": app,
                    "direction": "playback",
                    "target": doomed_group_sink
                }));
            }

            let initial = json!({
                "version": 1,
                "appRules": app_rules,
                "outputGroups": [
                    {
                        "id": "0123456789abcdef",
                        "name": "Doomed Group",
                        "sink": doomed_group_sink,
                        "members": ["alsa_output.speakers", target_out]
                    },
                    {
                        "id": "fedcba9876543210",
                        "name": "Keep Group",
                        "sink": keep_group_sink,
                        "members": ["alsa_output.speakers", keep_out]
                    }
                ],
                "devices": {
                    "aliases": {
                        &target_out: "Target Buds",
                        &keep_out: "Keep Buds",
                        doomed_group_sink: "Doomed Alias"
                    },
                    "favorites": [&target_out, &keep_out, doomed_group_sink],
                    "hidden": [&target_in, &keep_in]
                }
            });
            let path = storage.path(Kind::Rules).map_err(|e| e.message)?;
            files::write_json(&path, &initial, 1024 * 1024).map_err(|e| e.message)?;

            let req = Request {
                version: 1,
                id: "forget".into(),
                method: "devices.forget".into(),
                params: json!({"address": t_colon}),
            };
            storage.handle(&req).map_err(|e| e.message)?;

            let after = storage.read(Kind::Rules).map_err(|e| e.message)?;
            let groups = after["outputGroups"].as_array().ok_or("groups missing")?;
            if groups.len() != 1 || groups[0]["sink"] != keep_group_sink {
                return Err(format!("wrong surviving groups: {groups:?}"));
            }
            let remaining_apps: BTreeSet<String> = after["appRules"]
                .as_array()
                .ok_or("appRules missing")?
                .iter()
                .map(|r| r["app"].as_str().unwrap().to_owned())
                .collect();
            let expected_remaining: BTreeSet<String> =
                case.bystander_apps.iter().map(|f| f.app.clone()).collect();
            if remaining_apps != expected_remaining {
                return Err(format!(
                    "surviving app rules mismatch: got {remaining_apps:?}, expected {expected_remaining:?}"
                ));
            }
            let pending: BTreeSet<(String, String)> = after["pendingDefaultRoutes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    (
                        e["app"].as_str().unwrap().to_owned(),
                        e["direction"].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            for ForgetApp { app, is_recording } in &case.target_apps {
                let dir = if *is_recording {
                    "recording"
                } else {
                    "playback"
                };
                if !pending.contains(&(app.clone(), dir.to_owned())) {
                    return Err(format!("missing pending default for forgotten {app}/{dir}"));
                }
            }
            for app in &case.group_apps {
                if !pending.contains(&(app.clone(), "playback".to_owned())) {
                    return Err(format!(
                        "missing pending default for doomed group app {app}"
                    ));
                }
            }
            let aliases = after["devices"]["aliases"].as_object().ok_or("aliases")?;
            if aliases.contains_key(&target_out)
                || aliases.contains_key(doomed_group_sink)
                || !aliases.contains_key(&keep_out)
            {
                return Err(format!("alias cleanup mismatch: {aliases:?}"));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 6. Preferences Bluetooth LRU eviction, strict MAC validation, and companion
//    top-level field preservation
// ---------------------------------------------------------------------------

#[test]
fn prop_preferences_bluetooth_lru_eviction_and_companion_fields() {
    check_property(
        "preferences_bluetooth_lru_and_companion_fields",
        0x06,
        200,
        |rng| {
            let extra_key = format!("companion_{}", rng.gen_alpha(3, 12));
            let extra_val = rng.gen_alpha(4, 24);
            let total_profiles = rng.gen_inclusive(129, 145);
            let refresh_idx = rng.gen_range(8);
            let bad_mac = match rng.gen_range(4) {
                0 => format!("zz:{}", rng.gen_hex(14, false)),
                1 => format!("not-a-mac-{}", rng.gen_hex(12, false)),
                2 => rng.gen_hex(11, false),
                _ => "aa:bb:cc:dd:ee:ff:00".to_string(),
            };
            let good_sep = *rng.pick(&[Some(':'), Some('-'), Some('_'), None]);
            let good_mac_bytes = rng.gen_mac_parts();
            let good_mac = rng.format_mac(good_mac_bytes, good_sep, true);
            (
                extra_key,
                extra_val,
                total_profiles,
                refresh_idx,
                bad_mac,
                good_mac,
            )
        },
        |(extra_key, extra_val, total_profiles, refresh_idx, bad_mac, good_mac)| {
            // Strict MAC validation rejects junk strings and normalizes valid ones.
            if storage::strict_bluetooth_address(bad_mac).is_some() {
                return Err(format!("bad MAC accepted: {bad_mac}"));
            }
            let Some(norm_good) = storage::strict_bluetooth_address(good_mac) else {
                return Err(format!("valid MAC rejected: {good_mac}"));
            };
            if norm_good.len() != 12
                || !norm_good
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(format!("invalid normalized MAC: {norm_good}"));
            }

            // Companion top-level fields survive normalization and LRU eviction keeps newest 128.
            let mut raw_profiles = Map::new();
            raw_profiles.insert(bad_mac.clone(), json!("a2dp-sink"));
            for i in 0..*total_profiles {
                let mac = format!("aa:bb:cc:dd:{:02x}:{:02x}", i / 256, i % 256);
                raw_profiles.insert(mac, json!(format!("codec-{i}")));
            }
            let raw = json!({
                "version": 1,
                extra_key: {"policy": extra_val, "nested": [1, 2, 3]},
                "defaults": {"output": "speakers", "input": "mic"},
                "bluetoothProfiles": raw_profiles,
            });
            let mut normalized = storage::normalize(Kind::Preferences, &raw);
            if normalized[extra_key] != json!({"policy": extra_val, "nested": [1, 2, 3]}) {
                return Err("companion top-level field was stripped or altered".into());
            }
            let profiles = normalized["bluetoothProfiles"]
                .as_object()
                .ok_or("profiles not object")?;
            if profiles.len() != 128 {
                return Err(format!("expected 128 profiles, got {}", profiles.len()));
            }
            // Oldest entries must be evicted, newest must be kept.
            let evicted = total_profiles - 128;
            for i in 0..evicted {
                let key = format!("aabbccdd{:02x}{:02x}", i / 256, i % 256);
                if profiles.contains_key(&key) {
                    return Err(format!("oldest key {key} was not evicted"));
                }
            }
            let newest = format!(
                "aabbccdd{:02x}{:02x}",
                (total_profiles - 1) / 256,
                (total_profiles - 1) % 256
            );
            if !profiles.contains_key(&newest) {
                return Err(format!("newest key {newest} was evicted"));
            }

            // Re-upserting an existing oldest surviving entry promotes it so next insert doesn't evict it.
            let promoted_idx = evicted + (*refresh_idx).min(10);
            let promoted_mac = format!(
                "AA:BB:CC:DD:{:02X}:{:02X}",
                promoted_idx / 256,
                promoted_idx % 256
            );
            let promoted_key = format!(
                "aabbccdd{:02x}{:02x}",
                promoted_idx / 256,
                promoted_idx % 256
            );
            storage::upsert_bluetooth_profile(&mut normalized, &promoted_mac, "a2dp-ldac")
                .map_err(|e| e.message)?;
            for extra in 0..12 {
                let fresh = format!("11:22:33:44:55:{extra:02x}");
                storage::upsert_bluetooth_profile(&mut normalized, &fresh, "a2dp-aac")
                    .map_err(|e| e.message)?;
            }
            let after = normalized["bluetoothProfiles"].as_object().unwrap();
            if after.len() != 128 {
                return Err("LRU size invariant broken after upsert".into());
            }
            if after.get(&promoted_key).and_then(Value::as_str) != Some("a2dp-ldac") {
                return Err(format!(
                    "promoted MAC {promoted_key} was prematurely evicted"
                ));
            }
            Ok(())
        },
    );
}

impl Shrink for (String, String, usize, usize, String, String) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for total in shrink_usize_toward(self.2, 129) {
            out.push((
                self.0.clone(),
                self.1.clone(),
                total,
                self.3,
                self.4.clone(),
                self.5.clone(),
            ));
        }
        if self.3 > 0 {
            out.push((
                self.0.clone(),
                self.1.clone(),
                self.2,
                0,
                self.4.clone(),
                self.5.clone(),
            ));
        }
        for key in shrink_nonempty_suffix("companion_", &self.0, "", 1) {
            out.push((
                key,
                self.1.clone(),
                self.2,
                self.3,
                self.4.clone(),
                self.5.clone(),
            ));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 7. Rules/Settings/Scenes normalization: unknown keys preserved, unique_last
//    bounds, control/bidi stripping, idempotence
// ---------------------------------------------------------------------------

#[test]
fn prop_rules_normalization_preserves_unknown_keys_and_bounds() {
    check_property(
        "rules_normalization_unknown_keys_and_bounds",
        0x07,
        256,
        |rng| {
            let extra_key = format!("ext_{}", rng.gen_alpha(3, 10));
            let rule_count = rng.gen_inclusive(65, 90);
            let dirty = rng.gen_dirty_text(30);
            (extra_key, rule_count, dirty)
        },
        |(extra_key, rule_count, dirty)| {
            // Label and identifier must never retain control or bidi characters.
            let cleaned_label = storage::label(&json!(dirty), 80);
            if contains_forbidden_control_or_bidi(&cleaned_label)
                || cleaned_label.chars().count() > 80
            {
                return Err(format!("dirty label escaped sanitizer: {cleaned_label:?}"));
            }
            let cleaned_id = storage::identifier(&json!(dirty), 160);
            if !cleaned_id.is_empty()
                && (contains_forbidden_identifier_char(&cleaned_id) || cleaned_id != *dirty)
            {
                return Err(format!(
                    "identifier mutated or kept bad chars: {cleaned_id:?}"
                ));
            }

            let raw_rules: Vec<Value> = (0..*rule_count)
               .map(|i| json!({"app": format!("app-{i}"), "direction": "playback", "target": "speakers"}))
               .collect();
            let raw = json!({
                "version": 1,
                extra_key: "preserved-value",
                "appRules": raw_rules,
                "devices": {
                    "favorites": (0..*rule_count).map(|i| format!("sink-{i}")).collect::<Vec<_>>(),
                    "hidden": []
                }
            });
            let normalized = storage::normalize(Kind::Rules, &raw);
            if normalized[extra_key] != "preserved-value" {
                return Err("unknown top-level key dropped in Kind::Rules".into());
            }
            let rules = normalized["appRules"].as_array().ok_or("appRules")?;
            if rules.len() != 64 {
                return Err(format!("expected 64 appRules, got {}", rules.len()));
            }
            // unique_last keeps the LAST 64 rules, never dropping the newest!
            let newest = format!("app-{}", rule_count - 1);
            if rules.last().and_then(|r| r["app"].as_str()) != Some(newest.as_str()) {
                return Err(format!("newest rule {newest} was evicted"));
            }
            let favs = normalized["devices"]["favorites"]
                .as_array()
                .ok_or("favorites")?;
            if favs.len() != 64
                || favs.last().and_then(Value::as_str)
                    != Some(format!("sink-{}", rule_count - 1).as_str())
            {
                return Err("favorites did not retain latest 64 entries".into());
            }
            if storage::normalize(Kind::Rules, &normalized) != normalized {
                return Err("Kind::Rules normalize is not idempotent".into());
            }
            Ok(())
        },
    );
}

impl Shrink for (String, usize, String) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for d in self.2.shrink() {
            out.push((self.0.clone(), self.1, d));
        }
        for count in shrink_usize_toward(self.1, 65) {
            out.push((self.0.clone(), count, self.2.clone()));
        }
        for key in shrink_nonempty_suffix("ext_", &self.0, "", 1) {
            out.push((key, self.1, self.2.clone()));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 8. Routing ignores level-meter taps while rejecting real multi-target routes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MonitorTapCase {
    is_recording: bool,
    real_targets: usize,
    monitor_taps: usize,
    inactive_links: usize,
    monitor_marker: usize,
}

impl Shrink for MonitorTapCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.monitor_taps > 0 {
            out.push(Self {
                monitor_taps: self.monitor_taps - 1,
                ..self.clone()
            });
        }
        if self.inactive_links > 0 {
            out.push(Self {
                inactive_links: self.inactive_links - 1,
                ..self.clone()
            });
        }
        if self.real_targets > 0 {
            out.push(Self {
                real_targets: self.real_targets - 1,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_routing_ignores_level_meter_taps_but_rejects_real_multi_target() {
    check_property(
        "routing_ignores_level_meter_taps",
        0x08,
        256,
        |rng| MonitorTapCase {
            is_recording: rng.gen_bool(),
            real_targets: rng.gen_inclusive(0, 3),
            monitor_taps: rng.gen_inclusive(0, 4),
            inactive_links: rng.gen_inclusive(0, 3),
            monitor_marker: rng.gen_range(3),
        },
        |case| {
            let mut graph = make_graph("gen-taps");
            let direction = if case.is_recording {
                Direction::Recording
            } else {
                Direction::Playback
            };
            let stream_class = if case.is_recording {
                "Stream/Input/Audio"
            } else {
                "Stream/Output/Audio"
            };
            let endpoint_class = if case.is_recording {
                "Audio/Source"
            } else {
                "Audio/Sink"
            };

            graph.nodes.insert(
                1,
                make_node(1, "101", "app_stream", stream_class, "Running"),
            );

            let mut next_node = 10u32;
            let mut next_link = 100u32;

            for i in 0..case.real_targets {
                let id = next_node;
                next_node += 1;
                graph.nodes.insert(
                    id,
                    make_node(
                        id,
                        &(200 + i).to_string(),
                        &format!("endpoint_{i}"),
                        endpoint_class,
                        "Idle",
                    ),
                );
                let (out_id, in_id) = if case.is_recording { (id, 1) } else { (1, id) };
                graph.links.insert(
                    next_link,
                    Link {
                        id: next_link,
                        output_node: out_id,
                        input_node: in_id,
                        state: if i % 2 == 0 { "Active" } else { "Paused" }.into(),
                    },
                );
                next_link += 1;
            }

            // Attach level-meter taps only on playback output_node=1 -> tap input_node.
            for t in 0..case.monitor_taps {
                let id = next_node;
                next_node += 1;
                let mut tap = make_node(
                    id,
                    &(500 + t).to_string(),
                    &format!("quickshell_meter_{t}"),
                    "Stream/Input/Audio",
                    "Running",
                );
                match (case.monitor_marker + t) % 3 {
                    0 => {
                        tap.properties
                            .insert("stream.monitor".into(), "true".into());
                    }
                    1 => {
                        tap.properties.insert("stream.monitor".into(), "1".into());
                    }
                    _ => {
                        tap.properties
                            .insert("media.category".into(), "Monitor".into());
                    }
                }
                if routing::stream_direction(&tap).is_some() {
                    return Err("monitor tap must never be classified as a recording stream".into());
                }
                graph.nodes.insert(id, tap);
                if !case.is_recording {
                    graph.links.insert(
                        next_link,
                        Link {
                            id: next_link,
                            output_node: 1,
                            input_node: id,
                            state: "Active".into(),
                        },
                    );
                    next_link += 1;
                }
            }

            // Inactive/Error links must never create ambiguous targets.
            for e in 0..case.inactive_links {
                let id = next_node;
                next_node += 1;
                graph.nodes.insert(
                    id,
                    make_node(
                        id,
                        &(700 + e).to_string(),
                        &format!("dead_ep_{e}"),
                        endpoint_class,
                        "Idle",
                    ),
                );
                let (out_id, in_id) = if case.is_recording { (id, 1) } else { (1, id) };
                graph.links.insert(
                    next_link,
                    Link {
                        id: next_link,
                        output_node: out_id,
                        input_node: in_id,
                        state: "Error".into(),
                    },
                );
                next_link += 1;
            }

            let resolved = routing::target(&graph, &graph.nodes[&1], direction);
            match case.real_targets {
                0 => {
                    if !matches!(resolved, Ok(None)) {
                        return Err(format!("expected Ok(None), got {resolved:?}"));
                    }
                }
                1 => {
                    let node = resolved
                        .map_err(|e| format!("single target + taps failed: {}", e.message))?
                        .ok_or("single target returned None")?;
                    if node.id != 10 {
                        return Err(format!("expected target id 10, got {}", node.id));
                    }
                }
                _ => {
                    let Err(err) = resolved else {
                        return Err("multi-target stream must return Err(unsupported)".into());
                    };
                    if err.code != "unsupported" {
                        return Err(format!("expected unsupported, got {}", err.code));
                    }
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 9. Routing and automation wait for node state details + configured vs
//    effective default names
// ---------------------------------------------------------------------------

#[test]
fn prop_routing_and_automation_wait_for_node_state() {
    check_property(
        "routing_and_automation_wait_for_node_state",
        0x09,
        256,
        |rng| {
            let eff_sink = format!("alsa_output.{}", rng.gen_alpha(3, 10));
            let cfg_sink = format!("alsa_output.{}", rng.gen_alpha(3, 10));
            let stream_ready = rng.gen_bool();
            let sink_ready = rng.gen_bool();
            (eff_sink, cfg_sink, stream_ready, sink_ready)
        },
        |(eff_sink, cfg_sink, stream_ready, sink_ready)| {
            let mut graph = make_graph("gen-state");
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": eff_sink}).to_string(),
                "Spa:String:JSON",
            );
            set_metadata(
                &mut graph,
                0,
                "default.configured.audio.sink",
                &json!({"name": cfg_sink}).to_string(),
                "Spa:String:JSON",
            );
            if routing::default_name(&graph, Direction::Playback).as_deref()
                != Some(eff_sink.as_str())
            {
                return Err("effective default_name mismatch".into());
            }
            if routing::configured_default_name(&graph, Direction::Playback).as_deref()
                != Some(cfg_sink.as_str())
            {
                return Err("configured_default_name mismatch".into());
            }

            let rules = json!({
                "appRules": [{"app": "player", "direction": "playback", "target": eff_sink}],
                "outputGroups": []
            });
            let mut stream = make_node(
                2,
                "202",
                "player",
                "Stream/Output/Audio",
                if *stream_ready { "Running" } else { "" },
            );
            stream
                .properties
                .insert("application.name".into(), "Player".into());
            let sink = make_node(
                1,
                "101",
                eff_sink,
                "Audio/Sink",
                if *sink_ready { "Idle" } else { "" },
            );
            graph.nodes.insert(1, sink);
            graph.nodes.insert(2, stream);

            if !*stream_ready && routing::stream_direction(&graph.nodes[&2]).is_some() {
                return Err("unbound stream with empty state was classified".into());
            }
            if !*sink_ready && routing::endpoint_direction(&graph.nodes[&1]).is_some() {
                return Err("unbound sink with empty state was classified".into());
            }

            let sig_before = automation::signature(&graph, &rules);
            let planned = automation::routes(&graph, &rules);
            if *stream_ready && *sink_ready {
                if planned.len() != 1 {
                    return Err(format!(
                        "expected 1 route when both ready, got {}",
                        planned.len()
                    ));
                }
            } else {
                if !planned.is_empty() {
                    return Err("planned route before node state populated".into());
                }
                // Populating node state must change signature so automation wakes up.
                graph.nodes.get_mut(&1).unwrap().state = "Idle".into();
                graph.nodes.get_mut(&2).unwrap().state = "Running".into();
                let sig_after = automation::signature(&graph, &rules);
                if sig_before == sig_after {
                    return Err(
                        "automation::signature did not change when node state populated".into(),
                    );
                }
            }
            Ok(())
        },
    );
}

impl Shrink for (String, String, bool, bool) {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for eff in shrink_nonempty_suffix("alsa_output.", &self.0, "", 1) {
            out.push((eff, self.1.clone(), self.2, self.3));
        }
        for cfg in shrink_nonempty_suffix("alsa_output.", &self.1, "", 1) {
            out.push((self.0.clone(), cfg, self.2, self.3));
        }
        if self.2 {
            out.push((self.0.clone(), self.1.clone(), false, self.3));
        }
        if self.3 {
            out.push((self.0.clone(), self.1.clone(), self.2, false));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 10. Automation group_signature tracks orphan usage and slave stream links
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct GroupSigCase {
    gid: String,
    change_kind: usize,
}

impl Shrink for GroupSigCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for gid in shrink_hex_fixed(&self.gid) {
            out.push(Self {
                gid,
                ..self.clone()
            });
        }
        for change_kind in shrink_usize_toward(self.change_kind, 0) {
            out.push(Self {
                change_kind,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_automation_group_signature_tracks_orphan_usage_and_slave_streams() {
    check_property(
        "automation_group_signature_sensitivity",
        0x0A,
        256,
        |rng| GroupSigCase {
            gid: rng.gen_hex(16, false),
            change_kind: rng.gen_range(4),
        },
        |case| {
            let gid = &case.gid;
            let change_kind = case.change_kind;
            let group_sink = format!("omarchy_audio_group_{gid}");
            let slave_name = format!("output.{group_sink}");
            let mut graph = make_graph("gen-group-sig");
            graph
                .nodes
                .insert(1, make_node(1, "101", &group_sink, "Audio/Sink", "Idle"));
            graph.nodes.insert(
                2,
                make_node(2, "102", "alsa_output.a", "Audio/Sink", "Idle"),
            );
            graph.nodes.insert(
                3,
                make_node(3, "103", "alsa_output.b", "Audio/Sink", "Idle"),
            );
            graph.nodes.insert(
                4,
                make_node(4, "104", "firefox", "Stream/Output/Audio", "Running"),
            );
            let rules = json!({"outputGroups": []});
            let before = automation::group_signature(&graph, &rules);

            match change_kind {
                0 => {
                    // Orphan group becomes default sink.
                    set_metadata(
                        &mut graph,
                        0,
                        "default.audio.sink",
                        &json!({"name": group_sink}).to_string(),
                        "Spa:String:JSON",
                    );
                }
                1 => {
                    // Consumer app links to orphan group sink.
                    graph.links.insert(
                        50,
                        Link {
                            id: 50,
                            output_node: 4,
                            input_node: 1,
                            state: "Active".into(),
                        },
                    );
                }
                2 => {
                    // Combine-sink slave playback stream appears.
                    graph.nodes.insert(
                        5,
                        make_node(5, "105", &slave_name, "Stream/Output/Audio", "Running"),
                    );
                }
                _ => {
                    // Combine-sink slave stream changes target link.
                    graph.nodes.insert(
                        5,
                        make_node(5, "105", &slave_name, "Stream/Output/Audio", "Running"),
                    );
                    let with_slave = automation::group_signature(&graph, &rules);
                    graph.links.insert(
                        51,
                        Link {
                            id: 51,
                            output_node: 5,
                            input_node: 2,
                            state: "Active".into(),
                        },
                    );
                    let after_link = automation::group_signature(&graph, &rules);
                    if with_slave == after_link {
                        return Err("group_signature missed slave stream target link change".into());
                    }
                    return Ok(());
                }
            }
            let after = automation::group_signature(&graph, &rules);
            if before == after {
                return Err(format!(
                    "group_signature failed to detect change_kind={change_kind}"
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 11. Master targets: pinned streams, filtered playback, peak-tap exclusion,
//     and sink-monitor capture exclusion
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MasterGraphCase {
    default_out_muted: bool,
    pinned_out_muted: bool,
    default_in_muted: bool,
    pinned_in_muted: bool,
    has_pinned_playback: bool,
    playback_via_filter: bool,
    has_peak_tap: bool,
    has_pinned_recording: bool,
    has_visualizer_sink_capture: bool,
    has_monitor_source_capture: bool,
}

impl Shrink for MasterGraphCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.has_peak_tap {
            out.push(Self {
                has_peak_tap: false,
                ..self.clone()
            });
        }
        if self.has_visualizer_sink_capture {
            out.push(Self {
                has_visualizer_sink_capture: false,
                ..self.clone()
            });
        }
        if self.has_monitor_source_capture {
            out.push(Self {
                has_monitor_source_capture: false,
                ..self.clone()
            });
        }
        if self.playback_via_filter {
            out.push(Self {
                playback_via_filter: false,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_master_targets_covers_pinned_and_filtered_streams() {
    check_property(
        "master_targets_pinned_filtered_and_monitor_exclusion",
        0x0B,
        256,
        |rng| MasterGraphCase {
            default_out_muted: rng.gen_bool(),
            pinned_out_muted: rng.gen_bool(),
            default_in_muted: rng.gen_bool(),
            pinned_in_muted: rng.gen_bool(),
            has_pinned_playback: rng.gen_bool(),
            playback_via_filter: rng.gen_bool(),
            has_peak_tap: rng.gen_bool(),
            has_pinned_recording: rng.gen_bool(),
            has_visualizer_sink_capture: rng.gen_bool(),
            has_monitor_source_capture: rng.gen_bool(),
        },
        |case| {
            let mut graph = make_graph("gen-master");
            let mut def_out = make_node(1, "101", "alsa_output.default", "Audio/Sink", "Idle");
            def_out.audio.muted = Some(case.default_out_muted);
            let mut pin_out = make_node(2, "102", "alsa_output.pinned", "Audio/Sink", "Idle");
            pin_out.audio.muted = Some(case.pinned_out_muted);
            let mut def_in = make_node(3, "103", "alsa_input.default", "Audio/Source", "Idle");
            def_in.audio.muted = Some(case.default_in_muted);
            let mut pin_in = make_node(4, "104", "alsa_input.pinned", "Audio/Source", "Idle");
            pin_in.audio.muted = Some(case.pinned_in_muted);
            graph.nodes.insert(1, def_out);
            graph.nodes.insert(2, pin_out);
            graph.nodes.insert(3, def_in);
            graph.nodes.insert(4, pin_in);
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": "alsa_output.default"}).to_string(),
                "Spa:String:JSON",
            );
            set_metadata(
                &mut graph,
                0,
                "default.audio.source",
                &json!({"name": "alsa_input.default"}).to_string(),
                "Spa:String:JSON",
            );

            let mut link_id = 100u32;
            if case.has_pinned_playback {
                graph.nodes.insert(
                    10,
                    make_node(10, "110", "music_app", "Stream/Output/Audio", "Running"),
                );
                if case.playback_via_filter {
                    graph.nodes.insert(
                        11,
                        make_node(11, "111", "eq_filter", "Audio/Filter", "Running"),
                    );
                    graph.links.insert(
                        link_id,
                        Link {
                            id: link_id,
                            output_node: 10,
                            input_node: 11,
                            state: "Active".into(),
                        },
                    );
                    link_id += 1;
                    graph.links.insert(
                        link_id,
                        Link {
                            id: link_id,
                            output_node: 11,
                            input_node: 2,
                            state: "Active".into(),
                        },
                    );
                    link_id += 1;
                } else {
                    graph.links.insert(
                        link_id,
                        Link {
                            id: link_id,
                            output_node: 10,
                            input_node: 2,
                            state: "Active".into(),
                        },
                    );
                    link_id += 1;
                }
                if case.has_peak_tap {
                    let mut tap = make_node(12, "112", "peak_tap", "Stream/Input/Audio", "Running");
                    tap.properties
                        .insert("stream.monitor".into(), "true".into());
                    graph.nodes.insert(12, tap);
                    graph.links.insert(
                        link_id,
                        Link {
                            id: link_id,
                            output_node: 10,
                            input_node: 12,
                            state: "Active".into(),
                        },
                    );
                    link_id += 1;
                }
            }

            if case.has_pinned_recording {
                graph.nodes.insert(
                    20,
                    make_node(20, "120", "call_app", "Stream/Input/Audio", "Running"),
                );
                graph.links.insert(
                    link_id,
                    Link {
                        id: link_id,
                        output_node: 4,
                        input_node: 20,
                        state: "Active".into(),
                    },
                );
                link_id += 1;
            }

            if case.has_visualizer_sink_capture {
                let mut cava = make_node(21, "121", "cava", "Stream/Input/Audio", "Running");
                cava.properties
                    .insert("stream.capture.sink".into(), "true".into());
                graph.nodes.insert(21, cava);
            }

            if case.has_monitor_source_capture {
                graph.nodes.insert(
                    22,
                    make_node(
                        22,
                        "122",
                        "alsa_output.default.monitor",
                        "Audio/Source",
                        "Running",
                    ),
                );
                graph.nodes.insert(
                    23,
                    make_node(
                        23,
                        "123",
                        "screen_recorder",
                        "Stream/Input/Audio",
                        "Running",
                    ),
                );
                graph.links.insert(
                    link_id,
                    Link {
                        id: link_id,
                        output_node: 22,
                        input_node: 23,
                        state: "Active".into(),
                    },
                );
            }

            let targets = outputs::master_targets(&graph);
            let snap = outputs::master_snapshot(&graph);

            if !targets.outputs.contains_key(&1) {
                return Err("default output missing from master_targets".into());
            }
            if targets.outputs.contains_key(&2) != case.has_pinned_playback {
                return Err("pinned output inclusion mismatch".into());
            }
            if targets.outputs.contains_key(&10) {
                return Err(
                    "resolved playback stream should control its sink, not fallback to stream"
                        .into(),
                );
            }
            if !targets.inputs.contains_key(&3) {
                return Err("default input missing from master_targets".into());
            }
            if targets.inputs.contains_key(&4) != case.has_pinned_recording {
                return Err("pinned recording source inclusion mismatch".into());
            }
            if targets.inputs.contains_key(&21) || targets.inputs.contains_key(&23) {
                return Err("visualizer or monitor capture leaked into master inputs".into());
            }
            if targets.recording_active != case.has_pinned_recording {
                return Err(format!(
                    "recording_active mismatch: got {}, expected {}",
                    targets.recording_active, case.has_pinned_recording
                ));
            }
            let expected_recording_muted = if case.has_pinned_recording {
                case.pinned_in_muted
            } else {
                case.default_in_muted
            };
            if targets.recording_muted != expected_recording_muted {
                return Err("recording_muted mismatch".into());
            }
            let expected_audible = !case.default_out_muted
                || (case.has_pinned_playback && !case.pinned_out_muted)
                || !case.default_in_muted
                || (case.has_pinned_recording && !case.pinned_in_muted);
            if snap["anyAudible"] != json!(expected_audible) {
                return Err(format!(
                    "anyAudible mismatch: got {}, expected {expected_audible}",
                    snap["anyAudible"]
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 12. Master targets unmutable fallback, unresolved branches, and unknown
//     idle mute
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct UnmutableCase {
    is_recording: bool,
    unresolved_branch: bool,
    endpoint_muted: Option<bool>,
    stream_muted: Option<bool>,
}

impl Shrink for UnmutableCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.is_recording {
            out.push(Self {
                is_recording: false,
                ..self.clone()
            });
        }
        if self.unresolved_branch {
            out.push(Self {
                unresolved_branch: false,
                ..self.clone()
            });
        }
        let next_opt = |opt: Option<bool>| match opt {
            Some(true) => vec![Some(false), None],
            Some(false) => vec![None],
            None => Vec::new(),
        };
        for em in next_opt(self.endpoint_muted) {
            out.push(Self {
                endpoint_muted: em,
                ..self.clone()
            });
        }
        for sm in next_opt(self.stream_muted) {
            out.push(Self {
                stream_muted: sm,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_master_targets_unmutable_fallback_and_unknown_mute() {
    check_property(
        "master_targets_unmutable_fallback",
        0x0C,
        256,
        |rng| {
            let opt_bool = |r: &mut Rng| match r.gen_range(3) {
                0 => None,
                1 => Some(false),
                _ => Some(true),
            };
            UnmutableCase {
                is_recording: rng.gen_bool(),
                unresolved_branch: rng.gen_bool(),
                endpoint_muted: opt_bool(rng),
                stream_muted: opt_bool(rng),
            }
        },
        |case| {
            let mut graph = make_graph("gen-unmutable");
            // Idle default sink with unknown mute must NEVER pin anyAudible to true.
            let mut idle_def = make_node(1, "101", "alsa_output.idle", "Audio/Sink", "Idle");
            idle_def.audio.muted = None;
            graph.nodes.insert(1, idle_def);
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": "alsa_output.idle"}).to_string(),
                "Spa:String:JSON",
            );
            let idle_targets = outputs::master_targets(&graph);
            if !idle_targets.default_output_unmutable {
                return Err(
                    "idle default sink with muted=None must set default_output_unmutable".into(),
                );
            }
            if outputs::master_snapshot(&graph)["anyAudible"] != json!(false) {
                return Err(
                    "idle default sink with muted=None must not report anyAudible=true".into(),
                );
            }

            if case.is_recording {
                let mut src = make_node(10, "110", "alsa_input.mic", "Audio/Source", "Running");
                src.audio.muted = case.endpoint_muted;
                let mut rec = make_node(11, "111", "recorder", "Stream/Input/Audio", "Running");
                rec.audio.muted = case.stream_muted;
                graph.nodes.insert(10, src);
                graph.nodes.insert(11, rec);
                graph.links.insert(
                    100,
                    Link {
                        id: 100,
                        output_node: 10,
                        input_node: 11,
                        state: "Active".into(),
                    },
                );
                if case.unresolved_branch {
                    graph.nodes.insert(
                        12,
                        make_node(12, "112", "mystery_dsp", "Audio/Filter", "Running"),
                    );
                    graph.links.insert(
                        101,
                        Link {
                            id: 101,
                            output_node: 12,
                            input_node: 11,
                            state: "Active".into(),
                        },
                    );
                }
                let t = outputs::master_targets(&graph);
                let needs_stream = case.unresolved_branch || case.endpoint_muted.is_none();
                if needs_stream {
                    match case.stream_muted {
                        Some(_) => {
                            if !t.inputs.contains_key(&11) || t.unmutable_inputs {
                                return Err(
                                    "muteable recording stream must enter inputs fallback".into()
                                );
                            }
                        }
                        None => {
                            if !t.unmutable_inputs || !t.unsupported(false) {
                                return Err(
                                    "unmuteable recording fallback must flag unmutable_inputs"
                                        .into(),
                                );
                            }
                        }
                    }
                } else if t.inputs.contains_key(&11) {
                    return Err(
                        "resolved muteable source must not pull recording stream into inputs"
                            .into(),
                    );
                }
            } else {
                let mut sink = make_node(20, "120", "alsa_output.dac", "Audio/Sink", "Running");
                sink.audio.muted = case.endpoint_muted;
                let mut play = make_node(21, "121", "player", "Stream/Output/Audio", "Running");
                play.audio.muted = case.stream_muted;
                graph.nodes.insert(20, sink);
                graph.nodes.insert(21, play);
                graph.links.insert(
                    200,
                    Link {
                        id: 200,
                        output_node: 21,
                        input_node: 20,
                        state: "Active".into(),
                    },
                );
                if case.unresolved_branch {
                    graph.nodes.insert(
                        22,
                        make_node(22, "122", "dangling_filter", "Audio/Filter", "Running"),
                    );
                    graph.links.insert(
                        201,
                        Link {
                            id: 201,
                            output_node: 21,
                            input_node: 22,
                            state: "Active".into(),
                        },
                    );
                }
                let t = outputs::master_targets(&graph);
                let needs_stream = case.unresolved_branch || case.endpoint_muted.is_none();
                if needs_stream {
                    match case.stream_muted {
                        Some(_) => {
                            if !t.outputs.contains_key(&21) || t.unmutable_outputs {
                                return Err(
                                    "muteable playback stream must enter outputs fallback".into()
                                );
                            }
                        }
                        None => {
                            if !t.unmutable_outputs || !t.unsupported(true) {
                                return Err(
                                    "unmuteable playback fallback must flag unmutable_outputs"
                                        .into(),
                                );
                            }
                        }
                    }
                } else if t.outputs.contains_key(&21) {
                    return Err(
                        "resolved muteable sink must not pull playback stream into outputs".into(),
                    );
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 13. Metadata batch rollback: vanished target allowed, reused target ID
//     rejected, concurrent third-party write never overwritten
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RollbackCase {
    mutation: usize, // 0=target_vanished, 1=target_id_reused, 2=concurrent_write, 3=normal
    before_val: String,
    after_val: String,
    third_val: String,
    target_id: u32,
}

impl Shrink for RollbackCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for m in shrink_usize_toward(self.mutation, 0) {
            out.push(Self {
                mutation: m,
                ..self.clone()
            });
        }
        for tid in shrink_u32_toward(self.target_id, 20) {
            out.push(Self {
                target_id: tid,
                ..self.clone()
            });
        }
        for before in shrink_nonempty_suffix("{\"name\":\"old_", &self.before_val, "\"}", 1) {
            if before != self.after_val {
                out.push(Self {
                    before_val: before,
                    ..self.clone()
                });
            }
        }
        for after in shrink_nonempty_suffix("{\"name\":\"new_", &self.after_val, "\"}", 1) {
            if after != self.before_val && after != self.third_val {
                out.push(Self {
                    after_val: after,
                    ..self.clone()
                });
            }
        }
        for third in shrink_nonempty_suffix("{\"name\":\"ext_", &self.third_val, "\"}", 1) {
            if third != self.after_val {
                out.push(Self {
                    third_val: third,
                    ..self.clone()
                });
            }
        }
        out
    }
}

#[test]
fn prop_metadata_batch_rollback_vanished_vs_reused_target() {
    check_property(
        "metadata_batch_rollback_target_semantics",
        0x0D,
        256,
        |rng| RollbackCase {
            mutation: rng.gen_range(4),
            before_val: format!("{{\"name\":\"old_{}\"}}", rng.gen_alpha(2, 8)),
            after_val: format!("{{\"name\":\"new_{}\"}}", rng.gen_alpha(2, 8)),
            third_val: format!("{{\"name\":\"ext_{}\"}}", rng.gen_alpha(2, 8)),
            target_id: rng.gen_inclusive(20, 90) as u32,
        },
        |case| {
            let mut graph = make_graph("gen-meta");
            graph.nodes.insert(
                10,
                make_node(10, "1010", "app_stream", "Stream/Output/Audio", "Running"),
            );
            graph.nodes.insert(
                case.target_id,
                make_node(
                    case.target_id,
                    "2020",
                    "alsa_output.target",
                    "Audio/Sink",
                    "Idle",
                ),
            );
            let before_meta = MetadataValue {
                subject: 10,
                key: "target.object".into(),
                type_: "Spa:String".into(),
                value: case.before_val.clone(),
            };
            let after_meta = MetadataValue {
                subject: 10,
                key: "target.object".into(),
                type_: "Spa:String".into(),
                value: case.after_val.clone(),
            };
            set_metadata(
                &mut graph,
                10,
                "target.object",
                &case.after_val,
                "Spa:String",
            );

            let batch = Batch {
                generation: "gen-meta".into(),
                changes: vec![Change {
                    store: "default",
                    id: 100,
                    subject: 10,
                    key: "target.object".into(),
                    before: Some(before_meta.clone()),
                    after: Some(after_meta),
                }],
                nodes: vec![Identity {
                    generation: "gen-meta".into(),
                    id: 10,
                    serial: "1010".into(),
                }],
                target_nodes: vec![Identity {
                    generation: "gen-meta".into(),
                    id: case.target_id,
                    serial: "2020".into(),
                }],
                checks: Vec::new(),
            };

            match case.mutation {
                0 => {
                    // Vanished target device must still allow rollback!
                    graph.nodes.remove(&case.target_id);
                    let rb = batch
                        .rollback(&graph)
                        .map_err(|e| format!("vanished target blocked rollback: {}", e.message))?;
                    if !rb.target_nodes.is_empty() {
                        return Err("rollback batch did not clear target_nodes".into());
                    }
                    if rb.changes[0].after != Some(before_meta) {
                        return Err("rollback did not restore original metadata".into());
                    }
                }
                1 => {
                    // Target ID reused by a different serial MUST fail rollback!
                    graph.nodes.get_mut(&case.target_id).unwrap().serial = "9999".into();
                    let Err(err) = batch.rollback(&graph) else {
                        return Err("reused target ID with new serial must reject rollback".into());
                    };
                    if err.code != "stale_node" {
                        return Err(format!("expected stale_node, got {}", err.code));
                    }
                }
                2 => {
                    // Concurrent third-party write must never be overwritten by rollback.
                    set_metadata(
                        &mut graph,
                        10,
                        "target.object",
                        &case.third_val,
                        "Spa:String",
                    );
                    let Err(err) = batch.rollback(&graph) else {
                        return Err("concurrent metadata write was rolled back".into());
                    };
                    if err.outcome != "unknown" {
                        return Err(format!("expected unknown outcome, got {}", err.outcome));
                    }
                }
                _ => {
                    if !batch.confirmed(&graph) {
                        return Err("matching graph should confirm batch".into());
                    }
                    let rb = batch.rollback(&graph).map_err(|e| e.message)?;
                    if rb.changes[0].after != Some(before_meta) {
                        return Err("normal rollback did not restore before value".into());
                    }
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 14. Support report PII, MAC/EUI-64, UUID, IPv4/IPv6, mDNS, home-path
//     redaction
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RedactionCase {
    user: String,
    short_host: String,
    domain: String,
    other_home_user: String,
    uuid: String,
    mac6: String,
    eui64: String,
    compact12: String,
    ipv4: String,
    ipv6: String,
    mdns: String,
    raw_node: String,
}

impl Shrink for RedactionCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for user in shrink_nonempty_suffix("usr", &self.user, "", 2) {
            out.push(Self {
                user,
                ..self.clone()
            });
        }
        for short_host in shrink_nonempty_suffix("hst", &self.short_host, "", 2) {
            out.push(Self {
                short_host,
                ..self.clone()
            });
        }
        for domain in shrink_nonempty_suffix("", &self.domain, ".corp.example", 2) {
            out.push(Self {
                domain,
                ..self.clone()
            });
        }
        for other_home_user in shrink_nonempty_suffix("other", &self.other_home_user, "", 2) {
            out.push(Self {
                other_home_user,
                ..self.clone()
            });
        }
        for mdns in shrink_nonempty_suffix("studio-", &self.mdns, ".local", 2) {
            out.push(Self {
                mdns,
                ..self.clone()
            });
        }
        for raw_node in shrink_nonempty_suffix("alsa_output.raw_", &self.raw_node, "", 2) {
            out.push(Self {
                raw_node,
                ..self.clone()
            });
        }
        let min_uuid = "00000000-0000-0000-0000-000000000001";
        if self.uuid != min_uuid {
            out.push(Self {
                uuid: min_uuid.into(),
                ..self.clone()
            });
        }
        let min_mac6 = "00:00:00:00:00:01";
        if self.mac6 != min_mac6 {
            out.push(Self {
                mac6: min_mac6.into(),
                ..self.clone()
            });
        }
        let min_eui64 = "00:00:00:00:00:00:00:01";
        if self.eui64 != min_eui64 {
            out.push(Self {
                eui64: min_eui64.into(),
                ..self.clone()
            });
        }
        let min_compact12 = "000000000001";
        if self.compact12 != min_compact12 {
            out.push(Self {
                compact12: min_compact12.into(),
                ..self.clone()
            });
        }
        let min_ipv4 = "10.0.0.1";
        if self.ipv4 != min_ipv4 {
            out.push(Self {
                ipv4: min_ipv4.into(),
                ..self.clone()
            });
        }
        let min_ipv6 = "fe80::0001:0001%wlan0";
        if self.ipv6 != min_ipv6 {
            out.push(Self {
                ipv6: min_ipv6.into(),
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_support_report_pii_and_network_redaction() {
    check_property(
        "support_report_pii_redaction",
        0x0E,
        256,
        |rng| {
            let user = format!("usr{}", rng.gen_alpha(4, 9));
            let short_host = format!("hst{}", rng.gen_alpha(4, 9));
            let domain = format!("{}.corp.example", rng.gen_alpha(3, 6));
            let other_home_user = format!("other{}", rng.gen_alpha(3, 7));
            let uuid = format!(
                "{}-{}-{}-{}-{}",
                rng.gen_hex(8, false),
                rng.gen_hex(4, false),
                rng.gen_hex(4, false),
                rng.gen_hex(4, false),
                rng.gen_hex(12, false)
            );
            let sep = *rng.pick(&[':', '-', '_']);
            let mac6_bytes = rng.gen_mac_parts();
            let mac6 = rng.format_mac(mac6_bytes, Some(sep), true);
            let eui_bytes = rng.gen_mac_parts();
            let eui64 = format!(
                "{}:{}:{}",
                rng.format_mac(eui_bytes, Some(':'), false),
                rng.gen_hex(2, true),
                rng.gen_hex(2, false)
            );
            let compact12 = rng.gen_hex(12, false);
            let ipv4 = format!(
                "{}.{}.{}.{}",
                rng.gen_inclusive(10, 223),
                rng.gen_inclusive(0, 255),
                rng.gen_inclusive(0, 255),
                rng.gen_inclusive(1, 254)
            );
            let ipv6 = format!(
                "fe80::{}:{}%wlan0",
                rng.gen_hex(4, false),
                rng.gen_hex(4, false)
            );
            let mdns = format!("studio-{}.local", rng.gen_alpha(4, 8).to_ascii_lowercase());
            let raw_node = format!("alsa_output.raw_{}", rng.gen_alpha(5, 10));
            RedactionCase {
                user,
                short_host,
                domain,
                other_home_user,
                uuid,
                mac6,
                eui64,
                compact12,
                ipv4,
                ipv6,
                mdns,
                raw_node,
            }
        },
        |case| {
            let fqdn = format!("{}.{}", case.short_host, case.domain);
            let mixed_user = case.user.to_ascii_uppercase();
            let mixed_host = case.short_host.to_ascii_uppercase();
            let snapshot = json!({
                "devices": [
                    {
                        "name": case.raw_node,
                        "label": format!("{mixed_user} on {mixed_host} ({})", case.eui64),
                        "direction": "output",
                        "channels": 2,
                        "state": "Running"
                    }
                ],
                "routes": [
                    {
                        "direction": "playback",
                        "labels": [
                            format!("{} {} {} {}", case.user, case.mac6, case.compact12, case.uuid),
                            format!("raop://{} [{}] {} /home/{}/rec\u{202e}\n",
                                case.ipv4, case.ipv6, case.mdns, case.other_home_user)
                        ]
                    }
                ],
                "warnings": [format!("host={fqdn} path=/home/{}/cfg", case.other_home_user)],
                "logs": "SECRET_UNSELECTED_LOGS_12345",
                "media.title": "SECRET_MEDIA_TITLE_98765"
            });

            let report = support_report(&snapshot, &case.user, &fqdn);
            let report_lower = report.to_ascii_lowercase();

            for forbidden in [
                case.user.as_str(),
                case.short_host.as_str(),
                fqdn.as_str(),
                case.other_home_user.as_str(),
                case.uuid.as_str(),
                case.mac6.as_str(),
                case.eui64.as_str(),
                case.compact12.as_str(),
                case.ipv4.as_str(),
                case.ipv6.as_str(),
                case.mdns.as_str(),
                case.raw_node.as_str(),
                "SECRET_UNSELECTED_LOGS_12345",
                "SECRET_MEDIA_TITLE_98765",
            ] {
                if report_lower.contains(&forbidden.to_ascii_lowercase()) {
                    return Err(format!(
                        "support report leaked forbidden secret `{forbidden}` in:\n{report}"
                    ));
                }
            }
            for line in report.lines() {
                if contains_forbidden_control_or_bidi(line) {
                    return Err(format!(
                        "support report line contains control/bidi: {line:?}"
                    ));
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 15. Rust FileLock symlinked parent directory & leaf safety
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct LockSafetyCase {
    via_symlink_parent: bool,
    dir_mode: u32,
    leaf_kind: usize, // 0=regular_new, 1=symlink_leaf, 2=fifo_leaf, 3=hardlink_leaf
    lock_name: String,
}

impl Shrink for LockSafetyCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.via_symlink_parent {
            out.push(Self {
                via_symlink_parent: false,
                ..self.clone()
            });
        }
        for lk in shrink_usize_toward(self.leaf_kind, 0) {
            out.push(Self {
                leaf_kind: lk,
                ..self.clone()
            });
        }
        for name in shrink_nonempty_suffix("lck-", &self.lock_name, ".lock", 1) {
            out.push(Self {
                lock_name: name,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_rust_file_lock_symlink_parent_and_leaf_safety() {
    check_property(
        "rust_file_lock_symlink_parent_and_leaf_safety",
        0x0F,
        200,
        |rng| LockSafetyCase {
            via_symlink_parent: rng.gen_bool(),
            dir_mode: *rng.pick(&[0o700, 0o750, 0o755, 0o770, 0o775, 0o777, 0o1777]),
            leaf_kind: rng.gen_range(4),
            lock_name: format!("lck-{}.lock", rng.gen_alpha(2, 8)),
        },
        |case| {
            let root = tempfile::tempdir().map_err(|e| e.to_string())?;
            let real_dir = root.path().join("real");
            fs::create_dir(&real_dir).map_err(|e| e.to_string())?;
            fs::set_permissions(&real_dir, fs::Permissions::from_mode(case.dir_mode))
                .map_err(|e| e.to_string())?;

            let lock_dir = if case.via_symlink_parent {
                let link_dir = root.path().join("linked");
                symlink(&real_dir, &link_dir).map_err(|e| e.to_string())?;
                link_dir
            } else {
                real_dir.clone()
            };

            let lock_path = lock_dir.join(&case.lock_name);
            let real_lock_path = real_dir.join(&case.lock_name);
            let decoy = root.path().join("decoy");

            match case.leaf_kind {
                0 => {}
                1 => {
                    symlink(&decoy, &real_lock_path).map_err(|e| e.to_string())?;
                }
                2 => {
                    let status = std::process::Command::new("mkfifo")
                        .arg(&real_lock_path)
                        .status()
                        .map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err("mkfifo failed".into());
                    }
                }
                _ => {
                    fs::write(&decoy, b"untouched").map_err(|e| e.to_string())?;
                    fs::hard_link(&decoy, &real_lock_path).map_err(|e| e.to_string())?;
                }
            }

            let dir_safe = (case.dir_mode & 0o022) == 0;
            let expected_ok = dir_safe && case.leaf_kind == 0;
            let result = FileLock::acquire(&lock_path);

            // Restore permissions before tempdir drops.
            let _ = fs::set_permissions(&real_dir, fs::Permissions::from_mode(0o700));

            match (expected_ok, result) {
                (true, Ok(_guard)) => {
                    let mode = fs::symlink_metadata(&real_lock_path)
                        .map_err(|e| e.to_string())?
                        .permissions()
                        .mode()
                        & 0o777;
                    if mode != 0o600 {
                        return Err(format!("lock file mode should be 0600, got {mode:o}"));
                    }
                }
                (true, Err(err)) => {
                    return Err(format!(
                        "safe lock rejected (symlink_parent={}, mode={:o}): {}",
                        case.via_symlink_parent, case.dir_mode, err.message
                    ));
                }
                (false, Ok(_)) => {
                    return Err(format!(
                        "unsafe lock accepted (mode={:o}, leaf_kind={})",
                        case.dir_mode, case.leaf_kind
                    ));
                }
                (false, Err(_)) => {
                    if case.leaf_kind == 1 && decoy.exists() {
                        return Err("symlink lock created target decoy file".into());
                    }
                    if case.leaf_kind == 3
                        && fs::read(&decoy).map_err(|e| e.to_string())? != b"untouched"
                    {
                        return Err("hardlink lock modified decoy content".into());
                    }
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 16. File watcher detects rename-away (IN_MOVED_FROM), atomic replace, and
//     symlink-parent retargeting
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct WatchCase {
    op: usize, // 0=atomic_replace, 1=rename_away, 2=retarget_symlink_parent
    filename: String,
}

impl Shrink for WatchCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for op in shrink_usize_toward(self.op, 0) {
            out.push(Self { op, ..self.clone() });
        }
        for filename in shrink_nonempty_suffix("store-", &self.filename, ".json", 1) {
            out.push(Self {
                filename,
                ..self.clone()
            });
        }
        out
    }
}

#[tokio::test]
async fn prop_file_watcher_detects_rename_away_atomic_replace_and_symlink_retarget() {
    check_async_property(
        "file_watcher_rename_and_symlink_retarget",
        0x10,
        200,
        |rng| WatchCase {
            op: rng.gen_range(3),
            filename: format!("store-{}.json", rng.gen_alpha(2, 8)),
        },
        |case| {
            let case = case.clone();
            async move {
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                match case.op {
                    0 => {
                        let path = dir.path().join(&case.filename);
                        let watcher =
                            Watcher::new(std::slice::from_ref(&path)).map_err(|e| e.to_string())?;
                        let tmp = dir.path().join(".tmp");
                        fs::write(&tmp, b"{\"version\":1}\n").map_err(|e| e.to_string())?;
                        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
                        tokio::time::timeout(Duration::from_secs(1), watcher.changed())
                            .await
                            .map_err(|_| "atomic replace timed out".to_owned())?
                            .map_err(|e| format!("atomic replace errored: {e}"))?;
                    }
                    1 => {
                        let path = dir.path().join(&case.filename);
                        fs::write(&path, b"{\"version\":1}\n").map_err(|e| e.to_string())?;
                        let watcher =
                            Watcher::new(std::slice::from_ref(&path)).map_err(|e| e.to_string())?;
                        let backup = dir.path().join("moved.backup");
                        fs::rename(&path, &backup).map_err(|e| e.to_string())?;
                        tokio::time::timeout(Duration::from_secs(1), watcher.changed())
                            .await
                            .map_err(|_| "rename-away (IN_MOVED_FROM) timed out".to_owned())?
                            .map_err(|e| format!("rename-away errored: {e}"))?;
                    }
                    _ => {
                        let target_a = dir.path().join("target_a");
                        let target_b = dir.path().join("target_b");
                        fs::create_dir(&target_a).map_err(|e| e.to_string())?;
                        fs::create_dir(&target_b).map_err(|e| e.to_string())?;
                        let link = dir.path().join("omarchy");
                        symlink(&target_a, &link).map_err(|e| e.to_string())?;
                        let path = link.join(&case.filename);
                        let watcher =
                            Watcher::new(std::slice::from_ref(&path)).map_err(|e| e.to_string())?;
                        let next_link = dir.path().join("omarchy.next");
                        symlink(&target_b, &next_link).map_err(|e| e.to_string())?;
                        fs::rename(&next_link, &link).map_err(|e| e.to_string())?;
                        let result =
                            tokio::time::timeout(Duration::from_secs(1), watcher.changed())
                                .await
                                .map_err(|_| "symlink parent retarget timed out".to_owned())?;
                        if result.is_ok() {
                            return Err(
                                "symlink retarget must return Err to trigger watch rebuild".into(),
                            );
                        }
                    }
                }
                Ok(())
            }
        },
    )
    .await;
}

// ---------------------------------------------------------------------------
// 17. Server handshake, EOF draining of dispatched replies, and ASCII/bounded
//     frame encoding invariants
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ServerCase {
    pipelined_healths: usize,
    unicode_payload: String,
    send_malformed: bool,
    malformed_kind: usize,
}

impl Shrink for ServerCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.pipelined_healths > 1 {
            out.push(Self {
                pipelined_healths: self.pipelined_healths - 1,
                ..self.clone()
            });
        }
        if self.send_malformed {
            out.push(Self {
                send_malformed: false,
                ..self.clone()
            });
        }
        for s in self.unicode_payload.shrink() {
            out.push(Self {
                unicode_payload: s,
                ..self.clone()
            });
        }
        out
    }
}

#[tokio::test]
async fn prop_server_handshake_eof_drain_and_bounded_frames() {
    check_async_property(
        "server_handshake_eof_drain_and_bounded_frames",
        0x11,
        200,
        |rng| ServerCase {
            pipelined_healths: rng.gen_inclusive(1, 8),
            unicode_payload: format!(
                "{}🎧日本語{}",
                rng.gen_alpha(1, 10),
                rng.gen_dirty_text(6)
            ),
            send_malformed: rng.gen_bool(),
            malformed_kind: rng.gen_range(4),
        },
        |case| {
            let case = case.clone();
            async move {
                // protocol::encode must always emit pure ASCII and round-trip Unicode losslessly.
                let payload = json!({"label": case.unicode_payload});
                let encoded = protocol::encode(&payload).map_err(|e| e.message)?;
                if !encoded.is_ascii() {
                    return Err("protocol::encode emitted non-ASCII frame".into());
                }
                let decoded: Value =
                    serde_json::from_str(&encoded).map_err(|e| e.to_string())?;
                if decoded != payload {
                    return Err("protocol::encode did not round-trip Unicode payload".into());
                }

                // Server must negotiate hello, drain every pipelined request before EOF,
                // reject oversized frames (> MAX_FRAME_BYTES) with invalid_frame, and
                // respond cleanly to malformed frames without panicking.
                let mut input = String::from("{\"version\":1,\"id\":\"h0\",\"method\":\"hello\"}\n");
                for i in 0..case.pipelined_healths {
                    input.push_str(&format!(
                        "{{\"version\":1,\"id\":\"p{i}\",\"method\":\"health\"}}\n"
                    ));
                }
                if case.send_malformed {
                    match case.malformed_kind {
                        0 => input.push_str("{broken json\n"),
                        1 => input.push_str("{\"version\":99,\"id\":\"bad\",\"method\":\"health\"}\n"),
                        2 => input.push_str("{\"version\":1,\"id\":\"bad\",\"method\":\"health\",\"params\":{\"extra\":1}}\n"),
                        _ => {
                            input.push_str("{\"version\":1,\"id\":\"big\",\"method\":\"health\",\"params\":{\"pad\":\"");
                            input.push_str(&"x".repeat(MAX_FRAME_BYTES + 64));
                            input.push_str("\"}}\n");
                        }
                    }
                }

                let (writer, mut output) = tokio::io::duplex(65536);
                let (shutdown_tx, shutdown) = watch::channel(false);
                let service = Service::new().map_err(|e| e.to_string())?;
                let task = tokio::spawn(server::serve(
                    BufReader::new(std::io::Cursor::new(input.into_bytes())),
                    writer,
                    service,
                    shutdown,
                ));
                let mut raw_out = String::new();
                output
                   .read_to_string(&mut raw_out)
                   .await
                   .map_err(|e| e.to_string())?;
                let _ = task.await.map_err(|e| e.to_string())?;
                drop(shutdown_tx);

                let replies: Vec<Value> = raw_out
                   .lines()
                   .map(|line| {
                        if !line.is_ascii() {
                            Err("server emitted non-ASCII frame".to_owned())
                        } else {
                            serde_json::from_str(line).map_err(|e| e.to_string())
                        }
                    })
                   .collect::<Result<_, _>>()?;

                let ids: BTreeSet<String> = replies
                   .iter()
                   .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_owned))
                   .collect();
                if !ids.contains("h0") {
                    return Err("missing hello reply".into());
                }
                for i in 0..case.pipelined_healths {
                    let expected = format!("p{i}");
                    if !ids.contains(&expected) {
                        return Err(format!("EOF dropped dispatched reply for {expected}"));
                    }
                }
                if case.send_malformed {
                    let has_error = replies.iter().any(|r| r.get("error").is_some());
                    if !has_error {
                        return Err("malformed frame produced no error response".into());
                    }
                    if case.malformed_kind == 3 {
                        let has_invalid_frame = replies.iter().any(|r| {
                            r.get("error")
                               .and_then(|e| e.get("code"))
                               .and_then(Value::as_str)
                                == Some("invalid_frame")
                        });
                        if !has_invalid_frame {
                            return Err(format!(
                                "oversized frame did not produce invalid_frame: {replies:?}"
                            ));
                        }
                    }
                }
                Ok(())
            }
        },
    )
   .await;
}

// ---------------------------------------------------------------------------
// 18. Identity validation & JSON file reader safety
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct IdentityCase {
    connected: bool,
    ready: bool,
    same_gen: bool,
    node_present: bool,
    same_serial: bool,
    empty_serial: bool,
    node_id: u32,
}

impl Shrink for IdentityCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for node_id in shrink_u32_toward(self.node_id, 1) {
            out.push(Self {
                node_id,
                ..self.clone()
            });
        }
        if self.empty_serial {
            out.push(Self {
                empty_serial: false,
                ..self.clone()
            });
        }
        if !self.connected {
            out.push(Self {
                connected: true,
                ..self.clone()
            });
        }
        if !self.ready {
            out.push(Self {
                ready: true,
                ..self.clone()
            });
        }
        if !self.same_gen {
            out.push(Self {
                same_gen: true,
                ..self.clone()
            });
        }
        if !self.node_present {
            out.push(Self {
                node_present: true,
                ..self.clone()
            });
        }
        if !self.same_serial {
            out.push(Self {
                same_serial: true,
                ..self.clone()
            });
        }
        out
    }
}

#[derive(Clone, Debug)]
struct JsonFileCase {
    kind: usize,
    future_ver: usize,
}

impl Shrink for JsonFileCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for kind in shrink_usize_toward(self.kind, 0) {
            out.push(Self {
                kind,
                ..self.clone()
            });
        }
        for future_ver in shrink_usize_toward(self.future_ver, 2) {
            out.push(Self {
                future_ver,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_validate_identity_and_json_file_guards() {
    check_property(
        "validate_identity_and_json_file_guards",
        0x12,
        256,
        |rng| IdentityCase {
            connected: rng.gen_range(5) != 0,
            ready: rng.gen_range(5) != 0,
            same_gen: rng.gen_range(4) != 0,
            node_present: rng.gen_range(4) != 0,
            same_serial: rng.gen_range(4) != 0,
            empty_serial: rng.gen_range(6) == 0,
            node_id: rng.gen_inclusive(1, 500) as u32,
        },
        |case| {
            let mut graph = Graph {
                connected: case.connected,
                ready: case.ready,
                generation: "gen-live".into(),
                ..Graph::default()
            };
            let live_serial = if case.empty_serial {
                String::new()
            } else {
                format!("{}", case.node_id + 1000)
            };
            if case.node_present {
                graph.nodes.insert(
                    case.node_id,
                    make_node(
                        case.node_id,
                        &live_serial,
                        "alsa_output.test",
                        "Audio/Sink",
                        "Idle",
                    ),
                );
            }
            let probe = Identity {
                generation: if case.same_gen {
                    "gen-live".into()
                } else {
                    "gen-old".into()
                },
                id: case.node_id,
                serial: if case.same_serial {
                    live_serial.clone()
                } else {
                    "999999".into()
                },
            };
            let valid = case.connected
                && case.ready
                && case.same_gen
                && case.node_present
                && case.same_serial
                && !case.empty_serial;
            let result = native::validate_identity(&graph, &probe);
            if valid {
                let node = result.map_err(|e| format!("valid identity failed: {}", e.message))?;
                if node.id != case.node_id {
                    return Err("wrong node returned".into());
                }
            } else if result.is_ok() {
                return Err(format!("invalid identity accepted: {case:?}"));
            }
            Ok(())
        },
    );

    // Also property-test files::read_json_file against empty, future schema,
    // non-object JSON, oversized files, and symlinked config files.
    check_property(
        "read_json_file_schema_and_symlink_guards",
        0x13,
        200,
        |rng| JsonFileCase {
            kind: rng.gen_range(6),
            future_ver: rng.gen_inclusive(2, 99),
        },
        |case| {
            let kind = case.kind;
            let future_ver = case.future_ver;
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let path = dir.path().join("store.json");
            match kind {
                0 => {
                    if !matches!(
                        files::read_json_file(&path, 1024).map_err(|e| e.message)?,
                        JsonFile::Missing
                    ) {
                        return Err("missing file did not return JsonFile::Missing".into());
                    }
                }
                1 => {
                    fs::write(&path, b"").map_err(|e| e.to_string())?;
                    if !matches!(
                        files::read_json_file(&path, 1024).map_err(|e| e.message)?,
                        JsonFile::Empty
                    ) {
                        return Err("empty file did not return JsonFile::Empty".into());
                    }
                }
                2 => {
                    fs::write(&path, format!("{{\"version\":{future_ver}}}\n"))
                        .map_err(|e| e.to_string())?;
                    let Err(err) = files::read_json_file(&path, 1024) else {
                        return Err("future schema version was accepted".into());
                    };
                    if err.code != "unsupported_schema" {
                        return Err(format!("expected unsupported_schema, got {}", err.code));
                    }
                }
                3 => {
                    fs::write(&path, b"[1,2,3]\n").map_err(|e| e.to_string())?;
                    if files::read_json_file(&path, 1024).is_ok() {
                        return Err("JSON array accepted as store object".into());
                    }
                }
                4 => {
                    fs::write(&path, "x".repeat(1025)).map_err(|e| e.to_string())?;
                    if files::read_json_file(&path, 1024).is_ok() {
                        return Err("oversized JSON file accepted".into());
                    }
                }
                _ => {
                    let real = dir.path().join("real.json");
                    fs::write(&real, b"{\"version\":1}\n").map_err(|e| e.to_string())?;
                    symlink(&real, &path).map_err(|e| e.to_string())?;
                    if files::read_json_file(&path, 1024).is_ok() {
                        return Err("symlink store file accepted despite O_NOFOLLOW".into());
                    }
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// Shared --stdio client helper for async binary property tests
// ---------------------------------------------------------------------------

struct StdioClient {
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: usize,
}

impl StdioClient {
    async fn rpc_raw(
        &mut self,
        id: &str,
        method: &str,
        params: Value,
    ) -> Result<(String, Value), String> {
        let frame = format!(
            "{}\n",
            json!({"version": 1, "id": id, "method": method, "params": params})
        );
        self.stdin
            .write_all(frame.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())?;
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), self.stdout.read_line(&mut line))
            .await
            .map_err(|_| "stdio reply timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        let parsed: Value =
            serde_json::from_str(&line).map_err(|e| format!("bad json reply `{line}`: {e}"))?;
        Ok((line, parsed))
    }

    async fn rpc(&mut self, prefix: &str, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = format!("{prefix}-{}", self.next_id);
        let (_, parsed) = self.rpc_raw(&id, method, params).await?;
        Ok(parsed)
    }
}

fn spawn_offline_service(
    runtime_dir: &std::path::Path,
    config_dir: &std::path::Path,
) -> (tokio::process::Child, StdioClient) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_omarchy-audio-service"))
        .arg("--stdio")
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("AUDIO_CONTROL_PRIVATE_RUNTIME_DIR", runtime_dir)
        .env("XDG_CONFIG_HOME", config_dir)
        .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
        .env("PIPEWIRE_REMOTE", "absent-prop-test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn omarchy-audio-service --stdio");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (
        child,
        StdioClient {
            stdin,
            stdout,
            next_id: 0,
        },
    )
}

// ---------------------------------------------------------------------------
// 19. Private `pcm` / `service::pcm` strict config parser validation via the
//     compiled `omarchy-audio-service --stdio` binary
// ---------------------------------------------------------------------------

const VALID_PCM_RATES: &[u32] = &[
    8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 176400,
    192000, 352800, 384000, 705600, 768000,
];
const VALID_PCM_FORMATS: &[&str] = &["S16LE", "S24LE", "S24_32LE", "S32LE"];

fn shrink_alsa_node_name(name: &str) -> Vec<String> {
    for prefix in ["alsa_output.", "alsa_input."] {
        if name.starts_with(prefix) {
            return shrink_nonempty_suffix(prefix, name, "", 1);
        }
    }
    Vec::new()
}

#[derive(Clone, Debug)]
struct PcmOverride {
    name: String,
    rate: u32,
    format: String,
}

impl Shrink for PcmOverride {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for name in shrink_alsa_node_name(&self.name) {
            out.push(Self {
                name,
                ..self.clone()
            });
        }
        if self.rate != VALID_PCM_RATES[0] {
            out.push(Self {
                rate: VALID_PCM_RATES[0],
                ..self.clone()
            });
        }
        if self.format != VALID_PCM_FORMATS[0] {
            out.push(Self {
                format: VALID_PCM_FORMATS[0].into(),
                ..self.clone()
            });
        }
        out
    }
}

#[derive(Clone, Debug)]
struct PcmConfigCase {
    valid: bool,
    invalid_kind: usize,
    overrides: Vec<PcmOverride>,
    pending_resets: Vec<String>,
    foreign_key: String,
    foreign_val_kind: usize,
    bad_node_name: String,
    target_node: String,
    bad_rate: u32,
    bad_format: String,
    valid_rate_a: u32,
    valid_rate_b: u32,
    valid_fmt_a: String,
    valid_fmt_b: String,
    overlap_node: String,
    dup_node: String,
    symlink_target_name: String,
    foreign_prop_key: String,
}

impl Shrink for PcmConfigCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for ovs in self.overrides.shrink() {
            let mut names = BTreeSet::new();
            let unique_and_disjoint = ovs
                .iter()
                .all(|o| names.insert(o.name.clone()) && !self.pending_resets.contains(&o.name));
            if unique_and_disjoint {
                out.push(Self {
                    overrides: ovs,
                    ..self.clone()
                });
            }
        }
        if !self.pending_resets.is_empty() {
            out.push(Self {
                pending_resets: Vec::new(),
                ..self.clone()
            });
            for i in 0..self.pending_resets.len().min(6) {
                let mut next = self.pending_resets.clone();
                next.remove(i);
                out.push(Self {
                    pending_resets: next,
                    ..self.clone()
                });
            }
        }
        for fk in shrink_nonempty_suffix("foreign.", &self.foreign_key, "", 1) {
            out.push(Self {
                foreign_key: fk,
                ..self.clone()
            });
        }
        for tn in shrink_alsa_node_name(&self.target_node) {
            out.push(Self {
                target_node: tn,
                ..self.clone()
            });
        }
        if self.bad_rate != 0 {
            out.push(Self {
                bad_rate: 0,
                ..self.clone()
            });
            if self.bad_rate > 1 && !VALID_PCM_RATES.contains(&(self.bad_rate - 1)) {
                out.push(Self {
                    bad_rate: self.bad_rate - 1,
                    ..self.clone()
                });
            }
        }
        if self.bad_format != "F32LE" {
            out.push(Self {
                bad_format: "F32LE".into(),
                ..self.clone()
            });
        }
        for on in shrink_alsa_node_name(&self.overlap_node) {
            if !self.overrides.iter().any(|o| o.name == on) && !self.pending_resets.contains(&on) {
                out.push(Self {
                    overlap_node: on,
                    ..self.clone()
                });
            }
        }
        for dn in shrink_alsa_node_name(&self.dup_node) {
            if !self.overrides.iter().any(|o| o.name == dn) {
                out.push(Self {
                    dup_node: dn,
                    ..self.clone()
                });
            }
        }
        for fp in shrink_nonempty_suffix("custom.", &self.foreign_prop_key, "", 1) {
            out.push(Self {
                foreign_prop_key: fp,
                ..self.clone()
            });
        }
        out
    }
}

fn gen_invalid_pcm_rate(rng: &mut Rng) -> u32 {
    match rng.gen_range(4) {
        0 => 0,
        1 => rng.gen_inclusive(1, 7999) as u32,
        2 => {
            let idx = rng.gen_range(VALID_PCM_RATES.len() - 1);
            let lo = VALID_PCM_RATES[idx];
            let hi = VALID_PCM_RATES[idx + 1];
            let candidate = lo + rng.gen_inclusive(1, ((hi - lo - 1) as usize).min(500)) as u32;
            if VALID_PCM_RATES.contains(&candidate) {
                lo + 1
            } else {
                candidate
            }
        }
        _ => rng.gen_inclusive(768_001, 2_000_000) as u32,
    }
}

#[tokio::test]
async fn prop_pcm_config_read_strict_validation_via_service_binary() {
    let work = tempfile::tempdir().unwrap();
    let runtime_dir = work.path().join("runtime");
    let config_dir = work.path().join("config");
    let wp_dir = config_dir.join("wireplumber/wireplumber.conf.d");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&wp_dir).unwrap();
    let pcm_file = wp_dir.join("90-omarchy-audio-control-pcm.conf");

    let (mut child, mut raw_client) = spawn_offline_service(&runtime_dir, &config_dir);
    let hello = raw_client
        .rpc("h", "hello", json!({}))
        .await
        .expect("hello rpc failed");
    assert!(hello["result"]["capabilities"].is_array());

    let client = Arc::new(Mutex::new(raw_client));
    let work_path = work.path().to_path_buf();

    check_async_property(
        "pcm_config_read_strict_validation",
        0x14,
        200,
        |rng| {
            let valid = rng.gen_bool();
            let n_ov = rng.gen_inclusive(0, 5);
            let mut overrides = Vec::new();
            let mut used = BTreeSet::new();
            for i in 0..n_ov {
                let prefix = if rng.gen_bool() {
                    "alsa_output."
                } else {
                    "alsa_input."
                };
                let name = format!("{prefix}dev_{i}_{}", rng.gen_alpha(2, 6));
                if used.insert(name.clone()) {
                    overrides.push(PcmOverride {
                        name,
                        rate: *rng.pick(VALID_PCM_RATES),
                        format: (*rng.pick(VALID_PCM_FORMATS)).to_owned(),
                    });
                }
            }
            let n_pen = rng.gen_inclusive(0, 3);
            let mut pending_resets = Vec::new();
            for i in 0..n_pen {
                let prefix = if rng.gen_bool() {
                    "alsa_output."
                } else {
                    "alsa_input."
                };
                let name = format!("{prefix}pending_{i}_{}", rng.gen_alpha(2, 5));
                if used.insert(name.clone()) {
                    pending_resets.push(name);
                }
            }
            let bad_prefix = *rng.pick(&[
                "bluez_output.",
                "bluez_input.",
                "v4l2_input.",
                "alsa_card.",
                "omarchy_audio_group_",
                "custom_sink.",
            ]);
            let bad_node_name = format!("{bad_prefix}{}", rng.gen_ascii_ident(3, 14));
            let alsa_prefix = if rng.gen_bool() {
                "alsa_output."
            } else {
                "alsa_input."
            };
            let target_node = format!("{alsa_prefix}tgt_{}", rng.gen_alpha(2, 8));
            let overlap_node = format!("{alsa_prefix}ovl_{}", rng.gen_alpha(2, 8));
            let dup_node = format!("{alsa_prefix}dup_{}", rng.gen_alpha(2, 8));
            let bad_format = if rng.gen_bool() {
                (*rng.pick(&[
                    "F32LE", "F64LE", "U8", "S8", "S16BE", "S24BE", "S32BE", "s16le", "s24le",
                ]))
               .to_owned()
            } else {
                format!("FMT_{}", rng.gen_alpha(2, 6))
            };
            PcmConfigCase {
                valid,
                invalid_kind: rng.gen_range(9),
                overrides,
                pending_resets,
                foreign_key: format!("foreign.{}", rng.gen_alpha(2, 10)),
                foreign_val_kind: rng.gen_range(3),
                bad_node_name,
                target_node,
                bad_rate: gen_invalid_pcm_rate(rng),
                bad_format,
                valid_rate_a: *rng.pick(VALID_PCM_RATES),
                valid_rate_b: *rng.pick(VALID_PCM_RATES),
                valid_fmt_a: (*rng.pick(VALID_PCM_FORMATS)).to_owned(),
                valid_fmt_b: (*rng.pick(VALID_PCM_FORMATS)).to_owned(),
                overlap_node,
                dup_node,
                symlink_target_name: format!("pcm-link-{}.conf", rng.gen_alpha(2, 8)),
                foreign_prop_key: format!("custom.{}", rng.gen_alpha(2, 10)),
            }
        },
        |case| {
            let case = case.clone();
            let client = Arc::clone(&client);
            let pcm_file = pcm_file.clone();
            let work_path = work_path.clone();
            async move {
                let mut sorted_overrides = case.overrides.clone();
                sorted_overrides.sort_by(|a, b| a.name.cmp(&b.name));
                let mut rules_json: Vec<Value> = sorted_overrides
                   .iter()
                   .map(|ov| {
                        json!({
                            "matches": [{"node.name": ov.name}],
                            "actions": {"update-props": {"audio.rate": ov.rate, "audio.format": ov.format}}
                        })
                    })
                   .collect();
                let mut pending_sorted: Vec<String> = case.pending_resets.clone();
                pending_sorted.sort();
                pending_sorted.dedup();
                let mut doc = json!({
                    "omarchy.audio-control.pcm-version": 1,
                    "monitor.alsa.rules": rules_json
                });
                if !pending_sorted.is_empty() {
                    doc["omarchy.audio-control.pcm-pending-resets"] = json!(pending_sorted);
                }

                let _ = fs::remove_file(&pcm_file);
                let symlink_target = work_path.join(&case.symlink_target_name);
                let _ = fs::remove_file(&symlink_target);

                if case.valid {
                    fs::write(&pcm_file, format!("{doc}\n")).map_err(|e| e.to_string())?;
                } else {
                    match case.invalid_kind {
                        0 => {
                            fs::write(&pcm_file, "").map_err(|e| e.to_string())?;
                        }
                        1 => {
                            let val = match case.foreign_val_kind {
                                0 => json!(true),
                                1 => json!(42),
                                _ => json!("extra"),
                            };
                            doc[&case.foreign_key] = val;
                            fs::write(&pcm_file, format!("{doc}\n")).map_err(|e| e.to_string())?;
                        }
                        2 => {
                            rules_json.push(json!({
                                "matches": [{"node.name": case.bad_node_name}],
                                "actions": {"update-props": {
                                    "audio.rate": case.valid_rate_a,
                                    "audio.format": case.valid_fmt_a
                                }}
                            }));
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": rules_json
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                        3 => {
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": [{
                                    "matches": [{"node.name": case.target_node}],
                                    "actions": {"update-props": {
                                        "audio.rate": case.bad_rate,
                                        "audio.format": case.valid_fmt_a
                                    }}
                                }]
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                        4 => {
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": [{
                                    "matches": [{"node.name": case.target_node}],
                                    "actions": {"update-props": {
                                        "audio.rate": case.valid_rate_a,
                                        "audio.format": case.bad_format
                                    }}
                                }]
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                        5 => {
                            rules_json.push(json!({
                                "matches": [{"node.name": case.overlap_node}],
                                "actions": {"update-props": {
                                    "audio.rate": case.valid_rate_a,
                                    "audio.format": case.valid_fmt_a
                                }}
                            }));
                            pending_sorted.push(case.overlap_node.clone());
                            pending_sorted.sort();
                            pending_sorted.dedup();
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": rules_json,
                                "omarchy.audio-control.pcm-pending-resets": pending_sorted
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                        6 => {
                            rules_json.push(json!({
                                "matches": [{"node.name": case.dup_node}],
                                "actions": {"update-props": {
                                    "audio.rate": case.valid_rate_a,
                                    "audio.format": case.valid_fmt_a
                                }}
                            }));
                            rules_json.push(json!({
                                "matches": [{"node.name": case.dup_node}],
                                "actions": {"update-props": {
                                    "audio.rate": case.valid_rate_b,
                                    "audio.format": case.valid_fmt_b
                                }}
                            }));
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": rules_json
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                        7 => {
                            fs::write(&symlink_target, format!("{doc}\n"))
                               .map_err(|e| e.to_string())?;
                            symlink(&symlink_target, &pcm_file).map_err(|e| e.to_string())?;
                        }
                        _ => {
                            let mut props = Map::new();
                            props.insert("audio.rate".into(), json!(case.valid_rate_a));
                            props.insert("audio.format".into(), json!(case.valid_fmt_a));
                            props.insert(case.foreign_prop_key.clone(), json!("custom-value"));
                            let bad = json!({
                                "omarchy.audio-control.pcm-version": 1,
                                "monitor.alsa.rules": [{
                                    "matches": [{"node.name": case.target_node}],
                                    "actions": {"update-props": Value::Object(props)}
                                }]
                            });
                            fs::write(&pcm_file, format!("{bad}\n")).map_err(|e| e.to_string())?;
                        }
                    }
                }

                let reply = {
                    let mut guard = client.lock().await;
                    guard
                       .rpc("pcm", "pcm.read", json!({"includePending": true}))
                       .await?
                };

                if case.valid {
                    if reply.get("result").is_none() {
                        return Err(format!("valid PCM config rejected: {reply:?}"));
                    }
                    let res = &reply["result"];
                    let mut expected_ov = Map::new();
                    for ov in &case.overrides {
                        expected_ov.insert(
                            ov.name.clone(),
                            json!({"rate": ov.rate, "format": ov.format}),
                        );
                    }
                    if res["overrides"] != Value::Object(expected_ov) {
                        return Err(format!("overrides mismatch: got {}", res["overrides"]));
                    }
                    if res["pendingResets"] != json!(pending_sorted) {
                        return Err(format!(
                            "pendingResets mismatch: got {}, expected {pending_sorted:?}",
                            res["pendingResets"]
                        ));
                    }
                } else {
                    let expected_code = if case.invalid_kind == 7 {
                        "io_error"
                    } else {
                        "invalid_store"
                    };
                    if reply["error"]["code"] != json!(expected_code) {
                        return Err(format!(
                            "invalid PCM config (kind={}) expected {expected_code}, got {reply:?}",
                            case.invalid_kind
                        ));
                    }
                }
                Ok(())
            }
        },
    )
   .await;

    // Service must still answer health cleanly after 200 valid/invalid reads.
    let health = {
        let mut guard = client.lock().await;
        guard.rpc("health-end", "health", json!({})).await.unwrap()
    };
    assert_eq!(health["result"]["status"], json!("ok"));

    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

// ---------------------------------------------------------------------------
// 20. Store read `response_too_large` boundary & compact mutation
//     `{"outcome":"applied"}` framing invariant via `--stdio`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct StoreFrameCase {
    store_kind: usize, // 0=settings, 1=preferences, 2=rules, 3=scenes
    req_id: String,
    companion_key: String,
    payload_bytes: usize,
    setting_key_idx: usize,
    setting_val: bool,
    mac: String,
    profile: String,
    app: String,
    is_recording: bool,
    target: String,
    scene_name: String,
}

impl Shrink for StoreFrameCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        let min_bytes = if self.payload_bytes > MAX_FRAME_BYTES {
            MAX_FRAME_BYTES + 1
        } else {
            0
        };
        for payload_bytes in shrink_usize_toward(self.payload_bytes, min_bytes) {
            out.push(Self {
                payload_bytes,
                ..self.clone()
            });
        }
        for req_id in shrink_nonempty_suffix("sr-", &self.req_id, "", 1) {
            out.push(Self {
                req_id,
                ..self.clone()
            });
        }
        for companion_key in shrink_nonempty_suffix("companion_", &self.companion_key, "", 1) {
            out.push(Self {
                companion_key,
                ..self.clone()
            });
        }
        for app in shrink_nonempty_suffix("app_", &self.app, "", 1) {
            out.push(Self {
                app,
                ..self.clone()
            });
        }
        for target in shrink_nonempty_suffix("alsa_output.", &self.target, "", 1) {
            out.push(Self {
                target,
                ..self.clone()
            });
        }
        for scene_name in shrink_nonempty_suffix("Scene ", &self.scene_name, "", 1) {
            out.push(Self {
                scene_name,
                ..self.clone()
            });
        }
        out
    }
}

#[tokio::test]
async fn prop_store_read_response_too_large_and_mutation_applied_outcome() {
    const SETTING_KEYS: &[&str] = &[
        "outputOverdrive",
        "captureNotifications",
        "compactDevices",
        "wheelAdjustsSliders",
    ];

    let work = tempfile::tempdir().unwrap();
    let runtime_dir = work.path().join("runtime");
    let config_dir = work.path().join("config");
    let omarchy_dir = config_dir.join("omarchy");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&omarchy_dir).unwrap();

    let (mut child, mut raw_client) = spawn_offline_service(&runtime_dir, &config_dir);
    let hello = raw_client
        .rpc("h", "hello", json!({}))
        .await
        .expect("hello rpc failed");
    assert!(hello["result"]["capabilities"].is_array());

    let client = Arc::new(Mutex::new(raw_client));
    let storage_dir = omarchy_dir.clone();

    check_async_property(
        "store_read_response_too_large_and_mutation_applied_outcome",
        0x15,
        200,
        |rng| {
            let store_kind = rng.gen_range(4);
            let payload_bytes = match rng.gen_range(4) {
                0 => rng.gen_inclusive(0, 4096),
                1 => rng.gen_inclusive(MAX_FRAME_BYTES - 768, MAX_FRAME_BYTES - 128),
                2 => rng.gen_inclusive(MAX_FRAME_BYTES - 256, MAX_FRAME_BYTES + 256),
                _ => rng.gen_inclusive(MAX_FRAME_BYTES + 257, MAX_FRAME_BYTES + 32_768),
            };
            let mac_bytes = rng.gen_mac_parts();
            let mac = rng.format_mac(mac_bytes, Some(':'), true);
            StoreFrameCase {
                store_kind,
                req_id: format!("sr-{}", rng.gen_alpha(2, 16)),
                companion_key: format!("companion_{}", rng.gen_alpha(2, 12)),
                payload_bytes,
                setting_key_idx: rng.gen_range(SETTING_KEYS.len()),
                setting_val: rng.gen_bool(),
                mac,
                profile: format!("a2dp-sink-{}", rng.gen_alpha(2, 8)),
                app: format!("app_{}", rng.gen_alpha(2, 10)),
                is_recording: rng.gen_bool(),
                target: format!("alsa_output.{}", rng.gen_alpha(2, 10)),
                scene_name: format!("Scene {}", rng.gen_alpha(2, 10)),
            }
        },
        |case| {
            let case = case.clone();
            let client = Arc::clone(&client);
            let storage_dir = storage_dir.clone();
            async move {
                let kind = Kind::ALL[case.store_kind];
                let storage = Storage {
                    directory: storage_dir.clone(),
                };
                let store_path = storage.path(kind).map_err(|e| e.message)?;

                let raw = json!({
                    "version": 1,
                    &case.companion_key: "p".repeat(case.payload_bytes),
                });
                let expected_doc = storage::normalize(kind, &raw);
                let tmp_path = storage_dir.join(format!(".prop-{}.tmp", kind.key()));
                fs::write(&tmp_path, format!("{expected_doc}\n")).map_err(|e| e.to_string())?;
                fs::rename(&tmp_path, &store_path).map_err(|e| e.to_string())?;

                let encoded_expected =
                    protocol::encode(&Response::new(Some(&case.req_id), Ok(expected_doc.clone())))
                       .map_err(|e| e.message)?;
                let expect_too_large = encoded_expected.len() + 1 > MAX_FRAME_BYTES;

                let (raw_read_line, read_reply) = {
                    let mut guard = client.lock().await;
                    guard
                       .rpc_raw(&case.req_id, "store.read", json!({"store": kind.key()}))
                       .await?
                };
                if !raw_read_line.is_ascii() || raw_read_line.len() > MAX_FRAME_BYTES {
                    return Err(format!(
                        "store.read emitted non-ASCII or >MAX_FRAME_BYTES reply ({} bytes)",
                        raw_read_line.len()
                    ));
                }
                if expect_too_large {
                    if read_reply["error"]["code"] != json!("response_too_large") {
                        return Err(format!(
                            "oversized store.read ({} bytes) expected response_too_large, got {read_reply:?}",
                            encoded_expected.len() + 1
                        ));
                    }
                } else if read_reply["result"] != expected_doc {
                    return Err(format!(
                        "store.read within limit ({} bytes) returned mismatched result: {}",
                        encoded_expected.len() + 1,
                        read_reply
                    ));
                }

                // Store mutations must always return compact `{"outcome": "applied"}` even
                // when the persisted store exceeds MAX_FRAME_BYTES.
                let (mut_method, mut_params) = match kind {
                    Kind::Settings => (
                        "settings.set",
                        json!({"key": SETTING_KEYS[case.setting_key_idx], "value": case.setting_val}),
                    ),
                    Kind::Preferences => (
                        "preferences.profile",
                        json!({"address": case.mac, "profile": case.profile}),
                    ),
                    Kind::Rules => (
                        "rules.set_app",
                        json!({
                            "app": case.app,
                            "direction": if case.is_recording { "recording" } else { "playback" },
                            "target": case.target
                        }),
                    ),
                    Kind::Scenes => (
                        "scenes.save",
                        json!({
                            "name": case.scene_name,
                            "scene": {
                                "name": case.scene_name,
                                "devices": [],
                                "ports": [],
                                "profiles": []
                            }
                        }),
                    ),
                };

                let (raw_mut_line, mut_reply) = {
                    let mut guard = client.lock().await;
                    guard.next_id += 1;
                    let mut_id = format!("sm-{}", guard.next_id);
                    guard.rpc_raw(&mut_id, mut_method, mut_params).await?
                };
                if !raw_mut_line.is_ascii() || raw_mut_line.len() > MAX_FRAME_BYTES {
                    return Err(format!(
                        "mutation emitted non-ASCII or oversized frame ({} bytes)",
                        raw_mut_line.len()
                    ));
                }
                if mut_reply["result"] != json!({"outcome": "applied"}) {
                    return Err(format!(
                        "store mutation {mut_method} expected {{\"outcome\":\"applied\"}}, got {mut_reply:?}"
                    ));
                }

                let persisted = storage.read(kind).map_err(|e| e.message)?;
                let persisted_companion = persisted[&case.companion_key]
                   .as_str()
                   .ok_or("companion key missing after mutation")?;
                if persisted_companion.len() != case.payload_bytes {
                    return Err(format!(
                        "companion key length changed after mutation: {} vs {}",
                        persisted_companion.len(),
                        case.payload_bytes
                    ));
                }
                match kind {
                    Kind::Settings => {
                        if persisted[SETTING_KEYS[case.setting_key_idx]] != json!(case.setting_val) {
                            return Err("settings.set did not persist".into());
                        }
                    }
                    Kind::Preferences => {
                        let norm_mac = storage::strict_bluetooth_address(&case.mac)
                           .ok_or("generated mac invalid")?;
                        if persisted["bluetoothProfiles"][&norm_mac] != json!(case.profile) {
                            return Err("preferences.profile did not persist".into());
                        }
                    }
                    Kind::Rules => {
                        let app_low = case.app.to_ascii_lowercase();
                        let dir = if case.is_recording {
                            "recording"
                        } else {
                            "playback"
                        };
                        let found = persisted["appRules"]
                           .as_array()
                           .into_iter()
                           .flatten()
                           .any(|r| {
                                r["app"] == app_low
                                    && r["direction"] == dir
                                    && r["target"] == case.target
                            });
                        if !found {
                            return Err("rules.set_app did not persist".into());
                        }
                    }
                    Kind::Scenes => {
                        let found = persisted["scenes"]
                           .as_array()
                           .into_iter()
                           .flatten()
                           .any(|s| s["name"] == case.scene_name);
                        if !found {
                            return Err("scenes.save did not persist".into());
                        }
                    }
                }
                Ok(())
            }
        },
    )
   .await;

    let health = {
        let mut guard = client.lock().await;
        guard.rpc("health-end", "health", json!({})).await.unwrap()
    };
    assert_eq!(health["result"]["status"], json!("ok"));

    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

// ---------------------------------------------------------------------------
// 21. Cross-module invariant regression properties
// ---------------------------------------------------------------------------

#[test]
fn prop_easyeffects_diamond_dag_and_cycle_rejection() {
    check_property(
        "easyeffects_diamond_dag_and_cycle_rejection",
        0x16,
        64,
        |rng| (rng.gen_inclusive(2, 12), rng.gen_bool()),
        |(layers, inject_cycle)| {
            let mut graph = make_graph("gen-ee-dag");
            let mut phys = make_node(1, "101", "alsa_output.speakers", "Audio/Sink", "Running");
            phys.properties.insert("client.id".into(), "1".into());
            graph.nodes.insert(1, phys);
            let mut ee = make_node(5, "105", "easyeffects_sink", "Audio/Sink", "Running");
            ee.properties.insert("client.id".into(), "1".into());
            graph.nodes.insert(5, ee);
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": "easyeffects_sink"}).to_string(),
                "Spa:String:JSON",
            );
            let mut next_link = 1u32;
            let mut add_link = |g: &mut Graph, from: u32, to: u32| {
                g.links.insert(
                    next_link,
                    Link {
                        id: next_link,
                        output_node: from,
                        input_node: to,
                        state: "Active".into(),
                    },
                );
                next_link += 1;
            };
            let mut prev = 5u32;
            let mut next_id = 10u32;
            let mut first_layer_a = 0u32;
            for layer in 0..*layers {
                let a = next_id;
                let b = next_id + 1;
                let join = next_id + 2;
                next_id += 3;
                if layer == 0 {
                    first_layer_a = a;
                }
                for id in [a, b, join] {
                    let mut filter = make_node(
                        id,
                        &(1000 + id).to_string(),
                        &format!("ee_{id}"),
                        "Audio/Filter",
                        "Running",
                    );
                    filter.properties.insert(
                        "application.id".into(),
                        "com.github.wwmm.easyeffects".into(),
                    );
                    graph.nodes.insert(id, filter);
                }
                add_link(&mut graph, prev, a);
                add_link(&mut graph, prev, b);
                add_link(&mut graph, a, join);
                add_link(&mut graph, b, join);
                prev = join;
            }
            add_link(&mut graph, prev, 1);
            if *inject_cycle {
                add_link(&mut graph, prev, first_layer_a);
            }
            let snap = outputs::snapshot(&graph);
            let expected = if *inject_cycle { 5 } else { 1 };
            if snap["volume"]["target"]["id"] != json!(expected) {
                return Err(format!(
                    "layers={layers} cycle={inject_cycle}: expected target.id={expected}, got {}",
                    snap["volume"]["target"]["id"]
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_master_mute_unsupported_monotonicity() {
    check_property(
        "master_mute_unsupported_monotonicity",
        0x17,
        256,
        |rng| {
            (
                (rng.gen_range(3), rng.gen_range(3)),
                (rng.gen_bool(), rng.gen_bool()),
            )
        },
        |((sink_code, source_code), (has_sink, has_source))| {
            let decode = |code: usize| match code {
                0 => None,
                1 => Some(false),
                _ => Some(true),
            };
            let sink_muted = decode(*sink_code);
            let source_muted = decode(*source_code);
            let mut graph = make_graph("gen-master-mono");
            if *has_sink {
                let mut s = make_node(1, "101", "alsa_output.speakers", "Audio/Sink", "Running");
                s.audio.muted = sink_muted;
                graph.nodes.insert(1, s);
                set_metadata(
                    &mut graph,
                    0,
                    "default.audio.sink",
                    &json!({"name": "alsa_output.speakers"}).to_string(),
                    "Spa:String:JSON",
                );
            }
            if *has_source {
                let mut m = make_node(2, "102", "alsa_input.usb_mic", "Audio/Source", "Running");
                m.audio.muted = source_muted;
                graph.nodes.insert(2, m);
                set_metadata(
                    &mut graph,
                    0,
                    "default.audio.source",
                    &json!({"name": "alsa_input.usb_mic"}).to_string(),
                    "Spa:String:JSON",
                );
            }
            let targets = outputs::master_targets(&graph);
            if targets.unsupported(false) && !targets.unsupported(true) {
                return Err(
                    "monotonicity violated: unsupported(false) && !unsupported(true)".into(),
                );
            }
            if targets.default_input_unmutable
                && (!targets.unsupported(false) || !targets.unsupported(true))
            {
                return Err(
                    "default_input_unmutable must force unsupported(Inputs) and unsupported(All)"
                        .into(),
                );
            }
            if targets.default_output_unmutable && !targets.unsupported(true) {
                return Err("default_output_unmutable must force unsupported(All)".into());
            }
            if *has_sink
                && sink_muted.is_none()
                && (!*has_source || source_muted != Some(false))
                && outputs::master_snapshot(&graph)["anyAudible"] != json!(false)
            {
                return Err("idle unmutable default sink must not pin anyAudible to true".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_fallback_outputs_excluded_across_routing_and_outputs() {
    check_property(
        "fallback_outputs_excluded",
        0x18,
        64,
        |rng| (rng.gen_bool(), rng.gen_bool()),
        |(use_auto_null, use_flag_one)| {
            let mut graph = make_graph("gen-fallback");
            let name = if *use_auto_null {
                "auto_null"
            } else {
                "dummy_fallback"
            };
            let mut sink = make_node(1, "101", name, "Audio/Sink", "Running");
            if !*use_auto_null {
                sink.properties.insert(
                    "wireplumber.is-fallback".into(),
                    if *use_flag_one { "1" } else { "true" }.into(),
                );
            }
            let mut stream = make_node(10, "110", "firefox", "Stream/Output/Audio", "Running");
            stream
                .properties
                .insert("application.name".into(), "Firefox".into());
            graph.nodes.insert(1, sink);
            graph.nodes.insert(10, stream);
            graph.links.insert(
                1,
                Link {
                    id: 1,
                    output_node: 10,
                    input_node: 1,
                    state: "Active".into(),
                },
            );
            set_metadata(
                &mut graph,
                0,
                "default.audio.sink",
                &json!({"name": name}).to_string(),
                "Spa:String:JSON",
            );
            let id = routing::identity(&graph, &graph.nodes[&1]);
            if routing::endpoint_direction(&graph.nodes[&1]).is_some() {
                return Err(format!(
                    "fallback output {name} accepted by endpoint_direction"
                ));
            }
            if routing::endpoint(&graph, &id, Direction::Playback).is_ok()
                || routing::route_endpoint(&graph, &id, Direction::Playback, Mode::Override).is_ok()
            {
                return Err(format!(
                    "fallback output {name} accepted by routing::endpoint"
                ));
            }
            if !routing::snapshot(&graph)["playback"]
                .as_object()
                .unwrap()
                .is_empty()
            {
                return Err(format!(
                    "fallback output {name} leaked into routing::snapshot"
                ));
            }
            if !outputs::snapshot(&graph)["availability"]
                .as_object()
                .unwrap()
                .is_empty()
            {
                return Err(format!(
                    "fallback output {name} leaked into outputs::snapshot"
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_automation_plans_unique_globally_and_recover_after_transient_duplicate() {
    check_property(
        "automation_transient_duplicate_recovery",
        0x19,
        128,
        |rng| (rng.gen_bool(), rng.gen_alpha(3, 10)),
        |(dup_unbound, target_name)| {
            let mut graph = make_graph("gen-dup-recovery");
            graph
                .nodes
                .insert(1, make_node(1, "101", target_name, "Audio/Sink", "Running"));
            let dup_state = if *dup_unbound { "" } else { "Idle" };
            let mut stream = make_node(10, "110", "vlc", "Stream/Output/Audio", "Running");
            stream
                .properties
                .insert("application.name".into(), "VLC".into());
            graph.nodes.insert(10, stream);
            let rules = json!({
                "version": 1,
                "appRules": [{"app": "vlc", "direction": "playback", "target": target_name}],
                "outputGroups": [],
                "devices": {"aliases": {}, "favorites": [], "hidden": []}
            });

            let eligible = automation::signature(&graph, &rules);
            for class in ["Audio/Sink", "Video/Source", ""] {
                graph
                    .nodes
                    .insert(2, make_node(2, "102", target_name, class, dup_state));
                if !automation::routes(&graph, &rules).is_empty() {
                    return Err(
                        "automation planned route despite global duplicate node name".into(),
                    );
                }
                if automation::signature(&graph, &rules) == eligible {
                    return Err(format!(
                        "duplicate {class:?} did not invalidate the route cache"
                    ));
                }
                graph.nodes.remove(&2);
            }

            // Once transient duplicate disappears, automation must emit a valid plan accepted by route_endpoint.
            let after_clear = automation::routes(&graph, &rules);
            if after_clear.len() != 1 {
                return Err(format!(
                    "expected 1 planned route after duplicate cleared, got {}",
                    after_clear.len()
                ));
            }
            routing::route_endpoint(
                &graph,
                &after_clear[0].set.target,
                Direction::Playback,
                Mode::Override,
            )
            .map_err(|e| format!("planned route rejected by route_endpoint: {}", e.code))?;
            Ok(())
        },
    );
}

#[test]
fn automation_rechecks_unlinked_target_when_fallback_flag_clears() {
    let mut graph = make_graph("gen-fallback-recovery");
    let mut sink = make_node(1, "101", "speakers", "Audio/Sink", "Idle");
    sink.properties
        .insert("wireplumber.is-fallback".into(), "true".into());
    graph.nodes.insert(1, sink);
    graph.nodes.insert(
        2,
        make_node(2, "102", "player", "Stream/Output/Audio", "Running"),
    );
    set_metadata(
        &mut graph,
        0,
        "default.audio.sink",
        r#"{"name":"speakers"}"#,
        "Spa:String:JSON",
    );
    let mut live = graph.clone();
    live.nodes
        .get_mut(&1)
        .unwrap()
        .properties
        .remove("wireplumber.is-fallback");
    for rules in [
        json!({"appRules": [{"app":"player", "direction":"playback", "target":"speakers"}]}),
        json!({"pendingDefaultRoutes": [{"app":"player", "direction":"playback"}]}),
    ] {
        assert!(automation::routes(&graph, &rules).is_empty());
        assert_eq!(automation::routes(&live, &rules).len(), 1);
        assert_ne!(
            automation::signature(&graph, &rules),
            automation::signature(&live, &rules)
        );
    }
}

#[tokio::test]
async fn prop_bounded_unicode_stores_fit_within_snapshot_budget() {
    let work = tempfile::tempdir().unwrap();
    let runtime_dir = work.path().join("runtime");
    let config_dir = work.path().join("config");
    let omarchy_dir = config_dir.join("omarchy");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&omarchy_dir).unwrap();

    let blob_900k = "é".repeat(450_000);
    let blob_1600k = "é".repeat(800_000);
    let prefs_doc = json!({"version": 1, "defaults": {"output": "", "input": ""}, "bluetoothProfiles": {}, "companionData": blob_900k});
    let rules_doc = json!({"version": 1, "appRules": [], "outputGroups": [], "devices": {"aliases": {}, "favorites": [], "hidden": []}, "companionData": blob_900k});
    let scenes_doc = json!({"version": 1, "scenes": [], "companionData": blob_1600k});

    files::write_json(
        &omarchy_dir.join(Kind::Preferences.filename()),
        &prefs_doc,
        1 << 20,
    )
    .unwrap();
    files::write_json(
        &omarchy_dir.join(Kind::Rules.filename()),
        &rules_doc,
        1 << 20,
    )
    .unwrap();
    files::write_json(
        &omarchy_dir.join(Kind::Scenes.filename()),
        &scenes_doc,
        2 << 20,
    )
    .unwrap();

    // Disk persistence and Storage::read preserve companionData intact.
    let storage = Storage {
        directory: omarchy_dir,
    };
    assert_eq!(
        storage.read(Kind::Preferences).unwrap()["companionData"]
            .as_str()
            .unwrap()
            .len(),
        900_000
    );
    assert_eq!(
        storage.read(Kind::Scenes).unwrap()["companionData"]
            .as_str()
            .unwrap()
            .len(),
        1_600_000
    );

    // Live binary state.subscribe must succeed and stay strictly within MAX_SNAPSHOT_BYTES.
    let (mut child, mut client) = spawn_offline_service(&runtime_dir, &config_dir);
    let hello = client.rpc("h", "hello", json!({})).await.unwrap();
    assert!(hello["result"]["capabilities"].is_array());
    let sub = client.rpc("s", "state.subscribe", json!({})).await.unwrap();
    assert_eq!(sub["result"]["subscribed"], json!(true));

    let mut saw_snapshot = false;
    for _ in 0..32 {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), client.stdout.read_line(&mut line))
            .await
            .expect("snapshot event timed out")
            .unwrap();
        let ev: Value = serde_json::from_str(&line).unwrap();
        if ev["event"] == "snapshot.begin" {
            let bytes = ev["data"]["bytes"].as_u64().unwrap() as usize;
            assert!(bytes <= omarchy_audio_service::protocol::MAX_SNAPSHOT_BYTES);
        } else if ev["event"] == "snapshot.end" {
            saw_snapshot = true;
            break;
        }
    }
    assert!(
        saw_snapshot,
        "state.subscribe did not complete snapshot transfer"
    );
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

#[test]
fn prop_diagnostics_support_report_utf8_safety() {
    for label in [
        "Sony 🎧",
        "日本語",
        "🎧",
        "a🎧b",
        "ab🎧cd",
        "abcde🎧fg",
        "abcdef🎧gh",
        "/home/josé/🎧.wav",
        "/Users/日本語/audio.conf",
    ] {
        let snap = json!({
            "devices": [{"direction": "output", "name": "bt", "label": label}],
            "warnings": [format!("Path {label} /home/alice/file")]
        });
        let report = omarchy_audio_service::diagnostics::support_report(&snap, "alice", "hostbox");
        assert!(!report.contains("/home/alice"));
        if label.starts_with("/home/josé") {
            assert!(!report.contains("josé"));
        }
    }
}

#[test]
fn prop_storage_last_wins_unicode_and_strict_mac() {
    // duplicate appRules keep newest value and recency (never erased at cap boundary).
    let mut raw_rules =
        vec![json!({"app": "Firefox", "direction": "playback", "target": "speakers"})];
    for i in 1..65 {
        raw_rules.push(
            json!({"app": format!("app-{i}"), "direction": "playback", "target": "speakers"}),
        );
    }
    raw_rules.push(json!({"app": "firefox", "direction": "playback", "target": "headphones"}));
    let norm_rules = storage::normalize(Kind::Rules, &json!({"version": 1, "appRules": raw_rules}));
    let rules = norm_rules["appRules"].as_array().unwrap();
    assert_eq!(rules.len(), 64);
    assert_eq!(
        rules.last().unwrap(),
        &json!({"app": "firefox", "direction": "playback", "target": "headphones"})
    );

    // re-spelled MAC at index 129 wins and sits at tail; prefixed MAC rejected.
    let mut raw_profiles = Map::new();
    raw_profiles.insert("AA:BB:CC:DD:EE:FF".into(), json!("old"));
    for i in 1..129u32 {
        raw_profiles.insert(
            format!("00:11:22:33:{:02X}:{:02X}", i / 256, i % 256),
            json!("mid"),
        );
    }
    raw_profiles.insert("aa-bb-cc-dd-ee-ff".into(), json!("new"));
    raw_profiles.insert("hw:00:11:22:33:44:55".into(), json!("bad-prefix"));
    let norm_prefs = storage::normalize(
        Kind::Preferences,
        &json!({"version": 1, "bluetoothProfiles": Value::Object(raw_profiles)}),
    );
    let profiles = norm_prefs["bluetoothProfiles"].as_object().unwrap();
    assert_eq!(profiles.len(), 128);
    assert_eq!(profiles.get("aabbccddeeff"), Some(&json!("new")));
    assert!(!profiles.contains_key("001122334455"));

    // Unicode scalar identifier length & NBSP/ZWS app key normalization.
    let id_160_scalars = format!("{}🎧", "a".repeat(159));
    assert!(storage::is_valid_id(&id_160_scalars, 160));
    assert!(!storage::is_valid_id(&format!("{id_160_scalars}x"), 160));
    assert_eq!(
        storage::clean_label("Firefox\u{00a0}ESR", 120),
        "Firefox ESR"
    );
    assert_eq!(storage::clean_label("App\u{200b}Name", 120), "App Name");
}

#[derive(Clone, Debug)]
struct VirtualNodeSpec {
    id: u32,
    kind: usize,
    has_vols: bool,
    mute_code: usize,
    stereo: bool,
    v0_pct: usize,
    v1_pct: usize,
    ready: bool,
}

impl Shrink for VirtualNodeSpec {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if !self.ready {
            out.push(Self {
                ready: true,
                ..self.clone()
            });
        }
        if self.stereo {
            out.push(Self {
                stereo: false,
                ..self.clone()
            });
        }
        if self.has_vols {
            out.push(Self {
                has_vols: false,
                ..self.clone()
            });
        }
        if self.mute_code > 0 {
            out.push(Self {
                mute_code: 0,
                ..self.clone()
            });
        }
        if self.kind > 0 {
            out.push(Self {
                kind: 0,
                ..self.clone()
            });
        }
        out
    }
}

#[test]
fn prop_virtual_inputs_snapshot_invariants() {
    check_property(
        "virtual_inputs_snapshot_invariants",
        0x1d,
        128,
        |rng| {
            let count = rng.gen_inclusive(1, 75);
            let mut specs = Vec::with_capacity(count);
            for i in 0..count {
                specs.push(VirtualNodeSpec {
                    id: i as u32 + 10,
                    kind: rng.gen_range(8), // 0..=3 valid virtual, 4 typed source, 5 monitor, 6 internal, 7 duplicate name
                    has_vols: rng.gen_bool(),
                    mute_code: rng.gen_range(3), // 0=None, 1=Some(false), 2=Some(true)
                    stereo: rng.gen_bool(),
                    v0_pct: rng.gen_range(151),
                    v1_pct: rng.gen_range(151),
                    ready: rng.gen_range(10) != 0,
                });
            }
            (specs, rng.gen_range(10) != 0)
        },
        |(specs, graph_ready)| {
            let mut g = make_graph("gen-virt-prop");
            g.ready = *graph_ready;
            let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
            for spec in specs {
                let id = spec.id;
                let (name, class, extra_prop) = match spec.kind {
                    4 => (format!("alsa_input.mic_{id}"), "Audio/Source", None),
                    5 => (
                        format!("virtual_{id}.monitor"),
                        "Audio/Source/Virtual",
                        None,
                    ),
                    6 => (
                        format!("internal_virt_{id}"),
                        "Audio/Source/Virtual",
                        Some(("application.id", "ssupt.audio-control")),
                    ),
                    7 => ("dup_virtual_mic".to_string(), "Audio/Source/Virtual", None),
                    _ => (format!("virtual_mic_{id}"), "Audio/Source/Virtual", None),
                };
                *name_counts.entry(name.clone()).or_default() += 1;
                let mut node = make_node(
                    id,
                    &(id + 1000).to_string(),
                    &name,
                    class,
                    if spec.ready { "Idle" } else { "" },
                );
                if let Some((k, v)) = extra_prop {
                    node.properties.insert(k.into(), v.into());
                }
                if spec.has_vols {
                    let v0 = (spec.v0_pct as f64) / 100.0;
                    let v1 = (spec.v1_pct as f64) / 100.0;
                    if spec.stereo {
                        node.audio.volumes = vec![v0, v1];
                        node.audio.channels = vec![3, 4];
                    } else {
                        node.audio.volumes = vec![v0];
                        node.audio.channels = vec![2];
                    }
                }
                node.audio.muted = match spec.mute_code {
                    1 => Some(false),
                    2 => Some(true),
                    _ => None,
                };
                g.nodes.insert(id, node);
            }

            let snap = outputs::snapshot(&g);
            let direct = outputs::virtual_inputs_snapshot(&g);
            if snap["virtualInputs"] != direct {
                return Err(
                    "outputs::snapshot virtualInputs diverged from virtual_inputs_snapshot".into(),
                );
            }
            let obj = direct
                .as_object()
                .ok_or_else(|| "virtualInputs must be a JSON object".to_string())?;
            if obj.len() > 64 {
                return Err(format!("virtualInputs exceeded 64 entries: {}", obj.len()));
            }
            if !*graph_ready {
                if !obj.is_empty() {
                    return Err("unready graph must emit empty virtualInputs".into());
                }
                return Ok(());
            }

            let mut expected_ids = BTreeSet::new();
            for (&id, node) in &g.nodes {
                if expected_ids.len() >= 64 {
                    break;
                }
                let eligible = node.class() == "Audio/Source/Virtual"
                    && !node.state.is_empty()
                    && !node.is_monitor_endpoint()
                    && !node.prop_eq("application.id", "ssupt.audio-control")
                    && name_counts.get(&node.name).copied() == Some(1)
                    && (!node.audio.volumes.is_empty() || node.audio.muted.is_some());
                if eligible {
                    expected_ids.insert(id.to_string());
                    let entry = obj
                        .get(&id.to_string())
                        .ok_or_else(|| format!("missing eligible virtual input {id}"))?;
                    let expected_peak = node.audio.volumes.iter().copied().fold(0.0_f64, f64::max);
                    if entry["known"] != json!(true)
                        || entry["serial"] != json!(node.serial)
                        || entry["name"] != json!(node.name)
                        || entry["muted"] != json!(node.audio.muted.unwrap_or(false))
                        || entry["channelCount"] != json!(node.audio.volumes.len())
                        || (entry["volume"].as_f64().unwrap_or(-1.0) - expected_peak).abs() > 1e-12
                    {
                        return Err(format!("mismatch for virtual input {id}: {entry}"));
                    }
                }
            }
            if obj.len() != expected_ids.len() || obj.keys().any(|k| !expected_ids.contains(k)) {
                return Err(format!(
                    "unexpected virtualInputs keys: got {:?}, expected {:?}",
                    obj.keys().collect::<Vec<_>>(),
                    expected_ids
                ));
            }
            Ok(())
        },
    );
}
