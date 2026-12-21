// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Artifact validation: resolve the freshly built `.so`, compute
//! its SHA256, and ensure integration tests run against the real build
//! artifact, not a stale install or static-link path.
//!
//! # Architectural Rationale
//!
//! Static-link tests (`PluginEntry::load_from_clack`) exercise a compile-time
//! code path that can differ from the dynamically-loaded `.so`. Installed
//! binaries (`~/.clap/nam-plug.clap`) may be stale, hiding regressions. This
//! module forces every integration test to load the **freshly built artifact**
//! from the cargo target directory and records its SHA256 for CI traceability.

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

/// A validated CLAP plugin artifact with its resolved path and SHA256 hash.
#[derive(Debug, Clone)]
pub struct TestedArtifact {
    /// Absolute path to the `.so` file being tested.
    pub path: PathBuf,
    /// SHA256 hex digest of the binary contents.
    #[expect(
        dead_code,
        reason = "kept on TestedArtifact for provenance logging and diagnostics"
    )]
    pub sha256: String,
}

static CACHED_ARTIFACT: OnceLock<TestedArtifact> = OnceLock::new();

impl TestedArtifact {
    /// Resolves the freshly built CLAP plugin artifact and computes its SHA256.
    ///
    /// # Path resolution (in order)
    ///
    /// 1. `CLAP_PLUGIN_PATH` environment variable (explicit override).
    /// 2. `CARGO_TARGET_DIR` + `/release/libnam_plug.so` (cargo-managed
    ///    release build).
    /// 3. `target/release/libnam_plug.so` relative to `CARGO_MANIFEST_DIR`.
    /// 4. `target/release-nolto/libnam_plug.so` relative to `CARGO_MANIFEST_DIR`.
    /// 5. `target/debug/libnam_plug.so` relative to `CARGO_MANIFEST_DIR`.
    /// 6. `target/clap/release/libnam_plug.so`.
    /// 7. `target/clap/debug/libnam_plug.so`.
    ///
    /// # Panics
    ///
    /// Panics if no artifact can be found at any of the above paths.
    /// Callers must ensure a build has completed before running tests.
    pub fn resolve_and_hash() -> Self {
        CACHED_ARTIFACT
            .get_or_init(|| {
                let path = resolve_plugin_artifact_path();
                verify_artifact_freshness(&path);
                let sha256 = compute_sha256(&path);
                log::info!("CLAP plugin artifact: {}  SHA256: {sha256}", path.display());
                eprintln!(
                    "=== CLAP Artifact ===\npath: {}\nsha256: {sha256}",
                    path.display()
                );
                Self { path, sha256 }
            })
            .clone()
    }
}

/// True when strict artifact mode is active (`NAM_RT_STRICT=1` or
/// `NAM_REQUIRE_CPP_ORACLE=1`, both exported by `utils/tests-long.sh --strict`).
fn is_strict_artifact_mode() -> bool {
    env::var("NAM_RT_STRICT").as_deref() == Ok("1")
        || env::var("NAM_REQUIRE_CPP_ORACLE").as_deref() == Ok("1")
}

/// Fail-closed staleness gate. In strict mode the resolved artifact must
/// be newer than every source input it is compiled from; a stale `.so` aborts
/// the suite instead of being silently validated (defect: `ensure_clap_artifact`
/// used to accept any pre-existing artifact without rebuild).
pub fn verify_artifact_freshness(path: &Path) {
    if !is_strict_artifact_mode() {
        return;
    }
    if let Some(stale) = first_stale_source_input(path) {
        panic!(
            "STALE CLAP artifact (fail-closed staleness gate): '{}' is newer than {path:?}.\n\
             Rebuild with `cargo build --locked` before running the suite in strict mode;\
             a stale artifact is never validated.",
            stale.display()
        );
    }
    eprintln!(
        "CLAP artifact is fresh (strict staleness gate passed): {}",
        path.display()
    );
}

/// Returns the first source input that is strictly newer than `artifact`, or
/// `None` when the artifact is up to date. Inputs cover this crate's
/// `Cargo.toml`, `Cargo.lock`, `build.rs`, `.cargo/config.toml` and `src/**`,
/// plus the sibling `../NeuralAmpModeler-rs` tree (`Cargo.toml` +
/// `src/**`) when resolved as a local path dependency in `Cargo.lock`.
fn first_stale_source_input(artifact: &Path) -> Option<PathBuf> {
    let artifact_mtime = fs::metadata(artifact).ok()?.modified().ok()?;
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let mut inputs: Vec<PathBuf> = Vec::new();
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        let p = manifest_dir.join(name);
        if p.is_file() {
            inputs.push(p);
        }
    }
    let cargo_config = manifest_dir.join(".cargo/config.toml");
    if cargo_config.is_file() {
        inputs.push(cargo_config);
    }
    collect_source_inputs(&manifest_dir.join("src"), &mut inputs);
    let cargo_lock_path = manifest_dir.join("Cargo.lock");
    let engine_prov = nam_plug::receipt::build::extract_engine_provenance(&cargo_lock_path);
    if engine_prov.dependency_type == "workspace_or_path" {
        let sibling = manifest_dir.join("../NeuralAmpModeler-rs");
        if sibling.is_dir() {
            let sib_cargo = sibling.join("Cargo.toml");
            if sib_cargo.is_file() {
                inputs.push(sib_cargo);
            }
            collect_source_inputs(&sibling.join("src"), &mut inputs);
        }
    }
    stale_input_against(artifact_mtime, &inputs).map(PathBuf::from)
}

