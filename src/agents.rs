use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::{home_dir, Config};
use crate::memory;
use crate::tools;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Active,
    Idle,
    Failed,
    Dissolved,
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
    #[serde(default)]
    pub auto_dissolve: bool,
    #[serde(default)]
    pub memory_suggestions: Vec<String>,
}

/// Background agents managed exclusively by Monitor.
/// Agents are named by their role, work strictly on their assigned task, report back to Monitor
/// in one line, may read memories and suggest diary entries (never write memory directly),
/// and either self-dissolve when done (`auto_dissolve: true`) or stay `Idle` until Monitor dissolves them.
#[derive(Clone)]
pub struct AgentRegistry {
    next_id: Arc<AtomicU64>,
    records: Arc<Mutex<Vec<AgentRecord>>>,
    histories: Arc<Mutex<HashMap<String, Vec<ChatMessage>>>>,
    loaded_tools: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    handles: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            records: Arc::new(Mutex::new(Vec::new())),
            histories: Arc::new(Mutex::new(HashMap::new())),
            loaded_tools: Arc::new(Mutex::new(HashMap::new())),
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
            .filter(|r| matches!(r.status, AgentStatus::Active | AgentStatus::Idle))
            .count()
    }

    pub async fn spawn_worker(
        &self,
        cfg: Config,
        name: String,
        role: String,
        task: String,
        auto_dissolve: bool,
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
            auto_dissolve,
            memory_suggestions: Vec::new(),
        };

        {
            let mut guard = self.records.lock().await;
            guard.push(rec.clone());
        }

        let monitor = cfg.effective_monitor_name();
        let diary_index = memory::diary_index_for_prompt(16);
        let tool_dir = tools::catalog_for_agent();
        let sys = format!(
            "You are `{name}` (Role: {role}), a dedicated background agent deployed by {monitor} (the Monitor) inside Freewill.\n\
             Rules:\n\
             - Talk ONLY to Monitor ({monitor}); never address the user directly or send messages/notifications.\n\
             - Focus strictly on the exact task Monitor gave you and return a crisp, direct answer.\n\
             - Call `report_to_monitor` with a concise one-line progress update as you work. If you discover a lasting fact or decision worth saving, pass it in `memory_suggestion`—Monitor decides whether to save it.\n\
             - Only `load_tools` and `report_to_monitor` are preloaded. Call `load_tools` first whenever you need any tool below.\n\n\
             ## Permitted Agent Tool Directory\n{tool_dir}\n\n\
             ## Monitor's Memory Index (read-only via `memory_read`)\n{diary_index}"
        );

        let initial_msgs = vec![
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

        {
            let mut h = self.histories.lock().await;
            h.insert(id.clone(), initial_msgs);
            let mut lt = self.loaded_tools.lock().await;
            lt.insert(id.clone(), HashSet::new());
        }

        self.launch_turn(cfg, id).await;
        rec
    }

    /// Assigns a follow-up task to an existing kept-alive (`Idle`) agent, continuing its context.
    pub async fn send_followup(&self, cfg: Config, id: &str, task: String) -> Option<AgentRecord> {
        // Cancel any in-flight handle if still running
        if let Some(h) = self.handles.lock().await.remove(id) {
            h.abort();
        }
        let updated = {
            let mut guard = self.records.lock().await;
            let rec = guard.iter_mut().find(|r| r.id == id)?;
            if rec.status == AgentStatus::Dissolved {
                return None;
            }
            rec.task = task.clone();
            rec.status = AgentStatus::Active;
            rec.current_step = "Starting follow-up task".to_string();
            rec.finished_at = None;
            rec.clone()
        };

        {
            let mut h = self.histories.lock().await;
            if let Some(msgs) = h.get_mut(id) {
                msgs.push(ChatMessage {
                    role: "user".to_string(),
                    content: task,
                    tool_calls_req: None,
                    tool_call_id: None,
                    _unused: None,
                });
            }
        }

        self.launch_turn(cfg, id.to_string()).await;
        Some(updated)
    }

    async fn launch_turn(&self, cfg: Config, id: String) {
        let reg = self.clone();
        let id_clone = id.clone();
        let handle = tokio::spawn(async move {
            reg.run_worker_loop(cfg, id_clone).await;
        });
        let mut h_guard = self.handles.lock().await;
        h_guard.insert(id, handle);
    }

    pub async fn dissolve(&self, id: &str) -> bool {
        let handle = {
            let mut h_guard = self.handles.lock().await;
            h_guard.remove(id)
        };
        if let Some(h) = handle {
            h.abort();
        }
        self.histories.lock().await.remove(id);
        self.loaded_tools.lock().await.remove(id);
        let mut guard = self.records.lock().await;
        if let Some(rec) = guard.iter_mut().find(|r| r.id == id) {
            rec.status = AgentStatus::Dissolved;
            rec.current_step = "Dissolved by Monitor".to_string();
            rec.finished_at = Some(Utc::now());
            return true;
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

    async fn run_worker_loop(&self, cfg: Config, id: String) {
        let client = AiplugClient::from_config(&cfg);
        let mut messages = self
            .histories
            .lock()
            .await
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let mut loaded = self
            .loaded_tools
            .lock()
            .await
            .get(&id)
            .cloned()
            .unwrap_or_default();

        for step in 1..=10 {
            self.update_record(&id, |r| {
                r.steps_taken += 1;
                if step == 1 {
                    r.current_step = "Working on task".to_string();
                }
            })
            .await;

            let active_defs = Value::Array(tools::build_agent_active_tools(&loaded));
            // Background agents always keep thinking enabled for deeper task reasoning.
            match client
                .chat_with_thinking(&messages, Some(&active_defs), true)
                .await
            {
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
                        let should_vanish = {
                            let guard = self.records.lock().await;
                            guard
                                .iter()
                                .find(|r| r.id == id)
                                .map(|r| r.auto_dissolve)
                                .unwrap_or(true)
                        };
                        if should_vanish {
                            self.histories.lock().await.remove(&id);
                            self.loaded_tools.lock().await.remove(&id);
                        } else {
                            self.histories.lock().await.insert(id.clone(), messages);
                            self.loaded_tools.lock().await.insert(id.clone(), loaded);
                        }
                        self.update_record(&id, |r| {
                            r.status = if should_vanish {
                                AgentStatus::Dissolved
                            } else {
                                AgentStatus::Idle
                            };
                            r.current_step = format!(
                                "{}: {}",
                                if should_vanish { "Done" } else { "Ready" },
                                first_line(&content)
                            );
                            r.finished_at = Some(Utc::now());
                            r.output = content;
                        })
                        .await;
                        return;
                    }

                    for tc in tool_calls {
                        let args: Value =
                            serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                        let out = match tc.function.name.as_str() {
                            "load_tools" => {
                                let names: Vec<String> = args
                                    .get("names")
                                    .and_then(|v| v.as_array())
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|x| x.as_str().map(String::from))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let mut ok_names = Vec::new();
                                let mut denied = Vec::new();
                                for n in names {
                                    if tools::can_agent_use(&n) {
                                        loaded.insert(n.clone());
                                        ok_names.push(n);
                                    } else {
                                        denied.push(n);
                                    }
                                }
                                let mut resp = String::new();
                                if !ok_names.is_empty() {
                                    resp.push_str(&format!(
                                        "Loaded tools for this agent: {}.",
                                        ok_names.join(", ")
                                    ));
                                }
                                if !denied.is_empty() {
                                    resp.push_str(&format!(
                                        " Restricted to Monitor only: {}.",
                                        denied.join(", ")
                                    ));
                                }
                                if resp.is_empty() {
                                    "Specify tool names from your Agent Tool Directory.".to_string()
                                } else {
                                    resp
                                }
                            }
                            "report_to_monitor" | "report_to_will" => {
                                let line = args
                                    .get("status_line")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Working")
                                    .trim()
                                    .to_string();
                                let suggestion = args
                                    .get("memory_suggestion")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(String::from);
                                self.update_record(&id, |r| {
                                    r.current_step = line.clone();
                                    if let Some(sug) = suggestion.clone() {
                                        r.memory_suggestions.push(sug);
                                    }
                                })
                                .await;
                                "Reported to Monitor.".to_string()
                            }
                            other => {
                                self.update_record(&id, |r| {
                                    r.current_step = describe_tool(other, &tc.function.arguments);
                                })
                                .await;
                                tools::execute_worker_safe_tool(other, &args).await
                            }
                        };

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
                    self.histories.lock().await.insert(id.clone(), messages);
                    self.loaded_tools.lock().await.insert(id.clone(), loaded);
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

        self.histories.lock().await.insert(id.clone(), messages);
        self.loaded_tools.lock().await.insert(id.clone(), loaded);
        self.update_record(&id, |r| {
            r.status = AgentStatus::Idle;
            r.current_step = "Paused after 10 steps — waiting for Monitor".to_string();
            r.finished_at = Some(Utc::now());
            if r.output.is_empty() {
                r.output = "Reached step limit; waiting for Monitor's next instruction.".to_string();
            }
        })
        .await;
    }
}

fn persist_agent_note(rec: &AgentRecord) {
    let Ok(root) = home_dir() else { return };
    let path = root.join("agents").join(format!("{}.md", rec.id));
    let md = format!(
        "# {} ({})\n\n- **Role:** {}\n- **Status:** {:?}\n- **Task:** {}\n- **Started:** {}\n\n## Report\n\n{}\n\n## Output\n\n{}\n",
        rec.name,
        rec.id,
        rec.role,
        rec.status,
        rec.task,
        rec.started_at.to_rfc3339(),
        rec.current_step,
        rec.output
    );
    let _ = fs::write(path, md);
}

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
        "search_knowledge" => with("Searching memories & chats for", pick(&["query"])),
        "read_conversation" => with("Reading conversation", pick(&["id"])),
        "memory_list" => "Scanning Monitor's memory index".to_string(),
        "memory_read" => with("Reading memory", pick(&["id"])),
        "github_cli" => with("Checking GitHub:", pick(&["args", "command"])),
        "mac_screen_see" => "Looking at the screen".to_string(),
        "run_shell" => with("Running", pick(&["command"])),
        other => format!("Using {}", other.replace('_', " ")),
    }
}

fn first_line(md: &str) -> String {
    for line in md.lines() {
        let cleaned: String = line
            .trim()
            .trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*' | ' '))
            .replace("**", "")
            .replace('`', "");
        if cleaned.len() > 2 {
            let short: String = cleaned.chars().take(110).collect();
            return if cleaned.chars().count() > 110 {
                format!("{short}…")
            } else {
                short
            };
        }
    }
    "finished".to_string()
}
