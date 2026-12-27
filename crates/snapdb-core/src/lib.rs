pub mod catalog;
pub mod config;
pub mod error;
pub mod events;
pub mod git;
pub mod guard;
pub mod lock;
pub mod ops;
pub mod orm;
pub mod pointers;
pub mod rewind;

pub use catalog::{BranchRecord, Catalog, OpJournalRecord, SnapshotRecord, WorktreeRecord};
pub use config::{RepoConfig, TeamManifest};
pub use error::{
    CoreError, EXIT_CRASH_RECOVERY, EXIT_DIFF_ASSERT_FAILED, EXIT_LOCK_BLOCKED, EXIT_OK,
    EXIT_REMOTE_GUARD, EXIT_RUNTIME_ERR, EXIT_USAGE_ERR,
};
pub use events::EventSink;
pub use guard::{CredentialGuard, ScopeGuard};
pub use ops::{
    BranchSource, BranchSummary, CiRunOptions, CiRunReport, CiWorkerOutcome, DoctorCheck,
    DoctorReport, InitOptions, InitResult, LogEntry, PromoteResult, PruneReport, RefreshBaseResult,
    RewindPreview, RunOptions, RunResult, SnapDb, StatusReport, TableRowsPage,
};
pub use orm::{DetectedOrm, detect_orms};
pub use pointers::ActivePointer;
