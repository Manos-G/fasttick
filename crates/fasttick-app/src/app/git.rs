//! Git panel integration: resolving local or robot-SSH repositories, running
//! background Git commands, reloading open trees after branch/discard/pull
//! operations, and synchronizing the Git visual diff overlay with the Agent
//! diff overlay.

use std::collections::BTreeMap;

use fasttick_core::project::FileId;

use super::*;
use crate::actions::GitAction;
use crate::git::runner::{self, GitTarget};
use crate::git::{GitCompareMode, GitJobResult, GitSubTab};

/// Resolved document, Git target, and project file paths on that target.
type ResolvedGitTarget = (DocId, GitTarget, Vec<(FileId, String)>);

impl FastTickApp {
    /// The Git controller (for tests and inspection).
    pub fn git(&self) -> &crate::git::GitState {
        &self.git
    }

    /// Mutable access to the Git controller (for tests).
    pub fn git_mut(&mut self) -> &mut crate::git::GitState {
        &mut self.git
    }

    /// Per-frame polling of completed background Git jobs and automatic
    /// repository detection when the Git panel is open.
    pub(super) fn handle_git(&mut self, ctx: &egui::Context) {
        let results = self.git.poll_results();
        for res in results {
            match res {
                GitJobResult::Refreshed {
                    target_key,
                    doc,
                    snapshot,
                    baseline,
                    compare_ref,
                } => {
                    if self.git.target_key.as_deref() != Some(target_key.as_str()) {
                        continue;
                    }
                    self.git.busy = false;
                    self.git.busy_label.clear();
                    match snapshot {
                        Ok(snap) => {
                            self.git.set_snapshot(snap);
                            self.git.baseline_by_file = baseline;
                            self.git.last_error = None;
                            if self.git.compare_mode.is_working_tree() {
                                if let GitCompareMode::WorkingTreeVsRef { git_ref, .. } =
                                    &mut self.git.compare_mode
                                {
                                    *git_ref = compare_ref;
                                }
                                if let Some(editor) =
                                    self.workspace.doc(doc).and_then(|d| d.editor.as_deref())
                                {
                                    self.git.recompute_working_diff(editor.project());
                                }
                            }
                            self.sync_diff_overlay(doc);
                        }
                        Err(err) => {
                            self.git.repo = None;
                            self.git.graph_rows.clear();
                            self.git.graph_lanes = 0;
                            self.git.baseline_by_file.clear();
                            self.git.diff = Default::default();
                            if err.contains("not a git repository")
                                || err.contains("Not a Git repository")
                            {
                                self.git.not_a_repo = Some(
                                    "The open file is not inside a Git repository.".to_owned(),
                                );
                            } else {
                                self.git.not_a_repo = None;
                                self.git.last_error = Some(err);
                            }
                            self.sync_diff_overlay(doc);
                        }
                    }
                }
                GitJobResult::CommitDetailLoaded { hash, result } => {
                    if self.git.selected_commit.as_deref() == Some(hash.as_str()) {
                        match result {
                            Ok(detail) => {
                                self.git.selected_detail = Some(detail);
                            }
                            Err(err) => {
                                self.git.last_error = Some(err);
                            }
                        }
                    }
                }
                GitJobResult::StandaloneDiffLoaded { mode, result } => {
                    self.git.busy = false;
                    self.git.busy_label.clear();
                    match result {
                        Ok(diff) => {
                            self.git.compare_mode = mode;
                            self.git.diff = diff;
                            self.git.last_error = None;
                            if !self.git.diff.items.is_empty() {
                                self.git.sub_tab = GitSubTab::TreeDiff;
                            } else {
                                self.git.sub_tab = GitSubTab::XmlDiff;
                            }
                            if let Some(doc) = self.git.target_doc {
                                self.sync_diff_overlay(doc);
                            }
                        }
                        Err(err) => {
                            self.git.last_error = Some(err);
                        }
                    }
                }
                GitJobResult::CommandDone {
                    label,
                    result,
                    may_change_files,
                    clear_commit_message,
                } => {
                    self.git.busy = false;
                    self.git.busy_label.clear();
                    match result {
                        Ok(output) => {
                            if clear_commit_message {
                                self.git.commit_message.clear();
                                self.git.amend = false;
                            }
                            let summary = output
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .map(str::trim)
                                .unwrap_or("Done");
                            self.git.last_status = Some(format!("{label}: {summary}"));
                            self.git.last_error = None;
                            if may_change_files {
                                self.reload_active_doc_after_git(ctx);
                            }
                            self.refresh_git(ctx);
                        }
                        Err(err) => {
                            self.git.last_error = Some(format!("{label} failed: {err}"));
                            self.notify(
                                ctx,
                                NoticeLevel::Error,
                                format!("Git {label} failed: {err}"),
                            );
                        }
                    }
                }
            }
        }

        // Auto-detect / refresh when the Git panel is open and the user switches
        // to another document or opens a file for the first time.
        if self.mode == Mode::Edit
            && dock::contains(&self.docks[self.mode.index()], Tab::Git)
            && !self.git.busy
            && let Some((doc_id, target, files)) = self.resolve_git_target(ctx)
            && (self.git.target_key.as_deref() != Some(target.key().as_str())
                || self.git.target_doc != Some(doc_id))
        {
            self.git.start_refresh(ctx, doc_id, target, files);
        }
    }

