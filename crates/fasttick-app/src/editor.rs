//! The state of one edit-mode document: a project, its undo history and
//! the validation problems.
//!
//! All changes go through [`EditorDoc::edit`], which runs a session of the
//! core edit module (`fasttick_core::edit`), records it for undo, validates
//! the project again and increments [`EditorDoc::revision`]. Views compare
//! the revision with the one that they show and build their canvas again.
//! The GUI contains no XML logic: it calls the core commands.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fasttick_core::bt::BtFile;
use fasttick_core::edit::{Coalesce, CoalesceKey, CommandError, Editor, History};
use fasttick_core::project::{FileId, FileRole, MissingFiles, Project, TreeRef};
use fasttick_core::validate::{Problem, ProblemCounts, validate_project};
use fasttick_core::xml::NodeId;

use crate::canvas::{CanvasTree, Expansion};

/// The time window in which edits with the same key merge into one undo
/// step (for example the keys typed into one text field).
pub const COALESCE_WINDOW: Duration = Duration::from_millis(1500);

/// The result of [`EditorDoc::save`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// All files were written.
    Saved,
    /// The main file has no path yet: the caller must ask for one and call
    /// [`EditorDoc::save_as`].
    NeedsPath,
}

/// How the tree canvas displays a document when a diff baseline is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffViewMode {
    /// Current tree annotated with diff badges, borders, and removed ghost cards.
    #[default]
    Diff,
    /// Read-only preview of the original tree from the comparison baseline.
    Original,
    /// Current tree without diff annotations.
    Current,
}

/// One edit-mode document. See the [module documentation](self).
#[derive(Debug)]
pub struct EditorDoc {
    project: Project,
    history: History,
    file: FileId,
    problems: Vec<Problem>,
    revision: u64,
    /// Optional visual diff overlay (from Git or Agent).
    diff_overlay: Option<fasttick_core::diff::ProjectDiff>,
    /// Baseline XML texts keyed by `FileId` for "Show Original" preview.
    diff_baseline: std::collections::BTreeMap<FileId, String>,
    /// Friendly label for the comparison baseline (e.g. `"HEAD"`, `"v0.1.0"`, `"Agent baseline"`).
    diff_baseline_label: Option<String>,
    /// Active visual comparison mode (`Diff`, `Original`, or `Current`).
    diff_view_mode: DiffViewMode,
    /// Whether the visual diff overlay is shown on the canvas.
    show_diff_overlay: bool,
}

impl EditorDoc {
    /// Makes an editor for a project and its main file, and validates it.
    pub fn new(project: Project, file: FileId) -> EditorDoc {
        let mut editor = EditorDoc {
            project,
            history: History::new(),
            file,
            problems: Vec::new(),
            revision: 1,
            diff_overlay: None,
            diff_baseline: std::collections::BTreeMap::new(),
            diff_baseline_label: None,
            diff_view_mode: DiffViewMode::Diff,
            show_diff_overlay: true,
        };
        editor.validate();
        editor
    }

    /// Opens a tree XML file (with its includes) or a project file
    /// (`.ftproj`).
    pub fn open(path: &Path) -> Result<EditorDoc, String> {
        let is_project = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ftproj"));
        let project = if is_project {
            Project::open(path)
        } else {
            Project::open_xml(path)
        }
        .map_err(|err| err.to_string())?;
        let file = if is_project {
            project
                .files()
                .find(|(_, role, _)| *role == FileRole::Tree)
                .map(|(id, _, _)| id)
        } else {
            project
                .file_id_by_path(path)
                .or_else(|| project.files().next().map(|(id, _, _)| id))
        }
        .ok_or_else(|| "the project has no tree file".to_owned())?;
        Ok(EditorDoc::new(project, file))
    }

    /// A new, unsaved file with one empty tree, `MainTree`, that is the
    /// main tree.
    pub fn untitled() -> EditorDoc {
        let (mut project, file) = Project::with_file("Untitled", BtFile::new_empty());
        // The first tree is part of the new file, not an undo step.
        let _ = History::new().run(&mut project, |ed| {
            ed.add_tree(file, "MainTree")?;
            ed.set_main_tree(file, Some("MainTree"))
        });
        EditorDoc::new(project, file)
    }

