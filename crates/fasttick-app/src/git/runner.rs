//! Zero-dependency Git CLI runner supporting both local repositories and
//! remote repositories on a robot over FastTick's existing SSH transport.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::remote::ssh::{self, SshConfig};
use crate::remote::{RemoteHost, shell_quote};

use super::graph::{CommitNode, parse_decorations};

/// Where Git commands execute.
#[derive(Debug, Clone)]
pub enum GitTarget {
    /// Local filesystem directory.
    Local {
        /// Working directory inside (or at) the repository.
        dir: PathBuf,
    },
    /// Remote robot over SSH.
    Remote {
        /// SSH host.
        host: RemoteHost,
        /// POSIX folder on the robot containing the active file.
        dir: String,
        /// SSH configuration (reuses OpenSSH ControlMaster).
        config: SshConfig,
    },
}

impl GitTarget {
    /// Stable identity key for detecting when the active document's repo changes.
    pub fn key(&self) -> String {
        match self {
            GitTarget::Local { dir } => format!("local:{}", dir.display()),
            GitTarget::Remote { host, dir, .. } => format!("remote:{}:{dir}", host.label()),
        }
    }

    /// True if targeting a remote robot over SSH.
    pub fn is_remote(&self) -> bool {
        matches!(self, GitTarget::Remote { .. })
    }
}

/// One changed file entry reported by `git status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFileChange {
    /// Repository-relative POSIX path (e.g. `trees/pick_place.xml`).
    pub repo_path: String,
    /// Original path if renamed/copied.
    pub orig_path: Option<String>,
    /// Single-letter status code (`M`, `A`, `D`, `R`, `C`, `U`, `?`).
    pub status: char,
    /// True if this entry is in the staged index; false if unstaged / untracked.
    pub staged: bool,
}

impl GitFileChange {
    /// Human-readable status word.
    pub fn status_label(&self) -> &'static str {
        match self.status {
            'M' => "Modified",
            'A' => "Added",
            'D' => "Deleted",
            'R' => "Renamed",
            'C' => "Copied",
            'U' => "Conflict",
            '?' => "Untracked",
            _ => "Changed",
        }
    }

    /// Basename for compact display.
    pub fn file_name(&self) -> &str {
        self.repo_path.rsplit('/').next().unwrap_or(&self.repo_path)
    }

    /// Parent directory portion inside the repo, if any.
    pub fn dir_prefix(&self) -> Option<&str> {
        self.repo_path.rsplit_once('/').map(|(d, _)| d)
    }
}

/// A local or remote Git branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranch {
    /// Branch display name (e.g. `main` or `origin/main`).
    pub name: String,
    /// True if this is the currently checked-out branch.
    pub is_current: bool,
    /// True if this is a remote-tracking branch.
    pub is_remote: bool,
    /// Short commit hash at tip.
    pub tip: String,
}

/// One file changed inside a specific commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFileEntry {
    /// Status code (`M`, `A`, `D`, `R`, ...).
    pub status: char,
    /// Repository-relative path.
    pub path: String,
    /// Previous path if renamed.
    pub old_path: Option<String>,
}

/// Detailed view of a single commit (shown when selecting a row in Git Graph).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetail {
    /// Full hash.
    pub hash: String,
    /// Short hash.
    pub short_hash: String,
    /// Parent hashes.
    pub parents: Vec<String>,
    /// Author name.
    pub author: String,
    /// Author email.
    pub email: String,
    /// ISO date string.
    pub date: String,
    /// Full commit message (subject + body).
    pub message: String,
    /// Files modified in this commit.
    pub files: Vec<CommitFileEntry>,
}

