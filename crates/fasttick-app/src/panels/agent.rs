//! Optional right-side Agent panel: natural-language instructions to a local
//! CLI agent (Claude Code / Codex) or external MCP client, with live visual
//! tree diff review, clickable semantic changes, unified XML diff, and
//! Manual approve / Auto save & robot-upload controls.

use egui::{Color32, RichText, Ui};
use fasttick_core::diff::{DiffLine, NodeDiffKind, format_unified_diff};

use super::PanelContext;
use crate::actions::{AgentAction, AppAction};
use crate::agent::{AgentCli, AgentSubTab, ApprovalMode, MessageRole};
use crate::canvas::paint::diff_color;
use crate::documents::DocKind;

/// Draws the right-side Agent panel.
pub fn show(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let active_edit = super::active_edit(cx.workspace, cx.mode);
    let Some((view_id, editor, _file)) = active_edit else {
        super::empty(
            ui,
            "Open a local tree file or a file from a robot in Edit mode to use the Agent.",
        );
        return;
    };
    let doc_id = cx.workspace.view(view_id).map(|v| v.doc);
    let doc_title = doc_id
        .and_then(|d| cx.workspace.doc(d))
        .map(|d| d.title.clone())
        .unwrap_or_default();
    let remote_url = doc_id
        .and_then(|d| cx.workspace.doc(d))
        .and_then(|d| match &d.kind {
            DocKind::TreeFile { path } => cx.remote_url.clone().or_else(|| {
                let _ = path;
                None
            }),
            _ => None,
        });
    let show_overlay = editor.show_diff_overlay();
    let is_remote = remote_url.is_some();

    // Target badge (Robot SSH vs Local file).
    ui.horizontal_wrapped(|ui| {
        if let Some(url) = &remote_url {
            ui.label(RichText::new("Robot").strong().color(cx.palette.accent));
            ui.label(RichText::new(url).small().monospace().weak());
        } else {
            ui.label(RichText::new("Local").strong());
            ui.label(RichText::new(&doc_title).small().weak());
        }
    });

    // CLI backend + Approval mode controls.
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_id_salt("agent_cli_select")
            .selected_text(cx.agent.cli.label())
            .width(115.0)
            .show_ui(ui, |ui| {
                for cli in AgentCli::ALL {
                    let avail = cx.agent.is_cli_available(cli);
                    let label = if avail {
                        cli.label().to_owned()
                    } else {
                        format!("{} (not found)", cli.label())
                    };
                    ui.selectable_value(&mut cx.agent.cli, cli, label);
                }
            });

        egui::ComboBox::from_id_salt("agent_approval_mode")
            .selected_text(cx.agent.approval_mode.label())
            .width(125.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut cx.agent.approval_mode,
                    ApprovalMode::Manual,
                    ApprovalMode::Manual.label(),
                )
                .on_hover_text(
                    "Review the visual diff first, then click Accept & Save / Accept & Upload.",
                );
                ui.selectable_value(
                    &mut cx.agent.approval_mode,
                    ApprovalMode::Auto,
                    ApprovalMode::Auto.label(),
                )
                .on_hover_text(
                    "Save (and upload to the robot) automatically when the agent finishes \
                     without errors; you can still inspect the diff and Revert.",
                );
            });
    });

    if !cx.agent.is_cli_available(cx.agent.cli) {
        ui.label(
            RichText::new(format!(
                "`{}` was not found on PATH. Install it or connect an external MCP client below.",
                cx.agent.cli.binary()
            ))
            .small()
            .color(ui.visuals().warn_fg_color),
        );
    }

    // Collapsible MCP server info (for external / over-the-network agents).
    egui::CollapsingHeader::new(RichText::new("MCP server (local & network)").small())
        .id_salt("agent_mcp_section")
        .default_open(false)
        .show(ui, |ui| {
            let running = cx.agent.mcp_url().is_some();
            ui.horizontal_wrapped(|ui| {
                crate::widgets::status_dot(
                    ui,
                    if running {
                        cx.palette.success
                    } else {
                        cx.palette.skipped
                    },
                );
                if let Some(url) = cx.agent.mcp_url() {
                    ui.label(RichText::new(url).small().monospace());
                } else {
                    ui.label(
                        RichText::new("Stopped (starts automatically on send)")
                            .small()
                            .weak(),
                    );
                }
            });
            let mut allow_net = cx.agent.allow_network;
            if ui
                .checkbox(&mut allow_net, "Listen on all network interfaces (0.0.0.0)")
                .on_hover_text(
                    "Allow remote agents over the network (protected by Bearer token). \
                     Leave unchecked for localhost only.",
                )
                .changed()
            {
                cx.agent.allow_network = allow_net;
                if running {
                    cx.actions.push(AppAction::Agent(AgentAction::RestartMcp));
                }
            }
            ui.horizontal(|ui| {
                if running {
                    if ui.small_button("Stop").clicked() {
                        cx.actions.push(AppAction::Agent(AgentAction::StopMcp));
                    }
                    if ui
                        .small_button("Copy MCP config")
                        .on_hover_text(
                            "Copy JSON config (URL + Bearer token) for external MCP clients",
                        )
                        .clicked()
                        && let Some(snippet) = cx.agent.mcp_config_snippet()
                    {
                        ui.ctx().copy_text(snippet);
                    }
                } else if ui.small_button("Start server").clicked() {
                    cx.actions.push(AppAction::Agent(AgentAction::RestartMcp));
                }
            });
            if let Some(err) = &cx.agent.mcp_error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
        });

    // Pending diff review banner.
    let review_for_doc = cx
        .agent
        .review
        .as_ref()
        .filter(|r| Some(r.doc) == doc_id && !r.diff.is_empty());
    let change_count = review_for_doc.map_or(0, |r| r.diff.items.len());

    if let Some(review) = review_for_doc {
        let (added, modified, moved, removed) = review.diff.counts();
        let auto_applied = review.auto_applied;
        ui.add_space(4.0);
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(if auto_applied {
                            if is_remote {
                                "Applied & uploaded"
                            } else {
                                "Applied & saved"
                            }
                        } else {
                            "Pending changes"
                        })
                        .strong(),
                    );
                    if added > 0 {
                        ui.label(
                            RichText::new(format!("+{added}"))
                                .strong()
                                .color(diff_color(NodeDiffKind::Added, cx.palette)),
                        );
                    }
                    if modified > 0 {
                        ui.label(
                            RichText::new(format!("~{modified}"))
                                .strong()
                                .color(diff_color(NodeDiffKind::Modified, cx.palette)),
                        );
                    }
                    if moved > 0 {
                        ui.label(
                            RichText::new(format!("->{moved}"))
                                .strong()
                                .color(diff_color(NodeDiffKind::Moved, cx.palette)),
                        );
                    }
                    if removed > 0 {
                        ui.label(
                            RichText::new(format!("-{removed}"))
                                .strong()
                                .color(diff_color(NodeDiffKind::Removed, cx.palette)),
                        );
                    }
                });
                let mut overlay = show_overlay;
                if ui.checkbox(&mut overlay, "Show diff on canvas").changed() {
                    cx.actions
                        .push(AppAction::Agent(AgentAction::SetDiffOverlay(overlay)));
                }
                ui.horizontal_wrapped(|ui| {
                    if auto_applied {
                        if ui.button("Dismiss diff").clicked() {
                            cx.actions
                                .push(AppAction::Agent(AgentAction::Accept { save: false }));
                        }
                        let revert_label = if is_remote {
                            "Revert & Upload"
                        } else {
                            "Revert"
                        };
                        if ui.button(revert_label).clicked() {
                            cx.actions.push(AppAction::Agent(AgentAction::Reject));
                        }
                    } else {
                        let primary = if is_remote {
                            "Accept & Upload"
                        } else {
                            "Accept & Save"
                        };
                        if ui
                            .button(RichText::new(primary).strong())
                            .on_hover_text(if is_remote {
                                "Accept the changes, save locally and upload to the robot over SSH"
                            } else {
                                "Accept the changes and save the file to disk"
                            })
                            .clicked()
                        {
                            cx.actions
                                .push(AppAction::Agent(AgentAction::Accept { save: true }));
                        }
                        if ui
                            .button("Keep unsaved")
                            .on_hover_text("Keep the changes in the editor without saving yet")
                            .clicked()
                        {
                            cx.actions
                                .push(AppAction::Agent(AgentAction::Accept { save: false }));
                        }
                        if ui
                            .button("Reject")
                            .on_hover_text("Discard the agent's changes and restore the baseline")
                            .clicked()
                        {
                            cx.actions.push(AppAction::Agent(AgentAction::Reject));
                        }
                    }
                });
            });
    }

    // Sub-tabs: Chat | Changes | XML Diff.
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.selectable_value(&mut cx.agent.sub_tab, AgentSubTab::Chat, "Chat");
        let changes_label = if change_count > 0 {
            format!("Changes ({change_count})")
        } else {
            "Changes".to_owned()
        };
        ui.selectable_value(&mut cx.agent.sub_tab, AgentSubTab::Changes, changes_label);
        ui.selectable_value(&mut cx.agent.sub_tab, AgentSubTab::XmlDiff, "XML Diff");
    });
    ui.separator();

    match cx.agent.sub_tab {
        AgentSubTab::Chat => show_chat_tab(ui, cx),
        AgentSubTab::Changes => show_changes_tab(ui, cx, doc_id),
        AgentSubTab::XmlDiff => show_xml_diff_tab(ui, cx, doc_id),
    }
}

