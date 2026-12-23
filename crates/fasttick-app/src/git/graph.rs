//! Pure Git Graph lane layout and ref-decoration parser.
//!
//! Computes VS Code Git Graph–style colored rail lanes, straight pass-through
//! lines, incoming merge curves, and outgoing fork/merge curves for a
//! topologically ordered list of commits.

/// A parsed Git decoration badge on a commit (from `%D`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefBadge {
    /// Short display label (e.g. `main`, `origin/main`, `v0.1.6`).
    pub name: String,
    /// Visual classification of the ref.
    pub kind: RefKind,
}

/// Kind of ref decoration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// Current `HEAD` (detached or attached branch).
    Head,
    /// Local branch (`refs/heads/...`).
    LocalBranch,
    /// Remote-tracking branch (`origin/...`).
    RemoteBranch,
    /// Annotated or lightweight tag (`tag: ...`).
    Tag,
}

/// One commit parsed from `git log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitNode {
    /// Full 40-char SHA-1 / SHA-256 hash.
    pub hash: String,
    /// Abbreviated hash (e.g. `de3a730`).
    pub short_hash: String,
    /// Parent commit hashes (0 = root, 1 = normal, 2+ = merge).
    pub parents: Vec<String>,
    /// Author name.
    pub author: String,
    /// Relative commit date (e.g. `2 hours ago`).
    pub date_relative: String,
    /// First line of commit message.
    pub subject: String,
    /// Parsed branch / tag / HEAD badges.
    pub refs: Vec<RefBadge>,
    /// True if `HEAD` points directly to this commit.
    pub is_head: bool,
}

/// One vertical rail continuing straight through a graph row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneRail {
    /// Column index (0-based from left).
    pub lane: usize,
    /// Persistent color palette index.
    pub color: usize,
}

/// A line connecting two lanes inside a graph row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneEdge {
    /// Source or destination lane index.
    pub lane: usize,
    /// Persistent color palette index.
    pub color: usize,
}

/// Precomputed graph geometry for one commit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRow {
    /// Index into `commits`.
    pub commit_index: usize,
    /// Column of this commit's dot.
    pub lane: usize,
    /// Color index of this commit's dot.
    pub color: usize,
    /// True if a rail enters this commit's dot vertically from the row above.
    pub top_connected: bool,
    /// True if this commit has 2 or more parents.
    pub is_merge: bool,
    /// Active rails passing straight through from top to bottom on other lanes.
    pub pass_through: Vec<LaneRail>,
    /// Extra rails from the row above converging into `self.lane` at row center.
    pub incoming: Vec<LaneEdge>,
    /// Rails leaving `self.lane` at row center towards parent lanes at row bottom.
    pub outgoing: Vec<LaneEdge>,
    /// Highest lane index touched in this row.
    pub max_lane: usize,
}

/// Parses the `%D` ref decoration field from `git log` (supports both short
/// `--decorate=short` and full `--decorate=full` formats so local branches
/// containing `/` like `feat/grasp-retry` are distinguished from remote refs).
pub fn parse_decorations(raw: &str) -> (Vec<RefBadge>, bool) {
    let raw = raw.trim();
    if raw.is_empty() {
        return (Vec::new(), false);
    }
    let mut badges = Vec::new();
    let mut is_head = false;
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(branch) = token.strip_prefix("HEAD -> ") {
            is_head = true;
            let name = branch
                .trim()
                .strip_prefix("refs/heads/")
                .unwrap_or(branch.trim());
            badges.push(RefBadge {
                name: name.to_owned(),
                kind: RefKind::Head,
            });
        } else if token == "HEAD" {
            is_head = true;
            badges.push(RefBadge {
                name: "HEAD".to_owned(),
                kind: RefKind::Head,
            });
        } else if let Some(tag) = token.strip_prefix("tag: ") {
            let name = tag.trim().strip_prefix("refs/tags/").unwrap_or(tag.trim());
            badges.push(RefBadge {
                name: name.to_owned(),
                kind: RefKind::Tag,
            });
        } else if let Some(local) = token.strip_prefix("refs/heads/") {
            badges.push(RefBadge {
                name: local.to_owned(),
                kind: RefKind::LocalBranch,
            });
        } else if let Some(remote) = token.strip_prefix("refs/remotes/") {
            if remote.ends_with("/HEAD") {
                continue;
            }
            badges.push(RefBadge {
                name: remote.to_owned(),
                kind: RefKind::RemoteBranch,
            });
        } else if token.starts_with("origin/") || token.starts_with("upstream/") {
            if token.ends_with("/HEAD") {
                continue;
            }
            badges.push(RefBadge {
                name: token.to_owned(),
                kind: RefKind::RemoteBranch,
            });
        } else {
            badges.push(RefBadge {
                name: token.to_owned(),
                kind: RefKind::LocalBranch,
            });
        }
    }
    (badges, is_head)
}

