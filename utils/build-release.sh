#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
# build-release.sh — Compila e empacota artefato release canônico (nam_plug.clap). Classe C.
# Uso: utils/build-release.sh [--strict] [--package] [--certify] [--install (com --certify)] [-h|--help]
# Orçamento: 1000
set -x; PS4='+ ${BASH_SOURCE##*/}:${LINENO}: '
set -euo pipefail
cd "$(dirname "$0")/.."
. utils/_lib.sh

SCRIPT_NAME="build-release"
SCRIPT_DIR="utils"
PROJECT_DIR="$(pwd)"
DIST_DIR="$PROJECT_DIR/target/dist"
CLAP_TARGET="$DIST_DIR/nam_plug.clap"
CLAP_SHA_FILE="$DIST_DIR/nam_plug.clap.sha256"
BUILD_RECEIPT="$DIST_DIR/build-receipt.json"

# CLI flag parsing (Constitution §4.1 canonical flags only)
DO_STRICT=0
DO_PACKAGE=false
DO_INSTALL=false
DO_CERTIFY=false

show_help() {
    cat << 'EOF'
NAM-Plug Release Build Script (Canonical Class C)

Usage:
  utils/build-release.sh [flags]

Canonical Flags:
  --strict       Fail-closed mode: any optimization or verification gap aborts with exit code 1.
  --package      Generate distribution tarball (.tar.zst) and Flatpak extension (.flatpak) in target/dist/.
  --certify      Do not compile; strictly validate and certify canonical artifacts against receipts.
  --install      Only with --certify: install the certified CLAP plugin into ~/.clap/ (and the Flatpak bundle, if declared).
  -h, --help     Show this help message.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --strict)
            DO_STRICT=1
            STRICT=1
            shift
            ;;
        --package)
            DO_PACKAGE=true
            shift
            ;;
        --install)
            DO_INSTALL=true
            shift
            ;;
        --certify)
            DO_CERTIFY=true
            shift
            ;;
        -h|--help)
            show_help
            exit 0
            ;;
        *)
            usage_fail "build-release.sh: flag desconhecida '$1' (permitidas: --strict, --package, --install, --certify, -h, --help)"
            ;;
    esac
done
if [ "$DO_INSTALL" = true ] && [ "$DO_CERTIFY" != true ]; then
    usage_fail "build-release.sh: --install exige --certify"
fi

# When reconciling via --certify, reuse the existing build run id so the independent
# build, long-audit, and certify steps match even without an exported NAM_RUN_ID.
if [ "$DO_CERTIFY" = true ] && [ -z "${NAM_RUN_ID:-}" ]; then
    if [ -s "$LOG_DIR/build-run-id" ]; then
        IFS= read -r NAM_RUN_ID < "$LOG_DIR/build-run-id" || true
        export NAM_RUN_ID
    elif [ -s "$BUILD_RECEIPT" ]; then
        NAM_RUN_ID=$(sed -n -E 's/.*"run_id": "([^"]+)".*/\1/p' "$BUILD_RECEIPT" | head -n1)
        [ -n "$NAM_RUN_ID" ] && export NAM_RUN_ID
    fi
fi

lib_init

PARANOID_ORIG=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 2)
restore_paranoid() {
    local cur
    cur=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 2)
    if [ "$cur" != "$PARANOID_ORIG" ]; then
        if ! sudo -n sysctl -q -w kernel.perf_event_paranoid="$PARANOID_ORIG" 2>/dev/null; then
            if [ "${FINISHED:-0}" = 1 ]; then
                echo "WARN: perf_event_paranoid not restored after RESULT" >&2
            else
                gap "bolt_optimize:perf_paranoid_not_restored"
            fi
        fi
    fi
}
trap restore_paranoid EXIT
trap 'restore_paranoid; trap_fail $?' ERR
if [ "$DO_CERTIFY" != true ] && [ "$PARANOID_ORIG" -gt 1 ]; then
    sudo -n sysctl -q -w kernel.perf_event_paranoid=1 2>/dev/null || true
fi
mkdir -p "$DIST_DIR" "$LOG_DIR"
if [ "$DO_CERTIFY" != true ]; then
    # Never let a failed build inherit the previous build's run id or receipt.
    rm -f "$LOG_DIR/build-run-id" "$BUILD_RECEIPT"
fi

# install_certified <receipt-bin> — instala somente após verify-release (CERTIFIED, SHA e pacotes).
install_certified() {
    local bin=$1 log="$LOG_DIR/build-release-install_artifact.log" sha stage frc=0 cfrc=0 fpath compat_fpath dest="${HOME}/.clap/nam_plug.clap"
    phase "install_artifact"
    if ! sha=$("$bin" verify-release --release-receipt "target/dist/release-receipt.json" --artifact "$CLAP_TARGET" 2>"$log"); then
        FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=1 log=$log"; finish || true; exit 1
    fi
    mkdir -p "${HOME}/.clap"
    stage=$(mktemp "${HOME}/.clap/.nam_plug.XXXXXX")
    if ! { cp "$CLAP_TARGET" "$stage" && chmod 755 "$stage" && mv -T "$stage" "$dest"; } >> "$log" 2>&1; then
        rm -f "$stage"; FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=1 log=$log"; finish || true; exit 1
    fi
    if [ "$(sha256sum "$dest" | cut -d' ' -f1)" != "$sha" ]; then
        FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=1 log=$log"; finish || true; exit 1
    fi
    echo "installed: $dest sha256=$sha" >> "$log"
    fpath=$("$bin" flatpak-path --release-receipt "target/dist/release-receipt.json" 2>>"$log") || frc=$?
    if [ "$frc" -eq 0 ]; then
        if ! flatpak install --user --reinstall -y "$fpath" >> "$log" 2>&1; then
            FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=1 log=$log"; finish || true; exit 1
        fi
        echo "flatpak installed: $fpath" >> "$log"
        compat_fpath=$("$bin" flatpak-compat-path --release-receipt "target/dist/release-receipt.json" 2>>"$log") || cfrc=$?
        if [ "$cfrc" -eq 0 ]; then
            if ! flatpak install --user --reinstall -y "$compat_fpath" >> "$log" 2>&1; then
                FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=1 log=$log"; finish || true; exit 1
            fi
            echo "flatpak compat installed: $compat_fpath" >> "$log"
        elif [ "$cfrc" -ne 3 ]; then
            FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=$cfrc log=$log"; finish || true; exit 1
        fi
    elif [ "$frc" -ne 3 ]; then
        FAILS+=("install_artifact"); emit "PHASE: install_artifact FAIL rc=$frc log=$log"; finish || true; exit 1
    fi
    ok "installed: $dest (sha256=$sha)"
    emit "PHASE: install_artifact PASS log=$log"
}

