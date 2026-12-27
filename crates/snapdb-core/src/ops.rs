use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use snapdb_cow::{CopyOnWriteBackend, FsCapability, OsCowBackend};
use snapdb_diff::{
    DiffOptions, DiffReport, GuardrailPolicy, GuardrailViolation, RowChange, RowDiffOptions,
    TableRowDiff, compact_one_line_summary, compute_diff, compute_diff_with_schemas,
    evaluate_guardrails,
};
use snapdb_engine::{ConnectionBlocker, DatabaseEngine, SchemaIr, validate_local_dsn};
use snapdb_engine_duckdb::DuckDbEngine;
use snapdb_engine_mysql::{MysqlEngine, extract_mysql_database_name, rewrite_mysql_dsn_database};
use snapdb_engine_postgres::{
    PostgresEngine, detect_docker_compose_postgres, extract_database_name, rewrite_dsn_database,
    rewrite_dsn_host_port,
};
use snapdb_engine_sqlite::SqliteEngine;
use ulid::Ulid;

use crate::CoreError;
use crate::catalog::{BranchRecord, Catalog, SnapshotRecord, now_epoch_ms};
use crate::config::{RepoConfig, TeamManifest};
use crate::git::{
    GitContext, compute_migration_hash, compute_repo_short_id, ensure_gitignore_entry,
    install_post_checkout_hook, is_post_checkout_hook_installed, list_active_worktrees,
    list_local_git_branches, resolve_git_context, uninstall_post_checkout_hook,
};
use crate::guard::{CredentialGuard, ScopeGuard};
use crate::lock::RepoLock;
use crate::orm::{DetectedOrm, detect_orms, discover_orm_database_source};
use crate::pointers::{
    ActivePointer, scaffold_agent_instructions, write_active_pointer, write_worktree_env_files,
};
use crate::rewind::{
    RewindRequest, ensure_no_incomplete_ops, execute_rewind, recover_incomplete_ops,
};

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub engine: Option<String>,
    pub source_ref: Option<String>,
    pub env_file: Option<String>,
    pub scaffold_agent: bool,
    pub install_hook: bool,
    pub proxy_port: Option<u16>,
    pub quiesce: bool,
    pub snapdb_bin: String,
}

