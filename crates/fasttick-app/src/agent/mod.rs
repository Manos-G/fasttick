//! Embedded MCP bridge and local CLI agent runner for the right-side Agent
//! panel.
//!
//! Architecture:
//! - FastTick runs an in-process Streamable HTTP MCP server (`fasttick-mcp`)
//!   bound to `127.0.0.1:0` (or a configurable bind address) with a per-session
//!   Bearer token.
//! - Tool calls arrive via an `mpsc` channel and execute on the UI thread
//!   directly against the open [`crate::editor::EditorDoc`]—working identically
//!   for both local XML/project files and SSH-mirrored robot files.
//! - A local CLI agent (`claude` or `codex`) is spawned on a background thread
//!   pointing at this MCP server and streams events back to the Agent panel.
//! - Every turn snapshots a baseline so the canvas displays a live visual diff
//!   overlay plus a clickable change list and unified XML diff, supporting both
//!   **Manual approve** (Accept & Save / Accept & Upload / Reject) and **Auto**
//!   mode (auto-save & auto-upload with one-click Revert).

pub mod runner;

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fasttick_core::diff::ProjectDiff;
use fasttick_core::project::FileId;
use fasttick_mcp::http::{HttpServer, generate_token};
use fasttick_mcp::protocol::{McpBackend, ToolDef, ToolResult};
use fasttick_mcp::tools::tool_definitions;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::documents::DocId;

/// Which local CLI agent drives the Agent panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AgentCli {
    /// Claude Code (`claude`).
    #[default]
    Claude,
    /// OpenAI Codex (`codex`).
    Codex,
}

impl AgentCli {
    /// All supported CLI backends.
    pub const ALL: [AgentCli; 2] = [AgentCli::Claude, AgentCli::Codex];

    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            AgentCli::Claude => "Claude Code",
            AgentCli::Codex => "Codex",
        }
    }

    /// Default executable name.
    pub fn binary(self) -> &'static str {
        match self {
            AgentCli::Claude => "claude",
            AgentCli::Codex => "codex",
        }
    }
}

/// How agent changes are saved / uploaded to the robot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ApprovalMode {
    /// Stage changes in memory, show visual diff, and wait for user approval
    /// before saving / uploading to the robot.
    #[default]
    Manual,
    /// Automatically save (and upload to the robot if remote) once the agent
    /// finishes without validation errors; still shows the diff with one-click
    /// Revert.
    Auto,
}

impl ApprovalMode {
    /// Short label for UI buttons.
    pub fn label(self) -> &'static str {
        match self {
            ApprovalMode::Manual => "Manual approve",
            ApprovalMode::Auto => "Auto",
        }
    }
}

/// Sub-tab inside the right-side Agent panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentSubTab {
    /// Chat conversation and prompt input.
    #[default]
    Chat,
    /// Clickable semantic tree change list.
    Changes,
    /// Unified XML text diff.
    XmlDiff,
}

/// Role of one entry in the Agent panel transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    /// User instruction.
    User,
    /// Assistant response text.
    Assistant,
    /// Tool call status line.
    Tool,
    /// System info (e.g. accepted, uploaded, reverted).
    System,
    /// Error message.
    Error,
}

/// One message in the Agent panel transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// Message role.
    pub role: MessageRole,
    /// Message text.
    pub text: String,
}

/// Pending visual diff review for one document.
#[derive(Debug, Clone)]
pub struct PendingReview {
    /// Document that was edited.
    pub doc: DocId,
    /// Baseline XML text per file before the agent edits began.
    pub baseline: BTreeMap<FileId, String>,
    /// Undo stack depth at the baseline (for clean undo-based revert).
    pub baseline_undo_len: Option<usize>,
    /// Computed semantic + textual diff against `baseline`.
    pub diff: ProjectDiff,
    /// True if Auto mode already saved (and uploaded for remote files).
    pub auto_applied: bool,
}

/// One MCP tool invocation forwarded from the HTTP worker thread to the UI thread.
pub struct McpRequest {
    /// Tool name.
    pub name: String,
    /// Tool arguments JSON.
    pub arguments: Value,
    /// One-shot channel to send the [`ToolResult`] back to the HTTP thread.
    pub reply: Sender<ToolResult>,
}

impl std::fmt::Debug for McpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpRequest")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Streamed event from the running CLI agent process.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Session ID reported by the CLI (stored for `--resume`).
    SessionId(String),
    /// Assistant output text chunk or message.
    AssistantText(String),
    /// Tool call noticed in the CLI stream.
    ToolNotice(String),
    /// Non-fatal or fatal error text.
    Error(String),
    /// The CLI process exited.
    Finished {
        /// Process exit code, if available.
        exit_code: Option<i32>,
    },
}

/// MCP backend that bridges incoming HTTP tool calls to the UI thread.
struct GuiMcpBridge {
    tx: Mutex<Sender<McpRequest>>,
    egui_ctx: Mutex<Option<egui::Context>>,
}

impl McpBackend for GuiMcpBridge {
    fn list_tools(&self) -> Vec<ToolDef> {
        tool_definitions()
    }

