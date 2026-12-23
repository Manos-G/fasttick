//! Semantic BehaviorTree.CPP MCP tools backed by `fasttick-core`.

use std::collections::{BTreeMap, HashMap};

use fasttick_core::bt::annotations::node_note;
use fasttick_core::bt::{AttributeClass, BtFile, NodeView, PostCondition, PreCondition};
use fasttick_core::diff::{diff_project, format_unified_diff};
use fasttick_core::edit::{CommandError, Condition, Editor, History, RenamePortScope};
use fasttick_core::models::{ModelSource, NodeKind, NodeModel, PortDirection, PortModel};
use fasttick_core::project::{FileId, FileRole, Project};
use fasttick_core::search::{Query, search_project};
use fasttick_core::validate::{Problem, Severity, validate_project};
use fasttick_core::xml::NodeId;
use serde_json::{Value, json};

use crate::protocol::{ToolDef, ToolResult};

/// Extra UI / session context passed to tools.
#[derive(Debug, Clone, Default)]
pub struct ToolContext {
    /// Default file when a tool argument omits `file`.
    pub active_file: Option<FileId>,
    /// Active tree ID in the GUI, if any.
    pub active_tree: Option<String>,
    /// Currently selected XML node IDs in the GUI.
    pub selected_nodes: Vec<usize>,
    /// Remote robot URL (`ssh://...`) if the open document comes from a robot.
    pub remote_url: Option<String>,
    /// True when edits are staged for user approval in the GUI instead of
    /// saving/uploading immediately.
    pub manual_approval: bool,
}

/// Callback invoked when the MCP `save` tool saves a project (e.g. GUI save + SSH upload).
pub type SaveHandler<'b> = &'b mut dyn FnMut(&mut Project) -> Result<String, String>;

/// Mutable state passed to [`execute_tool`].
pub struct ToolTarget<'a, 'b> {
    /// The open project.
    pub project: &'a mut Project,
    /// Undo/redo history for the project.
    pub history: &'a mut History,
    /// Baseline XML snapshot (per file) for diffing.
    pub baseline: &'a BTreeMap<FileId, String>,
    /// Extra UI / session context.
    pub context: &'a ToolContext,
    /// Optional save handler (e.g. GUI save + SSH upload).
    pub save_handler: Option<SaveHandler<'b>>,
}

impl std::fmt::Debug for ToolTarget<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolTarget")
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

/// Returns the schema definitions for all FastTick MCP tools.
pub fn tool_definitions() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "project_summary".into(),
            description: "Summarize the open FastTick project: files, trees, active view/selection, remote robot URL (if any), validation counts, and pending diff counts.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "get_tree".into(),
            description: "Return the structured JSON hierarchy of a <BehaviorTree> (node_id, path, type_id, name, ports, conditions, autoremap, note, children, and unconnected nodes).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tree_id": { "type": "string", "description": "BehaviorTree ID. Defaults to the active tree or main tree." },
                    "file": { "description": "Optional file ID (integer) or file name (string)." }
                }
            }),
        },
        ToolDef {
            name: "get_xml".into(),
            description: "Return the current lossless XML source of a file in the project.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file": { "description": "Optional file ID (integer) or file name (string). Defaults to the active/main file." }
                }
            }),
        },
        ToolDef {
            name: "list_models".into(),
            description: "List known BT.CPP node models (built-in, <TreeNodesModel>, project model files, and SubTrees) with their ports, directions, types, defaults, and descriptions.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file": { "description": "Optional file ID or name for model lookup scope." },
                    "query": { "type": "string", "description": "Optional case-insensitive substring filter on model ID or port name." },
                    "kind": { "type": "string", "enum": ["Action", "Condition", "Control", "Decorator", "SubTree"] }
                }
            }),
        },
        ToolDef {
            name: "search_nodes".into(),
            description: "Search nodes across all trees and files of the project by name, type, port name, port value, or condition script.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Search text." },
                    "case_sensitive": { "type": "boolean" },
                    "whole_word": { "type": "boolean" },
                    "wildcard": { "type": "boolean" }
                },
                "required": ["text"]
            }),
        },
        ToolDef {
            name: "validate_project".into(),
            description: "Validate the entire project with BT.CPP 4.9.0 rules (syntax, port requirements, child counts, SubTree targets, cycles, scripts without effect) and return all problems.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDef {
            name: "diff_changes".into(),
            description: "Return semantic tree changes (added, modified, moved, removed nodes) and unified XML diffs against the baseline snapshot.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDef {
            name: "batch_edit".into(),
            description: "Apply one or more semantic BehaviorTree edits atomically as a single undoable transaction. Rolls back completely on any error and returns created node refs plus updated validation problems. Supported ops: add_node, delete_nodes, move_node, set_name, set_port, set_condition, set_autoremap, set_note, change_type, add_tree, rename_tree, delete_tree, set_main_tree, create_subtree, rename_subtree_port, add_model, replace_model, remove_model.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string", "description": "Short undo label describing this change." },
                    "ops": {
                        "type": "array",
                        "description": "Ordered list of operations to run atomically. Use `ref` on add_node/create_subtree and `parent_ref`/`new_parent_ref`/`node_ref` in later ops of the same batch.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string" },
                                "file": {}
                            },
                            "required": ["op"]
                        }
                    }
                },
                "required": ["ops"]
            }),
        },
        ToolDef {
            name: "undo".into(),
            description: "Undo the last edit transaction.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "redo".into(),
            description: "Redo the last undone edit transaction.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "save".into(),
            description: "Save dirty files to disk (and upload to the robot if connected in Auto mode; in Manual Approve mode, informs the user to click Accept in FastTick).".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
    ]
}

