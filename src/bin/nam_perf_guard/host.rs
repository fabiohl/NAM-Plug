// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::Path;

use super::types::HostEnvironment;

pub(crate) fn sha256_of(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(crate) fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Expands the kernel CPU-list syntax (`0-3,8-9`) into individual CPU ids.
pub(crate) fn parse_cpu_list(raw: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for part in raw.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((start, end)) => {
                if let (Ok(start), Ok(end)) =
                    (start.trim().parse::<usize>(), end.trim().parse::<usize>())
                    && start <= end
                {
                    cpus.extend(start..=end);
                }
            }
            None => {
                if let Ok(cpu) = part.parse::<usize>() {
                    cpus.push(cpu);
                }
            }
        }
    }
    cpus.sort_unstable();
    cpus.dedup();
    cpus
}

pub(crate) fn read_proc_status_field(field: &str) -> Option<String> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == field).then(|| value.trim().to_string())
    })
}

pub(crate) fn read_sched_policy() -> String {
    let Some(sched) = fs::read_to_string("/proc/self/sched").ok() else {
        return "unknown".to_string();
    };
    for line in sched.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() != "policy" {
            continue;
        }
        let Ok(policy) = value.trim().parse::<u32>() else {
            return "unknown".to_string();
        };
        return match policy {
            0 => "SCHED_OTHER",
            1 => "SCHED_FIFO",
            2 => "SCHED_RR",
            3 => "SCHED_BATCH",
            5 => "SCHED_IDLE",
            6 => "SCHED_DEADLINE",
            other => return format!("SCHED_UNKNOWN({other})"),
        }
        .to_string();
    }
    "unknown".to_string()
}

/// Resolves the core the measurement runs on, in the canonical order of the
/// constitution §4.2: explicit `NAM_BENCH_CORE` → first isolated CPU allowed by
/// the affinity mask → first permitted CPU → `None` (GAP).
pub(crate) fn resolve_bench_core(
    allowed: &[usize],
    isolated: &[usize],
    override_core: Option<usize>,
) -> Option<usize> {
    override_core
        .or_else(|| isolated.iter().copied().find(|core| allowed.contains(core)))
        .or_else(|| allowed.first().copied())
}

/// Narrows the current process to `core` and verifies where it actually ran.
/// The affinity is exercised in-process (no shell `taskset`) so the report can
/// distinguish the requested, applied and observed core.
pub(crate) fn apply_bench_affinity(core: usize) -> Result<usize, String> {
    if core >= libc::CPU_SETSIZE as usize {
        return Err(format!("cpu_out_of_range:{core}"));
    }
    // SAFETY: `cpu_set_t` is a plain bitset; zeroing it and setting one valid
    // CPU index is the documented libc API. `sched_setaffinity` is called for
    // pid 0 (current thread) with the exact size of the set.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: `set` is an initialized bitset, `core` is bounds-checked above,
    // and both calls target pid 0 (current thread) with the set's exact size.
    unsafe {
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(core, &mut set);
        let rc = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        if rc != 0 {
            return Err(format!(
                "sched_setaffinity:{core}:{}",
                std::io::Error::last_os_error()
            ));
        }
        let observed = libc::sched_getcpu();
        if observed < 0 {
            return Err(format!("sched_getcpu:{}", std::io::Error::last_os_error()));
        }
        Ok(observed as usize)
    }
}

/// Applies host-side real-time hardening (memory locking, 64 KiB stack
/// prefaulting, and best-effort `SCHED_FIFO` priority 80 promotion) before
/// running the certification harness, emulating a calibrated DAW audio thread.
pub(crate) fn apply_bench_rt_hardening() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `mlockall` locks current and future pages of this standalone
        // certification binary into RAM so page faults cannot skew p99 latency.
        // Failure is non-fatal (best-effort under unprivileged RLIMIT_MEMLOCK).
        unsafe {
            let _ = libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE);
        }
        let mut stack_probe = [0u8; 64 * 1024];
        for page in stack_probe.chunks_mut(4096) {
            // SAFETY: `page[0]` is a valid in-bounds byte of the local stack array.
            unsafe {
                std::ptr::write_volatile(&mut page[0], 1);
            }
        }
        std::hint::black_box(&stack_probe);

        // SAFETY: `sched_getscheduler(0)` queries the calling thread's policy;
        // `sched_setscheduler(0, SCHED_FIFO, &param)` promotes the calling thread
        // when `RLIMIT_RTPRIO` / `CAP_SYS_NICE` permits it.
        unsafe {
            let current = libc::sched_getscheduler(0);
            if current != libc::SCHED_FIFO && current != libc::SCHED_RR {
                let param = libc::sched_param { sched_priority: 80 };
                let _ = libc::sched_setscheduler(0, libc::SCHED_FIFO, &param);
            }
        }
    }
}

