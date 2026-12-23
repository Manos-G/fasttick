//! VS Code–style Source Control, Git Graph, and Visual Tree Diff controller.
//!
//! Runs `git` commands asynchronously on worker threads (both locally and on a
//! robot over SSH) and feeds baseline XML snapshots into
//! [`fasttick_core::diff::diff_project`] so Git changes light up directly on
//! FastTick's behavior tree canvas.

pub mod graph;
pub mod runner;

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};

use fasttick_core::diff::{ProjectDiff, diff_project, diff_xml_pairs};
use fasttick_core::project::{FileId, Project};

use crate::documents::DocId;

pub use graph::{CommitNode, GraphRow, LaneEdge, LaneRail, RefBadge, RefKind, layout_graph};
pub use runner::{
    CommitDetail, CommitFileEntry, GitBranch, GitFileChange, GitTarget, RepoSnapshot,
};

/// Sub-tabs inside the Git panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitSubTab {
    /// VS Code–style Source Control (commit box, staged changes, unstaged changes).
    #[default]
    Changes,
    /// Git Graph–style colored commit DAG + commit inspector.
    Graph,
    /// Semantic BehaviorTree diff list (`+`, `~`, `->`, `-` with click-to-focus).
    TreeDiff,
    /// Unified text / XML diff viewer.
    XmlDiff,
}

/// What the Git diff view is currently comparing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitCompareMode {
    /// Open editor working tree compared against a Git ref (`HEAD`, `:0:`, branch, tag, or commit).
    WorkingTreeVsRef {
        /// Git ref spec (`"HEAD"`, `":0:"`, `"main"`, commit hash, etc.).
        git_ref: String,
        /// Friendly label shown in the UI.
        label: String,
    },
    /// Inspecting a specific historical commit against its first parent.
    CommitVsParent {
        /// Full commit hash.
        hash: String,
        /// Short hash for display.
        short: String,
        /// Commit subject.
        subject: String,
    },
    /// Inspecting a single repository file (staged vs HEAD, or working tree vs index).
    SingleFile {
        /// Repo-relative path.
        repo_path: String,
        /// True for staged (`HEAD` -> `:0:`), false for unstaged (`:0:` -> working tree).
        staged: bool,
    },
}

impl Default for GitCompareMode {
    fn default() -> Self {
        GitCompareMode::WorkingTreeVsRef {
            git_ref: "HEAD".to_owned(),
            label: "HEAD".to_owned(),
        }
    }
}

impl GitCompareMode {
    /// Short label for the active diff mode.
    pub fn label(&self) -> String {
        match self {
            GitCompareMode::WorkingTreeVsRef { label, .. } => format!("Working Tree vs {label}"),
            GitCompareMode::CommitVsParent { short, .. } => format!("Commit {short} vs parent"),
            GitCompareMode::SingleFile { repo_path, staged } => {
                let name = repo_path.rsplit('/').next().unwrap_or(repo_path);
                if *staged {
                    format!("{name} (Staged vs HEAD)")
                } else {
                    format!("{name} (Working vs Index)")
                }
            }
        }
    }

    /// True if this comparison maps directly onto the live open editor canvas.
    pub fn is_working_tree(&self) -> bool {
        matches!(self, GitCompareMode::WorkingTreeVsRef { .. })
    }
}

/// Inline confirmation prompt for potentially destructive or remote actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitConfirm {
    /// Discard unstaged changes to one file (or delete untracked file).
    DiscardFile {
        /// Repo-relative path.
        repo_path: String,
        /// True if untracked (will delete file).
        untracked: bool,
    },
    /// Discard all unstaged tracked changes.
    DiscardAll,
    /// Push changes (extra confirmation when running on a robot).
    PushRemote,
    /// Pull changes (extra confirmation when running on a robot).
    PullRemote,
}