/// Executes one FastTick MCP tool against `target`.
pub fn execute_tool(target: &mut ToolTarget<'_, '_>, name: &str, args: Value) -> ToolResult {
    match name {
        "project_summary" => tool_project_summary(target),
        "get_tree" => tool_get_tree(target, &args),
        "get_xml" => tool_get_xml(target, &args),
        "list_models" => tool_list_models(target, &args),
        "search_nodes" => tool_search_nodes(target, &args),
        "validate_project" => tool_validate_project(target),
        "diff_changes" => tool_diff_changes(target),
        "batch_edit" => tool_batch_edit(target, &args),
        "undo" => tool_undo(target),
        "redo" => tool_redo(target),
        "save" => tool_save(target),
        other => ToolResult::err(format!("Unknown tool: {other}")),
    }
}

fn default_file(project: &Project, ctx: &ToolContext) -> Option<FileId> {
    ctx.active_file
        .filter(|id| project.file(*id).is_some())
        .or_else(|| {
            project
                .files()
                .find(|(_, role, _)| *role == FileRole::Tree)
                .map(|(id, _, _)| id)
        })
        .or_else(|| project.files().next().map(|(id, _, _)| id))
}

fn resolve_file(
    project: &Project,
    ctx: &ToolContext,
    val: Option<&Value>,
) -> Result<FileId, String> {
    match val {
        None | Some(Value::Null) => {
            default_file(project, ctx).ok_or_else(|| "No files are open in the project.".to_owned())
        }
        Some(Value::Number(n)) => {
            let idx = n
                .as_u64()
                .ok_or_else(|| "file ID must be a non-negative integer".to_owned())?
                as usize;
            let id = FileId(idx);
            if project.file(id).is_some() {
                Ok(id)
            } else {
                Err(format!("No file with ID {idx}"))
            }
        }
        Some(Value::String(name)) => {
            let found = project.files().find(|(_, _, bt)| {
                bt.display_name() == *name
                    || bt
                        .path()
                        .and_then(|p| p.to_str())
                        .is_some_and(|p| p == name || p.ends_with(name))
            });
            found
                .map(|(id, _, _)| id)
                .ok_or_else(|| format!("No file matching \"{name}\""))
        }
        _ => Err("file must be a file ID (integer) or file name (string)".to_owned()),
    }
}

fn resolve_node(project: &Project, file: FileId, id: usize) -> Result<NodeId, String> {
    let bt = project
        .file(file)
        .ok_or_else(|| format!("Unknown file {}", file.0))?;
    let doc = bt.doc();
    if let Some(found) = doc.descendants(doc.root()).find(|n| n.index() == id) {
        return Ok(found);
    }
    for (_, _, item) in project.all_unconnected().filter(|(f, _, _)| *f == file) {
        if let Some(found) = doc.descendants(item.node).find(|n| n.index() == id) {
            return Ok(found);
        }
    }
    Err(format!("Node {id} not found in file {}", file.0))
}