    fn call_tool(&self, name: &str, arguments: Value) -> ToolResult {
        let (reply_tx, reply_rx) = mpsc::channel();
        let req = McpRequest {
            name: name.to_owned(),
            arguments,
            reply: reply_tx,
        };
        {
            let Ok(tx) = self.tx.lock() else {
                return ToolResult::err("FastTick MCP bridge lock poisoned");
            };
            if tx.send(req).is_err() {
                return ToolResult::err("FastTick UI closed");
            }
        }
        if let Ok(ctx) = self.egui_ctx.lock()
            && let Some(ctx) = ctx.as_ref()
        {
            ctx.request_repaint();
        }
        match reply_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(res) => res,
            Err(_) => ToolResult::err("Timed out waiting for FastTick UI to handle tool call"),
        }
    }
}

/// Top-level Agent controller held by [`crate::app::FastTickApp`].
pub struct AgentState {
    /// Selected CLI backend.
    pub cli: AgentCli,
    /// Manual approve vs Auto mode.
    pub approval_mode: ApprovalMode,
    /// Active sub-tab in the Agent panel.
    pub sub_tab: AgentSubTab,
    /// Draft text in the prompt input box.
    pub prompt_input: String,
    /// Chat transcript.
    pub messages: Vec<ChatMessage>,
    /// Last CLI session ID for multi-turn `--resume`.
    pub session_id: Option<String>,
    /// Document that the current or last agent turn targeted.
    pub target_doc: Option<DocId>,
    /// Pending diff review (shown on canvas + Changes + XML Diff tabs).
    pub review: Option<PendingReview>,
    /// True if the embedded MCP server should listen on all interfaces
    /// (`0.0.0.0`) instead of `127.0.0.1` for remote network agents.
    pub allow_network: bool,
    /// Running embedded Streamable HTTP MCP server.
    mcp_server: Option<HttpServer>,
    mcp_rx: Option<Receiver<McpRequest>>,
    mcp_bridge: Option<Arc<GuiMcpBridge>>,
    /// Error from starting the MCP server, if any.
    pub mcp_error: Option<String>,
    /// Active background CLI turn, if one is running.
    active_run: Option<runner::RunningTurn>,
    /// Availability cache of `claude` and `codex` on PATH.
    pub available_clis: [Option<bool>; 2],
}

impl std::fmt::Debug for AgentState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentState")
            .field("cli", &self.cli)
            .field("approval_mode", &self.approval_mode)
            .field("running", &self.is_running())
            .field("mcp_url", &self.mcp_url())
            .finish_non_exhaustive()
    }
}

impl Default for AgentState {
    fn default() -> Self {
        let claude_ok = runner::cli_available(AgentCli::Claude);
        let codex_ok = runner::cli_available(AgentCli::Codex);
        let cli = if claude_ok || !codex_ok {
            AgentCli::Claude
        } else {
            AgentCli::Codex
        };
        AgentState {
            cli,
            approval_mode: ApprovalMode::Manual,
            sub_tab: AgentSubTab::Chat,
            prompt_input: String::new(),
            messages: Vec::new(),
            session_id: None,
            target_doc: None,
            review: None,
            allow_network: false,
            mcp_server: None,
            mcp_rx: None,
            mcp_bridge: None,
            mcp_error: None,
            active_run: None,
            available_clis: [Some(claude_ok), Some(codex_ok)],
        }
    }
}

impl AgentState {
    /// True if a CLI agent turn is currently executing.
    pub fn is_running(&self) -> bool {
        self.active_run.is_some()
    }

    /// URL of the running embedded MCP server (`http://.../mcp`), if started.
    pub fn mcp_url(&self) -> Option<String> {
        self.mcp_server.as_ref().map(HttpServer::url)
    }

    /// Bearer token of the running embedded MCP server, if started.
    pub fn mcp_token(&self) -> Option<&str> {
        self.mcp_server.as_ref().and_then(HttpServer::token)
    }

    /// True if `cli` was detected on PATH.
    pub fn is_cli_available(&self, cli: AgentCli) -> bool {
        let idx = match cli {
            AgentCli::Claude => 0,
            AgentCli::Codex => 1,
        };
        self.available_clis[idx].unwrap_or(false)
    }

    /// Ensures the embedded MCP HTTP server is running and wired to `ctx`.
    pub fn ensure_mcp_server(&mut self, ctx: &egui::Context) -> Result<(String, String), String> {
        if let Some(bridge) = &self.mcp_bridge
            && let Ok(mut slot) = bridge.egui_ctx.lock()
        {
            *slot = Some(ctx.clone());
        }
        if let (Some(url), Some(tok)) = (self.mcp_url(), self.mcp_token().map(str::to_owned)) {
            return Ok((url, tok));
        }
        self.restart_mcp_server(ctx)
    }