#[derive(Debug, Clone)]
pub enum BranchSource {
    DefaultBase,
    SnapshotOrBranch(String),
    Worktree(PathBuf),
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub command: String,
    pub args: Vec<String>,
    pub auto_rewind: bool,
    pub ephemeral: bool,
    pub capture_output: bool,
    pub guardrail: GuardrailPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitResult {
    pub worktree_id: String,
    pub engine: String,
    pub db_branch: String,
    pub cow_method: String,
    pub docker_postgres: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub proxy_port: Option<u16>,
    pub agent_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub worktree_id: String,
    pub worktree_path: String,
    pub git_branch: Option<String>,
    pub db_branch: String,
    pub branch_id: String,
    pub engine: String,
    pub storage_ref: String,
    pub cow_method: String,
    pub base_stale: bool,
    pub healthy: Option<bool>,
    pub detected_orms: Vec<DetectedOrm>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshBaseResult {
    pub snapshot_id: String,
    pub source_ref: String,
    pub migration_hash: Option<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromoteResult {
    pub source_branch: String,
    pub target_branch: String,
    pub promoted_snapshot_id: String,
    pub pre_promote_snapshot_id: String,
    pub op_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindPreview {
    pub target_branch: String,
    pub snapshot_id: String,
    pub snapshot_label: Option<String>,
    pub blockers: Vec<ConnectionBlocker>,
    pub diff: DiffReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableRowsPage {
    pub table: String,
    pub base: String,
    pub target: String,
    pub offset: usize,
    pub limit: usize,
    pub total_changes: usize,
    pub changes: Vec<RowChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchSummary {
    pub branch_id: String,
    pub name: String,
    pub engine: String,
    pub cow_method: String,
    pub storage_ref: String,
    pub size_bytes: u64,
    pub active_worktrees: Vec<String>,
    pub is_protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub snapshot_id: String,
    pub label: Option<String>,
    pub kind: String,
    pub git_commit_sha: Option<String>,
    pub summary: Option<String>,
    pub size_bytes: u64,
    pub verified: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    pub command_exit_code: i32,
    pub ephemeral: bool,
    pub rewound: bool,
    pub diff: Option<DiffReport>,
    pub diff_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stderr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
    pub fixes_applied: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneReport {
    pub removed_worktrees: Vec<String>,
    pub removed_branches: Vec<String>,
    pub removed_snapshots: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CiRunOptions {
    pub workers: usize,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiWorkerOutcome {
    pub worker_id: usize,
    pub storage_ref: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiRunReport {
    pub workers: usize,
    pub all_passed: bool,
    pub outcomes: Vec<CiWorkerOutcome>,
}

pub struct SnapDb {
    pub git: GitContext,
    pub config: RepoConfig,
    pub catalog: Catalog,
    engine: Box<dyn DatabaseEngine>,
    pg_dsn_guard: Option<CredentialGuard>,
}

impl SnapDb {
    pub async fn init(cwd: &Path, opts: InitOptions) -> Result<InitResult, CoreError> {
        let git = resolve_git_context(cwd)?;
        if git.snapdb_dir.join("config.toml").exists() || git.snapdb_dir.join("meta.db").exists() {
            return Err(CoreError::Usage(
                "snapdb is already initialized in this repository; run 'snapdb status' or 'snapdb refresh-base'".to_string(),
            ));
        }
        let dir_existed = git.snapdb_dir.exists();
        fs::create_dir_all(&git.snapdb_dir)?;
        let cleanup_dir = git.snapdb_dir.clone();
        let init_guard = ScopeGuard::new(move || {
            if !dir_existed {
                make_tree_writable(&cleanup_dir);
                let _ = fs::remove_dir_all(&cleanup_dir);
            } else {
                let _ = fs::remove_file(cleanup_dir.join("config.toml"));
                let _ = fs::remove_file(cleanup_dir.join("meta.db"));
                let _ = fs::remove_file(cleanup_dir.join("meta.db-wal"));
                let _ = fs::remove_file(cleanup_dir.join("meta.db-shm"));
            }
        });

        let manifest = TeamManifest::load_optional(&git.worktree_root)?;
        let requested_engine = opts
            .engine
            .or_else(|| manifest.as_ref().and_then(|m| m.engine.clone()));
        let requested_env_file = opts
            .env_file
            .or_else(|| manifest.as_ref().and_then(|m| m.env_file.clone()));
        let requested_proxy_port = opts
            .proxy_port
            .or_else(|| manifest.as_ref().and_then(|m| m.proxy_port));

        let (engine_name, source_ref, env_var_name, env_url_scheme) =
            resolve_init_source(&git.worktree_root, requested_engine, opts.source_ref)?;
        validate_local_dsn(&source_ref)?;

        if requested_proxy_port.is_some() && engine_name != "postgres" {
            return Err(CoreError::Usage(format!(
                "--proxy is only supported for postgres repositories (detected engine '{engine_name}')"
            )));
        }

        let docker_postgres =
            engine_name == "postgres" && detect_docker_compose_postgres(&git.worktree_root);
        let migration_paths = manifest
            .as_ref()
            .and_then(|m| m.migration_paths.clone())
            .unwrap_or_else(|| detect_migration_paths(&git.worktree_root));
        let config = RepoConfig {
            engine: engine_name.clone(),
            source_ref: sanitize_source_for_config(&engine_name, &source_ref, &git.worktree_root)?,
            env_var_name,
            env_url_scheme,
            managed_env_file: requested_env_file,
            max_diff_rows: manifest
                .as_ref()
                .and_then(|m| m.max_diff_rows)
                .unwrap_or(100_000),
            retention_auto_snapshots: manifest
                .as_ref()
                .and_then(|m| m.retention_auto_snapshots)
                .unwrap_or(10),
            pg_file_copy_method: None,
            proxy_port: requested_proxy_port,
            docker_postgres,
            migration_paths,
            seed_cmd: manifest.and_then(|m| m.seed_cmd),
        };
        config.save(&git.snapdb_dir.join("config.toml"))?;

        let catalog = Catalog::open(&git.snapdb_dir.join("meta.db"))?;
        let cow = OsCowBackend;
        let fs_cap = cow.probe(&git.snapdb_dir)?;
        catalog.save_fs_capability(&fs_cap)?;

        let engine = build_engine(&config, &git, Some(source_ref.as_str()))?;
        engine.validate_local_only()?;

        let snap_id = format!("snap_{}", Ulid::new().to_string().to_lowercase());
        let snap_storage = build_snapshot_storage_ref(&git, &config.engine, &snap_id);
        let source_engine_ref = resolve_engine_source_ref(&config.engine, &source_ref)?;
        let receipt = engine
            .create_snapshot_quiesced(&source_engine_ref, &snap_storage, opts.quiesce)
            .await?;

        let migration_hash = compute_migration_hash(&git.worktree_root, &config.migration_paths);
        let snap_rec = SnapshotRecord {
            snapshot_id: snap_id.clone(),
            label: Some("base".to_string()),
            kind: "base".to_string(),
            branch_id: None,
            engine: config.engine.clone(),
            storage_ref: receipt.storage_ref.clone(),
            git_commit_sha: git.head_sha.clone(),
            migration_hash,
            summary_json: Some("initial base snapshot".to_string()),
            blake3_digest: receipt.blake3_digest,
            size_bytes: receipt.size_bytes,
            verified: receipt.verified,
            created_at: now_epoch_ms(),
        };
        catalog.insert_snapshot(&snap_rec)?;

        let main_branch_name = git.git_branch.clone().unwrap_or_else(|| "main".to_string());
        let branch_id = format!("br_{}", Ulid::new().to_string().to_lowercase());
        let branch_storage = build_branch_storage_ref(&git, &config.engine, &branch_id);
        let branch_receipt = engine
            .create_branch(&receipt.storage_ref, &branch_storage, &fs_cap)
            .await?;

        let branch_rec = BranchRecord {
            branch_id: branch_id.clone(),
            name: main_branch_name.clone(),
            engine: config.engine.clone(),
            parent_snapshot: Some(snap_id),
            storage_ref: branch_receipt.storage_ref.clone(),
            cow_method: branch_receipt.cow_method.clone(),
            is_protected: true,
            origin: "git_auto".to_string(),
            created_at: now_epoch_ms(),
        };
        catalog.insert_branch(&branch_rec)?;

        catalog.upsert_worktree(
            &git.worktree_id,
            &git.worktree_root.to_string_lossy(),
            git.git_branch.as_deref(),
            Some(&branch_id),
        )?;

        let env_value = format_env_value(&config, &branch_rec.storage_ref, Some(&source_ref))?;
        write_active_pointer(
            &git.snapdb_dir,
            &ActivePointer {
                worktree_id: git.worktree_id.clone(),
                db_branch: main_branch_name.clone(),
                branch_id,
                engine: config.engine.clone(),
                storage_ref: branch_rec.storage_ref.clone(),
                updated_at: now_epoch_ms(),
            },
        )?;
        write_worktree_env_files(
            &git.worktree_root,
            &config.env_var_name,
            &env_value,
            config.managed_env_file.as_deref(),
        )?;
        ensure_gitignore_entry(&git.worktree_root, ".env.snapdb")?;

        if opts.install_hook {
            install_post_checkout_hook(&git.common_dir, &git.worktree_root, &opts.snapdb_bin)?;
        }

        let agent_file = if opts.scaffold_agent {
            let p = scaffold_agent_instructions(&git.worktree_root)?;
            Some(p.to_string_lossy().into_owned())
        } else {
            None
        };

        init_guard.dismiss();

        Ok(InitResult {
            worktree_id: git.worktree_id,
            engine: config.engine,
            db_branch: main_branch_name,
            cow_method: branch_receipt.cow_method,
            docker_postgres,
            proxy_port: config.proxy_port,
            agent_file,
        })
    }

    pub fn open(cwd: &Path) -> Result<Self, CoreError> {
        let git = resolve_git_context(cwd)?;
        let config = RepoConfig::load(&git.snapdb_dir.join("config.toml"))?;
        let catalog = Catalog::open(&git.snapdb_dir.join("meta.db"))?;
        let pg_dsn_guard = resolve_runtime_pg_dsn(&config, &git);
        let engine = build_engine(
            &config,
            &git,
            pg_dsn_guard.as_ref().map(CredentialGuard::expose),
        )?;
        engine.validate_local_only()?;

        Ok(Self {
            git,
            config,
            catalog,
            engine,
            pg_dsn_guard,
        })
    }

    pub async fn status(&self, verify: bool) -> Result<StatusReport, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        let base_stale = self.is_base_stale()?;
        let healthy = if verify {
            Some(self.engine.health_check(&branch.storage_ref).await.is_ok())
        } else {
            None
        };

        Ok(StatusReport {
            worktree_id: self.git.worktree_id.clone(),
            worktree_path: self.git.worktree_root.to_string_lossy().into_owned(),
            git_branch: self.git.git_branch.clone(),
            db_branch: branch.name,
            branch_id: branch.branch_id,
            engine: branch.engine,
            storage_ref: branch.storage_ref,
            cow_method: branch.cow_method,
            base_stale,
            healthy,
            detected_orms: detect_orms(&self.git.worktree_root),
        })
    }

    pub async fn list(&self) -> Result<Vec<BranchSummary>, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branches = self.catalog.list_branches()?;
        let worktrees = self.catalog.list_worktrees()?;
        let mut summaries = Vec::with_capacity(branches.len());
        for b in branches {
            let active_worktrees = worktrees
                .iter()
                .filter(|w| w.active_branch_id.as_deref() == Some(b.branch_id.as_str()))
                .map(|w| w.worktree_id.clone())
                .collect();
            let size_bytes = self.engine.storage_size_bytes(&b.storage_ref).await;
            summaries.push(BranchSummary {
                branch_id: b.branch_id,
                name: b.name,
                engine: b.engine,
                cow_method: b.cow_method,
                size_bytes,
                storage_ref: b.storage_ref,
                active_worktrees,
                is_protected: b.is_protected,
            });
        }
        Ok(summaries)
    }

    pub fn log(&self, limit: usize) -> Result<Vec<LogEntry>, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let active_id = self.active_branch().ok().map(|b| b.branch_id);
        let snaps = self.catalog.list_snapshots(active_id.as_deref(), limit)?;
        Ok(snaps
            .into_iter()
            .map(|s| LogEntry {
                snapshot_id: s.snapshot_id,
                label: s.label,
                kind: s.kind,
                git_commit_sha: s.git_commit_sha,
                summary: s.summary_json,
                size_bytes: s.size_bytes,
                verified: s.verified,
                created_at: s.created_at,
            })
            .collect())
    }

    pub fn env_pair(&self) -> Result<(String, String), CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        let value = format_env_value(
            &self.config,
            &branch.storage_ref,
            self.pg_dsn_guard.as_ref().map(CredentialGuard::expose),
        )?;
        Ok((self.config.env_var_name.clone(), value))
    }

    pub async fn create_branch(
        &self,
        name: &str,
        source: BranchSource,
        switch_to: bool,
    ) -> Result<BranchRecord, CoreError> {
        self.create_branch_with_origin(name, source, switch_to, "manual", false)
            .await
    }

    pub async fn create_branch_quiesced(
        &self,
        name: &str,
        source: BranchSource,
        switch_to: bool,
        quiesce: bool,
    ) -> Result<BranchRecord, CoreError> {
        self.create_branch_with_origin(name, source, switch_to, "manual", quiesce)
            .await
    }

    async fn create_branch_with_origin(
        &self,
        name: &str,
        source: BranchSource,
        switch_to: bool,
        origin: &str,
        quiesce: bool,
    ) -> Result<BranchRecord, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let normalized = validate_branch_name(name)?;
        if self.catalog.get_branch_by_name(&normalized)?.is_some() {
            return Err(CoreError::Usage(format!(
                "branch '{normalized}' already exists; use 'snapdb switch {normalized}' or 'snapdb branch delete {normalized}'"
            )));
        }

        let (parent_snap_id, source_storage_ref) = match source {
            BranchSource::DefaultBase => {
                let base = self
                    .catalog
                    .latest_base_snapshot()?
                    .ok_or_else(|| CoreError::NotFound("base snapshot".to_string()))?;
                (Some(base.snapshot_id), base.storage_ref)
            }
            BranchSource::SnapshotOrBranch(ref_name) => {
                let active_branch_id = self.active_branch().ok().map(|b| b.branch_id);
                let found_snap = match active_branch_id.as_deref() {
                    Some(bid) => self.catalog.find_snapshot_for_branch(bid, &ref_name)?,
                    None => self.catalog.find_snapshot(&ref_name)?,
                };
                if let Some(snap) = found_snap {
                    (Some(snap.snapshot_id), snap.storage_ref)
                } else if let Some(br) = self.catalog.get_branch_by_name(&ref_name)? {
                    let temp_snap = self
                        .capture_snapshot_from_quiesced(
                            &br.storage_ref,
                            Some(&br.branch_id),
                            None,
                            "manual",
                            quiesce,
                        )
                        .await?;
                    (Some(temp_snap.snapshot_id), temp_snap.storage_ref)
                } else {
                    return Err(CoreError::NotFound(ref_name));
                }
            }
            BranchSource::Worktree(wt_path) => {
                let other_git = resolve_git_context(&wt_path)?;
                let other_wt = self
                    .catalog
                    .get_worktree(&other_git.worktree_id)?
                    .ok_or_else(|| CoreError::NotFound(wt_path.display().to_string()))?;
                let other_br_id = other_wt
                    .active_branch_id
                    .ok_or(CoreError::NotFound(other_git.worktree_id))?;
                let other_br = self
                    .catalog
                    .get_branch_by_id(&other_br_id)?
                    .ok_or(CoreError::NotFound(other_br_id))?;
                let snap = self
                    .capture_snapshot_from_quiesced(
                        &other_br.storage_ref,
                        Some(&other_br.branch_id),
                        Some(format!("fork-from-{}", other_br.name)),
                        "manual",
                        quiesce,
                    )
                    .await?;
                (Some(snap.snapshot_id), snap.storage_ref)
            }
        };

        let fs_cap = self.fs_capability()?;
        let branch_id = format!("br_{}", Ulid::new().to_string().to_lowercase());
        let branch_storage = build_branch_storage_ref(&self.git, &self.config.engine, &branch_id);
        let receipt = self
            .engine
            .create_branch_quiesced(&source_storage_ref, &branch_storage, &fs_cap, quiesce)
            .await?;

        let record = BranchRecord {
            branch_id,
            name: normalized,
            engine: self.config.engine.clone(),
            parent_snapshot: parent_snap_id,
            storage_ref: receipt.storage_ref,
            cow_method: receipt.cow_method,
            is_protected: false,
            origin: origin.to_string(),
            created_at: now_epoch_ms(),
        };
        self.catalog.insert_branch(&record)?;
        if switch_to {
            self.bind_worktree_to_branch(&record)?;
        }
        Ok(record)
    }

    pub fn switch(&self, name: &str) -> Result<BranchRecord, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let normalized = validate_branch_name(name)?;
        let branch = self
            .catalog
            .get_branch_by_name(&normalized)?
            .ok_or(CoreError::NotFound(normalized))?;
        self.bind_worktree_to_branch(&branch)?;
        Ok(branch)
    }

    pub async fn snapshot(
        &self,
        label: Option<String>,
        kind: &str,
    ) -> Result<SnapshotRecord, CoreError> {
        self.snapshot_quiesced(label, kind, false).await
    }

    pub async fn snapshot_quiesced(
        &self,
        label: Option<String>,
        kind: &str,
        quiesce: bool,
    ) -> Result<SnapshotRecord, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        self.capture_snapshot_from_quiesced(
            &branch.storage_ref,
            Some(&branch.branch_id),
            label,
            kind,
            quiesce,
        )
        .await
    }

    pub async fn diff(
        &self,
        base: Option<&str>,
        target: Option<&str>,
        opts: &DiffOptions,
        guardrail: &GuardrailPolicy,
    ) -> Result<DiffReport, CoreError> {
        let (report, violations) = self
            .diff_with_guardrail(base, target, opts, guardrail)
            .await?;
        if !violations.is_empty() {
            return Err(CoreError::DiffGuardrailFailed(violations));
        }
        Ok(report)
    }

    pub async fn diff_with_guardrail(
        &self,
        base: Option<&str>,
        target: Option<&str>,
        opts: &DiffOptions,
        guardrail: &GuardrailPolicy,
    ) -> Result<(DiffReport, Vec<GuardrailViolation>), CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let active = self.active_branch()?;

        let (base_label, base_ref, base_snap_id) = match base {
            Some(name) => self.resolve_ref_with_snap_id(name)?,
            None => {
                if let Some(parent_id) = &active.parent_snapshot {
                    let snap = self
                        .catalog
                        .find_snapshot(parent_id)?
                        .ok_or_else(|| CoreError::NotFound(parent_id.clone()))?;
                    (
                        snap.label.unwrap_or_else(|| snap.snapshot_id.clone()),
                        snap.storage_ref,
                        Some(snap.snapshot_id),
                    )
                } else {
                    let base_snap = self
                        .catalog
                        .latest_base_snapshot()?
                        .ok_or_else(|| CoreError::NotFound("base".to_string()))?;
                    (
                        "base".to_string(),
                        base_snap.storage_ref,
                        Some(base_snap.snapshot_id),
                    )
                }
            }
        };

        let (target_label, target_ref, target_snap_id) = match target {
            Some(name) => self.resolve_ref_with_snap_id(name)?,
            None => (active.name.clone(), active.storage_ref.clone(), None),
        };

        let base_schema = self
            .load_schema_cached(base_snap_id.as_deref(), &base_ref)
            .await?;
        let target_schema = self
            .load_schema_cached(target_snap_id.as_deref(), &target_ref)
            .await?;

        let report = compute_diff_with_schemas(
            self.engine.as_ref(),
            &base_label,
            &target_label,
            &base_ref,
            &target_ref,
            &base_schema,
            &target_schema,
            opts,
        )
        .await?;

        let violations = evaluate_guardrails(&report, guardrail);
        Ok((report, violations))
    }

    pub async fn rewind(
        &self,
        target_label: Option<&str>,
        force: bool,
    ) -> Result<String, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        let branch = self.active_branch()?;
        let snap = match target_label {
            Some(lbl) => self
                .catalog
                .find_snapshot_for_branch(&branch.branch_id, lbl)?
                .ok_or_else(|| CoreError::NotFound(lbl.to_string()))?,
            None => self
                .catalog
                .latest_snapshot_for_branch(&branch.branch_id)?
                .or(self.catalog.latest_base_snapshot()?)
                .ok_or_else(|| CoreError::NotFound("latest snapshot".to_string()))?,
        };

        let fs_cap = self.fs_capability()?;
        execute_rewind(
            &self.catalog,
            self.engine.as_ref(),
            RewindRequest {
                snapdb_dir: &self.git.snapdb_dir,
                target_branch_id: &branch.branch_id,
                target_storage_ref: &branch.storage_ref,
                snapshot_storage_ref: &snap.storage_ref,
                fs_cap: &fs_cap,
                force,
            },
        )
        .await
    }

    pub async fn reset(&self, force: bool) -> Result<String, CoreError> {
        let branch = self.active_branch()?;
        let parent_id = branch
            .parent_snapshot
            .as_deref()
            .ok_or_else(|| CoreError::NotFound("parent snapshot".to_string()))?;
        self.rewind(Some(parent_id), force).await
    }

    pub async fn refresh_base(&self, from_active: bool) -> Result<RefreshBaseResult, CoreError> {
        self.refresh_base_with_options(from_active, false, false)
            .await
    }

    pub async fn refresh_base_quiesced(
        &self,
        from_active: bool,
        quiesce: bool,
    ) -> Result<RefreshBaseResult, CoreError> {
        self.refresh_base_with_options(from_active, quiesce, false)
            .await
    }

    pub async fn refresh_base_with_options(
        &self,
        from_active: bool,
        quiesce: bool,
        reseed: bool,
    ) -> Result<RefreshBaseResult, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;

        if reseed {
            let live_manifest = TeamManifest::load_optional(&self.git.worktree_root)?;
            let seed_cmd = live_manifest
                .and_then(|m| m.seed_cmd)
                .or_else(|| self.config.seed_cmd.clone())
                .ok_or_else(|| {
                    CoreError::Usage(
                        "refresh-base --reseed requires 'seed_cmd' in .snapdb.toml".to_string(),
                    )
                })?;
            let (program, args) = seed_cmd.split_first().ok_or_else(|| {
                CoreError::Usage("'seed_cmd' in .snapdb.toml must not be empty".to_string())
            })?;

            let origin_ref = if from_active {
                self.active_branch()?.storage_ref
            } else {
                self.resolve_configured_source_ref()?
            };
            let temp_snap_id = format!("eph_seed_s_{}", Ulid::new().to_string().to_lowercase());
            let temp_snap_ref =
                build_snapshot_storage_ref(&self.git, &self.config.engine, &temp_snap_id);
            let temp_branch_id = format!("eph_seed_b_{}", Ulid::new().to_string().to_lowercase());
            let temp_branch_ref =
                build_branch_storage_ref(&self.git, &self.config.engine, &temp_branch_id);

            let fs_cap = self.fs_capability()?;
            let seed_snap = self
                .engine
                .create_snapshot_quiesced(&origin_ref, &temp_snap_ref, quiesce)
                .await?;
            let seed_branch = self
                .engine
                .create_branch(&seed_snap.storage_ref, &temp_branch_ref, &fs_cap)
                .await?;

            let env_val = format_env_value_direct(
                &self.config,
                &seed_branch.storage_ref,
                self.pg_dsn_guard.as_ref().map(CredentialGuard::expose),
            )?;

            let run_res = execute_child_command(
                program,
                args,
                &self.git.worktree_root,
                &self.config.env_var_name,
                &env_val,
                false,
            );
            let snap_id = format!("snap_{}", Ulid::new().to_string().to_lowercase());
            let dest_ref = build_snapshot_storage_ref(&self.git, &self.config.engine, &snap_id);
            let final_res = match run_res {
                Ok((0, _, _)) => self
                    .engine
                    .create_snapshot(&seed_branch.storage_ref, &dest_ref)
                    .await
                    .map_err(CoreError::from),
                Ok((code, _, _)) => Err(CoreError::Usage(format!(
                    "seed_cmd exited with non-zero status {code}"
                ))),
                Err(e) => Err(e),
            };

            let _ = self.engine.drop_storage(&seed_branch.storage_ref).await;
            let _ = self.engine.drop_storage(&seed_snap.storage_ref).await;
            let receipt = final_res?;

            let migration_hash =
                compute_migration_hash(&self.git.worktree_root, &self.config.migration_paths);
            let record = SnapshotRecord {
                snapshot_id: snap_id.clone(),
                label: Some("base".to_string()),
                kind: "base".to_string(),
                branch_id: None,
                engine: self.config.engine.clone(),
                storage_ref: receipt.storage_ref,
                git_commit_sha: self.git.head_sha.clone(),
                migration_hash: migration_hash.clone(),
                summary_json: Some("reseeded base snapshot".to_string()),
                blake3_digest: receipt.blake3_digest,
                size_bytes: receipt.size_bytes,
                verified: receipt.verified,
                created_at: now_epoch_ms(),
            };
            self.catalog.insert_snapshot(&record)?;

            return Ok(RefreshBaseResult {
                snapshot_id: snap_id,
                source_ref: origin_ref,
                migration_hash,
                size_bytes: receipt.size_bytes,
            });
        }

        let source_ref = if from_active {
            self.active_branch()?.storage_ref
        } else {
            self.resolve_configured_source_ref()?
        };

        let snap_id = format!("snap_{}", Ulid::new().to_string().to_lowercase());
        let dest_ref = build_snapshot_storage_ref(&self.git, &self.config.engine, &snap_id);
        let receipt = self
            .engine
            .create_snapshot_quiesced(&source_ref, &dest_ref, quiesce)
            .await?;
        let migration_hash =
            compute_migration_hash(&self.git.worktree_root, &self.config.migration_paths);

        let record = SnapshotRecord {
            snapshot_id: snap_id.clone(),
            label: Some("base".to_string()),
            kind: "base".to_string(),
            branch_id: None,
            engine: self.config.engine.clone(),
            storage_ref: receipt.storage_ref,
            git_commit_sha: self.git.head_sha.clone(),
            migration_hash: migration_hash.clone(),
            summary_json: Some("refreshed base snapshot".to_string()),
            blake3_digest: receipt.blake3_digest,
            size_bytes: receipt.size_bytes,
            verified: receipt.verified,
            created_at: now_epoch_ms(),
        };
        self.catalog.insert_snapshot(&record)?;

        Ok(RefreshBaseResult {
            snapshot_id: snap_id,
            source_ref,
            migration_hash,
            size_bytes: receipt.size_bytes,
        })
    }

