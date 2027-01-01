#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
# tests-long.sh — suíte longa de auditoria, certificação e provas de artefato. Classe B.
# Uso: utils/tests-long.sh [--strict] [--only <fase>[,<fase>]] [--artifact] [-h|--help]
# Orçamento: 640         # +35: pinning via plug_ab_opt e chrt -f 80 na fase rt-heap; +11: GAP fail-closed e --nocapture na fase gui; +10: GAP externo e status SKIP_CAPABILITY por fase com gap; +3: xvfb-run no --lib de heap-audit para exercitar rollback de show(); +20: clap-validator isolado com versão, list tests e artefato absoluto; +12: short-circuit preservando cv_rc
set -x; PS4='+ ${BASH_SOURCE##*/}:${LINENO}: '
set -o pipefail

cd "$(dirname "$0")/.."
. utils/_lib.sh

SCRIPT_NAME="tests-long"
LOG_DIR=target/logs
DEFAULT_TARGET_DIR="target"
RECEIPT_FINAL="$LOG_DIR/long-audit-receipt.jsonl"

CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$DEFAULT_TARGET_DIR}"
export CARGO_TARGET_DIR
USE_ARTIFACT=0; ONLY_PHASES=""; ONLY_RAW=""; HAS_ONLY=0; STRICT=0
ARTIFACT_PATH=""
ARTIFACT_SHA256=""
LAST_SUBLOG=""

usage() {
    cat <<'EOF'
Uso: utils/tests-long.sh [OPÇÕES]
  --strict               GAP converte-se em falha; rejeita recibos com lacunas
  --only <fases>         Executa apenas as fases nomeadas (vírgula separadas)
  --artifact             Avalia o artefato canônico em target/dist/nam_plug.clap
  -h, --help             Exibe esta mensagem de ajuda

Fases:
  catch-all     cargo test release não-ignorado (build separado do timeout de execução)
  gui           testes gui_x11_ ignorados sob xvfb-run, um a um
  artifact      paridade CLAP/CabSim e clap-validator contra o artefato
  perf          nam_perf_guard certify no artefato (--artifact)
  heap-audit    GC, teardown, prioridade RT e soaks de heap (sem tempo)
  rt-heap       limiares de tempo RT (operador-only; nunca no CI hospedado)
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --strict) STRICT=1; export NAM_RT_STRICT=1; shift ;;
        --only) [ $# -ge 2 ] || usage_fail "tests-long.sh: --only requer ao menos uma fase"; ONLY_RAW="$2"; HAS_ONLY=1; shift 2 ;;
        --only=*) ONLY_RAW="${1#*=}"; HAS_ONLY=1; shift ;;
        --artifact) USE_ARTIFACT=1; shift ;;
        -h|--help) usage; help_exit ;;
        *) usage_fail "tests-long.sh: flag não reconhecida '$1'" ;;
    esac
done

if [ "$HAS_ONLY" -eq 1 ]; then
    [ -n "$ONLY_RAW" ] && [[ "$ONLY_RAW" != *, ]] || usage_fail "tests-long.sh: --only requer ao menos uma fase"
    IFS=',' read -r -a _only_arr <<< "$ONLY_RAW"
    [ "${#_only_arr[@]}" -ge 1 ] || usage_fail "tests-long.sh: --only requer ao menos uma fase"
    for p in "${_only_arr[@]}"; do [ -n "$p" ] || usage_fail "tests-long.sh: --only requer ao menos uma fase"; done
    ONLY_PHASES=",$ONLY_RAW,"
fi

PHASES=(catch-all gui artifact perf heap-audit rt-heap)
if [ -n "$ONLY_PHASES" ]; then
    SCOPE=partial
    IFS=',' read -ra requested <<< "$ONLY_PHASES"
    for p in "${requested[@]}"; do
        [ -n "$p" ] || continue
        [[ " ${PHASES[*]} " == *" $p "* ]] || usage_fail "tests-long.sh: fase desconhecida '$p'"
    done
fi

if [ "$USE_ARTIFACT" = "1" ]; then
    ARTIFACT_PATH="target/dist/nam_plug.clap"
    if [ ! -f "$ARTIFACT_PATH" ]; then
        usage_fail "tests-long.sh: --artifact especificado mas $ARTIFACT_PATH não existe"
    fi
    _hash_line=$(sha256sum "$ARTIFACT_PATH") || usage_fail "tests-long.sh: sha256sum falhou em $ARTIFACT_PATH"
    ARTIFACT_SHA256=${_hash_line%% *}
fi

PARANOID_ORIG=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 2)
restore_paranoid() {
    local cur
    cur=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 2)
    if [ "$cur" != "$PARANOID_ORIG" ]; then
        sudo -n sysctl -q -w kernel.perf_event_paranoid="$PARANOID_ORIG" 2>/dev/null || true
    fi
}
trap restore_paranoid EXIT
if [ "$PARANOID_ORIG" -gt 1 ]; then
    sudo -n sysctl -q -w kernel.perf_event_paranoid=1 2>/dev/null || true
fi

