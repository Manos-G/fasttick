//! Create a SubTree from selected nodes, and rename SubTree ports/remappings.

use crate::bt::names::is_allowed_port_name;
use crate::bt::{AttributeClass, NodeView, PortValue};
use crate::models::{
    ModelSource, NodeKind, NodeModel, PortDirection, PortModel, find_model_element,
};
use crate::project::{FileId, Project};
use crate::script::{count_identifier, rename_identifier};
use crate::xml::{Change, Document, NodeId, is_valid_name};

use super::editor::{Editor, element_index, node_place, top_most};
use super::error::CommandError;
use super::nodes::move_pretty;

/// The built-in node types with a script in a port: `Script` (`code`),
/// `ScriptCondition` (`code`) and `Precondition` (`if`).
const SCRIPT_NODE_TYPES: [&str; 3] = ["Script", "ScriptCondition", "Precondition"];

/// The result of [`Editor::create_subtree_from_selection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSubTree {
    /// The new `<BehaviorTree>` element.
    pub tree: NodeId,
    /// The new `<SubTree>` node at the old place of the selected nodes.
    pub subtree_node: NodeId,
    /// The `<Sequence>` that holds the selected nodes in the new tree, or
    /// `None` if one node was selected (it is then the root node of the
    /// new tree).
    pub sequence: Option<NodeId>,
    /// The blackboard keys that the SubTree node remaps, in the order of
    /// their first use.
    pub remapped_keys: Vec<String>,
    /// True if the SubTree node got `_autoremap="true"`, because a moved
    /// SubTree node uses `_autoremap="true"`: the keys of its tree are not
    /// known here.
    pub autoremap: bool,
    /// The moved nodes with a script: a pre-condition or a post-condition,
    /// or a `Script`, `ScriptCondition` or `Precondition` node. The command
    /// does not read scripts, so it does not remap their variables; check
    /// these nodes.
    pub script_nodes: Vec<NodeId>,
}

/// What the moved nodes use.
#[derive(Debug, Default)]
struct Usage {
    keys: Vec<String>,
    autoremap: bool,
    script_nodes: Vec<NodeId>,
}

/// Finds the blackboard keys that the subtrees of `tops` use in port
/// values (and SubTree remappings), in document order.
///
/// - `{key}` uses `key`; `{=}` (and `=` for a node that is not a SubTree)
///   uses the port name ([`crate::bt::PortValue::blackboard_key`]).
/// - `{@key}` uses the root blackboard. A SubTree cannot change that, so
///   such keys do not need a remapping (`Blackboard::getEntry` in
///   `src/blackboard.cpp`).
fn usage(doc: &Document, tops: &[NodeId]) -> Usage {
    let mut usage = Usage::default();
    for &top in tops {
        for node in doc.descendants(top) {
            let Some(view) = NodeView::new(doc, node) else {
                continue;
            };
            if view.is_subtree() && view.autoremap() == Some(Ok(true)) {
                usage.autoremap = true;
            }
            let mut script = view
                .type_id()
                .is_some_and(|t| SCRIPT_NODE_TYPES.contains(&t));
            for attribute in view.attributes() {
                match attribute.class {
                    AttributeClass::Port => {
                        let key = view
                            .port_value(attribute.name)
                            .and_then(|v| v.blackboard_key(attribute.name));
                        if let Some(key) = key
                            && !key.starts_with('@')
                            && !usage.keys.iter().any(|k| *k == key)
                        {
                            usage.keys.push(key.into_owned());
                        }
                    }
                    AttributeClass::PreCondition(_) | AttributeClass::PostCondition(_) => {
                        script = true;
                    }
                    _ => {}
                }
            }
            if script {
                usage.script_nodes.push(node);
            }
        }
    }
    usage
}

