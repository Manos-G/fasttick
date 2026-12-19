//! Dialogs: About, keyboard shortcuts, connect, name prompts; and short
//! notices.

use std::collections::BTreeMap;

use egui::{Align2, Color32, RichText, Ui};

use crate::actions::AppAction;
use crate::shortcuts::{CANVAS_HELP, Command, KeyMap};

/// The URL of the third-party licence list.
pub fn third_party_licenses_url() -> String {
    format!(
        "{}/blob/main/THIRD_PARTY_LICENSES.md",
        env!("CARGO_PKG_REPOSITORY")
    )
}

/// Draws the About dialog. Returns false when the user closes it.
pub fn about(ctx: &egui::Context, accent: Color32) -> bool {
    let mut open = true;
    let mut close = false;
    egui::Window::new("About FastTick")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                crate::widgets::logo(ui, accent);
                ui.label(RichText::new("FastTick").size(20.0).strong());
                ui.label(RichText::new(env!("CARGO_PKG_VERSION")).weak());
            });
            ui.add_space(4.0);
            ui.label("A tree editor, live debugger and log replayer for BehaviorTree.CPP 4.");
            ui.add_space(8.0);
            ui.label(RichText::new("Licences").strong());
            ui.label("FastTick is free software under the MIT licence.");
            ui.label("Fonts: Roboto (Apache-2.0). A monospace font of the system is used if one is installed.");
            ui.label("Built with egui, eframe and egui_dock (MIT or Apache-2.0), and other crates.");
            ui.label("Live connections use libzmq (MPL-2.0), linked statically.");
            ui.horizontal_wrapped(|ui| {
                ui.label("The full list is in");
                ui.hyperlink_to("THIRD_PARTY_LICENSES.md", third_party_licenses_url());
            });
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
    open && !close
}

/// Draws the keyboard shortcut dialog. Returns false when the user
/// closes it.
pub fn shortcuts(ctx: &egui::Context, keymap: &KeyMap) -> bool {
    let mut open = true;
    egui::Window::new("Keyboard shortcuts")
        .collapsible(false)
        .resizable(true)
        .default_width(520.0)
        .default_height(520.0)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut open)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| shortcut_list(ui, keymap));
        });
    open && !ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

/// The list of all shortcuts, grouped.
pub fn shortcut_list(ui: &mut Ui, keymap: &KeyMap) {
    // Group rank -> (group name, entries).
    type Group<'a> = (&'a str, Vec<(Command, String)>);
    let mut groups: BTreeMap<usize, Group<'_>> = BTreeMap::new();
    let order = ["File", "Edit", "View", "Mode", "Live", "Help"];
    for binding in keymap.bindings() {
        let group = binding.command.group();
        let rank = order
            .iter()
            .position(|g| *g == group)
            .unwrap_or(order.len());
        let text = crate::shortcuts::format_shortcut(ui.ctx(), &binding.shortcut);
        let entries = &mut groups.entry(rank).or_insert_with(|| (group, Vec::new())).1;
        // Several bindings of one command share a row.
        match entries
            .iter_mut()
            .find(|(command, _)| *command == binding.command)
        {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(&text);
            }
            None => entries.push((binding.command, text)),
        }
    }
    // One grid for all groups, so that the columns line up.
    egui::Grid::new("shortcuts")
        .num_columns(2)
        .spacing([32.0, 4.0])
        .min_col_width(200.0)
        .show(ui, |ui| {
            for (index, (_, (group, entries))) in groups.into_iter().enumerate() {
                group_header(ui, group, index > 0);
                for (command, text) in entries {
                    ui.label(command.label());
                    ui.label(RichText::new(text).monospace());
                    ui.end_row();
                }
            }
            group_header(ui, "Canvas", true);
            for (keys, action) in CANVAS_HELP {
                ui.label(*action);
                ui.label(RichText::new(*keys).monospace());
                ui.end_row();
            }
        });
}

/// A group title row in the shortcut grid, after an empty row (a grid
/// does not accept `add_space`).
fn group_header(ui: &mut Ui, group: &str, gap: bool) {
    if gap {
        ui.label("");
        ui.end_row();
    }
    ui.label(RichText::new(group).strong());
    ui.end_row();
}

