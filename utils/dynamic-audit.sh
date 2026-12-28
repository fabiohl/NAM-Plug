#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
# dynamic-audit.sh — Out-of-band Miri, ASan, TSan and Fuzz dynamic audit. Classe D.
# Uso: utils/dynamic-audit.sh [--only <fase[,…]>] [--fuzz-seconds <n>]
# Orçamento: 245  # +45: assert_miri_many_seeds, llvm-symbolizer, asan-suppressions, asan-build-lib, ignored GC stress targets
set -x; PS4='+ ${BASH_SOURCE##*/}:${LINENO}: '
set -eEuo pipefail
cd "$(dirname "$0")/.."
. utils/_lib.sh

FUZZ_SECONDS=30
ONLY_CSV=""
ALL_PHASES=(miri asan tsan fuzz)
SELECTED=()

is_valid_phase() { case "$1" in miri|asan|tsan|fuzz) return 0 ;; *) return 1 ;; esac; }
has_phase() { local p; for p in "${SELECTED[@]}"; do [ "$p" = "$1" ] && return 0; done; return 1; }
usage() {
  printf '%s\n' "Usage: utils/dynamic-audit.sh [--only <phase[,...]>] [--fuzz-seconds <n>]" \
    "  --only <csv>        Run only selected phases (miri,asan,tsan,fuzz); sets scope=partial" \
    "  --fuzz-seconds <n>  LibFuzzer budget per target in seconds (integer >= 1; default: 30)" \
    "  -h, --help          Show this help message and exit"
}

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; help_exit ;;
    --only)
      [ $# -ge 2 ] && [ -n "$2" ] || usage_fail "dynamic-audit.sh: --only requires a phase list"
      ONLY_CSV="$2"; SCOPE=partial; shift 2 ;;
    --fuzz-seconds)
      [ $# -ge 2 ] && [[ "$2" =~ ^[1-9][0-9]*$ ]] || usage_fail "dynamic-audit.sh: --fuzz-seconds requires an integer >= 1"
      FUZZ_SECONDS="$2"; shift 2 ;;
    *) usage_fail "dynamic-audit.sh: unrecognized argument '$1'" ;;
  esac
done

if [ -n "$ONLY_CSV" ]; then
  [[ "$ONLY_CSV" != *, ]] && [[ "$ONLY_CSV" != ,* ]] && [[ "$ONLY_CSV" != *,,* ]] \
    || usage_fail "dynamic-audit.sh: empty phase name in --only '$ONLY_CSV'"
  IFS=',' read -r -a _req <<< "$ONLY_CSV"
  for _p in "${_req[@]}"; do
    is_valid_phase "$_p" || usage_fail "dynamic-audit.sh: invalid phase '$_p' (expected: miri,asan,tsan,fuzz)"
    has_phase "$_p" || SELECTED+=("$_p")
  done
else
  SELECTED=("${ALL_PHASES[@]}")
fi

lib_init
trap 'trap_fail $?' ERR

OS_NAME="$(uname -s)"
HOST_ARCH="$(uname -m)"
ARCH_FLAGS=""
[ "$HOST_ARCH" = "x86_64" ] && ARCH_FLAGS="-Ctarget-cpu=x86-64-v3"
SYM_BIN="$(command -v llvm-symbolizer || command -v llvm-symbolizer-22 || command -v llvm-symbolizer-21 || command -v llvm-symbolizer-20 || command -v llvm-symbolizer-19 || command -v llvm-symbolizer-18 || true)"
XVFB_PREFIX=()
if [ "${NAM_GUI_DEDICATED_X11:-0}" != "1" ] && command -v xvfb-run >/dev/null 2>&1; then
  XVFB_PREFIX=(env -u WAYLAND_DISPLAY LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe xvfb-run -a --server-args="-screen 0 1280x800x24")
fi

fail_closed() {
  local rc="$1" label="$2" msg="${3:-}"
  FAILS+=("$label")
  emit "PHASE: $label FAIL rc=$rc${msg:+ ($msg)}"
  finish || true
  exit "$rc"
}