/// Result produced by a background Git worker thread.
#[derive(Debug)]
pub enum GitJobResult {
    /// Full repository refresh + project baseline XMLs at the active compare ref.
    Refreshed {
        /// Target key this refresh belongs to.
        target_key: String,
        /// Document ID at the time of request.
        doc: DocId,
        /// Loaded repository state, or error message.
        snapshot: Result<RepoSnapshot, String>,
        /// Baseline XMLs keyed by `FileId` for live canvas diffing.
        baseline: BTreeMap<FileId, String>,
        /// Compare ref used for `baseline`.
        compare_ref: String,
    },
    /// Loaded details for a single selected commit in Git Graph.
    CommitDetailLoaded {
        /// Commit hash.
        hash: String,
        /// Loaded commit detail or error.
        result: Result<CommitDetail, String>,
    },
    /// Loaded a standalone diff (historical commit vs parent, or single repo file).
    StandaloneDiffLoaded {
        /// The mode this diff corresponds to.
        mode: GitCompareMode,
        /// Computed semantic + line diff or error.
        result: Result<ProjectDiff, String>,
    },
    /// Result of a mutating Git command (stage, unstage, commit, checkout, push, pull, etc.).
    CommandDone {
        /// Short action label for user feedback.
        label: String,
        /// Command output or error.
        result: Result<String, String>,
        /// Whether open files on disk/robot may have changed (e.g. discard, checkout, pull, revert).
        may_change_files: bool,
        /// Whether the commit message should be cleared on success.
        clear_commit_message: bool,
    },
}

/// Stateful controller for the Git panel and visual Git diff overlay.
#[derive(Debug)]
pub struct GitState {
    /// Active sub-tab in the Git panel.
    pub sub_tab: GitSubTab,
    /// Active document ID this Git state corresponds to.
    pub target_doc: Option<DocId>,
    /// Key of the currently tracked target (local dir or remote host+dir).
    pub target_key: Option<String>,
    /// True if the active target is on a remote robot over SSH.
    pub is_remote: bool,
    /// Latest repository snapshot.
    pub repo: Option<RepoSnapshot>,
    /// Precomputed Git Graph lane rows corresponding to `repo.commits`.
    pub graph_rows: Vec<GraphRow>,
    /// Maximum number of concurrent lanes in `graph_rows`.
    pub graph_lanes: usize,
    /// Message shown when the active file is not in a Git repository.
    pub not_a_repo: Option<String>,
    /// Whether the Git visual diff overlay is enabled on the canvas.
    pub diff_on_canvas: bool,
    /// Active comparison mode.
    pub compare_mode: GitCompareMode,
    /// Cached baseline XMLs for `WorkingTreeVsRef`, keyed by open project `FileId`.
    pub baseline_by_file: BTreeMap<FileId, String>,
    /// Current semantic + XML diff.
    pub diff: ProjectDiff,
    /// Commit message draft in Source Control.
    pub commit_message: String,
    /// Whether Commit uses `--amend`.
    pub amend: bool,
    /// Search filter in Git Graph (matches subject, author, hash, or ref names).
    pub graph_search: String,
    /// Optional branch filter in Git Graph (`None` = `--all`).
    pub branch_filter: Option<String>,
    /// Number of commits to load for Git Graph.
    pub max_commits: usize,
    /// Selected commit hash in Git Graph.
    pub selected_commit: Option<String>,
    /// Detailed metadata & file list for `selected_commit`.
    pub selected_detail: Option<CommitDetail>,
    /// Inline new-branch creation prompt state.
    pub show_new_branch: bool,
    /// Draft name for a new branch.
    pub new_branch_name: String,
    /// Optional start-point commit/ref for the new branch (`None` = HEAD).
    pub new_branch_base: Option<String>,
    /// Inline tag creation prompt: `(commit_hash, tag_name_draft)`.
    pub new_tag_prompt: Option<(String, String)>,
    /// Pending inline confirmation bar for destructive/remote actions.
    pub confirm: Option<GitConfirm>,
    /// Whether a background Git command is currently running.
    pub busy: bool,
    /// Human-readable description of the running Git operation.
    pub busy_label: String,
    /// Last error banner message.
    pub last_error: Option<String>,
    /// Last info/output status line.
    pub last_status: Option<String>,
    /// Staged section collapsed state.
    pub staged_open: bool,
    /// Changes section collapsed state.
    pub unstaged_open: bool,
    /// Mini Graph accordion state inside Source Control (modern VS Code style).
    pub mini_graph_open: bool,
    /// Default action of the VS Code split Commit button (`false` = Commit, `true` = Commit & Push).
    pub commit_and_push: bool,
    /// Background job channel.
    tx: Sender<GitJobResult>,
    rx: Receiver<GitJobResult>,
}

