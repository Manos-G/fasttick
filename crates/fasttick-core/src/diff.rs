//! Semantic BehaviorTree diff and line-based XML diff.
//!
//! Compares a baseline XML snapshot against the current state of a file or
//! project to produce:
//!
//! - Per-tree semantic node diffs ([`TreeDiff`]): added, modified (with
//!   field-level `old -> new` changes), moved, and removed nodes (with ghost
//!   anchors so a canvas can render removed cards in place).
//! - Added and removed `<BehaviorTree>` entries.
//! - Line-based unified XML diffs ([`DiffHunk`], [`format_unified_diff`]).

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use crate::bt::annotations::node_note;
use crate::bt::{AttributeClass, BtFile, NodeView};
use crate::project::{FileId, Project};
use crate::xml::{Document, NodeId};

/// Diff status of a node present in the *after* tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeDiffKind {
    /// The node was added.
    Added,
    /// The node's type, name, ports, conditions, `_autoremap`, or note changed (at the same position).
    Modified,
    /// The node moved to a different parent or sibling order without field changes.
    Moved,
    /// The node BOTH moved (different parent or sibling order) AND had field changes.
    MovedAndModified,
    /// A ghost entry representing a removed node from the *before* tree.
    Removed,
}

/// Describes where a matched node moved from and to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveInfo {
    /// Display label of the previous parent (`None` if it was a tree root).
    pub old_parent: Option<String>,
    /// Display label of the new parent (`None` if it is a tree root).
    pub new_parent: Option<String>,
    /// True if the node changed parent (not just reordered among the same siblings).
    pub parent_changed: bool,
    /// Previous 0-based sibling index under `old_parent`.
    pub old_index: usize,
    /// New 0-based sibling index under `new_parent`.
    pub new_index: usize,
}

impl MoveInfo {
    /// Human-readable description of the move or reorder.
    pub fn summary(&self) -> String {
        if self.parent_changed {
            let from = self.old_parent.as_deref().unwrap_or("(root)");
            let to = self.new_parent.as_deref().unwrap_or("(root)");
            if from == to {
                format!(
                    "moved: {from} (#{}) -> {to} (#{})",
                    self.old_index + 1,
                    self.new_index + 1
                )
            } else {
                format!("moved: {from} -> {to}")
            }
        } else {
            format!(
                "reordered: #{} -> #{}",
                self.old_index + 1,
                self.new_index + 1
            )
        }
    }
}

/// One field-level change on a modified node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldChange {
    /// Node type ID changed.
    Type {
        /// Previous type ID.
        old: String,
        /// New type ID.
        new: String,
    },
    /// Instance `name` attribute changed.
    Name {
        /// Previous `name` attribute (`None` if unset).
        old: Option<String>,
        /// New `name` attribute (`None` if removed).
        new: Option<String>,
    },
    /// A port or SubTree remapping attribute changed.
    Port {
        /// Port attribute name.
        name: String,
        /// Previous value (`None` if added).
        old: Option<String>,
        /// New value (`None` if removed).
        new: Option<String>,
    },
    /// A pre- or post-condition script changed.
    Condition {
        /// Condition attribute name (e.g. `_skipIf`).
        name: String,
        /// Previous script (`None` if added).
        old: Option<String>,
        /// New script (`None` if removed).
        new: Option<String>,
    },
    /// `_autoremap` attribute changed.
    Autoremap {
        /// Previous value.
        old: Option<String>,
        /// New value.
        new: Option<String>,
    },
    /// `_note` annotation changed.
    Note {
        /// Previous note.
        old: Option<String>,
        /// New note.
        new: Option<String>,
    },
}

impl FieldChange {
    /// Short human-readable description of this field change.
    pub fn summary(&self) -> String {
        match self {
            FieldChange::Type { old, new } => format!("type: {old} -> {new}"),
            FieldChange::Name { old, new } => format!(
                "name: {} -> {}",
                old.as_deref().unwrap_or("(none)"),
                new.as_deref().unwrap_or("(none)")
            ),
            FieldChange::Port {
                name,
                old: None,
                new: Some(new),
            } => format!("+{name}=\"{new}\""),
            FieldChange::Port {
                name,
                old: Some(old),
                new: None,
            } => format!("-{name}=\"{old}\""),
            FieldChange::Port {
                name,
                old: Some(old),
                new: Some(new),
            } => format!("{name}: \"{old}\" -> \"{new}\""),
            FieldChange::Port {
                name,
                old: None,
                new: None,
            } => name.clone(),
            FieldChange::Condition {
                name,
                old: None,
                new: Some(new),
            } => format!("+{name}=\"{new}\""),
            FieldChange::Condition {
                name,
                old: Some(old),
                new: None,
            } => format!("-{name}=\"{old}\""),
            FieldChange::Condition {
                name,
                old: Some(old),
                new: Some(new),
            } => format!("{name}: \"{old}\" -> \"{new}\""),
            FieldChange::Condition {
                name,
                old: None,
                new: None,
            } => name.clone(),
            FieldChange::Autoremap { old, new } => format!(
                "_autoremap: {} -> {}",
                old.as_deref().unwrap_or("false"),
                new.as_deref().unwrap_or("false")
            ),
            FieldChange::Note {
                old: None,
                new: Some(_),
            } => "note added".to_owned(),
            FieldChange::Note {
                old: Some(_),
                new: None,
            } => "note removed".to_owned(),
            FieldChange::Note { .. } => "note changed".to_owned(),
        }
    }
}

/// Diff details for a node present in the *after* tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDiff {
    /// Node in the *after* document.
    pub node: NodeId,
    /// Display label (`name` attribute or type ID).
    pub label: String,
    /// Type ID.
    pub type_id: String,
    /// Diff classification (`Added`, `Modified`, `Moved`, or `MovedAndModified`).
    pub kind: NodeDiffKind,
    /// True if the node changed parent or sibling order.
    pub moved: bool,
    /// Movement details when `moved` is true.
    pub move_info: Option<MoveInfo>,
    /// Field-level changes (populated for `Modified` and `MovedAndModified`).
    pub changes: Vec<FieldChange>,
}

impl NodeDiff {
    /// All human-readable detail lines (movement first, followed by field edits).
    pub fn detail_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(info) = &self.move_info {
            lines.push(info.summary());
        }
        lines.extend(self.changes.iter().map(FieldChange::summary));
        lines
    }
}