# Reuse the build run id so the independent build/long/certify processes
# reconcile instead of each generating a different id.
if [ -z "${NAM_RUN_ID:-}" ] && [ -s target/logs/build-run-id ]; then
    IFS= read -r NAM_RUN_ID < target/logs/build-run-id || true
    export NAM_RUN_ID
fi
lib_init

# Only an unrestricted run may replace the canonical receipt. A partial --only
# run writes a per-run sibling receipt and preserves the previous full evidence.
RECEIPT="$LOG_DIR/long-audit-receipt.${NAM_RUN_ID}.partial.jsonl"
TEXT_RECEIPT="$LOG_DIR/long-receipt.txt"
[ -n "$ONLY_PHASES" ] && TEXT_RECEIPT="$LOG_DIR/long-receipt.partial.txt"

# target/long is removed by default only if an explicit custom target/long was requested
# and --only is absent. The canonical target directory is never removed.
if [ -z "$ONLY_PHASES" ] && [ "$CARGO_TARGET_DIR" = "target/long" ]; then
    rm -rf "target/long"
fi
rm -f "$RECEIPT" "$TEXT_RECEIPT"

emit_text() { printf '%s\n' "$*" | tee -a "$TEXT_RECEIPT"; }
emit_text "SUITE: tests-long"
emit_text "STRICT: $STRICT"
emit_text "NAM_RT_STRICT: ${NAM_RT_STRICT:-0}"
emit_text "SCOPE: ${SCOPE:-full}"
CPU_GOV=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo "unknown")
emit_text "CPU_GOVERNOR: $CPU_GOV"
[ "$USE_ARTIFACT" = "1" ] && emit_text "ARTIFACT: $ARTIFACT_PATH sha256=$ARTIFACT_SHA256"

should_run() {
    [ -z "$ONLY_PHASES" ] && return 0
    [[ "$ONLY_PHASES" == *",$1,"* ]]
}

PLUG_LONG_RECEIPT_BIN=""
for cand in "$CARGO_TARGET_DIR/release/plug_long_receipt" "$CARGO_TARGET_DIR/debug/plug_long_receipt" target/release/plug_long_receipt target/debug/plug_long_receipt; do
    if [ -x "$cand" ]; then
        PLUG_LONG_RECEIPT_BIN="$cand"
        break
    fi
done
if [ -z "$PLUG_LONG_RECEIPT_BIN" ]; then
    cargo build --locked --features testing --bin plug_long_receipt >> "$LOG_DIR/tests-long-receipt.log" 2>&1 || die "falha ao compilar plug_long_receipt"
    PLUG_LONG_RECEIPT_BIN="$CARGO_TARGET_DIR/debug/plug_long_receipt"
fi
HAS_CHRT_FIFO=0
if command -v chrt >/dev/null 2>&1 && chrt -f 80 true >/dev/null 2>&1; then HAS_CHRT_FIFO=1; fi
PLUG_AB_OPT_BIN=""
for cand in "$CARGO_TARGET_DIR/release/plug_ab_opt" "$CARGO_TARGET_DIR/debug/plug_ab_opt" target/release/plug_ab_opt target/debug/plug_ab_opt; do
    if [ -x "$cand" ]; then PLUG_AB_OPT_BIN="$cand"; break; fi
done

# append_receipt <phase-id> <nome> <status> <log> <ms> <tests> <exercised> [gaps]
append_receipt() {
    local pid=$1 pname=$2 pstatus=$3 plog=$4 ptime_ms=$5 ptests=$6 pexercised=$7 pgaps=${8:-}
    local cmd=("$PLUG_LONG_RECEIPT_BIN" append --out "$RECEIPT" --phase-id "$pid" --name "$pname"
        --status "$pstatus" --duration-ms "$ptime_ms" --log "$plog")
    [ -n "$ptests" ] && cmd+=(--tests-executed "$ptests")
    [ -n "$pgaps" ] && cmd+=(--gaps "$pgaps")
    local apath="${ARTIFACT_PATH:-}" asha="${ARTIFACT_SHA256:-}"
    if [ -z "$apath" ] && [ "$pexercised" = "true" ] && [ -n "${plugin_under_test:-}" ] && [ -f "$plugin_under_test" ]; then
        apath="$plugin_under_test"
        local _hash_line
        _hash_line=$(sha256sum "$plugin_under_test") || { echo "ERROR: sha256sum falhou em $plugin_under_test" >&2; return 1; }
        asha=${_hash_line%% *}
    fi
    [ -n "$apath" ] && [ -n "$asha" ] && cmd+=(
        --artifact-path "$apath" --artifact-sha256 "$asha" --artifact-exercised "$pexercised")
    "${cmd[@]}" >> "$LOG_DIR/tests-long-receipt.log" 2>&1 || {
        FAILS+=("receipt-$pid")
        emit "PHASE: receipt-$pid FAIL"
    }
}