impl Default for GitState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        GitState {
            sub_tab: GitSubTab::Changes,
            target_doc: None,
            target_key: None,
            is_remote: false,
            repo: None,
            graph_rows: Vec::new(),
            graph_lanes: 0,
            not_a_repo: None,
            diff_on_canvas: true,
            compare_mode: GitCompareMode::default(),
            baseline_by_file: BTreeMap::new(),
            diff: ProjectDiff::default(),
            commit_message: String::new(),
            amend: false,
            graph_search: String::new(),
            branch_filter: None,
            max_commits: 150,
            selected_commit: None,
            selected_detail: None,
            show_new_branch: false,
            new_branch_name: String::new(),
            new_branch_base: None,
            new_tag_prompt: None,
            confirm: None,
            busy: false,
            busy_label: String::new(),
            last_error: None,
            last_status: None,
            staged_open: true,
            unstaged_open: true,
            mini_graph_open: true,
            commit_and_push: false,
            tx,
            rx,
        }
    }
}

impl GitState {
    /// Total number of changed files (staged + unstaged) for badges.
    pub fn total_changes(&self) -> usize {
        self.repo
            .as_ref()
            .map_or(0, |r| r.staged.len() + r.unstaged.len())
    }

    /// Recomputes `self.diff` in memory when in `WorkingTreeVsRef` mode.
    pub fn recompute_working_diff(&mut self, project: &Project) {
        if self.compare_mode.is_working_tree() && self.repo.is_some() {
            self.diff = diff_project(&self.baseline_by_file, project);
        }
    }

    /// Drains all completed background Git jobs.
    pub fn poll_results(&mut self) -> Vec<GitJobResult> {
        let mut out = Vec::new();
        while let Ok(item) = self.rx.try_recv() {
            out.push(item);
        }
        out
    }

    /// Applies a `RepoSnapshot` and computes its Git Graph layout.
    pub fn set_snapshot(&mut self, snap: RepoSnapshot) {
        let (rows, lanes) = layout_graph(&snap.commits);
        self.graph_rows = rows;
        self.graph_lanes = lanes;
        self.repo = Some(snap);
        self.not_a_repo = None;
    }

