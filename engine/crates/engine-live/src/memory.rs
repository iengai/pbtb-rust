//! The runner's own memory use, for its heartbeat. The cluster has no
//! container metrics, so the task reports its memory itself:
//!
//! - `mem_mb`: the container's cgroup usage minus inactive file cache, the
//!   figure `pbtb_ops.py bot-status --memory` reads off the heartbeat line
//!   for every runner (pb-runner's `mem.rs` computes it the same way);
//! - the process's resident and peak resident memory.

use std::path::Path;

/// Bytes in use minus inactive file cache, from the container's cgroup (v2
/// first, then v1), in MiB; -1 outside a cgroup that exposes memory stats,
/// which the heartbeat reader takes as "unknown".
pub fn container_mb() -> i64 {
    read_cgroup(
        Path::new("/sys/fs/cgroup"),
        "memory.current",
        "inactive_file",
    )
    .or_else(|| {
        read_cgroup(
            Path::new("/sys/fs/cgroup/memory"),
            "memory.usage_in_bytes",
            "total_inactive_file",
        )
    })
    .map_or(-1, |mb| mb as i64)
}

fn read_cgroup(dir: &Path, usage_file: &str, inactive_key: &str) -> Option<u64> {
    let usage = std::fs::read_to_string(dir.join(usage_file)).ok()?;
    let stat = std::fs::read_to_string(dir.join("memory.stat")).ok()?;
    used_mb(&usage, &stat, inactive_key)
}

/// `usage` is a single byte count; `stat` is `key value` lines.
fn used_mb(usage: &str, stat: &str, inactive_key: &str) -> Option<u64> {
    let usage: u64 = usage.trim().parse().ok()?;
    let inactive = stat
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(k, _)| *k == inactive_key)
        .and_then(|(_, v)| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Some(usage.saturating_sub(inactive) / (1024 * 1024))
}

/// Resident and peak resident memory in MiB, from `/proc/self/status`
/// (`VmRSS`, `VmHWM`); `None` when the file or either key is missing.
pub fn resident_mib() -> Option<(f64, f64)> {
    parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
}

fn parse_status(status: &str) -> Option<(f64, f64)> {
    let kib = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<f64>()
            .ok()
    };
    Some((kib("VmRSS:")? / 1024.0, kib("VmHWM:")? / 1024.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_resident_and_peak_from_proc_status() {
        let s = "Name:\tpbtb-engine\nVmHWM:\t   40960 kB\nVmRSS:\t   20480 kB\n";
        assert_eq!(parse_status(s), Some((20.0, 40.0)));
        assert_eq!(parse_status("Name:\tx\n"), None);
    }

    #[test]
    fn cgroup_usage_excludes_inactive_file_cache() {
        let stat = "anon 100\ninactive_file 52428800\n";
        assert_eq!(used_mb("314572800\n", stat, "inactive_file"), Some(250));
        assert_eq!(used_mb("max", "", "inactive_file"), None);
    }
}