    /// Resolves the active edit document into `(DocId, GitTarget, project_files)`
    /// where `project_files` maps each `FileId` to its full path on the target
    /// (local path or remote POSIX path on the robot).
    pub(super) fn resolve_git_target(&mut self, ctx: &egui::Context) -> Option<ResolvedGitTarget> {
        let doc_id = self
            .active_edit_view()
            .and_then(|v| self.workspace.view(v))
            .map(|v| v.doc)
            .or(self.git.target_doc)?;
        let (main_path, local_files): (PathBuf, Vec<(FileId, PathBuf)>) = {
            let doc = self.workspace.doc(doc_id)?;
            let editor = doc.editor.as_deref()?;
            let main_path = match &doc.kind {
                DocKind::TreeFile { path } if !path.as_os_str().is_empty() => path.clone(),
                _ => return None,
            };
            let local_files = editor
                .project()
                .files()
                .filter_map(|(fid, _role, bt)| bt.path().map(|p| (fid, p.to_path_buf())))
                .collect();
            (main_path, local_files)
        };

        if let Some(url) = self.remote.url_of(&main_path) {
            let dir = crate::remote::posix_parent(&url.path);
            let mut files = Vec::new();
            for (fid, local) in &local_files {
                if let Some(file_url) = self.remote.url_of(local) {
                    files.push((*fid, file_url.path));
                }
            }
            let config = self.remote.ssh_config(ctx);
            Some((
                doc_id,
                GitTarget::Remote {
                    host: url.host,
                    dir,
                    config,
                },
                files,
            ))
        } else {
            let dir = main_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let files = local_files
                .into_iter()
                .map(|(fid, local)| (fid, local.to_string_lossy().into_owned()))
                .collect();
            Some((doc_id, GitTarget::Local { dir }, files))
        }
    }

    /// Triggers an asynchronous Git refresh for the active edit document.
    pub fn refresh_git(&mut self, ctx: &egui::Context) {
        let Some((doc_id, target, files)) = self.resolve_git_target(ctx) else {
            return;
        };
        self.git.start_refresh(ctx, doc_id, target, files);
    }

    /// Recomputes and applies the appropriate visual diff overlay + baseline
    /// snapshot on `doc_id` (so "Show Original" works for both Agent and Git).
    ///
    /// Priority:
    /// 1. Pending Agent diff review (when non-empty).
    /// 2. Live Git diff (`WorkingTreeVsRef`, or cached baseline while inspecting a file)
    ///    when `git.diff_on_canvas` is enabled.
    /// 3. None.
    pub(super) fn sync_diff_overlay(&mut self, doc_id: DocId) {
        // 1. Agent review takes precedence while active.
        if let Some(review) = self
            .agent
            .review
            .as_ref()
            .filter(|r| r.doc == doc_id && !r.diff.is_empty())
        {
            if let Some(editor) = self.workspace.editor_mut(doc_id) {
                editor.set_diff_context(
                    Some(review.diff.clone()),
                    review.baseline.clone(),
                    Some("Agent baseline".to_owned()),
                );
            }
            self.workspace.refresh_editor_views();
            return;
        }

        // 2. Otherwise, show Git working-tree diff if enabled (keep canvas diff
        // alive against the cached Git baseline even while viewing a single file
        // in the Diff tab!).
        let use_git = self.git.diff_on_canvas
            && self.git.target_doc == Some(doc_id)
            && self.git.repo.is_some()
            && !self.git.baseline_by_file.is_empty();

        if use_git {
            if let Some(editor) = self.workspace.editor_mut(doc_id) {
                let (overlay, label) = if self.git.compare_mode.is_working_tree() {
                    self.git.recompute_working_diff(editor.project());
                    let lbl = match &self.git.compare_mode {
                        GitCompareMode::WorkingTreeVsRef { label, .. } => label.clone(),
                        _ => "HEAD".to_owned(),
                    };
                    (
                        (!self.git.diff.is_empty()).then(|| self.git.diff.clone()),
                        lbl,
                    )
                } else {
                    let live_diff = fasttick_core::diff::diff_project(
                        &self.git.baseline_by_file,
                        editor.project(),
                    );
                    (
                        (!live_diff.is_empty()).then_some(live_diff),
                        "HEAD".to_owned(),
                    )
                };
                if overlay.is_some() {
                    editor.set_diff_context(
                        overlay,
                        self.git.baseline_by_file.clone(),
                        Some(label),
                    );
                } else {
                    editor.clear_diff_context();
                }
            }
        } else if let Some(editor) = self.workspace.editor_mut(doc_id) {
            editor.clear_diff_context();
        }
        self.workspace.refresh_editor_views();
    }