# -----------------------------------------------------------------------------
# MODE: --certify (Pure receipt & artifact validation without compilation)
# -----------------------------------------------------------------------------
if [ "$DO_CERTIFY" = true ]; then
    # A failed certification must not leave a previous CERTIFIED receipt behind.
    rm -f "target/dist/release-receipt.json"
    phase "certify"
    if [ -f "$LOG_DIR/tests-long-status.tsv" ] && grep -q 'scope=partial' "$LOG_DIR/tests-long-status.tsv"; then
        FAILS+=("certify")
        emit "PHASE: certify FAIL rc=1 log=$LOG_DIR/build-release-certify.log (tests-long ran with partial scope)"
        finish || true
        exit 1
    fi
    CERT_ARGS=("--artifact" "$CLAP_TARGET" "--build-receipt" "$BUILD_RECEIPT")
    if [ "$DO_STRICT" -eq 1 ]; then
        CERT_ARGS+=("--strict")
    fi
    if [ -n "${NAM_RUN_ID:-}" ]; then
        CERT_ARGS+=("--run-id" "$NAM_RUN_ID")
    fi

    CERT_BIN=""
    for cand in \
        "${CARGO_TARGET_DIR:-$PROJECT_DIR/target}/debug/plug_long_receipt" \
        "${CARGO_TARGET_DIR:-$PROJECT_DIR/target}/release/plug_long_receipt" \
        "$PROJECT_DIR/target/debug/plug_long_receipt" \
        "$PROJECT_DIR/target/release/plug_long_receipt" \
        "$PROJECT_DIR/target/long/debug/plug_long_receipt" \
        "$PROJECT_DIR/target/long/release/plug_long_receipt"; do
        if [ -x "$cand" ]; then
            CERT_BIN="$cand"
            break
        fi
    done

    RC=0
    if [ -z "$CERT_BIN" ]; then
        FAILS+=("certify-verifier-missing")
        emit "PHASE: certify FAIL rc=2 log=none (plug_long_receipt unavailable; --certify never recompiles)"
        finish
        exit 1
    fi
    set +e
    "$CERT_BIN" certify "${CERT_ARGS[@]}" 2>&1 | tee "$LOG_DIR/build-release-certify.log"
    pipestatus=("${PIPESTATUS[@]}")
    set -e
    RC=${pipestatus[0]}
    TRC=${pipestatus[1]}

    if [ "$RC" -ne 0 ]; then
        rm -f "target/dist/release-receipt.json"
        FAILS+=("certify")
        emit "PHASE: certify FAIL rc=$RC log=$LOG_DIR/build-release-certify.log"
    elif [ "$TRC" -ne 0 ]; then
        rm -f "target/dist/release-receipt.json"
        FAILS+=("certify-log")
        emit "PHASE: certify FAIL rc=$TRC log=$LOG_DIR/build-release-certify.log (tee)"
    else
        emit "PHASE: certify PASS log=$LOG_DIR/build-release-certify.log"
        if [ "$DO_INSTALL" = true ]; then install_certified "$CERT_BIN"; fi
    fi
    finish
    exit $?
fi

# -----------------------------------------------------------------------------
# PHASE 1: Environment & Tool Verification
# -----------------------------------------------------------------------------
phase "env_verify"
ENV_LOG="$LOG_DIR/build-release-env_verify.log"
{
    command -v cargo >/dev/null || { echo "cargo missing"; exit 1; }
    command -v nm >/dev/null || { echo "nm missing"; exit 1; }
    command -v readelf >/dev/null || { echo "readelf missing"; exit 1; }
    command -v strip >/dev/null || { echo "strip missing"; exit 1; }

    cargo --version
} 2>&1 | tee "$ENV_LOG"

VERSION=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml 2>/dev/null || echo "1.0.0")
case "$(uname -m)" in
    x86_64)  ARCH_TAG="linux-x86_64" ;;
    aarch64) ARCH_TAG="linux-aarch64" ;;
    *)
        echo "Unsupported host architecture: $(uname -m) (expected x86_64 or aarch64)" >&2
        exit 2
        ;;
esac
ARCHIVE_NAME="nam-plug-${VERSION}-${ARCH_TAG}"
TARBALL="$DIST_DIR/${ARCHIVE_NAME}.tar.zst"
FLATPAK_BUNDLE="$DIST_DIR/${ARCHIVE_NAME}.flatpak"

# Git provenance
GIT_COMMIT="unknown"
GIT_BRANCH="unknown"
GIT_DIRTY=false
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    GIT_COMMIT=$(git rev-parse HEAD 2>/dev/null || echo "unknown")
    GIT_BRANCH=$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo "unknown")
    if [ -n "$(git status --porcelain 2>/dev/null || true)" ]; then
        GIT_DIRTY=true
        if [ "$DO_STRICT" -eq 1 ]; then
            FAILS+=("dirty_worktree")
            emit "PHASE: env_verify FAIL dirty worktree in strict mode"
            finish
            exit 1
        fi
    fi
fi

# Disable symbol stripping during release compilation so BOLT can reorder symbols.
# Final artifact is stripped explicitly in deliver_artifact.
export CARGO_PROFILE_DIST_STRIP="false"
export CARGO_PROFILE_BENCH_STRIP="false"

# Pre-build plug_long_receipt tool in dev profile (reused by build-env-audit,
# capture-compile, tests-long.sh and --certify)
if ! cargo build --locked --features testing --bin plug_long_receipt >> "$ENV_LOG" 2>&1; then
    FAILS+=("env_verify")
    emit "PHASE: env_verify FAIL rc=1 log=$ENV_LOG (failed to build plug_long_receipt)"
    finish
    die "cannot build the typed receipt tool (plug_long_receipt)"
fi
RECEIPT_BIN="${CARGO_TARGET_DIR:-$PROJECT_DIR/target}/debug/plug_long_receipt"
if [ "$DO_STRICT" -eq 1 ] && ! "$RECEIPT_BIN" engine-check --strict >> "$ENV_LOG" 2>&1; then
    echo "ERROR: --strict rejected unpinned or dirty engine provenance (see $ENV_LOG)" >&2
    FAILS+=("env_verify")
    emit "PHASE: env_verify FAIL rc=1 log=$ENV_LOG (unpinned or dirty engine)"
    finish
    exit 1
fi

# Audit build environment & Cargo configs before any artifact compilation.
# Fails closed on conflicting CARGO_ENCODED_RUSTFLAGS, unprovable wrappers,
# profile/target-linker overrides, or unparseable external Cargo configs.
EFFECTIVE_RUSTC=""
RUST_HOST=""
CONFIG_RUSTFLAGS=""
if ! AUDIT_OUT=$("$RECEIPT_BIN" build-env-audit --project-dir "$PROJECT_DIR" 2>>"$ENV_LOG"); then
    FAILS+=("env_verify")
    emit "PHASE: env_verify FAIL rc=1 log=$ENV_LOG (build environment audit rejected)"
    finish
    exit 1