fn show_chat_tab(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let running = cx.agent.is_running();
    let input_height = 84.0;
    let scroll_height = (ui.available_height() - input_height).max(80.0);

    egui::ScrollArea::vertical()
        .id_salt("agent_chat_scroll")
        .max_height(scroll_height)
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if cx.agent.messages.is_empty() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Give an instruction to edit this tree (local or on the robot). \
                         Changes appear live on the canvas with a visual diff.",
                    )
                    .small()
                    .weak(),
                );
            }
            for msg in &cx.agent.messages {
                match msg.role {
                    MessageRole::User => {
                        egui::Frame::group(ui.style())
                            .fill(cx.palette.accent.gamma_multiply(0.10))
                            .inner_margin(egui::Margin::same(6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new("You").small().strong());
                                ui.label(&msg.text);
                            });
                    }
                    MessageRole::Assistant => {
                        egui::Frame::group(ui.style())
                            .inner_margin(egui::Margin::same(6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(cx.agent.cli.label())
                                        .small()
                                        .strong()
                                        .color(cx.palette.accent),
                                );
                                ui.label(&msg.text);
                            });
                    }
                    MessageRole::Tool => {
                        ui.label(RichText::new(&msg.text).small().monospace().weak());
                    }
                    MessageRole::System => {
                        ui.label(RichText::new(&msg.text).small().italics().weak());
                    }
                    MessageRole::Error => {
                        ui.colored_label(ui.visuals().error_fg_color, &msg.text);
                    }
                }
                ui.add_space(4.0);
            }
            if running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Agent is working…").small().weak());
                });
            }
        });

    ui.separator();
    let response = ui.add_enabled(
        !running,
        egui::TextEdit::multiline(&mut cx.agent.prompt_input)
            .id_salt("agent_prompt_input")
            .hint_text("Ask the agent to edit this tree… (Ctrl+Enter to send)")
            .desired_rows(2)
            .desired_width(ui.available_width()),
    );
    let ctrl_enter = response.has_focus()
        && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
    let can_send = !running && !cx.agent.prompt_input.trim().is_empty();
    let mut trigger_send = ctrl_enter && can_send;

    ui.horizontal(|ui| {
        if running {
            if ui.button("Stop").clicked() {
                cx.actions.push(AppAction::Agent(AgentAction::Stop));
            }
        } else if ui
            .add_enabled(can_send, egui::Button::new(RichText::new("Send").strong()))
            .clicked()
        {
            trigger_send = true;
        }
        if !cx.agent.messages.is_empty() && !running && ui.small_button("New chat").clicked() {
            cx.actions.push(AppAction::Agent(AgentAction::ClearChat));
        }
    });

    if trigger_send {
        let prompt = std::mem::take(&mut cx.agent.prompt_input);
        cx.actions.push(AppAction::Agent(AgentAction::SendPrompt(
            prompt.trim().to_owned(),
        )));
    }
}

