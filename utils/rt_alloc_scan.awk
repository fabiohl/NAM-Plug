# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
#
# rt_alloc_scan.awk — fail-closed static scanner for RT-path allocations.
#
# Usage: awk -f utils/rt_alloc_scan.awk <file.rs>...
#
# Flags any RT-hostile allocation pattern found on the real-time processing
# path of NAM-Plug's `src/clap/processor/`, excluding the documented off-RT
# sites:
#   - test-only modules (`#[cfg(test)]` blocks); sibling `*_test.rs` files are
#     excluded by the caller (repo convention: test modules included via
#     `#[cfg(test)] #[path = "..."] mod`).
#   - the off-RT lifecycle/helper functions across `processor/{activate,deactivated,mod}.rs`
#     (`buffer_prealloc_error`, `panic_to_error`, `activate`, `deactivate`,
#     `build_cab_sim_from_raw_samples`). `activate` is the documented ONLY
#     allocation site (main thread, CLAP lifecycle); the panic helper only
#     runs during exceptional unwinding (its `Box::leak` is the sole
#     sanctioned leak).
#   - `DryDelayLine::new` in `src/clap/processor/dsp/dry_delay.rs`: the
#     `#[cold]` constructor that pre-allocates the two engine `DelayLine<f32>`
#     rings. It is called only from `activate()`, i.e. the plugin-side
#     continuation of the documented off-RT allocation site.
#   - `build_sri_banks` in `src/clap/processor/activate/sri.rs`: the off-RT
#     builder of the polyphase oversampling banks. It boxes the freshly built
#     `SriModelBank` phases and is called only from `activate()` (main thread)
#     and from the loader worker — never from the audio callback. The audio
#     thread only ever *receives* an already-boxed bank through the SPSC
#     envelope.
#   - `Arc::clone` is a refcount bump, never an allocation — not flagged.
#   - `extensions/cabinet.rs` is scanned in full; its off-RT builders/UI helpers
#     (`impl CabUiMeta`, `disambiguated_cab_label`, `prewarm_model_to_completion`,
#     `build_cab_nam_from_bytes`, `build_cab_nam_slot_for_host`,
#     `build_cab_nam_from_cold`, `build_cab_nam_from_shared`,
#     `reset_and_prewarm_off_rt`) are skipped by name. Every remaining item in
#     the file is reachable from the RT path or is allocation-free.
#   - `plugin/command_scheduler.rs` is scanned only from
#     `impl<'a> CommandConsumer<'a> {` onward (the RT-reachable consumer and
#     `SwapRing` surface); everything above it is the main-thread push path.
#
# Exit status: 0 when the scanned code is clean, 1 when any pattern matches
# (fail-closed). This is a structural guard that complements the dynamic
# heap-audit CI lane (`--features heap-audit`); it is intentionally
# conservative: any new heap-allocation API on the audio thread must be
# added to the pattern list below.
#
# Scope note: this is the SOURCE-level half of the zero-alloc contract.
# The BINARY-level half (alloc/div/TLS gates on the compiled artifact) is the
# unified disassembly filter `utils/dsp-hotpath-filter.py` driven by
# `utils/codegen-profile.json` and invoked from `verify_rt_codegen.sh`; the two
# are complementary (pre-build source vs post-build machine code), not
# duplicates.

