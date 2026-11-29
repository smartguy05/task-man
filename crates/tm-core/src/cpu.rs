//! CPU time sampling from `/proc/stat`.

/// Cumulative jiffies for one CPU (or the aggregate line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuTimes {
    pub fn idle_total(&self) -> u64 {
        self.idle + self.iowait
    }
    pub fn total(&self) -> u64 {
        self.user + self.nice + self.system + self.idle + self.iowait + self.irq + self.softirq + self.steal
    }

    /// Utilisation (0.0..=100.0) between an earlier sample `prev` and `self`.
    pub fn utilisation_since(&self, prev: &CpuTimes) -> f64 {
        let total = self.total().saturating_sub(prev.total());
        if total == 0 {
            return 0.0;
        }
        let idle = self.idle_total().saturating_sub(prev.idle_total());
        (total.saturating_sub(idle)) as f64 * 100.0 / total as f64
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuSnapshot {
    pub total: CpuTimes,
    pub cores: Vec<CpuTimes>,
}

fn parse_line(rest: &str) -> Option<CpuTimes> {
    let mut it = rest.split_whitespace().map(|v| v.parse::<u64>().ok());
    let mut next = || it.next().flatten();
    Some(CpuTimes {
        user: next()?,
        nice: next()?,
        system: next()?,
        idle: next()?,
        // Older kernels omit trailing fields; default them to 0.
        iowait: next().unwrap_or(0),
        irq: next().unwrap_or(0),
        softirq: next().unwrap_or(0),
        steal: next().unwrap_or(0),
    })
}

/// Parse the contents of `/proc/stat`.
pub fn parse_proc_stat(text: &str) -> CpuSnapshot {
    let mut snap = CpuSnapshot::default();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("cpu") else { continue };
        if let Some(agg) = rest.strip_prefix(' ') {
            if let Some(t) = parse_line(agg) {
                snap.total = t;
            }
        } else if let Some((idx, vals)) = rest.split_once(' ') {
            if idx.chars().all(|c| c.is_ascii_digit()) {
                if let Some(t) = parse_line(vals) {
                    snap.cores.push(t);
                }
            }
        }
    }
    snap
}

pub fn read_snapshot() -> std::io::Result<CpuSnapshot> {
    Ok(parse_proc_stat(&std::fs::read_to_string("/proc/stat")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "cpu  100 10 50 800 20 5 5 10 0 0\n\
cpu0 40 5 20 400 10 2 3 5 0 0\n\
cpu1 60 5 30 400 10 3 2 5 0 0\n\
intr 12345\nctxt 999\n";

    #[test]
    fn parses_aggregate_and_cores() {
        let s = parse_proc_stat(FIXTURE);
        assert_eq!(s.total.user, 100);
        assert_eq!(s.total.steal, 10);
        assert_eq!(s.cores.len(), 2);
        assert_eq!(s.cores[1].user, 60);
    }

    #[test]
    fn utilisation_between_samples() {
        let a = parse_proc_stat(FIXTURE).total;
        let b = CpuTimes { user: a.user + 50, idle: a.idle + 50, ..a };
        assert!((b.utilisation_since(&a) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn zero_delta_is_zero_percent() {
        let a = parse_proc_stat(FIXTURE).total;
        assert_eq!(a.utilisation_since(&a), 0.0);
    }

    #[test]
    fn live_proc_stat_parses() {
        let s = read_snapshot().unwrap();
        assert!(!s.cores.is_empty());
    }
}
