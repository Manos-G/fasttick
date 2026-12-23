//! VS Code–style Source Control, Git Graph, and Visual Tree Diff panel.
//!
//! Styled after VS Code's Source Control sidebar, Git Graph extension, and
//! Diff Editor — supporting both local repositories and robot repositories
//! over SSH, with live BehaviorTree semantic diffs rendered on the canvas.

use egui::epaint::{CubicBezierShape, PathStroke};
use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};
use fasttick_core::diff::{DiffLine, NodeDiffKind, format_unified_diff};

use super::PanelContext;
use crate::actions::{AppAction, GitAction};
use crate::canvas::paint::diff_color;
use crate::git::graph::compact_relative_date;
use crate::git::{
    CommitDetail, CommitNode, GitCompareMode, GitConfirm, GitFileChange, GitSubTab, GraphRow,
    RefBadge, RefKind, RepoSnapshot,
};

/// VS Code Git Graph–inspired lane palette (vibrant, high-contrast in both themes).
const LANE_COLORS_DARK: [Color32; 8] = [
    Color32::from_rgb(0x00, 0x85, 0xD9), // VS Code blue
    Color32::from_rgb(0xD9, 0x00, 0x8F), // magenta
    Color32::from_rgb(0x00, 0xAA, 0x00), // green
    Color32::from_rgb(0xE8, 0x91, 0x2D), // amber
    Color32::from_rgb(0xA3, 0x4E, 0xFF), // violet
    Color32::from_rgb(0x00, 0xB8, 0xB8), // teal
    Color32::from_rgb(0xE0, 0x4F, 0x5F), // coral
    Color32::from_rgb(0x8C, 0xC6, 0x3F), // lime
];

const LANE_COLORS_LIGHT: [Color32; 8] = [
    Color32::from_rgb(0x00, 0x6A, 0xB1), // VS Code blue
    Color32::from_rgb(0xB8, 0x1D, 0x7A), // magenta
    Color32::from_rgb(0x1E, 0x7E, 0x34), // green
    Color32::from_rgb(0xC2, 0x6A, 0x00), // amber
    Color32::from_rgb(0x6F, 0x42, 0xC1), // purple
    Color32::from_rgb(0x0E, 0x7C, 0x7B), // teal
    Color32::from_rgb(0xC7, 0x2E, 0x39), // crimson
    Color32::from_rgb(0x4D, 0x7C, 0x0F), // olive
];

fn lane_color(index: usize, dark: bool) -> Color32 {
    if dark {
        LANE_COLORS_DARK[index % LANE_COLORS_DARK.len()]
    } else {
        LANE_COLORS_LIGHT[index % LANE_COLORS_LIGHT.len()]
    }
}

/// Authentic VS Code Git file-decoration colors.
fn vscode_git_color(code: char, dark: bool) -> Color32 {
    if dark {
        match code {
            'M' => Color32::from_rgb(0xE2, 0xC0, 0x8D),
            'A' | '?' | 'R' | 'C' => Color32::from_rgb(0x73, 0xC9, 0x91),
            'D' => Color32::from_rgb(0xC7, 0x4E, 0x39),
            'U' => Color32::from_rgb(0xE4, 0x67, 0x6B),
            _ => Color32::from_rgb(0x9C, 0xDC, 0xFE),
        }
    } else {
        match code {
            'M' => Color32::from_rgb(0x89, 0x55, 0x03),
            'A' | '?' | 'R' | 'C' => Color32::from_rgb(0x00, 0x71, 0x00),
            'D' => Color32::from_rgb(0xAD, 0x07, 0x07),
            'U' => Color32::from_rgb(0xB5, 0x1A, 0x1A),
            _ => Color32::from_rgb(0x00, 0x6A, 0xB1),
        }
    }
}

fn display_status_char(code: char) -> &'static str {
    match code {
        '?' => "U",
        'M' => "M",
        'A' => "A",
        'D' => "D",
        'R' => "R",
        'C' => "C",
        'U' => "!",
        _ => "~",
    }
}

/// Paints a tiny crisp VS Code–style Codicon `git-branch` fork icon (zero font dependency).
fn paint_branch_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let cx_l = rect.left() + rect.width() * 0.28;
    let cx_r = rect.left() + rect.width() * 0.76;
    let top = rect.top() + rect.height() * 0.22;
    let bot = rect.bottom() - rect.height() * 0.22;
    let mid = rect.center().y + 0.5;
    let stroke = Stroke::new(1.2, color);
    painter.line_segment([pos2(cx_l, top), pos2(cx_l, bot)], stroke);
    painter.line_segment([pos2(cx_r, top), pos2(cx_r, mid)], stroke);
    painter.line_segment([pos2(cx_r, mid), pos2(cx_l, bot - 1.5)], stroke);
    painter.circle_filled(pos2(cx_l, top), 1.4, color);
    painter.circle_filled(pos2(cx_r, top), 1.4, color);
    painter.circle_filled(pos2(cx_l, bot), 1.4, color);
}

/// Paints a crisp tiny copy-sheets vector icon (two overlapping rectangles).
fn paint_copy_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = Stroke::new(1.1, color);
    let back = Rect::from_min_size(pos2(rect.left() + 4.0, rect.top() + 3.0), vec2(7.0, 8.5));
    let front = Rect::from_min_size(pos2(rect.left() + 6.5, rect.top() + 5.5), vec2(7.0, 8.5));
    painter.rect_stroke(back, CornerRadius::same(1), s, egui::StrokeKind::Inside);
    painter.rect_filled(front, CornerRadius::same(1), color.gamma_multiply(0.15));
    painter.rect_stroke(front, CornerRadius::same(1), s, egui::StrokeKind::Inside);
}

/// Paints a crisp tiny expand-diagonal vector icon (two opposing corner arrows).
fn paint_expand_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = Stroke::new(1.2, color);
    let a = pos2(rect.left() + 4.5, rect.bottom() - 4.5);
    let b = pos2(rect.right() - 4.5, rect.top() + 4.5);
    painter.line_segment([a, b], s);
    painter.line_segment([b, pos2(b.x - 4.0, b.y)], s);
    painter.line_segment([b, pos2(b.x, b.y + 4.0)], s);
    painter.line_segment([a, pos2(a.x + 4.0, a.y)], s);
    painter.line_segment([a, pos2(a.x, a.y - 4.0)], s);
}

/// Flat VS Code–style vector icon button (`20×20`, zero missing-glyph risk).
fn flat_vector_button(
    ui: &mut Ui,
    tooltip: &str,
    enabled: bool,
    paint: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
    if resp.hovered() && enabled {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(4),
            ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.7),
        );
    }
    let col = if !enabled {
        ui.visuals().weak_text_color().gamma_multiply(0.5)
    } else if resp.hovered() {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().text_color()
    };
    paint(ui.painter(), rect, col);
    resp.on_hover_text(tooltip)
}

/// Flat VS Code–style hover icon button (`22×20` hit area, no resting border).
fn flat_icon_button(ui: &mut Ui, text: &str, tooltip: &str, enabled: bool) -> egui::Response {
    let resp = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(12.5))
            .frame(false)
            .min_size(vec2(20.0, 20.0)),
    );
    if resp.hovered() && enabled {
        ui.painter().rect_filled(
            resp.rect.expand(1.0),
            CornerRadius::same(4),
            ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.7),
        );
        // Re-paint label cleanly over the subtle hover pill.
        let galley = ui.painter().layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(12.5),
            ui.visuals().strong_text_color(),
        );
        ui.painter().galley(
            resp.rect.center() - galley.size() * 0.5,
            galley,
            ui.visuals().strong_text_color(),
        );
    }
    resp.on_hover_text(tooltip)
}