fi
printf '%s\n' "$AUDIT_OUT" >> "$ENV_LOG"
while IFS='=' read -r k v; do
    case "$k" in
        RUSTC_BIN) EFFECTIVE_RUSTC="$v" ;;
        RUSTC_HOST) RUST_HOST="$v" ;;
        CONFIG_RUSTFLAGS) CONFIG_RUSTFLAGS="$v" ;;
    esac
done <<< "$AUDIT_OUT"
if [ -z "$EFFECTIVE_RUSTC" ] || [ -z "$CONFIG_RUSTFLAGS" ]; then
    FAILS+=("env_verify")
    emit "PHASE: env_verify FAIL rc=1 log=$ENV_LOG (incomplete build-env-audit output)"
    finish
    exit 1
fi
ORIG_RUSTFLAGS="${RUSTFLAGS:-}"
BASE_RUSTFLAGS="$CONFIG_RUSTFLAGS $ORIG_RUSTFLAGS"

# Toolchain detection for PGO & BOLT (using the audited effective compiler)
RUST_SYSROOT="$("$EFFECTIVE_RUSTC" --print sysroot 2>/dev/null || echo "")"
LLVM_PROFDATA=""
if [ -n "$RUST_SYSROOT" ] && [ -x "$RUST_SYSROOT/lib/rustlib/$RUST_HOST/bin/llvm-profdata" ]; then
    LLVM_PROFDATA="$RUST_SYSROOT/lib/rustlib/$RUST_HOST/bin/llvm-profdata"
elif command -v llvm-profdata >/dev/null 2>&1; then
    LLVM_PROFDATA="llvm-profdata"
fi

LLVM_BOLT=""
for candidate in llvm-bolt llvm-bolt-22 llvm-bolt-21 llvm-bolt-20 llvm-bolt-19 llvm-bolt-18; do
    if command -v "$candidate" >/dev/null 2>&1; then
        LLVM_BOLT="$candidate"
        break
    fi
done
if [ -z "$LLVM_BOLT" ]; then
    for candidate in /usr/lib/llvm-*/bin/llvm-bolt; do
        if [ -x "$candidate" ]; then LLVM_BOLT="$candidate"; break; fi
    done
fi

MERGE_FDATA=""
for candidate in merge-fdata merge-fdata-22 merge-fdata-21 merge-fdata-20 merge-fdata-19 merge-fdata-18; do
    if command -v "$candidate" >/dev/null 2>&1; then
        MERGE_FDATA="$candidate"
        break
    fi
done
if [ -z "$MERGE_FDATA" ]; then
    for candidate in /usr/lib/llvm-*/bin/merge-fdata; do
        if [ -x "$candidate" ]; then MERGE_FDATA="$candidate"; break; fi
    done
fi

OBJDUMP_TOOL=""
for candidate in llvm-objdump objdump; do
    if command -v "$candidate" >/dev/null 2>&1; then
        OBJDUMP_TOOL="$candidate"
        break
    fi
done

CEREMONY_RECEIPT="$LOG_DIR/ab-opt-ceremony-receipt.json"
CEREMONY_PREFLIGHT_VERDICT=""
if [ -f "$CEREMONY_RECEIPT" ]; then
    CEREMONY_PREFLIGHT_LOG="$LOG_DIR/build-release-ceremony_preflight.log"
    if ! CEREMONY_PREFLIGHT_VERDICT=$("$RECEIPT_BIN" \
        ceremony-proof --receipt "$CEREMONY_RECEIPT" --git-sha "$GIT_COMMIT" 2>"$CEREMONY_PREFLIGHT_LOG"); then
        if [ "$DO_STRICT" -eq 1 ]; then
            echo "ERROR: --strict rejected the A/B ceremony receipt (see $CEREMONY_PREFLIGHT_LOG)" | tee -a "$CEREMONY_PREFLIGHT_LOG" >&2
            FAILS+=("env_verify")
            emit "PHASE: env_verify FAIL rc=1 log=$CEREMONY_PREFLIGHT_LOG"
            finish
            exit 1
        fi
        CEREMONY_PREFLIGHT_VERDICT=""
    fi
    if [ "$DO_STRICT" -eq 1 ]; then
        case "$CEREMONY_PREFLIGHT_VERDICT" in
            PGO+BOLT|PGO-ONLY|UNOPTIMIZED) ;;
            *)
                echo "ERROR: --strict requires a PGO+BOLT, PGO-ONLY or UNOPTIMIZED ceremony verdict, got '$CEREMONY_PREFLIGHT_VERDICT'" | tee -a "$CEREMONY_PREFLIGHT_LOG" >&2
                FAILS+=("env_verify")
                emit "PHASE: env_verify FAIL rc=1 log=$CEREMONY_PREFLIGHT_LOG"
                finish
                exit 1
                ;;
        esac
    fi
fi
emit "PHASE: env_verify PASS log=$ENV_LOG"

# -----------------------------------------------------------------------------
# PHASE 2: PGO Workload Profiling
# -----------------------------------------------------------------------------
PGO_TARGET_DIR="$PROJECT_DIR/target/pgo-profile"
PROFRAW_DIR="$PGO_TARGET_DIR/profraw"
MERGED_PROFILE="$PGO_TARGET_DIR/merged.profdata"
PGO_WORKLOAD_LOG="$LOG_DIR/pgo-workload.log"
PGO_WORKLOAD_RECEIPT="$LOG_DIR/pgo-workload-receipt.json"
CLIPPING_COUNT_PHASE1=0
CLIPPING_COUNT_BOLT=0
PGO_STATUS="skipped"

if [ "${CEREMONY_PREFLIGHT_VERDICT:-}" = "UNOPTIMIZED" ]; then
    phase "pgo_profile"
    PGO_LOG="$LOG_DIR/build-release-pgo_profile.log"
    echo "A/B ceremony proved PGO unoptimized (verdict: UNOPTIMIZED); skipping PGO to preserve optimal Plain performance" | tee "$PGO_LOG"
    PGO_STATUS="skipped"
    emit "PHASE: pgo_profile PASS log=$PGO_LOG"
