use snapdb_cow::CowError;
use snapdb_diff::GuardrailViolation;
use snapdb_engine::{ConnectionBlocker, EngineError};
use thiserror::Error;

pub const EXIT_OK: i32 = 0;
pub const EXIT_RUNTIME_ERR: i32 = 1;
pub const EXIT_USAGE_ERR: i32 = 2;
pub const EXIT_LOCK_BLOCKED: i32 = 3;
pub const EXIT_REMOTE_GUARD: i32 = 4;
pub const EXIT_CRASH_RECOVERY: i32 = 5;
pub const EXIT_DIFF_ASSERT_FAILED: i32 = 6;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("not a git repository or git command failed: {0}")]
    Git(String),
    #[error("snapdb is not initialized in this repository; run 'snapdb init' first")]
    NotInitialized,
    #[error("invalid usage or configuration: {0}")]
    Usage(String),
    #[error("branch or snapshot not found: {0}")]
    NotFound(String),
    #[error("active connections blocking operation on '{target}'")]
    ActiveConnections {
        target: String,
        blockers: Vec<ConnectionBlocker>,
    },
    #[error("remote database host refused by localhost guardrail: {0}")]
    RemoteHostRefused(String),
    #[error(
        "unresolved crash recovery state detected (op '{op_id}' in status '{status}'); run 'snapdb recover'"
    )]
    CrashRecoveryRequired { op_id: String, status: String },
    #[error("diff guardrail assertion failed")]
    DiffGuardrailFailed(Vec<GuardrailViolation>),
    #[error("catalog error: {0}")]
    Catalog(String),
    #[error("engine error: {0}")]
    Engine(EngineError),
    #[error("copy-on-write error: {0}")]
    Cow(#[from] CowError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<EngineError> for CoreError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::RemoteHostRefused(host) => Self::RemoteHostRefused(host),
            EngineError::ActiveConnections(blockers) => Self::ActiveConnections {
                target: "database".to_string(),
                blockers,
            },
            EngineError::InvalidConfig(msg) => Self::Usage(msg),
            other => Self::Engine(other),
        }
    }
}

impl CoreError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) | Self::NotFound(_) | Self::NotInitialized => EXIT_USAGE_ERR,
            Self::ActiveConnections { .. } => EXIT_LOCK_BLOCKED,
            Self::RemoteHostRefused(_) => EXIT_REMOTE_GUARD,
            Self::CrashRecoveryRequired { .. } => EXIT_CRASH_RECOVERY,
            Self::DiffGuardrailFailed(_) => EXIT_DIFF_ASSERT_FAILED,
            Self::Git(_) | Self::Catalog(_) | Self::Engine(_) | Self::Cow(_) | Self::Io(_) => {
                EXIT_RUNTIME_ERR
            }
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Git(_) => "GIT_ERROR",
            Self::NotInitialized => "NOT_INITIALIZED",
            Self::Usage(_) => "INVALID_USAGE",
            Self::NotFound(_) => "NOT_FOUND",
            Self::ActiveConnections { .. } => "ACTIVE_CONNECTIONS_BLOCKING",
            Self::RemoteHostRefused(_) => "REMOTE_HOST_REFUSED",
            Self::CrashRecoveryRequired { .. } => "CRASH_RECOVERY_REQUIRED",
            Self::DiffGuardrailFailed(_) => "DIFF_GUARDRAIL_FAILED",
            Self::Catalog(_) => "CATALOG_ERROR",
            Self::Engine(_) => "ENGINE_ERROR",
            Self::Cow(_) => "COW_ERROR",
            Self::Io(_) => "IO_ERROR",
        }
    }

    pub fn remediation(&self) -> String {
        match self {
            Self::NotInitialized => "Run 'snapdb init' in this repository.".to_string(),
            Self::ActiveConnections { .. } => {
                "Stop local app connections, use 'snapdb proxy', or re-run with '--quiesce' (init/snapshot/branch) or '--force' (rewind/reset)."
                    .to_string()
            }
            Self::RemoteHostRefused(_) => {
                "Point SnapDB at a local database (localhost, 127.0.0.1, ::1, or Unix socket)."
                    .to_string()
            }
            Self::CrashRecoveryRequired { .. } => {
                "Run 'snapdb recover' to restore the pre-crash state cleanly.".to_string()
            }
            Self::DiffGuardrailFailed(_) => {
                "Review the diff output and fix or override the destructive change.".to_string()
            }
            _ => "Run 'snapdb doctor' to inspect local environment health.".to_string(),
        }
    }

    pub fn blockers(&self) -> Option<&[ConnectionBlocker]> {
        match self {
            Self::ActiveConnections { blockers, .. } => Some(blockers.as_slice()),
            _ => None,
        }
    }

    pub fn violations(&self) -> Option<&[GuardrailViolation]> {
        match self {
            Self::DiffGuardrailFailed(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}