fn tool_project_summary(target: &ToolTarget<'_, '_>) -> ToolResult {
    let files: Vec<Value> = target
        .project
        .files()
        .map(|(id, role, bt)| {
            let trees: Vec<Value> = bt
                .trees()
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "is_main": bt.index().main_tree_to_execute.as_deref() == Some(t.id.as_str()),
                        "has_root": t.root.is_some()
                    })
                })
                .collect();
            json!({
                "file_id": id.0,
                "name": bt.display_name(),
                "role": format!("{role:?}"),
                "dirty": bt.is_dirty(),
                "main_tree_to_execute": bt.index().main_tree_to_execute,
                "trees": trees
            })
        })
        .collect();
    let problems = validate_project(target.project);
    let errors = problems
        .iter()
        .filter(|p| p.severity == Severity::Error)
        .count();
    let warnings = problems
        .iter()
        .filter(|p| p.severity == Severity::Warning)
        .count();
    let notes = problems
        .iter()
        .filter(|p| p.severity == Severity::Info)
        .count();
    let diff = diff_project(target.baseline, target.project);
    let (added, modified, moved, removed) = diff.counts();

    ToolResult::ok_json(&json!({
        "name": target.project.name(),
        "remote_url": target.context.remote_url,
        "manual_approval": target.context.manual_approval,
        "active_file_id": target.context.active_file.map(|f| f.0),
        "active_tree": target.context.active_tree,
        "selected_node_ids": target.context.selected_nodes,
        "files": files,
        "validation": { "errors": errors, "warnings": warnings, "notes": notes },
        "pending_diff": { "added": added, "modified": modified, "moved": moved, "removed": removed },
        "can_undo": target.history.can_undo(),
        "can_redo": target.history.can_redo()
    }))
}

