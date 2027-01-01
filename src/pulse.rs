use crate::config::home_dir;
use anyhow::Result;
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::Command;
use std::sync::Arc;
use tokio::sync::mpsc::Sender;
use tokio::time::{interval, Duration};

/// Autonomic heartbeat schedule checked by Pulse.
/// When a schedule comes due, Pulse wakes Monitor and hands over the task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulseJob {
    pub id: String,
    pub schedule: PulseSchedule,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub alert_agent: bool,
    #[serde(default)]
    pub system: bool,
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

/// Payload emitted by the Pulse heartbeat loop to wake Monitor.
#[derive(Debug, Clone)]
pub struct PulseTrigger {
    pub job_id: String,
    pub system: bool,
    pub task_label: String,
    pub prompt: String,
}

/// Immutable system-level audit record of a Pulse wake-up.
/// Written strictly by the Rust runtime (never writable/editable by Monitor).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulseLogEntry {
    pub timestamp: DateTime<Utc>,
    pub job_id: String,
    pub system: bool,
    pub task: String,
    pub tools_used: Vec<String>,
    pub summary: String,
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

/// Ensures built-in system maintenance schedules exist (conversation sweep & search summarizer).
/// Seeds `last_run = Some(now)` on creation so they run on schedule instead of firing immediately at boot.
pub fn ensure_system_jobs() -> Result<()> {
    let mut state = load_state()?;
    let now = Utc::now();
    let mut changed = false;

    if !state.jobs.iter().any(|j| j.id == "system-conversation-sweep") {
        state.jobs.push(PulseJob {
            id: "system-conversation-sweep".to_string(),
            schedule: PulseSchedule::Interval { seconds: 6 * 3600 },
            command: None,
            prompt: Some(
                "System conversation sweep: call `load_tools` with `list_conversations`, `read_conversation`, \
                 `archive_conversation`, `delete_conversation`, and `set_conversation_kind`. \
                 Inspect voice and chat threads. Remove broken, empty, or half-started 0-1 turn voice fragments; \
                 archive old or outdated conversations; promote genuinely valuable voice threads to main chats if appropriate. \
                 Never alter conversation content and never write to Memory Diary."
                    .to_string(),
            ),
            alert_agent: true,
            system: true,
            last_run: Some(now),
        });
        changed = true;
    }

    if !state.jobs.iter().any(|j| j.id == "system-search-summarize") {
        state.jobs.push(PulseJob {
            id: "system-search-summarize".to_string(),
            schedule: PulseSchedule::Interval { seconds: 2 * 3600 },
            command: None,
            prompt: Some(
                "System search-index summarization: call `load_tools` with `list_conversations`, `read_conversation`, \
                 and `save_conversation_summary`. Find conversations with `needs_summary: true`, read each one, and save \
                 a concise 3-5 bullet search summary with key topics, decisions, and entity names via `save_conversation_summary`. \
                 Never write to Memory Diary."
                    .to_string(),
            ),
            alert_agent: true,
            system: true,
            last_run: Some(now),
        });
        changed = true;
    }

    if !state.jobs.iter().any(|j| j.id == "system-memory-housekeeping") {
        state.jobs.push(PulseJob {
            id: "system-memory-housekeeping".to_string(),
            schedule: PulseSchedule::Interval { seconds: 6 * 3600 },
            command: None,
            prompt: Some(
                "System 3-tier memory housekeeping: deduplicate overlapping Core/Recent entries and roll Recent entries older than 7 days into topic-grouped Cold Archive Markdown files."
                    .to_string(),
            ),
            alert_agent: false,
            system: true,
            last_run: Some(now),
        });
        changed = true;
    }

    if changed {
        save_state(&state)?;
    }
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

const PULSE_LOG_RETENTION_DAYS: i64 = 3;
const PULSE_LOG_MAX_ENTRIES: usize = 60;

/// System-owned Pulse activity log (`~/.freewill/pulse_log.jsonl`), automatically pruned to
/// the last 3 days (max 60 entries) so activity history stays crisp and clutter-free.
pub fn append_log(entry: &PulseLogEntry) -> Result<()> {
    let path = home_dir()?.join("pulse_log.jsonl");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cutoff = Utc::now() - chrono::Duration::days(PULSE_LOG_RETENTION_DAYS);
    let mut items: Vec<PulseLogEntry> = if path.exists() {
        fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<PulseLogEntry>(line).ok())
            .filter(|e| e.timestamp >= cutoff)
            .collect()
    } else {
        Vec::new()
    };
    items.push(entry.clone());
    if items.len() > PULSE_LOG_MAX_ENTRIES {
        let drop_n = items.len() - PULSE_LOG_MAX_ENTRIES;
        items.drain(0..drop_n);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    for item in &items {
        writeln!(file, "{}", serde_json::to_string(item)?)?;
    }
    Ok(())
}

pub fn list_logs(limit: usize) -> Result<Vec<PulseLogEntry>> {
    let path = home_dir()?.join("pulse_log.jsonl");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let cutoff = Utc::now() - chrono::Duration::days(PULSE_LOG_RETENTION_DAYS);
    let raw = fs::read_to_string(path)?;
    let mut items: Vec<PulseLogEntry> = raw
        .lines()
        .filter_map(|line| serde_json::from_str::<PulseLogEntry>(line).ok())
        .filter(|e| e.timestamp >= cutoff)
        .collect();
    items.reverse();
    items.truncate(limit.min(PULSE_LOG_MAX_ENTRIES));
    Ok(items)
}

pub async fn run_loop(tick_secs: u64, alert_tx: Arc<Sender<PulseTrigger>>) {
    let _ = ensure_system_jobs();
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

            if job.id == "system-memory-housekeeping" {
                if let Ok(rep) = crate::memory::run_housekeeping() {
                    let _ = append_log(&PulseLogEntry {
                        timestamp: now,
                        job_id: job.id.clone(),
                        system: true,
                        task: "3-tier memory housekeeping (dedupe & 7-day cold archive)".to_string(),
                        tools_used: vec!["memory_housekeeping".to_string()],
                        summary: format!(
                            "Merged {} duplicate/overlapping entries, archived {} entries older than 7d into {} cold file(s) (Core: {}, Recent: {}).",
                            rep.merged_count,
                            rep.archived_count,
                            rep.archive_files_touched,
                            rep.remaining_core,
                            rep.remaining_recent
                        ),
                    });
                }
                job.last_run = Some(now);
                dirty = true;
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
                let task_label = job
                    .prompt
                    .as_deref()
                    .or(job.command.as_deref())
                    .unwrap_or(&job.id)
                    .chars()
                    .take(96)
                    .collect();
                let _ = alert_tx
                    .send(PulseTrigger {
                        job_id: job.id.clone(),
                        system: job.system,
                        task_label,
                        prompt: report,
                    })
                    .await;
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