/// A removed node (or top of a removed subtree) from the *before* tree, with
/// enough metadata to render a ghost card on the canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedNode {
    /// Display label (`name` attribute or type ID).
    pub label: String,
    /// Type ID.
    pub type_id: String,
    /// Port attributes of the removed node.
    pub ports: Vec<(String, String)>,
    /// Condition attributes of the removed node.
    pub conditions: Vec<(String, String)>,
    /// Matched parent node in the *after* document where this ghost attaches,
    /// or `None` if it attaches at the root level.
    pub anchor_parent: Option<NodeId>,
    /// Original sibling index in the *before* parent (for ordering).
    pub sibling_index: usize,
    /// Removed child subtrees under this removed node.
    pub children: Vec<RemovedNode>,
}

/// One human-readable entry in a semantic change list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeItem {
    /// File containing the change.
    pub file: FileId,
    /// File display name.
    pub file_name: String,
    /// Tree ID (`None` for non-tree changes like `<TreeNodesModel>`).
    pub tree_id: Option<String>,
    /// Target node in the *after* document to focus on click, if present.
    pub node: Option<NodeId>,
    /// Kind of change.
    pub kind: NodeDiffKind,
    /// Short summary line.
    pub summary: String,
    /// Detail lines (e.g. `port: "old" -> "new"`).
    pub details: Vec<String>,
}

/// Semantic diff of one `<BehaviorTree>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeDiff {
    /// Tree ID.
    pub tree_id: String,
    /// True if this whole `<BehaviorTree>` was newly added.
    pub tree_added: bool,
    /// True if this whole `<BehaviorTree>` was removed.
    pub tree_removed: bool,
    /// Diff info keyed by *after* [`NodeId`].
    pub nodes: HashMap<NodeId, NodeDiff>,
    /// Top-level removed subtrees (anchored into the *after* tree).
    pub removed: Vec<RemovedNode>,
}

impl TreeDiff {
    /// True if the tree has no semantic changes.
    pub fn is_empty(&self) -> bool {
        !self.tree_added && !self.tree_removed && self.nodes.is_empty() && self.removed.is_empty()
    }

    /// Counts `(added, modified, moved, removed)` nodes in this tree.
    /// `MovedAndModified` nodes are counted under `modified`.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let (a, m, mv, mm, r) = self.counts_detailed();
        (a, m + mm, mv, r)
    }

    /// Counts `(added, modified, moved, moved_and_modified, removed)` nodes.
    pub fn counts_detailed(&self) -> (usize, usize, usize, usize, usize) {
        let mut added = 0;
        let mut modified = 0;
        let mut moved = 0;
        let mut moved_and_modified = 0;
        for d in self.nodes.values() {
            match d.kind {
                NodeDiffKind::Added => added += 1,
                NodeDiffKind::Modified => modified += 1,
                NodeDiffKind::Moved => moved += 1,
                NodeDiffKind::MovedAndModified => moved_and_modified += 1,
                NodeDiffKind::Removed => {}
            }
        }
        let removed = self.removed.iter().map(count_removed).sum();
        (added, modified, moved, moved_and_modified, removed)
    }
}

fn count_removed(node: &RemovedNode) -> usize {
    1 + node.children.iter().map(count_removed).sum::<usize>()
}

/// Semantic + textual diff of one XML file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    /// File ID in the current project.
    pub file: FileId,
    /// Display name (e.g. `main.xml`).
    pub file_name: String,
    /// Diffs for each changed tree (in file order, followed by removed trees).
    pub trees: Vec<TreeDiff>,
    /// Line-level diff hunks of the XML text.
    pub xml_hunks: Vec<DiffHunk>,
}

impl FileDiff {
    /// True if the file has no XML changes.
    pub fn is_empty(&self) -> bool {
        self.xml_hunks.is_empty() && self.trees.iter().all(TreeDiff::is_empty)
    }

    /// Finds the [`TreeDiff`] for `tree_id`.
    pub fn tree(&self, tree_id: &str) -> Option<&TreeDiff> {
        self.trees.iter().find(|t| t.tree_id == tree_id)
    }
}

/// Diff of an entire project against a baseline XML snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectDiff {
    /// Changed files.
    pub files: Vec<FileDiff>,
    /// Flat list of semantic changes for quick navigation.
    pub items: Vec<ChangeItem>,
}

impl ProjectDiff {
    /// True if nothing changed across all files.
    pub fn is_empty(&self) -> bool {
        self.files.iter().all(FileDiff::is_empty)
    }

    /// Finds the [`TreeDiff`] for `(file, tree_id)`.
    pub fn tree_diff(&self, file: FileId, tree_id: &str) -> Option<&TreeDiff> {
        self.files
            .iter()
            .find(|f| f.file == file)
            .and_then(|f| f.tree(tree_id))
    }

    /// Total `(added, modified, moved, removed)` node counts across all files.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let (a, m, mv, mm, r) = self.counts_detailed();
        (a, m + mm, mv, r)
    }

    /// Total `(added, modified, moved, moved_and_modified, removed)` counts across all files.
    pub fn counts_detailed(&self) -> (usize, usize, usize, usize, usize) {
        let (mut a, mut m, mut mv, mut mm, mut r) = (0, 0, 0, 0, 0);
        for file in &self.files {
            for tree in &file.trees {
                let (ta, tm, tmv, tmm, tr) = tree.counts_detailed();
                a += ta;
                m += tm;
                mv += tmv;
                mm += tmm;
                r += tr;
            }
        }
        (a, m, mv, mm, r)
    }
}

/// Computes a full [`ProjectDiff`] comparing baseline XML texts (`before`)
/// against the current `project`.
pub fn diff_project(before: &BTreeMap<FileId, String>, project: &Project) -> ProjectDiff {
    let mut out = ProjectDiff::default();
    for (file_id, _role, bt) in project.files() {
        let after_xml = bt.to_xml_string();
        let before_xml = before.get(&file_id).map(String::as_str).unwrap_or("");
        if before_xml == after_xml {
            continue;
        }
        let file_name = bt.display_name();
        let before_file = if before_xml.is_empty() {
            None
        } else {
            BtFile::parse(before_xml, None).ok()
        };
        let file_diff = diff_bt_files(
            file_id,
            &file_name,
            before_file.as_ref(),
            bt,
            before_xml,
            &after_xml,
        );
        collect_change_items(&file_diff, &mut out.items);
        out.files.push(file_diff);
    }
    out
}

