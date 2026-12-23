//! Agent panel integration: draining embedded MCP requests onto the active
//! `EditorDoc`, updating visual diffs, and handling Manual approve / Auto
//! save & robot upload actions.

use fasttick_core::diff::diff_project;
use fasttick_core::validate::Severity;
use fasttick_mcp::snapshot_baseline;
use fasttick_mcp::tools::ToolContext;

use super::*;
use crate::actions::AgentAction;
use crate::agent::{ApprovalMode, ChatMessage, MessageRole, PendingReview};

impl FastTickApp {
    /// The agent controller (for tests and inspection).
    pub fn agent(&self) -> &crate::agent::AgentState {
        &self.agent
    }

    /// Mutable access to the agent controller (for tests).
    pub fn agent_mut(&mut self) -> &mut crate::agent::AgentState {
        &mut self.agent
    }

    /// Per-frame polling of streamed CLI events and incoming MCP tool calls.
    pub(super) fn handle_agent(&mut self, ctx: &egui::Context) {
        // 1. Drain any incoming MCP tool calls from the HTTP server thread.
        let requests = self.agent.drain_mcp_requests();
        for req in requests {
            let result = self.execute_mcp_request(ctx, &req.name, req.arguments);
            let _ = req.reply.send(result);
        }

        // 2. Poll CLI output events and handle turn completion.
        if let Some(exit_code) = self.agent.poll_events() {
            if let Some(code) = exit_code
                && code != 0
            {
                self.agent.messages.push(ChatMessage {
                    role: MessageRole::Error,
                    text: format!("Agent exited with status {code}."),
                });
            }
            // Auto mode: save (and upload to robot if remote) automatically
            // when the agent produced changes with zero validation errors.
            if self.agent.approval_mode == ApprovalMode::Auto {
                self.maybe_auto_apply(ctx);
            }
        }
    }

    fn target_edit_doc(&self) -> Option<(ViewId, DocId)> {
        if let Some(view) = self.active_edit_view()
            && let Some(doc) = self.workspace.view(view).map(|v| v.doc)
        {
            return Some((view, doc));
        }
        if let Some(doc) = self.agent.target_doc
            && let Some(view) = self
                .workspace
                .views()
                .iter()
                .find(|v| v.doc == doc)
                .map(|v| v.id)
        {
            return Some((view, doc));
        }
        None
    }

    fn execute_mcp_request(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        args: serde_json::Value,
    ) -> fasttick_mcp::protocol::ToolResult {
        let Some((view_id, doc_id)) = self.target_edit_doc() else {
            return fasttick_mcp::protocol::ToolResult::err(
                "No editable tree document is open in FastTick.",
            );
        };

        let is_mutating = matches!(name, "batch_edit" | "undo" | "redo");
        if is_mutating {
            self.ensure_review_baseline(doc_id);
        }

        let active_file = crate::edit_ops::view_file(&self.workspace, view_id);
        let active_tree = self.workspace.view(view_id).and_then(|v| {
            self.workspace
                .doc(v.doc)?
                .editor
                .as_deref()?
                .tree_id(v.root_instance.0)
        });
        let selected_nodes: Vec<usize> = crate::edit_ops::selected_nodes(&self.workspace, view_id)
            .into_iter()
            .map(|n| n.index())
            .collect();
        let remote_url = self
            .workspace
            .doc(doc_id)
            .and_then(|d| d.kind.path())
            .and_then(|p| self.remote.url_of(p))
            .map(|u| u.to_string());

        let tool_ctx = ToolContext {
            active_file,
            active_tree,
            selected_nodes,
            remote_url: remote_url.clone(),
            manual_approval: self.agent.approval_mode == ApprovalMode::Manual,
        };

        let baseline = self
            .agent
            .review
            .as_ref()
            .filter(|r| r.doc == doc_id)
            .map(|r| r.baseline.clone())
            .unwrap_or_else(|| {
                self.workspace
                    .doc(doc_id)
                    .and_then(|d| d.editor.as_deref())
                    .map(|e| snapshot_baseline(e.project()))
                    .unwrap_or_default()
            });

        let mut saved_paths: Vec<PathBuf> = Vec::new();
        let res = {
            let Some(editor) = self.workspace.editor_mut(doc_id) else {
                return fasttick_mcp::protocol::ToolResult::err("Document cannot be edited.");
            };
            let mut save_cb =
                |project: &mut fasttick_core::project::Project| -> Result<String, String> {
                    let dirty = project.dirty_files();
                    let mut paths: Vec<PathBuf> = dirty
                        .iter()
                        .filter_map(|id| project.file(*id)?.path().map(Path::to_path_buf))
                        .collect();
                    project.save_dirty_files().map_err(|e| e.to_string())?;
                    if project.path().is_some() && project.is_project_dirty() {
                        project.save().map_err(|e| e.to_string())?;
                        if let Some(p) = project.path() {
                            paths.push(p.to_path_buf());
                        }
                    }
                    saved_paths = paths;
                    Ok(if remote_url.is_some() {
                        "Saved locally and queued upload to the robot.".to_owned()
                    } else {
                        "Saved dirty files to disk.".to_owned()
                    })
                };
            editor.run_mcp_tool(name, args, &baseline, &tool_ctx, Some(&mut save_cb))
        };

        if !saved_paths.is_empty() {
            self.after_save(ctx, &saved_paths);
            if let Some(review) = &mut self.agent.review
                && review.doc == doc_id
            {
                review.auto_applied = true;
            }
        }

        if is_mutating && !res.is_error {
            self.refresh_review_diff(doc_id);
            self.workspace.refresh_editor_views();
            if let Some(review) = &self.agent.review
                && review.doc == doc_id
            {
                let (a, m, mv, r) = review.diff.counts();
                self.agent.messages.push(ChatMessage {
                    role: MessageRole::Tool,
                    text: format!("{name}: +{a} ~{m} ->{mv} -{r}"),
                });
            }
        }
        res
    }