/// Small VS Code circular count badge pill (e.g. `(2)` on section headers).
fn count_badge(ui: &mut Ui, count: usize, accent: bool, palette: &crate::theme::CanvasPalette) {
    let dark = ui.visuals().dark_mode;
    let (bg, fg) = if accent {
        (palette.accent, Color32::WHITE)
    } else if dark {
        (Color32::from_gray(68), Color32::from_gray(225))
    } else {
        (Color32::from_gray(218), Color32::from_gray(55))
    };
    let text = count.to_string();
    let galley = ui
        .painter()
        .layout_no_wrap(text, egui::FontId::proportional(10.0), fg);
    let w = (galley.size().x + 9.0).max(16.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 15.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
}

/// Paints a crisp tiny VS Code–style file-type badge (`<>` for XML, `{}` for `.ftproj`, doc for other).
fn paint_file_icon(painter: &egui::Painter, rect: Rect, path: &str, dark: bool) {
    let lower = path.to_ascii_lowercase();
    let (glyph, color) = if lower.ends_with(".xml") {
        (
            "<>",
            if dark {
                Color32::from_rgb(0xE3, 0x79, 0x33)
            } else {
                Color32::from_rgb(0xC2, 0x59, 0x14)
            },
        )
    } else if lower.ends_with(".ftproj") || lower.ends_with(".json") {
        (
            "{}",
            if dark {
                Color32::from_rgb(0xCB, 0xCB, 0x41)
            } else {
                Color32::from_rgb(0x8A, 0x73, 0x00)
            },
        )
    } else if lower.ends_with(".md") {
        (
            "M↓",
            if dark {
                Color32::from_rgb(0x51, 0x9A, 0xBA)
            } else {
                Color32::from_rgb(0x1D, 0x6F, 0xB8)
            },
        )
    } else {
        (
            "▪",
            if dark {
                Color32::from_gray(160)
            } else {
                Color32::from_gray(115)
            },
        )
    };
    let galley = painter.layout_no_wrap(glyph.to_owned(), egui::FontId::monospace(9.5), color);
    painter.galley(rect.center() - galley.size() * 0.5, galley, color);
}

/// Draws the Git Source Control & Git Graph panel.
pub fn show(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let active_edit = super::active_edit(cx.workspace, cx.mode);
    let Some((_view_id, _editor, _file)) = active_edit else {
        super::empty(
            ui,
            "Open a local tree file or a file from a robot in Edit mode to use Source Control.",
        );
        return;
    };

    // Compact VS Code header bar: branch + right-aligned icon toolbar.
    show_header(ui, cx);

    if let Some(msg) = &cx.git.not_a_repo {
        ui.add_space(10.0);
        ui.label(RichText::new(msg).weak());
        ui.add_space(6.0);
        if ui.button("Refresh").clicked() {
            cx.actions.push(AppAction::Git(GitAction::Refresh));
        }
        return;
    }

    if cx.git.repo.is_none() {
        ui.add_space(10.0);
        if cx.git.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(&cx.git.busy_label).small().weak());
            });
        } else {
            ui.label(RichText::new("No Git repository loaded yet.").weak());
            if ui.button("Refresh").clicked() {
                cx.actions.push(AppAction::Git(GitAction::Refresh));
            }
        }
        if let Some(err) = &cx.git.last_error {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        return;
    }

    // Inline confirmation banner (Discard / Robot Push / Robot Pull).
    show_confirm_bar(ui, cx);

    // Inline new-branch creation prompt.
    show_new_branch_bar(ui, cx);

    // Single-line VS Code underline tab bar (`Changes` | `Graph` | `Diff` + Canvas Diff pill).
    show_underline_tabs(ui, cx);

    // Thin progress/error/status strip (only shown when active).
    if cx.git.busy {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(&cx.git.busy_label).small().weak());
        });
        ui.add_space(2.0);
    } else if let Some(err) = cx.git.last_error.clone() {
        egui::Frame::NONE
            .fill(ui.visuals().error_fg_color.gamma_multiply(0.12))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(err)
                            .small()
                            .color(ui.visuals().error_fg_color),
                    );
                    if ui.small_button("×").clicked() {
                        cx.git.last_error = None;
                    }
                });
            });
        ui.add_space(2.0);
    }

    match cx.git.sub_tab {
        GitSubTab::Changes => show_source_control_tab(ui, cx),
        GitSubTab::Graph => show_graph_tab(ui, cx),
        GitSubTab::TreeDiff | GitSubTab::XmlDiff => show_diff_tab(ui, cx),
    }
}

/// Compact single-line VS Code sidebar header: `SOURCE CONTROL` + branch switcher + flat icon actions.
fn show_header(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let busy = cx.git.busy;
    let is_remote = cx.git.is_remote;
    let repo_clone = cx.git.repo.clone();

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;

        if is_remote {
            egui::Frame::NONE
                .fill(cx.palette.accent.gamma_multiply(0.18))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(5, 1))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("SSH")
                            .size(10.0)
                            .strong()
                            .color(cx.palette.accent),
                    );
                });
        }

        if let Some(repo) = &repo_clone {
            // Tiny vector git-branch icon + compact branch switcher.
            let (icon_rect, _) = ui.allocate_exact_size(vec2(12.0, 16.0), Sense::hover());
            paint_branch_icon(ui.painter(), icon_rect, ui.visuals().text_color());
            egui::ComboBox::from_id_salt("git_branch_switcher")
                .selected_text(RichText::new(&repo.branch).size(12.0).strong())
                .width(122.0)
                .show_ui(ui, |ui| {
                    if ui.button("+ Create new branch…").clicked() {
                        cx.git.show_new_branch = true;
                        cx.git.new_branch_base = None;
                        cx.git.new_branch_name.clear();
                        ui.close();
                    }
                    ui.separator();
                    ui.label(RichText::new("Local branches").small().weak());
                    for br in repo.branches.iter().filter(|b| !b.is_remote) {
                        let label = if br.is_current {
                            format!("✓ {}", br.name)
                        } else {
                            br.name.clone()
                        };
                        if ui
                            .selectable_label(br.is_current, label)
                            .on_hover_text(format!("Checkout {} ({})", br.name, br.tip))
                            .clicked()
                            && !br.is_current
                        {
                            cx.actions
                                .push(AppAction::Git(GitAction::Checkout(br.name.clone())));
                            ui.close();
                        }
                    }
                    let remotes: Vec<_> = repo.branches.iter().filter(|b| b.is_remote).collect();
                    if !remotes.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("Remote branches").small().weak());
                        for br in remotes {
                            if ui
                                .selectable_label(false, &br.name)
                                .on_hover_text(format!("Checkout {} ({})", br.name, br.tip))
                                .clicked()
                            {
                                cx.actions
                                    .push(AppAction::Git(GitAction::Checkout(br.name.clone())));
                                ui.close();
                            }
                        }
                    }
                });

            if repo.ahead > 0 || repo.behind > 0 {
                ui.label(
                    RichText::new(format!("↑{} ↓{}", repo.ahead, repo.behind))
                        .size(11.0)
                        .monospace()
                        .weak(),
                );
            }
        } else {
            ui.label(RichText::new("SOURCE CONTROL").size(11.0).strong().weak());
        }

        // Right-aligned flat VS Code toolbar icons: `···`, Push, Pull, Refresh.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;

            ui.menu_button(RichText::new("···").size(13.0).strong(), |ui| {
                ui.set_min_width(165.0);
                if ui.add_enabled(!busy, egui::Button::new("Fetch")).clicked() {
                    cx.actions.push(AppAction::Git(GitAction::Fetch));
                    ui.close();
                }
                if ui.add_enabled(!busy, egui::Button::new("Pull")).clicked() {
                    if is_remote {
                        cx.git.confirm = Some(GitConfirm::PullRemote);
                    } else {
                        cx.actions.push(AppAction::Git(GitAction::Pull));
                    }
                    ui.close();
                }
                if ui.add_enabled(!busy, egui::Button::new("Push")).clicked() {
                    if is_remote {
                        cx.git.confirm = Some(GitConfirm::PushRemote);
                    } else {
                        cx.actions.push(AppAction::Git(GitAction::Push));
                    }
                    ui.close();
                }
                ui.separator();
                if ui.button("Create Branch…").clicked() {
                    cx.git.show_new_branch = true;
                    cx.git.new_branch_base = None;
                    cx.git.new_branch_name.clear();
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(!busy, egui::Button::new("Stage All Changes"))
                    .clicked()
                {
                    cx.actions.push(AppAction::Git(GitAction::StageAll));
                    ui.close();
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Unstage All Changes"))
                    .clicked()
                {
                    cx.actions.push(AppAction::Git(GitAction::UnstageAll));
                    ui.close();
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Discard All Changes…"))
                    .clicked()
                {
                    cx.git.confirm = Some(GitConfirm::DiscardAll);
                    ui.close();
                }
            })
            .response
            .on_hover_text("More Git Actions…");

            if flat_icon_button(ui, "↻", "Refresh", !busy).clicked() {
                cx.actions.push(AppAction::Git(GitAction::Refresh));
            }
            if flat_icon_button(ui, "↑", "Push", !busy).clicked() {
                if is_remote {
                    cx.git.confirm = Some(GitConfirm::PushRemote);
                } else {
                    cx.actions.push(AppAction::Git(GitAction::Push));
                }
            }
            if flat_icon_button(ui, "↓", "Pull", !busy).clicked() {
                if is_remote {
                    cx.git.confirm = Some(GitConfirm::PullRemote);
                } else {
                    cx.actions.push(AppAction::Git(GitAction::Pull));
                }
            }
        });
    });
}