fn tool_get_tree(target: &ToolTarget<'_, '_>, args: &Value) -> ToolResult {
    let file_id = match resolve_file(target.project, target.context, args.get("file")) {
        Ok(f) => f,
        Err(e) => return ToolResult::err(e),
    };
    let Some(bt) = target.project.file(file_id) else {
        return ToolResult::err("File not found");
    };
    let requested_tree = args
        .get("tree_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| target.context.active_tree.clone())
        .or_else(|| bt.index().main_tree_to_execute.clone())
        .or_else(|| bt.trees().first().map(|t| t.id.clone()));

    let Some(tree_id) = requested_tree else {
        return ToolResult::err("No BehaviorTree found in this file.");
    };

    // If tree_id isn't in `file_id`, try resolving across the project.
    let (resolved_file, entry_element) = match bt.tree(&tree_id) {
        Some(entry) => (file_id, entry.element),
        None => match target.project.find_tree_from(file_id, &tree_id) {
            Some(tr) => match target.project.tree(tr) {
                Some(entry) => (tr.file, entry.element),
                None => return ToolResult::err(format!("Tree \"{tree_id}\" not found.")),
            },
            None => return ToolResult::err(format!("Tree \"{tree_id}\" not found.")),
        },
    };

    let Some(bt) = target.project.file(resolved_file) else {
        return ToolResult::err("File not found");
    };
    let doc = bt.doc();
    let roots: Vec<Value> = doc
        .element_children(entry_element)
        .filter_map(|c| serialize_node(bt, c))
        .collect();
    let unconnected: Vec<Value> = target
        .project
        .unconnected(resolved_file, &tree_id)
        .iter()
        .filter_map(|item| serialize_node(bt, item.node))
        .collect();

    ToolResult::ok_json(&json!({
        "file_id": resolved_file.0,
        "file_name": bt.display_name(),
        "tree_id": tree_id,
        "tree_element_id": entry_element.index(),
        "roots": roots,
        "unconnected": unconnected
    }))
}

fn serialize_node(bt: &BtFile, node: NodeId) -> Option<Value> {
    let doc = bt.doc();
    let view = NodeView::new(doc, node)?;
    let mut ports = serde_json::Map::new();
    let mut conditions = serde_json::Map::new();
    for attr in view.attributes() {
        match attr.class {
            AttributeClass::Port => {
                ports.insert(attr.name.to_owned(), Value::String(attr.value.to_owned()));
            }
            AttributeClass::PreCondition(_) | AttributeClass::PostCondition(_) => {
                conditions.insert(attr.name.to_owned(), Value::String(attr.value.to_owned()));
            }
            _ => {}
        }
    }
    let children: Vec<Value> = doc
        .element_children(node)
        .filter_map(|c| serialize_node(bt, c))
        .collect();
    let path_str = bt
        .node_index_path(node)
        .map(|(_, p)| fasttick_core::bt::format_index_path(&p))
        .unwrap_or_default();
    let mut obj = serde_json::Map::new();
    obj.insert("node_id".into(), json!(node.index()));
    if !path_str.is_empty() {
        obj.insert("path".into(), json!(path_str));
    }
    obj.insert(
        "type_id".into(),
        json!(view.type_id().unwrap_or(view.tag())),
    );
    if view.is_subtree() {
        obj.insert("is_subtree".into(), json!(true));
    }
    if let Some(name) = view.name_attribute() {
        obj.insert("name".into(), json!(name));
    }
    if !ports.is_empty() {
        obj.insert("ports".into(), Value::Object(ports));
    }
    if !conditions.is_empty() {
        obj.insert("conditions".into(), Value::Object(conditions));
    }
    if let Some(auto) = view.autoremap_attribute() {
        obj.insert("autoremap".into(), json!(auto));
    }
    if let Some(note) = node_note(doc, node) {
        obj.insert("note".into(), json!(note));
    }
    if !children.is_empty() {
        obj.insert("children".into(), Value::Array(children));
    }
    Some(Value::Object(obj))
}

fn tool_get_xml(target: &ToolTarget<'_, '_>, args: &Value) -> ToolResult {
    let file_id = match resolve_file(target.project, target.context, args.get("file")) {
        Ok(f) => f,
        Err(e) => return ToolResult::err(e),
    };
    let Some(bt) = target.project.file(file_id) else {
        return ToolResult::err("File not found");
    };
    ToolResult::ok_json(&json!({
        "file_id": file_id.0,
        "file_name": bt.display_name(),
        "xml": bt.to_xml_string()
    }))
}

fn tool_list_models(target: &ToolTarget<'_, '_>, args: &Value) -> ToolResult {
    let file_id = match resolve_file(target.project, target.context, args.get("file")) {
        Ok(f) => f,
        Err(e) => return ToolResult::err(e),
    };
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let kind_filter = args
        .get("kind")
        .and_then(Value::as_str)
        .and_then(NodeKind::from_tag);

    let all = target.project.registry().all_models(file_id);
    let mut models = Vec::new();
    for (kind, list) in all {
        if let Some(kf) = kind_filter
            && kind != kf
        {
            continue;
        }
        for m in list {
            if !query.is_empty()
                && !m.id.to_lowercase().contains(&query)
                && !m
                    .ports
                    .iter()
                    .any(|p| p.name.to_lowercase().contains(&query))
            {
                continue;
            }
            let ports: Vec<Value> = m
                .ports
                .iter()
                .map(|p| {
                    json!({
                        "name": p.name,
                        "direction": p.direction.tag(),
                        "type": p.type_name,
                        "default": p.default,
                        "required": m.is_port_required(p),
                        "description": p.description
                    })
                })
                .collect();
            let mut item = json!({
                "id": m.id,
                "kind": m.kind.tag(),
                "description": m.description(),
                "ports": ports
            });
            if m.kind == NodeKind::SubTree {
                let keys = target.project.tree_keys(file_id, &m.id);
                if !keys.is_empty() {
                    item["tree_keys"] = json!(keys);
                }
            }
            models.push(item);
        }
    }
    ToolResult::ok_json(&json!({ "count": models.len(), "models": models }))
}

fn tool_search_nodes(target: &ToolTarget<'_, '_>, args: &Value) -> ToolResult {
    let Some(text) = args.get("text").and_then(Value::as_str) else {
        return ToolResult::err("Missing required parameter `text`");
    };
    let mut q = Query::new(text);
    if let Some(b) = args.get("case_sensitive").and_then(Value::as_bool) {
        q = q.with_case_sensitive(b);
    }
    if let Some(b) = args.get("whole_word").and_then(Value::as_bool) {
        q = q.with_whole_word(b);
    }
    if let Some(b) = args.get("wildcard").and_then(Value::as_bool) {
        q = q.with_wildcard(b);
    }
    let matches: Vec<Value> = search_project(target.project, &q)
        .into_iter()
        .map(|m| {
            json!({
                "file_id": m.file.0,
                "tree": m.location.tree_id(),
                "node_id": m.node.index(),
                "field": format!("{:?}", m.field),
                "attribute": m.attribute,
                "text": m.text
            })
        })
        .collect();
    ToolResult::ok_json(&json!({ "count": matches.len(), "matches": matches }))
}

fn format_problems(problems: &[Problem]) -> Vec<Value> {
    problems
        .iter()
        .map(|p| {
            json!({
                "severity": p.severity.to_string(),
                "code": p.code.name(),
                "file_id": p.file.0,
                "tree": p.tree,
                "node_id": p.node.map(|n| n.index()),
                "attribute": p.attribute,
                "message": p.message
            })
        })
        .collect()
}

fn tool_validate_project(target: &ToolTarget<'_, '_>) -> ToolResult {
    let problems = validate_project(target.project);
    let errors = problems
        .iter()
        .filter(|p| p.severity == Severity::Error)
        .count();
    let warnings = problems
        .iter()
        .filter(|p| p.severity == Severity::Warning)
        .count();
    let notes = problems
        .iter()
        .filter(|p| p.severity == Severity::Info)
        .count();
    ToolResult::ok_json(&json!({
        "errors": errors,
        "warnings": warnings,
        "notes": notes,
        "problems": format_problems(&problems)
    }))
}

fn tool_diff_changes(target: &ToolTarget<'_, '_>) -> ToolResult {
    let diff = diff_project(target.baseline, target.project);
    let (added, modified, moved, removed) = diff.counts();
    let items: Vec<Value> = diff
        .items
        .iter()
        .map(|item| {
            json!({
                "file_id": item.file.0,
                "file_name": item.file_name,
                "tree_id": item.tree_id,
                "node_id": item.node.map(|n| n.index()),
                "kind": format!("{:?}", item.kind),
                "summary": item.summary,
                "details": item.details
            })
        })
        .collect();
    let unified: Vec<Value> = diff
        .files
        .iter()
        .map(|f| {
            json!({
                "file_id": f.file.0,
                "file_name": f.file_name,
                "unified_diff": format_unified_diff(&f.file_name, &f.xml_hunks)
            })
        })
        .collect();
    ToolResult::ok_json(&json!({
        "empty": diff.is_empty(),
        "counts": { "added": added, "modified": modified, "moved": moved, "removed": removed },
        "changes": items,
        "files": unified
    }))
}

fn tool_batch_edit(target: &mut ToolTarget<'_, '_>, args: &Value) -> ToolResult {
    let Some(ops) = args.get("ops").and_then(Value::as_array) else {
        return ToolResult::err("Missing required array parameter `ops`");
    };
    if ops.is_empty() {
        return ToolResult::err("`ops` cannot be empty");
    }
    let label = args
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("Agent edit")
        .to_owned();

    let ctx = target.context;
    let mut created_refs: HashMap<String, usize> = HashMap::new();
    let ops_cloned = ops.clone();

    let run_res: Result<usize, String> = target
        .history
        .run(target.project, |ed| {
            ed.set_label(label.clone());
            let mut refs: HashMap<String, (FileId, NodeId)> = HashMap::new();
            for (idx, op_val) in ops_cloned.iter().enumerate() {
                apply_one_op(ed, ctx, op_val, &mut refs).map_err(|msg| {
                    CommandError::InvalidAttributeName(format!("op[{idx}]: {msg}"))
                })?;
            }
            for (k, (_, node)) in refs {
                created_refs.insert(k, node.index());
            }
            Ok(ops_cloned.len())
        })
        .map_err(|e| match e {
            CommandError::InvalidAttributeName(msg) if msg.starts_with("op[") => msg,
            other => other.to_string(),
        });

    match run_res {
        Ok(applied) => {
            let problems = validate_project(target.project);
            let errors_and_warnings: Vec<Value> = problems
                .iter()
                .filter(|p| p.severity != Severity::Info)
                .map(|p| {
                    json!({
                        "severity": p.severity.to_string(),
                        "code": p.code.name(),
                        "file_id": p.file.0,
                        "tree": p.tree,
                        "node_id": p.node.map(|n| n.index()),
                        "attribute": p.attribute,
                        "message": p.message
                    })
                })
                .collect();
            let diff = diff_project(target.baseline, target.project);
            let (added, modified, moved, removed) = diff.counts();
            ToolResult::ok_json(&json!({
                "ok": true,
                "label": label,
                "applied_ops": applied,
                "refs": created_refs,
                "diff_counts": { "added": added, "modified": modified, "moved": moved, "removed": removed },
                "problems": errors_and_warnings
            }))
        }
        Err(msg) => ToolResult::err(msg),
    }
}

fn resolve_node_or_ref(
    project: &Project,
    file: FileId,
    op: &Value,
    id_key: &str,
    ref_key: &str,
    refs: &HashMap<String, (FileId, NodeId)>,
) -> Result<NodeId, String> {
    if let Some(ref_name) = op.get(ref_key).and_then(Value::as_str) {
        let (rf, node) = refs
            .get(ref_name)
            .copied()
            .ok_or_else(|| format!("Unknown ref \"{ref_name}\""))?;
        if rf != file {
            return Err(format!(
                "Ref \"{ref_name}\" belongs to file {}, not file {}",
                rf.0, file.0
            ));
        }
        return Ok(node);
    }
    let id = op
        .get(id_key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Missing `{id_key}` or `{ref_key}`"))? as usize;
    resolve_node(project, file, id)
}

fn resolve_parent(
    project: &Project,
    file: FileId,
    op: &Value,
    id_key: &str,
    ref_key: &str,
    refs: &HashMap<String, (FileId, NodeId)>,
) -> Result<NodeId, String> {
    if op.get(ref_key).is_some() || op.get(id_key).is_some() {
        return resolve_node_or_ref(project, file, op, id_key, ref_key, refs);
    }
    if let Some(tree_id) = op.get("tree_id").and_then(Value::as_str) {
        return project
            .file(file)
            .and_then(|bt| bt.tree(tree_id))
            .map(|t| t.element)
            .ok_or_else(|| format!("Tree \"{tree_id}\" not found in file {}", file.0));
    }
    Err(format!("Missing `{id_key}`, `{ref_key}`, or `tree_id`"))
}

fn parse_condition(name: &str) -> Result<Condition, String> {
    if let Some(pre) = PreCondition::from_attribute_name(name) {
        Ok(Condition::Pre(pre))
    } else if let Some(post) = PostCondition::from_attribute_name(name) {
        Ok(Condition::Post(post))
    } else {
        Err(format!("Unknown condition attribute \"{name}\""))
    }
}

fn parse_node_model(val: &Value) -> Result<NodeModel, String> {
    let id = val
        .get("id")
        .and_then(Value::as_str)
        .ok_or("model missing `id`")?;
    let kind_str = val
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("model missing `kind`")?;
    let kind =
        NodeKind::from_tag(kind_str).ok_or_else(|| format!("Invalid model kind \"{kind_str}\""))?;
    let mut model = NodeModel::new(id, kind);
    model.source = ModelSource::Unattached;
    if let Some(desc) = val.get("description").and_then(Value::as_str)
        && !desc.is_empty()
    {
        model
            .metadata
            .push(("description".to_owned(), desc.to_owned()));
    }
    if let Some(ports) = val.get("ports").and_then(Value::as_array) {
        for p in ports {
            let pname = p
                .get("name")
                .and_then(Value::as_str)
                .ok_or("port missing `name`")?;
            let dir_str = p
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("input_port");
            let direction = match dir_str {
                "input" | "input_port" => PortDirection::Input,
                "output" | "output_port" => PortDirection::Output,
                "inout" | "in/out" | "inout_port" => PortDirection::InOut,
                other => return Err(format!("Invalid port direction \"{other}\"")),
            };
            model.ports.push(PortModel {
                name: pname.to_owned(),
                direction,
                type_name: p
                    .get("type_name")
                    .or_else(|| p.get("type"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                default: p.get("default").and_then(Value::as_str).map(str::to_owned),
                description: p
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
        }
    }
    Ok(model)
}

fn apply_one_op(
    ed: &mut Editor<'_>,
    ctx: &ToolContext,
    op: &Value,
    refs: &mut HashMap<String, (FileId, NodeId)>,
) -> Result<(), String> {
    let op_name = op
        .get("op")
        .and_then(Value::as_str)
        .ok_or("missing `op` string")?;
    let file = resolve_file(ed.project(), ctx, op.get("file"))?;

    match op_name {
        "add_node" => {
            let type_id = op
                .get("type_id")
                .and_then(Value::as_str)
                .ok_or("add_node missing `type_id`")?;
            let parent =
                resolve_parent(ed.project(), file, op, "parent_node_id", "parent_ref", refs)?;
            let count = ed
                .project()
                .file(file)
                .map(|bt| bt.doc().element_children(parent).count())
                .unwrap_or(0);
            let index = op
                .get("index")
                .and_then(Value::as_u64)
                .map_or(count, |i| (i as usize).min(count));
            let model = ed
                .project()
                .lookup_model(file, type_id)
                .map(|(m, _)| m.clone());
            let node = ed
                .add_node(file, parent, index, type_id, model.as_ref())
                .map_err(|e| e.to_string())?;
            if let Some(name) = op.get("name").and_then(Value::as_str) {
                ed.set_instance_name(file, node, Some(name))
                    .map_err(|e| e.to_string())?;
            }
            if let Some(ports) = op.get("ports").and_then(Value::as_object) {
                for (k, v) in ports {
                    let val = v
                        .as_str()
                        .ok_or_else(|| format!("port \"{k}\" value must be a string"))?;
                    ed.set_port_value(file, node, k, Some(val))
                        .map_err(|e| e.to_string())?;
                }
            }
            if let Some(conds) = op.get("conditions").and_then(Value::as_object) {
                for (k, v) in conds {
                    let cond = parse_condition(k)?;
                    let script = v
                        .as_str()
                        .ok_or_else(|| format!("condition \"{k}\" script must be a string"))?;
                    ed.set_condition(file, node, cond, Some(script))
                        .map_err(|e| e.to_string())?;
                }
            }
            if let Some(auto) = op.get("autoremap").and_then(Value::as_bool) {
                ed.set_attribute(
                    file,
                    node,
                    "_autoremap",
                    if auto { "true" } else { "false" },
                )
                .map_err(|e| e.to_string())?;
            }
            if let Some(note) = op.get("note").and_then(Value::as_str) {
                ed.set_node_note(file, node, Some(note))
                    .map_err(|e| e.to_string())?;
            }
            if let Some(r) = op.get("ref").and_then(Value::as_str) {
                refs.insert(r.to_owned(), (file, node));
            }
        }
        "delete_nodes" => {
            let ids = op
                .get("node_ids")
                .and_then(Value::as_array)
                .ok_or("delete_nodes missing `node_ids` array")?;
            let mut nodes = Vec::with_capacity(ids.len());
            for v in ids {
                let id = v.as_u64().ok_or("node_ids must contain integers")? as usize;
                nodes.push(resolve_node(ed.project(), file, id)?);
            }
            let keep = op
                .get("keep_children")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if keep {
                ed.delete_keep_children(file, &nodes)
                    .map_err(|e| e.to_string())?;
            } else {
                ed.delete_nodes(file, &nodes).map_err(|e| e.to_string())?;
            }
            ed.remove_empty_groups(file).map_err(|e| e.to_string())?;
        }
        "move_node" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let new_parent = resolve_parent(
                ed.project(),
                file,
                op,
                "new_parent_id",
                "new_parent_ref",
                refs,
            )?;
            let doc = ed.project().file(file).ok_or("file missing")?.doc();
            let same_parent = doc.parent(node) == Some(new_parent);
            let max_idx = doc.element_children(new_parent).count() - usize::from(same_parent);
            let index = op
                .get("index")
                .and_then(Value::as_u64)
                .map_or(max_idx, |i| (i as usize).min(max_idx));
            ed.move_node(file, node, new_parent, index)
                .map_err(|e| e.to_string())?;
            ed.keep_groups_in_place(file, &[node])
                .map_err(|e| e.to_string())?;
        }
        "set_name" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let name = op
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            ed.set_instance_name(file, node, name)
                .map_err(|e| e.to_string())?;
        }
        "set_port" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let port = op
                .get("port")
                .and_then(Value::as_str)
                .ok_or("set_port missing `port`")?;
            let value = match op.get("value") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                _ => return Err("set_port `value` must be a string or null".into()),
            };
            ed.set_port_value(file, node, port, value)
                .map_err(|e| e.to_string())?;
        }
        "set_condition" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let cond_name = op
                .get("condition")
                .and_then(Value::as_str)
                .ok_or("set_condition missing `condition`")?;
            let cond = parse_condition(cond_name)?;
            let script = op
                .get("script")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            ed.set_condition(file, node, cond, script)
                .map_err(|e| e.to_string())?;
        }
        "set_autoremap" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            match op.get("value").and_then(Value::as_bool) {
                Some(v) => ed
                    .set_attribute(file, node, "_autoremap", if v { "true" } else { "false" })
                    .map_err(|e| e.to_string())?,
                None => ed
                    .remove_attribute(file, node, "_autoremap")
                    .map_err(|e| e.to_string())?,
            }
        }
        "set_note" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let note = op.get("note").and_then(Value::as_str);
            ed.set_node_note(file, node, note)
                .map_err(|e| e.to_string())?;
        }
        "change_type" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let type_id = op
                .get("type_id")
                .and_then(Value::as_str)
                .ok_or("change_type missing `type_id`")?;
            let model = ed
                .project()
                .lookup_model(file, type_id)
                .map(|(m, _)| m.clone());
            ed.change_node_type(file, node, type_id, model.as_ref())
                .map_err(|e| e.to_string())?;
        }
        "add_tree" => {
            let tree_id = op
                .get("tree_id")
                .and_then(Value::as_str)
                .ok_or("add_tree missing `tree_id`")?;
            let el = ed.add_tree(file, tree_id).map_err(|e| e.to_string())?;
            if let Some(r) = op.get("ref").and_then(Value::as_str) {
                refs.insert(r.to_owned(), (file, el));
            }
        }
        "rename_tree" => {
            let old = op
                .get("old_id")
                .and_then(Value::as_str)
                .ok_or("rename_tree missing `old_id`")?;
            let new = op
                .get("new_id")
                .and_then(Value::as_str)
                .ok_or("rename_tree missing `new_id`")?;
            ed.rename_tree(file, old, new).map_err(|e| e.to_string())?;
        }
        "delete_tree" => {
            let tree_id = op
                .get("tree_id")
                .and_then(Value::as_str)
                .ok_or("delete_tree missing `tree_id`")?;
            ed.delete_tree(file, tree_id).map_err(|e| e.to_string())?;
        }
        "set_main_tree" => {
            let tree_id = op.get("tree_id").and_then(Value::as_str);
            ed.set_main_tree(file, tree_id).map_err(|e| e.to_string())?;
        }
        "create_subtree" => {
            let ids = op
                .get("node_ids")
                .and_then(Value::as_array)
                .ok_or("create_subtree missing `node_ids`")?;
            let tree_id = op
                .get("tree_id")
                .and_then(Value::as_str)
                .ok_or("create_subtree missing `tree_id`")?;
            let mut nodes = Vec::with_capacity(ids.len());
            for v in ids {
                let id = v.as_u64().ok_or("node_ids must contain integers")? as usize;
                nodes.push(resolve_node(ed.project(), file, id)?);
            }
            let created = ed
                .create_subtree_from_selection(file, &nodes, tree_id)
                .map_err(|e| e.to_string())?;
            if let Some(r) = op.get("ref").and_then(Value::as_str) {
                refs.insert(r.to_owned(), (file, created.subtree_node));
            }
        }
        "rename_subtree_port" => {
            let node = resolve_node_or_ref(ed.project(), file, op, "node_id", "node_ref", refs)?;
            let old_name = op
                .get("old_name")
                .and_then(Value::as_str)
                .ok_or("rename_subtree_port missing `old_name`")?;
            let new_name = op
                .get("new_name")
                .and_then(Value::as_str)
                .ok_or("rename_subtree_port missing `new_name`")?;
            let scope = match op.get("scope").and_then(Value::as_str) {
                Some("node_only") => RenamePortScope::SubTreeNodeOnly,
                _ => RenamePortScope::SubTreeAndTree,
            };
            ed.rename_subtree_port(file, node, old_name, new_name, scope)
                .map_err(|e| e.to_string())?;
        }
        "add_model" => {
            let model = parse_node_model(op.get("model").unwrap_or(op))?;
            ed.add_model(file, &model).map_err(|e| e.to_string())?;
        }
        "replace_model" => {
            let old_id = op
                .get("old_id")
                .and_then(Value::as_str)
                .ok_or("replace_model missing `old_id`")?;
            let model = parse_node_model(op.get("model").unwrap_or(op))?;
            ed.replace_model(file, old_id, &model)
                .map_err(|e| e.to_string())?;
        }
        "remove_model" => {
            let id = op
                .get("id")
                .and_then(Value::as_str)
                .ok_or("remove_model missing `id`")?;
            ed.remove_model(file, id).map_err(|e| e.to_string())?;
        }
        other => return Err(format!("Unsupported op \"{other}\"")),
    }
    Ok(())
}