    pub async fn promote(
        &self,
        source_branch_name: Option<&str>,
        force: bool,
    ) -> Result<PromoteResult, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let source_branch = match source_branch_name {
            Some(name) => {
                let normalized = validate_branch_name(name)?;
                self.catalog
                    .get_branch_by_name(&normalized)?
                    .ok_or_else(|| CoreError::NotFound(name.to_string()))?
            }
            None => self.active_branch()?,
        };

        let target_branch = self
            .catalog
            .get_branch_by_name("main")?
            .or_else(|| {
                self.catalog
                    .list_branches()
                    .ok()
                    .and_then(|all| all.into_iter().find(|b| b.is_protected))
            })
            .ok_or_else(|| CoreError::NotFound("main branch".to_string()))?;

        if source_branch.branch_id == target_branch.branch_id {
            return Err(CoreError::Usage(
                "source branch is already the protected target branch".to_string(),
            ));
        }

        let pre_promote = self
            .capture_snapshot_from(
                &target_branch.storage_ref,
                Some(&target_branch.branch_id),
                Some(format!("pre-promote-{}", now_epoch_ms())),
                "manual",
            )
            .await?;

        let promoted = self
            .capture_snapshot_from(
                &source_branch.storage_ref,
                Some(&source_branch.branch_id),
                Some(format!("promote-{}", source_branch.name)),
                "manual",
            )
            .await?;