# close_phase <pid> <nome> <rc> <log> <dur_ms> <tests> <exercised> [gaps] [requires_tests]
# `requires_tests=0` is used by phases that certify an artifact instead of
# running a Cargo test binary (perf), so `ran_tests` does not apply.
close_phase() {
    local pid=$1 pname=$2 rc=$3 plog=$4 dur=$5 tests=$6 ex=${7:-false} pgaps=${8:-} req_tests=${9:-1} st=PASSED
    if [ -z "$tests" ] && [ -f "$plog" ]; then
        tests=$(awk '/^test result:/ { for (i=1; i<=NF; i++) if ($i == "passed;") s += $(i-1) } END { printf "%d\n", s + 0 }' "$plog")
    fi
    if [ "$rc" -eq 0 ] && { [ "$req_tests" = "0" ] || ran_tests "$plog"; }; then
        if [ -n "$pgaps" ]; then
            st=SKIP_CAPABILITY; emit "PHASE: $pname GAP log=$plog gaps=$pgaps"
        else
            emit "PHASE: $pname PASS log=$plog"
        fi
    else
        FAILS+=("$pid")
        emit "PHASE: $pname FAIL rc=$rc log=$plog"; tail -n 40 "$plog" >&2
        st=FAILED
    fi
    append_receipt "$pid" "$pname" "$st" "$plog" "$dur" "$tests" "$ex" "$pgaps"
    emit_text "${pid}: $st log=$plog duration_ms=$dur tests=$tests${pgaps:+ gaps=$pgaps}"
}

# skip_phase <pid> <nome> [gaps]
skip_phase() {
    local log="/dev/null" gaps=${3:-}
    [ -n "$gaps" ] && log="$LOG_DIR/long-$2.log"
    append_receipt "$1" "$2" NOT_RUN "$log" 0 0 false "$gaps"
    emit_text "${1}: NOT_RUN${gaps:+ gaps=$gaps}"
}