    /// Starts (or restarts) the embedded MCP HTTP server using the current
    /// `allow_network` setting.
    pub fn restart_mcp_server(&mut self, ctx: &egui::Context) -> Result<(String, String), String> {
        self.stop_mcp_server();
        let (tx, rx) = mpsc::channel();
        let bridge = Arc::new(GuiMcpBridge {
            tx: Mutex::new(tx),
            egui_ctx: Mutex::new(Some(ctx.clone())),
        });
        let token = generate_token();
        let bind = if self.allow_network {
            "0.0.0.0:0"
        } else {
            "127.0.0.1:0"
        };
        match HttpServer::start(
            bind,
            Some(token.clone()),
            Arc::clone(&bridge) as Arc<dyn McpBackend>,
        ) {
            Ok(server) => {
                let url = server.url();
                self.mcp_server = Some(server);
                self.mcp_rx = Some(rx);
                self.mcp_bridge = Some(bridge);
                self.mcp_error = None;
                Ok((url, token))
            }
            Err(err) => {
                let msg = format!("Could not start MCP server: {err}");
                self.mcp_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Stops the embedded MCP HTTP server.
    pub fn stop_mcp_server(&mut self) {
        if let Some(mut srv) = self.mcp_server.take() {
            srv.stop();
        }
        self.mcp_rx = None;
        self.mcp_bridge = None;
    }

    /// Drains pending MCP requests sent from the HTTP server thread.
    pub fn drain_mcp_requests(&self) -> Vec<McpRequest> {
        let mut out = Vec::new();
        if let Some(rx) = &self.mcp_rx {
            while let Ok(req) = rx.try_recv() {
                out.push(req);
            }
        }
        out
    }

    /// Starts a new CLI agent turn on a background thread.
    pub fn start_turn(
        &mut self,
        ctx: &egui::Context,
        doc: DocId,
        user_prompt: String,
        context_block: String,
    ) -> Result<(), String> {
        if self.is_running() {
            return Err("An agent turn is already running.".into());
        }
        let (url, token) = self.ensure_mcp_server(ctx)?;
        self.target_doc = Some(doc);
        self.messages.push(ChatMessage {
            role: MessageRole::User,
            text: user_prompt.clone(),
        });
        let full_prompt = format!("{context_block}\n\nUser instruction:\n{user_prompt}");
        let run = runner::spawn_turn(
            self.cli,
            url,
            token,
            full_prompt,
            self.session_id.clone(),
            ctx.clone(),
        )?;
        self.active_run = Some(run);
        Ok(())
    }

    /// Stops the currently running CLI agent turn, if any.
    pub fn stop_turn(&mut self) {
        if let Some(mut run) = self.active_run.take() {
            run.cancel();
            self.messages.push(ChatMessage {
                role: MessageRole::System,
                text: "Stopped the agent.".into(),
            });
        }
    }

    /// Clears the chat transcript and resets the CLI session ID.
    pub fn clear_chat(&mut self) {
        self.messages.clear();
        self.session_id = None;
    }

    /// Polls streamed events from the active CLI turn. Returns `true` if the
    /// turn just finished cleanly.
    pub fn poll_events(&mut self) -> Option<Option<i32>> {
        let mut finished: Option<Option<i32>> = None;
        let mut events = Vec::new();
        if let Some(run) = &self.active_run {
            while let Ok(ev) = run.events.try_recv() {
                events.push(ev);
            }
        }
        for ev in events {
            match ev {
                AgentEvent::SessionId(sid) => {
                    self.session_id = Some(sid);
                }
                AgentEvent::AssistantText(text) => {
                    if !text.trim().is_empty() {
                        if let Some(last) = self.messages.last_mut()
                            && last.role == MessageRole::Assistant
                        {
                            if !last.text.is_empty() && !last.text.ends_with('\n') {
                                last.text.push('\n');
                            }
                            last.text.push_str(&text);
                        } else {
                            self.messages.push(ChatMessage {
                                role: MessageRole::Assistant,
                                text,
                            });
                        }
                    }
                }
                AgentEvent::ToolNotice(summary) => {
                    self.messages.push(ChatMessage {
                        role: MessageRole::Tool,
                        text: summary,
                    });
                }
                AgentEvent::Error(err) => {
                    self.messages.push(ChatMessage {
                        role: MessageRole::Error,
                        text: err,
                    });
                }
                AgentEvent::Finished { exit_code } => {
                    finished = Some(exit_code);
                }
            }
        }
        if finished.is_some() {
            self.active_run = None;
        }
        finished
    }

    /// Formats a ready-to-paste MCP config JSON snippet for external/network agents.
    pub fn mcp_config_snippet(&self) -> Option<String> {
        let url = self.mcp_url()?;
        let token = self.mcp_token()?;
        Some(
            serde_json::to_string_pretty(&serde_json::json!({
                "mcpServers": {
                    "fasttick": {
                        "type": "http",
                        "url": url,
                        "headers": {
                            "Authorization": format!("Bearer {token}")
                        }
                    }
                }
            }))
            .unwrap_or_default(),
        )
    }
}

impl Drop for AgentState {
    fn drop(&mut self) {
        if let Some(mut run) = self.active_run.take() {
            run.cancel();
        }
        self.stop_mcp_server();
    }
}
