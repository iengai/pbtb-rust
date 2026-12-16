//! The process's own memory use, for the heartbeat: the cluster has no
//! container metrics, so the task reports its resident and peak memory.

/// Resident and peak resident memory in MiB, from `/proc/self/status`
/// (`VmRSS`, `VmHWM`); `None` where that file is absent (not Linux).
pub fn resident_mib() -> Option<(f64, f64)> {
    parse(&std::fs::read_to_string("/proc/self/status").ok()?)
}

fn parse(status: &str) -> Option<(f64, f64)> {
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
        assert_eq!(parse(s), Some((20.0, 40.0)));
        assert_eq!(parse("Name:\tx\n"), None);
    }
}