    /// Called after local edits (or undo/redo) to keep live Git visual diffs up
    /// to date instantaneously without running a subprocess.
    pub(super) fn on_editor_mutated(&mut self, doc_id: DocId) {
        if self.git.target_doc == Some(doc_id) && self.git.compare_mode.is_working_tree() {
            self.sync_diff_overlay(doc_id);
        }
    }

    /// Called after saving files so Git status stays in sync when the Git panel is open.
    pub(super) fn on_files_saved_git(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Edit
            && dock::contains(&self.docks[self.mode.index()], Tab::Git)
            && !self.git.busy
        {
            self.refresh_git(ctx);
        }
    }

    fn reload_active_doc_after_git(&mut self, ctx: &egui::Context) {
        let Some(doc_id) = self.git.target_doc else {
            return;
        };
        if self.git.is_remote {
            self.reload_remote_doc(ctx, doc_id);
            return;
        }
        if let Some(editor) = self.workspace.editor_mut(doc_id) {
            match editor.reload_from_disk() {
                Ok(true) => {
                    self.workspace.refresh_editor_views();
                }
                Ok(false) => {}
                Err(err) => {
                    self.notify(
                        ctx,
                        NoticeLevel::Warning,
                        format!("Could not reload updated file from disk: {err}"),
                    );
                }
            }
        }
    }

    /// Maps repo-relative paths of all files in the open project to their `FileId`.
    fn project_rel_map(&self, doc_id: DocId, repo_root: &str) -> BTreeMap<String, FileId> {
        let mut map = BTreeMap::new();
        let Some(editor) = self.workspace.doc(doc_id).and_then(|d| d.editor.as_deref()) else {
            return map;
        };
        for (fid, _role, bt) in editor.project().files() {
            let Some(local) = bt.path() else {
                continue;
            };
            let full = self
                .remote
                .url_of(local)
                .map(|u| u.path)
                .unwrap_or_else(|| local.to_string_lossy().into_owned());
            if let Some(rel) = runner::to_repo_relative(repo_root, &full) {
                map.insert(rel, fid);
            }
        }
        map
    }

