//! Requests from panels and tabs to the app.
//!
//! Panels draw while the app is borrowed in parts. A panel that wants a
//! change outside its own data pushes an [`AppAction`]; the app runs the
//! actions after the frame's dock pass.

use std::path::PathBuf;

use fasttick_core::runtime::{InstanceIndex, Uid};

use crate::documents::{DocId, ViewId};
use crate::edit_ops::EditOp;
use crate::jobs::DialogPurpose;
use crate::shortcuts::Command;

/// A request to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum AppAction {
    /// Run a command (as from the menu).
    Command(Command),
    /// Open a file (tree, project or log, by extension).
    OpenPath(PathBuf),
    /// Close a document view.
    CloseView(ViewId),
    /// Show another tree of the document in a view.
    SetViewRoot(ViewId, InstanceIndex),
    /// Open a tree of a document in a new tab.
    OpenTreeInNewTab(DocId, InstanceIndex),
    /// Expand the path to a SubTree instance and focus its node.
    RevealInstance(ViewId, InstanceIndex),
    /// Show a node of a document: expand the SubTrees above it, select it
    /// and move the view to it.
    RevealNode(DocId, Uid),
    /// Connect to an executor.
    Connect {
        /// Host name or address.
        host: String,
        /// Server port (the notification port is the next one).
        port: u16,
    },
    /// Open a file dialog for a purpose (save a recording, export, ...).
    PickFile(DialogPurpose),
    /// Remove the recent-files list.
    ClearRecent,
    /// Change the edit document of a view (see [`crate::edit_ops`]).
    Edit(ViewId, EditOp),
    /// Opens a file dialog for a project change of an edit view (add a
    /// file, make a new file, save the project file).
    ProjectFile {
        /// The edit view.
        view: ViewId,
        /// The dialog.
        purpose: DialogPurpose,
    },
    /// Opens the model dialog for a new model (`None`) or for the model with
    /// this ID.
    EditModel {
        /// The edit view.
        view: ViewId,
        /// The model ID.
        model: Option<String>,
    },
    /// Asks for a name, then runs the edit that needs it.
    PromptName {
        /// The edit view.
        view: ViewId,
        /// What the name is for.
        purpose: NamePurpose,
    },
    /// Asks for a new name and scope to rename a port/remapping of a `<SubTree>` node.
    PromptRenamePort {
        /// The edit view.
        view: ViewId,
        /// The `<SubTree>` node.
        node: fasttick_core::xml::NodeId,
        /// The current port name.
        old: String,
    },
    /// Adds the XML files of the folder that have the missing trees and
    /// node models of a document.
    AddMissingFiles(DocId),
    /// Shows the nodes that use a blackboard key in the search panel.
    FindKey(String),
    /// Copies the files of a document from the robot again.
    ReloadRemote(DocId),
    /// Opens the search popup that adds a node (see [`crate::add_popup`]).
    OpenAddPopup {
        /// The edit view.
        view: ViewId,
        /// Where the node goes: a node and a placement, or `None` for an
        /// unconnected node.
        target: Option<(fasttick_core::xml::NodeId, crate::edit_ops::Placement)>,
        /// What the popup adds, for example "Add a child of Sequence".
        title: String,
        /// The top-left corner of the popup on the screen.
        pos: egui::Pos2,
    },
    /// Select an element of the edit document of a view and show it.
    RevealXml {
        /// The view.
        view: ViewId,
        /// The file of the element.
        file: fasttick_core::project::FileId,
        /// The element.
        node: fasttick_core::xml::NodeId,
    },
    /// An action from the right-side Agent panel.
    Agent(AgentAction),
    /// An action from the Git Source Control & Git Graph panel.
    Git(GitAction),
    /// Switch the active canvas comparison mode (`Diff` / `Original` / `Current`).
    SetDiffViewMode(DocId, crate::editor::DiffViewMode),
}

/// Requests from the Agent panel to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// Send a user instruction to the local CLI agent.
    SendPrompt(String),
    /// Stop the running CLI agent turn.
    Stop,
    /// Clear the Agent chat history and reset the CLI session.
    ClearChat,
    /// Accept the staged agent changes (optionally saving, and uploading if
    /// the document is from a robot).
    Accept {
        /// True to save to disk (and upload to robot over SSH if remote).
        save: bool,
    },
    /// Reject or revert the agent changes back to the pre-turn baseline.
    Reject,
    /// Show or hide the visual diff overlay on the canvas.
    SetDiffOverlay(bool),
    /// Start or restart the embedded MCP HTTP server.
    RestartMcp,
    /// Stop the embedded MCP HTTP server.
    StopMcp,
    /// Focus a change from the semantic diff list on the canvas.
    RevealChange {
        /// File containing the change.
        file: fasttick_core::project::FileId,
        /// Tree ID, if applicable.
        tree_id: Option<String>,
        /// Target XML node, if still present in the tree.
        node: Option<fasttick_core::xml::NodeId>,
    },
}