    /// Captures a baseline snapshot for `doc_id` if one is not active yet.
    fn ensure_review_baseline(&mut self, doc_id: DocId) {
        let already = self.agent.review.as_ref().is_some_and(|r| r.doc == doc_id);
        if already {
            return;
        }
        if let Some(editor) = self.workspace.doc(doc_id).and_then(|d| d.editor.as_deref()) {
            let baseline = snapshot_baseline(editor.project());
            let baseline_undo_len = Some(editor.undo_len());
            self.agent.review = Some(PendingReview {
                doc: doc_id,
                baseline,
                baseline_undo_len,
                diff: Default::default(),
                auto_applied: false,
            });
        }
    }

    /// Recomputes the semantic + XML diff against the baseline and updates the
    /// canvas diff overlay on `EditorDoc`.
    pub(super) fn refresh_review_diff(&mut self, doc_id: DocId) {
        let Some(review) = self.agent.review.as_mut().filter(|r| r.doc == doc_id) else {
            return;
        };
        if let Some(editor) = self.workspace.editor_mut(doc_id) {
            let diff = diff_project(&review.baseline, editor.project());
            review.diff = diff.clone();
            if diff.is_empty() {
                editor.clear_diff_context();
            } else {
                editor.set_diff_context(
                    Some(diff),
                    review.baseline.clone(),
                    Some("Agent baseline".to_owned()),
                );
            }
        }
    }

    fn maybe_auto_apply(&mut self, ctx: &egui::Context) {
        let Some(doc_id) = self
            .agent
            .review
            .as_ref()
            .filter(|r| !r.diff.is_empty() && !r.auto_applied)
            .map(|r| r.doc)
        else {
            return;
        };
        let has_errors = self
            .workspace
            .doc(doc_id)
            .and_then(|d| d.editor.as_deref())
            .is_some_and(|e| e.problems().iter().any(|p| p.severity == Severity::Error));
        if has_errors {
            self.agent.messages.push(ChatMessage {
                role: MessageRole::System,
                text: "Auto-save skipped because the tree has validation errors. Fix or Accept manually.".into(),
            });
            return;
        }
        let is_remote = self
            .workspace
            .doc(doc_id)
            .and_then(|d| d.kind.path())
            .and_then(|p| self.remote.url_of(p))
            .is_some();
        match self.save_doc_and_upload(ctx, doc_id) {
            Ok(true) => {
                if let Some(review) = &mut self.agent.review
                    && review.doc == doc_id
                {
                    review.auto_applied = true;
                }
                self.agent.messages.push(ChatMessage {
                    role: MessageRole::System,
                    text: if is_remote {
                        "Auto mode: saved and queued upload to the robot.".into()
                    } else {
                        "Auto mode: saved changes to disk.".into()
                    },
                });
            }
            Ok(false) => {
                self.agent.messages.push(ChatMessage {
                    role: MessageRole::System,
                    text: "Auto mode: file has no path yet; use Save As to write it.".into(),
                });
            }
            Err(err) => {
                self.agent.messages.push(ChatMessage {
                    role: MessageRole::Error,
                    text: format!("Auto-save failed: {err}"),
                });
            }
        }
    }

