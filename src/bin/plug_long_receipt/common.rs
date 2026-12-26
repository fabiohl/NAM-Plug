// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::exit;

use neural_amp_modeler_rs::testing::receipt::LongPhaseReceipt;

use nam_plug::receipt::long_artifact::{ARTIFACT_EXERCISED_KEY, ARTIFACT_PATH_KEY};

pub(crate) const DEFAULT_OUT: &str = "target/logs/long-audit-receipt.jsonl";

const VALUE_LESS_FLAGS: &[&str] = &["strict", "package", "install", "certify", "bolt-relocs"];

pub(crate) fn parse_flags(
    args: &[String],
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut flags = std::collections::HashMap::new();
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let name = flag.strip_prefix("--").unwrap_or(flag.as_str()).to_string();
        if name.is_empty() {
            return Err(format!("{flag}: expected a flag name"));
        }
        if VALUE_LESS_FLAGS.contains(&name.as_str()) {
            flags.insert(name, String::new());
            continue;
        }
        let value = iter
            .next()
            .ok_or_else(|| format!("{flag} requires a value"))?;
        flags.insert(name, value.clone());
    }
    Ok(flags)
}

pub(crate) fn required<'a>(
    flags: &'a std::collections::HashMap<String, String>,
    name: &str,
) -> Result<&'a String, String> {
    flags
        .get(name)
        .ok_or_else(|| format!("missing required flag --{name}"))
}

pub(crate) fn render_with_plug_fields(
    receipt: &LongPhaseReceipt,
    artifact_path: Option<&str>,
    artifact_exercised: bool,
    run_id: Option<&str>,
) -> String {
    match serde_json::to_value(receipt) {
        Ok(mut value) => {
            if let Some(path) = artifact_path {
                value[ARTIFACT_PATH_KEY] = serde_json::Value::String(path.to_string());
                value[ARTIFACT_EXERCISED_KEY] = serde_json::Value::Bool(artifact_exercised);
            }
            if let Some(rid) = run_id {
                value["run_id"] = serde_json::Value::String(rid.to_string());
            }
            serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
        }
        Err(_) => "{}".to_string(),
    }
}

pub(crate) fn append_line(out: &str, line: &str) -> std::io::Result<()> {
    if let Some(parent) = Path::new(out).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(out)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")
}

pub(crate) fn write_file(out: &str, content: &str) -> std::io::Result<()> {
    if let Some(parent) = Path::new(out).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out, content)
}

pub(crate) fn die_usage(subcommand: &str, message: &str) -> ! {
    eprintln!("{subcommand}: {message}");
    eprintln!("Run `plug_long_receipt --help` for usage.");
    exit(2);
}
