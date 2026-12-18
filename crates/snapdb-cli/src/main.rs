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
    DiffOptions, GuardrailPolicy, RowDiffOptions, format_markdown, format_sql_patch,
    format_terminal,
};

use crate::output::{print_error, print_json_ok};

#[derive(Parser)]
#[command(name = "snapdb", version, about = "Git for your local database")]
struct Cli {
    #[arg(long, global = true)]
    json: bool,

    #[arg(long, global = true)]
    repo: Option<PathBuf>,

    #[arg(long, global = true)]
    events_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Init {
        #[arg(long)]
        engine: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        env_file: Option<String>,
        #[arg(long)]
        agent: bool,
        #[arg(long)]
        no_hook: bool,
    },
    Run {
        #[arg(long)]
        auto_rewind: bool,
        #[arg(long)]
        ephemeral: bool,
        #[arg(long)]
        fail_on_destructive: bool,
        #[arg(long)]
        max_deletes: Option<usize>,
        #[arg(long)]
        fail_on_schema_drift: bool,
        #[arg(required = true, trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    Branch {
        name: String,
        target: Option<String>,
        #[arg(long, short = 'D')]
        delete: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        from_worktree: Option<PathBuf>,
        #[arg(long)]
        no_switch: bool,
    },
    Switch {
        name: String,
    },
    List,
    Status {
        #[arg(long)]
        verify: bool,
    },
    Log {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Env {
        #[arg(long, value_enum, default_value_t = EnvFormat::Sh)]
        format: EnvFormat,
    },
    Diff {
        base: Option<String>,
        target: Option<String>,
        #[arg(long)]
        schema_only: bool,
        #[arg(long)]
        table: Option<String>,
        #[arg(long, default_value_t = 25)]
        limit: usize,
        #[arg(long)]
        markdown: bool,
        #[arg(long)]
        sql: bool,
        #[arg(long)]
        fail_on_destructive: bool,
        #[arg(long)]
        max_deletes: Option<usize>,
        #[arg(long)]
        fail_on_schema_drift: bool,
    },
    Snapshot {
        label: Option<String>,
        target: Option<String>,
        #[arg(long, short = 'D')]
        delete: bool,
    },
    Rewind {
        label: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Reset {
        #[arg(long)]
        force: bool,
    },
    RefreshBase {
        #[arg(long)]
        from_active: bool,
    },
    Promote {
        branch: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Recover,
    Prune,
    Gc,
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    Doctor {
        #[arg(long)]
        fix: bool,
    },
    Mcp,
    Export {
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        no_anonymize: bool,
        #[arg(long)]
        allow_pii_warnings: bool,
    },
    Import {
        file: PathBuf,
        #[arg(long, default_value = "imported")]
        branch: String,
    },
    Proxy {
        #[arg(long, default_value_t = 54320)]
        port: u16,
        #[arg(long, default_value = "127.0.0.1:5432")]
        upstream: String,
    },
    Ci {
        #[command(subcommand)]
        action: CiAction,
    },
    Ui,
    Completions {
        #[arg(value_enum)]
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
    Install,
    Uninstall,
}

#[derive(Subcommand)]
enum CiAction {
    Run {
        #[arg(long, default_value_t = 4)]
        workers: usize,
        #[arg(required = true, trailing_var_arg = true)]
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
        } => {
            let res = SnapDb::init(
                cwd,
                InitOptions {
                    engine,
                    source_ref: source,
                    env_file,
                    scaffold_agent: agent,
                    install_hook: !no_hook,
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
            let branch = snapdb.create_branch(&name, source, !no_switch).await?;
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
            let branches = snapdb.list()?;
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
                println!(
                    "worktree={} git={} db={} engine={} cow={} base_stale={}",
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
                    EnvFormat::Sh => println!("export {key}='{value}'"),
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
            let report = snapdb
                .diff(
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
            if as_json {
                print_json_ok("diff", &report);
            } else if markdown {
                print!("{}", format_markdown(&report));
            } else if sql {
                println!("{}", format_sql_patch(&report));
            } else {
                print!("{}", format_terminal(&report));
            }
            Ok(EXIT_OK)
        }
        Commands::Snapshot {
            label,
            target,
            delete,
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
            let snap = snapdb.snapshot(label, "manual").await?;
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
        Commands::RefreshBase { from_active } => {
            let snapdb = SnapDb::open(cwd)?;
            let res = snapdb.refresh_base(from_active).await?;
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
        Commands::Prune => {
            let snapdb = SnapDb::open(cwd)?;
            let report = snapdb.prune().await?;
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
            Ok(EXIT_OK)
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
        } => {
            let snapdb = SnapDb::open(cwd)?;
            if snapdb.config.engine != "sqlite" {
                return Err(CoreError::Usage(
                    "snapdb export currently supports sqlite branches".to_string(),
                ));
            }
            let (_, storage_ref) = snapdb.active_storage_ref()?;
            let report = snapdb_anonymize::export_sqlite_bundle(
                std::path::Path::new(&storage_ref),
                &output,
                policy.as_deref(),
                no_anonymize,
                allow_pii_warnings,
            )
            .map_err(|e| CoreError::Usage(e.to_string()))?;
            let _ = events.emit(
                "bundle.exported",
                &snapdb.git.worktree_id,
                json!({ "output": report.output_path, "anonymized": report.manifest.anonymized }),
            );
            if as_json {
                print_json_ok("export", &report);
            } else {
                println!(
                    "Exported {} (anonymized={}, bytes={})",
                    report.output_path, report.manifest.anonymized, report.manifest.size_bytes
                );
            }
            Ok(EXIT_OK)
        }
        Commands::Import { file, branch } => {
            let snapdb = SnapDb::open(cwd)?;
            if snapdb.config.engine != "sqlite" {
                return Err(CoreError::Usage(
                    "snapdb import currently supports sqlite repositories".to_string(),
                ));
            }
            let scratch = tempfile::tempdir()?;
            let staged = scratch.path().join("imported.sqlite");
            let manifest = snapdb_anonymize::import_sqlite_bundle(&file, &staged)
                .map_err(|e| CoreError::Usage(e.to_string()))?;
            if manifest.engine != snapdb.config.engine {
                return Err(CoreError::Usage(format!(
                    "bundle engine '{}' does not match repository engine '{}'",
                    manifest.engine, snapdb.config.engine
                )));
            }
            let imported_branch = snapdb
                .import_snapshot_into_branch(&staged, &branch, None)
                .await?;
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
            let upstream_addr: std::net::SocketAddr = upstream
                .parse()
                .map_err(|e| CoreError::Usage(format!("invalid upstream address: {e}")))?;
            let pointer_path = snapdb_core::pointers::active_pointer_path(
                &snapdb.git.snapdb_dir,
                &snapdb.git.worktree_id,
            );
            let (_tx, rx) = tokio::sync::watch::channel(false);
            eprintln!(
                "[snapdb] proxy listening on 127.0.0.1:{port} -> {upstream_addr} (watching {})",
                pointer_path.display()
            );
            snapdb_proxy::start_router(
                snapdb_proxy::ProxyConfig {
                    listen_port: port,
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
        Commands::Prune => "prune",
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
