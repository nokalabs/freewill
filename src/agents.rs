use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::{home_dir, load_memory_bundle, Config};
use crate::tools;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Active,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: String,
    pub name: String,
    pub role: String,
    pub task: String,
    pub status: AgentStatus,
    pub current_step: String,
    pub steps_taken: usize,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub output: String,
}

/// Background agents that Freewill hands tasks to. Each keeps a one-line report for the Active agents window.
#[derive(Clone)]
pub struct AgentRegistry {
    next_id: Arc<AtomicU64>,
    records: Arc<Mutex<Vec<AgentRecord>>>,
    handles: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            records: Arc::new(Mutex::new(Vec::new())),
            handles: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn list(&self) -> Vec<AgentRecord> {
        let guard = self.records.lock().await;
        let mut list = guard.clone();
        list.reverse();
        list
    }

    pub async fn active_count(&self) -> usize {
        let guard = self.records.lock().await;
        guard
            .iter()
            .filter(|r| r.status == AgentStatus::Active)
            .count()
    }

    pub async fn spawn_worker(
        &self,
        cfg: Config,
        name: String,
        role: String,
        task: String,
    ) -> AgentRecord {
        let num = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("agent-{num}");
        let rec = AgentRecord {
            id: id.clone(),
            name: name.clone(),
            role: role.clone(),
            task: task.clone(),
            status: AgentStatus::Active,
            current_step: "Getting started".to_string(),
            steps_taken: 0,
            started_at: Utc::now(),
            finished_at: None,
            output: String::new(),
        };

        {
            let mut guard = self.records.lock().await;
            guard.push(rec.clone());
        }

        let reg = self.clone();
        let id_clone = id.clone();
        let handle = tokio::spawn(async move {
            reg.run_worker_loop(cfg, id_clone, name, role, task).await;
        });

        {
            let mut h_guard = self.handles.lock().await;
            h_guard.insert(id, handle);
        }

        rec
    }

    pub async fn stop(&self, id: &str) -> bool {
        let handle = {
            let mut h_guard = self.handles.lock().await;
            h_guard.remove(id)
        };
        if let Some(h) = handle {
            h.abort();
        }
        let mut guard = self.records.lock().await;
        if let Some(rec) = guard.iter_mut().find(|r| r.id == id) {
            if rec.status == AgentStatus::Active {
                rec.status = AgentStatus::Stopped;
                rec.current_step = "Stopped".to_string();
                rec.finished_at = Some(Utc::now());
                return true;
            }
        }
        false
    }

    async fn update_record<F>(&self, id: &str, f: F)
    where
        F: FnOnce(&mut AgentRecord),
    {
        let mut guard = self.records.lock().await;
        if let Some(rec) = guard.iter_mut().find(|r| r.id == id) {
            f(rec);
            persist_agent_note(rec);
        }
    }