/// The state of the connect dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectForm {
    /// Host name or address.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Status poll interval in milliseconds.
    pub poll_interval_ms: u32,
}

/// What the user did in the connect dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectChoice {
    /// The dialog stays open.
    Open,
    /// The user pressed Connect.
    Connect,
    /// The user cancelled.
    Cancel,
}

/// Draws the connect dialog.
pub fn connect(ctx: &egui::Context, form: &mut ConnectForm) -> ConnectChoice {
    let mut choice = ConnectChoice::Open;
    let mut open = true;
    egui::Window::new("Connect to an executor")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, -60.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.label("The executor must run the BT.CPP publisher.");
            ui.add_space(6.0);
            egui::Grid::new("connect_grid")
                .num_columns(2)
                .spacing([10.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Host");
                    let host =
                        ui.add(egui::TextEdit::singleline(&mut form.host).desired_width(200.0));
                    if host.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        choice = ConnectChoice::Connect;
                    }
                    ui.end_row();
                    ui.label("Port");
                    ui.add(egui::DragValue::new(&mut form.port).range(1..=65534))
                        .on_hover_text("The server port. The notifications use the next port.");
                    ui.end_row();
                    ui.label("Poll interval");
                    ui.add(
                        egui::DragValue::new(&mut form.poll_interval_ms)
                            .range(crate::settings::MIN_POLL_MS..=crate::settings::MAX_POLL_MS)
                            .suffix(" ms"),
                    );
                    ui.end_row();
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let valid = !form.host.trim().is_empty();
                if ui
                    .add_enabled(valid, egui::Button::new(RichText::new("Connect").strong()))
                    .clicked()
                {
                    choice = ConnectChoice::Connect;
                }
                if ui.button("Cancel").clicked() {
                    choice = ConnectChoice::Cancel;
                }
            });
        });
    if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        choice = ConnectChoice::Cancel;
    }
    choice
}

/// What the user did in a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptChoice {
    /// The prompt stays open.
    Open,
    /// The user accepted the value.
    Accept,
    /// The user cancelled.
    Cancel,
}

/// The state of a name prompt (a new tree ID, for example).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePrompt {
    /// The edit view.
    pub view: crate::documents::ViewId,
    /// What the name is for.
    pub purpose: crate::actions::NamePurpose,
    /// The text.
    pub value: String,
    /// The tree IDs that the name cannot have.
    pub taken: Vec<String>,
    /// True after the first frame (the text field has the focus).
    pub focused: bool,
}

impl NamePrompt {
    /// The problem with the current text, if any.
    pub fn problem(&self) -> Option<String> {
        let name = self.value.trim();
        if let Err(err) = fasttick_core::bt::names::validate_model_name(name) {
            return Some(format!("Not a valid tree ID: {err}."));
        }
        if self.taken.iter().any(|t| t == name) {
            return Some(format!("A tree with the ID {name} exists."));
        }
        None
    }
}

/// Draws a name prompt. Returns the name when the user accepts it.
pub fn name_prompt(ctx: &egui::Context, prompt: &mut NamePrompt) -> (PromptChoice, String) {
    let mut choice = PromptChoice::Open;
    let mut open = true;
    let problem = prompt.problem();
    egui::Window::new(prompt.purpose.title())
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, -60.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let label = ui.label("Tree ID").id;
                let edit = ui
                    .add(
                        egui::TextEdit::singleline(&mut prompt.value)
                            .hint_text("TreeId")
                            .desired_width(220.0),
                    )
                    .labelled_by(label);
                if !prompt.focused {
                    edit.request_focus();
                    prompt.focused = true;
                }
                if edit.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && problem.is_none()
                {
                    choice = PromptChoice::Accept;
                }
            });
            if let Some(problem) = &problem
                && !prompt.value.is_empty()
            {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        problem.is_none(),
                        egui::Button::new(RichText::new(prompt.purpose.ok_text()).strong()),
                    )
                    .clicked()
                {
                    choice = PromptChoice::Accept;
                }
                if ui.button("Cancel").clicked() {
                    choice = PromptChoice::Cancel;
                }
            });
        });
    if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        choice = PromptChoice::Cancel;
    }
    (choice, prompt.value.trim().to_owned())
}

