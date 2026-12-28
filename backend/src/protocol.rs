//! Versioned control messages. Native handles never cross this boundary.
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
pub const SNAPSHOT_CHUNK_BYTES: usize = 32 * 1024;

#[macro_export]
macro_rules! params {
    ($($vis:vis $name:ident { $($(#[$meta:meta])* $fvis:vis $field:ident : $ty:ty),* $(,)? }),* $(,)?) => {
        $(
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            $vis struct $name { $($(#[$meta])* $fvis $field: $ty),* }
        )*
    };
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub id: String,
    pub method: String,
    #[serde(default = "empty_params")]
    pub params: Value,
}
fn empty_params() -> Value {
    Value::Object(Default::default())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub code: String,
    pub message: String,
    /// "unknown" means a mutation might have landed; clients must resynchronize.
    pub outcome: String,
}
impl Failure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            outcome: "rejected".into(),
        }
    }
    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            code: "outcome_unknown".into(),
            message: message.into(),
            outcome: "unknown".into(),
        }
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Failure {}
impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::new("io_error", error.to_string())
    }
}
pub type Result<T> = std::result::Result<T, Failure>;

pub fn fail<T>(code: &str, message: impl Into<String>) -> Result<T> {
    Err(Failure::new(code, message))
}
pub fn unknown<T>(message: impl Into<String>) -> Result<T> {
    Err(Failure::unknown(message))
}

pub(crate) trait OptExt<T> {
    fn or_fail(self, code: &str, msg: &str) -> Result<T>;
    fn or_unknown(self, msg: &str) -> Result<T>;
}
impl<T> OptExt<T> for Option<T> {
    fn or_fail(self, code: &str, msg: &str) -> Result<T> {
        self.ok_or_else(|| Failure::new(code, msg))
    }
    fn or_unknown(self, msg: &str) -> Result<T> {
        self.ok_or_else(|| Failure::unknown(msg))
    }
}
pub(crate) trait ResExt<T> {
    fn map_fail(self, code: &str, msg: &str) -> Result<T>;
    fn map_unknown(self, msg: &str) -> Result<T>;
}
impl<T, E> ResExt<T> for std::result::Result<T, E> {
    fn map_fail(self, code: &str, msg: &str) -> Result<T> {
        self.map_err(|_| Failure::new(code, msg))
    }
    fn map_unknown(self, msg: &str) -> Result<T> {
        self.map_err(|_| Failure::unknown(msg))
    }
}
pub(crate) trait FailExt<T> {
    fn to_unknown(self) -> Result<T>;
}
impl<T> FailExt<T> for Result<T> {
    fn to_unknown(self) -> Result<T> {
        self.map_err(|e| Failure::unknown(e.message))
    }
}
pub(crate) fn only<T>(mut iter: impl Iterator<Item = T>) -> Option<T> {
    let first = iter.next()?;
    iter.next().is_none().then_some(first)
}

impl Request {
    pub fn decode(frame: &[u8]) -> Result<Self> {
        let req: Self = serde_json::from_slice(frame)
            .map_fail("invalid_request", "Expected a control request object")?;
        if req.version != PROTOCOL_VERSION {
            return fail("unsupported_version", "Unsupported protocol version");
        }
        if req.id.is_empty()
            || req.id.len() > 128
            || !req
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
        {
            return fail(
                "invalid_request",
                "Request id must be a short ASCII identifier",
            );
        }
        if req.method.is_empty()
            || req.method.len() > 128
            || !req
                .method
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b"._".contains(&b))
            || !req.params.is_object()
        {
            return fail("invalid_request", "Invalid method or parameters");
        }
        Ok(req)
    }
    pub fn params<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_value(self.params.clone())
            .map_fail("invalid_params", "Invalid command parameters")
    }
}

#[derive(Serialize)]
pub struct Response<'a> {
    version: u32,
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Failure>,
}
impl<'a> Response<'a> {
    pub fn new(id: Option<&'a str>, result: Result<Value>) -> Self {
        let (result, error) = match result {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e)),
        };
        Self {
            version: PROTOCOL_VERSION,
            id,
            result,
            error,
        }
    }
}

/// ASCII output lets QML bound raw chunks without corrupting UTF-8 split across
/// socket reads. JSON.parse restores escaped Unicode, including surrogate pairs.
pub fn encode(value: &impl Serialize) -> Result<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let raw =
        serde_json::to_string(value).map_fail("encoding_error", "Could not encode a response")?;
    let bytes = raw.as_bytes();
    let Some(mut i) = bytes.iter().position(|&b| b >= 0x80) else {
        return Ok(raw);
    };
    let mut out = Vec::with_capacity(bytes.len() + 64);
    let mut copied = 0;
    let mut units = [0u16; 2];
    while i < bytes.len() {
        out.extend_from_slice(&bytes[copied..i]);
        let ch = raw[i..].chars().next().unwrap();
        for &mut u in ch.encode_utf16(&mut units) {
            out.extend_from_slice(&[
                b'\\',
                b'u',
                HEX[((u >> 12) & 0xf) as usize],
                HEX[((u >> 8) & 0xf) as usize],
                HEX[((u >> 4) & 0xf) as usize],
                HEX[(u & 0xf) as usize],
            ]);
        }
        i += ch.len_utf8();
        copied = i;
        match bytes[i..].iter().position(|&b| b >= 0x80) {
            Some(rel) => i += rel,
            None => break,
        }
    }
    out.extend_from_slice(&bytes[copied..]);
    // SAFETY: `out` consists exclusively of ASCII slices and `\uXXXX` escapes.
    Ok(unsafe { String::from_utf8_unchecked(out) })
}

pub fn event(name: &str, data: Value) -> Value {
    serde_json::json!({"version": PROTOCOL_VERSION, "event": name, "data": data})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_bounded_typed_requests() {
        assert!(Request::decode(br#"{"version":1,"id":"qml-1","method":"health"}"#).is_ok());
        for frame in [
            r#"{"version":2,"id":"qml-1","method":"health"}"#,
            r#"{"version":1,"id":{},"method":"health"}"#,
            r#"{"version":1,"id":"","method":"health"}"#,
            r#"{"version":1,"id":"qml-1","method":"health","params":[]}"#,
            r#"{"version":1,"id":"qml-1","method":"health","extra":true}"#,
        ] {
            assert!(Request::decode(frame.as_bytes()).is_err(), "{frame}");
        }
    }
    #[test]
    fn unicode_is_ascii_on_wire_and_lossless_after_decoding() {
        let value = serde_json::json!({"label": "Cuffie 🎧 · 日本語", "text": "\"\\\n"});
        let encoded = encode(&value).unwrap();
        assert!(encoded.is_ascii());
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), value);
    }
    #[test]
    fn failures_distinguish_rejection_from_unknown_outcomes() {
        let reply = Response::new(Some("id"), Err(Failure::unknown("Connection lost")));
        let value = serde_json::to_value(reply).unwrap();
        assert_eq!(value["error"]["outcome"], "unknown");
        assert!(value.get("result").is_none());
    }
}
