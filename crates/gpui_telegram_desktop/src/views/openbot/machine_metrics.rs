//! Real cross-platform host machine metrics (CPU %, cores, Memory used/total, Disk used/total/free)
//! and local app storage usage measurement for OpenBot's `UsageMachineMeter` header widget.
//!
//! Replaces hardcoded placeholder values (`CPU 18.5%`, `RAM 6.4/32 GiB`, `1.28 GB / 10 GB`) with
//! real OS readings across Linux, macOS, and Windows.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::views::openbot::secondary_pages::{MachineResourcesMetrics, StorageUsageMetrics};

static PREV_CPU_TOTAL: AtomicU64 = AtomicU64::new(0);
static PREV_CPU_IDLE: AtomicU64 = AtomicU64::new(0);

/// Samples real OS CPU, memory, and disk utilization synchronously (intended for a background thread).
pub fn sample_host_machine_metrics(data_dir: &Path) -> MachineResourcesMetrics {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let cpu_percent = sample_cpu_percent();
    let (memory_used_bytes, memory_total_bytes) = sample_memory_bytes();
    let (disk_used_bytes, disk_free_bytes, disk_total_bytes) = sample_disk_bytes(data_dir);

    MachineResourcesMetrics {
        cpu_percent,
        cpu_cores,
        memory_used_bytes,
        memory_total_bytes,
        disk_used_bytes,
        disk_total_bytes,
        disk_free_bytes_opt: (disk_total_bytes > 0).then_some(disk_free_bytes),
        sampled: cpu_percent.is_some() || memory_total_bytes > 0 || disk_total_bytes > 0,
    }
}

/// Measures actual local disk storage used by the desktop app data directory.
pub fn sample_local_storage_metrics(data_dir: &Path) -> StorageUsageMetrics {
    let used_bytes = measure_dir_bytes(data_dir);
    let agents_bytes = measure_dir_bytes(&data_dir.join("local_fabushi"));
    let media_bytes = measure_dir_bytes(&data_dir.join("media"));
    let database_bytes = measure_dir_bytes(&data_dir.join("openbot"));
    let (_, _, disk_total) = sample_disk_bytes(data_dir);
    StorageUsageMetrics {
        used_bytes,
        quota_bytes: disk_total,
        agents_bytes,
        media_bytes,
        database_bytes,
    }
}

