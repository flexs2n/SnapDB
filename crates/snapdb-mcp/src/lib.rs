pub mod protocol;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use snapdb_core::pointers::active_pointer_path;
use snapdb_core::{CoreError, SnapDb};
use snapdb_diff::{DiffOptions, GuardrailPolicy, RowDiffOptions};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::protocol::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_PARSE, JsonRpcRequest,
    JsonRpcResponse, resource_definitions, tool_definitions,
};

pub async fn serve_stdio(repo_path: PathBuf) -> Result<(), CoreError> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => handle_request(&repo_path, req).await,
            Err(err) => Some(JsonRpcResponse::err(
                Value::Null,
                ERR_PARSE,
                format!("invalid json-rpc request: {err}"),
            )),
        };

        if let Some(resp) = response {
            let encoded = serde_json::to_string(&resp)
                .map_err(|e| CoreError::Usage(format!("serialization error: {e}")))?;
            stdout.write_all(encoded.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}

pub async fn handle_request(repo_path: &Path, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
    let id = req.id?;
    let params = req.params.unwrap_or(Value::Null);

    let resp = match req.method.as_str() {
        "initialize" => JsonRpcResponse::ok(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "snapdb",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        ),
        "ping" => JsonRpcResponse::ok(id, json!({})),
        "tools/list" => JsonRpcResponse::ok(id, tool_definitions()),
        "tools/call" => handle_tool_call(repo_path, id, params).await,
        "resources/list" => JsonRpcResponse::ok(id, resource_definitions()),
        "resources/read" => handle_resource_read(repo_path, id, params).await,
        other => JsonRpcResponse::err(
            id,
            ERR_METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        ),
    };

    Some(resp)
}

async fn handle_tool_call(repo_path: &Path, id: Value, params: Value) -> JsonRpcResponse {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, "missing tool name".to_string());
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let snapdb = match SnapDb::open(repo_path) {
        Ok(s) => s,
        Err(err) => return tool_error_response(id, &err),
    };

    let result = match name {
        "snapdb_status" => {
            let verify = args.get("verify").and_then(Value::as_bool).unwrap_or(false);
            snapdb
                .status(verify)
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_branch_list" => {
            let branches = snapdb.list().await;
            let snapshots = snapdb.log(50);
            match (branches, snapshots) {
                (Ok(mut b), Ok(s)) => {
                    b.truncate(50);
                    Ok(json!({ "branches": b, "snapshots": s }))
                }
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        "snapdb_snapshot_create" => {
            let Some(label) = args.get("label").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'label'".to_string(),
                );
            };
            snapdb
                .snapshot(Some(label.to_string()), "auto_agent")
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_diff_summary" => {
            let base = args.get("base").and_then(Value::as_str);
            let target = args.get("target").and_then(Value::as_str);
            snapdb
                .diff(
                    base,
                    target,
                    &DiffOptions {
                        schema_only: false,
                        table_filter: None,
                        row_opts: RowDiffOptions {
                            max_diff_rows: snapdb.config.max_diff_rows,
                            sample_limit: 0,
                        },
                    },
                    &GuardrailPolicy::default(),
                )
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_diff_table_rows" => {
            let Some(table) = args.get("table").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'table'".to_string(),
                );
            };
            let base = args.get("base").and_then(Value::as_str);
            let target = args.get("target").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            snapdb
                .diff_table_rows_page(table, base, target, offset, limit)
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_rewind_preview" => {
            let Some(label) = args.get("snapshot_label").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'snapshot_label'".to_string(),
                );
            };
            snapdb
                .rewind_preview(label)
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_rewind_execute" => {
            let Some(label) = args.get("snapshot_label").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'snapshot_label'".to_string(),
                );
            };
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            snapdb
                .rewind(Some(label), force)
                .await
                .map(|op_id| json!({ "op_id": op_id, "status": "committed" }))
        }
        "snapdb_branch_create" => {
            let Some(name) = args.get("name").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'name'".to_string(),
                );
            };
            let source = match args.get("from").and_then(Value::as_str) {
                Some(ref_name) => snapdb_core::BranchSource::SnapshotOrBranch(ref_name.to_string()),
                None => snapdb_core::BranchSource::DefaultBase,
            };
            let switch_to = args.get("switch").and_then(Value::as_bool).unwrap_or(true);
            snapdb
                .create_branch(name, source, switch_to)
                .await
                .and_then(|r| to_value_result(&r))
        }
        "snapdb_branch_switch" => {
            let Some(name) = args.get("name").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'name'".to_string(),
                );
            };
            snapdb.switch(name).and_then(|r| to_value_result(&r))
        }
        "snapdb_run_ephemeral" => {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "missing required argument 'command'".to_string(),
                );
            };
            let cmd_args: Vec<String> = args
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let fail_on_destructive = args
                .get("fail_on_destructive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            snapdb
                .run_command(snapdb_core::RunOptions {
                    command: command.to_string(),
                    args: cmd_args,
                    auto_rewind: false,
                    ephemeral: true,
                    capture_output: true,
                    guardrail: GuardrailPolicy {
                        fail_on_destructive,
                        max_deletes: None,
                        fail_on_schema_drift: false,
                    },
                })
                .await
                .and_then(|r| to_value_result(&r))
        }
        unknown => {
            return JsonRpcResponse::err(
                id,
                ERR_METHOD_NOT_FOUND,
                format!("unknown tool: {unknown}"),
            );
        }
    };

    match result {
        Ok(payload) => JsonRpcResponse::ok(
            id,
            json!({
                "content": [
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                    }
                ],
                "isError": false
            }),
        ),
        Err(err) => tool_error_response(id, &err),
    }
}

