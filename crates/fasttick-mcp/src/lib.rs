//! FastTick MCP server library.
//!
//! Exposes FastTick's lossless XML editing, BT.CPP 4.9.0 validation, search,
//! refactoring, and diffing engine over MCP (Streamable HTTP and stdio).
//!
//! Used in two ways:
//! - Embedded inside `fasttick-app` so local or remote agents edit the live
//!   open document (local or SSH-mirrored from a robot) with visual diffs and
//!   one-click Undo / Accept & Upload.
//! - As the standalone `fasttick-mcp` binary for headless / over-the-network
//!   project editing.

pub mod http;
pub mod protocol;
pub mod stdio;
pub mod tools;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use fasttick_core::edit::History;
use fasttick_core::project::{FileId, Project};
use serde_json::Value;

use crate::protocol::{McpBackend, ToolDef, ToolResult};
use crate::tools::{ToolContext, ToolTarget, execute_tool, tool_definitions};

/// Captures the current XML text of every file in `project` as a diff baseline.
pub fn snapshot_baseline(project: &Project) -> BTreeMap<FileId, String> {
    project
        .files()
        .map(|(id, _, bt)| (id, bt.to_xml_string()))
        .collect()
}

/// Standalone in-memory backend owning a [`Project`], [`History`], and baseline.
#[derive(Debug)]
pub struct StandaloneBackend {
    inner: Mutex<StandaloneState>,
}

#[derive(Debug)]
struct StandaloneState {
    project: Project,
    history: History,
    baseline: BTreeMap<FileId, String>,
    context: ToolContext,
}

impl StandaloneBackend {
    /// Opens an XML tree file or `.ftproj` project file.
    pub fn open(path: &Path) -> Result<Self, String> {
        let is_project = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ftproj"));
        let project = if is_project {
            Project::open(path)
        } else {
            Project::open_xml(path)
        }
        .map_err(|e| e.to_string())?;
        Ok(Self::from_project(project))
    }

    /// Wraps an already-loaded [`Project`].
    pub fn from_project(project: Project) -> Self {
        let baseline = snapshot_baseline(&project);
        let active_file = project.files().next().map(|(id, _, _)| id);
        let active_tree = active_file
            .and_then(|f| project.main_tree(f))
            .and_then(|tr| project.tree(tr))
            .map(|t| t.id.clone());
        StandaloneBackend {
            inner: Mutex::new(StandaloneState {
                project,
                history: History::new(),
                baseline,
                context: ToolContext {
                    active_file,
                    active_tree,
                    ..ToolContext::default()
                },
            }),
        }
    }
}

impl McpBackend for StandaloneBackend {
    fn list_tools(&self) -> Vec<ToolDef> {
        tool_definitions()
    }

    fn call_tool(&self, name: &str, arguments: Value) -> ToolResult {
        let Ok(mut state) = self.inner.lock() else {
            return ToolResult::err("Server state lock poisoned");
        };
        let StandaloneState {
            project,
            history,
            baseline,
            context,
        } = &mut *state;
        let mut target = ToolTarget {
            project,
            history,
            baseline,
            context,
            save_handler: None,
        };
        execute_tool(&mut target, name, arguments)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Arc;

    use fasttick_core::bt::BtFile;
    use serde_json::json;

    use super::*;
    use crate::http::HttpServer;

    fn http_post(addr: std::net::SocketAddr, token: Option<&str>, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        stream.flush().unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap();
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, resp_body.to_owned())
    }

    #[test]
    fn http_mcp_end_to_end_edit_validate_diff_and_undo() {
        let xml = r#"<root BTCPP_format="4" main_tree_to_execute="Main">
  <BehaviorTree ID="Main">
    <Sequence name="root">
      <AlwaysSuccess name="ok"/>
    </Sequence>
  </BehaviorTree>
</root>
"#;
        let (project, _) = Project::with_file("demo", BtFile::parse(xml, None).unwrap());
        let backend = Arc::new(StandaloneBackend::from_project(project));
        let token = "test-secret-token".to_owned();
        let mut server = HttpServer::start("127.0.0.1:0", Some(token.clone()), backend).unwrap();
        let addr = server.addr();

        // Missing auth is rejected with 401.
        let (status, _) = http_post(addr, None, r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        assert_eq!(status, 401);

        // Initialize succeeds.
        let (status, body) = http_post(
            addr,
            Some(&token),
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["serverInfo"]["name"], "fasttick");

        // Notification returns 202 Accepted with empty body.
        let (status, body) = http_post(
            addr,
            Some(&token),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        );
        assert_eq!(status, 202);
        assert!(body.is_empty());

        // Fetch tree structure.
        let (_, body) = http_post(
            addr,
            Some(&token),
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_tree", "arguments": {} }
            })
            .to_string(),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        let tree_json: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let seq_id = tree_json["roots"][0]["node_id"].as_u64().unwrap();
        let ok_id = tree_json["roots"][0]["children"][0]["node_id"]
            .as_u64()
            .unwrap();

        // Batch edit: wrap `ok` inside a new RetryUntilSuccessful using `ref`!
        let (_, body) = http_post(
            addr,
            Some(&token),
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "batch_edit",
                    "arguments": {
                        "label": "Wrap in retry",
                        "ops": [
                            {
                                "op": "add_node",
                                "parent_node_id": seq_id,
                                "index": 0,
                                "type_id": "RetryUntilSuccessful",
                                "ports": { "num_attempts": "3" },
                                "ref": "retry"
                            },
                            {
                                "op": "move_node",
                                "node_id": ok_id,
                                "new_parent_ref": "retry",
                                "index": 0
                            }
                        ]
                    }
                }
            })
            .to_string(),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(resp["result"]["isError"], false, "{resp}");
        let edit_json: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(edit_json["diff_counts"]["added"], 1);
        assert_eq!(edit_json["diff_counts"]["moved"], 1);

        // Diff shows the semantic and XML changes.
        let (_, body) = http_post(
            addr,
            Some(&token),
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "diff_changes", "arguments": {} }
            })
            .to_string(),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        let diff_json: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(diff_json["empty"], false);
        assert!(
            diff_json["files"][0]["unified_diff"]
                .as_str()
                .unwrap()
                .contains("+      <RetryUntilSuccessful num_attempts=\"3\">")
        );

        // Undo reverts everything.
        let (_, body) = http_post(
            addr,
            Some(&token),
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "undo", "arguments": {} }
            })
            .to_string(),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(resp["result"]["isError"], false);

        server.stop();
    }
}