elif [ -n "$LLVM_PROFDATA" ]; then
    phase "pgo_profile"
    PGO_LOG="$LOG_DIR/build-release-pgo_profile.log"
    rm -rf "$PROFRAW_DIR" "$MERGED_PROFILE"
    mkdir -p "$PROFRAW_DIR"

    PGO_GEN_RUSTFLAGS="$BASE_RUSTFLAGS -Cprofile-generate=$PROFRAW_DIR -Cllvm-args=-vp-counters-per-site=8"
    {
        echo "Compiling PGO profiling workload..."
        RUSTFLAGS="$PGO_GEN_RUSTFLAGS" cargo build --locked --profile dist --features testing --target-dir "$PGO_TARGET_DIR" --bin pgo_profiling_workload
        # Discard .profraw emitted by build.rs and proc-macros during compilation.
        rm -f "$PROFRAW_DIR"/*.profraw
        echo "Executing PGO profiling workload..."
        LLVM_PROFILE_FILE="$PROFRAW_DIR/default_%m_%p.profraw" timeout 60 "$PGO_TARGET_DIR/dist/pgo_profiling_workload" --receipt "$PGO_WORKLOAD_RECEIPT" 2>&1 | tee "$PGO_WORKLOAD_LOG"

        PROFRAW_COUNT=$(find "$PROFRAW_DIR" -name "*.profraw" 2>/dev/null | wc -l)
        if [ "$PROFRAW_COUNT" -gt 0 ]; then
            "$LLVM_PROFDATA" merge -sparse -o "$MERGED_PROFILE" "$PROFRAW_DIR"/*.profraw
            echo "Merged $PROFRAW_COUNT .profraw profiles into $MERGED_PROFILE"
        else
            echo "No .profraw profiles generated."
            exit 1
        fi

        echo "Validating PGO workload receipt..."
        "$RECEIPT_BIN" \
            pgo-check --receipt "$PGO_WORKLOAD_RECEIPT" --log "$PGO_WORKLOAD_LOG"
    } 2>&1 | tee "$PGO_LOG"
    RC=${PIPESTATUS[0]}
    rm -rf "$PROFRAW_DIR"
    CLIPPING_COUNT_PHASE1=$(grep -c "Output clipping detected" "$PGO_WORKLOAD_LOG" 2>/dev/null || true)

    if [ "$RC" -eq 0 ] && [ -s "$MERGED_PROFILE" ]; then
        PGO_STATUS="applied"
        emit "PHASE: pgo_profile PASS log=$PGO_LOG"
    else
        if [ "$DO_STRICT" -eq 1 ]; then
            FAILS+=("pgo_profile")
            emit "PHASE: pgo_profile FAIL rc=$RC log=$PGO_LOG"
        else
            gap "pgo_profile"
            PGO_STATUS="failed"
        fi
    fi
else
    gap "pgo_profdata_unavailable"
    if [ "$DO_STRICT" -eq 1 ]; then
        echo "build-release: llvm-profdata unavailable in strict mode" >&2
        finish
        exit 1
    fi
fi

# -----------------------------------------------------------------------------
# PHASE 3: Compile Optimized CLAP Plugin
# -----------------------------------------------------------------------------
phase "compile_clap"
COMPILE_LOG="$LOG_DIR/build-release-compile_clap.log"
COMPILE_PROVENANCE_JSON="$LOG_DIR/build-release-compile-provenance.json"
PGO_CLAP_TARGET_DIR="$PGO_TARGET_DIR"
rm -f "$COMPILE_PROVENANCE_JSON"

CAPTURE_ARGS=(
    "capture-compile"
    "--project-dir" "$PROJECT_DIR"
    "--target-dir" "$PGO_CLAP_TARGET_DIR"
    "--profile" "dist"
    "--soname" "nam_plug.clap"
    "--out" "$COMPILE_PROVENANCE_JSON"
)
if [ "${CEREMONY_PREFLIGHT_VERDICT:-}" = "PGO+BOLT" ]; then
    CAPTURE_ARGS+=("--bolt-relocs")
fi
if [ "$PGO_STATUS" = "applied" ] && [ -s "$MERGED_PROFILE" ]; then
    CAPTURE_ARGS+=("--pgo-profile" "$MERGED_PROFILE")
fi

echo "Compiling CLAP library with rustc invocation capture..." > "$COMPILE_LOG"
set +e
CAPTURE_OUT=$("$RECEIPT_BIN" "${CAPTURE_ARGS[@]}" 2>>"$COMPILE_LOG")
RC=$?
set -e
printf '%s\n' "$CAPTURE_OUT" >> "$COMPILE_LOG"

COMPILED_SO=""
PROVENANCE_GAP=""
while IFS='=' read -r k v; do
    case "$k" in
        COMPILED_SO) COMPILED_SO="$v" ;;
        PROVENANCE_GAP) PROVENANCE_GAP="$v" ;;
    esac
done <<< "$CAPTURE_OUT"

if [ "$RC" -eq 0 ] && [ -n "$COMPILED_SO" ] && [ -f "$COMPILED_SO" ] && [ -s "$COMPILE_PROVENANCE_JSON" ]; then
    if [ -n "$PROVENANCE_GAP" ]; then
        if [ "$DO_STRICT" -eq 1 ]; then
            FAILS+=("compile_clap")
            emit "PHASE: compile_clap FAIL rc=1 log=$COMPILE_LOG ($PROVENANCE_GAP)"
            finish
            exit 1
        fi
        gap "$PROVENANCE_GAP"
    fi
    emit "PHASE: compile_clap PASS log=$COMPILE_LOG"
else
    FAILS+=("compile_clap")
    emit "PHASE: compile_clap FAIL rc=$RC log=$COMPILE_LOG"
    finish
    exit 1
fi

# -----------------------------------------------------------------------------
# PHASE 4: BOLT Post-Link Optimization
# -----------------------------------------------------------------------------
BOLT_STATUS="skipped"
BOLT_DIR="$PROJECT_DIR/target/bolt"
BOLT_PROFILE="$BOLT_DIR/libnam_plug.merged.fdata"
BOLT_VERSION=""
BOLT_WORKLOAD_RECEIPT="$LOG_DIR/bolt-workload-receipt.json"
BOLT_WORKLOAD_LOG="$LOG_DIR/build-release-bolt_workload.log"
mkdir -p "$BOLT_DIR"

CEREMONY_VERDICT=""
if [ -f "$CEREMONY_RECEIPT" ]; then
    CEREMONY_VERDICT=$("$RECEIPT_BIN" \
        ceremony-proof --receipt "$CEREMONY_RECEIPT" --git-sha "$GIT_COMMIT" 2>"$LOG_DIR/build-release-ceremony_proof.err" || true)
fi

if [ "$CEREMONY_VERDICT" != "PGO+BOLT" ]; then
    phase "bolt_optimize"
    BOLT_LOG="$LOG_DIR/build-release-bolt_optimize.log"
    if [ "$CEREMONY_VERDICT" = "UNOPTIMIZED" ]; then
        echo "A/B ceremony proved UNOPTIMIZED (neither PGO nor BOLT met margin); fallback_plain per promotion policy" | tee -a "$BOLT_LOG"
        BOLT_STATUS="not_proven"
        emit "PHASE: bolt_optimize PASS log=$BOLT_LOG"
    elif [ "$CEREMONY_VERDICT" = "PGO-ONLY" ]; then
        echo "A/B ceremony proved PGO-ONLY (BOLT applied, margin not met); fallback_pgo_only per promotion policy" | tee -a "$BOLT_LOG"
        BOLT_STATUS="not_proven"
        emit "PHASE: bolt_optimize PASS log=$BOLT_LOG"
    else
        echo "No valid PGO+BOLT ceremony proof at $CEREMONY_RECEIPT; skipping BOLT optimization" | tee -a "$BOLT_LOG"
        BOLT_STATUS="not_proven"
        if [ "$DO_STRICT" -eq 1 ]; then
            FAILS+=("bolt_optimize")
            emit "PHASE: bolt_optimize FAIL rc=1 log=$BOLT_LOG"
            finish
            exit 1
        fi
        gap "bolt_not_proven"
    fi
elif [ -n "$LLVM_BOLT" ] && [ -n "$MERGE_FDATA" ]; then
    phase "bolt_optimize"
    BOLT_LOG="$LOG_DIR/build-release-bolt_optimize.log"
    BOLT_VERSION=$("$LLVM_BOLT" --version 2>&1 | head -n 1 || echo "unknown")
    {
        echo "BOLT version: $BOLT_VERSION"

        echo "[Step 1/3] Instrumenting CLAP plugin..."
        "$LLVM_BOLT" "$COMPILED_SO" -instrument -o "$PGO_CLAP_TARGET_DIR/dist/libnam_plug.instrumented.so" \
            --instrumentation-file="$PGO_CLAP_TARGET_DIR/libnam_plug.fdata" \
            --instrumentation-file-append-pid > "$BOLT_DIR/bolt-instrument.log" 2>&1

        echo "[Step 2/3] Collecting BOLT workload profiles..."
        cargo build --locked --release --features testing --target-dir "$PGO_CLAP_TARGET_DIR" --bin pgo_profiling_workload
        rm -f "$PGO_CLAP_TARGET_DIR"/libnam_plug.fdata.* "$BOLT_PROFILE"
        BOLT_WORKLOAD_RECEIPT="$LOG_DIR/bolt-workload-receipt.json"
        BOLT_WORKLOAD_LOG="$LOG_DIR/build-release-bolt_workload.log"

        NAM_CLAP_SO_PATH="$PGO_CLAP_TARGET_DIR/dist/libnam_plug.instrumented.so" \
            "$PGO_CLAP_TARGET_DIR/release/pgo_profiling_workload" --clap-only --receipt "$BOLT_WORKLOAD_RECEIPT" 2>&1 | tee "$BOLT_WORKLOAD_LOG"

        CLAP_FDATA_FILES=()
        while IFS= read -r -d '' f; do
            [ -s "$f" ] && CLAP_FDATA_FILES+=("$f")
        done < <(find "$PGO_CLAP_TARGET_DIR" -maxdepth 1 -name "libnam_plug.fdata.*" -print0 2>/dev/null || true)

        if [ ${#CLAP_FDATA_FILES[@]} -gt 0 ]; then
            "$MERGE_FDATA" "${CLAP_FDATA_FILES[@]}" > "$BOLT_PROFILE" 2>"$BOLT_DIR/merge-fdata.log"
        fi

        if [ -s "$BOLT_PROFILE" ]; then
            echo "[Step 3/3] Applying BOLT optimization..."
            "$LLVM_BOLT" "$COMPILED_SO" -o "$PGO_CLAP_TARGET_DIR/dist/libnam_plug.bolt.so" \
                -data "$BOLT_PROFILE" \
                --reorder-blocks=ext-tsp \
                --reorder-functions=hfsort \
                --relocs \
                --lite > "$BOLT_DIR/llvm-bolt.log" 2>&1
            echo "BOLT optimization completed successfully."
        else
            echo "Failed to produce merged fdata profile for BOLT."
            exit 1
        fi
    } 2>&1 | tee "$BOLT_LOG"
    RC=${PIPESTATUS[0]}
    CLIPPING_COUNT_BOLT=$(grep -c "Output clipping detected" "$BOLT_WORKLOAD_LOG" 2>/dev/null || true)

    if [ "$RC" -eq 0 ] && [ -s "$PGO_CLAP_TARGET_DIR/dist/libnam_plug.bolt.so" ]; then
        BOLT_STATUS="applied"
        emit "PHASE: bolt_optimize PASS log=$BOLT_LOG"
    else
        if [ "$DO_STRICT" -eq 1 ]; then
            FAILS+=("bolt_optimize")
            emit "PHASE: bolt_optimize FAIL rc=$RC log=$BOLT_LOG"
            finish
            exit 1
        else
            gap "bolt_optimize"
            BOLT_STATUS="failed"
        fi
    fi
else
    gap "bolt_tools_unavailable"
    if [ "$DO_STRICT" -eq 1 ]; then
        echo "build-release: llvm-bolt or merge-fdata unavailable in strict mode" >&2
        finish
        exit 1
    fi
fi

# Select target unstripped binary
if [ "$BOLT_STATUS" = "applied" ] && [ -f "$PGO_CLAP_TARGET_DIR/dist/libnam_plug.bolt.so" ]; then
    ACTIVE_SO="$PGO_CLAP_TARGET_DIR/dist/libnam_plug.bolt.so"
else
    ACTIVE_SO="$COMPILED_SO"
fi

# -----------------------------------------------------------------------------
# PHASE 4.5: Assembly Hotpath Disassembly & Codegen Static Checks
# -----------------------------------------------------------------------------
phase "codegen_report"
CODEGEN_LOG="$LOG_DIR/build-release-codegen_report.log"
ASM_TARGET="$PROJECT_DIR/target/dsp_hotpath.asm"
CODEGEN_PRE_JSON="$PROJECT_DIR/target/logs/codegen-pre-bolt.json"
CODEGEN_POST_JSON="$PROJECT_DIR/target/logs/codegen-post-bolt.json"
rm -f "$CODEGEN_PRE_JSON" "$CODEGEN_POST_JSON"

{
    if [ -n "$OBJDUMP_TOOL" ]; then
        echo "Generating assembly hotspot report with $OBJDUMP_TOOL..."
        "$OBJDUMP_TOOL" -d --demangle --no-show-raw-insn -j .text "$ACTIVE_SO" 2>/dev/null | awk '
          BEGIN { in_hot=0 }
          /^[0-9a-fA-F]+ <.*>:$/ {
            sym = $0
            if (sym ~ /neural_amp_modeler_rs::(models|math|dsp)/ || sym ~ /nam_plug::clap::processor/) {
              if (sym !~ /drop_glue|serde|fmt/) {
                in_hot = 1
                print ""
                print sym
                next
              }
            }
            in_hot = 0
          }
          in_hot && /^[[:space:]]+[0-9a-fA-F]+:/ {
            print $0
          }
        ' > "$ASM_TARGET" || true
    fi
} 2>&1 | tee "$CODEGEN_LOG"

CODEGEN_RC=0
if [ -z "$OBJDUMP_TOOL" ]; then
    gap "codegen_objdump_unavailable"
    if [ "$DO_STRICT" -eq 1 ]; then CODEGEN_RC=1; fi
else
    if [ "$BOLT_STATUS" = "applied" ] && [ -f "$COMPILED_SO" ]; then
        lib_quiet=1 "$SCRIPT_DIR/verify_rt_codegen.sh" "$COMPILED_SO" --phase-name codegen_pre --json-out "$CODEGEN_PRE_JSON" >> "$CODEGEN_LOG" 2>&1 || CODEGEN_RC=1
    fi
    lib_quiet=1 "$SCRIPT_DIR/verify_rt_codegen.sh" "$ACTIVE_SO" --phase-name codegen_post --json-out "$CODEGEN_POST_JSON" >> "$CODEGEN_LOG" 2>&1 || CODEGEN_RC=1
fi
if [ "$CODEGEN_RC" -eq 0 ]; then
    emit "PHASE: codegen_report PASS log=$CODEGEN_LOG"
else
    FAILS+=("codegen_report")
    emit "PHASE: codegen_report FAIL rc=$CODEGEN_RC log=$CODEGEN_LOG"
    finish
    exit 1
fi

# -----------------------------------------------------------------------------
# PHASE 5: Canonical Artifact Delivery & Link Smoke Test
# -----------------------------------------------------------------------------
phase "deliver_artifact"
DELIVER_LOG="$LOG_DIR/build-release-deliver_artifact.log"
# Staged delivery: the published pair (artifact + SHA) changes only after every check passes.
STAGE_DIR=$(mktemp -d "$DIST_DIR/.nam-plug-stage.XXXXXX")
STAGE_CLAP="$STAGE_DIR/nam_plug.clap"
STAGE_SHA_FILE="$STAGE_DIR/nam_plug.clap.sha256"
PREV_CLAP="$STAGE_DIR/prev.clap"
PREV_SHA="$STAGE_DIR/prev.sha256"
# Run inside an explicit `set -euo pipefail` subshell (not `if { ... } | tee`,
# which suppresses `set -e` in bash) and guard every promotion step explicitly.
# Two renames preserve the prior pair across normal failures, though they are
# not a single crash-atomic filesystem transaction against power loss or
# concurrent readers.
if ! (: > "$DELIVER_LOG"); then
    rm -rf "$STAGE_DIR"
    rm -f "$BUILD_RECEIPT"
    FAILS+=("deliver_artifact")
    emit "PHASE: deliver_artifact FAIL rc=1 log=$DELIVER_LOG"
    finish
    exit 1
fi
set +e
(
    set -euo pipefail
    echo "Staging canonical artifact in $STAGE_DIR..."
    cp "$ACTIVE_SO" "$STAGE_CLAP" || { echo "ERROR: cp failed"; exit 1; }
    strip --strip-all "$STAGE_CLAP" || { echo "ERROR: strip failed"; exit 1; }
    chmod 0755 "$STAGE_CLAP" || { echo "ERROR: chmod failed"; exit 1; }
    STAGE_SHA=$(sha256sum "$STAGE_CLAP" | cut -d' ' -f1) || { echo "ERROR: sha256sum failed"; exit 1; }
    [ -n "$STAGE_SHA" ] || { echo "ERROR: empty staged SHA-256"; exit 1; }
    echo "Staged artifact SHA-256: $STAGE_SHA"
    echo "Verifying symbols (clap_entry) and SONAME..."
    nm -D "$STAGE_CLAP" | grep -w "clap_entry" >/dev/null || { echo "ERROR: Missing clap_entry symbol!"; exit 1; }
    readelf -d "$STAGE_CLAP" | grep SONAME >/dev/null || { echo "ERROR: Missing SONAME!"; exit 1; }
    echo "Running dynamic linker smoke test (smoke-load)..."
    "$RECEIPT_BIN" smoke-load --artifact "$STAGE_CLAP" || { echo "ERROR: smoke-load failed"; exit 1; }
    printf '%s\n' "$STAGE_SHA" > "$STAGE_SHA_FILE" || { echo "ERROR: failed to write staged SHA-256"; exit 1; }
    had_prev_clap=0
    had_prev_sha=0
    clap_moved=0
    sha_moved=0
    rollback_pair() {
        local rb_rc=0
        if [ "$sha_moved" -eq 1 ]; then
            if [ "$had_prev_sha" -eq 1 ]; then
                mv -f "$PREV_SHA" "$CLAP_SHA_FILE" || { echo "ERROR: failed to restore $CLAP_SHA_FILE"; rb_rc=1; }
            else
                rm -f "$CLAP_SHA_FILE" || { echo "ERROR: failed to remove partial $CLAP_SHA_FILE"; rb_rc=1; }
            fi
        fi
        if [ "$clap_moved" -eq 1 ]; then
            if [ "$had_prev_clap" -eq 1 ]; then
                mv -f "$PREV_CLAP" "$CLAP_TARGET" || { echo "ERROR: failed to restore $CLAP_TARGET"; rb_rc=1; }
            else
                rm -f "$CLAP_TARGET" || { echo "ERROR: failed to remove partial $CLAP_TARGET"; rb_rc=1; }
            fi
        fi
        return "$rb_rc"
    }
    if [ -f "$CLAP_TARGET" ]; then
        ln "$CLAP_TARGET" "$PREV_CLAP" || { echo "ERROR: failed to snapshot previous artifact"; exit 1; }
        had_prev_clap=1
    fi
    if [ -f "$CLAP_SHA_FILE" ]; then
        ln "$CLAP_SHA_FILE" "$PREV_SHA" || { echo "ERROR: failed to snapshot previous SHA-256"; exit 1; }
        had_prev_sha=1
    fi
    mv -f "$STAGE_CLAP" "$CLAP_TARGET" || { echo "ERROR: failed to promote $CLAP_TARGET"; exit 1; }
    clap_moved=1
    if ! mv -f "$STAGE_SHA_FILE" "$CLAP_SHA_FILE"; then
        rollback_pair || echo "ERROR: rollback incomplete after SHA-256 promotion failure"
        echo "ERROR: failed to promote $CLAP_SHA_FILE"; exit 1
    fi
    sha_moved=1
    PUB_SHA=$(sha256sum "$CLAP_TARGET" | cut -d' ' -f1) || {
        rollback_pair || echo "ERROR: rollback incomplete after published artifact hash failure"
        echo "ERROR: failed to hash published artifact"; exit 1
    }
    if [ "$PUB_SHA" != "$STAGE_SHA" ]; then
        rollback_pair || echo "ERROR: rollback incomplete after artifact SHA-256 mismatch"
        echo "ERROR: published SHA-256 differs from staged artifact"; exit 1
    fi
    PUB_SHA_FILE=""
    if ! IFS= read -r PUB_SHA_FILE < "$CLAP_SHA_FILE" || [ "$PUB_SHA_FILE" != "$STAGE_SHA" ]; then
        rollback_pair || echo "ERROR: rollback incomplete after SHA-256 file verification failure"
        echo "ERROR: published SHA-256 file differs from staged artifact"; exit 1
    fi
) 2>&1 | tee "$DELIVER_LOG"
DELIVER_PST=("${PIPESTATUS[@]}")
set -e
DELIVER_RC=${DELIVER_PST[0]}
DELIVER_TRC=${DELIVER_PST[1]}
if [ "$DELIVER_RC" -eq 0 ] && [ "$DELIVER_TRC" -eq 0 ]; then
    rm -rf "$STAGE_DIR"
    emit "PHASE: deliver_artifact PASS log=$DELIVER_LOG"
else
    [ "$DELIVER_RC" -eq 0 ] && DELIVER_RC="$DELIVER_TRC"
    rm -rf "$STAGE_DIR"
    rm -f "$BUILD_RECEIPT"
    FAILS+=("deliver_artifact")
    emit "PHASE: deliver_artifact FAIL rc=$DELIVER_RC log=$DELIVER_LOG"
    finish
    exit 1
fi

# -----------------------------------------------------------------------------
# PHASE 6: Packaging (Tarball & Flatpak)
# -----------------------------------------------------------------------------
TARBALL_PATH=""
FLATPAK_PATH=""
FLATPAK_COMPAT_PATH=""

if [ "$DO_PACKAGE" = true ]; then
    phase "packaging"
    PKG_LOG="$LOG_DIR/build-release-packaging.log"
    {
        echo "Creating distribution tarball (.tar.zst)..."
        SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --pretty=%ct 2>/dev/null || date +%s)}"
        export SOURCE_DATE_EPOCH

        TMP_PKG_DIR=$(mktemp -d -t nam-plug-pkg.XXXXXX)
        mkdir -p "$TMP_PKG_DIR/$ARCHIVE_NAME"
        cp "$CLAP_TARGET" "$TMP_PKG_DIR/$ARCHIVE_NAME/"
        [ -f "README.md" ] && cp "README.md" "$TMP_PKG_DIR/$ARCHIVE_NAME/"
        if [ -f "LICENSE.txt" ]; then cp "LICENSE.txt" "$TMP_PKG_DIR/$ARCHIVE_NAME/"; else echo "ERROR: LICENSE.txt missing"; exit 1; fi
        if [ -f "NOTICE" ]; then cp "NOTICE" "$TMP_PKG_DIR/$ARCHIVE_NAME/"; else echo "ERROR: NOTICE missing"; exit 1; fi

        cat << 'EOF' > "$TMP_PKG_DIR/$ARCHIVE_NAME/install.sh"
#!/usr/bin/env bash
set -e
CLAP_DIR="${HOME}/.clap"
mkdir -p "$CLAP_DIR"
cp nam_plug.clap "$CLAP_DIR/"
echo "Installed nam_plug.clap to $CLAP_DIR/nam_plug.clap"
EOF
        chmod +x "$TMP_PKG_DIR/$ARCHIVE_NAME/install.sh"
        tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
            -C "$TMP_PKG_DIR" -I "zstd -6 -T0" -cf "$TARBALL" "$ARCHIVE_NAME"
        rm -rf "$TMP_PKG_DIR"
        TARBALL_PATH="$TARBALL"
        echo "Generated tarball: $TARBALL"

        echo "Verifying tarball extraction and loading..."
        TMP_EXTRACT=$(mktemp -d -t nam-plug-extract.XXXXXX)
        tar -I "zstd -d" -xf "$TARBALL" -C "$TMP_EXTRACT"
        [ -s "$TMP_EXTRACT/$ARCHIVE_NAME/nam_plug.clap" ] || { echo "ERROR: tarball extraction verification failed: nam_plug.clap missing" >&2; exit 1; }
        "$RECEIPT_BIN" smoke-load --artifact "$TMP_EXTRACT/$ARCHIVE_NAME/nam_plug.clap"
        rm -rf "$TMP_EXTRACT"

        if command -v flatpak >/dev/null 2>&1; then
            echo "Building Flatpak extension bundles (multi-stack: 26.08 and 25.08)..."
            METAINFO_SRC="packaging/flatpak/org.freedesktop.LinuxAudio.Plugins.NAMPlug.metainfo.xml"
            if [ -f "$METAINFO_SRC" ] && command -v appstreamcli >/dev/null 2>&1; then
                appstreamcli validate --no-net --strict "$METAINFO_SRC"
            fi

            for f_branch in 26.08 25.08; do
                FLATPAK_BUILD_DIR="$(mktemp -d -t nam-plug-flatpak-build.XXXXXX)"
                FLATPAK_REPO_DIR="$(mktemp -d -t nam-plug-flatpak-repo.XXXXXX)"
                SDK_NAME="org.freedesktop.Sdk"
                if ! flatpak info "org.freedesktop.Sdk//${f_branch}" >/dev/null 2>&1; then
                    SDK_NAME="org.freedesktop.Platform"
                fi
                flatpak build-init --type=extension "--extension-tag=${f_branch}" \
                    "$FLATPAK_BUILD_DIR" org.freedesktop.LinuxAudio.Plugins.NAMPlug "$SDK_NAME" org.freedesktop.Platform "${f_branch}"
                mkdir -p "$FLATPAK_BUILD_DIR/files/clap"
                cp "$CLAP_TARGET" "$FLATPAK_BUILD_DIR/files/clap/nam_plug.clap"
                mkdir -p "$FLATPAK_BUILD_DIR/files/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug"
                cp "LICENSE.txt" "$FLATPAK_BUILD_DIR/files/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug/"
                cp "NOTICE" "$FLATPAK_BUILD_DIR/files/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug/"
                if [ -f "$METAINFO_SRC" ]; then
                    mkdir -p "$FLATPAK_BUILD_DIR/files/share/metainfo"
                    cp "$METAINFO_SRC" "$FLATPAK_BUILD_DIR/files/share/metainfo/"
                fi

                flatpak build-finish "$FLATPAK_BUILD_DIR" --extension-priority=100
                flatpak build-export --update-appstream "$FLATPAK_REPO_DIR" "$FLATPAK_BUILD_DIR" "${f_branch}"

                if [ "$f_branch" = "26.08" ]; then
                    flatpak build-bundle --runtime "$FLATPAK_REPO_DIR" "$FLATPAK_BUNDLE" org.freedesktop.LinuxAudio.Plugins.NAMPlug "${f_branch}"
                    FLATPAK_PATH="$FLATPAK_BUNDLE"
                    echo "Generated flatpak bundle (26.08 canonical): $FLATPAK_BUNDLE"
                else
                    BRANCH_BUNDLE="$DIST_DIR/${ARCHIVE_NAME}-${f_branch}.flatpak"
                    flatpak build-bundle --runtime "$FLATPAK_REPO_DIR" "$BRANCH_BUNDLE" org.freedesktop.LinuxAudio.Plugins.NAMPlug "${f_branch}"
                    echo "Generated flatpak bundle (${f_branch} compat): $BRANCH_BUNDLE"
                fi
                rm -rf "$FLATPAK_BUILD_DIR" "$FLATPAK_REPO_DIR"
            done
        else
            echo "flatpak command not found; packaging gap recorded."
        fi
        [ -f "$TARBALL" ] || { echo "ERROR: requested tarball was not produced: $TARBALL"; exit 1; }
        if [ -n "$FLATPAK_PATH" ] && [ ! -f "$FLATPAK_PATH" ]; then
            echo "ERROR: requested Flatpak bundle was not produced: $FLATPAK_PATH" >&2
            exit 1
        fi
    } 2>&1 | tee "$PKG_LOG"
    RC=${PIPESTATUS[0]}
    if [ "$RC" -eq 0 ]; then
        # The packaging block runs in a pipeline subshell: paths assigned
        # inside it do not survive. Recompute them from the verified files.
        TARBALL_PATH="$TARBALL"
        if command -v flatpak >/dev/null 2>&1 && [ -f "$FLATPAK_BUNDLE" ]; then
            FLATPAK_PATH="$FLATPAK_BUNDLE"
            [ -f "$DIST_DIR/${ARCHIVE_NAME}-25.08.flatpak" ] && FLATPAK_COMPAT_PATH="$DIST_DIR/${ARCHIVE_NAME}-25.08.flatpak"
        fi
        emit "PHASE: packaging PASS log=$PKG_LOG"
    else
        FAILS+=("packaging")
        emit "PHASE: packaging FAIL rc=$RC log=$PKG_LOG"
        finish
        exit 1
    fi
    if ! command -v flatpak >/dev/null 2>&1; then
        gap "flatpak:tool_missing"
    fi
fi

# -----------------------------------------------------------------------------
# PHASE 8: Build Provenance Receipt Emission (via Rust)
# -----------------------------------------------------------------------------
phase "build_receipt"
RECEIPT_LOG="$LOG_DIR/build-release-build_receipt.log"
RECEIPT_ARGS=(
    "--out" "$BUILD_RECEIPT"
    "--artifact" "${CLAP_TARGET#"$PROJECT_DIR"/}"
    "--package-name" "nam-plug"
    "--package-version" "$VERSION"
    "--git-commit" "$GIT_COMMIT"
    "--git-branch" "$GIT_BRANCH"
    "--git-dirty" "$GIT_DIRTY"
    "--cargo-lock" "Cargo.lock"
    "--compile-provenance" "$COMPILE_PROVENANCE_JSON"
    "--compiled-so" "$COMPILED_SO"
    "--pgo-status" "$PGO_STATUS"
    "--bolt-status" "$BOLT_STATUS"
)

[ -n "$BOLT_VERSION" ] && RECEIPT_ARGS+=("--bolt-version" "$BOLT_VERSION")
[ -f "$ACTIVE_SO" ] && RECEIPT_ARGS+=("--pre-strip-artifact" "$ACTIVE_SO")
[ -f "$BOLT_PROFILE" ] && RECEIPT_ARGS+=("--bolt-profile" "$BOLT_PROFILE")
[ -f "$LOG_DIR/ab-opt-ceremony-receipt.json" ] && RECEIPT_ARGS+=("--ceremony-receipt" "$LOG_DIR/ab-opt-ceremony-receipt.json")
[ -f "$PGO_WORKLOAD_RECEIPT" ] && RECEIPT_ARGS+=("--pgo-workload-receipt" "$PGO_WORKLOAD_RECEIPT")
[ -f "$PGO_WORKLOAD_LOG" ] && RECEIPT_ARGS+=("--pgo-workload-log" "$PGO_WORKLOAD_LOG")
[ -n "${CLIPPING_COUNT_PHASE1:-}" ] && RECEIPT_ARGS+=("--clipping-count-phase1" "$CLIPPING_COUNT_PHASE1")
[ -n "${CLIPPING_COUNT_BOLT:-}" ] && RECEIPT_ARGS+=("--clipping-count-bolt" "$CLIPPING_COUNT_BOLT")
[ -f "$CODEGEN_PRE_JSON" ] && RECEIPT_ARGS+=("--codegen-csv-pre" "$CODEGEN_PRE_JSON")
[ -f "$CODEGEN_POST_JSON" ] && RECEIPT_ARGS+=("--codegen-csv-post" "$CODEGEN_POST_JSON")
[ -n "$TARBALL_PATH" ] && RECEIPT_ARGS+=("--tarball-path" "${TARBALL_PATH#"$PROJECT_DIR/"}")
[ -n "$FLATPAK_PATH" ] && RECEIPT_ARGS+=("--flatpak-path" "${FLATPAK_PATH#"$PROJECT_DIR/"}")
[ -n "$FLATPAK_COMPAT_PATH" ] && RECEIPT_ARGS+=("--flatpak-compat-path" "${FLATPAK_COMPAT_PATH#"$PROJECT_DIR/"}")

if [ ${#GAPS[@]} -gt 0 ]; then
    GAPS_JOINED=$(IFS=,; echo "${GAPS[*]}")
    RECEIPT_ARGS+=("--gaps" "$GAPS_JOINED")
fi

if [ "$DO_STRICT" -eq 1 ]; then
    RECEIPT_ARGS+=("--strict")
fi

set +e
"$RECEIPT_BIN" build-receipt "${RECEIPT_ARGS[@]}" 2>&1 | tee "$RECEIPT_LOG"
pipestatus=("${PIPESTATUS[@]}")
set -e
RC=${pipestatus[0]}
TRC=${pipestatus[1]}

if [ "$RC" -eq 0 ] && [ "$TRC" -eq 0 ]; then
    # The long audit reuses this id so build and long receipts reconcile even
    # when the three commands run as independent processes.
    printf '%s\n' "$NAM_RUN_ID" > "$LOG_DIR/build-run-id"
    if [ -f "$BUILD_RECEIPT" ]; then
        if ! status_output=$("$RECEIPT_BIN" build-status --receipt "$BUILD_RECEIPT" --run-id "$NAM_RUN_ID" 2>>"$RECEIPT_LOG"); then
            rm -f "$BUILD_RECEIPT" "$CLAP_TARGET" "$CLAP_SHA_FILE" "${TARBALL_PATH:-}" "${FLATPAK_PATH:-}" "${FLATPAK_COMPAT_PATH:-}"
            FAILS+=("build_receipt")
            emit "PHASE: build_receipt FAIL rc=1 log=$RECEIPT_LOG"
            finish
            exit 1
        fi
        while IFS= read -r line; do
            case "$line" in
                GAP:\ *)
                    g="${line#GAP: }"
                    [ -n "$g" ] && [[ ! " ${GAPS[*]:-} " =~ " ${g} " ]] && gap "$g"
                    ;;
            esac
        done <<< "$status_output"
    fi
    emit "PHASE: build_receipt PASS log=$RECEIPT_LOG"
else
    [ "$RC" -eq 0 ] && RC="$TRC"
    rm -f "$BUILD_RECEIPT" "$CLAP_TARGET" "$CLAP_SHA_FILE" "${TARBALL_PATH:-}" "${FLATPAK_PATH:-}" "${FLATPAK_COMPAT_PATH:-}"
    FAILS+=("build_receipt")
    emit "PHASE: build_receipt FAIL rc=$RC log=$RECEIPT_LOG"
    finish
    exit 1
fi

finish