/// Recursively collects regular files under `root` into `out`.
fn collect_source_inputs(root: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_file() {
            out.push(path);
        } else if file_type.is_dir() {
            collect_source_inputs(&path, out);
        }
    }
}

/// Returns the first input whose mtime is strictly newer than
/// `artifact_mtime` (empty inputs or missing metadata ⇒ `None`).
fn stale_input_against(artifact_mtime: SystemTime, inputs: &[PathBuf]) -> Option<&Path> {
    inputs.iter().find_map(|p| {
        let newer = fs::metadata(p)
            .and_then(|m| m.modified())
            .map(|t| t > artifact_mtime)
            .unwrap_or(false);
        newer.then_some(p.as_path())
    })
}

/// Resolves the freshly built CLAP plugin `.so` path.
///
/// Priority:
/// 1. `CLAP_PLUGIN_UNDER_TEST` (authoritative explicit path)
/// 2. `CLAP_PLUGIN_PATH` (backwards compatibility override)
/// 3. Profile-specific target directories (CARGO_TARGET_DIR or target/)
///
/// **Does NOT fall back** to `~/.clap/nam-plug.clap` unless explicitly pointed to by
/// `CLAP_PLUGIN_UNDER_TEST`. In strict mode (`NAM_RT_STRICT=1` or `NAM_REQUIRE_CPP_ORACLE=1`),
/// missing explicit artifacts or profile mismatches fail immediately (fail-closed), and
/// `TestedArtifact::resolve_and_hash` additionally enforces the fail-closed staleness gate
/// (the `.so` must be newer than every source input it is compiled from).
pub fn resolve_plugin_artifact_path() -> PathBuf {
    let is_strict = is_strict_artifact_mode();

    // 1. Authoritative explicit override via CLAP_PLUGIN_UNDER_TEST
    if let Ok(custom) = env::var("CLAP_PLUGIN_UNDER_TEST") {
        let p = PathBuf::from(&custom);
        if p.exists() {
            eprintln!("Using CLAP_PLUGIN_UNDER_TEST: {}", p.display());
            return p;
        }
        if is_strict {
            panic!("CLAP_PLUGIN_UNDER_TEST={custom} does not exist (fail-closed strict mode)");
        }
        eprintln!("CLAP_PLUGIN_UNDER_TEST={custom} does not exist, falling back to build artifact");
    }

    // 2. Override via CLAP_PLUGIN_PATH (backwards compatibility)
    if let Ok(custom) = env::var("CLAP_PLUGIN_PATH") {
        let p = PathBuf::from(&custom);
        if p.exists() {
            eprintln!("Using CLAP_PLUGIN_PATH: {}", p.display());
            return p;
        }
        if is_strict {
            panic!("CLAP_PLUGIN_PATH={custom} does not exist (fail-closed strict mode)");
        }
        eprintln!("CLAP_PLUGIN_PATH={custom} does not exist, falling back to build artifact");
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));

    // Handle CARGO_TARGET_DIR separately (it may point to any directory)
    if let Ok(target_dir) = env::var("CARGO_TARGET_DIR") {
        for sub in [
            "release/libnam_plug.so",
            "release-nolto/libnam_plug.so",
            "debug/libnam_plug.so",
        ] {
            let p = PathBuf::from(&target_dir).join(sub);
            if p.exists() {
                eprintln!("Using CARGO_TARGET_DIR artifact: {}", p.display());
                return p;
            }
        }
    }

    let candidates: &[(&str, &str)] = &[
        ("target/release", "libnam_plug.so"),
        ("target/release-nolto", "libnam_plug.so"),
        ("target/debug", "libnam_plug.so"),
        ("target/release/deps", "libnam_plug.so"),
        ("target/debug/deps", "libnam_plug.so"),
        ("target/clap/release", "libnam_plug.so"),
        ("target/clap/debug", "libnam_plug.so"),
    ];

    for (dir, name) in candidates {
        let p = manifest_dir.join(dir).join(name);
        if p.exists() {
            eprintln!("Using build artifact: {}", p.display());
            return p;
        }
    }

    // Out of the regular target dirs but look for `target/clap-test/` as
    // a last resort for manually staged builds (no runner currently produces
    // this layout).
    let clap_test_release = manifest_dir.join("target/clap-test/release/libnam_plug.so");
    if clap_test_release.exists() {
        eprintln!("Using build artifact: {}", clap_test_release.display());
        return clap_test_release;
    }
    let clap_test_debug = manifest_dir.join("target/clap-test/debug/libnam_plug.so");
    if clap_test_debug.exists() {
        eprintln!("Using build artifact: {}", clap_test_debug.display());
        return clap_test_debug;
    }

    panic!(
        "CLAP plugin artifact not found.\n\
         Run `cargo build --release` or set CLAP_PLUGIN_UNDER_TEST.\n\
         Searched under CARGO_MANIFEST_DIR={manifest_dir:?}",
    );
}

/// Computes the SHA256 hex digest of a file.
///
/// Reads the file in chunks to avoid loading the entire binary into memory
/// at once (the CLAP `.so` is typically < 10 MiB, but this is defensive).
pub fn compute_sha256(path: &Path) -> String {
    let mut file = std::fs::File::open(path).unwrap_or_else(|e| {
        panic!("Failed to open artifact for hashing: {path:?}: {e}");
    });
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).unwrap_or_else(|e| {
            panic!("Failed to read artifact for hashing: {path:?}: {e}");
        });
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let hash = hasher.finalize();
    hash.iter().map(|b| format!("{b:02x}")).collect()
}
