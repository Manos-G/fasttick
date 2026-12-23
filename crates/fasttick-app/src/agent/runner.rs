//! Spawns local CLI agents (`claude` or `codex`) pointed at FastTick's
//! embedded Streamable HTTP MCP server and streams structured events back.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

use super::{AgentCli, AgentEvent};

/// System instructions appended to the CLI agent so it edits cleanly through
/// FastTick's semantic MCP tools.
const FASTTICK_SYSTEM_PROMPT: &str = "\
You are assisting the user inside FastTick, a BehaviorTree.CPP 4 IDE. \
You have access to the `fasttick` MCP server connected directly to the open \
project (which may be a local file or mirrored from a robot over SSH). \
Always use the `fasttick` MCP tools (`project_summary`, `get_tree`, `list_models`, \
`search_nodes`, `validate_project`, `batch_edit`, `diff_changes`, `undo`, `redo`, `save`) \
instead of editing files directly. \
Workflow:\n\
1. Inspect the relevant tree(s) with `project_summary` / `get_tree` / `list_models` before making edits.\n\
2. Apply changes atomically with `batch_edit` (use `ref` aliases to create parents and children in one batch).\n\
3. Check the returned `problems` (or call `validate_project`) and fix any errors or warnings you introduced.\n\
4. Summarize what you changed concisely so the user can review the visual diff in FastTick.";

/// Handle to a running background CLI agent turn.
pub struct RunningTurn {
    /// Streamed events from the background thread.
    pub events: Receiver<AgentEvent>,
    child: Arc<Mutex<Option<Child>>>,
    temp_config: Option<PathBuf>,
}

impl std::fmt::Debug for RunningTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningTurn")
            .field("temp_config", &self.temp_config)
            .finish_non_exhaustive()
    }
}

impl RunningTurn {
    /// Kills the running CLI process if it is still alive.
    pub fn cancel(&mut self) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.as_mut()
        {
            let _ = child.kill();
        }
        if let Some(path) = self.temp_config.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        if let Some(path) = self.temp_config.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Checks whether a CLI binary exists on `PATH`.
pub fn cli_available(cli: AgentCli) -> bool {
    let bin = cli.binary();
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            if dir.join(format!("{bin}.exe")).is_file() || dir.join(format!("{bin}.cmd")).is_file()
            {
                return true;
            }
        }
    }
    false
}

/// Spawns a CLI turn connected to FastTick's MCP endpoint (`mcp_url` + Bearer `token`).
pub fn spawn_turn(
    cli: AgentCli,
    mcp_url: String,
    token: String,
    prompt: String,
    session_id: Option<String>,
    ctx: egui::Context,
) -> Result<RunningTurn, String> {
    let (tx, rx) = mpsc::channel();
    let mut temp_config: Option<PathBuf> = None;

    let mut cmd = match cli {
        AgentCli::Claude => {
            let cfg_path = write_claude_mcp_config(&mcp_url, &token)?;
            let mut c = Command::new(cli.binary());
            c.arg("-p")
                .arg(&prompt)
                .arg("--output-format")
                .arg("stream-json")
                .arg("--verbose")
                .arg("--mcp-config")
                .arg(&cfg_path)
                .arg("--strict-mcp-config")
                .arg("--tools")
                .arg("")
                .arg("--allowedTools")
                .arg("mcp__fasttick__*")
                .arg("--append-system-prompt")
                .arg(FASTTICK_SYSTEM_PROMPT);
            if let Some(sid) = session_id.as_deref() {
                c.arg("--resume").arg(sid);
            }
            temp_config = Some(cfg_path);
            c
        }
        AgentCli::Codex => {
            let mut c = Command::new(cli.binary());
            c.arg("exec")
                .arg("--json")
                .arg("--skip-git-repo-check")
                .arg("-c")
                .arg(format!("mcp_servers.fasttick.url=\"{mcp_url}\""))
                .arg("-c")
                .arg("mcp_servers.fasttick.bearer_token_env_var=\"FASTTICK_MCP_TOKEN\"")
                .arg(format!("{FASTTICK_SYSTEM_PROMPT}\n\n{prompt}"))
                .env("FASTTICK_MCP_TOKEN", &token);
            c
        }
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Could not start `{}`: {err}", cli.binary()))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child_arc = Arc::new(Mutex::new(Some(child)));
    let child_wait = Arc::clone(&child_arc);
    let temp_cleanup = temp_config.clone();

    // Forward stderr lines as error messages if the CLI fails.
    if let Some(stderr) = stderr {
        let tx_err = tx.clone();
        let ctx_err = ctx.clone();
        let _ = thread::Builder::new()
            .name("fasttick-agent-stderr".into())
            .spawn(move || {
                let mut err_buf = String::new();
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if !err_buf.is_empty() {
                            err_buf.push('\n');
                        }
                        err_buf.push_str(trimmed);
                    }
                }
                if !err_buf.is_empty() {
                    let _ = tx_err.send(AgentEvent::Error(err_buf));
                    ctx_err.request_repaint();
                }
            });
    }

    thread::Builder::new()
        .name("fasttick-agent-stdout".into())
        .spawn(move || {
            if let Some(stdout) = stdout {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    for ev in parse_stream_line(cli, trimmed) {
                        let _ = tx.send(ev);
                        ctx.request_repaint();
                    }
                }
            }
            let exit_code = child_wait
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .and_then(|mut c| c.wait().ok())
                .and_then(|s| s.code());
            if let Some(path) = temp_cleanup {
                let _ = std::fs::remove_file(path);
            }
            let _ = tx.send(AgentEvent::Finished { exit_code });
            ctx.request_repaint();
        })
        .map_err(|err| format!("Could not spawn agent reader thread: {err}"))?;

    Ok(RunningTurn {
        events: rx,
        child: child_arc,
        temp_config,
    })
}