    /// Saves `doc_id` if it has a path, and triggers `after_save` (SSH upload
    /// for remote robot files). Returns `Ok(false)` if the file is untitled.
    fn save_doc_and_upload(&mut self, ctx: &egui::Context, doc_id: DocId) -> Result<bool, String> {
        let dirty_paths = self
            .workspace
            .doc(doc_id)
            .and_then(|d| d.editor.as_deref())
            .map(crate::editor::EditorDoc::unsaved_paths)
            .unwrap_or_default();
        let outcome = self
            .workspace
            .editor_mut(doc_id)
            .ok_or("Document cannot be edited.")?
            .save()?;
        match outcome {
            crate::editor::SaveOutcome::Saved => {
                self.workspace.refresh_editor_views();
                self.after_save(ctx, &dirty_paths);
                Ok(true)
            }
            crate::editor::SaveOutcome::NeedsPath => Ok(false),
        }
    }

    /// Handles actions emitted by [`crate::panels::agent`].
    pub(super) fn handle_agent_action(&mut self, ctx: &egui::Context, action: AgentAction) {
        match action {
            AgentAction::SendPrompt(prompt) => {
                let Some((view_id, doc_id)) = self.target_edit_doc() else {
                    self.notify(
                        ctx,
                        NoticeLevel::Warning,
                        "Open a tree file in Edit mode before messaging the Agent.",
                    );
                    return;
                };
                // Reset any already-auto-applied review so the new turn gets a
                // fresh baseline; keep an unaccepted Manual review so follow-up
                // refinements accumulate into one diff.
                if self
                    .agent
                    .review
                    .as_ref()
                    .is_some_and(|r| r.doc != doc_id || r.auto_applied || r.diff.is_empty())
                {
                    if let Some(old_doc) = self.agent.review.as_ref().map(|r| r.doc)
                        && let Some(ed) = self.workspace.editor_mut(old_doc)
                    {
                        ed.set_diff_overlay(None);
                    }
                    self.agent.review = None;
                }
                self.ensure_review_baseline(doc_id);
                let context_block = self.build_agent_context(view_id, doc_id);
                if let Err(err) = self.agent.start_turn(ctx, doc_id, prompt, context_block) {
                    self.agent.messages.push(ChatMessage {
                        role: MessageRole::Error,
                        text: err.clone(),
                    });
                    self.notify(ctx, NoticeLevel::Error, err);
                }
            }
            AgentAction::Stop => self.agent.stop_turn(),
            AgentAction::ClearChat => self.agent.clear_chat(),
            AgentAction::Accept { save } => {
                let Some(review) = self.agent.review.take() else {
                    return;
                };
                self.sync_diff_overlay(review.doc);
                if save {
                    let is_remote = self
                        .workspace
                        .doc(review.doc)
                        .and_then(|d| d.kind.path())
                        .and_then(|p| self.remote.url_of(p))
                        .is_some();
                    match self.save_doc_and_upload(ctx, review.doc) {
                        Ok(true) => {
                            let msg = if is_remote {
                                "Accepted changes, saved and uploading to the robot."
                            } else {
                                "Accepted changes and saved."
                            };
                            self.agent.messages.push(ChatMessage {
                                role: MessageRole::System,
                                text: msg.into(),
                            });
                            self.notify(ctx, NoticeLevel::Info, msg);
                        }
                        Ok(false) => {
                            self.notify(
                                ctx,
                                NoticeLevel::Info,
                                "Accepted changes. Use File -> Save As to choose a file name.",
                            );
                        }
                        Err(err) => {
                            self.notify(ctx, NoticeLevel::Error, format!("Save failed: {err}"));
                        }
                    }
                } else {
                    self.agent.messages.push(ChatMessage {
                        role: MessageRole::System,
                        text: "Accepted changes in the editor.".into(),
                    });
                }
            }
            AgentAction::Reject => {
                let Some(review) = self.agent.review.take() else {
                    return;
                };
                let res = self
                    .workspace
                    .editor_mut(review.doc)
                    .ok_or_else(|| "Document closed".to_owned())
                    .and_then(|ed| {
                        ed.set_diff_overlay(None);
                        ed.revert_to_baseline(review.baseline_undo_len, &review.baseline)
                    });
                match res {
                    Ok(()) => {
                        self.sync_diff_overlay(review.doc);
                        if review.auto_applied {
                            let _ = self.save_doc_and_upload(ctx, review.doc);
                        }
                        let msg = if review.auto_applied {
                            "Reverted changes and synced baseline."
                        } else {
                            "Rejected agent changes and restored baseline."
                        };
                        self.agent.messages.push(ChatMessage {
                            role: MessageRole::System,
                            text: msg.into(),
                        });
                        self.notify(ctx, NoticeLevel::Info, msg);
                    }
                    Err(err) => {
                        self.notify(ctx, NoticeLevel::Error, format!("Revert failed: {err}"));
                    }
                }
            }
            AgentAction::SetDiffOverlay(show) => {
                if let Some((_, doc_id)) = self.target_edit_doc()
                    && let Some(editor) = self.workspace.editor_mut(doc_id)
                {
                    editor.set_show_diff_overlay(show);
                    self.workspace.refresh_editor_views();
                }
            }
            AgentAction::RestartMcp => {
                if let Err(err) = self.agent.restart_mcp_server(ctx) {
                    self.notify(ctx, NoticeLevel::Error, err);
                }
            }
            AgentAction::StopMcp => {
                self.agent.stop_mcp_server();
            }
            AgentAction::RevealChange {
                file,
                tree_id,
                node,
            } => {
                if let Some((view_id, doc_id)) = self.target_edit_doc() {
                    if let Some(node) = node {
                        self.workspace.reveal_xml(view_id, file, node, true);
                        self.workspace.active_view = Some(view_id);
                    } else if let Some(tid) = tree_id
                        && let Some(idx) = self
                            .workspace
                            .doc(doc_id)
                            .and_then(|d| d.editor.as_deref())
                            .and_then(|e| e.tree_index_in(file, &tid))
                    {
                        self.workspace.set_view_root(view_id, InstanceIndex(idx));
                        self.workspace.active_view = Some(view_id);
                    }
                }
            }
        }
    }