/// The state of the "Rename SubTree port" dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePortPrompt {
    /// The edit view.
    pub view: crate::documents::ViewId,
    /// The `<SubTree>` node.
    pub node: fasttick_core::xml::NodeId,
    /// The target tree ID of the `<SubTree>` node, if any.
    pub tree_id: Option<String>,
    /// The old port name.
    pub old: String,
    /// The new port name.
    pub value: String,
    /// True if the `<SubTree>` node currently has an attribute named `old`.
    pub has_on_node: bool,
    /// Other port attributes already on this `<SubTree>` node.
    pub existing_on_node: Vec<String>,
    /// Where `old` is used in the target `<BehaviorTree>`.
    pub uses: fasttick_core::edit::SubTreePortUses,
    /// Chosen rename scope.
    pub scope: fasttick_core::edit::RenamePortScope,
    /// True after the first frame (the text field has the focus).
    pub focused: bool,
}

impl RenamePortPrompt {
    /// The problem with the current name, if any.
    pub fn problem(&self) -> Option<String> {
        let name = self.value.trim();
        if let Err(err) = fasttick_core::bt::names::validate_port_name(name) {
            return Some(format!("Not a valid port name: {err}."));
        }
        if !fasttick_core::bt::names::is_allowed_port_name(name) {
            return Some("A port name must start with an ASCII letter and not be reserved.".into());
        }
        if !fasttick_core::xml::is_valid_name(name) {
            return Some(format!("\"{name}\" is not a valid XML attribute name."));
        }
        if self.has_on_node
            && name != self.old
            && self.existing_on_node.iter().any(|p| p == name)
        {
            return Some(format!("This SubTree node already has a port named {name}."));
        }
        None
    }

    /// True if the dialog can accept right now.
    pub fn can_accept(&self) -> bool {
        let name = self.value.trim();
        name != self.old && self.problem().is_none()
    }
}

/// Draws the "Rename SubTree port" dialog.
pub fn rename_port_prompt(ctx: &egui::Context, prompt: &mut RenamePortPrompt) -> PromptChoice {
    use fasttick_core::edit::RenamePortScope;

    let mut choice = PromptChoice::Open;
    let mut open = true;
    let problem = prompt.problem();
    let can_accept = prompt.can_accept();
    let tree_label = prompt.tree_id.as_deref().unwrap_or("the SubTree");
    let can_rename_in_tree = prompt.uses.tree_found || prompt.uses.model_port;

    egui::Window::new(format!("Rename port {}", prompt.old))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, -60.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.set_min_width(340.0);
            ui.horizontal(|ui| {
                let label = ui.label("Port name").id;
                let edit = ui
                    .add(
                        egui::TextEdit::singleline(&mut prompt.value)
                            .hint_text("port_name")
                            .desired_width(240.0),
                    )
                    .labelled_by(label);
                if !prompt.focused {
                    edit.request_focus();
                    prompt.focused = true;
                }
                if edit.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && can_accept
                {
                    choice = PromptChoice::Accept;
                }
            });
            if let Some(problem) = &problem
                && !prompt.value.is_empty()
            {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }

            ui.add_space(8.0);
            ui.label(RichText::new("Where to rename").strong());
            let both_label = if prompt.uses.other_call_sites > 0 {
                format!("All {tree_label} SubTree instances and everywhere in {tree_label}")
            } else if prompt.has_on_node {
                format!("This SubTree node and everywhere in {tree_label}")
            } else {
                format!("Everywhere in {tree_label}")
            };
            ui.add_enabled(
                can_rename_in_tree,
                egui::RadioButton::new(prompt.scope == RenamePortScope::SubTreeAndTree, both_label),
            )
            .on_disabled_hover_text("The project has no tree with this ID.")
            .clicked()
            .then(|| prompt.scope = RenamePortScope::SubTreeAndTree);

            if can_rename_in_tree {
                let mut parts = Vec::new();
                let total = prompt.uses.total_in_tree();
                if total > 0 {
                    let noun = if total == 1 { "place" } else { "places" };
                    parts.push(format!("{total} {noun} in {tree_label}"));
                }
                if prompt.uses.other_call_sites > 0 {
                    let n = prompt.uses.other_call_sites;
                    let noun = if n == 1 {
                        "other SubTree instance"
                    } else {
                        "other SubTree instances"
                    };
                    parts.push(format!("{n} {noun}"));
                }
                if prompt.uses.model_port {
                    parts.push("its declared model".to_owned());
                }
                let detail = if parts.is_empty() {
                    format!("No uses of \"{}\" found in {tree_label}.", prompt.old)
                } else {
                    format!("Updates {}.", join_list(&parts))
                };
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    ui.label(RichText::new(detail).small().weak());
                });
            }

            ui.add_enabled(
                prompt.has_on_node,
                egui::RadioButton::new(
                    prompt.scope == RenamePortScope::SubTreeNodeOnly,
                    "Only this SubTree node",
                ),
            )
            .on_disabled_hover_text("This port is not set on this SubTree node.")
            .clicked()
            .then(|| prompt.scope = RenamePortScope::SubTreeNodeOnly);

            let trimmed = prompt.value.trim();
            if prompt.scope == RenamePortScope::SubTreeAndTree
                && prompt.uses.scripts > 0
                && !trimmed.is_empty()
                && problem.is_none()
                && !fasttick_core::script::is_script_identifier(trimmed)
            {
                ui.add_space(4.0);
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "\"{trimmed}\" is not a valid script identifier, so script references \
                         in {tree_label} will not be changed."
                    ),
                );
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        can_accept,
                        egui::Button::new(RichText::new("Rename").strong()),
                    )
                    .clicked()
                {
                    choice = PromptChoice::Accept;
                }
                if ui.button("Cancel").clicked() {
                    choice = PromptChoice::Cancel;
                }
            });
        });
    if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        choice = PromptChoice::Cancel;
    }
    choice
}

