use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const ERR_PARSE: i64 = -32700;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: String) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError { code, message }),
        }
    }
}

pub fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "snapdb_status",
                "description": "Return active worktree ID, Git branch, DB branch, engine, CoW mode, base staleness, and health.",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "verify": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "snapdb_branch_list",
                "description": "List managed local database branches and recent snapshots (capped at 50 entries).",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "snapdb_snapshot_create",
                "description": "Create an auto_agent verified checkpoint before a migration or destructive query.",
                "annotations": { "idempotentHint": false },
                "inputSchema": {
                    "type": "object",
                    "required": ["label"],
                    "properties": {
                        "label": { "type": "string" }
                    }
                }
            },
            {
                "name": "snapdb_diff_summary",
                "description": "Return compact DDL changes and per-table row counts without dumping raw rows.",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": { "type": "string" },
                        "target": { "type": "string" }
                    }
                }
            },
            {
                "name": "snapdb_diff_table_rows",
                "description": "Paginated row-level diff drill-down for a single table (limit capped at 50).",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "required": ["table"],
                    "properties": {
                        "table": { "type": "string" },
                        "base": { "type": "string" },
                        "target": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                        "offset": { "type": "integer", "minimum": 0 }
                    }
                }
            },
            {
                "name": "snapdb_rewind_preview",
                "description": "Check active connection blockers and preview what DDL/row changes will be reverted.",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "required": ["snapshot_label"],
                    "properties": {
                        "snapshot_label": { "type": "string" }
                    }
                }
            },
            {
                "name": "snapdb_rewind_execute",
                "description": "Execute crash-safe controlled rewind to a verified snapshot.",
                "annotations": { "destructiveHint": true },
                "inputSchema": {
                    "type": "object",
                    "required": ["snapshot_label"],
                    "properties": {
                        "snapshot_label": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "snapdb_branch_create",
                "description": "Create a new isolated CoW database branch from base or a specified branch/snapshot.",
                "annotations": { "idempotentHint": false },
                "inputSchema": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string" },
                        "from": { "type": "string" },
                        "switch": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "snapdb_branch_switch",
                "description": "Switch the active worktree to an existing database branch.",
                "annotations": { "idempotentHint": true },
                "inputSchema": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            },
            {
                "name": "snapdb_run_ephemeral",
                "description": "Dry-run a command against a throwaway CoW clone, return the diff and output, and discard changes.",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "required": ["command"],
                    "properties": {
                        "command": { "type": "string" },
                        "args": { "type": "array", "items": { "type": "string" } },
                        "fail_on_destructive": { "type": "boolean" }
                    }
                }
            }
        ]
    })
}

pub fn resource_definitions() -> Value {
    json!({
        "resources": [
            {
                "uri": "snapdb://active",
                "name": "Active Worktree Binding",
                "mimeType": "application/json"
            },
            {
                "uri": "snapdb://schema/current",
                "name": "Current Normalized Schema IR",
                "mimeType": "application/json"
            },
            {
                "uri": "snapdb://snapshots",
                "name": "Available Recovery Snapshots",
                "mimeType": "application/json"
            }
        ]
    })
}