run_logged_phase() {
  local label="$1" min_tests="$2" log="$LOG_DIR/dynamic-audit-${1}.log" pst rc trc
  shift 2
  PHASE_NAME="$label"; CUR_LOG="$log"; emit "PHASE: $label"
  set +e; trap - ERR
  "$@" 2>&1 | tee "$log"; pst=("${PIPESTATUS[@]}"); rc=${pst[0]}; trc=${pst[1]}
  set -e; trap 'trap_fail $?' ERR
  [ "$trc" -eq 0 ] || fail_closed "$trc" "log-$label" "tee failed log=$log"
  if [ "$rc" -ne 0 ]; then
    FAILS+=("$label"); emit "PHASE: $label FAIL rc=$rc log=$log"; finish || true; exit 1
  fi
  if [ "$min_tests" -gt 0 ] && ! assert_ran_tests "$log" "$min_tests"; then
    FAILS+=("$label"); emit "PHASE: $label FAIL rc=1 log=$log (expected >= $min_tests passed tests)"; finish || true; exit 1
  fi
  emit "PHASE: $label PASS log=$log"
}

assert_miri_many_seeds() {
  local log="$1" min="$2" clean max_p
  clean="$(sed -E 's/\x1b\[[0-9;]*[A-Za-z]//g' "$log")"
  grep -qE 'Trying seed: [0-9]+' <<<"$clean" || return 1
  grep -qE 'test result: FAILED' <<<"$clean" && return 1
  max_p="$(grep -oE '[0-9]+ passed;' <<<"$clean" | awk '{if ($1+0 > m) m=$1+0} END {print m+0}')"
  [ "${max_p:-0}" -ge "$min" ]
}

run_miri_target() {
  local label="$1" min="$2" extra="$3"
  shift 3
  local base="-Zmiri-disable-isolation -Zmiri-strict-provenance"
  if [[ "$extra" == *-Zmiri-many-seeds* ]]; then
    local log="$LOG_DIR/dynamic-audit-${label}.log" pst rc trc
    PHASE_NAME="$label"; CUR_LOG="$log"; emit "PHASE: $label"
    set +e; trap - ERR
    env MIRIFLAGS="${base}${extra:+ $extra}" CARGO_BUILD_WARNINGS=allow \
      cargo +nightly miri test "$@" -- --quiet 2>&1 | tee "$log"; pst=("${PIPESTATUS[@]}"); rc=${pst[0]}; trc=${pst[1]}
    set -e; trap 'trap_fail $?' ERR
    [ "$trc" -eq 0 ] || fail_closed "$trc" "log-$label" "tee failed log=$log"
    [ "$rc" -eq 0 ] || fail_closed 1 "$label" "log=$log"
    assert_miri_many_seeds "$log" "$min" || fail_closed 1 "$label" "log=$log (expected >= $min passed tests across seeds)"
    emit "PHASE: $label PASS log=$log"
    return 0
  fi
  run_logged_phase "$label" "$min" env \
    MIRIFLAGS="${base}${extra:+ $extra}" \
    CARGO_BUILD_WARNINGS=allow \
    cargo +nightly miri test "$@" -- --quiet
}

phase_miri() {
  PHASE_NAME="miri-preflight"
  require_nightly miri rust-src || fail_closed $? "miri-preflight" "missing nightly/miri/rust-src"
  export CARGO_TARGET_DIR="$PWD/target/dynamic-audit/miri"
  run_logged_phase "miri-setup" 0 env CARGO_BUILD_WARNINGS=allow cargo +nightly miri setup

  # -Zmiri-ignore-leaks is scoped strictly to retired_box (intentional RT overflow leak).
  run_miri_target "miri-retired-box"       2  "-Zmiri-ignore-leaks -Zmiri-many-seeds=0..8" --locked --lib clap::plugin::retired_box::tests
  run_miri_target "miri-retired-box-tb"    2  "-Zmiri-ignore-leaks -Zmiri-tree-borrows"      --locked --lib clap::plugin::retired_box::tests
  run_miri_target "miri-gui-bridge"        1  "-Zmiri-many-seeds=0..8"                       --locked --lib clap::gui::tests::test_gui_host_bridge_roundtrip
  run_miri_target "miri-gui-bridge-tb"     1  "-Zmiri-tree-borrows"                          --locked --lib clap::gui::tests::test_gui_host_bridge_roundtrip
  run_miri_target "miri-quiescence"        11 "-Zmiri-many-seeds=0..8"                       --locked --lib clap::plugin::quiescence::quiescence_test
  run_miri_target "miri-quiescence-tb"     11 "-Zmiri-tree-borrows"                          --locked --lib clap::plugin::quiescence::quiescence_test
  # Calibrated against real runs; clack 0.2.0 requires -Zmiri-tree-borrows for
  # channels and shared_test (upstream Stacked Borrows violation).
  run_miri_target "miri-channels"          6  "-Zmiri-tree-borrows" --locked --lib clap::processor::dsp::channels::tests
  run_miri_target "miri-audio-output"      4  ""                    --locked --lib clap::processor::dsp::orchestrator::audio_loop::output::output_test
  run_miri_target "miri-shared"            11 "-Zmiri-tree-borrows" --locked --lib clap::plugin::shared::shared_test
  run_miri_target "miri-pending-loads"     2  ""                    --locked --lib clap::plugin::main_thread::housekeeping::pending_loads::tests
  run_miri_target "miri-command-scheduler" 22 ""                    --locked --lib clap::plugin::command_scheduler::tests
}