/// Clean single-line VS Code underline tab strip: `Changes` | `Graph` | `Diff` + Canvas Diff pill.
fn show_underline_tabs(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let change_count = cx.git.total_changes();
    let diff_count = cx.git.diff.items.len();
    let is_diff_tab = matches!(cx.git.sub_tab, GitSubTab::TreeDiff | GitSubTab::XmlDiff);

    ui.add_space(3.0);
    let tab_bar_resp = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;

        let draw_tab = |ui: &mut Ui, label: &str, badge: usize, active: bool| -> bool {
            let color = if active {
                ui.visuals().strong_text_color()
            } else {
                ui.visuals().weak_text_color()
            };
            let resp = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let btn = ui.add(
                    egui::Button::new(RichText::new(label).size(12.0).color(color))
                        .frame(false)
                        .min_size(vec2(0.0, 22.0)),
                );
                if badge > 0 {
                    count_badge(ui, badge, active, cx.palette);
                }
                btn
            });
            let clicked = resp.inner.clicked() || resp.response.clicked();
            if active {
                let r = resp.response.rect;
                ui.painter().line_segment(
                    [
                        pos2(r.left(), r.bottom() + 1.0),
                        pos2(r.right(), r.bottom() + 1.0),
                    ],
                    Stroke::new(2.0, cx.palette.accent),
                );
            }
            clicked
        };

        if draw_tab(
            ui,
            "Changes",
            change_count,
            cx.git.sub_tab == GitSubTab::Changes,
        ) {
            cx.git.sub_tab = GitSubTab::Changes;
        }
        if draw_tab(ui, "Graph", 0, cx.git.sub_tab == GitSubTab::Graph) {
            cx.git.sub_tab = GitSubTab::Graph;
        }
        if draw_tab(ui, "Diff", diff_count, is_diff_tab) && !is_diff_tab {
            cx.git.sub_tab = if diff_count > 0 {
                GitSubTab::TreeDiff
            } else {
                GitSubTab::XmlDiff
            };
        }

        // Right-aligned compact Canvas Diff toggle pill (live overlay switch).
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let on = cx.git.diff_on_canvas;
            let dot_col = if on {
                cx.palette.accent
            } else {
                ui.visuals().weak_text_color()
            };
            let text_col = if on {
                cx.palette.accent
            } else {
                ui.visuals().weak_text_color()
            };
            let bg = if on {
                cx.palette.accent.gamma_multiply(0.14)
            } else {
                Color32::TRANSPARENT
            };
            let btn = egui::Button::new(
                RichText::new(if on { "● Canvas" } else { "○ Canvas" })
                    .size(11.0)
                    .color(text_col),
            )
            .fill(bg)
            .stroke(Stroke::new(
                1.0,
                if on {
                    dot_col.gamma_multiply(0.45)
                } else {
                    ui.visuals().widgets.noninteractive.bg_stroke.color
                },
            ))
            .corner_radius(CornerRadius::same(10));
            if ui
                .add(btn)
                .on_hover_text(format!(
                    "Toggle live Git diff overlay on the tree canvas ({})",
                    cx.git.compare_mode.label()
                ))
                .clicked()
            {
                cx.actions
                    .push(AppAction::Git(GitAction::SetDiffOnCanvas(!on)));
            }
        });
    });

    // Subtle VS Code 1px horizontal divider right beneath the underline tab strip.
    let rect = tab_bar_resp.response.rect;
    ui.painter().line_segment(
        [
            pos2(rect.left(), rect.bottom() + 1.5),
            pos2(rect.right(), rect.bottom() + 1.5),
        ],
        Stroke::new(
            1.0,
            ui.visuals()
                .widgets
                .noninteractive
                .bg_stroke
                .color
                .gamma_multiply(0.6),
        ),
    );
    ui.add_space(6.0);
}

fn show_confirm_bar(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let Some(confirm) = cx.git.confirm.clone() else {
        return;
    };
    ui.add_space(4.0);
    egui::Frame::NONE
        .fill(ui.visuals().error_fg_color.gamma_multiply(0.10))
        .stroke(Stroke::new(
            1.0,
            ui.visuals().error_fg_color.gamma_multiply(0.45),
        ))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            let (prompt, ok_text, action) = match confirm {
                GitConfirm::DiscardFile {
                    repo_path,
                    untracked,
                } => (
                    if untracked {
                        format!("Delete untracked file `{repo_path}`?")
                    } else {
                        format!("Discard all unstaged changes in `{repo_path}`?")
                    },
                    if untracked { "Delete" } else { "Discard" },
                    GitAction::DiscardFile {
                        repo_path,
                        untracked,
                    },
                ),
                GitConfirm::DiscardAll => (
                    "Discard ALL unstaged tracked changes?".to_owned(),
                    "Discard All",
                    GitAction::DiscardAll,
                ),
                GitConfirm::PushRemote => (
                    "Run `git push` on the robot over SSH?".to_owned(),
                    "Push on Robot",
                    GitAction::Push,
                ),
                GitConfirm::PullRemote => (
                    "Run `git pull` on the robot and reload open files?".to_owned(),
                    "Pull on Robot",
                    GitAction::Pull,
                ),
            };
            ui.label(RichText::new(prompt).small().strong());
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(ok_text)
                                .small()
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ui.visuals().error_fg_color),
                    )
                    .clicked()
                {
                    cx.git.confirm = None;
                    cx.actions.push(AppAction::Git(action));
                }
                if ui.small_button("Cancel").clicked() {
                    cx.git.confirm = None;
                }
            });
        });
}

fn show_new_branch_bar(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    if !cx.git.show_new_branch {
        return;
    }
    ui.add_space(4.0);
    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            let title = match &cx.git.new_branch_base {
                Some(base) => {
                    let short: String = base.chars().take(7).collect();
                    format!("New branch at {short}")
                }
                None => "New branch at HEAD".to_owned(),
            };
            ui.label(RichText::new(title).small().strong());
            let resp = ui.add(
                egui::TextEdit::singleline(&mut cx.git.new_branch_name)
                    .hint_text("feat/branch-name")
                    .desired_width(ui.available_width()),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let name = cx.git.new_branch_name.trim().to_owned();
            let valid = !name.is_empty() && !name.contains(char::is_whitespace);
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        valid,
                        egui::Button::new(
                            RichText::new("Create")
                                .small()
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(cx.palette.accent),
                    )
                    .clicked()
                    || (enter && valid)
                {
                    let base = cx.git.new_branch_base.take();
                    cx.git.show_new_branch = false;
                    cx.git.new_branch_name.clear();
                    cx.actions.push(AppAction::Git(GitAction::CreateBranch {
                        name,
                        start_point: base,
                    }));
                }
                if ui.small_button("Cancel").clicked() {
                    cx.git.show_new_branch = false;
                    cx.git.new_branch_base = None;
                }
            });
        });
}

// ---------------------------------------------------------------------------
// Tab 1: VS Code Source Control (Commit box + Full-width Blue Commit + Accordions + Mini Graph)
// ---------------------------------------------------------------------------

