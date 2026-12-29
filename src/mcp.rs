use crate::config::McpServerConfig;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct McpProcess {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub server_name: String,
    pub raw_name: String,
    pub exposed_name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct McpManager {
    servers: HashMap<String, McpProcess>,
    tools: Vec<McpToolInfo>,
}

impl McpManager {
    pub fn start(configs: &[McpServerConfig]) -> Self {
        let mut servers = HashMap::new();
        let mut tools = Vec::new();

        for cfg in configs {
            match spawn_mcp_server(cfg) {
                Ok((proc, discovered)) => {
                    for t in discovered {
                        tools.push(t);
                    }
                    servers.insert(cfg.name.clone(), proc);
                }
                Err(e) => {
                    eprintln!("[mcp] Skipping `{}`: {e}", cfg.name);
                }
            }
        }

        Self { servers, tools }
    }

    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    pub fn tool_summaries(&self) -> Vec<(String, String)> {
        self.tools
            .iter()
            .map(|t| (t.exposed_name.clone(), t.description.clone()))
            .collect()
    }

    pub fn aiplug_tool_defs(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.exposed_name,
                    "description": format!("[MCP:{}] {}", t.server_name, t.description),
                    "parameters": t.parameters,
                })
            })
            .collect()
    }

    pub fn handles(&self, tool_name: &str) -> bool {
        self.tools.iter().any(|t| t.exposed_name == tool_name)
    }

    pub fn call(&mut self, exposed_name: &str, args: &Value) -> Result<String> {
        let info = self
            .tools
            .iter()
            .find(|t| t.exposed_name == exposed_name)
            .context("Unknown MCP tool")?
            .clone();

        let proc = self
            .servers
            .get_mut(&info.server_name)
            .context("MCP server not active")?;

        let resp = rpc_request(
            proc,
            "tools/call",
            json!({
                "name": info.raw_name,
                "arguments": args,
            }),
        )?;

        if let Some(content) = resp.pointer("/result/content").and_then(|c| c.as_array()) {
            let joined: Vec<String> = content
                .iter()
                .map(|item| {
                    item.get("text")
                        .and_then(|t| t.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| item.to_string())
                })
                .collect();
            return Ok(joined.join("\n"));
        }

        Ok(resp.to_string())
    }
}

fn spawn_mcp_server(cfg: &McpServerConfig) -> Result<(McpProcess, Vec<McpToolInfo>)> {
    let mut cmd = Command::new(&cfg.command);
    cmd.args(&cfg.args)
        .envs(&cfg.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed spawning `{}`", cfg.command))?;
    let stdin = child.stdin.take().context("No stdin")?;
    let stdout = BufReader::new(child.stdout.take().context("No stdout")?);

    let mut proc = McpProcess {
        _child: child,
        stdin,
        stdout,
        next_id: 1,
    };

    let _ = rpc_request(
        &mut proc,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "freewill", "version": "0.1.0" }
        }),
    )?;

    rpc_notify(&mut proc, "notifications/initialized", json!({}))?;

    let list_resp = rpc_request(&mut proc, "tools/list", json!({}))?;
    let mut discovered = Vec::new();
    if let Some(arr) = list_resp.pointer("/result/tools").and_then(|t| t.as_array()) {
        for item in arr {
            let Some(raw_name) = item.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            let desc = item
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            let schema = item
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            let safe_srv = sanitize(&cfg.name);
            let safe_tool = sanitize(raw_name);
            discovered.push(McpToolInfo {
                server_name: cfg.name.clone(),
                raw_name: raw_name.to_string(),
                exposed_name: format!("mcp__{safe_srv}__{safe_tool}"),
                description: desc,
                parameters: schema,
            });
        }
    }

    Ok((proc, discovered))
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn rpc_notify(proc: &mut McpProcess, method: &str, params: Value) -> Result<()> {
    let msg = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    });
    writeln!(proc.stdin, "{msg}")?;
    proc.stdin.flush()?;
    Ok(())
}

fn rpc_request(proc: &mut McpProcess, method: &str, params: Value) -> Result<Value> {
    let id = proc.next_id;
    proc.next_id += 1;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    writeln!(proc.stdin, "{msg}")?;
    proc.stdin.flush()?;

    let mut line = String::new();
    for _ in 0..32 {
        line.clear();
        let n = proc.stdout.read_line(&mut line)?;
        if n == 0 {
            bail!("MCP server closed stdout");
        }
        if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
            if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                return Ok(val);
            }
        }
    }
    bail!("Timed out waiting for MCP response to `{method}`")
}