    /// Handles actions emitted by [`crate::panels::git`].
    pub(super) fn handle_git_action(&mut self, ctx: &egui::Context, action: GitAction) {
        match action {
            GitAction::Refresh => self.refresh_git(ctx),
            GitAction::SetDiffOnCanvas(enabled) => {
                self.git.diff_on_canvas = enabled;
                if let Some(doc_id) = self.git.target_doc {
                    if let Some(editor) = self.workspace.editor_mut(doc_id) {
                        editor.set_show_diff_overlay(true);
                    }
                    self.sync_diff_overlay(doc_id);
                }
            }
            GitAction::CompareWorkingAgainst { git_ref, label } => {
                self.git.compare_mode = GitCompareMode::WorkingTreeVsRef { git_ref, label };
                self.git.diff_on_canvas = true;
                self.refresh_git(ctx);
            }
            GitAction::InspectCommitDiff {
                hash,
                short,
                subject,
            } => {
                let Some((doc_id, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let rel_map = self
                    .git
                    .repo
                    .as_ref()
                    .map(|r| self.project_rel_map(doc_id, &r.root))
                    .unwrap_or_default();
                self.git
                    .start_commit_diff(ctx, target, hash, short, subject, rel_map);
            }
            GitAction::InspectFileDiff { repo_path, staged } => {
                let Some((doc_id, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let Some(repo_root) = self.git.repo.as_ref().map(|r| r.root.clone()) else {
                    return;
                };
                let rel_map = self.project_rel_map(doc_id, &repo_root);
                let fid = rel_map.get(&repo_path).copied().unwrap_or(FileId(9999));
                // If this file is currently open in the editor and we're viewing unstaged
                // changes, use the live in-memory XML so unsaved edits show immediately.
                let open_text = (!staged)
                    .then(|| {
                        rel_map.get(&repo_path).and_then(|&id| {
                            self.workspace
                                .doc(doc_id)?
                                .editor
                                .as_deref()?
                                .project()
                                .file(id)
                                .map(|f| f.to_xml_string())
                        })
                    })
                    .flatten();
                self.git.start_single_file_diff(
                    ctx, target, repo_root, repo_path, staged, fid, open_text,
                );
            }
            GitAction::StageFile(path) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, format!("Stage {path}"), false, false, move || {
                        runner::stage_file(&target, &path)
                    });
            }
            GitAction::StageAll => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Stage all", false, false, move || {
                        runner::stage_all(&target)
                    });
            }
            GitAction::UnstageFile(path) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git.run_command_async(
                    ctx,
                    format!("Unstage {path}"),
                    false,
                    false,
                    move || runner::unstage_file(&target, &path),
                );
            }
            GitAction::UnstageAll => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Unstage all", false, false, move || {
                        runner::unstage_all(&target)
                    });
            }
            GitAction::DiscardFile {
                repo_path,
                untracked,
            } => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let Some(repo_root) = self.git.repo.as_ref().map(|r| r.root.clone()) else {
                    return;
                };
                self.git.run_command_async(
                    ctx,
                    format!("Discard {repo_path}"),
                    true,
                    false,
                    move || runner::discard_file(&target, &repo_root, &repo_path, untracked),
                );
            }
            GitAction::DiscardAll => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Discard all changes", true, false, move || {
                        runner::discard_all_tracked(&target)
                    });
            }
            GitAction::Commit {
                message,
                amend,
                stage_all_first,
                push_after,
            } => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let label = if push_after {
                    "Commit & Push"
                } else if amend {
                    "Amend Commit"
                } else {
                    "Commit"
                };
                self.git
                    .run_command_async(ctx, label, false, true, move || {
                        let out = runner::commit(&target, &message, amend, stage_all_first)?;
                        if push_after {
                            let push_out = runner::push(&target)?;
                            Ok(if push_out.is_empty() { out } else { push_out })
                        } else {
                            Ok(out)
                        }
                    });
            }
            GitAction::Fetch => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Fetch", false, false, move || runner::fetch(&target));
            }
            GitAction::Pull => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Pull", true, false, move || runner::pull(&target));
            }
            GitAction::Push => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, "Push", false, false, move || runner::push(&target));
            }
            GitAction::Checkout(target_ref) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git.run_command_async(
                    ctx,
                    format!("Checkout {target_ref}"),
                    true,
                    false,
                    move || runner::checkout(&target, &target_ref),
                );
            }
            GitAction::CreateBranch { name, start_point } => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let label = format!("Create branch {name}");
                self.git
                    .run_command_async(ctx, label, true, false, move || {
                        runner::create_branch(&target, &name, start_point.as_deref())
                    });
            }
            GitAction::SelectCommit(hash) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git.start_commit_detail(ctx, target, hash);
            }
            GitAction::CherryPick(hash) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let short: String = hash.chars().take(7).collect();
                self.git.run_command_async(
                    ctx,
                    format!("Cherry-pick {short}"),
                    true,
                    false,
                    move || runner::cherry_pick(&target, &hash),
                );
            }
            GitAction::RevertCommit(hash) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                let short: String = hash.chars().take(7).collect();
                self.git.run_command_async(
                    ctx,
                    format!("Revert {short}"),
                    true,
                    false,
                    move || runner::revert_commit(&target, &hash),
                );
            }
            GitAction::Merge(name) => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, format!("Merge {name}"), true, false, move || {
                        runner::merge_ref(&target, &name)
                    });
            }
            GitAction::CreateTag { name, hash } => {
                let Some((_, target, _)) = self.resolve_git_target(ctx) else {
                    return;
                };
                self.git
                    .run_command_async(ctx, format!("Tag {name}"), false, false, move || {
                        runner::create_tag(&target, &name, &hash)
                    });
            }
            GitAction::LoadMoreCommits => {
                self.git.max_commits = self.git.max_commits.saturating_add(150);
                self.refresh_git(ctx);
            }
            GitAction::RevealChange {
                file,
                tree_id,
                node,
            } => {
                if let Some(view_id) = self.active_edit_view()
                    && let Some(doc_id) = self.workspace.view(view_id).map(|v| v.doc)
                {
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
}