fn show_source_control_tab(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let Some(repo) = cx.git.repo.clone() else {
        return;
    };
    let busy = cx.git.busy;
    let dark = ui.visuals().dark_mode;

    // 1. VS Code Commit Message Input.
    let hint = format!("Message (Ctrl+Enter to commit on \"{}\")", repo.branch);
    let msg_resp = ui.add_enabled(
        !busy,
        egui::TextEdit::multiline(&mut cx.git.commit_message)
            .id_salt("git_commit_msg_input")
            .hint_text(hint)
            .desired_rows(2)
            .desired_width(ui.available_width()),
    );
    let ctrl_enter = msg_resp.has_focus()
        && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));

    let has_staged = !repo.staged.is_empty();
    let has_unstaged = !repo.unstaged.is_empty();
    let msg_trimmed = cx.git.commit_message.trim().to_owned();
    let can_commit =
        !busy && !msg_trimmed.is_empty() && (has_staged || has_unstaged || cx.git.amend);
    let stage_all_first = !has_staged && has_unstaged && !cx.git.amend;

    let commit_label = if cx.git.amend {
        "Commit (Amend)"
    } else if cx.git.commit_and_push {
        "Commit & Push"
    } else if has_staged {
        "Commit"
    } else if has_unstaged {
        "Commit All"
    } else {
        "Commit"
    };

    // 2. Full-width VS Code Primary Blue Split Commit Button (`✓ Commit` | `▾`).
    ui.add_space(4.0);
    let mut trigger_commit = ctrl_enter && can_commit;
    let mut push_after = cx.git.commit_and_push;
    let full_w = ui.available_width();
    let split_w = 24.0;
    let main_w = (full_w - split_w - 1.0).max(80.0);
    let btn_h = 26.0;
    let btn_fill = if can_commit {
        cx.palette.accent
    } else {
        cx.palette
            .accent
            .gamma_multiply(if dark { 0.42 } else { 0.50 })
    };
    let text_col = Color32::WHITE;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        let main_btn = egui::Button::new(
            RichText::new(commit_label)
                .size(12.5)
                .strong()
                .color(text_col),
        )
        .fill(btn_fill)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius {
            nw: 3,
            sw: 3,
            ne: 0,
            se: 0,
        })
        .min_size(vec2(main_w, btn_h));
        if ui
            .add_enabled(can_commit, main_btn)
            .on_hover_text(if stage_all_first {
                "No staged changes: stages all changes and commits (VS Code behavior)"
            } else {
                "Commit staged changes (Ctrl+Enter)"
            })
            .clicked()
        {
            trigger_commit = true;
        }

        // Split dropdown chevron button (`▾`).
        let drop_id = ui.make_persistent_id("git_commit_split_menu");
        let drop_btn = egui::Button::new(RichText::new("▾").size(11.0).color(text_col))
            .fill(btn_fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius {
                nw: 0,
                sw: 0,
                ne: 3,
                se: 3,
            })
            .min_size(vec2(split_w, btn_h));
        let drop_resp = ui
            .add_enabled(!busy, drop_btn)
            .on_hover_text("Commit options");
        if drop_resp.clicked() {
            egui::Popup::toggle_id(ui.ctx(), drop_id);
        }
        egui::Popup::from_toggle_button_response(&drop_resp)
            .id(drop_id)
            .show(|ui| {
                ui.set_min_width(155.0);
                if ui
                    .selectable_label(!cx.git.commit_and_push && !cx.git.amend, "Commit")
                    .clicked()
                {
                    cx.git.commit_and_push = false;
                    cx.git.amend = false;
                    if can_commit {
                        trigger_commit = true;
                        push_after = false;
                    }
                    ui.close();
                }
                if ui
                    .selectable_label(cx.git.commit_and_push && !cx.git.amend, "Commit & Push")
                    .clicked()
                {
                    cx.git.commit_and_push = true;
                    cx.git.amend = false;
                    if can_commit {
                        trigger_commit = true;
                        push_after = true;
                    }
                    ui.close();
                }
                if ui
                    .selectable_label(cx.git.amend, "Commit (Amend)")
                    .clicked()
                {
                    cx.git.amend = !cx.git.amend;
                    ui.close();
                }
            });
    });

    if trigger_commit {
        cx.actions.push(AppAction::Git(GitAction::Commit {
            message: msg_trimmed,
            amend: cx.git.amend,
            stage_all_first,
            push_after,
        }));
    }

    // VS Code `Sync Changes` bar when ahead/behind and no local uncommitted edits.
    if (repo.ahead > 0 || repo.behind > 0) && !has_staged && !has_unstaged {
        ui.add_space(4.0);
        let sync_text = format!("↻ Sync Changes  {}↓ {}↑", repo.behind, repo.ahead);
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(
                    RichText::new(sync_text)
                        .size(12.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(cx.palette.accent)
                .min_size(vec2(full_w, 25.0)),
            )
            .clicked()
        {
            if cx.git.is_remote {
                cx.git.confirm = Some(if repo.behind > 0 {
                    GitConfirm::PullRemote
                } else {
                    GitConfirm::PushRemote
                });
            } else if repo.behind > 0 {
                cx.actions.push(AppAction::Git(GitAction::Pull));
            } else {
                cx.actions.push(AppAction::Git(GitAction::Push));
            }
        }
    }

    // Compact live Tree Diff summary strip (only when tree changes exist).
    let (added, modified, moved, moved_mod, removed) = cx.git.diff.counts_detailed();
    if added + modified + moved + moved_mod + removed > 0 {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                RichText::new(format!("vs {}", short_compare_label(&cx.git.compare_mode)))
                    .size(11.0)
                    .weak(),
            );
            if added > 0 {
                ui.label(
                    RichText::new(format!("+{added}"))
                        .size(11.0)
                        .strong()
                        .color(diff_color(NodeDiffKind::Added, cx.palette)),
                );
            }
            if modified > 0 {
                ui.label(
                    RichText::new(format!("~{modified}"))
                        .size(11.0)
                        .strong()
                        .color(diff_color(NodeDiffKind::Modified, cx.palette)),
                );
            }
            if moved_mod > 0 {
                ui.label(
                    RichText::new(format!("~→{moved_mod}"))
                        .size(11.0)
                        .strong()
                        .color(diff_color(NodeDiffKind::MovedAndModified, cx.palette)),
                );
            }
            if moved > 0 {
                ui.label(
                    RichText::new(format!("→{moved}"))
                        .size(11.0)
                        .strong()
                        .color(diff_color(NodeDiffKind::Moved, cx.palette)),
                );
            }
            if removed > 0 {
                ui.label(
                    RichText::new(format!("-{removed}"))
                        .size(11.0)
                        .strong()
                        .color(diff_color(NodeDiffKind::Removed, cx.palette)),
                );
            }
        });
    }

    ui.add_space(6.0);

    // 3. Scrollable VS Code Accordion Sections: STAGED CHANGES, CHANGES, and mini GRAPH.
    egui::ScrollArea::vertical()
        .id_salt("git_source_control_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;

            if repo.staged.is_empty() && repo.unstaged.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new("No local changes.").small().weak());
                ui.add_space(8.0);
            }

            // STAGED CHANGES accordion.
            if !repo.staged.is_empty() {
                show_section_header(
                    ui,
                    "STAGED CHANGES",
                    repo.staged.len(),
                    &mut cx.git.staged_open,
                    cx.palette,
                    |ui| {
                        if flat_icon_button(ui, "−", "Unstage All Changes", !busy).clicked() {
                            cx.actions.push(AppAction::Git(GitAction::UnstageAll));
                        }
                    },
                );
                if cx.git.staged_open {
                    for file in &repo.staged {
                        show_vscode_file_row(ui, cx, file, busy, dark);
                    }
                }
                ui.add_space(6.0);
            }

            // CHANGES accordion.
            if !repo.unstaged.is_empty() {
                let has_tracked = repo.unstaged.iter().any(|f| f.status != '?');
                show_section_header(
                    ui,
                    "CHANGES",
                    repo.unstaged.len(),
                    &mut cx.git.unstaged_open,
                    cx.palette,
                    |ui| {
                        if flat_icon_button(ui, "+", "Stage All Changes", !busy).clicked() {
                            cx.actions.push(AppAction::Git(GitAction::StageAll));
                        }
                        if has_tracked
                            && flat_icon_button(ui, "↺", "Discard All Tracked Changes", !busy)
                                .clicked()
                        {
                            cx.git.confirm = Some(GitConfirm::DiscardAll);
                        }
                    },
                );
                if cx.git.unstaged_open {
                    for file in &repo.unstaged {
                        show_vscode_file_row(ui, cx, file, busy, dark);
                    }
                }
                ui.add_space(8.0);
            }

            // Built-in VS Code Source Control `GRAPH` mini-section at the bottom!
            if !repo.commits.is_empty() {
                ui.separator();
                ui.add_space(2.0);
                show_section_header(
                    ui,
                    "GRAPH",
                    repo.commits.len(),
                    &mut cx.git.mini_graph_open,
                    cx.palette,
                    |ui| {
                        if flat_vector_button(
                            ui,
                            "Open full Git Graph view",
                            true,
                            paint_expand_icon,
                        )
                        .clicked()
                        {
                            cx.git.sub_tab = GitSubTab::Graph;
                        }
                    },
                );
                if cx.git.mini_graph_open {
                    let lane_step = 11.0_f32;
                    let lanes = cx.git.graph_lanes.clamp(1, 5);
                    let graph_w = (lanes as f32 * lane_step + 10.0).clamp(22.0, 68.0);
                    let rows = cx.git.graph_rows.clone();
                    for row in rows.iter().take(6) {
                        let Some(commit) = repo.commits.get(row.commit_index) else {
                            continue;
                        };
                        let is_sel =
                            cx.git.selected_commit.as_deref() == Some(commit.hash.as_str());
                        if draw_graph_row(
                            ui, row, commit, graph_w, lane_step, 22.0, is_sel, false, dark,
                            cx.palette, false, None,
                        ) {
                            cx.git.sub_tab = GitSubTab::Graph;
                            cx.actions
                                .push(AppAction::Git(GitAction::SelectCommit(commit.hash.clone())));
                        }
                    }
                }
            }
        });
}

fn short_compare_label(mode: &GitCompareMode) -> String {
    match mode {
        GitCompareMode::WorkingTreeVsRef { label, .. } => label.clone(),
        GitCompareMode::CommitVsParent { short, .. } => format!("{short}^..{short}"),
        GitCompareMode::SingleFile { repo_path, .. } => {
            repo_path.rsplit('/').next().unwrap_or(repo_path).to_owned()
        }
    }
}

/// VS Code uppercase accordion section header (`▾ CHANGES` + hover action icons + circular count pill).
fn show_section_header(
    ui: &mut Ui,
    title: &str,
    count: usize,
    open: &mut bool,
    palette: &crate::theme::CanvasPalette,
    actions: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let chevron = if *open { "▾" } else { "▸" };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(format!("{chevron} {title}"))
                        .size(11.0)
                        .strong()
                        .color(ui.visuals().text_color().gamma_multiply(0.85)),
                )
                .frame(false)
                .min_size(vec2(0.0, 20.0)),
            )
            .clicked()
        {
            *open = !*open;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            count_badge(ui, count, false, palette);
            actions(ui);
        });
    });
}

/// Dense `22px` VS Code file row: file icon + filename + muted dir + right-aligned status letter + hover action icons.
fn show_vscode_file_row(
    ui: &mut Ui,
    cx: &mut PanelContext<'_>,
    file: &GitFileChange,
    busy: bool,
    dark: bool,
) {
    let status_col = vscode_git_color(file.status, dark);
    let badge = display_status_char(file.status);
    let row_h = 22.0;
    let full_w = ui.available_width();
    let (row_rect, row_resp) = ui.allocate_exact_size(vec2(full_w, row_h), Sense::click());

    let pointer_in_row = ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|p| row_rect.contains(p));

    if pointer_in_row {
        ui.painter().rect_filled(
            row_rect,
            CornerRadius::same(3),
            ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.55),
        );
    }

    // Left: file-type icon + filename + muted relative folder.
    let icon_rect = Rect::from_min_size(
        pos2(row_rect.left() + 12.0, row_rect.top()),
        vec2(18.0, row_h),
    );
    paint_file_icon(ui.painter(), icon_rect, &file.repo_path, dark);

    let right_reserved = if pointer_in_row { 64.0 } else { 24.0 };
    let text_left = icon_rect.right() + 4.0;
    let text_right = (row_rect.right() - right_reserved).max(text_left + 30.0);
    let clip = Rect::from_min_max(
        pos2(text_left, row_rect.top()),
        pos2(text_right, row_rect.bottom()),
    );

    let name_galley = ui.painter().layout_no_wrap(
        file.file_name().to_owned(),
        egui::FontId::proportional(12.0),
        if file.status == 'D' {
            status_col
        } else {
            ui.visuals().text_color()
        },
    );
    let name_w = name_galley.size().x;
    let name_y = row_rect.center().y - name_galley.size().y * 0.5;
    ui.painter().with_clip_rect(clip).galley(
        pos2(text_left, name_y),
        name_galley,
        ui.visuals().text_color(),
    );

    if let Some(dir) = file.dir_prefix() {
        let dir_x = text_left + name_w + 6.0;
        if dir_x + 12.0 < text_right {
            let dir_galley = ui.painter().layout_no_wrap(
                dir.to_owned(),
                egui::FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
            ui.painter().with_clip_rect(clip).galley(
                pos2(dir_x, row_rect.center().y - dir_galley.size().y * 0.5),
                dir_galley,
                ui.visuals().weak_text_color(),
            );
        }
    }

    // Right-most: colored VS Code status letter (`M`, `U`, `A`, `D`).
    let status_galley =
        ui.painter()
            .layout_no_wrap(badge.to_owned(), egui::FontId::monospace(11.5), status_col);
    let status_pos = pos2(
        row_rect.right() - status_galley.size().x - 6.0,
        row_rect.center().y - status_galley.size().y * 0.5,
    );
    ui.painter().galley(status_pos, status_galley, status_col);

    // Inline hover actions (`−` for staged; `↺` + `+` for unstaged), VS Code style!
    let mut action_clicked = false;
    if pointer_in_row {
        let btn_rect = Rect::from_min_max(
            pos2(row_rect.right() - 62.0, row_rect.top()),
            pos2(row_rect.right() - 20.0, row_rect.bottom()),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(btn_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 1.0;
                if file.staged {
                    if flat_icon_button(ui, "−", "Unstage Changes", !busy).clicked() {
                        action_clicked = true;
                        cx.actions.push(AppAction::Git(GitAction::UnstageFile(
                            file.repo_path.clone(),
                        )));
                    }
                } else {
                    if flat_icon_button(ui, "+", "Stage Changes", !busy).clicked() {
                        action_clicked = true;
                        cx.actions
                            .push(AppAction::Git(GitAction::StageFile(file.repo_path.clone())));
                    }
                    if flat_icon_button(
                        ui,
                        "↺",
                        if file.status == '?' {
                            "Delete Untracked File"
                        } else {
                            "Discard Changes"
                        },
                        !busy,
                    )
                    .clicked()
                    {
                        action_clicked = true;
                        cx.git.confirm = Some(GitConfirm::DiscardFile {
                            repo_path: file.repo_path.clone(),
                            untracked: file.status == '?',
                        });
                    }
                }
            },
        );
    }

    if row_resp.clicked() && !action_clicked {
        cx.actions.push(AppAction::Git(GitAction::InspectFileDiff {
            repo_path: file.repo_path.clone(),
            staged: file.staged,
        }));
    }
    row_resp.on_hover_text(format!(
        "{} ({})\nClick to inspect diff",
        file.repo_path,
        file.status_label()
    ));
}