/// Computes a [`ProjectDiff`] between arbitrary `(file_id, file_name, before_text, after_text)`
/// pairs (e.g. comparing two Git commits or staged index vs `HEAD`).
///
/// Files that parse as valid BehaviorTree XML get full semantic node diffs in
/// addition to unified line hunks; other text files still get line hunks.
pub fn diff_xml_pairs(pairs: &[(FileId, String, String, String)]) -> ProjectDiff {
    let mut out = ProjectDiff::default();
    for (file_id, file_name, before_text, after_text) in pairs {
        if before_text == after_text {
            continue;
        }
        let before_file = if before_text.is_empty() {
            None
        } else {
            BtFile::parse(before_text, None).ok()
        };
        let after_file = if after_text.is_empty() {
            None
        } else {
            BtFile::parse(after_text, None).ok()
        };
        let file_diff = match after_file {
            Some(ref af) => diff_bt_files(
                *file_id,
                file_name,
                before_file.as_ref(),
                af,
                before_text,
                after_text,
            ),
            None => {
                // Deleted BT file or non-XML text file: collect removed trees if `before_file` parsed.
                let mut trees = Vec::new();
                if let Some(bf) = before_file.as_ref() {
                    for entry in bf.trees() {
                        trees.push(removed_tree_diff(&entry.id, bf.doc(), entry.element));
                    }
                }
                FileDiff {
                    file: *file_id,
                    file_name: file_name.clone(),
                    trees,
                    xml_hunks: diff_lines(before_text, after_text, 3),
                }
            }
        };
        collect_change_items(&file_diff, &mut out.items);
        out.files.push(file_diff);
    }
    out
}

/// Computes a [`FileDiff`] between an optional baseline [`BtFile`] and the
/// current [`BtFile`].
pub fn diff_bt_files(
    file: FileId,
    file_name: &str,
    before: Option<&BtFile>,
    after: &BtFile,
    before_xml: &str,
    after_xml: &str,
) -> FileDiff {
    let mut trees = Vec::new();
    let mut seen_before: Vec<String> = Vec::new();

    for after_entry in after.trees() {
        let tree_id = &after_entry.id;
        seen_before.push(tree_id.clone());
        let before_entry = before.and_then(|b| b.tree(tree_id));
        let td = match (before, before_entry) {
            (Some(bf), Some(be)) => diff_tree_elements(
                tree_id,
                bf.doc(),
                be.element,
                after.doc(),
                after_entry.element,
            ),
            _ => added_tree_diff(tree_id, after.doc(), after_entry.element),
        };
        if !td.is_empty() {
            trees.push(td);
        }
    }

    if let Some(bf) = before {
        for before_entry in bf.trees() {
            if !seen_before.contains(&before_entry.id) {
                trees.push(removed_tree_diff(
                    &before_entry.id,
                    bf.doc(),
                    before_entry.element,
                ));
            }
        }
    }

    let xml_hunks = diff_lines(before_xml, after_xml, 3);
    FileDiff {
        file,
        file_name: file_name.to_owned(),
        trees,
        xml_hunks,
    }
}

fn collect_change_items(file_diff: &FileDiff, items: &mut Vec<ChangeItem>) {
    for tree in &file_diff.trees {
        if tree.tree_added {
            items.push(ChangeItem {
                file: file_diff.file,
                file_name: file_diff.file_name.clone(),
                tree_id: Some(tree.tree_id.clone()),
                node: None,
                kind: NodeDiffKind::Added,
                summary: format!("Added tree {}", tree.tree_id),
                details: Vec::new(),
            });
            continue;
        }
        if tree.tree_removed {
            items.push(ChangeItem {
                file: file_diff.file,
                file_name: file_diff.file_name.clone(),
                tree_id: Some(tree.tree_id.clone()),
                node: None,
                kind: NodeDiffKind::Removed,
                summary: format!("Removed tree {}", tree.tree_id),
                details: Vec::new(),
            });
            continue;
        }
        let mut sorted: Vec<&NodeDiff> = tree.nodes.values().collect();
        sorted.sort_by_key(|d| d.node.index());
        for d in sorted {
            let summary = match d.kind {
                NodeDiffKind::Added => format!("Added {} ({})", d.label, d.type_id),
                NodeDiffKind::Modified => format!("Modified {}", d.label),
                NodeDiffKind::Moved => format!("Moved {}", d.label),
                NodeDiffKind::MovedAndModified => format!("Moved & Modified {}", d.label),
                NodeDiffKind::Removed => format!("Removed {}", d.label),
            };
            let details = d.detail_lines();
            items.push(ChangeItem {
                file: file_diff.file,
                file_name: file_diff.file_name.clone(),
                tree_id: Some(tree.tree_id.clone()),
                node: Some(d.node),
                kind: d.kind,
                summary,
                details,
            });
        }
        for rem in &tree.removed {
            items.push(ChangeItem {
                file: file_diff.file,
                file_name: file_diff.file_name.clone(),
                tree_id: Some(tree.tree_id.clone()),
                node: rem.anchor_parent,
                kind: NodeDiffKind::Removed,
                summary: format!("Removed {} ({})", rem.label, rem.type_id),
                details: Vec::new(),
            });
        }
    }
    if file_diff.trees.is_empty() && !file_diff.xml_hunks.is_empty() {
        items.push(ChangeItem {
            file: file_diff.file,
            file_name: file_diff.file_name.clone(),
            tree_id: None,
            node: None,
            kind: NodeDiffKind::Modified,
            summary: format!("Updated XML / models in {}", file_diff.file_name),
            details: Vec::new(),
        });
    }
}

/// Internal flattened representation of a `<BehaviorTree>`'s nodes.
struct SnapNode {
    id: NodeId,
    parent: Option<usize>,
    sibling_index: usize,
    children: Vec<usize>,
    type_id: String,
    subtree_id: Option<String>,
    name: Option<String>,
    label: String,
    ports: Vec<(String, String)>,
    conditions: Vec<(String, String)>,
    autoremap: Option<String>,
    note: Option<String>,
    node_hash: u64,
    subtree_hash: u64,
}

fn snapshot_tree(doc: &Document, tree_element: NodeId) -> (Vec<SnapNode>, Vec<usize>) {
    let mut nodes = Vec::new();
    let mut roots = Vec::new();
    for (sib_idx, child) in doc.element_children(tree_element).enumerate() {
        if let Some(idx) = push_snap(doc, child, None, sib_idx, &mut nodes) {
            roots.push(idx);
        }
    }
    (nodes, roots)
}

