#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
# mod-update.sh — Utilitário de atualização de dependências. Classe D.
# Uso: utils/mod-update.sh [-h|--help]
# Orçamento: 60
set -x; PS4='+ ${BASH_SOURCE##*/}:${LINENO}: '
set -euo pipefail
cd "$(dirname "$0")/.."
. utils/_lib.sh

case "${1:-}" in "") ;; -h|--help) help_exit "Uso: utils/mod-update.sh" ;; *) usage_fail "mod-update.sh aceita apenas -h/--help" ;; esac
lib_init
trap 'trap_fail $?' ERR

# 1. Update Rust Toolchain
if command -v rustup &>/dev/null; then
    run_step rustup rustup update || true
else
    warn "rustup not found. Skipping toolchain update."; gap "rustup-missing"
fi

# 2. Upgrade dependencies in Cargo.toml
if command -v cargo-upgrade >/dev/null 2>&1; then
    run_step cargo-upgrade cargo upgrade --verbose || true
else
    warn "cargo-edit (cargo upgrade) not found. Install with: cargo install cargo-edit"; gap "cargo-upgrade-missing"
fi

# 3. Update Cargo.lock
run_step cargo-update cargo update --verbose || true

if [ ${#FAILS[@]} -eq 0 ]; then
    ok "supply chain update complete"
fi
finish || exit 1
