//! Build-time playback limits, for a build made for one device:
//!   CATTUBE_MAX_HEIGHT=1080    the highest resolution offered and played
//!                              (4320, 2160, 1440, 1080, 720 or 480)
//!   CATTUBE_CODECS=avc,vp9     the only video codecs offered and played
//!                              (any of av1, vp9, avc; h264 = avc)
//! Unset or empty, nothing is limited. A wrong value stops the build.
use std::{env, fs, path::PathBuf};

const HEIGHTS: [u32; 6] = [4320, 2160, 1440, 1080, 720, 480];

fn max_height() -> u32 {
    let Some(raw) = env::var("CATTUBE_MAX_HEIGHT")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
    else {
        return 0;
    };
    let h = match raw.as_str() {
        "8k" => 4320,
        "4k" => 2160,
        v => v.strip_suffix('p').unwrap_or(v).parse().unwrap_or(0),
    };
    assert!(
        HEIGHTS.contains(&h),
        "CATTUBE_MAX_HEIGHT: {raw:?} is not one of 4320, 2160, 1440, 1080, 720, 480"
    );
    h
}

fn codecs() -> Vec<&'static str> {
    let raw = env::var("CATTUBE_CODECS").unwrap_or_default();
    let mut want = Vec::new();
    for name in raw
        .split([',', ' ', ';'])
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty())
    {
        let codec = match name.as_str() {
            "av1" | "av01" => "Av1",
            "vp9" | "vp09" => "Vp9",
            "avc" | "h264" | "h.264" | "avc1" => "Avc",
            _ => panic!("CATTUBE_CODECS: unknown codec {name:?} (use av1, vp9 or avc)"),
        };
        want.push(codec);
    }
    // In Codec::ALL's order; empty means all of them.
    ["Av1", "Vp9", "Avc"]
        .into_iter()
        .filter(|c| want.is_empty() || want.contains(c))
        .collect()
}

fn main() {
    println!("cargo:rerun-if-env-changed=CATTUBE_MAX_HEIGHT");
    println!("cargo:rerun-if-env-changed=CATTUBE_CODECS");
    let codecs: Vec<String> = codecs().iter().map(|c| format!("Codec::{c}")).collect();
    let code = format!(
        "BuildLimits {{ max_height: {}, codecs: &[{}] }}\n",
        max_height(),
        codecs.join(", ")
    );
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("build_limits.rs");
    fs::write(out, code).unwrap();
}
