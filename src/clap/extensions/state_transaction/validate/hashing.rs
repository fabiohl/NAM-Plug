// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::plugin::errors::{self, static_plugin_error};
use clack_plugin::prelude::*;
#[cfg(any(test, feature = "testing"))]
use sha2::{Digest, Sha256};
use std::path::Path;

/// Maximum allowed file size for hashing (256 MiB).
pub(crate) const MAX_FILE_HASH_SIZE: u64 = 256 * 1024 * 1024;

/// Computes the SHA-256 hex digest of a file's raw bytes in streaming chunks.
///
/// Retained for tests/diagnostics; production model loads hash the single
/// in-memory read via [`compute_bytes_hash`].
#[cfg(any(test, feature = "testing"))]
pub(crate) fn compute_file_hash(path: &Path) -> Result<String, PluginError> {
    use std::io::Read;

    let metadata = std::fs::metadata(path).map_err(|e| {
        static_plugin_error(
            errors::assets::HASH_METADATA_FAILED,
            format_args!("{path:?}: {e}"),
        )
    })?;

    if !metadata.file_type().is_file() {
        return Err(static_plugin_error(
            errors::assets::HASH_TARGET_NOT_REGULAR_FILE,
            format_args!("{path:?}"),
        ));
    }

    if metadata.len() > MAX_FILE_HASH_SIZE {
        return Err(static_plugin_error(
            errors::assets::HASH_FILE_TOO_LARGE,
            format_args!(
                "{} bytes > {MAX_FILE_HASH_SIZE} bytes: {path:?}",
                metadata.len()
            ),
        ));
    }

    let file = std::fs::File::open(path).map_err(|e| {
        static_plugin_error(
            errors::assets::HASH_OPEN_FAILED,
            format_args!("{path:?}: {e}"),
        )
    })?;

    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total_read: u64 = 0;

    loop {
        let bytes_read = reader.read(&mut buffer).map_err(|e| {
            static_plugin_error(
                errors::assets::HASH_READ_FAILED,
                format_args!("{path:?}: {e}"),
            )
        })?;

        if bytes_read == 0 {
            break;
        }

        total_read += bytes_read as u64;
        if total_read > MAX_FILE_HASH_SIZE {
            return Err(static_plugin_error(
                errors::assets::HASH_STREAM_TOO_LARGE,
                format_args!("{MAX_FILE_HASH_SIZE} bytes: {path:?}"),
            ));
        }

        hasher.update(&buffer[..bytes_read]);
    }

    let hash = hasher.finalize();
    // Lowercase hex via a 16-entry table instead of `format!` per byte: the
    // digest is on the hot state-restore path and per-byte formatting would
    // allocate 32 throwaway strings. Output is byte-identical to `{b:02x}`.
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut digest = String::with_capacity(hash.len() * 2);
    for &b in hash.iter() {
        digest.push(HEX[(b >> 4) as usize] as char);
        digest.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(digest)
}

/// Returns true when `digest` is exactly 64 hex characters — the canonical
/// SHA-256 hex form produced by [`compute_file_hash`].
pub(crate) fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Computes the SHA-256 hex digest of a byte slice in memory.
pub(crate) fn compute_bytes_hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    let hash = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut digest = String::with_capacity(hash.len() * 2);
    for &b in hash.iter() {
        digest.push(HEX[(b >> 4) as usize] as char);
        digest.push(HEX[(b & 0x0f) as usize] as char);
    }
    digest
}

/// Reads a model file exactly once (regular file, bounded by
/// [`MAX_FILE_HASH_SIZE`]) and returns its bytes plus SHA-256 digest.
///
/// Reusing this buffer for hashing and model construction eliminates the
/// double/triple disk read and the TOCTOU window between them.
pub(crate) fn read_model_file_bytes(path: &Path) -> Result<(Vec<u8>, String), PluginError> {
    let bytes = read_ir_file_bytes(path)?;
    let hash = compute_bytes_hash(&bytes);
    Ok((bytes, hash))
}

/// Reads a file into a byte buffer bounded by [`MAX_FILE_HASH_SIZE`].
pub(crate) fn read_ir_file_bytes(path: &Path) -> Result<Vec<u8>, PluginError> {
    use std::io::Read;

    let metadata = std::fs::metadata(path).map_err(|e| {
        static_plugin_error(
            errors::assets::HASH_METADATA_FAILED,
            format_args!("{path:?}: {e}"),
        )
    })?;

    if !metadata.file_type().is_file() {
        return Err(static_plugin_error(
            errors::assets::HASH_TARGET_NOT_REGULAR_FILE,
            format_args!("{path:?}"),
        ));
    }

    let file_size = metadata.len();
    if file_size > MAX_FILE_HASH_SIZE {
        return Err(static_plugin_error(
            errors::assets::HASH_FILE_TOO_LARGE,
            format_args!("{path:?} ({file_size} > {MAX_FILE_HASH_SIZE})"),
        ));
    }

    let mut file = std::fs::File::open(path).map_err(|e| {
        static_plugin_error(
            errors::assets::HASH_OPEN_FAILED,
            format_args!("{path:?}: {e}"),
        )
    })?;

    // Cap the allocation at `MAX_FILE_HASH_SIZE + 1`: metadata can be stale
    // (the file may grow between `metadata()` and the read), and an unbounded
    // `read_to_end` would let a hostile asset exhaust memory.
    let mut data = Vec::with_capacity(file_size as usize);
    file.by_ref()
        .take(MAX_FILE_HASH_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(|e| {
            static_plugin_error(
                errors::assets::HASH_READ_FAILED,
                format_args!("{path:?}: {e}"),
            )
        })?;
    if data.len() as u64 > MAX_FILE_HASH_SIZE {
        return Err(static_plugin_error(
            errors::assets::HASH_FILE_TOO_LARGE,
            format_args!("{path:?} grew past {MAX_FILE_HASH_SIZE} bytes while reading"),
        ));
    }

    Ok(data)
}