/// Joins items with commas and " and " before the last item.
fn join_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

/// The level of a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Information.
    Info,
    /// A warning.
    Warning,
    /// An error.
    Error,
}

/// A short message in the corner of the window.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    /// The text.
    pub text: String,
    /// The level.
    pub level: NoticeLevel,
    /// The time when the notice appeared (egui time, seconds).
    pub since: f64,
    /// A button with a text and an action, for example "Open in replay".
    pub action: Option<(String, AppAction)>,
}

/// How long a notice stays, in seconds.
pub const NOTICE_SECONDS: f64 = 7.0;

/// How long a notice with an action button stays, in seconds.
pub const ACTION_NOTICE_SECONDS: f64 = 20.0;

/// Draws the notices and removes the old ones. Returns the action of a
/// notice button that the user clicked.
pub fn notices(ctx: &egui::Context, notices: &mut Vec<Notice>) -> Option<AppAction> {
    let now = ctx.input(|i| i.time);
    notices.retain(|n| {
        let limit = if n.action.is_some() {
            ACTION_NOTICE_SECONDS
        } else {
            NOTICE_SECONDS
        };
        now - n.since < limit
    });
    if notices.is_empty() {
        return None;
    }
    let mut clicked = None;
    ctx.request_repaint_after(std::time::Duration::from_millis(500));
    egui::Area::new(egui::Id::new("fasttick_notices"))
        .anchor(Align2::RIGHT_BOTTOM, [-16.0, -40.0])
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            let mut dismiss = None;
            for (index, notice) in notices.iter().enumerate() {
                let color = match notice.level {
                    NoticeLevel::Info => ui.visuals().hyperlink_color,
                    NoticeLevel::Warning => ui.visuals().warn_fg_color,
                    NoticeLevel::Error => ui.visuals().error_fg_color,
                };
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.horizontal(|ui| {
                        crate::widgets::status_dot(ui, color);
                        ui.label(&notice.text);
                        if let Some((text, action)) = &notice.action
                            && ui.button(text).clicked()
                        {
                            clicked = Some(action.clone());
                            dismiss = Some(index);
                        }
                        if ui.small_button("Close").clicked() {
                            dismiss = Some(index);
                        }
                    });
                });
                ui.add_space(4.0);
            }
            if let Some(index) = dismiss {
                notices.remove(index);
            }
        });
    clicked
}