// ---------------------------------------------------------------------------
// Tab 2: VS Code Git Graph (Column Headers + Dashed Uncommitted Node + DAG + Inspector)
// ---------------------------------------------------------------------------

fn show_graph_tab(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let Some(repo) = cx.git.repo.clone() else {
        return;
    };

    // Filter bar: search + branch filter.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add(
            egui::TextEdit::singleline(&mut cx.git.graph_search)
                .hint_text("Search commits, authors, refs…")
                .desired_width((ui.available_width() - 116.0).max(80.0)),
        );
        let filter_label = cx
            .git
            .branch_filter
            .as_deref()
            .unwrap_or("All branches")
            .to_owned();
        let mut changed = false;
        egui::ComboBox::from_id_salt("git_graph_branch_filter")
            .selected_text(RichText::new(filter_label).size(11.5))
            .width(106.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(cx.git.branch_filter.is_none(), "All branches")
                    .clicked()
                {
                    cx.git.branch_filter = None;
                    changed = true;
                    ui.close();
                }
                ui.separator();
                for br in repo.branches.iter().take(25) {
                    let sel = cx.git.branch_filter.as_deref() == Some(br.name.as_str());
                    if ui.selectable_label(sel, &br.name).clicked() {
                        cx.git.branch_filter = Some(br.name.clone());
                        changed = true;
                        ui.close();
                    }
                }
            });
        if changed {
            cx.actions.push(AppAction::Git(GitAction::Refresh));
        }
    });
    ui.add_space(4.0);

    if repo.commits.is_empty() {
        ui.label(RichText::new("No commits in this repository yet.").weak());
        return;
    }

    let lane_step = 13.0_f32;
    let lanes = cx.git.graph_lanes.clamp(1, 8);
    let graph_width = (lanes as f32 * lane_step + 14.0).clamp(28.0, 118.0);
    let show_author_col = ui.available_width() >= 430.0;

    // VS Code Git Graph column header bar (`Graph | Description | Author | Date | Commit`).
    draw_graph_column_headers(ui, graph_width, show_author_col);

    let query = cx.git.graph_search.trim().to_ascii_lowercase();
    let has_detail = cx.git.selected_commit.is_some();
    let detail_height = if has_detail {
        (ui.available_height() * 0.42).clamp(155.0, 260.0)
    } else {
        0.0
    };
    let list_height =
        (ui.available_height() - detail_height - if has_detail { 8.0 } else { 0.0 }).max(100.0);

    let row_height = 23.0_f32;
    let dark = ui.visuals().dark_mode;
    let rows_snapshot = cx.git.graph_rows.clone();
    let selected_hash = cx.git.selected_commit.clone();
    let total_uncommitted = repo.staged.len() + repo.unstaged.len();

    // Find HEAD's row index and lane so the dashed `* Uncommitted Changes` node
    // connects smoothly down to HEAD even when another branch tip sits above HEAD!
    let head_info = rows_snapshot
        .iter()
        .enumerate()
        .find(|(_, r)| repo.commits.get(r.commit_index).is_some_and(|c| c.is_head))
        .map(|(idx, r)| (idx, r.lane));
    let head_row_idx = head_info.map_or(0, |(idx, _)| idx);
    let head_lane = head_info.map_or(0, |(_, lane)| lane);

    egui::ScrollArea::vertical()
        .id_salt("git_graph_scroll")
        .max_height(list_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;

            // Iconic VS Code Git Graph `* Uncommitted Changes` row at top!
            let show_uncommitted = total_uncommitted > 0 && query.is_empty();
            if show_uncommitted {
                let clicked = draw_uncommitted_graph_row(
                    ui,
                    total_uncommitted,
                    head_lane,
                    graph_width,
                    lane_step,
                    row_height,
                    cx.palette,
                );
                if clicked {
                    cx.git.selected_commit = None;
                    cx.git.selected_detail = None;
                    cx.actions
                        .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                            git_ref: "HEAD".to_owned(),
                            label: "HEAD".to_owned(),
                        }));
                    cx.git.sub_tab = GitSubTab::TreeDiff;
                }
            }

            let mut shown = 0usize;
            for (row_pos, row) in rows_snapshot.iter().enumerate() {
                let Some(commit) = repo.commits.get(row.commit_index) else {
                    continue;
                };
                if !query.is_empty() && !commit_matches(commit, &query) {
                    continue;
                }
                let zebra = shown % 2 == 1;
                shown += 1;
                let is_selected = selected_hash.as_deref() == Some(commit.hash.as_str());
                // Dashed connector from `* Uncommitted Changes` down to HEAD's dot.
                let dashed_head = if show_uncommitted && row_pos < head_row_idx {
                    Some((head_lane, false))
                } else if show_uncommitted && row_pos == head_row_idx {
                    Some((head_lane, true))
                } else {
                    None
                };
                let clicked = draw_graph_row(
                    ui,
                    row,
                    commit,
                    graph_width,
                    lane_step,
                    row_height,
                    is_selected,
                    zebra,
                    dark,
                    cx.palette,
                    show_author_col,
                    dashed_head,
                );
                if clicked {
                    if is_selected {
                        cx.git.selected_commit = None;
                        cx.git.selected_detail = None;
                    } else {
                        cx.actions
                            .push(AppAction::Git(GitAction::SelectCommit(commit.hash.clone())));
                    }
                }
            }

            if shown == 0 {
                ui.add_space(8.0);
                ui.label(RichText::new("No commits match this filter.").weak());
            } else if repo.commits.len() >= cx.git.max_commits {
                ui.add_space(6.0);
                if ui.small_button("Load more commits…").clicked() {
                    cx.actions.push(AppAction::Git(GitAction::LoadMoreCommits));
                }
            }
        });

    // Bottom VS Code Git Graph Commit Inspector Drawer.
    if has_detail {
        ui.separator();
        show_commit_detail_drawer(ui, cx, &repo, detail_height);
    }
}

fn draw_graph_column_headers(ui: &mut Ui, graph_width: f32, show_author: bool) {
    let full_w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, 19.0), Sense::hover());
    let painter = ui.painter();
    let col = ui.visuals().weak_text_color();
    let font = egui::FontId::proportional(10.5);

    let paint_hdr = |text: &str, x: f32| {
        let g = painter.layout_no_wrap(text.to_owned(), font.clone(), col);
        painter.galley(pos2(x, rect.center().y - g.size().y * 0.5), g, col);
    };

    paint_hdr("Graph", rect.left() + 4.0);
    paint_hdr("Description", rect.left() + graph_width + 2.0);
    paint_hdr("Commit", rect.right() - 50.0);
    paint_hdr("Date", rect.right() - 86.0);
    if show_author {
        paint_hdr("Author", rect.right() - 156.0);
    }

    painter.line_segment(
        [
            pos2(rect.left(), rect.bottom()),
            pos2(rect.right(), rect.bottom()),
        ],
        Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
}