run_named() {
    local ptag=$1 sname="${2##*::}" sublog="$LOG_DIR/long-$1-${2##*::}.log" rc=0
    shift 2
    echo "--- Running $ptag test: $sname ---" >> "$plog"
    if ! "$@" < /dev/null 2>&1 | tee "$sublog" >> "$plog"; then
        rc=1
    fi
    [ "$rc" -eq 0 ] && ran_tests "$sublog"
}
# Declared subcase cardinality for receipt counts: matrix tests execute
# more cases than the single Cargo invocation the log parser can observe.
subcase_count() {
    case "$1" in
        *test_clap_parity_multi_rate) echo 12 ;;  # 4 fixtures x 3 host rates
        *test_clap_parity_oversample) echo 2 ;;   # X2 + X4
        *test_clap_parity_asymmetric_stereo) echo 2 ;; # L + R independent renders
        *) echo 1 ;;
    esac
}
# Proptest case budget: the property test prints its configured case count
# (`HEAP_PROPTEST_CASES=<n>` under `--nocapture`). The budget is credited only
# when that invocation passes, because proptest reports success only after every
# case ran. An absent line records a typed GAP instead of a constant.
heap_proptest_cases() {
    sed -n 's/^HEAP_PROPTEST_CASES=\([0-9][0-9]*\)$/\1/p' "$1" 2>/dev/null | tail -n 1
}
# ── Fase catch-all ───────────────────────────────────────────────────────────
if should_run "catch-all"; then
    t_start=$SECONDS; plog="$LOG_DIR/long-catch-all.log"; phase "catch-all"
    catch_rc=0
    # Build outside the execution timeout; every #[ignore] suite has a dedicated phase.
    # Uses `release-nolto` (`opt-level = 3`, `lto = false`) so ~25 test binaries link without ThinLTO bottleneck.
    # Build matching `cdylib` (`--lib`) in the same profile/features for ABI-coupled `tests/clap.rs` suites.
    timeout --kill-after=30 1200 cargo build --locked --profile release-nolto --features testing --lib > "$plog" 2>&1 || catch_rc=$?
    if [ "$catch_rc" -eq 0 ]; then
        timeout --kill-after=30 1200 cargo test --locked --profile release-nolto --features testing --no-run --lib --bins --tests >> "$plog" 2>&1 || catch_rc=$?
    fi
    if [ "$catch_rc" -eq 0 ]; then
        catch_xvfb=()
        [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v xvfb-run >/dev/null 2>&1 && catch_xvfb=(xvfb-run -a --server-args="-screen 0 1280x800x24")
        if ! env CLAP_PLUGIN_UNDER_TEST="$CARGO_TARGET_DIR/release-nolto/libnam_plug.so" "${catch_xvfb[@]}" timeout --kill-after=30 "${NAM_PHASE_TIMEOUT_S:-300}" cargo test --locked --profile release-nolto --features testing --no-fail-fast --lib --bins --tests 2>&1 | tee -a "$plog"; then
            catch_rc=1
        fi
    fi
    close_phase "phase1" "catch-all" "$catch_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) "" false
else
    skip_phase "phase1" "catch-all"
fi
# ── Fase artifact ────────────────────────────────────────────────────────────
if should_run "artifact"; then
    t_start=$SECONDS; phase "artifact"
    plog="$LOG_DIR/long-artifact.log"; : > "$plog"
    # build: guarda de 1200s para --lib frio; execução: pior teste ~180s -> 400s
    plugin_under_test=""; exercised="false"; art_gaps=""; art_to=${NAM_PHASE_TIMEOUT_S:-400}
    if [ "$USE_ARTIFACT" = "1" ]; then
        plugin_under_test="$ARTIFACT_PATH"
        exercised="true"
    else
        echo "Building neutral release artifact (--lib)..." >> "$plog"
        timeout --kill-after=30 1200 cargo build --locked --release --lib --target-dir "$CARGO_TARGET_DIR/neutral-artifact" 2>&1 | tee -a "$plog"
        pst=("${PIPESTATUS[@]}")
        build_rc=${pst[0]}; [ "$build_rc" -eq 0 ] && build_rc=${pst[1]:-0}
        cand_alt="$CARGO_TARGET_DIR/neutral-artifact/release/libnam_plug.so"
        if [ "$build_rc" -ne 0 ]; then
            echo "ERROR: Neutral artifact build failed (rc=$build_rc)" >> "$plog"
        elif [ -f "$cand_alt" ]; then
            plugin_under_test="$cand_alt"
            echo "Using candidate release artifact: $plugin_under_test" >> "$plog"
        else
            echo "ERROR: Neutral artifact $cand_alt not found" >> "$plog"
        fi
    fi

    art_rc=0
    art_cases=0
    if [ -n "$plugin_under_test" ] && [ -f "$plugin_under_test" ]; then
        export CLAP_PLUGIN_UNDER_TEST="$plugin_under_test"
        render_bin="${NAM_CORE_RENDER_BIN:-}"
        if [ -z "$render_bin" ]; then
            for cand in build/namcore_render/tools/render build/namcore_render/Release/render build/namcore_render/Debug/render build/namcore_render/render; do
                if [ -f "$cand" ] && [ -x "$cand" ]; then
                    render_bin="$cand"
                    break
                fi
            done
        fi
        oracle_ok=0; [ -n "$render_bin" ] && [ -f "$render_bin" ] && [ -x "$render_bin" ] && oracle_ok=1
        if [ "$oracle_ok" = 1 ]; then
            export NAM_CORE_RENDER_BIN="$render_bin"
            [ "$STRICT" = "1" ] && export NAM_REQUIRE_CPP_ORACLE=1
        else
            gap "clap_parity:missing_cpp_oracle"; art_gaps="${art_gaps:+$art_gaps,}clap_parity:missing_cpp_oracle"
        fi

        # Oracle-free tests always run; oracle-backed parity only with a render binary.
        ARTIFACT_TESTS=(
            clap_cabsim_ir::test_cabsim_ir_changes_audio_release_artifact
            clap_parity_multi_sr::test_clap_parity_cabsim
        )
        [ "$oracle_ok" = 1 ] && ARTIFACT_TESTS+=(
            clap_parity_multi_sr::test_clap_parity_multi_rate
            clap_parity_multi_sr::test_clap_parity_oversample
            clap_parity_multi_sr::test_clap_parity_asymmetric_stereo
        )
        # Pre-compile `--test clap` outside the per-test execution timeout
        # (cold `--release` ThinLTO builds exceed the 400s run budget).
        timeout --kill-after=30 1200 cargo test --locked --features testing --release --no-run --test clap >> "$plog" 2>&1 || art_rc=1
        if [ "$art_rc" -eq 0 ]; then
            for atest in "${ARTIFACT_TESTS[@]}"; do
                if run_named "artifact" "$atest" timeout --kill-after=30 "$art_to" \
                    cargo test --locked --features testing --release --test clap "$atest" \
                    -- --ignored --exact --nocapture; then
                    art_cases=$((art_cases + $(subcase_count "$atest")))
                else
                    art_rc=1
                fi
            done
            if run_named "artifact" "reference_parity_harness_test::self_reference_control" \
                timeout --kill-after=30 "$art_to" cargo test --locked --features testing --test reference_parity_harness_test \
                self_reference_control_matches_identical_instance -- --ignored --exact --nocapture
            then art_cases=$((art_cases + 1)); else art_rc=1; fi
            if [ -n "${NAM_REFERENCE_RENDER_DIR:-}" ]; then
                if run_named "artifact" "reference_parity_harness_test::external_reference_parity" \
                    timeout --kill-after=30 "$art_to" cargo test --locked --features testing --test reference_parity_harness_test \
                    external_reference_parity -- --ignored --exact --nocapture
                then art_cases=$((art_cases + 1)); else art_rc=1; fi
            else
                gap "artifact:external_reference_renders_absent"; art_gaps="${art_gaps:+$art_gaps,}artifact:external_reference_renders_absent"
            fi
        fi

        # clap-validator if installed (isolated config/cwd, exact version and full test catalog)
        if [ "$art_rc" -eq 0 ]; then
            exercised="true"
            if command -v clap-validator >/dev/null 2>&1; then
                cv_dir=$(mktemp -d -t nam-plug-clapval.XXXXXX)
                cv_home="$cv_dir/home"
                cv_work="$cv_dir/work"
                mkdir -p "$cv_home/.nam/models" "$cv_work"
                for m in wavenet_a1_standard.nam a2_example.nam lstm.nam; do
                    [ -f "tests/fixtures/models/$m" ] && cp -f "tests/fixtures/models/$m" "$cv_home/.nam/models/"
                done
                cv_expected=$( ( . ./variables.env && printf '%s' "${CLAP_VALIDATOR_VERSION:-}" ) 2>/dev/null || true )
                cv_abs="$(cd "$(dirname "$plugin_under_test")" && pwd -P)/$(basename "$plugin_under_test")"
                cv_ver="$LOG_DIR/long-artifact-clap-validator-version.txt"
                cv_list="$LOG_DIR/long-artifact-clap-validator-list.json"
                cv_json="$LOG_DIR/long-artifact-clap-validator.json"
                : > "$cv_ver"; : > "$cv_list"; : > "$cv_json"
                if [ -z "$cv_expected" ]; then
                    echo "ERROR: CLAP_VALIDATOR_VERSION missing in variables.env" >> "$plog"
                    art_rc=1
                else
                    cv_rc=0
                    clap-validator --version > "$cv_ver" 2>> "$plog" || cv_rc=$?
                    [ "$cv_rc" -ne 0 ] || clap-validator list tests --json > "$cv_list" 2>> "$plog" || cv_rc=$?
                    if [ "$cv_rc" -eq 0 ]; then
                        env -u CLAP_VALIDATOR_CONFIG HOME="$cv_home" \
                            bash -c 'cd "$1" && exec timeout --kill-after=30 "$2" clap-validator validate --json "$3"' \
                            _ "$cv_work" "$art_to" "$cv_abs" > "$cv_json" 2>> "$plog" || cv_rc=$?
                    fi
                    if [ "$cv_rc" -eq 0 ]; then
                        "$PLUG_LONG_RECEIPT_BIN" validate-clap-validator \
                            --path "$cv_json" \
                            --list-tests "$cv_list" \
                            --version-file "$cv_ver" \
                            --expected-version "$cv_expected" \
                            --artifact "$cv_abs" >> "$plog" 2>&1 || cv_rc=$?
                    fi
                    if [ "$cv_rc" -ne 0 ]; then
                        echo "ERROR: clap-validator gate failed (rc=$cv_rc)" >> "$plog"
                        art_rc=1
                    fi
                fi
                rm -rf "$cv_dir"
            else
                gap "artifact:clap_validator_missing"; art_gaps="${art_gaps:+$art_gaps,}artifact:clap_validator_missing"
            fi
        fi
    else
        art_rc=1
    fi

    close_phase "phase3" "artifact" "$art_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) \
        "$art_cases" "$exercised" "$art_gaps"
else
    skip_phase "phase3" "artifact"
fi
# ── Fase perf ────────────────────────────────────────────────────────────────
if should_run "perf"; then
    t_start=$SECONDS; phase "perf"
    plog="$LOG_DIR/long-perf.log"; : > "$plog"
    if [ "$USE_ARTIFACT" = "1" ]; then
        perf_rc=0
        PERF_GUARD_BIN="$CARGO_TARGET_DIR/release/nam_perf_guard"
        timeout --kill-after=30 600 cargo build --locked --release --features testing --bin nam_perf_guard >> "$plog" 2>&1 || perf_rc=1
        # Certification requires a paired reference series validated in Rust by nam_perf_guard.
        perf_reference="$LOG_DIR/perf-reference.json"
        perf_ref_ready=0
        if [ "$perf_rc" -eq 0 ] && [ -x "$PERF_GUARD_BIN" ]; then
            sel_rc=0
            "$PERF_GUARD_BIN" select-reference --clap "$ARTIFACT_PATH" --reference "$perf_reference" \
                --candidate "$LOG_DIR/perf-certification-report.json" >> "$plog" 2>&1 || sel_rc=$?
            case "$sel_rc" in
                0)
                    perf_ref_ready=1
                    emit "PHASE: perf reference=selected"
                    ;;
                3)
                    emit "PHASE: perf reference=bootstrap"
                    timeout --kill-after=30 "${NAM_PHASE_TIMEOUT_S:-120}" "$PERF_GUARD_BIN" \
                        certify --clap "$ARTIFACT_PATH" --out "$perf_reference" >> "$plog" 2>&1 || true
                    sel_rc=0
                    "$PERF_GUARD_BIN" select-reference --clap "$ARTIFACT_PATH" --reference "$perf_reference" >> "$plog" 2>&1 || sel_rc=$?
                    if [ "$sel_rc" -eq 0 ]; then
                        perf_ref_ready=1
                    elif [ "$sel_rc" -ne 3 ]; then
                        perf_rc=1
                    fi
                    ;;
                *)
                    perf_rc=1
                    ;;
            esac
        fi
        if [ "$perf_rc" -ne 0 ] || [ ! -x "$PERF_GUARD_BIN" ]; then
            close_phase "phase4" "perf" 1 "$plog" $(( (SECONDS - t_start) * 1000 )) 0 true "" 0
        elif [ "$perf_ref_ready" -ne 1 ]; then
            gap "perf:reference_missing"
            append_receipt "phase4" "perf" "SKIP_CAPABILITY" "$plog" 0 0 false "perf:reference_missing"
        else
            # timeout: pior comando ~30s (nam_perf_guard certify); 2x p100 ≈ 120s
            if ! timeout --kill-after=30 "${NAM_PHASE_TIMEOUT_S:-120}" "$PERF_GUARD_BIN" \
                certify --clap "$ARTIFACT_PATH" --reference "$perf_reference" \
                --out "$LOG_DIR/perf-certification-report.json" 2>&1 | tee -a "$plog"; then
                perf_rc=1
            fi
            # one gate: nam_perf_guard certify (artifact evidence, not a Cargo test binary)
            close_phase "phase4" "perf" "$perf_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) 1 true "" 0
        fi
    else
        gap "perf:requires_artifact"
        append_receipt "phase4" "perf" "SKIP_CAPABILITY" "$plog" $(( (SECONDS - t_start) * 1000 )) 0 false "perf:requires_artifact"
    fi