    fn build_agent_context(&self, view_id: ViewId, doc_id: DocId) -> String {
        let mut lines = vec!["Current FastTick context:".to_owned()];
        if let Some(doc) = self.workspace.doc(doc_id) {
            lines.push(format!("- Document: {}", doc.title));
            if let Some(url) = doc.kind.path().and_then(|p| self.remote.url_of(p)) {
                lines.push(format!("- Target: Robot over SSH ({url})"));
            } else if let Some(path) = doc.kind.path()
                && !path.as_os_str().is_empty()
            {
                lines.push(format!("- Target: Local file ({})", path.display()));
            }
        }
        if let Some(file) = crate::edit_ops::view_file(&self.workspace, view_id)
            && let Some(editor) = self.workspace.doc(doc_id).and_then(|d| d.editor.as_deref())
        {
            lines.push(format!(
                "- Active file: {} (file_id={})",
                editor.file_name(file),
                file.0
            ));
            if let Some(view) = self.workspace.view(view_id)
                && let Some(tid) = editor.tree_id(view.root_instance.0)
            {
                lines.push(format!("- Active tree: {tid}"));
            }
        }
        let selected = crate::edit_ops::selected_nodes(&self.workspace, view_id);
        if !selected.is_empty() {
            let ids: Vec<String> = selected.iter().map(|n| n.index().to_string()).collect();
            lines.push(format!("- Selected node_ids: [{}]", ids.join(", ")));
        }
        lines.push(format!(
            "- Approval mode: {}",
            self.agent.approval_mode.label()
        ));
        lines.join("\n")
    }
}
