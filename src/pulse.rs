use crate::config::home_dir;
use anyhow::Result;
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::process::Command;
use std::sync::Arc;
use tokio::sync::mpsc::Sender;
use tokio::time::{interval, Duration};

/// Autonomic background job (distilled from memoryblock's PulseEngine).
/// Runs on interval or 5-field cron WITHOUT invoking the LLM unless `alert_agent` is true.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulseJob {
    pub id: String,
    pub schedule: PulseSchedule,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub alert_agent: bool,
    pub last_run: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PulseSchedule {
    Interval { seconds: u64 },
    Cron { expr: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PulseState {
    pub jobs: Vec<PulseJob>,
}

pub fn load_state() -> Result<PulseState> {
    let path = home_dir()?.join("schedules.json");
    if !path.exists() {
        return Ok(PulseState::default());
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

pub fn save_state(state: &PulseState) -> Result<()> {
    let path = home_dir()?.join("schedules.json");
    fs::write(path, serde_json::to_string_pretty(state)?)?;
    Ok(())
}

pub fn add_job(job: PulseJob) -> Result<()> {
    let mut state = load_state()?;
    state.jobs.retain(|j| j.id != job.id);
    state.jobs.push(job);
    save_state(&state)
}

pub fn remove_job(id: &str) -> Result<bool> {
    let mut state = load_state()?;
    let before = state.jobs.len();
    state.jobs.retain(|j| j.id != id);
    let removed = state.jobs.len() < before;
    if removed {
        save_state(&state)?;
    }
    Ok(removed)
}

pub async fn run_loop(tick_secs: u64, alert_tx: Arc<Sender<String>>) {
    let mut ticker = interval(Duration::from_secs(tick_secs.max(10)));
    let mut last_cron_minute: i64 = -1;

    loop {
        ticker.tick().await;
        let Ok(mut state) = load_state() else { continue };
        let now = Utc::now();
        let minute_key = now.timestamp() / 60;
        let check_cron = minute_key != last_cron_minute;
        if check_cron {
            last_cron_minute = minute_key;
        }

        let mut dirty = false;
        for job in &mut state.jobs {
            let due = match &job.schedule {
                PulseSchedule::Interval { seconds } => match job.last_run {
                    None => true,
                    Some(prev) => (now - prev).num_seconds() >= *seconds as i64,
                },
                PulseSchedule::Cron { expr } => check_cron && matches_cron(expr, &now),
            };
            if !due {
                continue;
            }

            let mut report = format!("[Pulse:{}]", job.id);
            if let Some(cmd) = &job.command {
                if let Ok(out) = Command::new("sh").arg("-c").arg(cmd).output() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    report.push_str(&format!(" command output:\n{}", stdout.trim()));
                }
            }
            if let Some(p) = &job.prompt {
                report.push_str(&format!(" task: {p}"));
            }

            job.last_run = Some(now);
            dirty = true;

            if job.alert_agent {
                let _ = alert_tx.send(report).await;
            }
        }

        if dirty {
            let _ = save_state(&state);
        }
    }
}

pub fn matches_cron(expr: &str, now: &DateTime<Utc>) -> bool {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return false;
    }
    let fields = [
        now.minute(),
        now.hour(),
        now.day(),
        now.month(),
        now.weekday().num_days_from_sunday(),
    ];
    parts
        .iter()
        .zip(fields.iter())
        .all(|(pat, &val)| match_field(pat, val))
}

fn match_field(pat: &str, current: u32) -> bool {
    if pat == "*" {
        return true;
    }
    if let Some(step) = pat.strip_prefix("*/") {
        if let Ok(n) = step.parse::<u32>() {
            return n > 0 && current % n == 0;
        }
    }
    pat.parse::<u32>().map(|v| v == current).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cron_matching_works() {
        let dt = Utc.with_ymd_and_hms(2026, 12, 29, 9, 30, 0).unwrap();
        assert!(matches_cron("30 9 * * *", &dt));
        assert!(matches_cron("*/15 * * * *", &dt));
        assert!(!matches_cron("0 9 * * *", &dt));
    }
}
