use serde::Serialize;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct SystemProfile {
    pub chip: String,
    pub arch: String,
    pub ram_gb: u64,
    pub cpu_cores: u32,
    pub free_disk_gb: u64,
    pub apple_silicon: bool,
    pub recommended_tier: &'static str, // "compact" | "balanced" | "studio"
}

impl SystemProfile {
    pub fn detect() -> Self {
        let arch = std::env::consts::ARCH.to_string();
        let apple_silicon = arch == "aarch64";

        let chip = sysctl_str("machdep.cpu.brand_string").unwrap_or_else(|| arch.clone());
        let mem_bytes: u64 = sysctl_str("hw.memsize")
            .and_then(|s| s.parse().ok())
            .unwrap_or(8 * 1024 * 1024 * 1024);
        let ram_gb = (mem_bytes + (512 * 1024 * 1024)) / (1024 * 1024 * 1024);

        let cpu_cores: u32 = sysctl_str("hw.ncpu")
            .and_then(|s| s.parse().ok())
            .unwrap_or(4);

        let free_disk_gb = detect_free_disk_gb().unwrap_or(20);

        let recommended_tier = if !apple_silicon || ram_gb < 12 || free_disk_gb < 8 {
            "compact"
        } else if ram_gb < 20 || free_disk_gb < 15 {
            "balanced"
        } else {
            "studio"
        };

        Self {
            chip,
            arch,
            ram_gb,
            cpu_cores,
            free_disk_gb,
            apple_silicon,
            recommended_tier,
        }
    }

    pub fn supports(&self, min_ram_gb: u64, min_disk_gb: u64, requires_apple_silicon: bool) -> (bool, Option<String>) {
        if requires_apple_silicon && !self.apple_silicon {
            return (false, Some("Requires Apple Silicon (M-series)".to_string()));
        }
        if self.ram_gb < min_ram_gb {
            return (
                false,
                Some(format!(
                    "Requires {min_ram_gb} GB+ RAM (this Mac has {} GB) — disabled to prevent slowdown",
                    self.ram_gb
                )),
            );
        }
        if self.free_disk_gb < min_disk_gb {
            return (
                false,
                Some(format!("Requires {min_disk_gb} GB+ free disk space")),
            );
        }
        (true, None)
    }
}

fn sysctl_str(key: &str) -> Option<String> {
    let out = Command::new("sysctl").args(["-n", key]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn detect_free_disk_gb() -> Option<u64> {
    let out = Command::new("df").args(["-g", "/"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    cols.get(3)?.parse::<u64>().ok()
}