    /// Spawns a background refresh of repo status, branches, graph commits, and
    /// baseline XMLs for `project_files` (`(FileId, full_path_on_target)`).
    pub fn start_refresh(
        &mut self,
        ctx: &egui::Context,
        doc: DocId,
        target: GitTarget,
        project_files: Vec<(FileId, String)>,
    ) {
        let target_key = target.key();
        self.target_doc = Some(doc);
        self.target_key = Some(target_key.clone());
        self.is_remote = target.is_remote();
        self.busy = true;
        self.busy_label = "Refreshing Git status…".to_owned();
        let max_commits = self.max_commits;
        let branch_filter = self.branch_filter.clone();
        let compare_ref = match &self.compare_mode {
            GitCompareMode::WorkingTreeVsRef { git_ref, .. } => git_ref.clone(),
            _ => "HEAD".to_owned(),
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let snapshot = runner::load_snapshot(&target, max_commits, branch_filter.as_deref());
            let mut baseline = BTreeMap::new();
            if let Ok(ref snap) = snapshot {
                let mut rel_to_id: Vec<(FileId, String)> = Vec::new();
                for (fid, full_path) in &project_files {
                    if let Some(rel) = runner::to_repo_relative(&snap.root, full_path) {
                        rel_to_id.push((*fid, rel));
                    }
                }
                let rel_paths: Vec<String> = rel_to_id.iter().map(|(_, r)| r.clone()).collect();
                if let Ok(contents) = runner::show_files_at_ref(&target, &compare_ref, &rel_paths) {
                    for (fid, rel) in rel_to_id {
                        if let Some(text) = contents.get(&rel) {
                            baseline.insert(fid, text.clone());
                        }
                    }
                }
            }
            let _ = tx.send(GitJobResult::Refreshed {
                target_key,
                doc,
                snapshot,
                baseline,
                compare_ref,
            });
            ctx.request_repaint();
        });
    }

    /// Spawns a background job to load metadata and changed files for a commit.
    pub fn start_commit_detail(&mut self, ctx: &egui::Context, target: GitTarget, hash: String) {
        self.selected_commit = Some(hash.clone());
        self.selected_detail = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = runner::load_commit_detail(&target, &hash);
            let _ = tx.send(GitJobResult::CommitDetailLoaded { hash, result });
            ctx.request_repaint();
        });
    }

    /// Spawns a background job to compute a semantic + unified diff for a historical
    /// commit against its first parent (`hash^` vs `hash`).
    pub fn start_commit_diff(
        &mut self,
        ctx: &egui::Context,
        target: GitTarget,
        hash: String,
        short: String,
        subject: String,
        project_rel_map: BTreeMap<String, FileId>,
    ) {
        self.busy = true;
        self.busy_label = format!("Loading diff for {short}…");
        let mode = GitCompareMode::CommitVsParent {
            hash: hash.clone(),
            short,
            subject,
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<ProjectDiff, String> {
                let detail = runner::load_commit_detail(&target, &hash)?;
                let parent_ref = detail.parents.first().cloned();
                let paths: Vec<String> = detail.files.iter().map(|f| f.path.clone()).collect();
                let after_map = runner::show_files_at_ref(&target, &hash, &paths)?;
                let before_map = if let Some(ref p) = parent_ref {
                    let old_paths: Vec<String> = detail
                        .files
                        .iter()
                        .map(|f| f.old_path.clone().unwrap_or_else(|| f.path.clone()))
                        .collect();
                    runner::show_files_at_ref(&target, p, &old_paths)?
                } else {
                    BTreeMap::new()
                };
                let mut pairs = Vec::new();
                for (idx, entry) in detail.files.iter().enumerate() {
                    let old_key = entry.old_path.as_deref().unwrap_or(&entry.path);
                    let before_text = before_map.get(old_key).cloned().unwrap_or_default();
                    let after_text = after_map.get(&entry.path).cloned().unwrap_or_default();
                    let fid = project_rel_map
                        .get(&entry.path)
                        .copied()
                        .unwrap_or(FileId(10_000 + idx));
                    pairs.push((fid, entry.path.clone(), before_text, after_text));
                }
                Ok(diff_xml_pairs(&pairs))
            })();
            let _ = tx.send(GitJobResult::StandaloneDiffLoaded { mode, result });
            ctx.request_repaint();
        });
    }

    /// Spawns a background job to diff a single repository file (either staged vs `HEAD`,
    /// or working tree vs index `:0:`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_single_file_diff(
        &mut self,
        ctx: &egui::Context,
        target: GitTarget,
        repo_root: String,
        repo_path: String,
        staged: bool,
        file_id: FileId,
        open_file_text: Option<String>,
    ) {
        self.busy = true;
        self.busy_label = format!("Loading diff for {repo_path}…");
        let mode = GitCompareMode::SingleFile {
            repo_path: repo_path.clone(),
            staged,
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<ProjectDiff, String> {
                let paths = vec![repo_path.clone()];
                let (before_text, after_text) = if staged {
                    let before = runner::show_files_at_ref(&target, "HEAD", &paths)?
                        .remove(&repo_path)
                        .unwrap_or_default();
                    let after = runner::show_files_at_ref(&target, ":0:", &paths)?
                        .remove(&repo_path)
                        .unwrap_or_default();
                    (before, after)
                } else {
                    let before = runner::show_files_at_ref(&target, ":0:", &paths)?
                        .remove(&repo_path)
                        .unwrap_or_default();
                    let after = open_file_text.unwrap_or_else(|| {
                        runner::read_working_file(&target, &repo_root, &repo_path)
                    });
                    (before, after)
                };
                Ok(diff_xml_pairs(&[(
                    file_id,
                    repo_path,
                    before_text,
                    after_text,
                )]))
            })();
            let _ = tx.send(GitJobResult::StandaloneDiffLoaded { mode, result });
            ctx.request_repaint();
        });
    }

    /// Runs a mutating Git operation on a background thread.
    pub fn run_command_async<F>(
        &mut self,
        ctx: &egui::Context,
        label: impl Into<String>,
        may_change_files: bool,
        clear_commit_message: bool,
        work: F,
    ) where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        let label = label.into();
        self.busy = true;
        self.busy_label = format!("{label}…");
        self.last_error = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = work();
            let _ = tx.send(GitJobResult::CommandDone {
                label,
                result,
                may_change_files,
                clear_commit_message,
            });
            ctx.request_repaint();
        });
    }
}