        let fs_cap = self.fs_capability()?;
        let op_id = execute_rewind(
            &self.catalog,
            self.engine.as_ref(),
            RewindRequest {
                snapdb_dir: &self.git.snapdb_dir,
                target_branch_id: &target_branch.branch_id,
                target_storage_ref: &target_branch.storage_ref,
                snapshot_storage_ref: &promoted.storage_ref,
                fs_cap: &fs_cap,
                force,
            },
        )
        .await?;

        Ok(PromoteResult {
            source_branch: source_branch.name,
            target_branch: target_branch.name,
            promoted_snapshot_id: promoted.snapshot_id,
            pre_promote_snapshot_id: pre_promote.snapshot_id,
            op_id,
        })
    }

    pub async fn rewind_preview(&self, target_label: &str) -> Result<RewindPreview, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        let snap = self
            .catalog
            .find_snapshot_for_branch(&branch.branch_id, target_label)?
            .ok_or_else(|| CoreError::NotFound(target_label.to_string()))?;

        let blockers = self.engine.active_connections(&branch.storage_ref).await?;
        let diff = compute_diff(
            self.engine.as_ref(),
            &branch.name,
            snap.label.as_deref().unwrap_or(&snap.snapshot_id),
            &branch.storage_ref,
            &snap.storage_ref,
            &DiffOptions {
                schema_only: false,
                table_filter: None,
                row_opts: RowDiffOptions {
                    max_diff_rows: self.config.max_diff_rows,
                    sample_limit: 0,
                },
            },
        )
        .await?;

        Ok(RewindPreview {
            target_branch: branch.name,
            snapshot_id: snap.snapshot_id,
            snapshot_label: snap.label,
            blockers,
            diff,
        })
    }

    pub async fn introspect_active_schema(&self) -> Result<SchemaIr, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        let schema = self.engine.introspect_schema(&branch.storage_ref).await?;
        if let Ok(json_str) = serde_json::to_string(&schema) {
            let _ =
                self.catalog
                    .save_schema_cache(&branch.branch_id, &schema.blake3_hex(), &json_str);
        }
        Ok(schema)
    }

    pub fn active_storage_ref(&self) -> Result<(String, String), CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let branch = self.active_branch()?;
        Ok((branch.name, branch.storage_ref))
    }

    pub fn postgres_base_dsn(&self) -> Option<&str> {
        self.pg_dsn_guard.as_ref().map(CredentialGuard::expose)
    }

    pub async fn import_snapshot_into_branch(
        &self,
        imported_file: &Path,
        branch_name: &str,
        label: Option<String>,
    ) -> Result<BranchRecord, CoreError> {
        self.import_storage_into_branch(&imported_file.to_string_lossy(), branch_name, label)
            .await
    }

    pub async fn import_storage_into_branch(
        &self,
        source_storage_ref: &str,
        branch_name: &str,
        label: Option<String>,
    ) -> Result<BranchRecord, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let snap = self
            .capture_snapshot_from(
                source_storage_ref,
                None,
                label.or_else(|| Some(format!("import-{branch_name}"))),
                "manual",
            )
            .await?;
        self.create_branch_with_origin(
            branch_name,
            BranchSource::SnapshotOrBranch(snap.snapshot_id),
            true,
            "imported",
            false,
        )
        .await
    }

    pub async fn ci_run(&self, opts: CiRunOptions) -> Result<CiRunReport, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        let worker_count = opts.workers.clamp(1, 64);
        let base = self
            .catalog
            .latest_base_snapshot()?
            .ok_or_else(|| CoreError::NotFound("base snapshot".to_string()))?;
        let fs_cap = self.fs_capability()?;

        let mut worker_refs = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let worker_id = format!("ci_w{idx}_{}", Ulid::new().to_string().to_lowercase());
            let branch_ref = build_branch_storage_ref(&self.git, &self.config.engine, &worker_id);
            let receipt = self
                .engine
                .create_branch(&base.storage_ref, &branch_ref, &fs_cap)
                .await?;
            let env_val = format_env_value_direct(
                &self.config,
                &receipt.storage_ref,
                self.pg_dsn_guard.as_ref().map(CredentialGuard::expose),
            )?;
            worker_refs.push((idx, receipt.storage_ref, env_val));
        }

        let mut handles = Vec::with_capacity(worker_count);
        for (idx, storage_ref, env_val) in &worker_refs {
            let worker_id = *idx;
            let storage = storage_ref.clone();
            let env_key = self.config.env_var_name.clone();
            let env_val = env_val.clone();
            let cmd = opts.command.clone();
            let args = opts.args.clone();
            let cwd = self.git.worktree_root.clone();
            let total = worker_count.to_string();

            handles.push(tokio::spawn(async move {
                let start = std::time::Instant::now();
                let status = tokio::process::Command::new(&cmd)
                    .args(&args)
                    .current_dir(&cwd)
                    .env(&env_key, &env_val)
                    .env("SNAPDB_CI_WORKER_ID", worker_id.to_string())
                    .env("SNAPDB_CI_WORKERS", &total)
                    .status()
                    .await;
                let exit_code = status.ok().and_then(|s| s.code()).unwrap_or(1);
                CiWorkerOutcome {
                    worker_id,
                    storage_ref: storage,
                    exit_code,
                    duration_ms: start.elapsed().as_millis() as u64,
                }
            }));
        }

        let mut outcomes = Vec::with_capacity(worker_count);
        for handle in handles {
            if let Ok(outcome) = handle.await {
                outcomes.push(outcome);
            }
        }
        outcomes.sort_by_key(|o| o.worker_id);

        for (_, storage_ref, _) in &worker_refs {
            let _ = self.engine.drop_storage(storage_ref).await;
        }

        let all_passed = outcomes.iter().all(|o| o.exit_code == 0);
        Ok(CiRunReport {
            workers: worker_count,
            all_passed,
            outcomes,
        })
    }

    pub async fn diff_table_rows_page(
        &self,
        table: &str,
        base: Option<&str>,
        target: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<TableRowsPage, CoreError> {
        let capped_limit = limit.clamp(1, 50);
        let sample_limit = offset.saturating_add(capped_limit);
        let report = self
            .diff(
                base,
                target,
                &DiffOptions {
                    schema_only: false,
                    table_filter: Some(table.to_string()),
                    row_opts: RowDiffOptions {
                        max_diff_rows: self.config.max_diff_rows,
                        sample_limit,
                    },
                },
                &GuardrailPolicy::default(),
            )
            .await?;

        let (total_changes, changes) = match report.row_summary.into_iter().next() {
            Some(TableRowDiff::Diffed {
                inserted,
                modified,
                deleted,
                sample_changes,
                ..
            }) => {
                let page = sample_changes
                    .into_iter()
                    .skip(offset)
                    .take(capped_limit)
                    .collect();
                (inserted + modified + deleted, page)
            }
            _ => (0, Vec::new()),
        };

        Ok(TableRowsPage {
            table: table.to_string(),
            base: report.base,
            target: report.target,
            offset,
            limit: capped_limit,
            total_changes,
            changes,
        })
    }

    fn resolve_configured_source_ref(&self) -> Result<String, CoreError> {
        if self.config.engine == "postgres" {
            Ok(self.config.source_ref.clone())
        } else {
            let p = Path::new(&self.config.source_ref);
            if p.is_absolute() {
                Ok(p.to_string_lossy().into_owned())
            } else {
                Ok(self
                    .git
                    .worktree_root
                    .join(p)
                    .to_string_lossy()
                    .into_owned())
            }
        }
    }

    pub async fn recover(&self) -> Result<Vec<String>, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        recover_incomplete_ops(&self.catalog, self.engine.as_ref()).await
    }

    pub async fn run_command(&self, opts: RunOptions) -> Result<RunResult, CoreError> {
        ensure_no_incomplete_ops(&self.catalog)?;
        if opts.ephemeral {
            return self.run_ephemeral(opts).await;
        }

        let guardrail_active = opts.guardrail.is_active();
        let pre_snap = if opts.auto_rewind {
            Some(
                self.snapshot(Some(format!("auto-run-{}", now_epoch_ms())), "auto_run")
                    .await?,
            )
        } else {
            None
        };

        let temp_guardrail_snap = if pre_snap.is_none() && guardrail_active {
            let active = self.active_branch()?;
            let temp_id = format!("guard_snap_{}", Ulid::new().to_string().to_lowercase());
            let temp_ref = build_snapshot_storage_ref(&self.git, &self.config.engine, &temp_id);
            let receipt = self
                .engine
                .create_snapshot(&active.storage_ref, &temp_ref)
                .await?;
            Some(receipt.storage_ref)
        } else {
            None
        };

        let (env_key, env_val) = self.env_pair()?;
        let child_res = execute_child_command(
            &opts.command,
            &opts.args,
            &self.git.worktree_root,
            &env_key,
            &env_val,
            opts.capture_output,
        );

        let (exit_code, stdout, stderr) = match child_res {
            Ok(outcome) => outcome,
            Err(err) => {
                if let Some(ref temp_ref) = temp_guardrail_snap {
                    let _ = self.engine.drop_storage(temp_ref).await;
                }
                return Err(err);
            }
        };

        let mut rewound = false;
        let mut diff_report = None;
        let mut diff_summary = None;

        if let Some(snap) = &pre_snap {
            let active = self.active_branch()?;
            let report = compute_diff(
                self.engine.as_ref(),
                snap.label.as_deref().unwrap_or(&snap.snapshot_id),
                &active.name,
                &snap.storage_ref,
                &active.storage_ref,
                &DiffOptions::default(),
            )
            .await?;
            let violations = evaluate_guardrails(&report, &opts.guardrail);
            diff_summary = Some(compact_one_line_summary(&report));
            diff_report = Some(report);

            if exit_code != 0 || !violations.is_empty() {
                let _ = self.rewind(Some(&snap.snapshot_id), false).await?;
                rewound = true;
                if !violations.is_empty() {
                    return Err(CoreError::DiffGuardrailFailed(violations));
                }
            }
        } else if let Some(temp_ref) = temp_guardrail_snap {
            let active = self.active_branch()?;
            let report_res = compute_diff(
                self.engine.as_ref(),
                "pre-run",
                &active.name,
                &temp_ref,
                &active.storage_ref,
                &DiffOptions::default(),
            )
            .await;
            let _ = self.engine.drop_storage(&temp_ref).await;
            let report = report_res?;
            let violations = evaluate_guardrails(&report, &opts.guardrail);
            diff_summary = Some(compact_one_line_summary(&report));
            diff_report = Some(report);
            if !violations.is_empty() {
                return Err(CoreError::DiffGuardrailFailed(violations));
            }
        }

        Ok(RunResult {
            command_exit_code: exit_code,
            ephemeral: false,
            rewound,
            diff: diff_report,
            diff_summary,
            stdout,
            stderr,
        })
    }

    async fn run_ephemeral(&self, opts: RunOptions) -> Result<RunResult, CoreError> {
        let active = self.active_branch()?;
        let temp_snap_id = format!("eph_snap_{}", Ulid::new().to_string().to_lowercase());
        let temp_snap_ref =
            build_snapshot_storage_ref(&self.git, &self.config.engine, &temp_snap_id);
        let temp_branch_id = format!("eph_br_{}", Ulid::new().to_string().to_lowercase());
        let temp_branch_ref =
            build_branch_storage_ref(&self.git, &self.config.engine, &temp_branch_id);

        let fs_cap = self.fs_capability()?;
        let snap_receipt = self
            .engine
            .create_snapshot(&active.storage_ref, &temp_snap_ref)
            .await?;
        let branch_receipt = self
            .engine
            .create_branch(&snap_receipt.storage_ref, &temp_branch_ref, &fs_cap)
            .await?;

        let env_val = format_env_value_direct(
            &self.config,
            &branch_receipt.storage_ref,
            self.pg_dsn_guard.as_ref().map(CredentialGuard::expose),
        )?;

        let child_res = execute_child_command(
            &opts.command,
            &opts.args,
            &self.git.worktree_root,
            &self.config.env_var_name,
            &env_val,
            opts.capture_output,
        );

        let report_res = compute_diff(
            self.engine.as_ref(),
            &active.name,
            "ephemeral",
            &snap_receipt.storage_ref,
            &branch_receipt.storage_ref,
            &DiffOptions::default(),
        )
        .await;

        let _ = self.engine.drop_storage(&branch_receipt.storage_ref).await;
        let _ = self.engine.drop_storage(&snap_receipt.storage_ref).await;

        let (exit_code, stdout, stderr) = child_res?;
        let report = report_res?;
        let violations = evaluate_guardrails(&report, &opts.guardrail);
        if !violations.is_empty() {
            return Err(CoreError::DiffGuardrailFailed(violations));
        }

        let summary = compact_one_line_summary(&report);
        Ok(RunResult {
            command_exit_code: exit_code,
            ephemeral: true,
            rewound: false,
            diff: Some(report),
            diff_summary: Some(summary),
            stdout,
            stderr,
        })
    }

    pub async fn handle_post_checkout(
        &self,
        _prev_head: &str,
        _new_head: &str,
        branch_flag: &str,
    ) -> Result<Option<BranchRecord>, CoreError> {
        if branch_flag == "0" {
            return Ok(None);
        }
        ensure_no_incomplete_ops(&self.catalog)?;

        let target_name = match self.git.git_branch.as_deref() {
            Some(name) => validate_branch_name(name)?,
            None => self.git.worktree_id.clone(),
        };

        if let Some(existing) = self.catalog.get_branch_by_name(&target_name)? {
            self.bind_worktree_to_branch(&existing)?;
            return Ok(Some(existing));
        }

        let branch = self
            .create_branch_with_origin(
                &target_name,
                BranchSource::DefaultBase,
                true,
                "git_auto",
                false,
            )
            .await?;
        Ok(Some(branch))
    }

    pub fn hook_install(&self, snapdb_bin: &str) -> Result<PathBuf, CoreError> {
        install_post_checkout_hook(&self.git.common_dir, &self.git.worktree_root, snapdb_bin)
    }

    pub fn hook_uninstall(&self) -> Result<bool, CoreError> {
        uninstall_post_checkout_hook(&self.git.common_dir, &self.git.worktree_root)
    }

    pub async fn delete_branch(&self, name: &str, force: bool) -> Result<BranchRecord, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let normalized = validate_branch_name(name)?;
        let branch = self
            .catalog
            .get_branch_by_name(&normalized)?
            .ok_or_else(|| CoreError::NotFound(normalized.clone()))?;

        if branch.is_protected && !force {
            return Err(CoreError::Usage(format!(
                "branch '{}' is protected; pass --force to delete it",
                branch.name
            )));
        }

        let bound_worktrees: Vec<String> = self
            .catalog
            .list_worktrees()?
            .into_iter()
            .filter(|w| w.active_branch_id.as_deref() == Some(branch.branch_id.as_str()))
            .map(|w| w.worktree_id)
            .collect();
        if !bound_worktrees.is_empty() {
            return Err(CoreError::Usage(format!(
                "branch '{}' is currently active in worktree(s): {}; switch away first",
                branch.name,
                bound_worktrees.join(", ")
            )));
        }

        if !force {
            let blockers = self.engine.active_connections(&branch.storage_ref).await?;
            if !blockers.is_empty() {
                return Err(CoreError::ActiveConnections {
                    target: branch.storage_ref.clone(),
                    blockers,
                });
            }
        }

        self.engine.drop_storage(&branch.storage_ref).await?;
        self.catalog.delete_branch(&branch.branch_id)?;
        Ok(branch)
    }

    pub async fn delete_snapshot(&self, key: &str) -> Result<SnapshotRecord, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let active_branch_id = self.active_branch().ok().map(|b| b.branch_id);
        let snap = match active_branch_id.as_deref() {
            Some(bid) => self.catalog.find_snapshot_for_branch(bid, key)?,
            None => self.catalog.find_snapshot(key)?,
        }
        .ok_or_else(|| CoreError::NotFound(key.to_string()))?;

        if snap.kind == "base" {
            let base_count = self
                .catalog
                .list_snapshots(None, 500)?
                .into_iter()
                .filter(|s| s.kind == "base")
                .count();
            if base_count <= 1 {
                return Err(CoreError::Usage(
                    "cannot delete the only base snapshot; run 'snapdb refresh-base' first"
                        .to_string(),
                ));
            }
        }

        let dependent_branches: Vec<String> = self
            .catalog
            .list_branches()?
            .into_iter()
            .filter(|b| b.parent_snapshot.as_deref() == Some(snap.snapshot_id.as_str()))
            .map(|b| b.name)
            .collect();
        if !dependent_branches.is_empty() {
            return Err(CoreError::Usage(format!(
                "snapshot '{}' is referenced as parent by branch(es): {}",
                snap.snapshot_id,
                dependent_branches.join(", ")
            )));
        }

        self.engine.drop_storage(&snap.storage_ref).await?;
        self.catalog.delete_snapshot(&snap.snapshot_id)?;
        Ok(snap)
    }

    pub async fn prune(&self, include_manual: bool) -> Result<PruneReport, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let live_paths: HashSet<String> = list_active_worktrees(&self.git.worktree_root)?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();

        let mut removed_worktrees = Vec::new();
        for wt in self.catalog.list_worktrees()? {
            if !live_paths.contains(&wt.canonical_path) {
                self.catalog.delete_worktree(&wt.worktree_id)?;
                let wt_dir = self.git.snapdb_dir.join("worktrees").join(&wt.worktree_id);
                let _ = fs::remove_dir_all(wt_dir);
                removed_worktrees.push(wt.worktree_id);
            }
        }

        let remaining_wts = self.catalog.list_worktrees()?;
        let bound_branch_ids: HashSet<String> = remaining_wts
            .into_iter()
            .filter_map(|w| w.active_branch_id)
            .collect();
        let live_git_branches = list_local_git_branches(&self.git.worktree_root)?;

        let mut removed_branches = Vec::new();
        for br in self.catalog.list_branches()? {
            if br.is_protected
                || bound_branch_ids.contains(&br.branch_id)
                || live_git_branches.contains(&br.name)
                || (!include_manual && br.origin != "git_auto")
            {
                continue;
            }
            if self
                .engine
                .active_connections(&br.storage_ref)
                .await
                .unwrap_or_default()
                .is_empty()
            {
                let _ = self.engine.drop_storage(&br.storage_ref).await;
                self.catalog.delete_branch(&br.branch_id)?;
                removed_branches.push(br.name);
            }
        }

        Ok(PruneReport {
            removed_worktrees,
            removed_branches,
            removed_snapshots: Vec::new(),
        })
    }

    pub async fn gc(&self) -> Result<PruneReport, CoreError> {
        let _lock = RepoLock::acquire(&self.git.snapdb_dir)?;
        ensure_no_incomplete_ops(&self.catalog)?;
        let parent_snap_ids: HashSet<String> = self
            .catalog
            .list_branches()?
            .into_iter()
            .filter_map(|b| b.parent_snapshot)
            .collect();

        let mut removed_snapshots = Vec::new();
        let all_snaps = self.catalog.list_snapshots(None, 500)?;
        let auto_snaps: Vec<_> = all_snaps
            .into_iter()
            .filter(|s| {
                (s.kind == "auto_run" || s.kind == "auto_agent")
                    && !parent_snap_ids.contains(&s.snapshot_id)
            })
            .collect();
        if auto_snaps.len() > self.config.retention_auto_snapshots {
            for snap in auto_snaps
                .into_iter()
                .skip(self.config.retention_auto_snapshots)
            {
                let _ = self.engine.drop_storage(&snap.storage_ref).await;
                self.catalog.delete_snapshot(&snap.snapshot_id)?;
                removed_snapshots.push(snap.snapshot_id);
            }
        }

        let recovery_dir = self.git.snapdb_dir.join("recovery");
        if recovery_dir.exists() {
            make_tree_writable(&recovery_dir);
            let _ = fs::remove_dir_all(&recovery_dir);
        }

        sweep_ephemeral_dirs(&self.git.snapdb_dir.join("branches"));
        sweep_ephemeral_dirs(&self.git.snapdb_dir.join("snapshots"));
        let repo_prefix = format!("snapdb_{}", compute_repo_short_id(&self.git.common_dir));
        let _ = self.engine.sweep_orphaned_ephemeral(&repo_prefix).await;

        self.catalog.vacuum()?;
        Ok(PruneReport {
            removed_worktrees: Vec::new(),
            removed_branches: Vec::new(),
            removed_snapshots,
        })
    }

    pub async fn prune_and_gc(&self) -> Result<PruneReport, CoreError> {
        let mut pruned = self.prune(false).await?;
        let gc_res = self.gc().await?;
        pruned.removed_snapshots = gc_res.removed_snapshots;
        Ok(pruned)
    }

    pub async fn doctor(&self, fix: bool, snapdb_bin: &str) -> Result<DoctorReport, CoreError> {
        let mut checks = Vec::new();
        let mut fixes_applied = Vec::new();

        let incomplete = self.catalog.incomplete_ops()?;
        checks.push(DoctorCheck {
            name: "op_journal".to_string(),
            ok: incomplete.is_empty(),
            detail: if incomplete.is_empty() {
                "no incomplete operations".to_string()
            } else {
                format!(
                    "{} incomplete op(s); run 'snapdb recover'",
                    incomplete.len()
                )
            },
        });

        let mut hook_ok =
            is_post_checkout_hook_installed(&self.git.common_dir, &self.git.worktree_root);
        if !hook_ok && fix {
            self.hook_install(snapdb_bin)?;
            hook_ok = true;
            fixes_applied.push("reinstalled post-checkout hook".to_string());
        }
        checks.push(DoctorCheck {
            name: "git_hook".to_string(),
            ok: hook_ok,
            detail: if hook_ok {
                "post-checkout hook installed".to_string()
            } else {
                "post-checkout hook missing; run 'snapdb hook install'".to_string()
            },
        });

        if fix && ensure_gitignore_entry(&self.git.worktree_root, ".env.snapdb")? {
            fixes_applied.push("added .env.snapdb to .gitignore".to_string());
        }

        let fs_cap = self.fs_capability()?;
        checks.push(DoctorCheck {
            name: "filesystem_cow".to_string(),
            ok: true,
            detail: format!(
                "method={} supports_cow={}",
                fs_cap.method.as_str(),
                fs_cap.supports_cow
            ),
        });

        let stale = self.is_base_stale()?;
        checks.push(DoctorCheck {
            name: "base_freshness".to_string(),
            ok: !stale,
            detail: if stale {
                "migration files changed since base snapshot".to_string()
            } else {
                "base snapshot up to date".to_string()
            },
        });

        let db_ok = match self.active_branch() {
            Ok(branch) => self.engine.health_check(&branch.storage_ref).await.is_ok(),
            Err(_) => false,
        };
        checks.push(DoctorCheck {
            name: "active_database".to_string(),
            ok: db_ok,
            detail: if db_ok {
                "active branch database healthy".to_string()
            } else {
                "active branch database unreachable".to_string()
            },
        });

        let ok = checks.iter().all(|c| c.ok);
        Ok(DoctorReport {
            ok,
            checks,
            fixes_applied,
        })
    }

    fn active_branch(&self) -> Result<BranchRecord, CoreError> {
        let wt = self
            .catalog
            .get_worktree(&self.git.worktree_id)?
            .ok_or_else(|| {
                CoreError::Usage(
                    "this worktree is not bound to a DB branch yet; run 'snapdb switch <branch>' or 'snapdb branch <name>'"
                        .to_string(),
                )
            })?;
        let branch_id = wt.active_branch_id.ok_or_else(|| {
            CoreError::Usage(
                "this worktree has no active DB branch; run 'snapdb switch <branch>'".to_string(),
            )
        })?;
        self.catalog
            .get_branch_by_id(&branch_id)?
            .ok_or(CoreError::NotFound(branch_id))
    }

    fn resolve_ref_with_snap_id(
        &self,
        name: &str,
    ) -> Result<(String, String, Option<String>), CoreError> {
        if let Ok(normalized) = validate_branch_name(name)
            && let Some(br) = self.catalog.get_branch_by_name(&normalized)?
        {
            return Ok((br.name, br.storage_ref, None));
        }
        let active_branch_id = self.active_branch().ok().map(|b| b.branch_id);
        let snap = match active_branch_id.as_deref() {
            Some(bid) => self.catalog.find_snapshot_for_branch(bid, name)?,
            None => self.catalog.find_snapshot(name)?,
        };
        if let Some(snap) = snap {
            let sid = snap.snapshot_id.clone();
            return Ok((
                snap.label.unwrap_or(snap.snapshot_id),
                snap.storage_ref,
                Some(sid),
            ));
        }
        Err(CoreError::NotFound(name.to_string()))
    }

    async fn load_schema_cached(
        &self,
        snapshot_id: Option<&str>,
        storage_ref: &str,
    ) -> Result<SchemaIr, CoreError> {
        if let Some(sid) = snapshot_id
            && let Some((_, cached_json)) = self.catalog.get_snapshot_schema_cache(sid)?
            && let Ok(parsed) = serde_json::from_str::<SchemaIr>(&cached_json)
        {
            return Ok(parsed);
        }
        let schema = self.engine.introspect_schema(storage_ref).await?;
        if let Some(sid) = snapshot_id
            && let Ok(json_str) = serde_json::to_string(&schema)
        {
            let _ = self
                .catalog
                .save_snapshot_schema_cache(sid, &schema.blake3_hex(), &json_str);
        }
        Ok(schema)
    }

    fn bind_worktree_to_branch(&self, branch: &BranchRecord) -> Result<(), CoreError> {
        self.catalog.upsert_worktree(
            &self.git.worktree_id,
            &self.git.worktree_root.to_string_lossy(),
            self.git.git_branch.as_deref(),
            Some(&branch.branch_id),
        )?;
        let env_value = format_env_value(
            &self.config,
            &branch.storage_ref,
            self.pg_dsn_guard.as_ref().map(CredentialGuard::expose),
        )?;
        write_active_pointer(
            &self.git.snapdb_dir,
            &ActivePointer {
                worktree_id: self.git.worktree_id.clone(),
                db_branch: branch.name.clone(),
                branch_id: branch.branch_id.clone(),
                engine: branch.engine.clone(),
                storage_ref: branch.storage_ref.clone(),
                updated_at: now_epoch_ms(),
            },
        )?;
        write_worktree_env_files(
            &self.git.worktree_root,
            &self.config.env_var_name,
            &env_value,
            self.config.managed_env_file.as_deref(),
        )?;
        Ok(())
    }

    async fn capture_snapshot_from(
        &self,
        source_storage_ref: &str,
        branch_id: Option<&str>,
        label: Option<String>,
        kind: &str,
    ) -> Result<SnapshotRecord, CoreError> {
        self.capture_snapshot_from_quiesced(source_storage_ref, branch_id, label, kind, false)
            .await
    }

    async fn capture_snapshot_from_quiesced(
        &self,
        source_storage_ref: &str,
        branch_id: Option<&str>,
        label: Option<String>,
        kind: &str,
        quiesce: bool,
    ) -> Result<SnapshotRecord, CoreError> {
        let snap_id = format!("snap_{}", Ulid::new().to_string().to_lowercase());
        let dest_ref = build_snapshot_storage_ref(&self.git, &self.config.engine, &snap_id);
        let receipt = self
            .engine
            .create_snapshot_quiesced(source_storage_ref, &dest_ref, quiesce)
            .await?;

        let summary_json = Some(format!("{} bytes", receipt.size_bytes));

        let record = SnapshotRecord {
            snapshot_id: snap_id,
            label,
            kind: kind.to_string(),
            branch_id: branch_id.map(ToString::to_string),
            engine: self.config.engine.clone(),
            storage_ref: receipt.storage_ref,
            git_commit_sha: self.git.head_sha.clone(),
            migration_hash: compute_migration_hash(
                &self.git.worktree_root,
                &self.config.migration_paths,
            ),
            summary_json,
            blake3_digest: receipt.blake3_digest,
            size_bytes: receipt.size_bytes,
            verified: receipt.verified,
            created_at: now_epoch_ms(),
        };
        self.catalog.insert_snapshot(&record)?;
        Ok(record)
    }

    fn fs_capability(&self) -> Result<FsCapability, CoreError> {
        if let Some(cached) = self.catalog.get_fs_capability(&self.git.snapdb_dir)? {
            return Ok(cached);
        }
        let cow = OsCowBackend;
        let probed = cow.probe(&self.git.snapdb_dir)?;
        self.catalog.save_fs_capability(&probed)?;
        Ok(probed)
    }

    fn is_base_stale(&self) -> Result<bool, CoreError> {
        let Some(base) = self.catalog.latest_base_snapshot()? else {
            return Ok(false);
        };
        let Some(base_hash) = base.migration_hash else {
            return Ok(false);
        };
        let current = compute_migration_hash(&self.git.worktree_root, &self.config.migration_paths);
        Ok(current.as_deref() != Some(base_hash.as_str()))
    }
}