phase_asan() {
  if [ "$OS_NAME" != "Linux" ]; then PHASE_NAME="asan"; gap "asan:unsupported-os"; return 0; fi
  PHASE_NAME="asan-preflight"
  require_nightly rust-src || fail_closed $? "asan-preflight" "missing nightly/rust-src"
  local host_triple asan_flags asan_opts
  host_triple="$(rustc +nightly -vV | sed -n 's/^host: //p')"
  asan_flags="${ARCH_FLAGS:+$ARCH_FLAGS }-Zsanitizer=address -Copt-level=1 -Cdebug-assertions=on -Cdebuginfo=1 -Cforce-frame-pointers=yes -Clink-arg=-Wl,--export-dynamic"
  asan_opts="detect_leaks=0:detect_stack_use_after_return=1:strict_string_checks=1:halt_on_error=1:abort_on_error=1"
  [ -f "$PWD/utils/asan-suppressions.txt" ] && asan_opts="${asan_opts}:suppressions=$PWD/utils/asan-suppressions.txt"
  export CARGO_TARGET_DIR="$PWD/target/dynamic-audit/asan"
  local asan_so="$CARGO_TARGET_DIR/$host_triple/debug/libnam_plug.so"
  run_logged_phase "asan-build-lib" 0 env \
    CARGO_BUILD_WARNINGS=allow RUSTFLAGS="$asan_flags" \
    cargo +nightly build --locked -Zbuild-std --target "$host_triple" --lib --features testing
  run_logged_phase "asan" 700 env \
    CARGO_BUILD_WARNINGS=allow RUSTFLAGS="$asan_flags" ASAN_OPTIONS="$asan_opts" \
    CLAP_PLUGIN_UNDER_TEST="$asan_so" \
    ${SYM_BIN:+ASAN_SYMBOLIZER_PATH="$SYM_BIN"} \
    ${XVFB_PREFIX[@]+"${XVFB_PREFIX[@]}"} cargo +nightly test --locked -Zbuild-std \
      --target "$host_triple" --lib --tests --features testing --no-fail-fast
  run_logged_phase "asan-gc-stress" 3 env \
    CARGO_BUILD_WARNINGS=allow RUSTFLAGS="$asan_flags" ASAN_OPTIONS="$asan_opts" \
    CLAP_PLUGIN_UNDER_TEST="$asan_so" \
    ${SYM_BIN:+ASAN_SYMBOLIZER_PATH="$SYM_BIN"} \
    ${XVFB_PREFIX[@]+"${XVFB_PREFIX[@]}"} cargo +nightly test --locked -Zbuild-std \
      --target "$host_triple" --lib clap::processor::tests::processor_gc_stress_test --features testing \
      --no-fail-fast -- --include-ignored
}

