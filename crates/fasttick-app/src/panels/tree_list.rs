//! The tree list: the trees of the open file (edit mode), or the SubTree
//! instances of a running tree (live and replay modes).

use egui::{RichText, Ui};
use fasttick_core::runtime::{InstanceIndex, RuntimeTree};

use super::PanelContext;
use crate::actions::{AppAction, NamePurpose};
use crate::canvas::SubtreeLinking;
use crate::edit_ops::EditOp;
use crate::jobs::DialogPurpose;

/// One row of the tree list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// The instance.
    pub instance: InstanceIndex,
    /// The tree ID.
    pub tree_id: String,
    /// The instance path (empty for the root and in authoring files).
    pub path: String,
    /// The indent level (SubTree depth of the instance).
    pub depth: usize,
}

/// The rows for a document. Authoring files list each `<BehaviorTree>`;
/// runtime trees list the instances in depth-first order of the expanded
/// tree.
pub fn rows(tree: &RuntimeTree, linking: SubtreeLinking) -> Vec<TreeRow> {
    match linking {
        SubtreeLinking::ByTreeId => tree
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| TreeRow {
                instance: InstanceIndex(index),
                tree_id: instance.tree_id.clone(),
                path: String::new(),
                depth: 0,
            })
            .collect(),
        SubtreeLinking::ByInstance => {
            let mut out = Vec::with_capacity(tree.instances.len());
            // The child instances of each instance: instances whose SubTree
            // node is in it, in document order.
            let mut children: Vec<Vec<InstanceIndex>> = vec![Vec::new(); tree.instances.len()];
            for (index, instance) in tree.instances.iter().enumerate() {
                if let Some(node) = instance.parent_node {
                    let parent = tree.node(node).instance.0;
                    if let Some(list) = children.get_mut(parent) {
                        list.push(InstanceIndex(index));
                    }
                }
            }
            let mut stack = vec![(InstanceIndex(0), 0usize)];
            let mut seen = vec![false; tree.instances.len()];
            while let Some((instance, depth)) = stack.pop() {
                let Some(data) = tree.instances.get(instance.0) else {
                    continue;
                };
                if std::mem::replace(&mut seen[instance.0], true) {
                    continue;
                }
                out.push(TreeRow {
                    instance,
                    tree_id: data.tree_id.clone(),
                    path: data.fullpath.clone(),
                    depth,
                });
                for child in children[instance.0].iter().rev() {
                    stack.push((*child, depth + 1));
                }
            }
            // Instances that the walk did not reach (broken links).
            for (index, done) in seen.iter().enumerate() {
                if !done {
                    let data = &tree.instances[index];
                    out.push(TreeRow {
                        instance: InstanceIndex(index),
                        tree_id: data.tree_id.clone(),
                        path: data.fullpath.clone(),
                        depth: 0,
                    });
                }
            }
            out
        }
    }
}