fn build_engine(
    config: &RepoConfig,
    git: &GitContext,
    runtime_pg_dsn: Option<&str>,
) -> Result<Box<dyn DatabaseEngine>, CoreError> {
    match config.engine.as_str() {
        "sqlite" => Ok(Box::new(SqliteEngine::new())),
        "duckdb" => Ok(Box::new(DuckDbEngine::new())),
        "mysql" => {
            let dsn = zeroize::Zeroizing::new(
                runtime_pg_dsn
                    .ok_or_else(|| {
                        CoreError::Usage(
                            "mysql DATABASE_URL not found in environment or .env".to_string(),
                        )
                    })?
                    .to_string(),
            );
            Ok(Box::new(MysqlEngine::new(dsn)?))
        }
        "postgres" => {
            let dsn = zeroize::Zeroizing::new(
                runtime_pg_dsn
                    .ok_or_else(|| {
                        CoreError::Usage(
                            "postgres DATABASE_URL not found in environment or .env".to_string(),
                        )
                    })?
                    .to_string(),
            );
            let engine = PostgresEngine::new(
                dsn,
                git.snapdb_dir.clone(),
                config.pg_file_copy_method.clone(),
                config.docker_postgres,
            )?;
            Ok(Box::new(engine))
        }
        other => Err(CoreError::Usage(format!("unsupported engine: {other}"))),
    }
}