fn draw_uncommitted_graph_row(
    ui: &mut Ui,
    count: usize,
    head_lane: usize,
    graph_width: f32,
    lane_step: f32,
    row_height: f32,
    palette: &crate::theme::CanvasPalette,
) -> bool {
    let full_w = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(full_w, row_height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(2),
            ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.5),
        );
    }
    let cx = rect.left() + 10.0 + (head_lane as f32) * lane_step;
    let mid_y = rect.center().y;
    let bot_y = rect.bottom();
    let gray = ui.visuals().weak_text_color();

    // Dashed vertical connector down toward HEAD.
    let mut y = mid_y + 4.5;
    while y < bot_y {
        let y2 = (y + 2.5).min(bot_y);
        painter.line_segment([pos2(cx, y), pos2(cx, y2)], Stroke::new(1.6, gray));
        y += 4.5;
    }
    // Hollow dashed-feel dot.
    painter.circle_filled(pos2(cx, mid_y), 3.8, ui.visuals().panel_fill);
    painter.circle_stroke(pos2(cx, mid_y), 3.8, Stroke::new(1.6, gray));

    let label = format!("Uncommitted Changes ({count})");
    let galley = painter.layout_no_wrap(label, egui::FontId::proportional(11.5), palette.accent);
    painter.galley(
        pos2(
            rect.left() + graph_width + 2.0,
            mid_y - galley.size().y * 0.5,
        ),
        galley,
        palette.accent,
    );

    let clicked = response.clicked();
    response.on_hover_text("Click to inspect working-tree diff vs HEAD");
    clicked
}

fn commit_matches(commit: &CommitNode, query: &str) -> bool {
    commit.subject.to_ascii_lowercase().contains(query)
        || commit.author.to_ascii_lowercase().contains(query)
        || commit.hash.to_ascii_lowercase().starts_with(query)
        || commit
            .refs
            .iter()
            .any(|r| r.name.to_ascii_lowercase().contains(query))
}

#[allow(clippy::too_many_arguments)]
fn draw_graph_row(
    ui: &mut Ui,
    row: &GraphRow,
    commit: &CommitNode,
    graph_width: f32,
    lane_step: f32,
    row_height: f32,
    is_selected: bool,
    zebra: bool,
    dark: bool,
    palette: &crate::theme::CanvasPalette,
    show_author_col: bool,
    dashed_uncommitted_lane: Option<(usize, bool)>,
) -> bool {
    let full_w = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(full_w, row_height), Sense::click());

    if !ui.is_rect_visible(rect) {
        return false;
    }

    let painter = ui.painter();

    // Row highlight / subtle zebra striping (VS Code Git Graph look).
    if is_selected {
        painter.rect_filled(
            rect,
            CornerRadius::same(2),
            palette
                .accent
                .gamma_multiply(if dark { 0.24 } else { 0.14 }),
        );
        // Left VS Code active selection stripe.
        painter.rect_filled(
            Rect::from_min_max(rect.min, pos2(rect.left() + 2.5, rect.bottom())),
            CornerRadius::ZERO,
            palette.accent,
        );
    } else if response.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(2),
            ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.5),
        );
    } else if zebra {
        painter.rect_filled(
            rect,
            CornerRadius::ZERO,
            Color32::from_gray(if dark { 255 } else { 0 }).gamma_multiply(0.025),
        );
    }

    // 1. Paint Git Graph rails, smooth Bézier branch/merge curves, and commit dot.
    let lane_x = |lane: usize| -> f32 { rect.left() + 10.0 + (lane as f32) * lane_step };
    let top_y = rect.top();
    let mid_y = rect.center().y;
    let bot_y = rect.bottom();
    let cx = lane_x(row.lane);
    let rail_w = 2.0;

    for rail in &row.pass_through {
        let x = lane_x(rail.lane);
        let c = lane_color(rail.color, dark);
        painter.line_segment([pos2(x, top_y), pos2(x, bot_y)], Stroke::new(rail_w, c));
    }

    // Dashed vertical connector from `* Uncommitted Changes` down to HEAD's dot.
    if let Some((d_lane, stops_at_mid)) = dashed_uncommitted_lane {
        let dx = lane_x(d_lane);
        let end_y = if stops_at_mid { mid_y - 4.5 } else { bot_y };
        let gray = ui.visuals().weak_text_color();
        let mut y = top_y;
        while y < end_y {
            let y2 = (y + 2.5).min(end_y);
            painter.line_segment([pos2(dx, y), pos2(dx, y2)], Stroke::new(1.5, gray));
            y += 4.5;
        }
    }

    let dot_color = lane_color(row.color, dark);
    if row.top_connected {
        painter.line_segment(
            [pos2(cx, top_y), pos2(cx, mid_y)],
            Stroke::new(rail_w, dot_color),
        );
    }

    for edge in &row.incoming {
        let from_x = lane_x(edge.lane);
        let c = lane_color(edge.color, dark);
        paint_lane_curve(painter, pos2(from_x, top_y), pos2(cx, mid_y), c, rail_w);
    }

    for edge in &row.outgoing {
        let to_x = lane_x(edge.lane);
        let c = lane_color(edge.color, dark);
        if edge.lane == row.lane {
            painter.line_segment([pos2(cx, mid_y), pos2(cx, bot_y)], Stroke::new(rail_w, c));
        } else {
            paint_lane_curve(painter, pos2(cx, mid_y), pos2(to_x, bot_y), c, rail_w);
        }
    }

    // Commit dot with clean background cutout so rails meet the perimeter crisply.
    let dot_center = pos2(cx, mid_y);
    if commit.is_head {
        painter.circle_filled(dot_center, 5.4, ui.visuals().panel_fill);
        painter.circle_filled(dot_center, 3.6, dot_color);
        painter.circle_stroke(dot_center, 5.2, Stroke::new(1.6, dot_color));
    } else if row.is_merge {
        painter.circle_filled(dot_center, 4.2, ui.visuals().panel_fill);
        painter.circle_stroke(dot_center, 3.8, Stroke::new(2.0, dot_color));
    } else {
        painter.circle_filled(dot_center, 4.3, ui.visuals().panel_fill);
        painter.circle_filled(dot_center, 3.4, dot_color);
    }

    // 2. Right-aligned Commit hash + compact Date (+ Author when wide enough).
    let content_left = rect.left() + graph_width.max(lane_x(row.max_lane) - rect.left() + 10.0);
    let compact_date = compact_relative_date(&commit.date_relative);
    let hash_font = egui::FontId::monospace(10.5);
    let meta_font = egui::FontId::proportional(10.5);
    let weak_col = ui.visuals().weak_text_color();

    let hash_galley = painter.layout_no_wrap(commit.short_hash.clone(), hash_font, weak_col);
    let hash_x = rect.right() - hash_galley.size().x - 4.0;
    painter.galley(
        pos2(hash_x, mid_y - hash_galley.size().y * 0.5),
        hash_galley,
        weak_col,
    );

    let date_galley = painter.layout_no_wrap(compact_date, meta_font.clone(), weak_col);
    let date_x =
        (rect.right() - 56.0 - date_galley.size().x).min(hash_x - date_galley.size().x - 6.0);
    painter.galley(
        pos2(date_x, mid_y - date_galley.size().y * 0.5),
        date_galley,
        weak_col,
    );

    let right_limit = if show_author_col {
        let author_left = rect.right() - 156.0;
        let author_right = date_x - 8.0;
        if author_right > author_left + 16.0 {
            let author_galley = painter.layout_no_wrap(commit.author.clone(), meta_font, weak_col);
            let aclip = Rect::from_min_max(
                pos2(author_left, rect.top()),
                pos2(author_right, rect.bottom()),
            );
            painter.with_clip_rect(aclip).galley(
                pos2(author_left, mid_y - author_galley.size().y * 0.5),
                author_galley,
                weak_col,
            );
        }
        (author_left - 6.0).max(content_left + 24.0)
    } else {
        (date_x - 6.0).max(content_left + 24.0)
    };

    // 3. Paint VS Code Git Graph ref pills (HEAD, local branches, remote branches, tags).
    let mut cursor_x = content_left;
    for badge in &commit.refs {
        if cursor_x + 26.0 > right_limit {
            break;
        }
        cursor_x = paint_ref_pill(painter, badge, cursor_x, mid_y, dot_color, dark);
    }

    // 4. Paint commit description cleanly clipped before right columns.
    let avail_subject_w = (right_limit - cursor_x - 2.0).max(0.0);
    if avail_subject_w > 10.0 {
        let subject_font = egui::FontId::proportional(11.8);
        let text_color = if commit.is_head {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().text_color()
        };
        let galley = painter.layout_no_wrap(commit.subject.clone(), subject_font, text_color);
        let clip = Rect::from_min_max(
            pos2(cursor_x, rect.top()),
            pos2(cursor_x + avail_subject_w, rect.bottom()),
        );
        painter.with_clip_rect(clip).galley(
            pos2(cursor_x, mid_y - galley.size().y * 0.5),
            galley,
            text_color,
        );
    }

    let clicked = response.clicked();
    response.on_hover_text(format!(
        "{}\n{}  ·  {}  ·  {}",
        commit.subject, commit.short_hash, commit.author, commit.date_relative
    ));
    clicked
}

fn paint_lane_curve(painter: &egui::Painter, from: Pos2, to: Pos2, color: Color32, width: f32) {
    let mid_y = (from.y + to.y) * 0.5;
    let curve = CubicBezierShape::from_points_stroke(
        [from, pos2(from.x, mid_y), pos2(to.x, mid_y), to],
        false,
        Color32::TRANSPARENT,
        PathStroke::new(width, color),
    );
    painter.add(curve);
}