BEGIN {
    # RT-hostile allocation patterns (POSIX ERE). Keep sorted by severity;
    # only the first match per line is reported.
    patterns[1]  = "Box::new"
    patterns[2]  = "Box::leak"
    patterns[3]  = "Box::into_raw"
    patterns[4]  = "into_boxed_(str|slice)"
    patterns[5]  = "Vec::new"
    patterns[6]  = "Vec::with_capacity"
    patterns[7]  = "vec!"
    patterns[8]  = "with_capacity"
    patterns[9]  = "AlignedVec::new"
    patterns[10] = "format!"
    patterns[11] = "String::new"
    patterns[12] = "to_string\\("
    patterns[13] = "to_owned\\("
    patterns[14] = "Arc::new"
    patterns[15] = "Rc::new"
    patterns[16] = "HashMap"
    patterns[17] = "BTreeMap"
    patterns[18] = "HashSet"
    patterns[19] = "BTreeSet"
    patterns[20] = "VecDeque"
    patterns[21] = "collect\\(\\)"
    patterns[22] = "Box<dyn"
    patterns[23] = "\\*payload"
    patterns[24] = "std::mem::take"
    patterns[25] = "RecoveredCommands::"
    patterns[26] = "drop_in_place"
    # Engine APIs that build or free `Vec`s on the caller's thread. The RT
    # path must use their scalar/in-place `_rt` counterparts; the legacy names
    # are kept public for off-RT and future migrations, so flagging the call
    # sites here is what keeps the hot path honest (textual analysis cannot
    # follow the transitive allocation, which is why the dynamic heap-audit
    # remains the authoritative gate).
    patterns[27] = "take_slimmable_rebuild"
    patterns[28] = "peek_slimmable_rebuild"
    patterns[29] = "confirm_slimmable_rebuild"
    patterns[30] = "wavenet_slimmable_targets"
    patterns[31] = "set_wavenet_full_ch\\("
    patterns[32] = "set_wavenet_slimmable_info"
    patterns[33] = "inject_rt_status\\("
    N = 33
    matches = ""
    saw_cmd_sched = 0
    cmd_sched_anchor_found = 0
    for (i = 1; i < ARGC; i++) {
        if (ARGV[i] ~ /plugin\/command_scheduler\.rs$/) {
            saw_cmd_sched = 1
        }
    }
}

# Returns `line` with string literals, line comments and block comments
# replaced by blanks so brace counting is not corrupted by `{`/`}` inside
# format strings, doc comments, etc.
function stripped(line,    out, i, n, c, in_str, in_line_cm) {
    out = ""
    n = length(line)
    in_str = 0
    in_line_cm = 0
    for (i = 1; i <= n; i++) {
        c = substr(line, i, 1)
        if (in_block_cm) {
            if (c == "*" && substr(line, i + 1, 1) == "/") {
                in_block_cm = 0
                i++
            }
            out = out " "
            continue
        }
        if (in_line_cm) {
            out = out " "
            continue
        }
        if (in_str) {
            if (c == "\\") {
                i++
                out = out "  "
                continue
            }
            if (c == "\"") in_str = 0
            out = out " "
            continue
        }
        if (c == "\"") {
            in_str = 1
            out = out " "
            continue
        }
        if (c == "/" && substr(line, i + 1, 1) == "/") {
            in_line_cm = 1
            out = out " "
            continue
        }
        if (c == "/" && substr(line, i + 1, 1) == "*") {
            in_block_cm = 1
            i++
            out = out "  "
            continue
        }
        out = out c
    }
    return out
}

# Counts `{`/`}` of a stripped line into the global `region_depth`, marking
# `seen_open` once the region's opening brace has been observed.
function depth_count(s,    i, n, c) {
    n = length(s)
    for (i = 1; i <= n; i++) {
        c = substr(s, i, 1)
        if (c == "{") {
            region_depth++
            seen_open = 1
        } else if (c == "}" && seen_open) {
            region_depth--
        }
    }
}

function begin_region() {
    skipping = 1
    region_depth = 0
    seen_open = 0
}

# Closes a skip region once its opening brace has been seen and the depth
# returns to zero.
function maybe_close_region() {
    if (seen_open && region_depth <= 0) skipping = 0
}

function scan(line,    i) {
    for (i = 1; i <= N; i++) {
        if (line ~ patterns[i]) {
            matches = matches sprintf("%s:%d: %s\n            %s\n", FILENAME, FNR, patterns[i], line)
            return 1
        }
    }
    return 0
}

FNR == 1 {
    skipping = 0
    pending_test = 0
    region_depth = 0
    seen_open = 0
    in_block_cm = 0
    cmd_rt_started = 0
}