fn build_snapshot_storage_ref(git: &GitContext, engine: &str, snap_id: &str) -> String {
    if engine == "postgres" || engine == "mysql" {
        let repo_id = compute_repo_short_id(&git.common_dir);
        format!("snapdb_{repo_id}_{snap_id}")
    } else {
        let filename = if engine == "duckdb" {
            "db.duckdb"
        } else {
            "db.sqlite"
        };
        git.snapdb_dir
            .join("snapshots")
            .join(snap_id)
            .join(filename)
            .to_string_lossy()
            .into_owned()
    }
}

fn build_branch_storage_ref(git: &GitContext, engine: &str, branch_id: &str) -> String {
    if engine == "postgres" || engine == "mysql" {
        let repo_id = compute_repo_short_id(&git.common_dir);
        format!("snapdb_{repo_id}_{branch_id}")
    } else {
        let filename = if engine == "duckdb" {
            "db.duckdb"
        } else {
            "db.sqlite"
        };
        git.snapdb_dir
            .join("branches")
            .join(branch_id)
            .join(filename)
            .to_string_lossy()
            .into_owned()
    }
}

fn resolve_init_source(
    worktree_root: &Path,
    engine_opt: Option<String>,
    source_opt: Option<String>,
) -> Result<(String, String, String, Option<String>), CoreError> {
    if let Some(src) = source_opt {
        let engine = engine_opt.unwrap_or_else(|| infer_engine_from_source(&src));
        let env_var = default_env_var(&engine);
        let scheme = extract_file_url_scheme(&src);
        let resolved = resolve_sqlite_path_if_needed(&engine, worktree_root, &src);
        return Ok((engine, resolved, env_var, scheme));
    }

    if let Ok(url) = std::env::var("DATABASE_URL") {
        let engine = engine_opt.unwrap_or_else(|| infer_engine_from_source(&url));
        let scheme = extract_file_url_scheme(&url);
        let resolved = resolve_sqlite_path_if_needed(&engine, worktree_root, &url);
        return Ok((engine, resolved, "DATABASE_URL".to_string(), scheme));
    }

    if let Some(url) = read_dotenv_var(&worktree_root.join(".env"), "DATABASE_URL") {
        let engine = engine_opt.unwrap_or_else(|| infer_engine_from_source(&url));
        let scheme = extract_file_url_scheme(&url);
        let resolved = resolve_sqlite_path_if_needed(&engine, worktree_root, &url);
        return Ok((engine, resolved, "DATABASE_URL".to_string(), scheme));
    }

    if let Some(found) = discover_orm_database_source(worktree_root) {
        return Ok(found);
    }

    for candidate in ["dev.db", "app.db", "dev.sqlite", "prisma/dev.db"] {
        let path = worktree_root.join(candidate);
        if path.exists() {
            return Ok((
                "sqlite".to_string(),
                path.to_string_lossy().into_owned(),
                "DATABASE_PATH".to_string(),
                None,
            ));
        }
    }

    Err(CoreError::Usage(
        "could not auto-detect database; pass --source <path-or-dsn>".to_string(),
    ))
}