else
    skip_phase "phase4" "perf"
fi
# ── Fase gui ─────────────────────────────────────────────────────────────────
if should_run "gui"; then
    t_start=$SECONDS; phase "gui"
    plog="$LOG_DIR/long-gui.log"; : > "$plog"
    if ! command -v xvfb-run >/dev/null 2>&1; then
        gap "gui:xvfb_not_found"
        append_receipt "phase2" "gui" "SKIP_CAPABILITY" "$plog" $(( (SECONDS - t_start) * 1000 )) 0 false "gui:xvfb_not_found"
    else
        # timeout: pior teste ~1.2s (~120s frio); 2x p100 ≈ 300s
        gui_to=${NAM_PHASE_TIMEOUT_S:-300}; gui_rc=0; gui_passed=0
        GUI_TESTS=(
            clap::extensions::gui::gui_lifecycle_integration_test::gui_x11_embedded_open_close_cycles_no_leak
            clap::extensions::gui::gui_lifecycle_integration_test::gui_x11_lifecycle_embedded_set_parent_honest
            clap::extensions::gui::gui_lifecycle_integration_test::gui_x11_lifecycle_hide_after_show_with_real_window
            clap::extensions::gui::gui_lifecycle_integration_test::gui_x11_two_instances_open_and_close_independently
            clap::processor::tests::processor_gui_test::tests::gui_x11_headless_clipboard_works
            clap::processor::tests::processor_gui_test::tests::gui_x11_headless_floating_window_lifecycle
        )
        timeout --kill-after=30 600 cargo test --locked --features testing,gui-x11 --profile release-nolto --lib --no-run >> "$plog" 2>&1 || gui_rc=1
        if [ "$gui_rc" -eq 0 ]; then
            for gt in "${GUI_TESTS[@]}"; do
                gname="${gt##*::}"; gsub="$LOG_DIR/long-gui-$gname.log"
                # --nocapture exposes TEST_RESULT[...] lines; a GAP is an explicit gap, never a silent PASS.
                if LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NAM_GUI_DEDICATED_X11=1 NAM_GUI_TIMEOUT_MS="${NAM_GUI_TIMEOUT_MS:-15000}" \
                    run_named "gui" "$gt" timeout --kill-after=30 "$gui_to" env -u WAYLAND_DISPLAY xvfb-run -a -e "$LOG_DIR/long-gui-xvfb.log" --server-args="-screen 0 1280x800x24" \
                    cargo test --locked --features testing,gui-x11 --profile release-nolto --lib "$gt" -- --ignored --exact --nocapture; then
                    gap_line="$(grep -o 'TEST_RESULT\[[^]]*\]=GAP:[^[:space:]]*' "$gsub" 2>/dev/null | head -n 1 || true)"
                    if [ -n "$gap_line" ]; then
                        gap "gui:$gname:${gap_line##*=GAP:}"; gui_rc=1
                    else
                        gui_passed=$((gui_passed + 1))
                    fi
                else
                    gui_rc=1
                fi
            done
        fi
        close_phase "phase2" "gui" "$gui_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) "$gui_passed" false
    fi
