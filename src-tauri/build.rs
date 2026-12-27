// SPDX-License-Identifier: Apache-2.0

fn main() {
    let _ = dotenvy::from_path("../.env");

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
    println!("cargo:rerun-if-changed=../.env");
    println!("cargo:rerun-if-env-changed=PUBLIC_KEY_BASE64");

    configure_duckdb_rpath(&profile);

    if profile != "release" && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        build_with_manifest_for_tests();
    } else {
        tauri_build::build();
    }
}

/// Tauri embeds its Windows manifest in the application only. Without it, a test
/// executable gets the old common controls and Windows refuses to load it
/// (STATUS_ENTRYPOINT_NOT_FOUND). Let the linker embed the same one everywhere;
/// released binaries keep the one from Tauri.
fn build_with_manifest_for_tests() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("windows-manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    let windows = tauri_build::WindowsAttributes::new_without_app_manifest();
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
        .expect("failed to run tauri-build");
}

/// Cargo 1.100 replaced the flat `target/<profile>/deps` layout with per-unit
/// `target/<profile>/build/<pkg>/<hash>/out` directories, so `libduckdb-sys`'s
/// copy in `target/<profile>/deps` is no longer on Cargo's runtime library path.
/// Embed rpath on Unix when dynamically linking DuckDB (never for release bins).
fn configure_duckdb_rpath(profile: &str) {
    if std::env::var_os("CARGO_CFG_UNIX").is_none()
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
        if let (Ok(target), Some(target_root)) = (
            std::env::var("TARGET"),
            std::env::var_os("CARGO_TARGET_DIR")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    out_path
                        .ancestors()
                        .find(|a| a.file_name().and_then(|n| n.to_str()) == Some("target"))
                        .map(std::path::Path::to_path_buf)
                }),
        ) {
            let download_target = target_root.join("duckdb-download").join(target);
            if let Ok(entries) = std::fs::read_dir(download_target) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path);
                    }
                }
            }
        }
    }

    for dir in dirs {
        let rpath = format!("-Wl,-rpath,{}", dir.display());
        if profile == "release" {
            println!("cargo:rustc-link-arg-tests={rpath}");
        } else {
            println!("cargo:rustc-link-arg={rpath}");
        }
    }
}