fn extract_file_url_scheme(raw: &str) -> Option<String> {
    if raw.starts_with("file:") {
        Some("file:".to_string())
    } else if raw.starts_with("sqlite:///") {
        Some("sqlite:///".to_string())
    } else if raw.starts_with("sqlite://") {
        Some("sqlite://".to_string())
    } else {
        None
    }
}

fn resolve_runtime_pg_dsn(config: &RepoConfig, git: &GitContext) -> Option<CredentialGuard> {
    if config.engine != "postgres" && config.engine != "mysql" {
        return None;
    }
    if let Ok(val) = std::env::var(&config.env_var_name) {
        return Some(CredentialGuard::new(val));
    }
    let mut candidate_roots = vec![git.worktree_root.clone()];
    if let Some(main_root) = git.common_dir.parent()
        && main_root != git.worktree_root
    {
        candidate_roots.push(main_root.to_path_buf());
    }
    for root in candidate_roots {
        if let Some(val) = read_dotenv_var(&root.join(".env"), &config.env_var_name) {
            return Some(CredentialGuard::new(val));
        }
        if let Some(managed) = &config.managed_env_file
            && let Some(val) = read_dotenv_var(&root.join(managed), &config.env_var_name)
        {
            return Some(CredentialGuard::new(val));
        }
    }
    None
}