else
    skip_phase "phase2" "gui"
fi
# run_feature_test <prefix> <label> <rc_var> <timeout_s> <cargo args...>
run_feature_test() {
    local prefix=$1 label=$2 rc_var=$3 to=$4; shift 4
    local tname="${2:-${1#--}}" sublog rc=0
    case "$1" in
        --test) case "${3:-}" in ""|--*) tname="$2" ;; *) tname="$2-$3" ;; esac ;;
        --lib) case "${2:-}" in ""|--*) tname="lib" ;; esac ;;
    esac
    sublog="$LOG_DIR/long-${prefix}-${tname##*::}.log"
    LAST_SUBLOG="$sublog"
    echo "--- Running ${label}: $* ---" >> "$plog"
    if ! timeout --kill-after=30 "$to" "${heap_wrap[@]}" cargo test --locked --features testing,heap-audit --profile release-nolto "$@" < /dev/null 2>&1 | tee "$sublog" >> "$plog"; then
        rc=1
    fi
    if [ "$rc" -ne 0 ] || ! ran_tests "$sublog"; then
        printf -v "$rc_var" 1
        return 1
    fi
    return 0
}
sub_passed() { awk '/^test result:/ { for (i=1; i<=NF; i++) if ($i == "passed;") s += $(i-1) } END { print s + 0 }' "$1"; }
# ── Fase heap-audit (determinística; hospedada) ──────────────────────────────
if should_run "heap-audit"; then
    t_start=$SECONDS; phase "heap-audit"
    plog="$LOG_DIR/long-heap-audit.log"; : > "$plog"
    # timeout: pior comando ~215s (build heap-audit + soak); 2x p100 ≈ 500s
    heap_rc=0; heap_cases=0; heap_gaps=""; heap_to=${NAM_PHASE_TIMEOUT_S:-500}; heap_wrap=()
    run_heap_test() { run_feature_test heap "heap/RT test" heap_rc "$heap_to" "$@"; }
    # Supply a headless X11 display for --lib when DISPLAY is unset so GUI rollback tests execute instead of returning early.
    if [ -z "${DISPLAY:-}" ] && command -v xvfb-run >/dev/null 2>&1; then heap_wrap=(env LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe xvfb-run -a --server-args="-screen 0 1280x800x24"); fi
    if run_heap_test --lib --no-fail-fast -- --nocapture; then heap_cases=$((heap_cases + $(sub_passed "$LAST_SUBLOG"))); fi
    heap_wrap=()
    if run_heap_test --lib test_gc_stress_1000_swaps -- --ignored; then heap_cases=$((heap_cases + 1)); fi
    if run_heap_test --lib test_gc_drain_on_destroy_no_leak -- --ignored; then heap_cases=$((heap_cases + 1)); fi
    if run_heap_test --lib test_teardown_drains_rt_parking_lot_off_rt -- --ignored; then heap_cases=$((heap_cases + 1)); fi
    if run_heap_test --lib test_corrupted_states_10000_heap_stable -- --ignored --test-threads=1; then heap_cases=$((heap_cases + 1)); fi
    if run_heap_test --test cabinet_slot_and_bypass_test --no-fail-fast -- --nocapture; then heap_cases=$((heap_cases + $(sub_passed "$LAST_SUBLOG"))); fi
    if run_heap_test --test clap_quiescence_test --no-fail-fast -- --nocapture; then heap_cases=$((heap_cases + $(sub_passed "$LAST_SUBLOG"))); fi
    if run_heap_test --test musical_gate_parity_test --no-fail-fast -- --nocapture; then heap_cases=$((heap_cases + $(sub_passed "$LAST_SUBLOG"))); fi
    if timeout --kill-after=30 "$heap_to" cargo build --locked --features testing,heap-audit --profile release-nolto --lib >> "$plog" 2>&1; then
        _prev_clap_so="${CLAP_PLUGIN_UNDER_TEST-__UNSET__}"
        export CLAP_PLUGIN_UNDER_TEST="$CARGO_TARGET_DIR/release-nolto/libnam_plug.so"
        if run_heap_test --test clap --no-fail-fast -- --nocapture; then heap_cases=$((heap_cases + $(sub_passed "$LAST_SUBLOG"))); fi
        if run_heap_test --test clap test_multi_instance_rt_priority -- --ignored --test-threads=1; then heap_cases=$((heap_cases + 1)); fi
        if [ "$_prev_clap_so" = "__UNSET__" ]; then unset CLAP_PLUGIN_UNDER_TEST; else export CLAP_PLUGIN_UNDER_TEST="$_prev_clap_so"; fi
    else
        heap_rc=1
    fi
    if run_heap_test --test heap_audit prop_gc_swap_idempotence -- --ignored --nocapture; then
        heap_cases=$((heap_cases + 1))
        heap_n=$(heap_proptest_cases "$LAST_SUBLOG")
        if [ -n "$heap_n" ]; then heap_cases=$((heap_cases + heap_n));
        else gap "heap:proptest_cases_unreported"; heap_gaps="heap:proptest_cases_unreported"; fi
    fi

    close_phase "phase5" "heap-audit" "$heap_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) "$heap_cases" false "$heap_gaps"