fn push_snap(
    doc: &Document,
    id: NodeId,
    parent: Option<usize>,
    sibling_index: usize,
    nodes: &mut Vec<SnapNode>,
) -> Option<usize> {
    let view = NodeView::new(doc, id)?;
    let type_id = view.type_id().unwrap_or(view.tag()).to_owned();
    let subtree_id = view.subtree_id().map(str::to_owned);
    let name = view.name_attribute().map(str::to_owned);
    let label = name
        .clone()
        .or_else(|| subtree_id.clone())
        .unwrap_or_else(|| type_id.clone());
    let ports: Vec<(String, String)> = view
        .ports()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let mut conditions: Vec<(String, String)> = view
        .attributes()
        .filter(|a| {
            matches!(
                a.class,
                AttributeClass::PreCondition(_) | AttributeClass::PostCondition(_)
            )
        })
        .map(|a| (a.name.to_owned(), a.value.to_owned()))
        .collect();
    conditions.sort_by(|a, b| a.0.cmp(&b.0));
    let autoremap = view.autoremap_attribute().map(str::to_owned);
    let note = node_note(doc, id).map(str::to_owned);

    let mut nh = std::collections::hash_map::DefaultHasher::new();
    type_id.hash(&mut nh);
    subtree_id.hash(&mut nh);
    name.hash(&mut nh);
    ports.hash(&mut nh);
    conditions.hash(&mut nh);
    autoremap.hash(&mut nh);
    note.hash(&mut nh);
    let node_hash = nh.finish();

    let idx = nodes.len();
    nodes.push(SnapNode {
        id,
        parent,
        sibling_index,
        children: Vec::new(),
        type_id,
        subtree_id,
        name,
        label,
        ports,
        conditions,
        autoremap,
        note,
        node_hash,
        subtree_hash: 0,
    });

    let mut children = Vec::new();
    for (c_sib, child) in doc.element_children(id).enumerate() {
        if let Some(c_idx) = push_snap(doc, child, Some(idx), c_sib, nodes) {
            children.push(c_idx);
        }
    }

    let mut sh = std::collections::hash_map::DefaultHasher::new();
    node_hash.hash(&mut sh);
    children.len().hash(&mut sh);
    for &c in &children {
        nodes[c].subtree_hash.hash(&mut sh);
    }
    let subtree_hash = sh.finish();
    nodes[idx].children = children;
    nodes[idx].subtree_hash = subtree_hash;
    Some(idx)
}

fn added_tree_diff(tree_id: &str, doc: &Document, tree_element: NodeId) -> TreeDiff {
    let (after, _) = snapshot_tree(doc, tree_element);
    let mut nodes = HashMap::new();
    for a in after {
        nodes.insert(
            a.id,
            NodeDiff {
                node: a.id,
                label: a.label,
                type_id: a.type_id,
                kind: NodeDiffKind::Added,
                moved: false,
                move_info: None,
                changes: Vec::new(),
            },
        );
    }
    TreeDiff {
        tree_id: tree_id.to_owned(),
        tree_added: true,
        tree_removed: false,
        nodes,
        removed: Vec::new(),
    }
}

fn removed_tree_diff(tree_id: &str, doc: &Document, tree_element: NodeId) -> TreeDiff {
    let (before, roots) = snapshot_tree(doc, tree_element);
    let removed = roots
        .into_iter()
        .map(|r| build_removed(&before, r, None, &vec![None; before.len()]))
        .collect();
    TreeDiff {
        tree_id: tree_id.to_owned(),
        tree_added: false,
        tree_removed: true,
        nodes: HashMap::new(),
        removed,
    }
}