fn tool_undo(target: &mut ToolTarget<'_, '_>) -> ToolResult {
    match target.history.undo(target.project) {
        Ok(Some(label)) => ToolResult::ok_json(&json!({ "undone": label })),
        Ok(None) => ToolResult::ok_json(&json!({ "undone": null, "message": "Nothing to undo." })),
        Err(err) => ToolResult::err(err.to_string()),
    }
}

fn tool_redo(target: &mut ToolTarget<'_, '_>) -> ToolResult {
    match target.history.redo(target.project) {
        Ok(Some(label)) => ToolResult::ok_json(&json!({ "redone": label })),
        Ok(None) => ToolResult::ok_json(&json!({ "redone": null, "message": "Nothing to redo." })),
        Err(err) => ToolResult::err(err.to_string()),
    }
}

fn tool_save(target: &mut ToolTarget<'_, '_>) -> ToolResult {
    if target.context.manual_approval {
        return ToolResult::ok_json(&json!({
            "saved": false,
            "staged_for_approval": true,
            "message": "Manual approve mode is active. Changes are staged for the user to review the visual diff and click Accept (and Upload for robot files) in FastTick."
        }));
    }
    if let Some(handler) = target.save_handler.as_mut() {
        return match handler(target.project) {
            Ok(msg) => ToolResult::ok_json(&json!({ "saved": true, "message": msg })),
            Err(err) => ToolResult::err(err),
        };
    }
    match target.project.save_dirty_files() {
        Ok(()) => {
            ToolResult::ok_json(&json!({ "saved": true, "message": "Saved dirty XML files." }))
        }
        Err(err) => ToolResult::err(err.to_string()),
    }
}
