//! MCP (Model Context Protocol) JSON-RPC 2.0 protocol layer.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Default MCP protocol version advertised by FastTick.
pub const PROTOCOL_VERSION: &str = "2025-03-26";

/// Metadata describing one MCP tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDef {
    /// Tool name (e.g. `batch_edit`).
    pub name: String,
    /// Human-readable description for the LLM.
    pub description: String,
    /// JSON Schema for tool arguments.
    pub input_schema: Value,
}

/// The result of executing one MCP tool call.
#[derive(Debug, Clone)]
pub struct ToolResult {
    /// Text content returned to the model (JSON or plain text).
    pub text: String,
    /// True if the tool call failed (sets MCP `isError: true`).
    pub is_error: bool,
}

impl ToolResult {
    /// Successful JSON payload result.
    pub fn ok_json(value: &impl Serialize) -> Self {
        let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
        ToolResult {
            text,
            is_error: false,
        }
    }

    /// Successful plain text result.
    pub fn ok_text(text: impl Into<String>) -> Self {
        ToolResult {
            text: text.into(),
            is_error: false,
        }
    }

    /// Tool error result.
    pub fn err(message: impl Into<String>) -> Self {
        ToolResult {
            text: message.into(),
            is_error: true,
        }
    }
}

/// Backend that provides tool definitions and handles tool calls.
pub trait McpBackend: Send + Sync {
    /// Available MCP tools.
    fn list_tools(&self) -> Vec<ToolDef>;
    /// Execute a tool call.
    fn call_tool(&self, name: &str, arguments: Value) -> ToolResult;
}

/// Outcome of dispatching a single JSON-RPC message.
#[derive(Debug, Clone)]
pub enum DispatchOutcome {
    /// JSON-RPC response payload to return to the client.
    Response(Value),
    /// Notification (no `id`): no response body should be sent (HTTP 202).
    Notification,
}

/// Handles one parsed JSON-RPC 2.0 message against `backend`.
pub fn dispatch_message(backend: &dyn McpBackend, msg: &Value) -> DispatchOutcome {
    let id = msg.get("id").cloned();
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return match id {
            Some(id) => DispatchOutcome::Response(jsonrpc_error(
                id,
                -32600,
                "Invalid Request: missing method",
            )),
            None => DispatchOutcome::Notification,
        };
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    // Notifications (no `id`) do not receive a JSON-RPC response.
    let Some(id) = id else {
        return DispatchOutcome::Notification;
    };

    let response = match method {
        "initialize" => {
            let client_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": client_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "fasttick",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
        }
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => {
            let tools = backend.list_tools();
            jsonrpc_ok(id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return DispatchOutcome::Response(jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params: missing tool name",
                ));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let res = backend.call_tool(name, arguments);
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": res.text }],
                    "isError": res.is_error
                }),
            )
        }
        "resources/list" => jsonrpc_ok(id, json!({ "resources": [] })),
        "prompts/list" => jsonrpc_ok(id, json!({ "prompts": [] })),
        other => jsonrpc_error(id, -32601, &format!("Method not found: {other}")),
    };
    DispatchOutcome::Response(response)
}

/// Dispatches raw JSON text (handles single object or JSON-RPC batch array).
pub fn dispatch_raw(backend: &dyn McpBackend, body: &str) -> DispatchOutcome {
    let parsed: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(err) => {
            return DispatchOutcome::Response(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {err}"),
            ));
        }
    };
    if let Some(array) = parsed.as_array() {
        let mut responses = Vec::new();
        for item in array {
            if let DispatchOutcome::Response(resp) = dispatch_message(backend, item) {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            DispatchOutcome::Notification
        } else {
            DispatchOutcome::Response(Value::Array(responses))
        }
    } else {
        dispatch_message(backend, &parsed)
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}