/// Shortens git's `%ar` relative date (e.g. `"2 hours ago"` -> `"2h"`) so
/// commit subjects get maximum room in the Git Graph panel.
pub fn compact_relative_date(raw: &str) -> String {
    let mut parts = raw.split_whitespace();
    let Some(num) = parts.next() else {
        return raw.to_owned();
    };
    let Some(unit) = parts.next() else {
        return raw.to_owned();
    };
    let short = if unit.starts_with("second") {
        "s"
    } else if unit.starts_with("minute") {
        "m"
    } else if unit.starts_with("hour") {
        "h"
    } else if unit.starts_with("day") {
        "d"
    } else if unit.starts_with("week") {
        "w"
    } else if unit.starts_with("month") {
        "mo"
    } else if unit.starts_with("year") {
        "y"
    } else {
        return raw.to_owned();
    };
    format!("{num}{short}")
}

#[derive(Debug, Clone)]
struct ActiveLane {
    expected_hash: String,
    color: usize,
}

/// Computes the Git Graph lane layout for `commits` (expected in `--topo-order`).
/// Returns `(rows, total_lane_count)`.
pub fn layout_graph(commits: &[CommitNode]) -> (Vec<GraphRow>, usize) {
    let mut lanes: Vec<Option<ActiveLane>> = Vec::new();
    let mut next_color: usize = 0;
    let mut rows = Vec::with_capacity(commits.len());
    let mut global_max_lane: usize = 0;

    let alloc_slot = |lanes: &mut Vec<Option<ActiveLane>>, hash: String, color: usize| -> usize {
        if let Some(idx) = lanes.iter().position(Option::is_none) {
            lanes[idx] = Some(ActiveLane {
                expected_hash: hash,
                color,
            });
            idx
        } else {
            lanes.push(Some(ActiveLane {
                expected_hash: hash,
                color,
            }));
            lanes.len() - 1
        }
    };

    for (commit_index, commit) in commits.iter().enumerate() {
        // 1. Locate all lanes currently expecting this commit.
        let matching: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref()
                    .filter(|l| l.expected_hash == commit.hash)
                    .map(|_| i)
            })
            .collect();

        let (commit_lane, commit_color, top_connected, mut incoming) =
            if let Some(&first) = matching.first() {
                let color = lanes[first].as_ref().map_or(0, |l| l.color);
                let mut inc = Vec::new();
                for &extra in &matching[1..] {
                    if let Some(slot) = lanes[extra].take() {
                        inc.push(LaneEdge {
                            lane: extra,
                            color: slot.color,
                        });
                    }
                }
                (first, color, true, inc)
            } else {
                let color = next_color;
                next_color = next_color.wrapping_add(1);
                let slot = alloc_slot(&mut lanes, commit.hash.clone(), color);
                (slot, color, false, Vec::new())
            };

        // 2. Active rails on other lanes pass straight through this row.
        let mut pass_through = Vec::new();
        for (i, slot) in lanes.iter().enumerate() {
            if i != commit_lane
                && let Some(active) = slot
            {
                pass_through.push(LaneRail {
                    lane: i,
                    color: active.color,
                });
            }
        }

        // 3. Route outgoing edges to parents for the next row.
        let mut outgoing = Vec::new();
        if let Some(first_parent) = commit.parents.first() {
            // Check if another lane already expects `first_parent` (branch converges back).
            let existing = lanes.iter().enumerate().find_map(|(i, slot)| {
                (i != commit_lane)
                    .then(|| slot.as_ref().filter(|l| &l.expected_hash == first_parent))
                    .flatten()
                    .map(|_| i)
            });
            if let Some(target) = existing {
                lanes[commit_lane] = None;
                outgoing.push(LaneEdge {
                    lane: target,
                    color: commit_color,
                });
            } else {
                lanes[commit_lane] = Some(ActiveLane {
                    expected_hash: first_parent.clone(),
                    color: commit_color,
                });
                outgoing.push(LaneEdge {
                    lane: commit_lane,
                    color: commit_color,
                });
            }

            // Secondary parents (merge commits).
            for parent in &commit.parents[1..] {
                let existing = lanes.iter().enumerate().find_map(|(i, slot)| {
                    slot.as_ref()
                        .filter(|l| &l.expected_hash == parent)
                        .map(|l| (i, l.color))
                });
                if let Some((target, target_color)) = existing {
                    outgoing.push(LaneEdge {
                        lane: target,
                        color: target_color,
                    });
                } else {
                    let color = next_color;
                    next_color = next_color.wrapping_add(1);
                    let target = alloc_slot(&mut lanes, parent.clone(), color);
                    outgoing.push(LaneEdge {
                        lane: target,
                        color,
                    });
                }
            }
        } else {
            // Root commit: lane terminates here.
            lanes[commit_lane] = None;
        }

        // Trim trailing empty slots to keep graph compact.
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }

        incoming.sort_by_key(|e| e.lane);
        let mut row_max = commit_lane;
        for r in &pass_through {
            row_max = row_max.max(r.lane);
        }
        for e in &incoming {
            row_max = row_max.max(e.lane);
        }
        for e in &outgoing {
            row_max = row_max.max(e.lane);
        }
        global_max_lane = global_max_lane.max(row_max);

        rows.push(GraphRow {
            commit_index,
            lane: commit_lane,
            color: commit_color,
            top_connected,
            is_merge: commit.parents.len() > 1,
            pass_through,
            incoming,
            outgoing,
            max_lane: row_max,
        });
    }

    let lane_count = if rows.is_empty() {
        0
    } else {
        global_max_lane + 1
    };
    (rows, lane_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str, parents: &[&str], dec: &str) -> CommitNode {
        let (refs, is_head) = parse_decorations(dec);
        CommitNode {
            hash: hash.to_owned(),
            short_hash: hash.chars().take(7).collect(),
            parents: parents.iter().map(|s| (*s).to_owned()).collect(),
            author: "Dev".to_owned(),
            date_relative: "1h ago".to_owned(),
            subject: format!("commit {hash}"),
            refs,
            is_head,
        }
    }

    #[test]
    fn linear_history_uses_single_lane() {
        let commits = vec![
            commit("c3", &["c2"], "HEAD -> main"),
            commit("c2", &["c1"], ""),
            commit("c1", &[], ""),
        ];
        let (rows, width) = layout_graph(&commits);
        assert_eq!(width, 1);
        assert_eq!(rows.len(), 3);
        assert!(!rows[0].top_connected);
        assert!(rows[1].top_connected);
        assert!(rows[2].top_connected);
        assert!(rows[2].outgoing.is_empty());
        assert_eq!(rows[0].color, rows[1].color);
        assert_eq!(rows[1].color, rows[2].color);
    }

    #[test]
    fn branch_and_merge_opens_second_lane_and_remerges() {
        // c4 (merge c3, f1) -> c3 -> c1, f1 -> c1
        let commits = vec![
            commit("c4", &["c3", "f1"], "HEAD -> main"),
            commit("f1", &["c1"], "feature"),
            commit("c3", &["c1"], ""),
            commit("c1", &[], ""),
        ];
        let (rows, width) = layout_graph(&commits);
        assert_eq!(width, 2);
        assert!(rows[0].is_merge);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[0].outgoing.len(), 2);
        assert_eq!(rows[0].outgoing[0].lane, 0);
        assert_eq!(rows[0].outgoing[1].lane, 1);
        // f1 sits on lane 1 while lane 0 passes through.
        assert_eq!(rows[1].lane, 1);
        assert_eq!(rows[1].pass_through.len(), 1);
        assert_eq!(rows[1].pass_through[0].lane, 0);
        // c3 sits on lane 0 while lane 1 passes through expecting c1.
        assert_eq!(rows[2].lane, 0);
        assert_eq!(rows[2].outgoing[0].lane, 1); // converges into lane 1 expecting c1!
        // c1 sits on lane 1 (or converged cleanly) with no remaining open lanes.
        assert!(rows[3].outgoing.is_empty());
    }

    #[test]
    fn parse_decorations_handles_head_branches_and_tags() {
        let (refs, is_head) = parse_decorations(
            "HEAD -> refs/heads/main, tag: refs/tags/v0.1.6, refs/remotes/origin/main, refs/remotes/origin/HEAD, refs/heads/feat/grasp",
        );
        assert!(is_head);
        assert_eq!(refs.len(), 4);
        assert_eq!(
            refs[0],
            RefBadge {
                name: "main".into(),
                kind: RefKind::Head
            }
        );
        assert_eq!(
            refs[1],
            RefBadge {
                name: "v0.1.6".into(),
                kind: RefKind::Tag
            }
        );
        assert_eq!(
            refs[2],
            RefBadge {
                name: "origin/main".into(),
                kind: RefKind::RemoteBranch
            }
        );
        assert_eq!(
            refs[3],
            RefBadge {
                name: "feat/grasp".into(),
                kind: RefKind::LocalBranch
            }
        );
        assert_eq!(compact_relative_date("3 hours ago"), "3h");
        assert_eq!(compact_relative_date("1 second ago"), "1s");
        assert_eq!(compact_relative_date("2 months ago"), "2mo");
    }
}