/// Draws the tree list.
pub fn show(ui: &mut Ui, cx: &mut PanelContext<'_>) {
    let Some(view_id) = cx.workspace.active_view else {
        ui.add_space(8.0);
        ui.label(RichText::new("Open a tree or a log to see its trees.").weak());
        return;
    };
    let Some(view) = cx.workspace.view(view_id) else {
        return;
    };
    let Some(doc) = cx.workspace.doc(view.doc) else {
        return;
    };
    if doc.mode() != cx.mode {
        ui.add_space(8.0);
        ui.label(RichText::new("No document in this mode.").weak());
        return;
    }
    let current = view.root_instance;
    let doc_id = doc.id;
    let editable = doc.editor.is_some();
    let linking = doc.linking;
    // Edit documents: the file of each row (for the file headers of a
    // project with several files) and the main trees of the files.
    let mut files: Vec<String> = Vec::new();
    let mut row_files: Vec<fasttick_core::project::FileId> = Vec::new();
    let mut mains: Vec<InstanceIndex> = Vec::new();
    let (list, main) = match &doc.editor {
        Some(editor) => {
            let refs = editor.tree_refs();
            let list: Vec<TreeRow> = editor
                .trees()
                .into_iter()
                .map(|(index, tree_id)| TreeRow {
                    instance: InstanceIndex(index),
                    tree_id,
                    path: String::new(),
                    depth: 0,
                })
                .collect();
            files = refs.iter().map(|r| editor.file_name(r.file)).collect();
            row_files = refs.iter().map(|r| r.file).collect();
            mains = (0..list.len())
                .filter(|i| editor.is_main_tree(*i))
                .map(InstanceIndex)
                .collect();
            (list, InstanceIndex(editor.main_tree_index()))
        }
        None => (rows(&doc.runtime, linking), doc.main_instance),
    };
    let several_files = editable && {
        let mut ids = row_files.clone();
        ids.dedup();
        ids.len() > 1
    };
    ui.label(RichText::new(&doc.title).strong());
    ui.label(
        RichText::new(match linking {
            SubtreeLinking::ByTreeId => format!("{} trees", list.len()),
            SubtreeLinking::ByInstance => {
                format!("{} SubTree instances", list.len().saturating_sub(1))
            }
        })
        .small()
        .weak(),
    );
    if editable {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Add tree…")
                .on_hover_text("Add an empty <BehaviorTree> to the file of this view")
                .clicked()
            {
                cx.actions.push(AppAction::PromptName {
                    view: view_id,
                    purpose: NamePurpose::AddTree,
                });
            }
            ui.menu_button("Project", |ui| {
                for (label, purpose, tip) in [
                    (
                        "Add tree files…",
                        DialogPurpose::AddTreeFile,
                        "Add XML files to the project",
                    ),
                    (
                        "New tree file…",
                        DialogPurpose::NewTreeFile,
                        "Make a new XML file in the project",
                    ),
                    (
                        "Add model files…",
                        DialogPurpose::AddModelFile,
                        "Add <TreeNodesModel> files (for example from BT::writeTreeNodesModelXML)",
                    ),
                    (
                        "Save project as…",
                        DialogPurpose::SaveProject,
                        "Write a project file that lists the open files",
                    ),
                ] {
                    if ui.button(label).on_hover_text(tip).clicked() {
                        cx.actions.push(AppAction::ProjectFile {
                            view: view_id,
                            purpose,
                        });
                        ui.close();
                    }
                }
                ui.separator();
                if ui
                    .button("Add missing files from the folder")
                    .on_hover_text(
                        "Look in the folder of the project files for the XML files that \
                         have the missing SubTrees and node models, and add them",
                    )
                    .clicked()
                {
                    cx.actions.push(AppAction::AddMissingFiles(doc_id));
                    ui.close();
                }
            });
        });
    }

    // Group rows by file when a project has several files, so each file can
    // be collapsed or expanded individually or all at once.
    let mut set_all_open: Option<bool> = None;
    let (file_groups, flat_rows) = if several_files {
        let groups = group_by_file(list, &row_files, &files);
        let mut any_open = false;
        let mut any_closed = false;
        for group in &groups {
            let id = file_group_id(doc_id, group.file);
            let open = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                true,
            )
            .is_open();
            any_open |= open;
            any_closed |= !open;
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(any_open, egui::Button::new("Collapse all").small())
                .on_hover_text("Collapse all file groups")
                .clicked()
            {
                set_all_open = Some(false);
            }
            if ui
                .add_enabled(any_closed, egui::Button::new("Expand all").small())
                .on_hover_text("Expand all file groups")
                .clicked()
            {
                set_all_open = Some(true);
            }
        });
        (groups, Vec::new())
    } else {
        (Vec::new(), list)
    };

    ui.separator();
    let row_ctx = RowContext {
        view_id,
        doc_id,
        current,
        main,
        mains: &mains,
        editable,
        linking,
    };
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if several_files {
                for group in file_groups {
                    let id = file_group_id(doc_id, group.file);
                    let mut state =
                        egui::collapsing_header::CollapsingState::load_with_default_open(
                            ui.ctx(),
                            id,
                            true,
                        );
                    if let Some(open) = set_all_open {
                        state.set_open(open);
                    }
                    let is_open = state.is_open();
                    let has_current = group.rows.iter().any(|r| r.instance == current);
                    let (_, header, _) = state
                        .show_header(ui, |ui| {
                            let mut label = RichText::new(&group.name).small().strong();
                            if has_current && !is_open {
                                label = label.color(ui.visuals().hyperlink_color);
                            }
                            let clicked = ui
                                .add(egui::Label::new(label).sense(egui::Sense::click()))
                                .clicked();
                            ui.label(
                                RichText::new(format!("({})", group.rows.len()))
                                    .small()
                                    .weak(),
                            );
                            clicked
                        })
                        .body(|ui| {
                            for row in group.rows {
                                show_row(ui, &row_ctx, &row, Some(group.file), cx.actions);
                            }
                        });
                    if header.inner {
                        let mut state =
                            egui::collapsing_header::CollapsingState::load_with_default_open(
                                ui.ctx(),
                                id,
                                true,
                            );
                        state.toggle(ui);
                        state.store(ui.ctx());
                    }
                }
            } else {
                for (position, row) in flat_rows.into_iter().enumerate() {
                    let row_file = row_files.get(position).copied();
                    show_row(ui, &row_ctx, &row, row_file, cx.actions);
                }
            }
        });
}

struct FileGroup {
    file: fasttick_core::project::FileId,
    name: String,
    rows: Vec<TreeRow>,
}

fn file_group_id(
    doc_id: crate::documents::DocId,
    file: fasttick_core::project::FileId,
) -> egui::Id {
    egui::Id::new(("tree_list_file", doc_id, file))
}

