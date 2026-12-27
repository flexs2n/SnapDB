mod output;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use serde_json::json;
use snapdb_core::{
    BranchSource, CiRunOptions, CoreError, EXIT_OK, EXIT_RUNTIME_ERR, EventSink, InitOptions,
    RunOptions, SnapDb,
};
use snapdb_diff::{
    DiffOptions, GuardrailPolicy, RowDiffOptions, SqlDialect, format_markdown,
    format_sql_patch_for_dialect, format_terminal,
};

use crate::output::{print_error, print_json_ok};

#[derive(Parser)]
#[command(
    name = "snapdb",
    version,
    about = "Git for your local database: instant CoW branching, diffing, and crash-safe rewind"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Emit machine-readable JSON envelope on stdout"
    )]
    json: bool,

    #[arg(
        long,
        global = true,
        help = "Path to target Git repository or worktree"
    )]
    repo: Option<PathBuf>,

    #[arg(
        long,
        global = true,
        help = "Append structured NDJSON lifecycle events to this file"
    )]
    events_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(about = "Initialize SnapDB in this Git repository and capture the base snapshot")]
    Init {
        #[arg(long, help = "Database engine (sqlite, postgres, duckdb, mysql)")]
        engine: Option<String>,
        #[arg(long, help = "Source database path or local connection URL")]
        source: Option<String>,
        #[arg(
            long,
            help = "Also sync managed DATABASE_URL block into this env file (e.g. .env.local)"
        )]
        env_file: Option<String>,
        #[arg(long, help = "Scaffold AGENTS.md and .mcp.json for AI coding agents")]
        agent: bool,
        #[arg(long, help = "Skip installing the Git post-checkout hook")]
        no_hook: bool,
        #[arg(
            long,
            help = "Configure PostgreSQL env files to connect via loopback 'snapdb proxy' for zero-disconnect switching"
        )]
        proxy: bool,
        #[arg(
            long,
            help = "Loopback TCP port for '--proxy' (defaults to 54320 when --proxy is set)"
        )]
        proxy_port: Option<u16>,
        #[arg(
            long,
            help = "Terminate active connections on the source database (with logical fallback) if blocking snapshot creation"
        )]
        quiesce: bool,
    },
    #[command(
        about = "Run a command against the active or an ephemeral DB branch with optional guardrails"
    )]
    Run {
        #[arg(
            long,
            help = "Snapshot before running and automatically rewind on non-zero exit or guardrail failure"
        )]
        auto_rewind: bool,
        #[arg(
            long,
            help = "Run against a throwaway CoW clone, report the diff, and discard all changes"
        )]
        ephemeral: bool,
        #[arg(
            long,
            help = "Fail with exit code 6 if destructive schema or data changes occur"
        )]
        fail_on_destructive: bool,
        #[arg(
            long,
            help = "Fail with exit code 6 if any table deletes more than N rows"
        )]
        max_deletes: Option<usize>,
        #[arg(long, help = "Fail with exit code 6 if any schema change is detected")]
        fail_on_schema_drift: bool,
        #[arg(
            required = true,
            trailing_var_arg = true,
            help = "Command and arguments to execute after '--'"
        )]
        cmd: Vec<String>,
    },
    #[command(about = "Create a new DB branch (or 'snapdb branch delete <name>' / '-D <name>')")]
    Branch {
        #[arg(help = "New branch name, or 'delete' when deleting a branch")]
        name: String,
        #[arg(help = "Branch name to delete when using 'snapdb branch delete <name>'")]
        target: Option<String>,
        #[arg(long, short = 'D', help = "Delete the specified DB branch")]
        delete: bool,
        #[arg(
            long,
            help = "Force deletion even if protected or connections are active"
        )]
        force: bool,
        #[arg(
            long,
            help = "Fork from a specific branch name, snapshot label, or snapshot ID"
        )]
        from: Option<String>,
        #[arg(
            long,
            help = "Fork from the current DB state of another Git worktree path"
        )]
        from_worktree: Option<PathBuf>,
        #[arg(
            long,
            help = "Create the branch without switching the current worktree to it"
        )]
        no_switch: bool,
        #[arg(
            long,
            help = "Terminate active connections on the source database (with logical fallback) if blocking branch creation"
        )]
        quiesce: bool,
    },
    #[command(about = "Switch the current worktree to an existing DB branch")]
    Switch {
        #[arg(help = "Target DB branch name")]
        name: String,
    },
    #[command(about = "List all DB branches, engines, CoW methods, and worktree bindings")]
    List,
    #[command(about = "Show active worktree, Git/DB branch binding, and staleness status")]
    Status {
        #[arg(long, help = "Run an active database health check")]
        verify: bool,
    },
    #[command(about = "Show snapshot history for the active DB branch")]
    Log {
        #[arg(
            long,
            default_value_t = 20,
            help = "Maximum number of snapshots to display"
        )]
        limit: usize,
    },
    #[command(
        about = "Print the active branch DATABASE_URL / DATABASE_PATH in shell, dotenv, or JSON format"
    )]
    Env {
        #[arg(long, value_enum, default_value_t = EnvFormat::Sh, help = "Output format (sh, dotenv, json)")]
        format: EnvFormat,
    },
    #[command(about = "Compare schema and row deltas between two snapshots or branches")]
    Diff {
        #[arg(help = "Base snapshot/branch (defaults to active branch parent)")]
        base: Option<String>,
        #[arg(help = "Target snapshot/branch (defaults to active branch)")]
        target: Option<String>,
        #[arg(long, help = "Compare schema only and skip row-level diffing")]
        schema_only: bool,
        #[arg(long, help = "Filter diff output to a single table")]
        table: Option<String>,
        #[arg(
            long,
            default_value_t = 25,
            help = "Maximum sample row changes per table"
        )]
        limit: usize,
        #[arg(long, help = "Render diff as GitHub-flavored Markdown")]
        markdown: bool,
        #[arg(long, help = "Emit best-effort SQL DDL patch statements")]
        sql: bool,
        #[arg(
            long,
            help = "Fail with exit code 6 if destructive changes are detected"
        )]
        fail_on_destructive: bool,
        #[arg(
            long,
            help = "Fail with exit code 6 if any table deletes more than N rows"
        )]
        max_deletes: Option<usize>,
        #[arg(long, help = "Fail with exit code 6 if any schema change is detected")]
        fail_on_schema_drift: bool,
    },
    #[command(
        about = "Capture a point-in-time snapshot (or 'snapdb snapshot delete <id-or-label>')"
    )]
    Snapshot {
        #[arg(help = "Optional snapshot label, or 'delete' when deleting a snapshot")]
        label: Option<String>,
        #[arg(
            help = "Snapshot ID or label to delete when using 'snapdb snapshot delete <target>'"
        )]
        target: Option<String>,
        #[arg(long, short = 'D', help = "Delete the specified snapshot")]
        delete: bool,
        #[arg(
            long,
            help = "Terminate active connections on the active database (with logical fallback) if blocking snapshot creation"
        )]
        quiesce: bool,
    },
    #[command(about = "Rewind the active DB branch to a snapshot with crash-safe journaling")]
    Rewind {
        #[arg(help = "Snapshot label or ID (defaults to latest snapshot on active branch)")]
        label: Option<String>,
        #[arg(long, help = "Bypass active-connection blocker checks")]
        force: bool,
    },
    #[command(about = "Reset the active DB branch back to its parent snapshot")]
    Reset {
        #[arg(long, help = "Bypass active-connection blocker checks")]
        force: bool,
    },
    #[command(about = "Capture a new base snapshot from the configured source or active branch")]
    RefreshBase {
        #[arg(
            long,
            help = "Capture the new base snapshot from the currently active DB branch"
        )]
        from_active: bool,
        #[arg(
            long,
            help = "Terminate active connections on the source database (with logical fallback) if blocking base refresh"
        )]
        quiesce: bool,
        #[arg(
            long,
            help = "Run 'seed_cmd' from .snapdb.toml against a temporary clone before capturing the refreshed base snapshot"
        )]
        reseed: bool,
    },
    #[command(
        about = "Promote a feature DB branch into the protected main branch with automatic backup"
    )]
    Promote {
        #[arg(help = "Source branch to promote (defaults to active branch)")]
        branch: Option<String>,
        #[arg(
            long,
            help = "Bypass active-connection blocker checks on target branch"
        )]
        force: bool,
    },
    #[command(about = "Recover from an interrupted rewind operation recorded in the journal")]
    Recover,
    #[command(
        about = "Remove stale worktrees and orphaned Git-created DB branches (pass --all to also prune unbound manual/imported branches)"
    )]
    Prune {
        #[arg(long, help = "Also prune unbound manual and imported DB branches")]
        all: bool,
    },
    #[command(about = "Garbage-collect expired auto-snapshots and compact catalog metadata")]
    Gc,
    #[command(about = "Install or uninstall the Git post-checkout auto-branching hook")]
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    #[command(about = "Diagnose repository, CoW, hook, and active database health")]
    Doctor {
        #[arg(
            long,
            help = "Automatically repair detected issues (e.g. reinstall hook, recover journal)"
        )]
        fix: bool,
    },
    #[command(about = "Start the local stdio Model Context Protocol (MCP) server for AI agents")]
    Mcp,
    #[command(
        about = "Export a PII-anonymized, BLAKE3-verified .snap archive of the active branch"
    )]
    Export {
        #[arg(long, help = "Destination .snap archive path")]
        output: PathBuf,
        #[arg(long, help = "YAML anonymization policy file")]
        policy: Option<PathBuf>,
        #[arg(long, help = "Explicitly export without anonymization")]
        no_anonymize: bool,
        #[arg(
            long,
            help = "Allow export to proceed even if PII scanner reports warnings"
        )]
        allow_pii_warnings: bool,
        #[arg(
            long,
            help = "Encrypt the .snap bundle using Argon2id + ChaCha20-Poly1305 (reads passphrase from --passphrase-env or SNAPDB_BUNDLE_PASSPHRASE)"
        )]
        encrypt: bool,
        #[arg(
            long,
            help = "Environment variable holding the encryption passphrase (implies --encrypt)"
        )]
        passphrase_env: Option<String>,
    },
    #[command(about = "Import and verify a .snap archive into a new DB branch")]
    Import {
        #[arg(help = "Path to .snap archive file")]
        file: PathBuf,
        #[arg(
            long,
            default_value = "imported",
            help = "Name of the DB branch to create"
        )]
        branch: String,
        #[arg(
            long,
            help = "Environment variable holding the decryption passphrase (defaults to SNAPDB_BUNDLE_PASSPHRASE if set)"
        )]
        passphrase_env: Option<String>,
    },
    #[command(about = "Run a local loopback PostgreSQL router that tracks active branch switches")]
    Proxy {
        #[arg(
            long,
            help = "Localhost TCP port to listen on (defaults to configured proxy_port or 54320)"
        )]
        port: Option<u16>,
        #[arg(
            long,
            default_value = "127.0.0.1:5432",
            help = "Localhost upstream PostgreSQL address"
        )]
        upstream: String,
    },
    #[command(about = "Run parallel isolated database test workers for CI")]
    Ci {
        #[command(subcommand)]
        action: CiAction,
    },
    #[command(about = "Launch the interactive terminal UI (requires a TTY)")]
    Ui,
    #[command(about = "Generate shell completion scripts for bash, zsh, fish, or powershell")]
    Completions {
        #[arg(value_enum, help = "Target shell")]
        shell: Shell,
    },
    #[command(name = "_hook", hide = true)]
    InternalHook {
        #[command(subcommand)]
        hook: InternalHookKind,
    },
}