/// Computes the semantic [`TreeDiff`] between two `<BehaviorTree>` elements.
pub fn diff_tree_elements(
    tree_id: &str,
    before_doc: &Document,
    before_tree: NodeId,
    after_doc: &Document,
    after_tree: NodeId,
) -> TreeDiff {
    let (before, before_roots) = snapshot_tree(before_doc, before_tree);
    let (after, after_roots) = snapshot_tree(after_doc, after_tree);

    let mut b_to_a: Vec<Option<usize>> = vec![None; before.len()];
    let mut a_to_b: Vec<Option<usize>> = vec![None; after.len()];

    // Pass 1: exact subtree matches (handles moves, reorders, and wrappers).
    let mut after_by_sub: HashMap<u64, Vec<usize>> = HashMap::new();
    for (ai, a) in after.iter().enumerate() {
        after_by_sub.entry(a.subtree_hash).or_default().push(ai);
    }
    // Match largest subtrees first (lowest depth / earliest pre-order).
    for bi in 0..before.len() {
        if b_to_a[bi].is_some() {
            continue;
        }
        let Some(cands) = after_by_sub.get(&before[bi].subtree_hash) else {
            continue;
        };
        let best = cands
            .iter()
            .copied()
            .filter(|&ai| a_to_b[ai].is_none())
            .min_by_key(|&ai| {
                let same_sib = before[bi].sibling_index != after[ai].sibling_index;
                let same_parent_match = match (before[bi].parent, after[ai].parent) {
                    (Some(bp), Some(ap)) => b_to_a[bp] != Some(ap),
                    (None, None) => false,
                    _ => true,
                };
                (same_parent_match, same_sib, ai.abs_diff(bi))
            });
        if let Some(ai) = best {
            match_subtrees(&before, &after, bi, ai, &mut b_to_a, &mut a_to_b);
        }
    }

    // Pass 2: same-type bottom-up container matching BEFORE top-down sibling guessing.
    // If a Sequence/Fallback/Decorator was wrapped in a new parent (e.g. a
    // RetryUntilSuccessful around the root Sequence) while some of its
    // descendants stayed exact or matched, this pairs the original container
    // with its moved same-type counterpart rather than mistaking the new
    // wrapper for a type-changed container.
    run_bottom_up_containers(&before, &after, &mut b_to_a, &mut a_to_b, false);

    // Pass 3: top-down parent-guided matching for modified nodes at matching parents/roots.
    match_sibling_lists(
        &before,
        &after,
        &before_roots,
        &after_roots,
        &mut b_to_a,
        &mut a_to_b,
    );
    let mut queue: Vec<(usize, usize)> = Vec::new();
    for (bi, matched) in b_to_a.iter().enumerate() {
        if let Some(ai) = *matched {
            queue.push((bi, ai));
        }
    }
    let mut head = 0;
    while head < queue.len() {
        let (bi, ai) = queue[head];
        head += 1;
        let newly = match_sibling_lists(
            &before,
            &after,
            &before[bi].children,
            &after[ai].children,
            &mut b_to_a,
            &mut a_to_b,
        );
        queue.extend(newly);
    }

    // Pass 4: global cross-parent similarity matching for moved (and possibly
    // edited / renamed / unnamed) nodes.
    let mut unmatched_b_by_type: HashMap<&str, usize> = HashMap::new();
    let mut unmatched_a_by_type: HashMap<&str, usize> = HashMap::new();
    for (bi, b) in before.iter().enumerate() {
        if b_to_a[bi].is_none() {
            *unmatched_b_by_type.entry(b.type_id.as_str()).or_default() += 1;
        }
    }
    for (ai, a) in after.iter().enumerate() {
        if a_to_b[ai].is_none() {
            *unmatched_a_by_type.entry(a.type_id.as_str()).or_default() += 1;
        }
    }

    let mut global_cands: Vec<(i32, usize, usize)> = Vec::new();
    for (bi, b) in before.iter().enumerate() {
        if b_to_a[bi].is_some() {
            continue;
        }
        for (ai, a) in after.iter().enumerate() {
            if a_to_b[ai].is_some() {
                continue;
            }
            let unique_type = b.type_id == a.type_id
                && unmatched_b_by_type.get(b.type_id.as_str()) == Some(&1)
                && unmatched_a_by_type.get(a.type_id.as_str()) == Some(&1);
            let score = cross_parent_similarity(b, a, unique_type);
            if score >= 50 {
                global_cands.push((score, bi, ai));
            }
        }
    }
    global_cands.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| x.1.abs_diff(x.2).cmp(&y.1.abs_diff(y.2)))
    });
    for (_, bi, ai) in global_cands {
        if b_to_a[bi].is_none() && a_to_b[ai].is_none() {
            b_to_a[bi] = Some(ai);
            a_to_b[ai] = Some(bi);
            align_descendants(&before, &after, bi, ai, &mut b_to_a, &mut a_to_b);
        }
    }

    // Pass 5: final bottom-up pass (allowing container type changes like
    // Sequence -> Fallback when they share matched children and no same-type
    // match existed).
    run_bottom_up_containers(&before, &after, &mut b_to_a, &mut a_to_b, true);

    // Build per-node diffs for the *after* tree.
    let mut nodes: HashMap<NodeId, NodeDiff> = HashMap::new();
    for (ai, a) in after.iter().enumerate() {
        match a_to_b[ai] {
            None => {
                nodes.insert(
                    a.id,
                    NodeDiff {
                        node: a.id,
                        label: a.label.clone(),
                        type_id: a.type_id.clone(),
                        kind: NodeDiffKind::Added,
                        moved: false,
                        move_info: None,
                        changes: Vec::new(),
                    },
                );
            }
            Some(bi) => {
                let b = &before[bi];
                let changes = diff_fields(b, a);
                let parent_changed = match (b.parent, a.parent) {
                    (None, None) => false,
                    (Some(bp), Some(ap)) => b_to_a[bp] != Some(ap),
                    _ => true,
                };
                let order_changed = !parent_changed
                    && sibling_order_changed(
                        &before,
                        &after,
                        &before_roots,
                        &after_roots,
                        &b_to_a,
                        bi,
                        ai,
                    );
                let moved = parent_changed || order_changed;
                let move_info = moved.then(|| MoveInfo {
                    old_parent: b.parent.map(|bp| before[bp].label.clone()),
                    new_parent: a.parent.map(|ap| after[ap].label.clone()),
                    parent_changed,
                    old_index: b.sibling_index,
                    new_index: a.sibling_index,
                });
                let kind = match (!changes.is_empty(), moved) {
                    (true, true) => Some(NodeDiffKind::MovedAndModified),
                    (true, false) => Some(NodeDiffKind::Modified),
                    (false, true) => Some(NodeDiffKind::Moved),
                    (false, false) => None,
                };
                if let Some(kind) = kind {
                    nodes.insert(
                        a.id,
                        NodeDiff {
                            node: a.id,
                            label: a.label.clone(),
                            type_id: a.type_id.clone(),
                            kind,
                            moved,
                            move_info,
                            changes,
                        },
                    );
                }
            }
        }
    }

    // Build top-level removed subtrees (unmatched nodes whose parent IS matched or None).
    let mut removed = Vec::new();
    for (bi, b) in before.iter().enumerate() {
        if b_to_a[bi].is_some() {
            continue;
        }
        let parent_matched = b.parent.is_none_or(|bp| b_to_a[bp].is_some());
        if !parent_matched {
            continue;
        }
        let anchor_parent = b.parent.and_then(|bp| b_to_a[bp]).map(|ap| after[ap].id);
        removed.push(build_removed(&before, bi, anchor_parent, &b_to_a));
    }

    TreeDiff {
        tree_id: tree_id.to_owned(),
        tree_added: false,
        tree_removed: false,
        nodes,
        removed,
    }
}

fn match_subtrees(
    before: &[SnapNode],
    after: &[SnapNode],
    bi: usize,
    ai: usize,
    b_to_a: &mut [Option<usize>],
    a_to_b: &mut [Option<usize>],
) {
    if b_to_a[bi].is_some() || a_to_b[ai].is_some() {
        return;
    }
    b_to_a[bi] = Some(ai);
    a_to_b[ai] = Some(bi);
    for (&cb, &ca) in before[bi].children.iter().zip(&after[ai].children) {
        match_subtrees(before, after, cb, ca, b_to_a, a_to_b);
    }
}

fn match_sibling_lists(
    before: &[SnapNode],
    after: &[SnapNode],
    b_list: &[usize],
    a_list: &[usize],
    b_to_a: &mut [Option<usize>],
    a_to_b: &mut [Option<usize>],
) -> Vec<(usize, usize)> {
    let b_unmatched: Vec<usize> = b_list
        .iter()
        .copied()
        .filter(|&bi| b_to_a[bi].is_none())
        .collect();
    let a_unmatched: Vec<usize> = a_list
        .iter()
        .copied()
        .filter(|&ai| a_to_b[ai].is_none())
        .collect();
    if b_unmatched.is_empty() || a_unmatched.is_empty() {
        return Vec::new();
    }
    let mut candidates: Vec<(i32, usize, usize)> = Vec::new();
    for &bi in &b_unmatched {
        for &ai in &a_unmatched {
            let score = similarity(
                &before[bi],
                &after[ai],
                b_unmatched.len() == 1 && a_unmatched.len() == 1,
            );
            if score > 0 {
                candidates.push((score, bi, ai));
            }
        }
    }
    candidates.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| x.1.abs_diff(x.2).cmp(&y.1.abs_diff(y.2)))
    });
    let mut newly = Vec::new();
    for (_, bi, ai) in candidates {
        if b_to_a[bi].is_none() && a_to_b[ai].is_none() {
            b_to_a[bi] = Some(ai);
            a_to_b[ai] = Some(bi);
            newly.push((bi, ai));
        }
    }
    newly
}