else
    skip_phase "phase5" "heap-audit"
fi
# ── Fase rt-heap (limiares de tempo; operador-only, nunca no CI hospedado) ────
if should_run "rt-heap"; then
    t_start=$SECONDS; phase "rt-heap"
    plog="$LOG_DIR/long-rt-heap.log"; : > "$plog"
    rt_rc=0; rt_cases=0; rt_gaps=""; rt_to=${NAM_PHASE_TIMEOUT_S:-500}
    if [ -z "$PLUG_AB_OPT_BIN" ]; then
        if cargo build --locked --bin plug_ab_opt >> "$plog" 2>&1 && [ -x "$CARGO_TARGET_DIR/debug/plug_ab_opt" ]; then
            PLUG_AB_OPT_BIN="$CARGO_TARGET_DIR/debug/plug_ab_opt"
        else
            gap "rt-heap:plug_ab_opt_unavailable"; rt_gaps="rt-heap:plug_ab_opt_unavailable"
        fi
    fi
    if ! timeout --kill-after=30 600 cargo test --locked --features testing,heap-audit --profile release-nolto --lib --no-run >> "$plog" 2>&1; then
        rt_rc=1
    fi
    run_rt_heap_test() {
        local tname="${2:-lib}" sublog rc=0
        sublog="$LOG_DIR/long-rt-heap-${tname##*::}.log"
        LAST_SUBLOG="$sublog"
        echo "--- Running RT timing test: $* ---" >> "$plog"
        local -a rt_wrap=()
        if [ -n "$PLUG_AB_OPT_BIN" ] && [ -x "$PLUG_AB_OPT_BIN" ]; then
            rt_wrap=("$PLUG_AB_OPT_BIN" pin --)
            [ "$HAS_CHRT_FIFO" = 1 ] && rt_wrap+=(chrt -f 80)
        fi
        if ! timeout --kill-after=30 "$rt_to" "${rt_wrap[@]}" cargo test --locked --features testing,heap-audit --profile release-nolto "$@" < /dev/null 2>&1 | tee "$sublog" >> "$plog"; then
            rc=1
        fi
        if [ "$rc" -ne 0 ] || ! ran_tests "$sublog"; then
            rt_rc=1; return 1
        fi
        return 0
    }

    if [ "$rt_rc" -eq 0 ]; then
        if run_rt_heap_test --lib test_structural_burst_p99_within_contract -- --ignored --test-threads=1; then rt_cases=$((rt_cases + 1)); fi
        if run_rt_heap_test --lib processor_drain_latency_test -- --ignored --test-threads=1; then rt_cases=$((rt_cases + $(sub_passed "$LAST_SUBLOG"))); fi
        if run_rt_heap_test --lib test_reset_wall_clock_time_within_contract -- --ignored --test-threads=1; then rt_cases=$((rt_cases + 1)); fi
        if run_rt_heap_test --lib measure_non_finite_containment_callback_distribution -- --ignored --test-threads=1; then rt_cases=$((rt_cases + 1)); fi
    fi

    close_phase "phase6" "rt-heap" "$rt_rc" "$plog" $(( (SECONDS - t_start) * 1000 )) "$rt_cases" false "$rt_gaps"