    /// A document from the text of a tree file that is not saved (for
    /// example a copy of unsaved changes after a crash). `path` is the file
    /// to save to (`None` for a new file); it does not need to exist. The
    /// document has unsaved changes.
    pub fn from_text(text: &str, path: Option<PathBuf>) -> Result<EditorDoc, String> {
        let name = path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_owned());
        let file = BtFile::parse(text, path).map_err(|err| err.to_string())?;
        let (mut project, id) = Project::with_file(name, file);
        if let Some(file) = project.file_mut(id) {
            file.bump_generation();
        }
        Ok(EditorDoc::new(project, id))
    }

    /// The paths and texts of the XML files with unsaved changes (the path
    /// is `None` for a new file). [`EditorDoc::restore_files`] puts them
    /// back.
    pub fn unsaved_texts(&self) -> Vec<(Option<PathBuf>, String)> {
        self.project
            .dirty_files()
            .into_iter()
            .filter_map(|id| {
                let file = self.project.file(id)?;
                Some((file.path().map(Path::to_path_buf), file.to_xml_string()))
            })
            .collect()
    }

    /// Puts texts that are not saved into the files of the document (see
    /// [`EditorDoc::unsaved_texts`]). A text without a path goes into the
    /// main file. A file that the project does not have yet is added. The
    /// undo history is cleared: its steps are for the old texts.
    ///
    /// Returns the messages of the texts that FastTick could not use.
    pub fn restore_files(&mut self, files: &[(Option<PathBuf>, String)]) -> Vec<String> {
        let mut pending: Vec<&(Option<PathBuf>, String)> = files.iter().collect();
        let mut errors = Vec::new();
        // A restored file can include a file that has a restored text too:
        // that file is in the project only after the first file.
        loop {
            let before = pending.len();
            pending.retain(|(path, text)| {
                let id = match path {
                    Some(path) => self.project.file_id_by_path(path),
                    None => Some(self.file),
                };
                let Some(id) = id else {
                    return true;
                };
                if let Err(err) = self.project.restore_file_text(id, text) {
                    errors.push(err.to_string());
                }
                false
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        for (path, text) in pending {
            match BtFile::parse(text, path.clone()) {
                Ok(mut file) => {
                    file.bump_generation();
                    self.project.add_bt_file(file, FileRole::Tree);
                    self.project.refresh();
                }
                Err(err) => errors.push(err.to_string()),
            }
        }
        self.history = History::new();
        self.changed();
        errors
    }

    /// A tree ID that no tree of the project has: `base` (or `MainTree` if
    /// `base` is not a valid ID), with a number after it if needed.
    pub fn unique_tree_id(&self, base: &str) -> String {
        let base = if fasttick_core::bt::names::validate_model_name(base).is_ok() {
            base
        } else {
            "MainTree"
        };
        let taken = |id: &str| self.project.find_tree(id).is_some();
        if !taken(base) {
            return base.to_owned();
        }
        (2..)
            .map(|n| format!("{base}{n}"))
            .find(|id| !taken(id))
            .unwrap_or_else(|| base.to_owned())
    }

    /// The project.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// The main file of the document.
    pub fn file_id(&self) -> FileId {
        self.file
    }

    /// The main file, if it is still in the project.
    pub fn file(&self) -> Option<&BtFile> {
        self.project.file(self.file)
    }

    /// The path of the main file, if it has one.
    pub fn path(&self) -> Option<PathBuf> {
        self.file().and_then(|f| f.path().map(Path::to_path_buf))
    }

    /// All trees of all files of the project, in project order. The
    /// position of a tree in this list is its *tree index*: views and the
    /// tree list use it.
    pub fn tree_refs(&self) -> Vec<TreeRef> {
        self.project.trees()
    }

    /// The trees of the project: tree index and ID.
    pub fn trees(&self) -> Vec<(usize, String)> {
        self.tree_refs()
            .into_iter()
            .enumerate()
            .filter_map(|(index, r)| Some((index, self.project.tree(r)?.id.clone())))
            .collect()
    }

    /// The file and the position in the file of a tree index.
    pub fn tree_ref(&self, index: usize) -> Option<TreeRef> {
        self.tree_refs().get(index).copied()
    }

    /// The file of a tree index.
    pub fn tree_file(&self, index: usize) -> Option<FileId> {
        self.tree_ref(index).map(|r| r.file)
    }

    /// The tree index of a reference.
    fn index_of(&self, tree: TreeRef) -> Option<usize> {
        self.tree_refs().iter().position(|r| *r == tree)
    }

    /// The index of the main tree: the tree that the main file runs
    /// (`main_tree_to_execute`, see [`Project::main_tree`]), else the first
    /// tree of the main file, else the first tree.
    pub fn main_tree_index(&self) -> usize {
        self.project
            .main_tree(self.file)
            .and_then(|r| self.index_of(r))
            .or_else(|| {
                self.index_of(TreeRef {
                    file: self.file,
                    index: 0,
                })
            })
            .unwrap_or(0)
    }

    /// True if the tree is the `main_tree_to_execute` of its file.
    pub fn is_main_tree(&self, index: usize) -> bool {
        let Some(r) = self.tree_ref(index) else {
            return false;
        };
        let Some(file) = self.project.file(r.file) else {
            return false;
        };
        let main = file.index().main_tree_to_execute.as_deref();
        main.is_some() && file.trees().get(r.index).map(|t| t.id.as_str()) == main
    }

    /// The tree index of a tree ID (the first tree with this ID in project
    /// order).
    pub fn tree_index(&self, id: &str) -> Option<usize> {
        self.project.find_tree(id).and_then(|r| self.index_of(r))
    }

    /// The tree index of the tree `id` of `file`; else of the first tree
    /// with this ID. Several files can have trees with the same ID (for
    /// example a `MainTree` in each task file).
    pub fn tree_index_in(&self, file: FileId, id: &str) -> Option<usize> {
        self.tree_refs()
            .iter()
            .position(|r| r.file == file && self.project.tree(*r).is_some_and(|t| t.id == id))
            .or_else(|| self.tree_index(id))
    }

    /// The tree index of the tree that a `<SubTree ID="id">` node of `file`
    /// shows (see `Project::find_tree_from`).
    pub fn subtree_target_index(&self, file: FileId, id: &str) -> Option<usize> {
        self.project
            .find_tree_from(file, id)
            .and_then(|r| self.index_of(r))
    }

    /// True if more than one file of the project has a tree with this ID.
    pub fn tree_id_repeats(&self, id: &str) -> bool {
        let mut files = self
            .tree_refs()
            .into_iter()
            .filter(|r| self.project.tree(*r).is_some_and(|t| t.id == id))
            .map(|r| r.file);
        files.next().is_some_and(|first| files.any(|f| f != first))
    }

    /// The tree ID of a tree index.
    pub fn tree_id(&self, index: usize) -> Option<String> {
        self.tree_ref(index)
            .and_then(|r| self.project.tree(r))
            .map(|t| t.id.clone())
    }

    /// The files of the project that have trees or can get trees (not the
    /// model files), in project order.
    pub fn tree_files(&self) -> Vec<FileId> {
        self.project
            .files()
            .filter(|(_, role, _)| *role != FileRole::Models)
            .map(|(id, _, _)| id)
            .collect()
    }

    /// True if the elements of a file can be edited in this document.
    pub fn is_tree_file(&self, file: FileId) -> bool {
        self.project
            .role(file)
            .is_some_and(|role| role != FileRole::Models)
    }

    /// A short name of a file: its file name, or "Untitled".
    pub fn file_name(&self, file: FileId) -> String {
        self.project
            .file(file)
            .and_then(|f| f.path())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_owned())
    }

    /// The tree index of the tree that holds `node` (an element of
    /// `file`): the tree of its `<BehaviorTree>` ancestor, or the tree of an
    /// unconnected node.
    pub fn tree_of_node(&self, file: FileId, node: NodeId) -> Option<usize> {
        let bt = self.project.file(file)?;
        let doc = bt.doc();
        let mut top = node;
        while let Some(parent) = doc.parent(top) {
            if let Some(index) = bt.index().trees.iter().position(|t| t.element == parent) {
                return self.index_of(TreeRef { file, index });
            }
            top = parent;
        }
        let (_, tree, _) = self
            .project
            .all_unconnected()
            .find(|(f, _, u)| *f == file && u.node == top)?;
        let index = bt.index().tree_index(tree)?;
        self.index_of(TreeRef { file, index })
    }

    /// Adds an XML file to the project (with its includes). This change
    /// has no undo; remove the file from the project file to undo it.
    pub fn add_tree_file(&mut self, path: &Path) -> Result<FileId, String> {
        let id = self.project.add_file(path).map_err(|err| err.to_string())?;
        self.changed();
        Ok(id)
    }

    /// Adds a node model file (for example the output of
    /// `BT::writeTreeNodesModelXML`) to the project. Its models are visible
    /// in all files. This change has no undo.
    pub fn add_model_file(&mut self, path: &Path) -> Result<FileId, String> {
        let id = self
            .project
            .add_model_file(path)
            .map_err(|err| err.to_string())?;
        self.changed();
        Ok(id)
    }

    /// Adds the XML files of the folder that have the missing trees and
    /// node models (see [`Project::add_missing_files`]). This change has no
    /// undo.
    pub fn add_missing_files(&mut self) -> Result<MissingFiles, String> {
        let result = self.project.add_missing_files();
        // Some files can be in the project also after an error.
        self.changed();
        result.map_err(|err| err.to_string())
    }

    /// Makes a new XML file with one empty tree (its ID comes from the file
    /// name), writes it to `path` and adds it to the project.
    pub fn new_tree_file(&mut self, path: &Path) -> Result<FileId, String> {
        if path.exists() {
            return Err(format!("{} exists already.", path.display()));
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tree_id = self.unique_tree_id(&stem);
        let id = self
            .project
            .add_bt_file(BtFile::new_empty(), FileRole::Tree);
        // The first tree is part of the new file, not an undo step.
        History::new()
            .run(&mut self.project, |ed| {
                ed.add_tree(id, &tree_id)?;
                ed.set_main_tree(id, Some(&tree_id))
            })
            .map_err(|err| err.to_string())?;
        self.project
            .save_file_as(id, path)
            .map_err(|err| err.to_string())?;
        self.project.refresh();
        self.changed();
        Ok(id)
    }

    /// Writes the project file (`.ftproj`) to a new path. The document
    /// becomes a project document. Changed XML files are saved too.
    pub fn save_project_as(&mut self, path: &Path) -> Result<(), String> {
        if self.file().is_some_and(|f| f.path().is_none()) {
            return Err("Save the tree file first: a project lists files by path.".into());
        }
        self.project
            .save_dirty_files()
            .map_err(|err| err.to_string())?;
        self.project.save_as(path).map_err(|err| err.to_string())?;
        self.changed();
        Ok(())
    }

    /// The path of the project file, if the document is a project.
    pub fn project_path(&self) -> Option<&Path> {
        self.project.path()
    }

    /// The revision. It increments after each change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The problems of the project, from the last validation.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// The number of errors and warnings.
    pub fn problem_counts(&self) -> ProblemCounts {
        ProblemCounts::of(&self.problems)
    }

    /// Validates the project again.
    pub fn validate(&mut self) {
        self.problems = validate_project(&self.project);
    }

    fn changed(&mut self) {
        self.validate();
        self.revision += 1;
    }

    /// Runs one edit session (one undo step). On an error nothing changes.
    pub fn edit<T>(
        &mut self,
        f: impl FnOnce(&mut Editor<'_>) -> Result<T, CommandError>,
    ) -> Result<T, String> {
        let result = self.history.run(&mut self.project, f);
        match result {
            Ok(value) => {
                self.changed();
                Ok(value)
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Like [`EditorDoc::edit`], but merges with the previous undo step if
    /// it has the same key and came less than [`COALESCE_WINDOW`] ago.
    pub fn edit_coalesced<T>(
        &mut self,
        key: CoalesceKey,
        f: impl FnOnce(&mut Editor<'_>) -> Result<T, CommandError>,
    ) -> Result<T, String> {
        let coalesce = Coalesce {
            key,
            now: Instant::now(),
            window: COALESCE_WINDOW,
        };
        let result = self.history.run_coalesced(&mut self.project, coalesce, f);
        match result {
            Ok(value) => {
                self.changed();
                Ok(value)
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Undoes the last step. Returns its label.
    pub fn undo(&mut self) -> Result<Option<String>, String> {
        let result = self
            .history
            .undo(&mut self.project)
            .map_err(|err| err.to_string())?;
        if result.is_some() {
            self.changed();
        }
        Ok(result)
    }

    /// Redoes the last undone step. Returns its label.
    pub fn redo(&mut self) -> Result<Option<String>, String> {
        let result = self
            .history
            .redo(&mut self.project)
            .map_err(|err| err.to_string())?;
        if result.is_some() {
            self.changed();
        }
        Ok(result)
    }

    /// True if there is a step to undo.
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// True if there is a step to redo.
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// The label of the step that undo would revert.
    pub fn undo_label(&self) -> Option<&str> {
        self.history.undo_label()
    }

    /// The label of the step that redo would apply again.
    pub fn redo_label(&self) -> Option<&str> {
        self.history.redo_label()
    }

    /// True if an XML file has unsaved changes, or the project file (if
    /// the document has one) has unsaved state. A document that is a plain
    /// XML file has no project file, so only its XML counts.
    pub fn is_dirty(&self) -> bool {
        !self.project.dirty_files().is_empty()
            || (self.project.path().is_some() && self.project.is_project_dirty())
    }

    /// Sets the folder with the copies of the files of another computer
    /// (see [`fasttick_core::project::MirrorRoot`]); the includes and the
    /// problems are computed again.
    pub fn set_mirror_root(&mut self, mirror: Option<fasttick_core::project::MirrorRoot>) {
        self.project.set_mirror_root(mirror);
        self.changed();
    }

    /// The files that [`EditorDoc::save`] writes: the XML files with
    /// changes, and the project file if it has changes.
    pub fn unsaved_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .project
            .dirty_files()
            .into_iter()
            .filter_map(|id| self.project.file(id)?.path().map(Path::to_path_buf))
            .collect();
        if self.project.is_project_dirty()
            && let Some(path) = self.project.path()
        {
            paths.push(path.to_path_buf());
        }
        paths
    }

    /// The paths of all files of the project, and of the project file.
    pub fn all_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .project
            .files()
            .filter_map(|(_, _, file)| file.path().map(Path::to_path_buf))
            .collect();
        if let Some(path) = self.project.path() {
            paths.push(path.to_path_buf());
        }
        paths
    }

    /// Saves all changed XML files, and the project file if the project
    /// has one. See [`SaveOutcome`].
    pub fn save(&mut self) -> Result<SaveOutcome, String> {
        if self.file().is_some_and(|f| f.path().is_none()) {
            return Ok(SaveOutcome::NeedsPath);
        }
        self.project
            .save_dirty_files()
            .map_err(|err| err.to_string())?;
        if self.project.path().is_some() && self.project.is_project_dirty() {
            self.project.save().map_err(|err| err.to_string())?;
        }
        self.revision += 1;
        Ok(SaveOutcome::Saved)
    }

    /// Saves the main file under a new path, then the other changed files.
    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        self.project
            .save_file_as(self.file, path)
            .map_err(|err| err.to_string())?;
        self.project
            .save_dirty_files()
            .map_err(|err| err.to_string())?;
        if self.project.path().is_some() && self.project.is_project_dirty() {
            self.project.save().map_err(|err| err.to_string())?;
        }
        self.changed();
        Ok(())
    }

    /// Sets or clears the visual diff overlay shown on the canvas.
    pub fn set_diff_overlay(&mut self, diff: Option<fasttick_core::diff::ProjectDiff>) {
        if self.diff_overlay != diff {
            self.diff_overlay = diff;
            if self.diff_overlay.is_none() {
                self.diff_view_mode = DiffViewMode::Diff;
            }
            self.revision += 1;
        }
    }

    /// Sets the visual diff overlay together with its baseline XMLs and display
    /// label so the user can toggle "Show Original" right on the canvas.
    pub fn set_diff_context(
        &mut self,
        diff: Option<fasttick_core::diff::ProjectDiff>,
        baseline: std::collections::BTreeMap<FileId, String>,
        label: Option<String>,
    ) {
        let changed = self.diff_overlay != diff
            || self.diff_baseline != baseline
            || self.diff_baseline_label != label;
        if changed {
            self.diff_overlay = diff;
            self.diff_baseline = baseline;
            self.diff_baseline_label = label;
            if self.diff_overlay.is_none() && self.diff_baseline.is_empty() {
                self.diff_view_mode = DiffViewMode::Diff;
            }
            self.revision += 1;
        }
    }

    /// Clears the visual diff overlay and baseline comparison state.
    pub fn clear_diff_context(&mut self) {
        if self.diff_overlay.is_some()
            || !self.diff_baseline.is_empty()
            || self.diff_baseline_label.is_some()
            || self.diff_view_mode != DiffViewMode::Diff
        {
            self.diff_overlay = None;
            self.diff_baseline.clear();
            self.diff_baseline_label = None;
            self.diff_view_mode = DiffViewMode::Diff;
            self.revision += 1;
        }
    }

    /// The current visual diff overlay, if any.
    pub fn diff_overlay(&self) -> Option<&fasttick_core::diff::ProjectDiff> {
        self.diff_overlay.as_ref()
    }

    /// Display label of the comparison baseline (e.g. `"HEAD"`, `"v0.1.0"`, `"Agent baseline"`).
    pub fn diff_baseline_label(&self) -> Option<&str> {
        self.diff_baseline_label.as_deref()
    }

    /// True if a baseline snapshot is loaded for "Show Original" comparison.
    pub fn has_diff_baseline(&self) -> bool {
        self.diff_baseline_label.is_some() && !self.diff_baseline.is_empty()
    }

    /// Active diff view mode (`Diff`, `Original`, or `Current`).
    pub fn diff_view_mode(&self) -> DiffViewMode {
        self.diff_view_mode
    }

    /// Switches between `Diff`, `Original` (baseline preview), and `Current`.
    pub fn set_diff_view_mode(&mut self, mode: DiffViewMode) {
        let effective = if mode == DiffViewMode::Original && !self.has_diff_baseline() {
            DiffViewMode::Diff
        } else {
            mode
        };
        if self.diff_view_mode != effective {
            self.diff_view_mode = effective;
            self.revision += 1;
        }
    }

    /// True if the visual diff overlay is enabled on the canvas.
    pub fn show_diff_overlay(&self) -> bool {
        self.show_diff_overlay
    }

    /// Toggles whether the visual diff overlay is painted on the canvas.
    pub fn set_show_diff_overlay(&mut self, show: bool) {
        if self.show_diff_overlay != show {
            self.show_diff_overlay = show;
            if show && self.diff_view_mode == DiffViewMode::Current {
                self.diff_view_mode = DiffViewMode::Diff;
            }
            self.revision += 1;
        }
    }

    /// Runs an MCP tool call directly against this document's project and undo
    /// history, re-validating and bumping the revision when the project changes.
    pub fn run_mcp_tool(
        &mut self,
        name: &str,
        args: serde_json::Value,
        baseline: &std::collections::BTreeMap<FileId, String>,
        context: &fasttick_mcp::tools::ToolContext,
        save_handler: Option<fasttick_mcp::tools::SaveHandler<'_>>,
    ) -> fasttick_mcp::protocol::ToolResult {
        let before_undo = self.history.undo_len();
        let before_redo = self.history.redo_len();
        let mut target = fasttick_mcp::tools::ToolTarget {
            project: &mut self.project,
            history: &mut self.history,
            baseline,
            context,
            save_handler,
        };
        let res = fasttick_mcp::tools::execute_tool(&mut target, name, args);
        if self.history.undo_len() != before_undo || self.history.redo_len() != before_redo {
            self.changed();
        }
        res
    }

    /// Current undo stack depth.
    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }

    /// Reverts back to a pre-turn baseline: first tries undoing cleanly down to
    /// `baseline_undo_len` (preserving earlier undo history and exact dirty
    /// marks), falling back to restoring the baseline XML texts if needed.
    pub fn revert_to_baseline(
        &mut self,
        baseline_undo_len: Option<usize>,
        baseline: &std::collections::BTreeMap<FileId, String>,
    ) -> Result<(), String> {
        if let Some(target_len) = baseline_undo_len
            && self.history.undo_len() >= target_len
        {
            let mut ok = true;
            while self.history.undo_len() > target_len {
                if self.history.undo(&mut self.project).is_err() {
                    ok = false;
                    break;
                }
            }
            if ok {
                let matches = baseline.iter().all(|(&fid, xml)| {
                    self.project
                        .file(fid)
                        .is_some_and(|f| f.to_xml_string() == *xml)
                });
                if matches {
                    self.changed();
                    return Ok(());
                }
            }
        }
        self.restore_baseline_xmls(baseline)
    }

    /// Restores files to exact XML snapshots (for rejecting/reverting an agent
    /// diff back to its baseline) while preserving the project files.
    pub fn restore_baseline_xmls(
        &mut self,
        baseline: &std::collections::BTreeMap<FileId, String>,
    ) -> Result<(), String> {
        let mut changed_any = false;
        for (&file_id, xml) in baseline {
            let Some(current) = self.project.file(file_id).map(|f| f.to_xml_string()) else {
                continue;
            };
            if current != *xml {
                self.project
                    .restore_file_text(file_id, xml)
                    .map_err(|e| e.to_string())?;
                changed_any = true;
            }
        }
        if changed_any {
            self.history = History::new();
            self.changed();
        }
        Ok(())
    }

    /// Reloads any project files whose on-disk content changed (e.g. after
    /// `git checkout`, `git pull`, or discarding file changes).
    pub fn reload_from_disk(&mut self) -> Result<bool, String> {
        let mut updates = Vec::new();
        for (fid, _role, bt) in self.project.files() {
            let Some(path) = bt.path() else {
                continue;
            };
            let Ok(disk) = std::fs::read_to_string(path) else {
                continue;
            };
            if disk != bt.to_xml_string() {
                updates.push((fid, disk));
            }
        }
        if updates.is_empty() {
            return Ok(false);
        }
        for (fid, text) in updates {
            self.project
                .restore_file_text(fid, &text)
                .map_err(|e| e.to_string())?;
            if let Some(bt) = self.project.file_mut(fid) {
                bt.mark_saved();
            }
        }
        self.history = History::new();
        self.changed();
        Ok(true)
    }

    /// Builds the canvas tree of a tree (a tree index, see
    /// [`EditorDoc::tree_refs`]), with the problem markers and optional visual
    /// diff overlay — or the exact baseline tree when [`DiffViewMode::Original`]
    /// is selected.
    pub fn build_canvas(&self, tree_index: usize, expansion: &Expansion) -> CanvasTree {
        let r = self.tree_ref(tree_index).unwrap_or(TreeRef {
            file: self.file,
            index: 0,
        });
        if self.diff_view_mode == DiffViewMode::Original && self.has_diff_baseline() {
            let tid = self
                .project
                .tree(r)
                .map(|t| t.id.as_str())
                .unwrap_or("MainTree");
            let xml = self
                .diff_baseline
                .get(&r.file)
                .map(String::as_str)
                .unwrap_or("");
            return CanvasTree::from_baseline_xml(&self.project, r.file, tid, xml);
        }
        let project_diff = self
            .diff_overlay
            .as_ref()
            .filter(|_| self.show_diff_overlay && self.diff_view_mode == DiffViewMode::Diff);
        let mut tree = CanvasTree::from_project_with_project_diff(
            &self.project,
            r.file,
            r.index,
            expansion,
            project_diff,
        );
        // A problem in a folded part marks the folded node.
        tree.apply_problems_with(&self.problems, |file, node| {
            self.project.file(file)?.doc().parent(node)
        });
        tree
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::NodeSource;

    fn editor_from(xml: &str) -> EditorDoc {
        let (project, file) = Project::with_file("t", BtFile::parse(xml, None).unwrap());
        EditorDoc::new(project, file)
    }

    #[test]
    fn edit_undo_redo_and_revision() {
        let mut editor = editor_from(
            r#"<root BTCPP_format="4"><BehaviorTree ID="T"><Sequence name="s"/></BehaviorTree></root>"#,
        );
        assert_eq!(editor.trees(), vec![(0, "T".to_owned())]);
        let start = editor.revision();
        // An empty Sequence is an error (a control needs a child).
        assert!(editor.problem_counts().errors > 0);
        let tree = editor.build_canvas(0, &Expansion::none());
        let NodeSource::Xml(file, seq) = tree.nodes()[0].source else {
            panic!("an XML node");
        };
        editor
            .edit(|ed| ed.add_node(file, seq, 0, "AlwaysSuccess", None))
            .unwrap();
        assert!(editor.revision() > start);
        assert_eq!(editor.problem_counts().errors, 0);
        assert!(editor.is_dirty());
        assert_eq!(editor.build_canvas(0, &Expansion::none()).len(), 2);
        assert!(editor.can_undo());
        editor.undo().unwrap();
        assert_eq!(editor.build_canvas(0, &Expansion::none()).len(), 1);
        assert!(editor.problem_counts().errors > 0);
        editor.redo().unwrap();
        assert_eq!(editor.build_canvas(0, &Expansion::none()).len(), 2);
        // A failed command changes nothing: the <BehaviorTree> element is
        // not a tree node, so it cannot be deleted as one.
        let before = editor.revision();
        let tree_element = editor.file().unwrap().index().trees[0].element;
        assert!(
            editor
                .edit(|ed| ed.delete_nodes(file, &[tree_element]))
                .is_err()
        );
        assert_eq!(editor.revision(), before);
        assert_eq!(editor.build_canvas(0, &Expansion::none()).len(), 2);
    }

    #[test]
    fn save_needs_a_path_for_a_new_file() {
        let mut editor = EditorDoc::untitled();
        assert_eq!(editor.save().unwrap(), SaveOutcome::NeedsPath);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.xml");
        editor.save_as(&path).unwrap();
        assert!(!editor.is_dirty());
        assert_eq!(editor.path().as_deref(), Some(path.as_path()));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("BTCPP_format")
        );
        assert_eq!(editor.save().unwrap(), SaveOutcome::Saved);
    }

    #[test]
    fn open_xml_and_main_tree() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two.xml");
        std::fs::write(
            &path,
            r#"<root BTCPP_format="4" main_tree_to_execute="B">
                <BehaviorTree ID="A"><AlwaysSuccess/></BehaviorTree>
                <BehaviorTree ID="B"><AlwaysFailure/></BehaviorTree>
            </root>"#,
        )
        .unwrap();
        let editor = EditorDoc::open(&path).unwrap();
        assert_eq!(editor.main_tree_index(), 1);
        assert_eq!(editor.tree_id(1).as_deref(), Some("B"));
        assert!(EditorDoc::open(&dir.path().join("missing.xml")).is_err());
    }
}