fn paint_ref_pill(
    painter: &egui::Painter,
    badge: &RefBadge,
    x: f32,
    mid_y: f32,
    lane_col: Color32,
    dark: bool,
) -> f32 {
    let (label, has_branch_icon, bg, fg, stroke_col) = match badge.kind {
        RefKind::Head => (badge.name.clone(), true, lane_col, Color32::WHITE, lane_col),
        RefKind::LocalBranch => (
            badge.name.clone(),
            true,
            lane_col.gamma_multiply(if dark { 0.22 } else { 0.12 }),
            lane_col,
            lane_col.gamma_multiply(0.70),
        ),
        RefKind::RemoteBranch => (
            badge.name.clone(),
            false,
            Color32::from_gray(if dark { 52 } else { 232 }),
            Color32::from_gray(if dark { 195 } else { 80 }),
            Color32::from_gray(if dark { 90 } else { 190 }),
        ),
        RefKind::Tag => {
            let gold = if dark {
                Color32::from_rgb(0xE8, 0xA8, 0x38)
            } else {
                Color32::from_rgb(0xA6, 0x5B, 0x00)
            };
            (
                format!("⚑ {}", badge.name),
                false,
                gold.gamma_multiply(if dark { 0.20 } else { 0.12 }),
                gold,
                gold.gamma_multiply(0.75),
            )
        }
    };
    let font = egui::FontId::proportional(10.0);
    let galley = painter.layout_no_wrap(label, font, fg);
    let icon_w = if has_branch_icon { 10.0 } else { 0.0 };
    let pad = Vec2::new(4.5, 1.5);
    let size = Vec2::new(
        galley.size().x + icon_w + pad.x * 2.0,
        galley.size().y + pad.y * 2.0,
    );
    let rect = Rect::from_min_size(pos2(x, mid_y - size.y * 0.5), size);
    painter.rect(
        rect,
        CornerRadius::same(3),
        bg,
        Stroke::new(1.0, stroke_col),
        egui::StrokeKind::Inside,
    );
    if has_branch_icon {
        let icon_rect = Rect::from_min_size(
            pos2(rect.left() + pad.x - 1.0, rect.top() + 2.0),
            vec2(8.5, rect.height() - 4.0),
        );
        paint_branch_icon(painter, icon_rect, fg);
    }
    painter.galley(
        pos2(rect.left() + pad.x + icon_w, rect.top() + pad.y),
        galley,
        fg,
    );
    rect.right() + 4.0
}

fn show_commit_detail_drawer(
    ui: &mut Ui,
    cx: &mut PanelContext<'_>,
    repo: &RepoSnapshot,
    max_height: f32,
) {
    let Some(sel_hash) = cx.git.selected_commit.clone() else {
        return;
    };
    let commit_summary = repo.commits.iter().find(|c| c.hash == sel_hash).cloned();
    let short = commit_summary
        .as_ref()
        .map(|c| c.short_hash.clone())
        .unwrap_or_else(|| sel_hash.chars().take(7).collect());
    let subject = commit_summary
        .as_ref()
        .map(|c| c.subject.clone())
        .unwrap_or_default();
    let busy = cx.git.busy;
    let dark = ui.visuals().dark_mode;

    egui::ScrollArea::vertical()
        .id_salt("git_commit_detail_scroll")
        .max_height(max_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Compact metadata header (VS Code Git Graph commit panel style).
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(&short)
                                .size(11.5)
                                .monospace()
                                .strong()
                                .color(cx.palette.accent),
                        )
                        .frame(false),
                    )
                    .on_hover_text(format!("Click to copy full SHA: {sel_hash}"))
                    .clicked()
                {
                    ui.ctx().copy_text(sel_hash.clone());
                    cx.git.last_status = Some(format!("Copied {short}"));
                }
                if let Some(detail) = &cx.git.selected_detail {
                    ui.label(RichText::new(&detail.author).size(11.5).strong());
                    ui.label(RichText::new(&detail.date).size(10.5).weak());
                } else if let Some(c) = &commit_summary {
                    ui.label(RichText::new(&c.author).size(11.5).strong());
                    ui.label(RichText::new(&c.date_relative).size(10.5).weak());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if flat_icon_button(ui, "×", "Close commit details", true).clicked() {
                        cx.git.selected_commit = None;
                        cx.git.selected_detail = None;
                    }
                });
            });

            // Primary actions + overflow Git Graph actions menu (clean, non-cluttered!).
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(
                            RichText::new("Diff on Canvas")
                                .size(11.5)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(cx.palette.accent)
                        .corner_radius(CornerRadius::same(3)),
                    )
                    .on_hover_text(
                        "Compare your current working tree against this commit on the canvas",
                    )
                    .clicked()
                {
                    cx.actions
                        .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                            git_ref: sel_hash.clone(),
                            label: short.clone(),
                        }));
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(RichText::new("Commit Diff").size(11.5)),
                    )
                    .on_hover_text(
                        "Inspect semantic Tree Diff and XML Diff introduced by this commit",
                    )
                    .clicked()
                {
                    cx.actions
                        .push(AppAction::Git(GitAction::InspectCommitDiff {
                            hash: sel_hash.clone(),
                            short: short.clone(),
                            subject: subject.clone(),
                        }));
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(RichText::new("Checkout").size(11.5)),
                    )
                    .on_hover_text("Checkout this commit (detached HEAD)")
                    .clicked()
                {
                    cx.actions
                        .push(AppAction::Git(GitAction::Checkout(sel_hash.clone())));
                }
                ui.menu_button(RichText::new("More ▾").size(11.5), |ui| {
                    if ui
                        .add_enabled(!busy, egui::Button::new("Create Branch Here…"))
                        .clicked()
                    {
                        cx.git.show_new_branch = true;
                        cx.git.new_branch_base = Some(sel_hash.clone());
                        cx.git.new_branch_name.clear();
                        ui.close();
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Add Tag…"))
                        .clicked()
                    {
                        cx.git.new_tag_prompt = Some((sel_hash.clone(), String::new()));
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(!busy, egui::Button::new("Cherry-pick"))
                        .clicked()
                    {
                        cx.actions
                            .push(AppAction::Git(GitAction::CherryPick(sel_hash.clone())));
                        ui.close();
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Revert Commit"))
                        .clicked()
                    {
                        cx.actions
                            .push(AppAction::Git(GitAction::RevertCommit(sel_hash.clone())));
                        ui.close();
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Merge into HEAD"))
                        .clicked()
                    {
                        cx.actions
                            .push(AppAction::Git(GitAction::Merge(sel_hash.clone())));
                        ui.close();
                    }
                });
            });

            // Inline Tag creation prompt.
            if let Some((tag_hash, mut tag_name)) = cx.git.new_tag_prompt.clone()
                && tag_hash == sel_hash
            {
                let mut close_tag = false;
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Tag:").small());
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut tag_name)
                            .hint_text("v0.2.1")
                            .desired_width(110.0),
                    );
                    let trimmed = tag_name.trim().to_owned();
                    let ok = !trimmed.is_empty() && !trimmed.contains(char::is_whitespace);
                    if ui
                        .add_enabled(ok, egui::Button::new("Add").small())
                        .clicked()
                        || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && ok)
                    {
                        cx.actions.push(AppAction::Git(GitAction::CreateTag {
                            name: trimmed,
                            hash: tag_hash.clone(),
                        }));
                        close_tag = true;
                    }
                    if ui.small_button("Cancel").clicked() {
                        close_tag = true;
                    }
                });
                cx.git.new_tag_prompt = if close_tag {
                    None
                } else {
                    Some((tag_hash, tag_name))
                };
            }

            ui.add_space(4.0);
            if let Some(detail) = cx.git.selected_detail.clone() {
                show_commit_detail_body(ui, cx, &detail, &short, &subject, dark);
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading commit details…").small().weak());
                });
            }
        });
}

