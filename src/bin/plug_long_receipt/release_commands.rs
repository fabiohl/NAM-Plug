// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::env;
use std::path::{Path, PathBuf};
use std::process::exit;

use crate::common::{die_usage, parse_flags, required, write_file};

pub(crate) fn cmd_smoke_load(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("smoke-load", &e),
    };
    let artifact = match required(&flags, "artifact") {
        Ok(v) => PathBuf::from(v),
        Err(e) => die_usage("smoke-load", &e),
    };

    if !artifact.exists() {
        eprintln!("smoke-load: artifact not found: {}", artifact.display());
        exit(1);
    }

    let c_path = match std::ffi::CString::new(artifact.to_string_lossy().as_bytes()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("smoke-load: invalid path string: {e}");
            exit(1);
        }
    };

    // SAFETY: dlopen is standard POSIX dynamic library loading with RTLD_NOW | RTLD_LOCAL.
    let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: dlerror retrieves the dynamic linker error string.
        let err_str = unsafe {
            let err = libc::dlerror();
            if err.is_null() {
                "unknown dlopen error".to_string()
            } else {
                std::ffi::CStr::from_ptr(err).to_string_lossy().into_owned()
            }
        };
        eprintln!(
            "smoke-load: dlopen failed for {}: {err_str}",
            artifact.display()
        );
        exit(1);
    }

    let symbol = std::ffi::CString::new("clap_entry").expect("valid CString");
    // SAFETY: dlsym looks up the exported CLAP entry point symbol in the loaded library.
    let sym = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if sym.is_null() {
        eprintln!(
            "smoke-load: symbol 'clap_entry' not found in {}",
            artifact.display()
        );
        // SAFETY: close handle before exiting
        unsafe {
            libc::dlclose(handle);
        }
        exit(1);
    }

    // SAFETY: dlclose releases the library handle.
    unsafe {
        libc::dlclose(handle);
    }

    println!("SMOKE_LOAD: PASS (dlopen OK, clap_entry resolved)");
    exit(0);
}

pub(crate) fn cmd_verify_release(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("verify-release", &e),
    };
    let release = flags
        .get("release-receipt")
        .cloned()
        .unwrap_or_else(|| "target/dist/release-receipt.json".to_string());
    let artifact = flags
        .get("artifact")
        .cloned()
        .unwrap_or_else(|| "target/dist/nam_plug.clap".to_string());
    match nam_plug::receipt::release::verify_release_receipt(
        Path::new(&release),
        Path::new(&artifact),
    ) {
        Ok(sha) => {
            println!("{sha}");
            exit(0);
        }
        Err(problems) => {
            for problem in &problems {
                eprintln!("verify-release: {problem}");
            }
            eprintln!("RELEASE_VERIFY: FAIL reasons={}", problems.len());
            exit(1);
        }
    }
}

pub(crate) fn cmd_flatpak_path(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("flatpak-path", &e),
    };
    let release = flags
        .get("release-receipt")
        .cloned()
        .unwrap_or_else(|| "target/dist/release-receipt.json".to_string());
    match nam_plug::receipt::release::declared_flatpak_path(Path::new(&release)) {
        Ok(Some(path)) => {
            println!("{path}");
            exit(0);
        }
        Ok(None) => exit(3),
        Err(e) => {
            eprintln!("flatpak-path: cannot read {release}: {e}");
            exit(1);
        }
    }
}

pub(crate) fn cmd_flatpak_compat_path(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("flatpak-compat-path", &e),
    };
    let release = flags
        .get("release-receipt")
        .cloned()
        .unwrap_or_else(|| "target/dist/release-receipt.json".to_string());
    match nam_plug::receipt::release::declared_flatpak_compat_path(Path::new(&release)) {
        Ok(Some(path)) => {
            println!("{path}");
            exit(0);
        }
        Ok(None) => exit(3),
        Err(e) => {
            eprintln!("flatpak-compat-path: cannot read {release}: {e}");
            exit(1);
        }
    }
}

pub(crate) fn cmd_certify(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("certify", &e),
    };
    let artifact = flags
        .get("artifact")
        .cloned()
        .unwrap_or_else(|| "target/dist/nam_plug.clap".to_string());
    let build_receipt_path = flags
        .get("build-receipt")
        .cloned()
        .unwrap_or_else(|| "target/dist/build-receipt.json".to_string());
    let long_receipt_path = flags
        .get("long-receipt")
        .cloned()
        .unwrap_or_else(|| "target/logs/long-audit-receipt.jsonl".to_string());
    let out = flags
        .get("out")
        .cloned()
        .unwrap_or_else(|| "target/dist/release-receipt.json".to_string());
    let strict = flags.contains_key("strict");
    let run_id = flags
        .get("run-id")
        .cloned()
        .or_else(|| env::var("NAM_RUN_ID").ok());

    let release_receipt = nam_plug::receipt::release::evaluate_certification(
        Path::new(&artifact),
        Path::new(&build_receipt_path),
        Path::new(&long_receipt_path),
        strict,
        run_id.as_deref(),
    );

    let json = match serde_json::to_string_pretty(&release_receipt) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("certify: failed to serialize release receipt: {e}");
            exit(1);
        }
    };

    if let Err(e) = write_file(&out, &json) {
        eprintln!("certify: failed to write {out}: {e}");
        exit(1);
    }

    if release_receipt.status == "CERTIFIED" {
        println!(
            "CERTIFIED: PASS log={out} sha256={}",
            release_receipt.artifacts.artifact_sha256
        );
        exit(0);
    } else {
        eprintln!(
            "REJECTED: FAIL log={out} reasons={}",
            release_receipt.reasons.join("; ")
        );
        exit(1);
    }
}
