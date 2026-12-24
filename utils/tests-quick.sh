#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
# tests-quick.sh — Execução da disciplina rápida de testes. Classe A.
# Uso: utils/tests-quick.sh [-h|--help]
# Orçamento: 64          # +12: excerpt de falha persistido, gap de fase bloqueada e heap-audit do cabinet
set -x; PS4='+ ${BASH_SOURCE##*/}:${LINENO}: '
set -euo pipefail
cd "$(dirname "$0")/.."
. utils/_lib.sh

case "$#:${1:-}" in
  0:) ;;
  1:-h|1:--help) help_exit "Uso: utils/tests-quick.sh" ;;
  *) usage_fail "tests-quick.sh aceita apenas -h/--help" ;;
esac
lib_init
PHASE_NAME=init; CUR_LOG="$LOG_DIR/quick-init.log"
trap 'trap_fail $?' ERR

capture_fail() {
  local log=$1 excerpt="${1%.log}-fail.log"
  grep -C 3 -E '(panicked at|FAILED)' "$log" | head -n 240 > "$excerpt" 2>/dev/null || true
  if [ -s "$excerpt" ]; then
    sed -n '1,80p' "$excerpt"
  else
    rm -f "$excerpt"
    echo "--- Cargo/build failure (tail of $log) ---" >&2
    tail -n 25 "$log" >&2
  fi
}

PHASE_NAME=tests; CUR_LOG="$LOG_DIR/quick-tests.log"; phase tests
rc_tests=0
cargo build --locked --lib > "$CUR_LOG" 2>&1 || rc_tests=$?
if [ "$rc_tests" -eq 0 ]; then
  quick_xvfb=()
  [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v xvfb-run >/dev/null 2>&1 && quick_xvfb=(xvfb-run -a --server-args="-screen 0 1280x800x24")
  "${quick_xvfb[@]}" cargo test --locked --features testing --no-fail-fast >> "$CUR_LOG" 2>&1 || rc_tests=$?
fi
if [ "$rc_tests" -ne 0 ]; then
  capture_fail "$CUR_LOG"
else
  rm -f "${CUR_LOG%.log}-fail.log"
fi
emit "$(awk '/test result: / { p+=$4; f+=$6; i+=$8 } END { printf "PHASE: tests-summary passed=%d failed=%d ignored=%d", p, f, i }' "$CUR_LOG")"
# Measured: x86=566 passed (local, 2026-12-04); aarch64=533 expected (532 + split); threshold=400
[ "$rc_tests" -eq 0 ] && assert_ran_tests "$CUR_LOG" 400 || { FAILS+=(tests); emit "PHASE: tests FAIL rc=$rc_tests log=$CUR_LOG"; PHASE_NAME=heap-audit; gap "blocked_by_tests"; finish || exit 1; exit 1; }
emit "PHASE: tests PASS log=$CUR_LOG"

# Mantido no quick (custo medido 12.4% <= 20% do quick total; zero-alloc RT gate)
PHASE_NAME=heap-audit; CUR_LOG_HEAP="$LOG_DIR/quick-heap-audit.log"; CUR_LOG_CAB="$LOG_DIR/quick-heap-audit-cabinet.log"; phase heap-audit
rc_heap=0; rc_cab=0
CUR_LOG="$CUR_LOG_HEAP"
cargo test --locked --features testing,heap-audit --lib processor_heap_audit_test > "$CUR_LOG_HEAP" 2>&1 || rc_heap=$?
if [ "$rc_heap" -ne 0 ]; then capture_fail "$CUR_LOG_HEAP"; else rm -f "${CUR_LOG_HEAP%.log}-fail.log"; fi
[ "$rc_heap" -eq 0 ] && assert_ran_tests "$CUR_LOG_HEAP" 14 || { FAILS+=(heap-audit); emit "PHASE: heap-audit FAIL rc=$rc_heap log=$CUR_LOG_HEAP"; finish || exit 1; exit 1; }
CUR_LOG="$CUR_LOG_CAB"
cargo test --locked --features testing,heap-audit --test cabinet_slot_and_bypass_test t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit > "$CUR_LOG_CAB" 2>&1 || rc_cab=$?
if [ "$rc_cab" -ne 0 ]; then capture_fail "$CUR_LOG_CAB"; else rm -f "${CUR_LOG_CAB%.log}-fail.log"; fi
[ "$rc_cab" -eq 0 ] && assert_ran_tests "$CUR_LOG_CAB" 1 || { FAILS+=(heap-audit); emit "PHASE: heap-audit FAIL rc=$rc_cab log=$CUR_LOG_CAB"; finish || exit 1; exit 1; }
emit "PHASE: heap-audit PASS log=$CUR_LOG_HEAP"

finish || exit 1