fn show_commit_detail_body(
    ui: &mut Ui,
    cx: &mut PanelContext<'_>,
    detail: &CommitDetail,
    short: &str,
    subject: &str,
    dark: bool,
) {
    ui.label(RichText::new(&detail.message).size(12.0));
    if !detail.files.is_empty() {
        ui.add_space(5.0);
        ui.label(
            RichText::new(format!("CHANGED FILES ({})", detail.files.len()))
                .size(10.5)
                .strong()
                .weak(),
        );
        ui.add_space(2.0);
        for f in &detail.files {
            let col = vscode_git_color(f.status, dark);
            let row_h = 20.0;
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(3),
                    ui.visuals().widgets.hovered.bg_fill.gamma_multiply(0.5),
                );
            }
            let icon_rect =
                Rect::from_min_size(pos2(rect.left() + 4.0, rect.top()), vec2(18.0, row_h));
            paint_file_icon(ui.painter(), icon_rect, &f.path, dark);

            let text = match &f.old_path {
                Some(old) => format!("{old} → {}", f.path),
                None => f.path.clone(),
            };
            let galley = ui.painter().layout_no_wrap(
                text,
                egui::FontId::proportional(11.5),
                ui.visuals().text_color(),
            );
            let clip = Rect::from_min_max(
                pos2(icon_rect.right() + 4.0, rect.top()),
                pos2(rect.right() - 20.0, rect.bottom()),
            );
            ui.painter().with_clip_rect(clip).galley(
                pos2(
                    icon_rect.right() + 4.0,
                    rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                ui.visuals().text_color(),
            );

            let st = ui.painter().layout_no_wrap(
                display_status_char(f.status).to_owned(),
                egui::FontId::monospace(11.0),
                col,
            );
            ui.painter().galley(
                pos2(
                    rect.right() - st.size().x - 6.0,
                    rect.center().y - st.size().y * 0.5,
                ),
                st,
                col,
            );

            if resp.on_hover_text("Click to inspect commit diff").clicked() {
                cx.actions
                    .push(AppAction::Git(GitAction::InspectCommitDiff {
                        hash: detail.hash.clone(),
                        short: short.to_owned(),
                        subject: subject.to_owned(),
                    }));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tab 3: Unified Diff Tab (Compare Selector + `Tree | XML` Switch + VS Code Diff Viewer)
// ---------------------------------------------------------------------------

fn show_diff_tab(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let Some(repo) = cx.git.repo.clone() else {
        return;
    };

    // Compact Diff Toolbar: Compare ref selector + `Tree | XML` toggle + Copy diff.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let current_label = cx.git.compare_mode.label();
        egui::ComboBox::from_id_salt("git_compare_ref")
            .selected_text(RichText::new(&current_label).size(11.5))
            .width(155.0)
            .show_ui(ui, |ui| {
                let is_head = matches!(
                    &cx.git.compare_mode,
                    GitCompareMode::WorkingTreeVsRef { git_ref, .. } if git_ref == "HEAD"
                );
                if ui
                    .selectable_label(is_head, "Working Tree vs HEAD")
                    .clicked()
                {
                    cx.actions
                        .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                            git_ref: "HEAD".to_owned(),
                            label: "HEAD".to_owned(),
                        }));
                    ui.close();
                }
                let is_index = matches!(
                    &cx.git.compare_mode,
                    GitCompareMode::WorkingTreeVsRef { git_ref, .. } if git_ref == ":0:"
                );
                if ui
                    .selectable_label(is_index, "Working Tree vs Staged (:0:)")
                    .clicked()
                {
                    cx.actions
                        .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                            git_ref: ":0:".to_owned(),
                            label: "Staged".to_owned(),
                        }));
                    ui.close();
                }
                if !repo.branches.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Branches").small().weak());
                    for br in repo.branches.iter().take(15) {
                        let selected = matches!(
                            &cx.git.compare_mode,
                            GitCompareMode::WorkingTreeVsRef { git_ref, .. } if git_ref == &br.name
                        );
                        if ui.selectable_label(selected, &br.name).clicked() {
                            cx.actions
                                .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                                    git_ref: br.name.clone(),
                                    label: br.name.clone(),
                                }));
                            ui.close();
                        }
                    }
                }
                if !repo.tags.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Tags").small().weak());
                    for tag in repo.tags.iter().take(10) {
                        let selected = matches!(
                            &cx.git.compare_mode,
                            GitCompareMode::WorkingTreeVsRef { git_ref, .. } if git_ref == tag
                        );
                        if ui.selectable_label(selected, tag).clicked() {
                            cx.actions
                                .push(AppAction::Git(GitAction::CompareWorkingAgainst {
                                    git_ref: tag.clone(),
                                    label: tag.clone(),
                                }));
                            ui.close();
                        }
                    }
                }
            });

        ui.selectable_value(&mut cx.git.sub_tab, GitSubTab::TreeDiff, "Tree");
        ui.selectable_value(&mut cx.git.sub_tab, GitSubTab::XmlDiff, "XML");

        if !cx.git.diff.files.is_empty()
            && flat_vector_button(ui, "Copy unified diff", true, paint_copy_icon).clicked()
        {
            let mut all = String::new();
            for f in &cx.git.diff.files {
                all.push_str(&format_unified_diff(&f.file_name, &f.xml_hunks));
            }
            ui.ctx().copy_text(all);
        }
    });
    ui.add_space(4.0);

    match cx.git.sub_tab {
        GitSubTab::TreeDiff => show_tree_diff_body(ui, cx),
        _ => show_xml_diff_body(ui, cx),
    }
}

fn show_tree_diff_body(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    if cx.git.diff.items.is_empty() {
        super::empty(ui, "No BehaviorTree semantic changes for this comparison.");
        return;
    }

    let clickable = cx.git.compare_mode.is_working_tree();
    egui::ScrollArea::vertical()
        .id_salt("git_tree_diff_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in &cx.git.diff.items {
                let color = diff_color(item.kind, cx.palette);
                let tag = match item.kind {
                    NodeDiffKind::Added => "+",
                    NodeDiffKind::Modified => "~",
                    NodeDiffKind::Moved => "→",
                    NodeDiffKind::MovedAndModified => "~→",
                    NodeDiffKind::Removed => "−",
                };
                let frame_resp = egui::Frame::NONE
                    .fill(ui.visuals().faint_bg_color)
                    .stroke(Stroke::new(
                        1.0,
                        ui.visuals()
                            .widgets
                            .noninteractive
                            .bg_stroke
                            .color
                            .gamma_multiply(0.6),
                    ))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin {
                        left: 9,
                        right: 6,
                        top: 5,
                        bottom: 5,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let clicked = ui
                            .horizontal(|ui| {
                                if item.kind == NodeDiffKind::MovedAndModified {
                                    ui.label(
                                        RichText::new("~")
                                            .strong()
                                            .monospace()
                                            .color(diff_color(NodeDiffKind::Modified, cx.palette)),
                                    );
                                    ui.label(
                                        RichText::new("→")
                                            .strong()
                                            .monospace()
                                            .color(diff_color(NodeDiffKind::Moved, cx.palette)),
                                    );
                                } else {
                                    ui.label(RichText::new(tag).strong().monospace().color(color));
                                }
                                ui.add(
                                    egui::Button::new(
                                        RichText::new(&item.summary).size(12.0).strong(),
                                    )
                                    .frame(false)
                                    .truncate(),
                                )
                                .clicked()
                            })
                            .inner;
                        if let Some(tree_id) = &item.tree_id {
                            ui.label(
                                RichText::new(format!("{}  ·  {}", item.file_name, tree_id))
                                    .size(10.5)
                                    .weak(),
                            );
                        }
                        for detail in &item.details {
                            let is_move =
                                detail.starts_with("moved:") || detail.starts_with("reordered:");
                            let rt = RichText::new(detail).size(11.0).monospace();
                            if is_move {
                                ui.label(rt.strong().color(cx.palette.accent));
                            } else {
                                ui.label(rt);
                            }
                        }
                        if clicked && clickable {
                            cx.actions.push(AppAction::Git(GitAction::RevealChange {
                                file: item.file,
                                tree_id: item.tree_id.clone(),
                                node: item.node,
                            }));
                        }
                    });
                // Left 3px VS Code diff gutter stripe.
                let r = frame_resp.response.rect;
                ui.painter().rect_filled(
                    Rect::from_min_max(r.min, pos2(r.left() + 3.0, r.bottom())),
                    CornerRadius {
                        nw: 4,
                        sw: 4,
                        ne: 0,
                        se: 0,
                    },
                    color,
                );
                ui.add_space(4.0);
            }
        });
}

fn show_xml_diff_body(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    if cx.git.diff.files.is_empty() {
        super::empty(ui, "No XML or text differences for this comparison.");
        return;
    }

    let dark = ui.visuals().dark_mode;
    let added_bg = if dark {
        Color32::from_rgba_unmultiplied(0x2E, 0xA0, 0x43, 0x2E)
    } else {
        Color32::from_rgba_unmultiplied(0x2E, 0xA0, 0x43, 0x22)
    };
    let removed_bg = if dark {
        Color32::from_rgba_unmultiplied(0xF8, 0x51, 0x49, 0x2E)
    } else {
        Color32::from_rgba_unmultiplied(0xF8, 0x51, 0x49, 0x22)
    };
    let hunk_bg = cx
        .palette
        .accent
        .gamma_multiply(if dark { 0.14 } else { 0.09 });

    egui::ScrollArea::both()
        .id_salt("git_xml_diff_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for file in &cx.git.diff.files {
                egui::Frame::NONE
                    .fill(ui.visuals().faint_bg_color)
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&file.file_name).size(11.5).strong());
                    });

                for hunk in &file.xml_hunks {
                    egui::Frame::NONE
                        .fill(hunk_bg)
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "@@ -{},{} +{},{} @@",
                                    hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
                                ))
                                .size(10.5)
                                .monospace()
                                .color(cx.palette.accent),
                            );
                        });

                    let mut old_ln = hunk.old_start;
                    let mut new_ln = hunk.new_start;
                    for line in &hunk.lines {
                        let (old_s, new_s, sign, text, bg, sign_col) = match line {
                            DiffLine::Context(t) => {
                                let o = format!("{old_ln:>3}");
                                let n = format!("{new_ln:>3}");
                                old_ln += 1;
                                new_ln += 1;
                                (
                                    o,
                                    n,
                                    " ",
                                    t.as_str(),
                                    Color32::TRANSPARENT,
                                    ui.visuals().weak_text_color(),
                                )
                            }
                            DiffLine::Added(t) => {
                                let n = format!("{new_ln:>3}");
                                new_ln += 1;
                                (
                                    "   ".to_owned(),
                                    n,
                                    "+",
                                    t.as_str(),
                                    added_bg,
                                    cx.palette.success,
                                )
                            }
                            DiffLine::Removed(t) => {
                                let o = format!("{old_ln:>3}");
                                old_ln += 1;
                                (
                                    o,
                                    "   ".to_owned(),
                                    "-",
                                    t.as_str(),
                                    removed_bg,
                                    cx.palette.failure,
                                )
                            }
                        };
                        egui::Frame::NONE
                            .fill(bg)
                            .inner_margin(egui::Margin::symmetric(4, 1))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    ui.label(
                                        RichText::new(format!("{old_s} {new_s}"))
                                            .size(10.0)
                                            .monospace()
                                            .weak(),
                                    );
                                    ui.label(
                                        RichText::new(sign)
                                            .size(11.0)
                                            .monospace()
                                            .strong()
                                            .color(sign_col),
                                    );
                                    ui.label(RichText::new(text).size(11.0).monospace());
                                });
                            });
                    }
                    ui.add_space(4.0);
                }
            }
        });
}