fn run_bottom_up_containers(
    before: &[SnapNode],
    after: &[SnapNode],
    b_to_a: &mut [Option<usize>],
    a_to_b: &mut [Option<usize>],
    allow_type_change: bool,
) {
    loop {
        let mut container_cands: Vec<(i32, usize, usize)> = Vec::new();
        for (bi, b) in before.iter().enumerate() {
            if b_to_a[bi].is_some() || b.children.is_empty() {
                continue;
            }
            for (ai, a) in after.iter().enumerate() {
                if a_to_b[ai].is_some() || a.children.is_empty() {
                    continue;
                }
                if !allow_type_change && b.type_id != a.type_id {
                    continue;
                }
                let shared_children = b
                    .children
                    .iter()
                    .filter(|&&cb| b_to_a[cb].is_some_and(|ca| a.children.contains(&ca)))
                    .count();
                if shared_children == 0 {
                    continue;
                }
                let mut score = (shared_children as i32) * 40;
                if b.type_id == a.type_id {
                    score += 35;
                }
                if b.name.is_some() && b.name == a.name {
                    score += 45;
                }
                let same_parent = match (b.parent, a.parent) {
                    (None, None) => true,
                    (Some(bp), Some(ap)) => b_to_a[bp] == Some(ap),
                    _ => false,
                };
                // Same-type container with shared children, OR cross-type container
                // at the same parent sharing at least half of its children (e.g. Sequence -> Fallback).
                if score >= 75
                    || (allow_type_change && same_parent && shared_children * 2 >= b.children.len())
                {
                    container_cands.push((score, bi, ai));
                }
            }
        }
        if container_cands.is_empty() {
            break;
        }
        container_cands.sort_by(|x, y| {
            y.0.cmp(&x.0)
                .then_with(|| x.1.abs_diff(x.2).cmp(&y.1.abs_diff(y.2)))
        });
        let mut matched_any = false;
        for (_, bi, ai) in container_cands {
            if b_to_a[bi].is_none() && a_to_b[ai].is_none() {
                b_to_a[bi] = Some(ai);
                a_to_b[ai] = Some(bi);
                matched_any = true;
                align_descendants(before, after, bi, ai, b_to_a, a_to_b);
            }
        }
        if !matched_any {
            break;
        }
    }
}

fn align_descendants(
    before: &[SnapNode],
    after: &[SnapNode],
    bi: usize,
    ai: usize,
    b_to_a: &mut [Option<usize>],
    a_to_b: &mut [Option<usize>],
) {
    let mut sub_q = vec![(bi, ai)];
    while let Some((x, y)) = sub_q.pop() {
        let more = match_sibling_lists(
            before,
            after,
            &before[x].children,
            &after[y].children,
            b_to_a,
            a_to_b,
        );
        sub_q.extend(more);
    }
}

fn cross_parent_similarity(b: &SnapNode, a: &SnapNode, unique_type: bool) -> i32 {
    if b.node_hash == a.node_hash {
        return 140;
    }
    let mut score = 0;
    if b.type_id == a.type_id {
        score += 40;
    }
    if b.subtree_id.is_some() && b.subtree_id == a.subtree_id {
        score += 55;
    }
    if b.name.is_some() && b.name == a.name {
        score += 55;
    }
    for (bk, bv) in &b.ports {
        if let Some((_, av)) = a.ports.iter().find(|(ak, _)| ak == bk) {
            score += if bv == av { 18 } else { 10 };
        }
    }
    for (bk, bv) in &b.conditions {
        if let Some((_, av)) = a.conditions.iter().find(|(ak, _)| ak == bk) {
            score += if bv == av { 18 } else { 10 };
        }
    }
    if b.note.is_some() && b.note == a.note {
        score += 20;
    }
    // If both nodes are the sole remaining unmatched instance of their exact type
    // (e.g. an unnamed `<MoveTo speed="0.5"/>` moved & edited to `speed="0.25"`),
    // give enough bonus to clear the match threshold.
    if unique_type && score >= 40 {
        score += 12;
    }
    score
}

fn similarity(b: &SnapNode, a: &SnapNode, sole_pair: bool) -> i32 {
    let mut score = 0;
    if b.type_id == a.type_id {
        score += 40;
    }
    if b.subtree_id.is_some() && b.subtree_id == a.subtree_id {
        score += 55;
    }
    if b.name.is_some() && b.name == a.name {
        score += 50;
    }
    for (bk, bv) in &b.ports {
        if let Some((_, av)) = a.ports.iter().find(|(ak, _)| ak == bk) {
            score += if bv == av { 12 } else { 5 };
        }
    }
    for (bk, bv) in &b.conditions {
        if let Some((_, av)) = a.conditions.iter().find(|(ak, _)| ak == bk) {
            score += if bv == av { 12 } else { 5 };
        }
    }
    if b.sibling_index == a.sibling_index && score > 0 {
        score += 4;
    }
    let _ = sole_pair;
    score
}

fn sibling_order_changed(
    before: &[SnapNode],
    after: &[SnapNode],
    before_roots: &[usize],
    after_roots: &[usize],
    b_to_a: &[Option<usize>],
    bi: usize,
    ai: usize,
) -> bool {
    let b_sibs = match before[bi].parent {
        Some(bp) => before[bp].children.as_slice(),
        None => before_roots,
    };
    let a_sibs = match after[ai].parent {
        Some(ap) => after[ap].children.as_slice(),
        None => after_roots,
    };
    let b_rank = b_sibs
        .iter()
        .copied()
        .filter(|&x| b_to_a[x].is_some_and(|ax| a_sibs.contains(&ax)))
        .position(|x| x == bi);
    let a_rank = a_sibs
        .iter()
        .copied()
        .filter(|&x| b_sibs.iter().any(|&bx| b_to_a[bx] == Some(x)))
        .position(|x| x == ai);
    b_rank != a_rank
}