phase_tsan() {
  if [ "$OS_NAME" != "Linux" ]; then PHASE_NAME="tsan"; gap "tsan:unsupported-os"; return 0; fi
  PHASE_NAME="tsan-preflight"
  require_nightly rust-src || fail_closed $? "tsan-preflight" "missing nightly/rust-src"
  local host_triple tsan_flags tsan_opts
  host_triple="$(rustc +nightly -vV | sed -n 's/^host: //p')"
  tsan_flags="${ARCH_FLAGS:+$ARCH_FLAGS }-Zsanitizer=thread -Copt-level=1 -Cdebug-assertions=on -Cdebuginfo=1 -Cforce-frame-pointers=yes"
  tsan_opts="halt_on_error=1:second_deadlock_stack=1:history_size=7"
  [ -f "$PWD/utils/tsan-suppressions.txt" ] && tsan_opts="${tsan_opts}:suppressions=$PWD/utils/tsan-suppressions.txt"
  export CARGO_TARGET_DIR="$PWD/target/dynamic-audit/tsan"
  run_tsan_target() {
    local label="$1" min="$2"; shift 2
    run_logged_phase "$label" "$min" env \
      CARGO_BUILD_WARNINGS=allow RUSTFLAGS="$tsan_flags" TSAN_OPTIONS="$tsan_opts" \
      ${SYM_BIN:+TSAN_SYMBOLIZER_PATH="$SYM_BIN"} \
      ${XVFB_PREFIX[@]+"${XVFB_PREFIX[@]}"} setarch "$HOST_ARCH" -R cargo +nightly test \
        --locked -Zbuild-std --target "$host_triple" --features testing --no-fail-fast "$@"
  }
  run_tsan_target "tsan-plugin"         82  --lib clap::plugin
  run_tsan_target "tsan-gui"            30  --lib clap::gui
  # `-Cdebug-assertions=on` keeps `prewarm_static = true` so reset convergence
  # counts remain deterministic even under ~10x TSan slowdown.
  run_tsan_target "tsan-processor"      340 --lib clap::processor -- --test-threads=1
  run_tsan_target "tsan-processor-gc"   3   --lib clap::processor::tests::processor_gc_stress_test -- --include-ignored
  run_tsan_target "tsan-quiescence"     1   --test clap_quiescence_test
  run_tsan_target "tsan-e0-containment" 6   --test clap_e0_containment_test
  run_tsan_target "tsan-cabinet-slot"   4   --test cabinet_slot_and_bypass_test
}

assert_fuzz_ran() {
  local log="$1" clean
  clean="$(sed -E 's/\x1b\[[0-9;]*[A-Za-z]//g' "$log")"
  grep -qE 'stat::number_of_executed_units: [1-9]|\bDONE\b' <<<"$clean"
}

phase_fuzz() {
  PHASE_NAME="fuzz-preflight"
  require_nightly fuzz rust-src || fail_closed $? "fuzz-preflight" "missing nightly/fuzz/rust-src"
  [ -f "fuzz/Cargo.toml" ] || fail_closed 2 "fuzz-preflight" "missing fuzz/Cargo.toml"
  unset CARGO_TARGET_DIR
  local spec t dict_file seed_dir log pst rc trc
  for spec in fuzz_clap_state:clap_state.dict fuzz_cab_nam:cab_nam.dict fuzz_param_events:; do
    t="${spec%%:*}"; dict_file="${spec#*:}"
    mkdir -p "fuzz/corpus/$t"
    local args=("$t" "fuzz/corpus/$t")
    seed_dir="fuzz/seeds/$t"
    [ -d "$seed_dir" ] && args+=("$seed_dir")
    local fuzzer_args=("-max_total_time=$FUZZ_SECONDS" "-max_len=65536" "-rss_limit_mb=2048" "-timeout=10")
    [ -n "$dict_file" ] && [ -f "fuzz/dict/$dict_file" ] && fuzzer_args+=("-dict=fuzz/dict/$dict_file")
    log="$LOG_DIR/dynamic-audit-fuzz-${t}.log"
    PHASE_NAME="fuzz-$t"; CUR_LOG="$log"; emit "PHASE: fuzz-$t"
    set +e; trap - ERR
    env ${ARCH_FLAGS:+RUSTFLAGS="$ARCH_FLAGS"} CARGO_BUILD_WARNINGS=allow \
      cargo +nightly fuzz run "${args[@]}" -- "${fuzzer_args[@]}" 2>&1 | tee "$log"
    pst=("${PIPESTATUS[@]}"); rc=${pst[0]}; trc=${pst[1]}
    set -e; trap 'trap_fail $?' ERR
    [ "$trc" -eq 0 ] || fail_closed "$trc" "log-fuzz-$t" "tee failed log=$log"
    if [ "$rc" -ne 0 ]; then
      FAILS+=("fuzz-$t"); emit "PHASE: fuzz-$t FAIL rc=$rc log=$log"; finish || true; exit 1
    fi
    if ! assert_fuzz_ran "$log"; then
      FAILS+=("fuzz-$t"); emit "PHASE: fuzz-$t FAIL rc=1 log=$log (no libFuzzer execution proof)"; finish || true; exit 1
    fi
    emit "PHASE: fuzz-$t PASS log=$log"
  done
}

for _p in "${ALL_PHASES[@]}"; do has_phase "$_p" && "phase_${_p}"; done
finish
