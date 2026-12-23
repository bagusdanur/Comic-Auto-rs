use std::path::Path;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct SystemSnapshot {
    pub cpu_cores: usize,
    pub load_avg: [f64; 3],
    pub total_ram_bytes: u64,
    pub available_ram_bytes: u64,
    pub process_rss_mb: f64,
}

impl SystemSnapshot {
    pub fn capture() -> Self {
        let mut sys = System::new();
        sys.refresh_memory();
        let pid = Pid::from_u32(std::process::id());
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        let rss_mb = sys
            .process(pid)
            .map(|p| p.memory() as f64 / MIB as f64)
            .unwrap_or(0.0);
        let load = System::load_average();
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            cpu_cores: cores,
            load_avg: [load.one, load.five, load.fifteen],
            total_ram_bytes: sys.total_memory(),
            available_ram_bytes: sys.available_memory(),
            process_rss_mb: rss_mb,
        }
    }

    pub fn available_ram_mb(&self) -> u64 {
        self.available_ram_bytes / MIB
    }
}

#[derive(Debug, Clone)]
pub struct DiskBudgetCheck {
    pub ok: bool,
    pub available_bytes: u64,
    pub needed_bytes: u64,
}

/// Free disk space for the nearest existing ancestor of `path`.
pub fn free_disk_bytes(path: &Path) -> u64 {
    let mut current = path.to_path_buf();
    while !current.exists() {
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    fs2::available_space(&current).unwrap_or(0)
}

/// Conservative disk budget check without decoding image pixels (header dimensions only).
pub fn check_job_disk_budget(
    input_files: &[&Path],
    output_path: &Path,
    min_free_disk_mb: u64,
) -> DiskBudgetCheck {
    let reserve = min_free_disk_mb.max(512) * MIB;
    let mut estimate: u64 = 0;
    for file in input_files {
        match image::image_dimensions(file) {
            Ok((w, h)) => {
                // Rust pipeline processes in-memory and writes only final PNG + archive,
                // so 6 bytes/px is already a generous safety cushion.
                estimate = estimate.saturating_add((w as u64) * ((h as u64) + 256) * 6);
            }
            Err(_) => {
                estimate = estimate.saturating_add(32 * MIB);
            }
        }
    }
    let needed = reserve.saturating_add(estimate);
    let available = free_disk_bytes(output_path);
    DiskBudgetCheck {
        ok: available >= needed,
        available_bytes: available,
        needed_bytes: needed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_captures_nonzero_memory() {
        let snap = SystemSnapshot::capture();
        assert!(snap.total_ram_bytes > 0);
        assert!(snap.cpu_cores >= 1);
    }

    #[test]
    fn disk_budget_works_on_root() {
        let check = check_job_disk_budget(&[], Path::new("/tmp"), 512);
        assert!(check.available_bytes > 0);
    }
}