async fn handle_resource_read(repo_path: &Path, id: Value, params: Value) -> JsonRpcResponse {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, "missing resource uri".to_string());
    };

    let snapdb = match SnapDb::open(repo_path) {
        Ok(s) => s,
        Err(err) => return JsonRpcResponse::err(id, ERR_INTERNAL, err.to_string()),
    };

    let payload_res: Result<String, CoreError> = match uri {
        "snapdb://active" => {
            let ptr_path = active_pointer_path(&snapdb.git.snapdb_dir, &snapdb.git.worktree_id);
            std::fs::read_to_string(&ptr_path).map_err(CoreError::from)
        }
        "snapdb://schema/current" => snapdb.introspect_active_schema().await.and_then(|s| {
            serde_json::to_string_pretty(&s).map_err(|e| CoreError::Usage(e.to_string()))
        }),
        "snapdb://snapshots" => snapdb.log(50).and_then(|entries| {
            serde_json::to_string_pretty(&entries).map_err(|e| CoreError::Usage(e.to_string()))
        }),
        _ => {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                format!("unknown resource uri: {uri}"),
            );
        }
    };

    match payload_res {
        Ok(text) => JsonRpcResponse::ok(
            id,
            json!({
                "contents": [
                    {
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text
                    }
                ]
            }),
        ),
        Err(err) => JsonRpcResponse::err(id, ERR_INTERNAL, err.to_string()),
    }
}

fn tool_error_response(id: Value, err: &CoreError) -> JsonRpcResponse {
    let body = json!({
        "code": err.code(),
        "message": err.to_string(),
        "remediation": err.remediation(),
        "blockers": err.blockers(),
    });
    JsonRpcResponse::ok(
        id,
        json!({
            "content": [
                {
                    "type": "text",
                    "text": serde_json::to_string_pretty(&body).unwrap_or_default()
                }
            ],
            "isError": true
        }),
    )
}

fn to_value_result<T: serde::Serialize>(val: &T) -> Result<Value, CoreError> {
    serde_json::to_value(val).map_err(|e| CoreError::Usage(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handles_initialize_tools_resources_and_errors() {
        let repo = Path::new(".");

        let init = handle_request(
            repo,
            JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(json!(1)),
                method: "initialize".to_string(),
                params: None,
            },
        )
        .await
        .expect("init response");
        assert!(init.error.is_none());
        assert_eq!(
            init.result.as_ref().expect("res")["serverInfo"]["name"],
            json!("snapdb")
        );

        let tools = handle_request(
            repo,
            JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(json!(2)),
                method: "tools/list".to_string(),
                params: None,
            },
        )
        .await
        .expect("tools response");
        assert_eq!(
            tools.result.expect("res")["tools"]
                .as_array()
                .expect("arr")
                .len(),
            10
        );

        let resources = handle_request(
            repo,
            JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(json!(3)),
                method: "resources/list".to_string(),
                params: None,
            },
        )
        .await
        .expect("resources response");
        assert_eq!(
            resources.result.expect("res")["resources"]
                .as_array()
                .expect("arr")
                .len(),
            3
        );

        let unknown = handle_request(
            repo,
            JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(json!(4)),
                method: "unknown/method".to_string(),
                params: None,
            },
        )
        .await
        .expect("unknown response");
        assert_eq!(unknown.error.expect("err").code, ERR_METHOD_NOT_FOUND);
    }
}
