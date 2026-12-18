use serde::Serialize;
use snapdb_core::CoreError;
use snapdb_diff::GuardrailViolation;
use snapdb_engine::ConnectionBlocker;

#[derive(Serialize)]
struct JsonEnvelope<T: Serialize> {
    schema_version: &'static str,
    command: &'static str,
    status: &'static str,
    data: Option<T>,
    error: Option<JsonErrorBody>,
}

#[derive(Serialize)]
struct JsonErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    blockers: Option<Vec<ConnectionBlocker>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    violations: Option<Vec<GuardrailViolation>>,
    remediation: String,
}

pub fn print_json_ok<T: Serialize>(command: &'static str, data: &T) {
    let envelope = JsonEnvelope {
        schema_version: "1.0",
        command,
        status: "ok",
        data: Some(data),
        error: None,
    };
    if let Ok(text) = serde_json::to_string_pretty(&envelope) {
        println!("{text}");
    }
}

pub fn print_error(command: &'static str, err: &CoreError, as_json: bool) -> i32 {
    if as_json {
        let envelope = JsonEnvelope::<serde_json::Value> {
            schema_version: "1.0",
            command,
            status: "error",
            data: None,
            error: Some(JsonErrorBody {
                code: err.code(),
                message: err.to_string(),
                blockers: err.blockers().map(|b| b.to_vec()),
                violations: err.violations().map(|v| v.to_vec()),
                remediation: err.remediation(),
            }),
        };
        if let Ok(text) = serde_json::to_string_pretty(&envelope) {
            println!("{text}");
        }
    } else {
        eprintln!("error [{}]: {err}", err.code());
        if let Some(blockers) = err.blockers() {
            for blocker in blockers {
                eprintln!(
                    "  blocker: pid={} app={} state={}",
                    blocker.pid,
                    blocker.application_name.as_deref().unwrap_or("unknown"),
                    blocker.state.as_deref().unwrap_or("unknown")
                );
            }
        }
        if let Some(violations) = err.violations() {
            for violation in violations {
                eprintln!("  guardrail [{}]: {}", violation.rule, violation.message);
            }
        }
        eprintln!("hint: {}", err.remediation());
    }
    err.exit_code()
}