fn show_changes_tab(
    ui: &mut Ui,
    cx: &mut PanelContext<'_>,
    doc_id: Option<crate::documents::DocId>,
) {
    let Some(review) = cx
        .agent
        .review
        .as_ref()
        .filter(|r| Some(r.doc) == doc_id && !r.diff.is_empty())
    else {
        super::empty(ui, "No pending semantic changes.");
        return;
    };
    egui::ScrollArea::vertical()
        .id_salt("agent_changes_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in &review.diff.items {
                let color = diff_color(item.kind, cx.palette);
                let tag = match item.kind {
                    NodeDiffKind::Added => "+",
                    NodeDiffKind::Modified => "~",
                    NodeDiffKind::Moved => "→",
                    NodeDiffKind::MovedAndModified => "~→",
                    NodeDiffKind::Removed => "−",
                };
                egui::Frame::group(ui.style())
                    .inner_margin(egui::Margin::same(5))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let header = ui.horizontal(|ui| {
                            ui.label(RichText::new(tag).strong().monospace().color(color));
                            let btn = ui.add(
                                egui::Button::new(RichText::new(&item.summary).strong())
                                    .frame(false)
                                    .truncate(),
                            );
                            btn.clicked()
                        });
                        if let Some(tree_id) = &item.tree_id {
                            ui.label(
                                RichText::new(format!("{}  ·  {}", item.file_name, tree_id))
                                    .small()
                                    .weak(),
                            );
                        }
                        for detail in &item.details {
                            ui.label(RichText::new(detail).small().monospace());
                        }
                        if header.inner {
                            cx.actions.push(AppAction::Agent(AgentAction::RevealChange {
                                file: item.file,
                                tree_id: item.tree_id.clone(),
                                node: item.node,
                            }));
                        }
                    });
                ui.add_space(4.0);
            }
        });
}