impl Editor<'_> {
    /// Moves selected sibling nodes into a new tree and puts a SubTree node
    /// at their place.
    ///
    /// - The selected nodes must have the same parent and be next to each
    ///   other (comments between them are allowed). A node whose ancestor is
    ///   also selected moves with the ancestor.
    /// - The new `<BehaviorTree ID="tree_id">` goes into the same file
    ///   (see [`Editor::add_tree`]). One node becomes its root node; several
    ///   nodes go into a new `<Sequence>`, in their order.
    /// - The new `<SubTree ID="tree_id">` node remaps each blackboard key
    ///   that the moved nodes use: `key="{key}"`. BT.CPP then connects the
    ///   key in the new tree to the same key in the old blackboard
    ///   (`recursivelyCreateSubtree` in `src/xml_parsing.cpp`). Keys of the
    ///   root blackboard (`{@key}`) need no remapping.
    /// - If keys are remapped, the file gets a `<SubTree ID="tree_id">`
    ///   model with one in/out port for each key.
    ///
    /// The command refuses keys that BT.CPP cannot remap: a remapping is an
    /// attribute, so the key must be an allowed port name
    /// (`IsAllowedPortName`). If a moved SubTree node uses `_autoremap`, the
    /// new SubTree node gets `_autoremap="true"` too, and only private keys
    /// (`_key`, which `_autoremap` skips) are refused.
    pub fn create_subtree_from_selection(
        &mut self,
        file: FileId,
        nodes: &[NodeId],
        tree_id: &str,
    ) -> Result<NewSubTree, CommandError> {
        self.atomic("Create SubTree", |ed| {
            if nodes.is_empty() {
                return Err(CommandError::EmptySelection);
            }
            for &node in nodes {
                node_place(ed.project(), file, node)?;
            }
            let doc = ed.doc(file)?;
            let tops = top_most(doc, nodes);
            let parent = doc.parent(tops[0]).ok_or(CommandError::NoParent(tops[0]))?;
            let mut positions = Vec::with_capacity(tops.len());
            for &node in &tops {
                if doc.parent(node) != Some(parent) {
                    return Err(CommandError::NotSiblings);
                }
                positions.push(element_index(doc, node).unwrap_or(0));
            }
            if positions.windows(2).any(|w| w[1] != w[0] + 1) {
                return Err(CommandError::NotContiguous);
            }
            let first_index = positions[0];
            let usage = usage(doc, &tops);
            let (mappable, unmappable): (Vec<String>, Vec<String>) = usage
                .keys
                .into_iter()
                .partition(|k| is_allowed_port_name(k));
            let refused: Vec<String> = if usage.autoremap {
                // `_autoremap` covers the other keys, but not private keys
                // (`IsPrivateKey` in `src/blackboard.cpp`).
                unmappable
                    .into_iter()
                    .filter(|k| k.starts_with('_'))
                    .collect()
            } else {
                unmappable
            };
            if !refused.is_empty() {
                return Err(CommandError::KeysNotRemappable(refused));
            }
            ed.check_new_tree_id(tree_id)?;
            if ed
                .synced()
                .registry()
                .lookup_declared(file, tree_id)
                .is_some()
            {
                return Err(CommandError::ModelExists(tree_id.to_owned()));
            }

            let tree = ed.add_tree(file, tree_id)?;
            let sequence = if tops.len() > 1 {
                let sequence = ed.alloc(file, |doc| Ok(doc.create_element("Sequence")?))?;
                ed.xml(file, |doc| {
                    Ok(((), doc.insert_element_pretty(tree, 0, sequence)?))
                })?;
                Some(sequence)
            } else {
                None
            };
            let container = sequence.unwrap_or(tree);
            for (i, &node) in tops.iter().enumerate() {
                ed.xml(file, |doc| move_pretty(doc, node, container, i))?;
            }
            let subtree_node = ed.alloc(file, |doc| {
                let e = doc.create_element("SubTree")?;
                doc.set_attribute(e, "ID", tree_id)?;
                for key in &mappable {
                    doc.set_attribute(e, key, &format!("{{{key}}}"))?;
                }
                if usage.autoremap {
                    doc.set_attribute(e, "_autoremap", "true")?;
                }
                Ok(e)
            })?;
            ed.xml(file, |doc| {
                Ok((
                    (),
                    doc.insert_element_pretty(parent, first_index, subtree_node)?,
                ))
            })?;
            if !mappable.is_empty() {
                let mut model = NodeModel::new(tree_id, NodeKind::SubTree);
                model.ports = mappable
                    .iter()
                    .map(|k| PortModel::new(k.clone(), PortDirection::InOut))
                    .collect();
                ed.add_model(file, &model)?;
            }
            Ok(NewSubTree {
                tree,
                subtree_node,
                sequence,
                remapped_keys: mappable,
                autoremap: usage.autoremap,
                script_nodes: usage.script_nodes,
            })
        })
    }

    /// Renames a port/remapping of a `<SubTree>` node from `old_name` to
    /// `new_name`.
    ///
    /// - With [`RenamePortScope::SubTreeNodeOnly`], only the attribute on this
    ///   `<SubTree>` node is renamed (preserving its position, quotes and white
    ///   space; `{=}` becomes `{old_name}` so the parent blackboard connection
    ///   stays intact).
    /// - With [`RenamePortScope::SubTreeAndTree`], the command also updates:
    ///   - every other `<SubTree ID="...">` instance in the project that
    ///     resolves to the same target tree and has an attribute `old_name`;
    ///   - every occurrence of the blackboard key `old_name` inside the target
    ///     `<BehaviorTree>` (its nodes and unconnected nodes):
    ///     - port values `{old_name}` and `{=}` / `=` on ports named `old_name`
    ///       become `{new_name}` (`{@old_name}` is root-scoped and untouched);
    ///     - pre-/post-condition scripts and `Script`/`ScriptCondition`/`Precondition`
    ///       script ports replace identifier `old_name` with `new_name` when
    ///       `new_name` is a valid script identifier;
    ///   - a declared port named `old_name` in the target SubTree's
    ///     `<TreeNodesModel>` entry (in an editable project file), if
    ///     `new_name` is not already declared there.
    pub fn rename_subtree_port(
        &mut self,
        file: FileId,
        node: NodeId,
        old_name: &str,
        new_name: &str,
        scope: RenamePortScope,
    ) -> Result<RenamedSubTreePort, CommandError> {
        self.atomic("Rename SubTree port", |ed| {
            node_place(ed.project(), file, node)?;
            if !is_allowed_port_name(new_name) {
                return Err(CommandError::NotAPortName(new_name.to_owned()));
            }
            if !is_valid_name(new_name) {
                return Err(CommandError::InvalidAttributeName(new_name.to_owned()));
            }
            let view = ed.view(file, node)?;
            if !view.is_subtree() {
                return Err(CommandError::NotASubTree(node));
            }
            if old_name == new_name {
                return Ok(RenamedSubTreePort::default());
            }

            let element = view.element();
            let has_old_attr = element.attribute_index(old_name).is_some();
            if has_old_attr && element.attribute_index(new_name).is_some() {
                return Err(CommandError::PortAlreadyExists(new_name.to_owned()));
            }
            let tree_id = view.subtree_id().map(str::to_owned);

            let mut result = RenamedSubTreePort::default();

            // Collect target-tree, other call-site, and model edits before mutating.
            let mut target_file: Option<FileId> = None;
            let mut value_edits: Vec<(NodeId, String, String, bool)> = Vec::new();
            let mut other_calls: Vec<(FileId, NodeId)> = Vec::new();
            let mut model_port_edit: Option<(FileId, NodeId)> = None;

            if scope == RenamePortScope::SubTreeAndTree
                && let Some(tree_id) = tree_id.as_deref()
            {
                let project = ed.synced();
                if let Some(target) = project.find_tree_from(file, tree_id)
                    && let Some(bt) = project.file(target.file)
                    && let Some(entry) = project.tree(target)
                {
                    target_file = Some(target.file);
                    let doc = bt.doc();
                    let nodes = target_tree_nodes(project, target.file, entry.element, tree_id);
                    for n in nodes {
                        let Some(nv) = NodeView::new(doc, n) else {
                            continue;
                        };
                        for attr in nv.attributes() {
                            match attr.class {
                                AttributeClass::Port => {
                                    if matches_port_key(&nv, attr.name, old_name) {
                                        value_edits.push((
                                            n,
                                            attr.name.to_owned(),
                                            format!("{{{new_name}}}"),
                                            false,
                                        ));
                                    } else if is_script_port(&nv, attr.name)
                                        && matches!(
                                            nv.port_value(attr.name),
                                            Some(PortValue::Literal(_))
                                        )
                                        && let Some(rewritten) =
                                            rename_identifier(attr.value, old_name, new_name)
                                    {
                                        value_edits.push((
                                            n,
                                            attr.name.to_owned(),
                                            rewritten,
                                            true,
                                        ));
                                    }
                                }
                                AttributeClass::PreCondition(_)
                                | AttributeClass::PostCondition(_) => {
                                    if let Some(rewritten) =
                                        rename_identifier(attr.value, old_name, new_name)
                                    {
                                        value_edits.push((
                                            n,
                                            attr.name.to_owned(),
                                            rewritten,
                                            true,
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    other_calls =
                        other_subtree_call_sites(project, file, node, target, tree_id, old_name);
                    for &(other_file, other_node) in &other_calls {
                        if let Some(other_bt) = project.file(other_file)
                            && other_bt.doc().attribute(other_node, new_name).is_some()
                        {
                            return Err(CommandError::PortAlreadyExists(new_name.to_owned()));
                        }
                    }
                }
                model_port_edit = find_editable_subtree_model_port(
                    project, file, tree_id, old_name,
                )
                .filter(|&(mf, _)| {
                    find_editable_subtree_model_port(project, file, tree_id, new_name)
                        .is_none_or(|(other_f, _)| other_f != mf)
                });
            }

            // Apply value edits inside the target tree first, before renaming
            // SubTree port attributes.
            if let Some(tf) = target_file {
                for (target_node, attr_name, new_val, is_script) in value_edits {
                    ed.set_attribute_raw(tf, target_node, &attr_name, &new_val)?;
                    if is_script {
                        result.scripts_changed += 1;
                    } else {
                        result.ports_changed += 1;
                    }
                }
            }

            if has_old_attr {
                rename_subtree_attr(ed, file, node, old_name, new_name)?;
                result.subtree_node_changed = true;
            }

            for (other_file, other_node) in other_calls {
                rename_subtree_attr(ed, other_file, other_node, old_name, new_name)?;
                result.other_call_sites_changed += 1;
            }

            if let Some((model_file, port_el)) = model_port_edit {
                ed.set_attribute_raw(model_file, port_el, "name", new_name)?;
                result.model_port_changed = true;
            }

            Ok(result)
        })
    }
}

/// Renames attribute `old_name` to `new_name` in-place on a `<SubTree>` node,
/// expanding `{=}` to `{old_name}` so the parent blackboard binding is kept.
fn rename_subtree_attr(
    ed: &mut Editor<'_>,
    file: FileId,
    node: NodeId,
    old_name: &str,
    new_name: &str,
) -> Result<(), CommandError> {
    let view = ed.view(file, node)?;
    let Some(index) = view.element().attribute_index(old_name) else {
        return Ok(());
    };
    let old_attr = view.element().attributes()[index].clone();
    let mut new_attr = old_attr.renamed(new_name);
    if old_attr.value() == "{=}" {
        new_attr = new_attr.with_value(&format!("{{{old_name}}}"));
    }
    ed.apply_change(
        file,
        Change::ReplaceAttribute {
            node,
            index,
            attribute: new_attr,
        },
    )
}

/// How far [`Editor::rename_subtree_port`] propagates a port rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenamePortScope {
    /// Only rename the port/remapping attribute on the `<SubTree>` node.
    SubTreeNodeOnly,
    /// Rename on this `<SubTree>` node, all other `<SubTree>` instances that
    /// resolve to the same tree, every occurrence of the key inside the target
    /// `<BehaviorTree>`, and its declared `<TreeNodesModel>` port if editable.
    SubTreeAndTree,
}

/// Where a SubTree port key is used in its target `<BehaviorTree>` and across
/// other `<SubTree>` instances.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubTreePortUses {
    /// True if the target `<BehaviorTree>` exists in the project.
    pub tree_found: bool,
    /// Number of port attribute values in the target tree that use this key.
    pub ports: usize,
    /// Number of condition or script attributes in the target tree that
    /// reference this key as an identifier.
    pub scripts: usize,
    /// Number of other `<SubTree>` instances in the project that resolve to
    /// the same target tree and have this port attribute set.
    pub other_call_sites: usize,
    /// True if the target SubTree has a declared `<TreeNodesModel>` port with
    /// this name in an editable project file.
    pub model_port: bool,
}

impl SubTreePortUses {
    /// Total number of node attributes (ports + conditions/scripts) in the
    /// target tree that use this key.
    pub fn total_in_tree(&self) -> usize {
        self.ports + self.scripts
    }
}

/// The result of [`Editor::rename_subtree_port`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenamedSubTreePort {
    /// True if the attribute on the `<SubTree>` node was renamed.
    pub subtree_node_changed: bool,
    /// Number of other `<SubTree>` instances whose port attribute was renamed.
    pub other_call_sites_changed: usize,
    /// Number of port attribute values changed in the target tree.
    pub ports_changed: usize,
    /// Number of condition or script attributes changed in the target tree.
    pub scripts_changed: usize,
    /// True if a declared `<TreeNodesModel>` port of the target SubTree was
    /// renamed.
    pub model_port_changed: bool,
}

impl RenamedSubTreePort {
    /// Total number of node attributes changed in the target tree.
    pub fn total_in_tree(&self) -> usize {
        self.ports_changed + self.scripts_changed
    }
}

/// Counts where `port` is used in the target `<BehaviorTree>` and in other
/// `<SubTree>` instances that resolve to the same target tree.
pub fn count_subtree_port_uses(
    project: &Project,
    file: FileId,
    node: NodeId,
    tree_id: &str,
    port: &str,
) -> SubTreePortUses {
    let mut uses = SubTreePortUses::default();
    if let Some(target) = project.find_tree_from(file, tree_id)
        && let Some(bt) = project.file(target.file)
        && let Some(entry) = project.tree(target)
    {
        uses.tree_found = true;
        let doc = bt.doc();
        for n in target_tree_nodes(project, target.file, entry.element, tree_id) {
            let Some(nv) = NodeView::new(doc, n) else {
                continue;
            };
            for attr in nv.attributes() {
                match attr.class {
                    AttributeClass::Port => {
                        if matches_port_key(&nv, attr.name, port) {
                            uses.ports += 1;
                        } else if is_script_port(&nv, attr.name)
                            && matches!(nv.port_value(attr.name), Some(PortValue::Literal(_)))
                            && count_identifier(attr.value, port) > 0
                        {
                            uses.scripts += 1;
                        }
                    }
                    AttributeClass::PreCondition(_) | AttributeClass::PostCondition(_)
                        if count_identifier(attr.value, port) > 0 =>
                    {
                        uses.scripts += 1;
                    }
                    _ => {}
                }
            }
        }
        uses.other_call_sites =
            other_subtree_call_sites(project, file, node, target, tree_id, port).len();
    }
    uses.model_port = find_editable_subtree_model_port(project, file, tree_id, port).is_some();
    uses
}

/// Other `<SubTree ID="tree_id">` nodes across the project that resolve to
/// `target` and have an attribute named `port_name`, excluding `(file, node)`.
fn other_subtree_call_sites(
    project: &Project,
    file: FileId,
    node: NodeId,
    target: crate::project::TreeRef,
    tree_id: &str,
    port_name: &str,
) -> Vec<(FileId, NodeId)> {
    let mut out = Vec::new();
    for f in project.file_ids() {
        if project.find_tree_from(f, tree_id) != Some(target) {
            continue;
        }
        let Some(bt) = project.file(f) else {
            continue;
        };
        let doc = bt.doc();
        let mut tops: Vec<NodeId> = bt.trees().iter().map(|t| t.element).collect();
        tops.extend(
            project
                .all_unconnected()
                .filter(|(uf, _, _)| *uf == f)
                .map(|(_, _, u)| u.node),
        );
        for top in tops {
            for candidate in doc.descendants(top) {
                if (f, candidate) == (file, node) {
                    continue;
                }
                if doc.name(candidate) == Some("SubTree")
                    && doc.attribute(candidate, "ID") == Some(tree_id)
                    && doc.attribute(candidate, port_name).is_some()
                {
                    out.push((f, candidate));
                }
            }
        }
    }
    out
}

/// All tree node elements of a `<BehaviorTree>` (its descendants, skipping the
/// `<BehaviorTree>` element itself, plus its unconnected nodes and their
/// descendants).
fn target_tree_nodes(
    project: &Project,
    file: FileId,
    tree_element: NodeId,
    tree_id: &str,
) -> Vec<NodeId> {
    let Some(bt) = project.file(file) else {
        return Vec::new();
    };
    let doc = bt.doc();
    let mut out: Vec<NodeId> = doc
        .descendants(tree_element)
        .filter(|&n| n != tree_element)
        .collect();
    for item in project.unconnected(file, tree_id) {
        out.extend(doc.descendants(item.node));
    }
    out
}

/// True if `attr_name` on `view` is a port attribute whose blackboard key is
/// the local key `key` (not root-scoped `{@key}`).
fn matches_port_key(view: &NodeView<'_>, attr_name: &str, key: &str) -> bool {
    match view.port_value(attr_name) {
        Some(PortValue::BlackboardRef {
            key: k,
            root_scope: false,
        }) => k == key,
        Some(PortValue::SameName) => attr_name == key,
        _ => false,
    }
}

/// True for built-in ports that hold a BT.CPP script: `code` on `Script` and
/// `ScriptCondition`, and `if` on `Precondition`.
fn is_script_port(view: &NodeView<'_>, attr_name: &str) -> bool {
    matches!(
        (view.type_id(), attr_name),
        (Some("Script" | "ScriptCondition"), "code") | (Some("Precondition"), "if")
    )
}

/// Finds the `<input_port|output_port|inout_port name="port_name">` element
/// inside the declared `<SubTree ID="tree_id">` model in an editable project
/// file, if any.
fn find_editable_subtree_model_port(
    project: &Project,
    file: FileId,
    tree_id: &str,
    port_name: &str,
) -> Option<(FileId, NodeId)> {
    let (model, ModelSource::File(model_file)) = project.lookup_model(file, tree_id)? else {
        return None;
    };
    if model.kind != NodeKind::SubTree {
        return None;
    }
    let doc = project.file(model_file)?.doc();
    let model_el = find_model_element(doc, tree_id)?;
    let port_el = doc.element_children(model_el).find(|&child| {
        doc.name(child).and_then(PortDirection::from_tag).is_some()
            && doc.attribute(child, "name") == Some(port_name)
    })?;
    Some((model_file, port_el))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bt::BtFile;
    use crate::edit::History;

    fn project_from(xml: &str) -> (Project, FileId) {
        Project::with_file("test", BtFile::parse(xml, None).unwrap())
    }

    fn find_tag(project: &Project, file: FileId, tag: &str) -> NodeId {
        let doc = project.file(file).unwrap().doc();
        doc.descendants(doc.root())
            .find(|&n| doc.name(n) == Some(tag))
            .unwrap()
    }

    #[test]
    fn rename_subtree_port_only_parent_node() {
        let xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <SubTree ID="Child" goal='{pose}' other="1"/>
  </BehaviorTree>
  <BehaviorTree ID="Child">
    <Move target="{goal}"/>
  </BehaviorTree>
</root>"#;
        let (mut project, file) = project_from(xml);
        let sub = find_tag(&project, file, "SubTree");
        let mut history = History::new();
        let res = history
            .run(&mut project, |ed| {
                ed.rename_subtree_port(
                    file,
                    sub,
                    "goal",
                    "target_pose",
                    RenamePortScope::SubTreeNodeOnly,
                )
            })
            .unwrap();
        assert_eq!(
            res,
            RenamedSubTreePort {
                subtree_node_changed: true,
                other_call_sites_changed: 0,
                ports_changed: 0,
                scripts_changed: 0,
                model_port_changed: false,
            }
        );
        let out = project.file(file).unwrap().to_xml_string();
        assert!(
            out.contains(r#"<SubTree ID="Child" target_pose='{pose}' other="1"/>"#),
            "{out}"
        );
        assert!(out.contains(r#"<Move target="{goal}"/>"#), "{out}");

        // Undo restores exact original bytes.
        history.undo(&mut project).unwrap();
        assert_eq!(project.file(file).unwrap().to_xml_string(), xml);
    }

    #[test]
    fn rename_subtree_port_everywhere_in_tree_and_model() {
        let xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence>
      <SubTree ID="Child" goal="{=}" keep="1"/>
      <SubTree ID="Child" goal="{other_pose}"/>
    </Sequence>
  </BehaviorTree>
  <BehaviorTree ID="Child">
    <Sequence _skipIf="goal == 0 && @goal == 1" _onSuccess="goal := goal + 1">
      <Move target="{goal}" same_literal="goal" root_ref="{@goal}"/>
      <Pick goal="{=}"/>
      <Script code="goal := 2; msg := 'goal'"/>
      <SubTree ID="Inner" p="{goal}" goal="{=}" lit="="/>
    </Sequence>
  </BehaviorTree>
  <BehaviorTree ID="Inner">
    <AlwaysSuccess/>
  </BehaviorTree>
  <TreeNodesModel>
    <SubTree ID="Child">
      <inout_port name="goal" type="Pose"/>
    </SubTree>
  </TreeNodesModel>
</root>"#;
        let (mut project, file) = project_from(xml);
        let sub = find_tag(&project, file, "SubTree");
        let uses = count_subtree_port_uses(&project, file, sub, "Child", "goal");
        assert_eq!(
            uses,
            SubTreePortUses {
                tree_found: true,
                ports: 4,   // Move target, Pick goal={=}, Inner p, Inner goal={=}
                scripts: 3, // _skipIf, _onSuccess, Script code
                other_call_sites: 1,
                model_port: true,
            }
        );

        let mut history = History::new();
        let res = history
            .run(&mut project, |ed| {
                ed.rename_subtree_port(
                    file,
                    sub,
                    "goal",
                    "target_pose",
                    RenamePortScope::SubTreeAndTree,
                )
            })
            .unwrap();
        assert_eq!(
            res,
            RenamedSubTreePort {
                subtree_node_changed: true,
                other_call_sites_changed: 1,
                ports_changed: 4,
                scripts_changed: 3,
                model_port_changed: true,
            }
        );
        let out = project.file(file).unwrap().to_xml_string();
        // First SubTree expands {=} -> {goal} so parent binding is preserved.
        assert!(
            out.contains(r#"<SubTree ID="Child" target_pose="{goal}" keep="1"/>"#),
            "{out}"
        );
        // Second SubTree call site is also updated.
        assert!(
            out.contains(r#"<SubTree ID="Child" target_pose="{other_pose}"/>"#),
            "{out}"
        );
        // Inside Child: scripts, ports, {=}, and nested SubTree values updated;
        // @goal, literals, and Inner's port names stay untouched.
        assert!(
            out.contains(
                r#"_skipIf="target_pose == 0 &amp;&amp; @goal == 1" _onSuccess="target_pose := target_pose + 1""#
            ),
            "{out}"
        );
        assert!(
            out.contains(
                r#"<Move target="{target_pose}" same_literal="goal" root_ref="{@goal}"/>"#
            ),
            "{out}"
        );
        assert!(out.contains(r#"<Pick goal="{target_pose}"/>"#), "{out}");
        assert!(
            out.contains(r#"<Script code="target_pose := 2; msg := 'goal'"/>"#),
            "{out}"
        );
        assert!(
            out.contains(r#"<SubTree ID="Inner" p="{target_pose}" goal="{target_pose}" lit="="/>"#),
            "{out}"
        );
        // Declared model port renamed in place.
        assert!(
            out.contains(r#"<inout_port name="target_pose" type="Pose"/>"#),
            "{out}"
        );

        // One undo reverts everything cleanly.
        history.undo(&mut project).unwrap();
        assert_eq!(project.file(file).unwrap().to_xml_string(), xml);
    }

    #[test]
    fn rename_subtree_port_across_files_and_unconnected() {
        let dir = tempfile::tempdir().unwrap();
        let main_path = dir.path().join("main.xml");
        let other_path = dir.path().join("other.xml");
        let lib_path = dir.path().join("lib.xml");
        let main_xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <include path="lib.xml"/>
  <BehaviorTree ID="Main">
    <SubTree ID="Helper" x="{v}"/>
  </BehaviorTree>
</root>"#;
        let other_xml = r#"<root BTCPP_format="4" main_tree_to_execute="Other">
  <include path="lib.xml"/>
  <BehaviorTree ID="Other">
    <SubTree ID="Helper" x="{=}"/>
  </BehaviorTree>
</root>"#;
        let lib_xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Helper">
    <Action ID="Do" a="{x}"/>
  </BehaviorTree>
</root>"#;
        std::fs::write(&main_path, main_xml).unwrap();
        std::fs::write(&other_path, other_xml).unwrap();
        std::fs::write(&lib_path, lib_xml).unwrap();

        let mut project = Project::open_xml(&main_path).unwrap();
        let main_file = project.file_id_by_path(&main_path).unwrap();
        let other_file = project.add_file(&other_path).unwrap();
        let lib_file = project.file_id_by_path(&lib_path).unwrap();

        let mut history = History::new();
        // Add an unconnected node to Helper that also uses {x}.
        let unconn = history
            .run(&mut project, |ed| {
                let n = ed.add_unconnected_node(lib_file, "Helper", "Do", None, [10.0, 20.0])?;
                ed.set_port_value(lib_file, n, "b", Some("{x}"))?;
                Ok(n)
            })
            .unwrap();

        let sub = find_tag(&project, main_file, "SubTree");
        let res = history
            .run(&mut project, |ed| {
                ed.rename_subtree_port(main_file, sub, "x", "y", RenamePortScope::SubTreeAndTree)
            })
            .unwrap();
        assert_eq!(res.ports_changed, 2);
        assert_eq!(res.other_call_sites_changed, 1);
        assert!(
            project
                .file(main_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<SubTree ID="Helper" y="{v}"/>"#)
        );
        assert!(
            project
                .file(other_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<SubTree ID="Helper" y="{x}"/>"#)
        );
        assert!(
            project
                .file(lib_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<Action ID="Do" a="{y}"/>"#)
        );
        assert_eq!(
            project.file(lib_file).unwrap().doc().attribute(unconn, "b"),
            Some("{y}")
        );

        history.undo(&mut project).unwrap();
        assert!(
            project
                .file(main_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<SubTree ID="Helper" x="{v}"/>"#)
        );
        assert!(
            project
                .file(other_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<SubTree ID="Helper" x="{=}"/>"#)
        );
        assert!(
            project
                .file(lib_file)
                .unwrap()
                .to_xml_string()
                .contains(r#"<Action ID="Do" a="{x}"/>"#)
        );
        assert_eq!(
            project.file(lib_file).unwrap().doc().attribute(unconn, "b"),
            Some("{x}")
        );
    }

    #[test]
    fn rename_subtree_port_rejects_duplicates_and_bad_names() {
        let xml = r#"<root BTCPP_format="4">
  <BehaviorTree ID="Main">
    <Sequence>
      <SubTree ID="Child" a="1" b="2"/>
      <AlwaysSuccess/>
    </Sequence>
  </BehaviorTree>
  <BehaviorTree ID="Child"><AlwaysSuccess/></BehaviorTree>
</root>"#;
        let (mut project, file) = project_from(xml);
        let sub = find_tag(&project, file, "SubTree");
        let leaf = find_tag(&project, file, "AlwaysSuccess");
        let mut history = History::new();

        assert!(matches!(
            history.run(&mut project, |ed| {
                ed.rename_subtree_port(file, sub, "a", "b", RenamePortScope::SubTreeNodeOnly)
            }),
            Err(CommandError::PortAlreadyExists(_))
        ));
        assert!(matches!(
            history.run(&mut project, |ed| {
                ed.rename_subtree_port(file, sub, "a", "_bad", RenamePortScope::SubTreeNodeOnly)
            }),
            Err(CommandError::NotAPortName(_))
        ));
        assert!(matches!(
            history.run(&mut project, |ed| {
                ed.rename_subtree_port(file, leaf, "a", "c", RenamePortScope::SubTreeNodeOnly)
            }),
            Err(CommandError::NotASubTree(_))
        ));
    }
}
