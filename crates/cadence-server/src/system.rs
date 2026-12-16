//! Processor, memory and disk figures for the dashboard.

use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;
use sysinfo::{Disks, Pid, ProcessesToUpdate, System};

#[derive(Clone, Debug, Serialize)]
pub struct SystemSnapshot {
    pub cpu_percent: f32,
    pub cores: usize,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub memory_percent: f32,
    pub process_memory_bytes: u64,
    pub uptime_seconds: u64,
    pub os: String,
    pub architecture: String,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
}

/// Keeps one `sysinfo::System` so the processor usage is measured between two reads.
pub struct SystemMonitor {
    system: Mutex<System>,
}

impl Default for SystemMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemMonitor {
    pub fn new() -> Self {
        let mut system = System::new();
        // The first read only sets the baseline for the processor usage.
        system.refresh_cpu_usage();
        system.refresh_memory();
        Self {
            system: Mutex::new(system),
        }
    }

    pub fn snapshot(&self, data_dir: &Path) -> SystemSnapshot {
        let mut system = self
            .system
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        system.refresh_cpu_usage();
        system.refresh_memory();
        let pid = Pid::from_u32(std::process::id());
        system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        let process_memory_bytes = system.process(pid).map_or(0, |process| process.memory());
        let memory_total_bytes = system.total_memory();
        let memory_percent = percent(system.used_memory(), memory_total_bytes);

        let disks = Disks::new_with_refreshed_list();
        let disk = disks
            .iter()
            .filter(|disk| data_dir.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().as_os_str().len());
        let (disk_free_bytes, disk_total_bytes) = disk
            .map(|disk| (disk.available_space(), disk.total_space()))
            .unwrap_or((0, 0));

        SystemSnapshot {
            cpu_percent: system.global_cpu_usage(),
            cores: system.cpus().len(),
            memory_used_bytes: system.used_memory(),
            memory_total_bytes,
            memory_percent,
            process_memory_bytes,
            uptime_seconds: system.uptime(),
            os: System::long_os_version().unwrap_or_else(|| System::name().unwrap_or_default()),
            architecture: std::env::consts::ARCH.to_string(),
            disk_free_bytes,
            disk_total_bytes,
        }
    }
}

fn percent(part: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (part as f64 / total as f64 * 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_has_sane_numbers() {
        let snapshot = SystemMonitor::new().snapshot(Path::new("/tmp"));
        assert!(snapshot.cores > 0);
        assert!(snapshot.memory_total_bytes > 0);
        assert!(snapshot.memory_percent <= 100.0);
        assert!(snapshot.uptime_seconds > 0);
        assert!(!snapshot.architecture.is_empty());
    }
}
