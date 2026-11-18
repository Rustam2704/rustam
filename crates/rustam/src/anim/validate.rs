use flate2::read::GzDecoder;
use serde_json::Value;
use std::io::Read;

// p7 on 2026-11-18: a 634-contour, 255 KiB photo took 4.5–11 ms;
// the simple dot took about 5 µs. These bounds keep assets near the cheap case.
pub const MAX_CONTOURS: usize = 200;
pub const MAX_JSON_BYTES: u64 = 256 * 1024;

pub fn check_tgs(bytes: &[u8]) -> Result<(), String> {
    let mut json = Vec::new();
    GzDecoder::new(bytes)
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut json)
        .map_err(|e| format!("invalid gzip: {e}"))?;
    if json.len() as u64 > MAX_JSON_BYTES {
        return Err(format!("JSON exceeds {MAX_JSON_BYTES} bytes"));
    }
    let value: Value = serde_json::from_slice(&json).map_err(|e| format!("invalid Lottie JSON: {e}"))?;
    let fps = value.get("fr").and_then(Value::as_f64).unwrap_or(0.0);
    let ip = value.get("ip").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let op = value.get("op").and_then(Value::as_f64).unwrap_or(f64::NAN);
    if !fps.is_finite() || fps <= 0.0 || !ip.is_finite() || !op.is_finite() || op <= ip {
        return Err("missing or invalid frame rate or duration (fr, ip, op)".into());
    }
    if value.get("assets").and_then(Value::as_array).is_some_and(|assets| {
        assets.iter().any(|a| a.get("p").is_some() || a.get("u").is_some() || a.get("e").is_some())
    }) {
        return Err("raster image asset is unsupported by tlottie".into());
    }
    fn visit(v: &Value, contours: &mut usize) -> Result<(), String> {
        match v {
            Value::Object(map) => {
                if map.get("ty").and_then(Value::as_i64) == Some(2) {
                    return Err("image layer is unsupported by tlottie".into());
                }
                if map.get("ty").and_then(Value::as_str).is_some_and(|ty| matches!(ty, "sh" | "el" | "rc" | "sr")) {
                    *contours += 1;
                    if *contours > MAX_CONTOURS {
                        return Err(format!("too many contours: more than {MAX_CONTOURS}"));
                    }
                }
                for child in map.values() { visit(child, contours)?; }
            }
            Value::Array(items) => for child in items { visit(child, contours)?; },
            _ => {}
        }
        Ok(())
    }
    visit(&value, &mut 0)
}