{
    s = stripped($0)

    # --- #[cfg(test)] module blocks: skip until the closing brace ---
    if (skipping == 0 && pending_test == 1) {
        if ($0 ~ /^[ \t]*mod[ \t]+[A-Za-z_][A-Za-z0-9_]*[ \t]*(\{|[ \t]*$)/) {
            begin_region()
            depth_count(s)
            maybe_close_region()
            next
        }
        pending_test = 0
    }
    if (skipping == 0 && $0 ~ /^[ \t]*#\[cfg\(test\)\]/) {
        pending_test = 1
        next
    }

    # --- Whitelisted off-RT functions in processor/mod.rs ---
    if (skipping == 0 &&
        $0 ~ /^[ \t]*(pub(\(crate\)|\(super\))? )?fn (buffer_prealloc_error|panic_to_error|activate|deactivate|build_cab_sim_from_raw_samples)[ \t]*\(/) {
        begin_region()
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- Whitelisted off-RT constructor in `dsp/dry_delay.rs` ---
    # `DryDelayLine::new` composes the two engine delay-line rings; it is
    # `#[cold]` and called only from `activate()`, so its
    # `DelayLine::with_capacity` calls are off-RT by contract.
    if (skipping == 0 && FILENAME ~ /dsp\/dry_delay\.rs$/ &&
        $0 ~ /^[ \t]*(pub(\(crate\)|\(super\))? )?fn new[ \t]*\(/) {
        begin_region()
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- Whitelisted off-RT builder in `activate/sri.rs` ---
    # `build_sri_banks` constructs the polyphase banks off-RT and boxes them
    # for the SPSC envelope; the audio thread only receives the boxed result.
    if (skipping == 0 && FILENAME ~ /activate\/sri\.rs$/ &&
        $0 ~ /^[ \t]*(pub(\(crate\)|\(super\))? )?fn build_sri_banks[ \t]*\(/) {
        begin_region()
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- Whitelisted off-RT rollback in `processor/rollback.rs` ---
    # `ActivateRollbackGuard::drop` runs only when `activate()` fails on the
    # main thread; recovering queued commands there is off-RT by contract.
    if (skipping == 0 && FILENAME ~ /processor\/rollback\.rs$/ &&
        $0 ~ /^[ \t]*fn drop[ \t]*\(/) {
        begin_region()
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- Off-RT regions inside RT-reachable `extensions/cabinet.rs` ---
    # The RT surface (slot accessors, `process_block`, `drain_tail`,
    # `retire_to_gc`) performs no allocation; every skip below is an
    # off-RT builder / UI / prewarm helper.
    if (skipping == 0 && FILENAME ~ /extensions\/cabinet\.rs$/ &&
        ($0 ~ /^[ \t]*impl[ \t]+CabUiMeta[ \t]*\{/ ||
         $0 ~ /^[ \t]*(pub(\(crate\)|\(super\))?[ \t]+)?fn[ \t]+(disambiguated_cab_label|prewarm_model_to_completion|build_cab_nam_from_bytes|build_cab_nam_slot_for_host|build_cab_nam_from_cold|build_cab_nam_from_shared|reset_and_prewarm_off_rt)[ \t]*\(/)) {
        begin_region()
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- `plugin/command_scheduler.rs`: only the consumer half is RT-reachable ---
    # Everything above `impl<'a> CommandConsumer<'a> {` is the main-thread
    # push path (coalescing, boxed payloads) and is skipped wholesale.
    if (skipping == 0 && FILENAME ~ /plugin\/command_scheduler\.rs$/ && !cmd_rt_started) {
        if ($0 ~ /^impl<'a> CommandConsumer<'a> \{/) {
            cmd_rt_started = 1
            cmd_sched_anchor_found = 1
        } else {
            next
        }
    }

    # --- Inside a skip region: only track braces ---
    if (skipping == 1) {
        depth_count(s)
        maybe_close_region()
        next
    }

    # --- Scan-eligible line ---
    scan($0)
}

END {
    if (saw_cmd_sched && !cmd_sched_anchor_found) {
        print "rt_alloc_scan.awk: ERROR: anchor `impl<'a> CommandConsumer<'a> {` not found in command_scheduler.rs (fail-closed)" > "/dev/stderr"
        exit 1
    }
    if (matches != "") {
        printf "%s", matches
        exit 1
    }
}