else
    skip_phase "phase6" "rt-heap"
fi

if [ -n "$ONLY_PHASES" ]; then
    SCOPE=partial; subset_tag=${ONLY_PHASES#,}; subset_tag=${subset_tag%,}
    emit "PHASE: phase-selection PASS only-subset:${subset_tag//,/+}"
else
    # ── Terminal receipt derivation & verification (full runs only) ─────────────
    RECEIPT_READY=0
    if [ "$USE_ARTIFACT" = "1" ]; then
        if ! "$PLUG_LONG_RECEIPT_BIN" verify-artifact --out "$RECEIPT" --artifact "$ARTIFACT_PATH" \
            >> "$LOG_DIR/tests-long-verify-artifact.log" 2>&1; then
            GAPS+=("artifact:sha_mismatch")
            FAILS+=("artifact_binding")
            emit "PHASE: verify-artifact FAIL log=$LOG_DIR/tests-long-verify-artifact.log"
        else
            emit "PHASE: verify-artifact PASS log=$LOG_DIR/tests-long-verify-artifact.log"
        fi
    fi
    if "$PLUG_LONG_RECEIPT_BIN" summary --out "$RECEIPT" >> "$LOG_DIR/tests-long-receipt.log" 2>&1; then
        val_cmd=("$PLUG_LONG_RECEIPT_BIN" validate --out "$RECEIPT")
        [ "$STRICT" = "1" ] && val_cmd+=(--strict)
        if "${val_cmd[@]}" >> "$LOG_DIR/tests-long-receipt.log" 2>&1; then
            RECEIPT_READY=1
        else
            FAILS+=("receipt_validation")
        fi
    else
        FAILS+=("receipt-summary"); emit "PHASE: receipt-summary FAIL"
    fi
    if [ "$RECEIPT_READY" = "1" ] && [ ${#FAILS[@]} -eq 0 ]; then
        if mv -f "$RECEIPT" "$RECEIPT_FINAL"; then
            emit "PHASE: receipt-publish PASS log=$RECEIPT_FINAL"
        else
            FAILS+=("receipt-publish"); emit "PHASE: receipt-publish FAIL"
        fi
    fi
fi

for g in ${GAPS[@]+"${GAPS[@]}"}; do emit_text "GAP: $g"; done
if [ ${#FAILS[@]} -gt 0 ]; then emit_text "OVERALL: FAILED"
elif [ -n "$ONLY_PHASES" ]; then emit_text "OVERALL: PARTIAL (--only: recibo sem overall, não certificável)"
elif [ ${#GAPS[@]} -gt 0 ]; then emit_text "OVERALL: COMPLETED_WITH_GAPS"
else emit_text "OVERALL: PASSED"; fi

finish
