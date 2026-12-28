//! Validate PCM combinations against the ALSA hardware endpoint.
use crate::native::{Graph, Node};
use crate::protocol::{Failure, OptExt, ResExt, Result, fail};
use crate::{routing, storage};
use libloading::Library;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;

const RATES: &[u32] = &[
    8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 176400,
    192000, 352800, 384000, 705600, 768000,
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum Format {
    S16LE,
    #[serde(rename = "S24LE")]
    S24Packed,
    #[serde(rename = "S24_32LE")]
    S24Padded,
    S32LE,
}
impl Format {
    const ALL: [Self; 4] = [Self::S16LE, Self::S24Packed, Self::S24Padded, Self::S32LE];
    fn alsa(self) -> &'static CStr {
        match self {
            Self::S16LE => c"S16_LE",
            Self::S24Packed => c"S24_3LE",
            Self::S24Padded => c"S24_LE",
            Self::S32LE => c"S32_LE",
        }
    }
    pub(crate) fn pipewire(self) -> &'static str {
        match self {
            Self::S16LE => "S16LE",
            Self::S24Packed => "S24LE",
            Self::S24Padded => "S24_32LE",
            Self::S32LE => "S32LE",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mode {
    pub rate: u32,
    pub format: Format,
}
impl Mode {
    pub(crate) fn valid(self) -> bool {
        RATES.contains(&self.rate)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Endpoint {
    card: u32,
    device: u32,
    subdevice: Option<u32>,
    capture: bool,
    channels: Option<u32>,
}

pub(crate) fn valid_name(name: &str) -> bool {
    (name.starts_with("alsa_output.") || name.starts_with("alsa_input."))
        && name.len() <= 160
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
}

pub(crate) fn endpoint(graph: &Graph, node: &Node) -> Option<Endpoint> {
    if !graph.ready
        || !graph.connected
        || node.serial.is_empty()
        || !valid_name(&node.name)
        || node.properties.contains_key("api.alsa.split.position")
        || graph.nodes.values().filter(|n| n.name == node.name).count() != 1
    {
        return None;
    }
    let capture = routing::endpoint_direction(node)? == routing::Direction::Recording;
    let owner = graph.devices.get(&node.prop_u32("device.id")?)?;
    if owner.prop("device.api") != Some("alsa") {
        return None;
    }
    let idx = |a, b| node.prop_u32(a).or_else(|| node.prop_u32(b));
    let channels = node
        .prop_u32("audio.channels")
        .or_else(|| u32::try_from(node.audio.volumes.len()).ok())
        .filter(|v| (1..=64).contains(v));
    Some(Endpoint {
        card: idx("api.alsa.pcm.card", "alsa.card")?,
        device: idx("api.alsa.pcm.device", "alsa.device")?,
        subdevice: idx("api.alsa.pcm.subdevice", "alsa.subdevice"),
        capture,
        channels,
    })
}

pub(crate) fn snapshot(graph: &Graph) -> Value {
    json!(
        graph
            .nodes
            .values()
            .filter_map(|node| {
                let ep = endpoint(graph, node)?;
                let label = storage::clean_label(node.prop("node.description").unwrap_or(""), 160);
                Some(json!({
                    "name": node.name,
                    "label": if label.is_empty() { &node.name } else { &label },
                    "direction": if ep.capture { "input" } else { "output" },
                    "identity": node.identity(graph),
                }))
            })
            .take(64)
            .collect::<Vec<_>>()
    )
}

macro_rules! alsa_api {
    ($($field:ident: $sym:literal => $sig:ty),+ $(,)?) => {
        struct Alsa { _lib: Library, $($field: $sig,)+ }
        fn alsa() -> Result<&'static Alsa> {
            static ALSA: OnceLock<std::result::Result<Alsa, ()>> = OnceLock::new();
            ALSA.get_or_init(|| unsafe {
                let _lib = Library::new("libasound.so.2").map_err(|_| ())?;
                Ok(Alsa { $($field: *_lib.get::<$sig>(concat!($sym, "\0").as_bytes()).map_err(|_| ())?,)+ _lib })
            }).as_ref().map_err(|()| Failure::new("unsupported", "ALSA hardware probing is unavailable"))
        }
    };
}

alsa_api! {
    open: "snd_pcm_open" => unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int,
    close: "snd_pcm_close" => unsafe extern "C" fn(*mut c_void) -> c_int,
    allocate: "snd_pcm_hw_params_malloc" => unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    free: "snd_pcm_hw_params_free" => unsafe extern "C" fn(*mut c_void),
    any: "snd_pcm_hw_params_any" => unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    channels: "snd_pcm_hw_params_set_channels" => unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint) -> c_int,
    lookup: "snd_pcm_format_value" => unsafe extern "C" fn(*const c_char) -> c_int,
    format: "snd_pcm_hw_params_set_format" => unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int,
    exact_rate: "snd_pcm_hw_params_test_rate" => unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint, c_int) -> c_int,
}

struct Guard<F: FnOnce()>(Option<F>);
impl<F: FnOnce()> Drop for Guard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

// Keep libasound optional and cached for process lifetime so ALSA global state is not leaked.
pub(crate) fn probe(ep: Endpoint) -> Result<Vec<Mode>> {
    let alsa = alsa()?;
    let name = match ep.subdevice {
        Some(sub) => format!("hw:{},{},{sub}", ep.card, ep.device),
        None => format!("hw:{},{}", ep.card, ep.device),
    };
    let name = CString::new(name).map_fail("invalid_params", "Invalid ALSA hardware name")?;
    // SAFETY: system libasound ABI cached for process lifetime; handles released LIFO via guards.
    unsafe {
        let mut pcm = null_mut();
        let status = (alsa.open)(&mut pcm, name.as_ptr(), i32::from(ep.capture), 1);
        if status < 0 {
            return if status == -libc::EBUSY || status == -libc::EAGAIN {
                fail("device_busy", "Pause audio on this device and try again")
            } else {
                fail(
                    "unavailable",
                    "Could not open this ALSA device for a format check",
                )
            };
        }
        let pcm = NonNull::new(pcm).or_fail(
            "unavailable",
            "Could not open this ALSA device for a format check",
        )?;
        let _pcm_guard = Guard(Some(|| {
            (alsa.close)(pcm.as_ptr());
        }));
        let mut hw = null_mut();
        if (alsa.allocate)(&mut hw) < 0 {
            return fail("io_error", "Could not allocate ALSA format parameters");
        }
        let hw =
            NonNull::new(hw).or_fail("io_error", "Could not allocate ALSA format parameters")?;
        let _hw_guard = Guard(Some(|| (alsa.free)(hw.as_ptr())));
        let (h, p) = (pcm.as_ptr(), hw.as_ptr());
        let mut modes = Vec::new();
        for format in Format::ALL {
            if (alsa.any)(h, p) < 0
                || ep.channels.is_some_and(|c| (alsa.channels)(h, p, c) < 0)
                || (alsa.format)(h, p, (alsa.lookup)(format.alsa().as_ptr())) < 0
            {
                continue;
            }
            modes.extend(
                RATES
                    .iter()
                    .filter(|&&rate| (alsa.exact_rate)(h, p, rate, 0) >= 0)
                    .map(|&rate| Mode { rate, format }),
            );
        }
        modes.sort_by_key(|m| m.rate);
        Ok(modes)
    }
}