fn sweep_ephemeral_dirs(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with("eph_") || name.starts_with("ci_w") || name.starts_with("guard_"))
            && entry.path().is_dir()
        {
            make_tree_writable(&entry.path());
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn make_tree_writable(path: &Path) {
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                make_tree_writable(&p);
            } else {
                clear_readonly(&p);
            }
        }
    }
    clear_readonly(path);
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if meta.is_dir() { 0o755 } else { 0o644 };
                perms.set_mode(mode);
            }
            #[cfg(not(unix))]
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
            }
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn read_dotenv_var(path: &Path, key: &str) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut matched: Option<String> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let without_export = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        if let Some((k, raw_val)) = without_export.split_once('=')
            && k.trim() == key
        {
            matched = Some(parse_dotenv_value(raw_val));
        }
    }
    matched
}

fn parse_dotenv_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return rest[..end].to_string();
        }
        return rest.to_string();
    }
    let before_comment = trimmed
        .split_once(" #")
        .or_else(|| trimmed.split_once("\t#"))
        .map(|(v, _)| v)
        .unwrap_or(trimmed);
    before_comment.trim().to_string()
}

fn infer_engine_from_source(source: &str) -> String {
    if source.starts_with("postgres://")
        || source.starts_with("postgresql://")
        || is_libpq_kv_string(source)
    {
        "postgres".to_string()
    } else if source.starts_with("mysql://") || source.starts_with("mariadb://") {
        "mysql".to_string()
    } else if source.ends_with(".duckdb") || source.ends_with(".ddb") {
        "duckdb".to_string()
    } else {
        "sqlite".to_string()
    }
}

fn is_libpq_kv_string(source: &str) -> bool {
    if source.contains("://") || !source.contains('=') {
        return false;
    }
    source.split_whitespace().any(|tok| {
        tok.split_once('=').is_some_and(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "host" | "hostaddr" | "dbname" | "pguser"
            )
        })
    })
}

fn default_env_var(engine: &str) -> String {
    if engine == "postgres" || engine == "mysql" {
        "DATABASE_URL".to_string()
    } else {
        "DATABASE_PATH".to_string()
    }
}

fn resolve_sqlite_path_if_needed(engine: &str, root: &Path, src: &str) -> String {
    if engine != "sqlite" && engine != "duckdb" {
        return src.to_string();
    }
    let stripped = src
        .strip_prefix("sqlite://")
        .or_else(|| src.strip_prefix("file:"))
        .unwrap_or(src);
    let p = Path::new(stripped);
    if p.is_absolute() {
        p.to_string_lossy().into_owned()
    } else {
        root.join(p).to_string_lossy().into_owned()
    }
}

fn resolve_engine_source_ref(engine: &str, src: &str) -> Result<String, CoreError> {
    if engine == "postgres" {
        Ok(extract_database_name(src)?)
    } else if engine == "mysql" {
        Ok(extract_mysql_database_name(src)?)
    } else {
        Ok(src.to_string())
    }
}

fn sanitize_source_for_config(
    engine: &str,
    src: &str,
    worktree_root: &Path,
) -> Result<String, CoreError> {
    if engine == "postgres" {
        Ok(extract_database_name(src)?)
    } else if engine == "mysql" {
        Ok(extract_mysql_database_name(src)?)
    } else if let Ok(rel) = Path::new(src).strip_prefix(worktree_root) {
        Ok(rel.to_string_lossy().into_owned())
    } else {
        Ok(src.to_string())
    }
}

fn format_env_value(
    config: &RepoConfig,
    storage_ref: &str,
    runtime_pg_dsn: Option<&str>,
) -> Result<String, CoreError> {
    let direct = format_env_value_direct(config, storage_ref, runtime_pg_dsn)?;
    if config.engine == "postgres"
        && let Some(port) = config.proxy_port
    {
        return Ok(rewrite_dsn_host_port(&direct, "127.0.0.1", port)?);
    }
    Ok(direct)
}

fn format_env_value_direct(
    config: &RepoConfig,
    storage_ref: &str,
    runtime_pg_dsn: Option<&str>,
) -> Result<String, CoreError> {
    if config.engine == "postgres" {
        let base_dsn = runtime_pg_dsn.ok_or_else(|| {
            CoreError::Usage("postgres DATABASE_URL missing from environment".to_string())
        })?;
        Ok(rewrite_dsn_database(base_dsn, storage_ref)?)
    } else if config.engine == "mysql" {
        let base_dsn = runtime_pg_dsn.ok_or_else(|| {
            CoreError::Usage("mysql DATABASE_URL missing from environment".to_string())
        })?;
        Ok(rewrite_mysql_dsn_database(base_dsn, storage_ref)?)
    } else {
        let clean = crate::git::strip_windows_verbatim(PathBuf::from(storage_ref))
            .to_string_lossy()
            .into_owned();
        if let Some(scheme) = &config.env_url_scheme {
            let normalized = clean.replace('\\', "/");
            Ok(format!("{scheme}{normalized}"))
        } else {
            Ok(clean)
        }
    }
}

fn execute_child_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_key: &str,
    env_val: &str,
    capture_output: bool,
) -> Result<(i32, Option<String>, Option<String>), CoreError> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd).env(env_key, env_val);
    if capture_output {
        let out = cmd.output()?;
        let code = out.status.code().unwrap_or(1);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        Ok((code, Some(stdout), Some(stderr)))
    } else {
        let status = cmd.status()?;
        Ok((status.code().unwrap_or(1), None, None))
    }
}

fn validate_branch_name(name: &str) -> Result<String, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("..")
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CoreError::Usage(format!("invalid branch name '{name}'")));
    }
    Ok(trimmed.to_string())
}

fn detect_migration_paths(root: &Path) -> Vec<String> {
    let candidates = [
        "migrations",
        "prisma/migrations",
        "prisma/schema.prisma",
        "db/migrate",
        "alembic/versions",
        "drizzle",
    ];
    candidates
        .into_iter()
        .filter(|c| root.join(c).exists())
        .map(ToString::to_string)
        .collect()
}