fn show_xml_diff_tab(
    ui: &mut Ui,
    cx: &mut PanelContext<'_>,
    doc_id: Option<crate::documents::DocId>,
) {
    let Some(review) = cx
        .agent
        .review
        .as_ref()
        .filter(|r| Some(r.doc) == doc_id && !r.diff.is_empty())
    else {
        super::empty(ui, "No pending XML diff.");
        return;
    };
    if ui.small_button("Copy unified diff").clicked() {
        let mut all = String::new();
        for f in &review.diff.files {
            all.push_str(&format_unified_diff(&f.file_name, &f.xml_hunks));
        }
        ui.ctx().copy_text(all);
    }
    ui.add_space(4.0);
    egui::ScrollArea::both()
        .id_salt("agent_xml_diff_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for file in &review.diff.files {
                ui.label(RichText::new(&file.file_name).strong());
                for hunk in &file.xml_hunks {
                    ui.label(
                        RichText::new(format!(
                            "@@ -{},{} +{},{} @@",
                            hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
                        ))
                        .small()
                        .monospace()
                        .color(cx.palette.accent),
                    );
                    for line in &hunk.lines {
                        let (prefix, text, bg, fg) = match line {
                            DiffLine::Context(t) => (
                                " ",
                                t.as_str(),
                                Color32::TRANSPARENT,
                                ui.visuals().text_color(),
                            ),
                            DiffLine::Added(t) => (
                                "+",
                                t.as_str(),
                                cx.palette.success.gamma_multiply(0.16),
                                cx.palette.success,
                            ),
                            DiffLine::Removed(t) => (
                                "-",
                                t.as_str(),
                                cx.palette.failure.gamma_multiply(0.16),
                                cx.palette.failure,
                            ),
                        };
                        egui::Frame::NONE
                            .fill(bg)
                            .inner_margin(egui::Margin::symmetric(4, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{prefix}{text}"))
                                        .small()
                                        .monospace()
                                        .color(fg),
                                );
                            });
                    }
                    ui.add_space(4.0);
                }
            }
        });
}