fn group_by_file(
    rows: Vec<TreeRow>,
    row_files: &[fasttick_core::project::FileId],
    file_names: &[String],
) -> Vec<FileGroup> {
    let mut groups: Vec<FileGroup> = Vec::new();
    for (position, row) in rows.into_iter().enumerate() {
        let Some(&file) = row_files.get(position) else {
            continue;
        };
        if let Some(last) = groups.last_mut()
            && last.file == file
        {
            last.rows.push(row);
        } else {
            let name = file_names.get(position).cloned().unwrap_or_default();
            groups.push(FileGroup {
                file,
                name,
                rows: vec![row],
            });
        }
    }
    groups
}

struct RowContext<'a> {
    view_id: crate::documents::ViewId,
    doc_id: crate::documents::DocId,
    current: InstanceIndex,
    main: InstanceIndex,
    mains: &'a [InstanceIndex],
    editable: bool,
    linking: SubtreeLinking,
}

fn show_row(
    ui: &mut Ui,
    rc: &RowContext<'_>,
    row: &TreeRow,
    row_file: Option<fasttick_core::project::FileId>,
    actions: &mut Vec<AppAction>,
) {
    ui.horizontal(|ui| {
        ui.add_space(row.depth as f32 * 14.0);
        let selected = rc.linking == SubtreeLinking::ByTreeId && row.instance == rc.current;
        let mut text = RichText::new(&row.tree_id);
        if row.instance == rc.main {
            text = text.strong();
        }
        let response = ui.selectable_label(selected, text);
        let response = if row.path.is_empty() {
            response
        } else {
            response.on_hover_text(&row.path)
        };
        if !row.path.is_empty() {
            ui.label(RichText::new(&row.path).small().weak());
        }
        if rc.editable && rc.mains.contains(&row.instance) {
            ui.label(RichText::new("main").small().weak())
                .on_hover_text("main_tree_to_execute of the file");
        }
        if response.clicked() {
            match rc.linking {
                SubtreeLinking::ByTreeId => {
                    actions.push(AppAction::SetViewRoot(rc.view_id, row.instance));
                }
                SubtreeLinking::ByInstance => {
                    actions.push(AppAction::RevealInstance(rc.view_id, row.instance));
                }
            }
        }
        response.context_menu(|ui| {
            if ui.button("Open in a new tab").clicked() {
                actions.push(AppAction::OpenTreeInNewTab(rc.doc_id, row.instance));
                ui.close();
            }
            if !rc.editable {
                return;
            }
            ui.separator();
            let edit = |op: EditOp| AppAction::Edit(rc.view_id, op);
            if ui
                .add_enabled(
                    !rc.mains.contains(&row.instance),
                    egui::Button::new("Set as main tree"),
                )
                .clicked()
            {
                actions.push(edit(EditOp::SetMainTree {
                    id: row.tree_id.clone(),
                    file: row_file,
                }));
                ui.close();
            }
            if ui.button("Rename…").clicked() {
                actions.push(AppAction::PromptName {
                    view: rc.view_id,
                    purpose: NamePurpose::RenameTree {
                        old: row.tree_id.clone(),
                        file: row_file,
                    },
                });
                ui.close();
            }
            if ui
                .button("Delete tree")
                .on_hover_text("Undo brings it back.")
                .clicked()
            {
                actions.push(edit(EditOp::DeleteTree {
                    id: row.tree_id.clone(),
                    file: row_file,
                }));
                ui.close();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_rows_follow_the_expanded_tree() {
        let xml = r#"<root>
            <BehaviorTree ID="Main" _fullpath=""><Sequence _uid="1"><SubTree ID="A" _fullpath="a" _uid="2"/><SubTree ID="B" _fullpath="b" _uid="3"/></Sequence></BehaviorTree>
            <BehaviorTree ID="A" _fullpath="a"><SubTree ID="C" _fullpath="a/c" _uid="4"/></BehaviorTree>
            <BehaviorTree ID="B" _fullpath="b"><AlwaysSuccess _uid="5"/></BehaviorTree>
            <BehaviorTree ID="C" _fullpath="a/c"><AlwaysSuccess _uid="6"/></BehaviorTree>
        </root>"#;
        let tree = RuntimeTree::parse(xml).unwrap();
        let list = rows(&tree, SubtreeLinking::ByInstance);
        let summary: Vec<(String, usize)> =
            list.iter().map(|r| (r.tree_id.clone(), r.depth)).collect();
        assert_eq!(
            summary,
            vec![
                ("Main".into(), 0),
                ("A".into(), 1),
                ("C".into(), 2),
                ("B".into(), 1)
            ]
        );
        assert_eq!(list[2].path, "a/c");
    }

    #[test]
    fn authoring_rows_list_all_trees() {
        let xml = r#"<root><BehaviorTree ID="X"><A/></BehaviorTree><BehaviorTree ID="Y"><B/></BehaviorTree></root>"#;
        let tree = RuntimeTree::parse(xml).unwrap();
        let list = rows(&tree, SubtreeLinking::ByTreeId);
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].tree_id, "Y");
        assert_eq!(list[1].instance, InstanceIndex(1));
    }
}