    async fn run_worker_loop(
        &self,
        cfg: Config,
        id: String,
        name: String,
        role: String,
        task: String,
    ) {
        let client = AiplugClient::from_config(&cfg);
        let mem = load_memory_bundle().unwrap_or_default();
        let sys = format!(
            "You are background agent `{name}` (Role: {role}), running inside Freewill.\n\
             Complete your assigned task thoroughly and return a clear, concise Markdown report.\n\
             You have read/research tools (`read_file`, `search_files`, `web_search`, `web_fetch`, `github_cli`, `mac_screen_see`, and safe `run_shell`).\n\n\
             Shared Context:\n{mem}"
        );

        let mut messages = vec![
            ChatMessage {
                role: "system".to_string(),
                content: sys,
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            },
            ChatMessage {
                role: "user".to_string(),
                content: task,
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            },
        ];

        let worker_tools = Value::Array(tools::worker_safe_tool_definitions());

        for step in 1..=8 {
            self.update_record(&id, |r| {
                r.steps_taken = step;
                r.current_step = format!("Thinking it through (step {step})");
            })
            .await;

            match client.chat(&messages, Some(&worker_tools)).await {
                Ok((msg, _)) => {
                    let tool_calls = msg.tool_calls.unwrap_or_default();
                    let content = msg.content.unwrap_or_default();

                    let req_calls = if tool_calls.is_empty() {
                        None
                    } else {
                        Some(
                            tool_calls
                                .iter()
                                .map(|tc| AiplugToolCall {
                                    id: tc.id.clone(),
                                    name: tc.function.name.clone(),
                                    arguments: serde_json::from_str(&tc.function.arguments)
                                        .unwrap_or_else(|_| json!({})),
                                })
                                .collect(),
                        )
                    };

                    messages.push(ChatMessage {
                        role: "assistant".to_string(),
                        content: content.clone(),
                        tool_calls_req: req_calls,
                        tool_call_id: None,
                        _unused: None,
                    });

                    if tool_calls.is_empty() {
                        self.update_record(&id, |r| {
                            r.status = AgentStatus::Completed;
                            r.current_step = format!("Done: {}", first_line(&content));
                            r.finished_at = Some(Utc::now());
                            r.output = content;
                        })
                        .await;
                        return;
                    }

                    for tc in tool_calls {
                        self.update_record(&id, |r| {
                            r.current_step = describe_tool(&tc.function.name, &tc.function.arguments);
                        })
                        .await;

                        let args: Value =
                            serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                        let out = tools::execute_worker_safe_tool(&tc.function.name, &args).await;
                        messages.push(ChatMessage {
                            role: "tool".to_string(),
                            content: out,
                            tool_calls_req: None,
                            tool_call_id: Some(tc.id),
                            _unused: None,
                        });
                    }
                }
                Err(e) => {
                    self.update_record(&id, |r| {
                        r.status = AgentStatus::Failed;
                        r.current_step = "Ran into a problem".to_string();
                        r.finished_at = Some(Utc::now());
                        r.output = format!("**Error:** {e}");
                    })
                    .await;
                    return;
                }
            }
        }

        self.update_record(&id, |r| {
            r.status = AgentStatus::Completed;
            r.current_step = "Stopped after 8 steps, partial notes saved".to_string();
            r.finished_at = Some(Utc::now());
            if r.output.is_empty() {
                r.output = "Stopped after 8 tool steps.".to_string();
            }
        })
        .await;
    }
}

fn persist_agent_note(rec: &AgentRecord) {
    let Ok(root) = home_dir() else { return };
    let path = root.join("agents").join(format!("{}.md", rec.id));
    let md = format!(
        "# {} ({})\n\n- **Role:** {}\n- **Status:** {:?}\n- **Task:** {}\n- **Started:** {}\n\n## Output\n\n{}\n",
        rec.name,
        rec.id,
        rec.role,
        rec.status,
        rec.task,
        rec.started_at.to_rfc3339(),
        rec.output
    );
    let _ = fs::write(path, md);
}

/// One-line, human wording for what an agent is doing right now.
fn describe_tool(name: &str, raw_args: &str) -> String {
    let args: Value = serde_json::from_str(raw_args).unwrap_or(json!({}));
    let pick = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = args.get(*k).and_then(|v| v.as_str()) {
                let t: String = v.chars().take(60).collect();
                if !t.trim().is_empty() {
                    return t;
                }
            }
        }
        String::new()
    };
    let with = |verb: &str, what: String| {
        if what.is_empty() {
            verb.to_string()
        } else {
            format!("{verb} {what}")
        }
    };
    match name {
        "web_search" => with("Searching the web for", pick(&["query"])),
        "web_fetch" => with("Reading", pick(&["url"])),
        "read_file" => with("Reading", pick(&["path"])),
        "search_files" => with("Looking through files for", pick(&["pattern", "query"])),
        "github_cli" => with("Checking GitHub:", pick(&["command", "args"])),
        "mac_screen_see" => "Looking at the screen".to_string(),
        "run_shell" => with("Running", pick(&["command"])),
        other => format!("Using {}", other.replace('_', " ")),
    }
}

/// First meaningful line of a Markdown reply, stripped of formatting and capped at ~110 chars.
fn first_line(md: &str) -> String {
    for line in md.lines() {
        let cleaned: String = line
            .trim()
            .trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*' | ' '))
            .replace("**", "")
            .replace('`', "");
        if cleaned.len() > 2 {
            let short: String = cleaned.chars().take(110).collect();
            return if cleaned.chars().count() > 110 { format!("{short}…") } else { short };
        }
    }
    "finished".to_string()
}