fn write_claude_mcp_config(mcp_url: &str, token: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir();
    let name = format!(
        "fasttick-mcp-{}-{}.json",
        std::process::id(),
        fasttick_mcp::http::generate_token()
    );
    let path = dir.join(name);
    let content = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "fasttick": {
                "type": "http",
                "url": mcp_url,
                "headers": {
                    "Authorization": format!("Bearer {token}")
                }
            }
        }
    }))
    .map_err(|e| e.to_string())?;
    std::fs::write(&path, content).map_err(|e| format!("Cannot write temp MCP config: {e}"))?;
    Ok(path)
}

/// Parses one NDJSON line emitted by `claude --output-format stream-json` or
/// `codex exec --json`.
pub fn parse_stream_line(cli: AgentCli, line: &str) -> Vec<AgentEvent> {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
        out.push(AgentEvent::SessionId(sid.to_owned()));
    }
    match cli {
        AgentCli::Claude => {
            let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "assistant" => {
                    if let Some(content) = val
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                    {
                        for block in content {
                            match block.get("type").and_then(Value::as_str) {
                                Some("text") => {
                                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                                        out.push(AgentEvent::AssistantText(text.to_owned()));
                                    }
                                }
                                Some("tool_use") => {
                                    if let Some(name) = block.get("name").and_then(Value::as_str) {
                                        let short =
                                            name.strip_prefix("mcp__fasttick__").unwrap_or(name);
                                        out.push(AgentEvent::ToolNotice(format!("Called {short}")));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "result" => {
                    if val.get("is_error").and_then(Value::as_bool) == Some(true)
                        && let Some(res) = val.get("result").and_then(Value::as_str)
                    {
                        out.push(AgentEvent::Error(res.to_owned()));
                    }
                }
                _ => {}
            }
        }
        AgentCli::Codex => {
            let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "item.completed"
                && let Some(item) = val.get("item")
            {
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            out.push(AgentEvent::AssistantText(text.to_owned()));
                        }
                    }
                    Some("mcp_tool_call") => {
                        if let Some(tool) = item.get("tool").and_then(Value::as_str) {
                            out.push(AgentEvent::ToolNotice(format!("Called {tool}")));
                        }
                    }
                    _ => {}
                }
            } else if kind == "error"
                && let Some(msg) = val.get("message").and_then(Value::as_str)
            {
                out.push(AgentEvent::Error(msg.to_owned()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream_json_events() {
        let line = r#"{"type":"assistant","session_id":"abc-123","message":{"content":[{"type":"text","text":"Wrapping node in retry."},{"type":"tool_use","name":"mcp__fasttick__batch_edit"}]}}"#;
        let events = parse_stream_line(AgentCli::Claude, line);
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0], AgentEvent::SessionId(s) if s == "abc-123"));
        assert!(matches!(&events[1], AgentEvent::AssistantText(t) if t.contains("Wrapping")));
        assert!(matches!(&events[2], AgentEvent::ToolNotice(n) if n == "Called batch_edit"));
    }

    #[test]
    fn parses_codex_json_events() {
        let line =
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"Done editing."}}"#;
        let events = parse_stream_line(AgentCli::Codex, line);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], AgentEvent::AssistantText(t) if t == "Done editing."));
    }
}