/// Complete snapshot of repository state for the Git panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoSnapshot {
    /// Absolute path of the Git repo root (POSIX on remote, native on local).
    pub root: String,
    /// Current branch name, or detached short hash (e.g. `HEAD (de3a730)`).
    pub branch: String,
    /// True if HEAD is detached.
    pub detached: bool,
    /// Full HEAD commit hash (empty in an unborn repo with no commits).
    pub head_hash: String,
    /// Upstream tracking branch name, if configured (e.g. `origin/main`).
    pub upstream: Option<String>,
    /// Commits ahead of upstream.
    pub ahead: usize,
    /// Commits behind upstream.
    pub behind: usize,
    /// Staged changes (index vs HEAD).
    pub staged: Vec<GitFileChange>,
    /// Working tree changes (working tree vs index) + untracked files.
    pub unstaged: Vec<GitFileChange>,
    /// Local & remote branches.
    pub branches: Vec<GitBranch>,
    /// Recent tags.
    pub tags: Vec<String>,
    /// Commits for Git Graph (topologically ordered).
    pub commits: Vec<CommitNode>,
}

/// Raw command output.
struct GitOutput {
    status: i32,
    stdout: Vec<u8>,
    stderr: String,
}

fn run_git_raw(target: &GitTarget, args: &[&str]) -> Result<GitOutput, String> {
    match target {
        GitTarget::Local { dir } => {
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(dir)
                .args(["-c", "core.quotepath=false"])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd
                .output()
                .map_err(|e| format!("Failed to start git: {e}"))?;
            Ok(GitOutput {
                status: out.status.code().unwrap_or(-1),
                stdout: out.stdout,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            })
        }
        GitTarget::Remote { host, dir, config } => {
            let mut quoted_args = Vec::with_capacity(args.len() + 4);
            quoted_args.push("git".to_owned());
            quoted_args.push("-C".to_owned());
            quoted_args.push(shell_quote(dir));
            quoted_args.push("-c".to_owned());
            quoted_args.push("core.quotepath=false".to_owned());
            for a in args {
                quoted_args.push(shell_quote(a));
            }
            let script = quoted_args.join(" ");
            match ssh::run(config, host, &script, b"") {
                Ok(out) => Ok(GitOutput {
                    status: 0,
                    stdout: out.stdout,
                    stderr: out.stderr.trim().to_owned(),
                }),
                Err(ssh::SshError::Command { code, message }) => Ok(GitOutput {
                    status: code.unwrap_or(1),
                    stdout: Vec::new(),
                    stderr: message.trim().to_owned(),
                }),
                Err(err) => Err(err.to_string()),
            }
        }
    }
}