fn diff_fields(b: &SnapNode, a: &SnapNode) -> Vec<FieldChange> {
    let mut out = Vec::new();
    if b.type_id != a.type_id {
        out.push(FieldChange::Type {
            old: b.type_id.clone(),
            new: a.type_id.clone(),
        });
    }
    if b.name != a.name {
        out.push(FieldChange::Name {
            old: b.name.clone(),
            new: a.name.clone(),
        });
    }
    // Ports in after order, then removed ports.
    for (k, av) in &a.ports {
        match b.ports.iter().find(|(bk, _)| bk == k) {
            Some((_, bv)) if bv != av => out.push(FieldChange::Port {
                name: k.clone(),
                old: Some(bv.clone()),
                new: Some(av.clone()),
            }),
            None => out.push(FieldChange::Port {
                name: k.clone(),
                old: None,
                new: Some(av.clone()),
            }),
            _ => {}
        }
    }
    for (k, bv) in &b.ports {
        if !a.ports.iter().any(|(ak, _)| ak == k) {
            out.push(FieldChange::Port {
                name: k.clone(),
                old: Some(bv.clone()),
                new: None,
            });
        }
    }
    // Conditions.
    for (k, av) in &a.conditions {
        match b.conditions.iter().find(|(bk, _)| bk == k) {
            Some((_, bv)) if bv != av => out.push(FieldChange::Condition {
                name: k.clone(),
                old: Some(bv.clone()),
                new: Some(av.clone()),
            }),
            None => out.push(FieldChange::Condition {
                name: k.clone(),
                old: None,
                new: Some(av.clone()),
            }),
            _ => {}
        }
    }
    for (k, bv) in &b.conditions {
        if !a.conditions.iter().any(|(ak, _)| ak == k) {
            out.push(FieldChange::Condition {
                name: k.clone(),
                old: Some(bv.clone()),
                new: None,
            });
        }
    }
    if b.autoremap != a.autoremap {
        out.push(FieldChange::Autoremap {
            old: b.autoremap.clone(),
            new: a.autoremap.clone(),
        });
    }
    if b.note != a.note {
        out.push(FieldChange::Note {
            old: b.note.clone(),
            new: a.note.clone(),
        });
    }
    out
}

fn build_removed(
    before: &[SnapNode],
    bi: usize,
    anchor_parent: Option<NodeId>,
    b_to_a: &[Option<usize>],
) -> RemovedNode {
    let b = &before[bi];
    let children = b
        .children
        .iter()
        .copied()
        .filter(|&c| b_to_a[c].is_none())
        .map(|c| build_removed(before, c, None, b_to_a))
        .collect();
    RemovedNode {
        label: b.label.clone(),
        type_id: b.type_id.clone(),
        ports: b.ports.clone(),
        conditions: b.conditions.clone(),
        anchor_parent,
        sibling_index: b.sibling_index,
        children,
    }
}

/// One line in a unified text diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    /// Unchanged context line.
    Context(String),
    /// Line present only in `before`.
    Removed(String),
    /// Line present only in `after`.
    Added(String),
}

/// One hunk of a unified text diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    /// 1-based starting line in `before`.
    pub old_start: usize,
    /// Number of lines from `before` in this hunk.
    pub old_count: usize,
    /// 1-based starting line in `after`.
    pub new_start: usize,
    /// Number of lines from `after` in this hunk.
    pub new_count: usize,
    /// The lines of this hunk.
    pub lines: Vec<DiffLine>,
}

/// Computes unified diff hunks between `before` and `after` with `context`
/// unchanged lines around each change.
pub fn diff_lines(before: &str, after: &str, context: usize) -> Vec<DiffHunk> {
    if before == after {
        return Vec::new();
    }
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();

    // Trim common prefix and suffix to keep the DP table small on large files.
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    let mut ops: Vec<DiffLine> = Vec::with_capacity(a.len() + b.len());
    for line in &a[..prefix] {
        ops.push(DiffLine::Context((*line).to_owned()));
    }

    // Standard LCS for normal-sized middle regions; fallback to simple replace if huge.
    const MAX_CELLS: usize = 4_000_000;
    if a_mid.len().saturating_mul(b_mid.len()) <= MAX_CELLS {
        let m = a_mid.len();
        let n = b_mid.len();
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if a_mid[i] == b_mid[j] {
                ops.push(DiffLine::Context(a_mid[i].to_owned()));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                ops.push(DiffLine::Removed(a_mid[i].to_owned()));
                i += 1;
            } else {
                ops.push(DiffLine::Added(b_mid[j].to_owned()));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffLine::Removed(a_mid[i].to_owned()));
            i += 1;
        }
        while j < n {
            ops.push(DiffLine::Added(b_mid[j].to_owned()));
            j += 1;
        }
    } else {
        for line in a_mid {
            ops.push(DiffLine::Removed((*line).to_owned()));
        }
        for line in b_mid {
            ops.push(DiffLine::Added((*line).to_owned()));
        }
    }

    for line in &a[a.len() - suffix..] {
        ops.push(DiffLine::Context((*line).to_owned()));
    }

    // Group non-context runs into hunks with `context` lines around them.
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| !matches!(op, DiffLine::Context(_)))
        .map(|(i, _)| i)
        .collect();
    if change_indices.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let start = idx.saturating_sub(context);
        let end = (idx + context + 1).min(ops.len());
        if let Some(last) = ranges.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            ranges.push((start, end));
        }
    }

    // Map each op index to 1-based (old_line, new_line) before it.
    let mut old_pos = Vec::with_capacity(ops.len() + 1);
    let mut new_pos = Vec::with_capacity(ops.len() + 1);
    let (mut o, mut n) = (1usize, 1usize);
    for op in &ops {
        old_pos.push(o);
        new_pos.push(n);
        match op {
            DiffLine::Context(_) => {
                o += 1;
                n += 1;
            }
            DiffLine::Removed(_) => o += 1,
            DiffLine::Added(_) => n += 1,
        }
    }
    old_pos.push(o);
    new_pos.push(n);

    ranges
        .into_iter()
        .map(|(start, end)| {
            let lines = ops[start..end].to_vec();
            let old_count = lines
                .iter()
                .filter(|l| !matches!(l, DiffLine::Added(_)))
                .count();
            let new_count = lines
                .iter()
                .filter(|l| !matches!(l, DiffLine::Removed(_)))
                .count();
            DiffHunk {
                old_start: old_pos[start],
                old_count,
                new_start: new_pos[start],
                new_count,
                lines,
            }
        })
        .collect()
}

