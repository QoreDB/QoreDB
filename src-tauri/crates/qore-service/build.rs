// SPDX-License-Identifier: Apache-2.0

// Injects PUBLIC_KEY_BASE64 (read by license/key.rs via env!) at compile time.
fn main() {
    let _ = dotenvy::from_path("../../../.env");

    let key = std::env::var("PUBLIC_KEY_BASE64").unwrap_or_default();
    let profile = std::env::var("PROFILE").unwrap_or_default();

    if key.is_empty() {
        if profile == "release" {
            panic!(
                "PUBLIC_KEY_BASE64 must be set when building in release mode. \
                 Provide it via .env or the build environment."
            );
        }
        println!(
            "cargo:warning=PUBLIC_KEY_BASE64 is not set; using a zero key for development only. \
             Release builds will refuse to compile without it."
        );
        println!("cargo:rustc-env=PUBLIC_KEY_BASE64=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
    } else {
        println!("cargo:rustc-env=PUBLIC_KEY_BASE64={}", key);
    }
    println!("cargo:rerun-if-changed=../../../.env");
    println!("cargo:rerun-if-env-changed=PUBLIC_KEY_BASE64");

    configure_duckdb_rpath(&profile);
}

/// Cargo 1.100 no longer puts `target/<profile>/deps` on Cargo's runtime library
/// path, so `libduckdb-sys`'s prebuilt shared library copy needs an explicit
/// rpath on Unix for non-release builds when `duckdb-bundled` is not enabled.
fn configure_duckdb_rpath(profile: &str) {
    if profile == "release"
        || std::env::var_os("CARGO_CFG_UNIX").is_none()
        || std::env::var_os("CARGO_FEATURE_DUCKDB_BUNDLED").is_some()
    {
        return;
    }
    println!("cargo:rerun-if-env-changed=DUCKDB_LIB_DIR");

    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("DUCKDB_LIB_DIR") {
        if !dir.is_empty() {
            dirs.push(std::path::PathBuf::from(dir));
        }
    }
    if let Ok(out_dir) = std::env::var("OUT_DIR") {
        let out_path = std::path::Path::new(&out_dir);
        if let Some(deps_dir) = out_path
            .ancestors()
            .find(|a| a.file_name().and_then(|n| n.to_str()) == Some("build"))
            .and_then(|b| b.parent())
            .map(|p| p.join("deps"))
        {
            dirs.push(deps_dir);
        }
    }

    for dir in dirs {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
    }
}