fn run_git(target: &GitTarget, args: &[&str]) -> Result<String, String> {
    let out = run_git_raw(target, args)?;
    if out.status != 0 {
        let msg = if out.stderr.is_empty() {
            format!(
                "git {} failed (exit {})",
                args.first().copied().unwrap_or(""),
                out.status
            )
        } else {
            out.stderr
        };
        return Err(msg);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Loads a full repository snapshot: root, status, branches, tags, and graph commits.
pub fn load_snapshot(
    target: &GitTarget,
    max_commits: usize,
    branch_filter: Option<&str>,
) -> Result<RepoSnapshot, String> {
    let root = run_git(target, &["rev-parse", "--show-toplevel"])?
        .trim()
        .to_owned();
    if root.is_empty() {
        return Err("Not a Git repository.".to_owned());
    }

    let status_text = run_git(target, &["status", "--porcelain=v2", "--branch", "-uall"])?;
    let mut snap = parse_porcelain_v2(&status_text);
    snap.root = root;

    // Branches (local + remote).
    if let Ok(br_text) = run_git(
        target,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(HEAD)\t%(refname)\t%(refname:short)\t%(objectname:short)",
            "refs/heads",
            "refs/remotes",
        ],
    ) {
        snap.branches = parse_branches(&br_text);
    }

    // Tags (up to 40 newest).
    if let Ok(tag_text) = run_git(target, &["tag", "--list", "--sort=-creatordate"]) {
        snap.tags = tag_text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(40)
            .map(str::to_owned)
            .collect();
    }

    // Commits for Git Graph (`--decorate=full` distinguishes local `feat/...` from remotes).
    let limit = format!("--max-count={max_commits}");
    let fmt = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ar%x1f%s%x1f%D";
    let mut log_args = vec!["log", "--topo-order", "--decorate=full", &limit, fmt];
    if let Some(branch) = branch_filter.filter(|b| !b.is_empty()) {
        log_args.push(branch);
    } else {
        log_args.push("--all");
    }
    if let Ok(log_text) = run_git(target, &log_args) {
        snap.commits = parse_git_log(&log_text);
    }

    Ok(snap)
}

/// Parses `git status --porcelain=v2 --branch`.
pub fn parse_porcelain_v2(text: &str) -> RepoSnapshot {
    let mut snap = RepoSnapshot::default();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.oid ") {
            let oid = rest.trim();
            if oid != "(initial)" {
                snap.head_hash = oid.to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("# branch.head ") {
            let head = rest.trim();
            if head == "(detached)" {
                snap.detached = true;
                let short: String = snap.head_hash.chars().take(7).collect();
                snap.branch = if short.is_empty() {
                    "HEAD (detached)".to_owned()
                } else {
                    format!("HEAD ({short})")
                };
            } else {
                snap.branch = head.to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            snap.upstream = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for tok in rest.split_whitespace() {
                if let Some(n) = tok.strip_prefix('+') {
                    snap.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = tok.strip_prefix('-') {
                    snap.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("1 ") {
            // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
            let parts: Vec<&str> = rest.splitn(8, ' ').collect();
            if parts.len() == 8 {
                let xy: Vec<char> = parts[0].chars().collect();
                let path = parts[7].to_owned();
                push_xy(
                    &mut snap,
                    xy.first().copied(),
                    xy.get(1).copied(),
                    path,
                    None,
                );
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            // 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\t<origPath>
            let parts: Vec<&str> = rest.splitn(9, ' ').collect();
            if parts.len() == 9 {
                let xy: Vec<char> = parts[0].chars().collect();
                let (path, orig) = match parts[8].split_once('\t') {
                    Some((p, o)) => (p.to_owned(), Some(o.to_owned())),
                    None => (parts[8].to_owned(), None),
                };
                push_xy(
                    &mut snap,
                    xy.first().copied(),
                    xy.get(1).copied(),
                    path,
                    orig,
                );
            }
        } else if let Some(rest) = line.strip_prefix("u ") {
            // Unmerged entry: u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
            let parts: Vec<&str> = rest.splitn(10, ' ').collect();
            if parts.len() == 10 {
                snap.unstaged.push(GitFileChange {
                    repo_path: parts[9].to_owned(),
                    orig_path: None,
                    status: 'U',
                    staged: false,
                });
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            snap.unstaged.push(GitFileChange {
                repo_path: path.to_owned(),
                orig_path: None,
                status: '?',
                staged: false,
            });
        }
    }
    snap
}

fn push_xy(
    snap: &mut RepoSnapshot,
    x: Option<char>,
    y: Option<char>,
    path: String,
    orig: Option<String>,
) {
    if let Some(ch) = x
        && ch != '.'
    {
        snap.staged.push(GitFileChange {
            repo_path: path.clone(),
            orig_path: orig.clone(),
            status: ch,
            staged: true,
        });
    }
    if let Some(ch) = y
        && ch != '.'
    {
        snap.unstaged.push(GitFileChange {
            repo_path: path,
            orig_path: orig,
            status: ch,
            staged: false,
        });
    }
}

fn parse_branches(text: &str) -> Vec<GitBranch> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let head = parts.next().unwrap_or("");
        let full = parts.next().unwrap_or("");
        let short = parts.next().unwrap_or("");
        let tip = parts.next().unwrap_or("");
        if short.is_empty() || short.ends_with("/HEAD") {
            continue;
        }
        out.push(GitBranch {
            name: short.to_owned(),
            is_current: head.trim() == "*",
            is_remote: full.starts_with("refs/remotes/"),
            tip: tip.to_owned(),
        });
    }
    out
}

/// Parses `git log --format=%H%x1f%h%x1f%P%x1f%an%x1f%ar%x1f%s%x1f%D`.
pub fn parse_git_log(text: &str) -> Vec<CommitNode> {
    let mut commits = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\x1f').collect();
        if parts.len() < 6 {
            continue;
        }
        let hash = parts[0].trim().to_owned();
        let short_hash = parts[1].trim().to_owned();
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let author = parts[3].to_owned();
        let date_relative = parts[4].to_owned();
        let subject = parts[5].to_owned();
        let dec = parts.get(6).copied().unwrap_or("");
        let (refs, is_head) = parse_decorations(dec);
        commits.push(CommitNode {
            hash,
            short_hash,
            parents,
            author,
            date_relative,
            subject,
            refs,
            is_head,
        });
    }
    commits
}

/// Reads the contents of a set of repo-relative paths at `git_ref`
/// (e.g. `"HEAD"`, `"main"`, `""` for the staged index `:path`).
/// Missing files at that ref simply map to empty string `""`.
pub fn show_files_at_ref(
    target: &GitTarget,
    git_ref: &str,
    repo_paths: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for repo_path in repo_paths {
        let spec = if git_ref.is_empty() || git_ref == ":0:" {
            format!(":{repo_path}")
        } else {
            format!("{git_ref}:{repo_path}")
        };
        let out = run_git_raw(target, &["show", &spec])?;
        if out.status == 0 {
            map.insert(
                repo_path.clone(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            );
        } else {
            // File did not exist at `git_ref` (newly added or untracked).
            map.insert(repo_path.clone(), String::new());
        }
    }
    Ok(map)
}

/// Reads a working-tree file directly from the repo root (used for inspecting
/// non-open files in the repository).
pub fn read_working_file(target: &GitTarget, repo_root: &str, repo_path: &str) -> String {
    match target {
        GitTarget::Local { .. } => {
            let full = Path::new(repo_root).join(repo_path);
            std::fs::read_to_string(full).unwrap_or_default()
        }
        GitTarget::Remote { host, config, .. } => {
            let full = format!("{}/{}", repo_root.trim_end_matches('/'), repo_path);
            let script = format!("cat -- {}", shell_quote(&full));
            ssh::run(config, host, &script, b"")
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        }
    }
}

/// Loads full metadata + changed file list for one commit.
pub fn load_commit_detail(target: &GitTarget, hash: &str) -> Result<CommitDetail, String> {
    let meta = run_git(
        target,
        &[
            "show",
            "-s",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ai%x1f%B",
            hash,
        ],
    )?;
    let parts: Vec<&str> = meta.splitn(7, '\x1f').collect();
    if parts.len() < 7 {
        return Err("Could not parse commit metadata.".to_owned());
    }
    let files_raw = run_git(
        target,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "--root",
            "-m",
            "--first-parent",
            hash,
        ],
    )?;
    let mut files = Vec::new();
    for line in files_raw.lines() {
        let mut cols = line.split('\t');
        let Some(code_str) = cols.next() else {
            continue;
        };
        let status = code_str.chars().next().unwrap_or('M');
        if status == 'R' || status == 'C' {
            if let (Some(old), Some(new)) = (cols.next(), cols.next()) {
                files.push(CommitFileEntry {
                    status,
                    path: new.to_owned(),
                    old_path: Some(old.to_owned()),
                });
            }
        } else if let Some(path) = cols.next() {
            files.push(CommitFileEntry {
                status,
                path: path.to_owned(),
                old_path: None,
            });
        }
    }
    Ok(CommitDetail {
        hash: parts[0].trim().to_owned(),
        short_hash: parts[1].trim().to_owned(),
        parents: parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        author: parts[3].trim().to_owned(),
        email: parts[4].trim().to_owned(),
        date: parts[5].trim().to_owned(),
        message: parts[6].trim().to_owned(),
        files,
    })
}

/// Converts a file path (local path or remote POSIX path) to a repo-relative POSIX path.
pub fn to_repo_relative(repo_root: &str, file_path: &str) -> Option<String> {
    let norm_root = repo_root.replace('\\', "/");
    let norm_root = norm_root.trim_end_matches('/');
    let norm_file = file_path.replace('\\', "/");
    if let Some(rest) = norm_file.strip_prefix(norm_root)
        && let Some(rel) = rest.strip_prefix('/')
    {
        return Some(rel.to_owned());
    }
    // Fallback: try canonicalizing on local paths (handles symlinks like /var -> /private/var).
    let canon_root = std::fs::canonicalize(repo_root).ok()?;
    let canon_file = std::fs::canonicalize(file_path).ok()?;
    let rel = canon_file.strip_prefix(&canon_root).ok()?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

// ---------------------------------------------------------------------------
// Mutating Git actions
// ---------------------------------------------------------------------------

/// Stages one file.
pub fn stage_file(target: &GitTarget, repo_path: &str) -> Result<String, String> {
    run_git(target, &["add", "--", repo_path])
}

/// Stages all changes in the repository.
pub fn stage_all(target: &GitTarget) -> Result<String, String> {
    run_git(target, &["add", "-A"])
}

/// Unstages one file (works even on an unborn repo with no `HEAD`).
pub fn unstage_file(target: &GitTarget, repo_path: &str) -> Result<String, String> {
    let res = run_git(target, &["restore", "--staged", "--", repo_path]);
    if res.is_ok() {
        return res;
    }
    // Fallback for initial commit before HEAD exists.
    run_git(target, &["rm", "--cached", "--", repo_path])
}

/// Unstages all files.
pub fn unstage_all(target: &GitTarget) -> Result<String, String> {
    let res = run_git(target, &["restore", "--staged", "."]);
    if res.is_ok() {
        return res;
    }
    run_git(target, &["reset"])
}

/// Discards unstaged changes to one file (removes untracked file if `untracked`).
pub fn discard_file(
    target: &GitTarget,
    repo_root: &str,
    repo_path: &str,
    untracked: bool,
) -> Result<String, String> {
    if untracked {
        match target {
            GitTarget::Local { .. } => {
                let p = Path::new(repo_root).join(repo_path);
                std::fs::remove_file(&p)
                    .map_err(|e| format!("Could not remove {}: {e}", p.display()))?;
                Ok(format!("Removed untracked file {repo_path}."))
            }
            GitTarget::Remote { host, config, .. } => {
                let full = format!("{}/{}", repo_root.trim_end_matches('/'), repo_path);
                let script = format!("rm -f -- {}", shell_quote(&full));
                ssh::run(config, host, &script, b"").map_err(|e| e.to_string())?;
                Ok(format!("Removed untracked file {repo_path}."))
            }
        }
    } else {
        run_git(target, &["checkout", "--", repo_path])
    }
}

/// Discards all unstaged tracked changes.
pub fn discard_all_tracked(target: &GitTarget) -> Result<String, String> {
    run_git(target, &["checkout", "--", "."])
}

/// Commits staged changes (or stages all first if `stage_all_first`).
pub fn commit(
    target: &GitTarget,
    message: &str,
    amend: bool,
    stage_all_first: bool,
) -> Result<String, String> {
    if stage_all_first {
        stage_all(target)?;
    }
    let mut args = vec!["commit", "-m", message];
    if amend {
        args.push("--amend");
    }
    run_git(target, &args)
}

/// Runs `git fetch --all --prune`.
pub fn fetch(target: &GitTarget) -> Result<String, String> {
    run_git(target, &["fetch", "--all", "--prune"])
}

/// Runs `git pull`.
pub fn pull(target: &GitTarget) -> Result<String, String> {
    run_git(target, &["pull"])
}

/// Runs `git push` (sets upstream automatically if needed).
pub fn push(target: &GitTarget) -> Result<String, String> {
    let out = run_git_raw(target, &["push"])?;
    if out.status == 0 {
        let msg = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return Ok(if msg.is_empty() { out.stderr } else { msg });
    }
    // If branch has no upstream yet, try `-u origin HEAD`.
    if out.stderr.contains("no upstream branch") || out.stderr.contains("set-upstream") {
        return run_git(target, &["push", "-u", "origin", "HEAD"]);
    }
    Err(if out.stderr.is_empty() {
        format!("git push failed (exit {})", out.status)
    } else {
        out.stderr
    })
}

/// Checks out an existing branch or commit hash.
pub fn checkout(target: &GitTarget, target_ref: &str) -> Result<String, String> {
    run_git(target, &["checkout", target_ref])
}

/// Creates and checks out a new branch (optionally at `start_point`).
pub fn create_branch(
    target: &GitTarget,
    name: &str,
    start_point: Option<&str>,
) -> Result<String, String> {
    match start_point {
        Some(sp) if !sp.is_empty() => run_git(target, &["checkout", "-b", name, sp]),
        _ => run_git(target, &["checkout", "-b", name]),
    }
}

/// Cherry-picks a commit onto HEAD.
pub fn cherry_pick(target: &GitTarget, hash: &str) -> Result<String, String> {
    run_git(target, &["cherry-pick", hash])
}

/// Reverts a commit cleanly (`--no-edit`).
pub fn revert_commit(target: &GitTarget, hash: &str) -> Result<String, String> {
    run_git(target, &["revert", "--no-edit", hash])
}

/// Merges a branch or commit into HEAD.
pub fn merge_ref(target: &GitTarget, name: &str) -> Result<String, String> {
    run_git(target, &["merge", name])
}

/// Creates a lightweight tag at `hash`.
pub fn create_tag(target: &GitTarget, tag_name: &str, hash: &str) -> Result<String, String> {
    run_git(target, &["tag", tag_name, hash])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_porcelain_v2_extracts_branch_ab_and_staged_unstaged() {
        let sample = "\
# branch.oid 0123456789abcdef0123456789abcdef01234567
# branch.head main
# branch.upstream origin/main
# branch.ab +2 -1
1 MM N... 100644 100644 100644 aaa bbb trees/main.xml
1 A. N... 000000 100644 100644 000 ccc trees/new.xml
1 .D N... 100644 100644 000000 ddd ddd trees/old.xml
2 R. N... 100644 100644 100644 eee eee R100 trees/renamed.xml\ttrees/orig.xml
? trees/untracked.xml
";
        let snap = parse_porcelain_v2(sample);
        assert_eq!(snap.branch, "main");
        assert!(!snap.detached);
        assert_eq!(snap.upstream.as_deref(), Some("origin/main"));
        assert_eq!(snap.ahead, 2);
        assert_eq!(snap.behind, 1);
        assert_eq!(snap.staged.len(), 3);
        assert_eq!(snap.staged[0].repo_path, "trees/main.xml");
        assert_eq!(snap.staged[0].status, 'M');
        assert_eq!(snap.staged[1].status, 'A');
        assert_eq!(snap.staged[2].status, 'R');
        assert_eq!(snap.staged[2].orig_path.as_deref(), Some("trees/orig.xml"));
        assert_eq!(snap.unstaged.len(), 3);
        assert_eq!(snap.unstaged[0].status, 'M');
        assert_eq!(snap.unstaged[1].status, 'D');
        assert_eq!(snap.unstaged[2].status, '?');
        assert_eq!(snap.unstaged[2].repo_path, "trees/untracked.xml");
    }

    #[test]
    fn local_git_repo_roundtrip() {
        let tmp = std::env::temp_dir().join(format!(
            "fasttick_git_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let target = GitTarget::Local { dir: tmp.clone() };
        run_git(&target, &["init", "-b", "main"]).unwrap();
        run_git(&target, &["config", "user.name", "FastTick Test"]).unwrap();
        run_git(&target, &["config", "user.email", "test@example.com"]).unwrap();

        let xml_path = tmp.join("main.xml");
        std::fs::write(
            &xml_path,
            "<root BTCPP_format=\"4\"><BehaviorTree ID=\"Main\"><AlwaysSuccess/></BehaviorTree></root>\n",
        )
        .unwrap();
        stage_file(&target, "main.xml").unwrap();
        commit(&target, "Initial tree", false, false).unwrap();

        // Modify working tree and verify status + show_files_at_ref.
        std::fs::write(
            &xml_path,
            "<root BTCPP_format=\"4\"><BehaviorTree ID=\"Main\"><AlwaysFailure/></BehaviorTree></root>\n",
        )
        .unwrap();
        let snap = load_snapshot(&target, 50, None).unwrap();
        assert_eq!(snap.branch, "main");
        assert_eq!(snap.commits.len(), 1);
        assert_eq!(snap.commits[0].subject, "Initial tree");
        assert_eq!(snap.unstaged.len(), 1);
        assert_eq!(snap.unstaged[0].repo_path, "main.xml");

        let at_head = show_files_at_ref(&target, "HEAD", &["main.xml".to_owned()]).unwrap();
        assert!(at_head["main.xml"].contains("AlwaysSuccess"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