/// Formats unified diff text (`--- a/name`, `+++ b/name`, `@@ ... @@`).
pub fn format_unified_diff(name: &str, hunks: &[DiffHunk]) -> String {
    if hunks.is_empty() {
        return String::new();
    }
    let mut out = format!("--- a/{name}\n+++ b/{name}\n");
    for hunk in hunks {
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
        ));
        for line in &hunk.lines {
            match line {
                DiffLine::Context(t) => {
                    out.push(' ');
                    out.push_str(t);
                    out.push('\n');
                }
                DiffLine::Removed(t) => {
                    out.push('-');
                    out.push_str(t);
                    out.push('\n');
                }
                DiffLine::Added(t) => {
                    out.push('+');
                    out.push_str(t);
                    out.push('\n');
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(xml: &str) -> BtFile {
        BtFile::parse(xml, None).unwrap()
    }

    #[test]
    fn semantic_diff_detects_added_modified_moved_and_removed_nodes() {
        let before_xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <Action ID="MoveTo" name="move" speed="0.5"/>
      <Action ID="OldStep" name="drop_me"/>
      <Action ID="Stay" name="stay"/>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let after_xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <Action ID="Stay" name="stay"/>
      <Action ID="MoveTo" name="move" speed="0.3" _skipIf="done == true"/>
      <Action ID="NewStep" name="added"/>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let bf = parse(before_xml);
        let af = parse(after_xml);
        let fd = diff_bt_files(FileId(0), "main.xml", Some(&bf), &af, before_xml, after_xml);
        assert_eq!(fd.trees.len(), 1);
        let td = &fd.trees[0];
        let (added, modified, moved, removed) = td.counts();
        assert_eq!((added, modified, moved, removed), (1, 1, 1, 1), "{td:?}");

        let mod_node = td
            .nodes
            .values()
            .find(|n| {
                matches!(
                    n.kind,
                    NodeDiffKind::Modified | NodeDiffKind::MovedAndModified
                )
            })
            .unwrap();
        assert_eq!(mod_node.label, "move");
        assert_eq!(mod_node.kind, NodeDiffKind::MovedAndModified);
        assert!(mod_node.move_info.is_some());
        assert!(mod_node.changes.contains(&FieldChange::Port {
            name: "speed".into(),
            old: Some("0.5".into()),
            new: Some("0.3".into()),
        }));
        assert!(mod_node.changes.contains(&FieldChange::Condition {
            name: "_skipIf".into(),
            old: None,
            new: Some("done == true".into()),
        }));

        assert_eq!(td.removed.len(), 1);
        assert_eq!(td.removed[0].label, "drop_me");
        assert!(td.removed[0].anchor_parent.is_some());

        let text = format_unified_diff("main.xml", &fd.xml_hunks);
        assert!(text.contains("-      <Action ID=\"OldStep\" name=\"drop_me\"/>"));
        assert!(text.contains("+      <Action ID=\"NewStep\" name=\"added\"/>"));
    }

    #[test]
    fn semantic_diff_handles_wrapping_in_decorator() {
        let before_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <Action ID="Pick" name="pick" goal="{p}"/>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let after_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <RetryUntilSuccessful num_attempts="3">
        <Action ID="Pick" name="pick" goal="{p}"/>
      </RetryUntilSuccessful>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let bf = parse(before_xml);
        let af = parse(after_xml);
        let td = diff_tree_elements(
            "Main",
            bf.doc(),
            bf.tree("Main").unwrap().element,
            af.doc(),
            af.tree("Main").unwrap().element,
        );
        // RetryUntilSuccessful is Added, Pick is Moved (not removed+re-added!).
        let (added, modified, moved, removed) = td.counts();
        assert_eq!((added, modified, moved, removed), (1, 0, 1, 0), "{td:?}");
        let moved_node = td
            .nodes
            .values()
            .find(|n| n.kind == NodeDiffKind::Moved)
            .unwrap();
        assert_eq!(
            moved_node.move_info.as_ref().unwrap().summary(),
            "moved: root -> RetryUntilSuccessful"
        );
    }

    #[test]
    fn semantic_diff_matches_unnamed_and_renamed_nodes_that_moved_and_changed() {
        let before_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <MoveTo target="bin_a" speed="0.5"/>
      <GraspPart name="old_grasp" force="10.0"/>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let after_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <RetryUntilSuccessful num_attempts="3">
        <Sequence name="inner">
          <MoveTo target="bin_a" speed="0.25"/>
          <GraspPart name="new_grasp" force="15.0"/>
        </Sequence>
      </RetryUntilSuccessful>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let bf = parse(before_xml);
        let af = parse(after_xml);
        let td = diff_tree_elements(
            "Main",
            bf.doc(),
            bf.tree("Main").unwrap().element,
            af.doc(),
            af.tree("Main").unwrap().element,
        );
        // Retry + inner are Added; MoveTo (unnamed!) and GraspPart (renamed!) are BOTH MovedAndModified!
        assert_eq!(td.counts_detailed(), (2, 0, 0, 2, 0), "{td:?}");
        for nd in td
            .nodes
            .values()
            .filter(|n| n.kind == NodeDiffKind::MovedAndModified)
        {
            let lines = nd.detail_lines();
            assert!(
                lines.iter().any(|l| l == "moved: root -> inner"),
                "expected move detail for {}: {lines:?}",
                nd.label
            );
        }
    }

    #[test]
    fn semantic_diff_matches_wrapped_container_with_edited_children() {
        let before_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence>
      <MoveTo name="m1" speed="0.5"/>
      <PlacePart name="p1" bin="out_1"/>
    </Sequence>
  </BehaviorTree>
</root>"#;
        let after_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <RetryUntilSuccessful num_attempts="2">
      <Sequence>
        <MoveTo name="m1" speed="0.2"/>
        <PlacePart name="p1" bin="out_1"/>
      </Sequence>
    </RetryUntilSuccessful>
  </BehaviorTree>
</root>"#;
        let bf = parse(before_xml);
        let af = parse(after_xml);
        let td = diff_tree_elements(
            "Main",
            bf.doc(),
            bf.tree("Main").unwrap().element,
            af.doc(),
            af.tree("Main").unwrap().element,
        );
        // Retry is Added, unnamed Sequence is Moved (not removed!), m1 is Modified (under same Sequence!), p1 is untouched!
        assert_eq!(td.counts_detailed(), (1, 1, 1, 0, 0), "{td:?}");
    }
}