fn measure_dir_bytes(root: &Path) -> u64 {
    if !root.exists() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if visited > 50_000 {
            break;
        }
        visited += 1;
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn sample_cpu_percent() -> Option<f32> {
    let raw = std::fs::read_to_string("/proc/stat").ok()?;
    let line = raw.lines().next()?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(*nums.get(4).unwrap_or(&0));
    let total: u64 = nums.iter().copied().sum();
    let prev_total = PREV_CPU_TOTAL.swap(total, Ordering::Relaxed);
    let prev_idle = PREV_CPU_IDLE.swap(idle, Ordering::Relaxed);
    if prev_total > 0 && total > prev_total {
        let dt = (total - prev_total) as f64;
        let di = idle.saturating_sub(prev_idle) as f64;
        return Some((((dt - di) / dt) * 100.0).clamp(0.0, 100.0) as f32);
    }
    // First-sample fallback: normalize 1-minute loadavg against CPU cores
    let loadavg = std::fs::read_to_string("/proc/loadavg").ok()?;
    let load1: f64 = loadavg.split_whitespace().next()?.parse().ok()?;
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(1.0)
        .max(1.0);
    Some(((load1 / cores) * 100.0).clamp(0.0, 100.0) as f32)
}

#[cfg(target_os = "macos")]
fn sample_cpu_percent() -> Option<f32> {
    let _ = (&PREV_CPU_TOTAL, &PREV_CPU_IDLE);
    // `top -l 1 -n 0 -s 0` prints `CPU usage: 12.34% user, 20.66% sys, 67.00% idle`
    let out = std::process::Command::new("top")
        .args(["-l", "1", "-n", "0", "-s", "0"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        if line.contains("CPU usage:") {
            let mut user = 0.0f32;
            let mut sys = 0.0f32;
            let mut idle: Option<f32> = None;
            for part in line.split(',') {
                let trimmed = part.trim();
                if let Some(pct_str) = trimmed.split('%').next() {
                    let num_str = pct_str.split_whitespace().last().unwrap_or("");
                    if let Ok(val) = num_str.parse::<f32>() {
                        if trimmed.contains("idle") {
                            idle = Some(val);
                        } else if trimmed.contains("user") {
                            user = val;
                        } else if trimmed.contains("sys") {
                            sys = val;
                        }
                    }
                }
            }
            if let Some(idle_v) = idle {
                return Some((100.0 - idle_v).clamp(0.0, 100.0));
            }
            return Some((user + sys).clamp(0.0, 100.0));
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn sample_cpu_percent() -> Option<f32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = (&PREV_CPU_TOTAL, &PREV_CPU_IDLE);
    let out = std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse::<f32>().ok().map(|v| v.clamp(0.0, 100.0))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn sample_cpu_percent() -> Option<f32> {
    let _ = (&PREV_CPU_TOTAL, &PREV_CPU_IDLE);
    None
}

#[cfg(target_os = "linux")]
fn sample_memory_bytes() -> (u64, u64) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    let mut free_kb = 0u64;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let val = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        match key {
            "MemTotal:" => total_kb = val,
            "MemAvailable:" => avail_kb = val,
            "MemFree:" => free_kb = val,
            _ => {}
        }
    }
    let total = total_kb.saturating_mul(1024);
    let avail = (if avail_kb > 0 { avail_kb } else { free_kb }).saturating_mul(1024);
    let used = total.saturating_sub(avail);
    (used, total)
}

#[cfg(target_os = "macos")]
fn sample_memory_bytes() -> (u64, u64) {
    let total = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .unwrap_or(0);
    if total == 0 {
        return (0, 0);
    }
    let out = match std::process::Command::new("vm_stat").output() {
        Ok(o) => o,
        Err(_) => return (0, total),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut page_size = 4096u64;
    let mut pages_anon = 0u64;
    let mut pages_purgeable = 0u64;
    let mut pages_active = 0u64;
    let mut pages_wired = 0u64;
    let mut pages_compressed = 0u64;
    for line in text.lines() {
        if let Some(pos) = line.find("page size of ") {
            let rest = &line[pos + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(ps) = num.parse::<u64>() {
                    page_size = ps;
                }
            }
            continue;
        }
        let parse_val = |l: &str| -> u64 {
            l.split(':')
                .nth(1)
                .map(|v| v.trim().trim_end_matches('.'))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
        };
        if line.starts_with("Anonymous pages:") {
            pages_anon = parse_val(line);
        } else if line.starts_with("Pages purgeable:") {
            pages_purgeable = parse_val(line);
        } else if line.starts_with("Pages active:") {
            pages_active = parse_val(line);
        } else if line.starts_with("Pages wired down:") {
            pages_wired = parse_val(line);
        } else if line.starts_with("Pages occupied by compressor:") {
            pages_compressed = parse_val(line);
        }
    }
    // 1:1 OpenBot `darwinMemory` formula matching macOS Activity Monitor.
    let used_pages = if pages_anon > 0 {
        pages_anon
            .saturating_sub(pages_purgeable)
            .saturating_add(pages_wired)
            .saturating_add(pages_compressed)
    } else {
        pages_active
            .saturating_add(pages_wired)
            .saturating_add(pages_compressed)
    };
    let used = used_pages.saturating_mul(page_size).min(total);
    (used, total)
}

#[cfg(target_os = "windows")]
fn sample_memory_bytes() -> (u64, u64) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = match std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$os = Get-CimInstance Win32_OperatingSystem; \"$($os.TotalVisibleMemorySize) $($os.FreePhysicalMemory)\"",
        ])
        .output()
    {
        Ok(o) => o,
        Err(_) => return (0, 0),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let total_kb = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let free_kb = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let total = total_kb.saturating_mul(1024);
    let used = total.saturating_sub(free_kb.saturating_mul(1024));
    (used, total)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn sample_memory_bytes() -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
fn sample_disk_bytes(path: &Path) -> (u64, u64, u64) {
    let probe_path = if path.exists() {
        path
    } else {
        Path::new("/")
    };
    let out = match std::process::Command::new("df")
        .args(["-kP"])
        .arg(probe_path)
        .output()
    {
        Ok(o) => o,
        Err(_) => return (0, 0, 0),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().nth(1) else {
        return (0, 0, 0);
    };
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 4 {
        return (0, 0, 0);
    }
    let total_kb = cols[1].parse::<u64>().unwrap_or(0);
    let used_kb = cols[2].parse::<u64>().unwrap_or(0);
    let avail_kb = cols[3].parse::<u64>().unwrap_or(total_kb.saturating_sub(used_kb));
    let total = total_kb.saturating_mul(1024);
    let free = avail_kb.saturating_mul(1024);
    // On macOS APFS, `total - avail` reflects real occupied space matching Finder & OpenBot `statfs`.
    let used = if cfg!(target_os = "macos") && total >= free {
        total.saturating_sub(free)
    } else {
        used_kb.saturating_mul(1024)
    };
    (used, free, total)
}

#[cfg(target_os = "windows")]
fn sample_disk_bytes(_path: &Path) -> (u64, u64, u64) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = match std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$d = Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='C:'\"; \"$($d.Size) $($d.FreeSpace)\"",
        ])
        .output()
    {
        Ok(o) => o,
        Err(_) => return (0, 0, 0),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let total = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let free = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    (total.saturating_sub(free), free, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_real_host_memory_and_disk_metrics() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let metrics = sample_host_machine_metrics(tmp.path());
        assert!(metrics.sampled);
        assert!(metrics.cpu_cores >= 1);
        assert!(metrics.memory_total_bytes > 0);
        assert!(metrics.disk_total_bytes > 0);
        assert!(metrics.memory_used_bytes <= metrics.memory_total_bytes);
        assert!(metrics.disk_used_bytes <= metrics.disk_total_bytes);
    }
}