#[derive(Subcommand)]
enum HookAction {
    #[command(about = "Install the fenced post-checkout Git hook")]
    Install,
    #[command(about = "Remove the fenced post-checkout Git hook")]
    Uninstall,
}

#[derive(Subcommand)]
enum CiAction {
    #[command(about = "Spawn N isolated DB clones and execute a test command across all workers")]
    Run {
        #[arg(
            long,
            default_value_t = 4,
            help = "Number of parallel worker databases"
        )]
        workers: usize,
        #[arg(
            required = true,
            trailing_var_arg = true,
            help = "Command and arguments to run in each worker"
        )]
        cmd: Vec<String>,
    },
}

#[derive(Subcommand)]
enum InternalHookKind {
    PostCheckout {
        prev_head: String,
        new_head: String,
        branch_flag: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum EnvFormat {
    Sh,
    Powershell,
    Dotenv,
    Json,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let cmd_name = command_name(&cli.command);
    let cwd = cli
        .repo
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let events = cli
        .events_file
        .clone()
        .map(EventSink::to_file)
        .unwrap_or_else(EventSink::none);

    match dispatch(cli.command, &cwd, cli.json, &events).await {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            let code = print_error(cmd_name, &err, cli.json);
            ExitCode::from(code as u8)
        }
    }
}

async fn dispatch(
    command: Commands,
    cwd: &Path,
    as_json: bool,
    events: &EventSink,
) -> Result<i32, CoreError> {
    let snapdb_bin = current_exe_str();

    match command {
        Commands::Init {
            engine,
            source,
            env_file,
            agent,
            no_hook,
            proxy,
            proxy_port,
            quiesce,
        } => {
            let resolved_proxy_port = if proxy || proxy_port.is_some() {
                Some(proxy_port.unwrap_or(54320))
            } else {
                None
            };
            let res = SnapDb::init(
                cwd,
                InitOptions {
                    engine,
                    source_ref: source,
                    env_file,
                    scaffold_agent: agent,
                    install_hook: !no_hook,
                    proxy_port: resolved_proxy_port,
                    quiesce,
                    snapdb_bin,
                },
            )
            .await?;
            if as_json {
                print_json_ok("init", &res);
            } else {
                println!(
                    "Initialized SnapDB ({}, branch '{}', cow={}, worktree={})",
                    res.engine, res.db_branch, res.cow_method, res.worktree_id
                );
                if let Some(p) = res.proxy_port {
                    println!("Proxy mode enabled: start router with 'snapdb proxy --port {p}'");
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Run {
            auto_rewind,
            ephemeral,
            fail_on_destructive,
            max_deletes,
            fail_on_schema_drift,
            cmd,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            let (program, args) = cmd
                .split_first()
                .ok_or_else(|| CoreError::Usage("missing command after '--'".to_string()))?;
            let res = snapdb
                .run_command(RunOptions {
                    command: program.clone(),
                    args: args.to_vec(),
                    auto_rewind,
                    ephemeral,
                    capture_output: as_json,
                    guardrail: GuardrailPolicy {
                        fail_on_destructive,
                        max_deletes,
                        fail_on_schema_drift,
                    },
                })
                .await?;
            if as_json {
                print_json_ok("run", &res);
            } else if let Some(summary) = &res.diff_summary {
                eprintln!("[snapdb] {summary}");
            }
            Ok(res.command_exit_code)
        }
        Commands::Branch {
            name,
            target,
            delete,
            force,
            from,
            from_worktree,
            no_switch,
            quiesce,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            if delete || name == "delete" {
                let delete_name = if delete {
                    name
                } else {
                    target.ok_or_else(|| {
                        CoreError::Usage("usage: snapdb branch delete <name>".to_string())
                    })?
                };
                let deleted = snapdb.delete_branch(&delete_name, force).await?;
                if as_json {
                    print_json_ok("branch", &json!({ "deleted": deleted }));
                } else {
                    println!(
                        "Deleted DB branch '{}' ({})",
                        deleted.name, deleted.branch_id
                    );
                }
                return Ok(EXIT_OK);
            }
            if target.is_some() {
                return Err(CoreError::Usage(
                    "unexpected extra argument; use 'snapdb branch <name>' or 'snapdb branch delete <name>'".to_string(),
                ));
            }
            let source = if let Some(wt) = from_worktree {
                BranchSource::Worktree(wt)
            } else if let Some(ref_name) = from {
                BranchSource::SnapshotOrBranch(ref_name)
            } else {
                BranchSource::DefaultBase
            };
            let branch = snapdb
                .create_branch_quiesced(&name, source, !no_switch, quiesce)
                .await?;
            if as_json {
                print_json_ok("branch", &branch);
            } else {
                println!(
                    "Branch '{}' ready ({}, cow={})",
                    branch.name, branch.branch_id, branch.cow_method
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Switch { name } => {
            let snapdb = SnapDb::open(cwd)?;
            let branch = snapdb.switch(&name)?;
            let _ = events.emit(
                "worktree.bound",
                &snapdb.git.worktree_id,
                json!({ "db_branch": branch.name, "branch_id": branch.branch_id }),
            );
            if as_json {
                print_json_ok("switch", &branch);
            } else {
                println!("Switched worktree to DB branch '{}'", branch.name);
            }
            Ok(EXIT_OK)
        }
        Commands::List => {
            let snapdb = SnapDb::open(cwd)?;
            let branches = snapdb.list().await?;
            if as_json {
                print_json_ok("list", &branches);
            } else {
                for b in branches {
                    println!(
                        "{} [{}] cow={} worktrees={}",
                        b.name,
                        b.engine,
                        b.cow_method,
                        b.active_worktrees.len()
                    );
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Status { verify } => {
            let snapdb = SnapDb::open(cwd)?;
            let report = snapdb.status(verify).await?;
            if as_json {
                print_json_ok("status", &report);
            } else {
                let health_suffix = match report.healthy {
                    Some(h) => format!(" healthy={h}"),
                    None => String::new(),
                };
                println!(
                    "worktree={} git={} db={} engine={} cow={} base_stale={}{health_suffix}",
                    report.worktree_id,
                    report.git_branch.as_deref().unwrap_or("detached"),
                    report.db_branch,
                    report.engine,
                    report.cow_method,
                    report.base_stale
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Log { limit } => {
            let snapdb = SnapDb::open(cwd)?;
            let entries = snapdb.log(limit)?;
            if as_json {
                print_json_ok("log", &entries);
            } else {
                for e in entries {
                    println!(
                        "{} [{}] label={} commit={} summary={}",
                        e.snapshot_id,
                        e.kind,
                        e.label.as_deref().unwrap_or("-"),
                        e.git_commit_sha
                            .as_deref()
                            .map(|s| &s[..s.len().min(7)])
                            .unwrap_or("-"),
                        e.summary.as_deref().unwrap_or("-")
                    );
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Env { format } => {
            let snapdb = SnapDb::open(cwd)?;
            let (key, value) = snapdb.env_pair()?;
            if as_json || matches!(format, EnvFormat::Json) {
                print_json_ok("env", &json!({ "key": key, "value": value }));
            } else {
                match format {
                    EnvFormat::Sh => {
                        let escaped = value.replace('\'', "'\\''");
                        println!("export {key}='{escaped}'");
                    }
                    EnvFormat::Powershell => {
                        let escaped = value.replace('\'', "''");
                        println!("$env:{key} = '{escaped}'");
                    }
                    EnvFormat::Dotenv => println!("{key}={value}"),
                    EnvFormat::Json => {}
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Diff {
            base,
            target,
            schema_only,
            table,
            limit,
            markdown,
            sql,
            fail_on_destructive,
            max_deletes,
            fail_on_schema_drift,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            let (report, violations) = snapdb
                .diff_with_guardrail(
                    base.as_deref(),
                    target.as_deref(),
                    &DiffOptions {
                        schema_only,
                        table_filter: table,
                        row_opts: RowDiffOptions {
                            max_diff_rows: snapdb.config.max_diff_rows,
                            sample_limit: limit,
                        },
                    },
                    &GuardrailPolicy {
                        fail_on_destructive,
                        max_deletes,
                        fail_on_schema_drift,
                    },
                )
                .await?;
            if !violations.is_empty() {
                if as_json {
                    let err = CoreError::DiffGuardrailFailed(violations.clone());
                    let envelope = json!({
                        "schema_version": "1.0",
                        "command": "diff",
                        "status": "error",
                        "data": report,
                        "error": {
                            "code": err.code(),
                            "message": err.to_string(),
                            "remediation": err.remediation(),
                            "violations": violations,
                        }
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&envelope).unwrap_or_default()
                    );
                    return Ok(snapdb_core::EXIT_DIFF_ASSERT_FAILED);
                }
                if markdown {
                    print!("{}", format_markdown(&report));
                } else if sql {
                    let dialect = SqlDialect::from_engine(&snapdb.config.engine);
                    println!("{}", format_sql_patch_for_dialect(&report, dialect));
                } else {
                    print!("{}", format_terminal(&report));
                }
                return Err(CoreError::DiffGuardrailFailed(violations));
            }
            if as_json {
                print_json_ok("diff", &report);
            } else if markdown {
                print!("{}", format_markdown(&report));
            } else if sql {
                let dialect = SqlDialect::from_engine(&snapdb.config.engine);
                println!("{}", format_sql_patch_for_dialect(&report, dialect));
            } else {
                print!("{}", format_terminal(&report));
            }
            Ok(EXIT_OK)
        }
        Commands::Snapshot {
            label,
            target,
            delete,
            quiesce,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            if delete || label.as_deref() == Some("delete") {
                let delete_target = if delete {
                    label.ok_or_else(|| {
                        CoreError::Usage("usage: snapdb snapshot delete <id-or-label>".to_string())
                    })?
                } else {
                    target.ok_or_else(|| {
                        CoreError::Usage("usage: snapdb snapshot delete <id-or-label>".to_string())
                    })?
                };
                let deleted = snapdb.delete_snapshot(&delete_target).await?;
                if as_json {
                    print_json_ok("snapshot", &json!({ "deleted": deleted }));
                } else {
                    println!("Deleted snapshot {}", deleted.snapshot_id);
                }
                return Ok(EXIT_OK);
            }
            if target.is_some() {
                return Err(CoreError::Usage(
                    "unexpected extra argument; use 'snapdb snapshot [label]' or 'snapdb snapshot delete <id-or-label>'".to_string(),
                ));
            }
            let snap = snapdb.snapshot_quiesced(label, "manual", quiesce).await?;
            let _ = events.emit(
                "snapshot.created",
                &snapdb.git.worktree_id,
                json!({ "snapshot_id": snap.snapshot_id, "label": snap.label }),
            );
            if as_json {
                print_json_ok("snapshot", &snap);
            } else {
                println!(
                    "Snapshot {} created (label={}, bytes={})",
                    snap.snapshot_id,
                    snap.label.as_deref().unwrap_or("-"),
                    snap.size_bytes
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Rewind { label, force } => {
            let snapdb = SnapDb::open(cwd)?;
            let op_id = snapdb.rewind(label.as_deref(), force).await?;
            let _ = events.emit(
                "rewind.completed",
                &snapdb.git.worktree_id,
                json!({ "op_id": op_id }),
            );
            if as_json {
                print_json_ok("rewind", &json!({ "op_id": op_id, "status": "committed" }));
            } else {
                println!("Rewind complete ({op_id})");
            }
            Ok(EXIT_OK)
        }
        Commands::Reset { force } => {
            let snapdb = SnapDb::open(cwd)?;
            let op_id = snapdb.reset(force).await?;
            if as_json {
                print_json_ok("reset", &json!({ "op_id": op_id, "status": "committed" }));
            } else {
                println!("Reset complete ({op_id})");
            }
            Ok(EXIT_OK)
        }
        Commands::RefreshBase {
            from_active,
            quiesce,
            reseed,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            let res = snapdb
                .refresh_base_with_options(from_active, quiesce, reseed)
                .await?;
            if as_json {
                print_json_ok("refresh-base", &res);
            } else {
                println!(
                    "Refreshed base snapshot {} ({} bytes)",
                    res.snapshot_id, res.size_bytes
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Promote { branch, force } => {
            let snapdb = SnapDb::open(cwd)?;
            let res = snapdb.promote(branch.as_deref(), force).await?;
            if as_json {
                print_json_ok("promote", &res);
            } else {
                println!(
                    "Promoted '{}' -> '{}' (pre-promote backup: {})",
                    res.source_branch, res.target_branch, res.pre_promote_snapshot_id
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Recover => {
            let snapdb = SnapDb::open(cwd)?;
            let recovered = snapdb.recover().await?;
            if as_json {
                print_json_ok("recover", &json!({ "recovered_ops": recovered }));
            } else {
                println!("Recovered {} incomplete operation(s)", recovered.len());
            }
            Ok(EXIT_OK)
        }
        Commands::Prune { all } => {
            let snapdb = SnapDb::open(cwd)?;
            let report = snapdb.prune(all).await?;
            if as_json {
                print_json_ok("prune", &report);
            } else {
                println!(
                    "Pruned {} worktree(s), {} orphaned branch(es)",
                    report.removed_worktrees.len(),
                    report.removed_branches.len(),
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Gc => {
            let snapdb = SnapDb::open(cwd)?;
            let report = snapdb.gc().await?;
            if as_json {
                print_json_ok("gc", &report);
            } else {
                println!(
                    "Garbage collected {} expired auto-snapshot(s)",
                    report.removed_snapshots.len(),
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Hook { action } => {
            let snapdb = SnapDb::open(cwd)?;
            match action {
                HookAction::Install => {
                    let path = snapdb.hook_install(&snapdb_bin)?;
                    if as_json {
                        print_json_ok("hook", &json!({ "installed": true, "path": path }));
                    } else {
                        println!("Installed post-checkout hook at {}", path.display());
                    }
                }
                HookAction::Uninstall => {
                    let removed = snapdb.hook_uninstall()?;
                    if as_json {
                        print_json_ok("hook", &json!({ "removed": removed }));
                    } else {
                        println!("Hook removed: {removed}");
                    }
                }
            }
            Ok(EXIT_OK)
        }
        Commands::Doctor { fix } => {
            let snapdb = SnapDb::open(cwd)?;
            let report = snapdb.doctor(fix, &snapdb_bin).await?;
            if as_json {
                print_json_ok("doctor", &report);
            } else {
                for check in &report.checks {
                    let icon = if check.ok { "OK" } else { "WARN" };
                    println!("[{icon}] {}: {}", check.name, check.detail);
                }
                for applied in &report.fixes_applied {
                    println!("[FIX] {applied}");
                }
            }
            if report.ok {
                Ok(EXIT_OK)
            } else {
                Ok(EXIT_RUNTIME_ERR)
            }
        }
        Commands::Mcp => {
            snapdb_mcp::serve_stdio(cwd.to_path_buf()).await?;
            Ok(EXIT_OK)
        }
        Commands::Export {
            output,
            policy,
            no_anonymize,
            allow_pii_warnings,
            encrypt,
            passphrase_env,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            let passphrase = resolve_export_passphrase(encrypt, passphrase_env.as_deref())?;
            let (_, storage_ref) = snapdb.active_storage_ref()?;
            let report = match snapdb.config.engine.as_str() {
                "sqlite" => snapdb_anonymize::export_sqlite_bundle_with_passphrase(
                    std::path::Path::new(&storage_ref),
                    &output,
                    policy.as_deref(),
                    no_anonymize,
                    allow_pii_warnings,
                    passphrase.as_deref().map(String::as_str),
                )
                .map_err(|e| CoreError::Usage(e.to_string()))?,
                "postgres" => {
                    let base_dsn = snapdb.postgres_base_dsn().ok_or_else(|| {
                        CoreError::Usage(
                            "postgres DATABASE_URL missing from environment".to_string(),
                        )
                    })?;
                    snapdb_anonymize::export_postgres_bundle(
                        base_dsn,
                        &storage_ref,
                        &output,
                        policy.as_deref(),
                        no_anonymize,
                        allow_pii_warnings,
                        passphrase.as_deref().map(String::as_str),
                    )
                    .await
                    .map_err(|e| CoreError::Usage(e.to_string()))?
                }
                other => {
                    return Err(CoreError::Usage(format!(
                        "snapdb export supports sqlite and postgres repositories (found '{other}')"
                    )));
                }
            };
            let _ = events.emit(
                "bundle.exported",
                &snapdb.git.worktree_id,
                json!({
                    "output": report.output_path,
                    "anonymized": report.manifest.anonymized,
                    "encrypted": report.manifest.encrypted
                }),
            );
            if as_json {
                print_json_ok("export", &report);
            } else {
                println!(
                    "Exported {} (engine={}, anonymized={}, encrypted={}, bytes={})",
                    report.output_path,
                    report.manifest.engine,
                    report.manifest.anonymized,
                    report.manifest.encrypted,
                    report.manifest.size_bytes
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Import {
            file,
            branch,
            passphrase_env,
        } => {
            let snapdb = SnapDb::open(cwd)?;
            let passphrase = resolve_import_passphrase(passphrase_env.as_deref())?;
            let (imported_branch, manifest) = match snapdb.config.engine.as_str() {
                "sqlite" => {
                    let scratch = tempfile::tempdir()?;
                    let staged = scratch.path().join("imported.sqlite");
                    let manifest = snapdb_anonymize::import_sqlite_bundle_with_passphrase(
                        &file,
                        &staged,
                        passphrase.as_deref().map(String::as_str),
                    )
                    .map_err(|e| CoreError::Usage(e.to_string()))?;
                    if manifest.engine != snapdb.config.engine {
                        return Err(CoreError::Usage(format!(
                            "bundle engine '{}' does not match repository engine '{}'",
                            manifest.engine, snapdb.config.engine
                        )));
                    }
                    let imported = snapdb
                        .import_snapshot_into_branch(&staged, &branch, None)
                        .await?;
                    (imported, manifest)
                }
                "postgres" => {
                    let base_dsn = snapdb.postgres_base_dsn().ok_or_else(|| {
                        CoreError::Usage(
                            "postgres DATABASE_URL missing from environment".to_string(),
                        )
                    })?;
                    let (manifest, staging_db) =
                        snapdb_anonymize::restore_postgres_bundle_to_temp_db(
                            &file,
                            base_dsn,
                            passphrase.as_deref().map(String::as_str),
                        )
                        .await
                        .map_err(|e| CoreError::Usage(e.to_string()))?;
                    let import_res = snapdb
                        .import_storage_into_branch(&staging_db, &branch, None)
                        .await;
                    let _ = snapdb_anonymize::drop_temp_postgres_db(base_dsn, &staging_db).await;
                    let imported = import_res?;
                    (imported, manifest)
                }
                other => {
                    return Err(CoreError::Usage(format!(
                        "snapdb import supports sqlite and postgres repositories (found '{other}')"
                    )));
                }
            };
            let _ = events.emit(
                "bundle.imported",
                &snapdb.git.worktree_id,
                json!({ "branch": imported_branch.name, "blake3": manifest.blake3_digest }),
            );
            if as_json {
                print_json_ok(
                    "import",
                    &json!({ "branch": imported_branch, "manifest": manifest }),
                );
            } else {
                println!(
                    "Imported '{}' into DB branch '{}' (verified blake3={})",
                    file.display(),
                    imported_branch.name,
                    &manifest.blake3_digest[..12]
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Proxy { port, upstream } => {
            let snapdb = SnapDb::open(cwd)?;
            let listen_port = port.or(snapdb.config.proxy_port).unwrap_or(54320);
            let upstream_addr: std::net::SocketAddr = upstream
                .parse()
                .map_err(|e| CoreError::Usage(format!("invalid upstream address: {e}")))?;
            let pointer_path = snapdb_core::pointers::active_pointer_path(
                &snapdb.git.snapdb_dir,
                &snapdb.git.worktree_id,
            );
            let (tx, rx) = tokio::sync::watch::channel(false);
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    let _ = tx.send(true);
                }
            });
            eprintln!(
                "[snapdb] proxy listening on 127.0.0.1:{listen_port} -> {upstream_addr} (watching {})",
                pointer_path.display()
            );
            snapdb_proxy::start_router(
                snapdb_proxy::ProxyConfig {
                    listen_port,
                    upstream_addr,
                    active_pointer_path: pointer_path,
                    poll_interval: std::time::Duration::from_millis(150),
                },
                rx,
            )
            .await
            .map_err(|e| match e {
                snapdb_proxy::ProxyError::NonLoopbackRefused(addr) => {
                    CoreError::RemoteHostRefused(addr.to_string())
                }
                other => CoreError::Usage(other.to_string()),
            })?;
            Ok(EXIT_OK)
        }
        Commands::Ci { action } => match action {
            CiAction::Run { workers, cmd } => {
                let snapdb = SnapDb::open(cwd)?;
                let (program, args) = cmd
                    .split_first()
                    .ok_or_else(|| CoreError::Usage("missing command after '--'".to_string()))?;
                let report = snapdb
                    .ci_run(CiRunOptions {
                        workers,
                        command: program.clone(),
                        args: args.to_vec(),
                    })
                    .await?;
                if as_json {
                    print_json_ok("ci", &report);
                } else {
                    for outcome in &report.outcomes {
                        println!(
                            "worker {}: exit={} ({}ms)",
                            outcome.worker_id, outcome.exit_code, outcome.duration_ms
                        );
                    }
                }
                if report.all_passed {
                    Ok(EXIT_OK)
                } else {
                    Ok(EXIT_RUNTIME_ERR)
                }
            }
        },
        Commands::Ui => {
            let snapdb = SnapDb::open(cwd)?;
            snapdb_tui::run_tui(&snapdb).await?;
            Ok(EXIT_OK)
        }
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "snapdb", &mut std::io::stdout());
            Ok(EXIT_OK)
        }
        Commands::InternalHook { hook } => match hook {
            InternalHookKind::PostCheckout {
                prev_head,
                new_head,
                branch_flag,
            } => {
                if branch_flag == "0" {
                    return Ok(EXIT_OK);
                }
                let snapdb = SnapDb::open(cwd)?;
                if let Some(branch) = snapdb
                    .handle_post_checkout(&prev_head, &new_head, &branch_flag)
                    .await?
                {
                    eprintln!("[snapdb] active DB branch: {}", branch.name);
                }
                Ok(EXIT_OK)
            }
        },
    }
}

fn resolve_export_passphrase(
    encrypt: bool,
    passphrase_env: Option<&str>,
) -> Result<Option<zeroize::Zeroizing<String>>, CoreError> {
    if !encrypt && passphrase_env.is_none() {
        return Ok(None);
    }
    let var_name = passphrase_env.unwrap_or("SNAPDB_BUNDLE_PASSPHRASE");
    let val = std::env::var(var_name).map_err(|_| {
        CoreError::Usage(format!(
            "encryption requested, but environment variable '{var_name}' is not set"
        ))
    })?;
    if val.is_empty() {
        return Err(CoreError::Usage(format!(
            "passphrase environment variable '{var_name}' must not be empty"
        )));
    }
    Ok(Some(zeroize::Zeroizing::new(val)))
}

fn resolve_import_passphrase(
    passphrase_env: Option<&str>,
) -> Result<Option<zeroize::Zeroizing<String>>, CoreError> {
    if let Some(var_name) = passphrase_env {
        let val = std::env::var(var_name).map_err(|_| {
            CoreError::Usage(format!(
                "passphrase environment variable '{var_name}' is not set"
            ))
        })?;
        return Ok(Some(zeroize::Zeroizing::new(val)));
    }
    if let Ok(val) = std::env::var("SNAPDB_BUNDLE_PASSPHRASE")
        && !val.is_empty()
    {
        return Ok(Some(zeroize::Zeroizing::new(val)));
    }
    Ok(None)
}

fn current_exe_str() -> String {
    std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapdb".to_string())
}

fn command_name(cmd: &Commands) -> &'static str {
    match cmd {
        Commands::Init { .. } => "init",
        Commands::Run { .. } => "run",
        Commands::Branch { .. } => "branch",
        Commands::Switch { .. } => "switch",
        Commands::List => "list",
        Commands::Status { .. } => "status",
        Commands::Log { .. } => "log",
        Commands::Env { .. } => "env",
        Commands::Diff { .. } => "diff",
        Commands::Snapshot { .. } => "snapshot",
        Commands::Rewind { .. } => "rewind",
        Commands::Reset { .. } => "reset",
        Commands::RefreshBase { .. } => "refresh-base",
        Commands::Promote { .. } => "promote",
        Commands::Recover => "recover",
        Commands::Prune { .. } => "prune",
        Commands::Gc => "gc",
        Commands::Hook { .. } => "hook",
        Commands::Doctor { .. } => "doctor",
        Commands::Mcp => "mcp",
        Commands::Export { .. } => "export",
        Commands::Import { .. } => "import",
        Commands::Proxy { .. } => "proxy",
        Commands::Ci { .. } => "ci",
        Commands::Ui => "ui",
        Commands::Completions { .. } => "completions",
        Commands::InternalHook { .. } => "_hook",
    }
}