pub(crate) fn irqs_sharing_core(core: usize) -> Option<Vec<String>> {
    let entries = fs::read_dir("/proc/irq").ok()?;
    let mut sharing = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let dir = entry.path();
        let affinity = read_trim(&dir.join("effective_affinity_list").to_string_lossy())
            .filter(|s| !s.is_empty())
            .or_else(|| read_trim(&dir.join("smp_affinity_list").to_string_lossy()));
        let Some(affinity) = affinity else {
            continue;
        };
        if parse_cpu_list(&affinity).contains(&core) {
            sharing.push(name.to_string());
        }
    }
    sharing.sort_by_key(|irq| irq.parse::<usize>().unwrap_or(usize::MAX));
    Some(sharing)
}

pub(crate) fn probe_host() -> HostEnvironment {
    let cpus_allowed_list =
        read_proc_status_field("Cpus_allowed_list").unwrap_or_else(|| "unknown".to_string());
    let allowed = parse_cpu_list(&cpus_allowed_list);
    let cpu_isolated = read_trim("/sys/devices/system/cpu/isolated").unwrap_or_default();
    let isolated = parse_cpu_list(&cpu_isolated);
    let override_core = env::var("NAM_BENCH_CORE")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok());
    let bench_core = resolve_bench_core(&allowed, &isolated, override_core);

    let governor = bench_core
        .and_then(|core| {
            read_trim(&format!(
                "/sys/devices/system/cpu/cpu{core}/cpufreq/scaling_governor"
            ))
        })
        .or_else(|| read_trim("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"));
    let boost = read_trim("/sys/devices/system/cpu/cpufreq/boost").or_else(|| {
        read_trim("/sys/devices/system/cpu/intel_pstate/no_turbo")
            .map(|no_turbo| if no_turbo == "1" { "0" } else { "1" }.to_string())
    });

    let (irq_isolation, irqs_sharing_bench_core) = match bench_core {
        Some(core) => match irqs_sharing_core(core) {
            Some(sharing) if sharing.is_empty() => ("isolated".to_string(), sharing),
            Some(sharing) => ("shared".to_string(), sharing),
            None => ("unknown".to_string(), Vec::new()),
        },
        None => ("unknown".to_string(), Vec::new()),
    };

    HostEnvironment {
        bench_core,
        cpus_allowed_list,
        sched_policy: read_sched_policy(),
        governor,
        boost,
        cpu_online: read_trim("/sys/devices/system/cpu/online").unwrap_or_default(),
        cpu_isolated,
        irq_isolation,
        irqs_sharing_bench_core,
        ..HostEnvironment::default()
    }
}

/// Lists every way the host is less isolated than the certification policy in
/// `docs/testing.md` §5.4 assumes. An empty list means the measurement ran on a
/// dedicated core with real-time scheduling and no IRQ contention.
pub(crate) fn host_degradation_reasons(host: &HostEnvironment) -> Vec<String> {
    let mut reasons = Vec::new();

    match host.bench_core {
        Some(core) => {
            let isolated = parse_cpu_list(&host.cpu_isolated);
            if !isolated.contains(&core) {
                reasons.push(format!("bench_core_not_isolated:{core}"));
            }
            if host.irq_isolation == "shared" {
                reasons.push(format!(
                    "irq_isolation_shared:{}:{}",
                    core,
                    host.irqs_sharing_bench_core.len()
                ));
            } else if host.irq_isolation != "isolated" {
                reasons.push(format!("irq_isolation_unknown:{core}"));
            }
        }
        None => reasons.push("bench_core_unresolved".to_string()),
    }

    if let Some(error) = &host.affinity_error {
        reasons.push(format!("affinity_apply_failed:{error}"));
    }
    if let (Some(requested), Some(observed)) = (host.bench_core, host.affinity_observed_core)
        && requested != observed
    {
        reasons.push(format!("affinity_observed_mismatch:{requested}:{observed}"));
    }

    if host.sched_policy != "SCHED_FIFO" && host.sched_policy != "SCHED_RR" {
        reasons.push(format!("sched_policy_not_realtime:{}", host.sched_policy));
    }
    match host.governor.as_deref() {
        Some("performance") => {}
        Some(other) => reasons.push(format!("governor_not_performance:{other}")),
        None => reasons.push("governor_unknown".to_string()),
    }
    let allowed = parse_cpu_list(&host.cpus_allowed_list);
    if !host.affinity_applied && allowed.len() > 1 {
        reasons.push(format!(
            "affinity_not_single_core:{}",
            host.cpus_allowed_list
        ));
    }

    reasons
}
