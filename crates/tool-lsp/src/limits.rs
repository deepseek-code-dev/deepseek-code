use std::time::Duration;

pub(super) struct Limits {
    pub max: usize,
    pub idle: Duration,
    pub slots: tokio::sync::Semaphore,
    pub(super) minimum_free: u64,
}

fn setting(name: &str, default: u64, min: u64, max: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|v| (min..=max).contains(v))
        .unwrap_or(default)
}

impl Default for Limits {
    fn default() -> Self {
        let max = setting("DEEPSEEK_CODE_LSP_MAX_SERVERS", 8, 1, 32) as usize;
        let seconds = setting("DEEPSEEK_CODE_LSP_IDLE_TIMEOUT_SECS", 60, 1, 3600);
        let minimum_free = setting("DEEPSEEK_CODE_LSP_MIN_FREE_MB", 512, 0, 1_048_576) * 1_048_576;
        Self {
            max,
            idle: Duration::from_secs(seconds),
            slots: tokio::sync::Semaphore::new(max),
            minimum_free,
        }
    }
}

impl Limits {
    pub fn low_memory(&self) -> bool {
        if self.minimum_free == 0 || !cfg!(target_os = "linux") {
            return false;
        }
        let free = proc_bytes("/proc/meminfo", "MemAvailable:");
        let cgroup = |key: &str| {
            std::fs::read_to_string(format!("/sys/fs/cgroup/memory.{key}"))
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()
        };
        let headroom = cgroup("max")
            .zip(cgroup("current"))
            .map(|(max, current)| max.saturating_sub(current));
        free.into_iter()
            .chain(headroom)
            .any(|bytes| bytes < self.minimum_free)
    }
}

fn proc_bytes(path: &str, field: &str) -> Option<u64> {
    let contents = std::fs::read_to_string(path).ok()?;
    let value = contents.lines().find_map(|s| s.strip_prefix(field))?;
    value
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

pub(super) fn memory_bytes(pid: u32) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    proc_bytes(&format!("/proc/{pid}/status"), "VmRSS:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn reports_rss_and_detects_pressure() {
        assert!(memory_bytes(std::process::id()).unwrap() > 0);
        let mut limits = Limits {
            minimum_free: u64::MAX,
            ..Default::default()
        };
        assert!(limits.low_memory());
        limits.minimum_free = 0;
        assert!(!limits.low_memory());
    }
}