/// Requests from the Git panel (VS Code Source Control + Git Graph) to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitAction {
    /// Refresh status, branches, tags, commit graph, and canvas diff baseline.
    Refresh,
    /// Toggle the Git visual diff overlay on the tree canvas.
    SetDiffOnCanvas(bool),
    /// Compare the live working tree against a ref (`HEAD`, `:0:`, branch, tag, or commit hash).
    CompareWorkingAgainst {
        /// Git ref spec.
        git_ref: String,
        /// Friendly label shown in the UI.
        label: String,
    },
    /// Inspect the semantic + XML diff of a historical commit against its parent.
    InspectCommitDiff {
        /// Full commit hash.
        hash: String,
        /// Short commit hash.
        short: String,
        /// Commit subject.
        subject: String,
    },
    /// Inspect a single changed file (staged vs HEAD, or working tree vs index).
    InspectFileDiff {
        /// Repo-relative POSIX path.
        repo_path: String,
        /// True for staged change, false for unstaged change.
        staged: bool,
    },
    /// Stage one file.
    StageFile(String),
    /// Stage all changes.
    StageAll,
    /// Unstage one file.
    UnstageFile(String),
    /// Unstage all staged changes.
    UnstageAll,
    /// Discard unstaged changes to one file (or remove untracked file).
    DiscardFile {
        /// Repo-relative POSIX path.
        repo_path: String,
        /// True if untracked.
        untracked: bool,
    },
    /// Discard all unstaged tracked changes.
    DiscardAll,
    /// Commit staged changes (or stage all first if nothing is staged).
    Commit {
        /// Commit message.
        message: String,
        /// Pass `--amend`.
        amend: bool,
        /// Stage all changes first (VS Code auto-stage behavior when index is empty).
        stage_all_first: bool,
        /// Push immediately after a successful commit (`Commit & Push`).
        push_after: bool,
    },
    /// Fetch all remotes (`git fetch --all --prune`).
    Fetch,
    /// Pull from upstream (`git pull`).
    Pull,
    /// Push to upstream (`git push`).
    Push,
    /// Checkout an existing branch or commit hash.
    Checkout(String),
    /// Create and checkout a new branch.
    CreateBranch {
        /// New branch name.
        name: String,
        /// Optional base commit/ref (`None` = HEAD).
        start_point: Option<String>,
    },
    /// Select a commit in Git Graph and load its full details + changed file list.
    SelectCommit(String),
    /// Cherry-pick a commit onto HEAD.
    CherryPick(String),
    /// Revert a commit cleanly (`git revert --no-edit`).
    RevertCommit(String),
    /// Merge a branch or commit into HEAD.
    Merge(String),
    /// Create a tag on a commit.
    CreateTag {
        /// Tag name.
        name: String,
        /// Commit hash.
        hash: String,
    },
    /// Load more commits in Git Graph.
    LoadMoreCommits,
    /// Focus a semantic diff item on the canvas.
    RevealChange {
        /// File containing the change.
        file: fasttick_core::project::FileId,
        /// Tree ID, if applicable.
        tree_id: Option<String>,
        /// Target XML node, if present.
        node: Option<fasttick_core::xml::NodeId>,
    },
}

/// What a name prompt is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamePurpose {
    /// The ID of a new tree made from the selected nodes.
    CreateSubTree,
    /// The ID of a new empty tree.
    AddTree,
    /// The new ID of a tree.
    RenameTree {
        /// The old ID.
        old: String,
        /// The file of the tree (`None`: the first file with the ID).
        file: Option<fasttick_core::project::FileId>,
    },
}

impl NamePurpose {
    /// The title of the prompt.
    pub fn title(&self) -> String {
        match self {
            NamePurpose::CreateSubTree => "Create SubTree from selection".to_owned(),
            NamePurpose::AddTree => "Add tree".to_owned(),
            NamePurpose::RenameTree { old, .. } => format!("Rename tree {old}"),
        }
    }

    /// The text of the OK button.
    pub fn ok_text(&self) -> &'static str {
        match self {
            NamePurpose::CreateSubTree => "Create",
            NamePurpose::AddTree => "Add",
            NamePurpose::RenameTree { .. } => "Rename",
        }
    }

    /// The edit operation for a name.
    pub fn op(&self, name: String) -> EditOp {
        match self {
            NamePurpose::CreateSubTree => EditOp::CreateSubTree { tree_id: name },
            NamePurpose::AddTree => EditOp::AddTree { id: name },
            NamePurpose::RenameTree { old, file } => EditOp::RenameTree {
                old: old.clone(),
                new: name,
                file: *file,
            },
        }
    }
}
