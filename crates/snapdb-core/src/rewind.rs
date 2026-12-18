use std::path::Path;

use snapdb_cow::FsCapability;
use snapdb_engine::DatabaseEngine;
use ulid::Ulid;

use crate::CoreError;
use crate::catalog::Catalog;
use crate::guard::ScopeGuard;

pub fn ensure_no_incomplete_ops(catalog: &Catalog) -> Result<(), CoreError> {
    let ops = catalog.incomplete_ops()?;
    if let Some(first) = ops.first() {
        return Err(CoreError::CrashRecoveryRequired {
            op_id: first.op_id.clone(),
            status: first.status.clone(),
        });
    }
    Ok(())
}

pub struct RewindRequest<'a> {
    pub snapdb_dir: &'a Path,
    pub target_branch_id: &'a str,
    pub target_storage_ref: &'a str,
    pub snapshot_storage_ref: &'a str,
    pub fs_cap: &'a FsCapability,
    pub force: bool,
}

pub async fn execute_rewind(
    catalog: &Catalog,
    engine: &dyn DatabaseEngine,
    req: RewindRequest<'_>,
) -> Result<String, CoreError> {
    ensure_no_incomplete_ops(catalog)?;

    if !req.force {
        let blockers = engine.active_connections(req.target_storage_ref).await?;
        if !blockers.is_empty() {
            return Err(CoreError::ActiveConnections {
                target: req.target_storage_ref.to_string(),
                blockers,
            });
        }
    }

    engine.health_check(req.snapshot_storage_ref).await?;

    let op_id = format!("op_{}", Ulid::new().to_string().to_lowercase());
    let recovery_ref = build_recovery_ref(req.snapdb_dir, engine.engine_name(), &op_id);

    catalog.begin_op(
        &op_id,
        "rewind",
        req.target_branch_id,
        "STARTED",
        Some(&recovery_ref),
    )?;

    let guard_op_id = op_id.clone();
    let meta_path = req.snapdb_dir.join("meta.db");
    let guard = ScopeGuard::new(move || {
        if let Ok(cat) = Catalog::open(&meta_path) {
            let _ =
                cat.update_op_status(&guard_op_id, "FAILED", None, Some("aborted before commit"));
        }
    });

    catalog.update_op_status(&op_id, "PRESERVING", Some(&recovery_ref), None)?;
    engine
        .preserve_target(req.target_storage_ref, &recovery_ref, req.force)
        .await?;

    catalog.update_op_status(&op_id, "SWAPPING", Some(&recovery_ref), None)?;
    if let Err(swap_err) = engine
        .swap_from_snapshot(
            req.target_storage_ref,
            req.snapshot_storage_ref,
            req.fs_cap,
            req.force,
        )
        .await
    {
        let _ = engine
            .restore_recovery(req.target_storage_ref, &recovery_ref)
            .await;
        catalog.update_op_status(
            &op_id,
            "ROLLED_BACK",
            Some(&recovery_ref),
            Some(&swap_err.to_string()),
        )?;
        guard.dismiss();
        return Err(swap_err.into());
    }

    #[cfg(feature = "failpoints")]
    if std::env::var("SNAPDB_TEST_FAILPOINT").as_deref() == Ok("before_swap_commit") {
        std::mem::forget(guard);
        std::process::exit(99);
    }

    catalog.update_op_status(&op_id, "VERIFYING", Some(&recovery_ref), None)?;
    if let Err(health_err) = engine.health_check(req.target_storage_ref).await {
        let _ = engine
            .restore_recovery(req.target_storage_ref, &recovery_ref)
            .await;
        catalog.update_op_status(
            &op_id,
            "ROLLED_BACK",
            Some(&recovery_ref),
            Some(&health_err.to_string()),
        )?;
        guard.dismiss();
        return Err(health_err.into());
    }

    catalog.update_op_status(&op_id, "COMMITTED", Some(&recovery_ref), None)?;
    guard.dismiss();

    let _ = engine.drop_storage(&recovery_ref).await;
    Ok(op_id)
}

pub async fn recover_incomplete_ops(
    catalog: &Catalog,
    engine: &dyn DatabaseEngine,
) -> Result<Vec<String>, CoreError> {
    let ops = catalog.incomplete_ops()?;
    let mut recovered = Vec::new();

    for op in ops {
        match op.status.as_str() {
            "STARTED" => {
                if let Some(rec_ref) = &op.recovery_ref {
                    let _ = engine.drop_storage(rec_ref).await;
                }
                catalog.update_op_status(&op.op_id, "ROLLED_BACK", None, Some("recovered"))?;
                recovered.push(op.op_id);
            }
            "PRESERVING" => {
                if let (Some(branch), Some(rec_ref)) =
                    (catalog.get_branch_by_id(&op.target_id)?, &op.recovery_ref)
                {
                    let target_healthy = engine.health_check(&branch.storage_ref).await.is_ok();
                    if !target_healthy && engine.health_check(rec_ref).await.is_ok() {
                        engine
                            .restore_recovery(&branch.storage_ref, rec_ref)
                            .await?;
                        engine.health_check(&branch.storage_ref).await?;
                    }
                    if engine.health_check(&branch.storage_ref).await.is_ok() {
                        let _ = engine.drop_storage(rec_ref).await;
                    }
                }
                catalog.update_op_status(&op.op_id, "ROLLED_BACK", None, Some("recovered"))?;
                recovered.push(op.op_id);
            }
            "SWAPPING" | "VERIFYING" => {
                if let (Some(branch), Some(rec_ref)) =
                    (catalog.get_branch_by_id(&op.target_id)?, &op.recovery_ref)
                {
                    engine.health_check(rec_ref).await?;
                    engine
                        .restore_recovery(&branch.storage_ref, rec_ref)
                        .await?;
                    engine.health_check(&branch.storage_ref).await?;
                    let _ = engine.drop_storage(rec_ref).await;
                }
                catalog.update_op_status(&op.op_id, "ROLLED_BACK", None, Some("recovered"))?;
                recovered.push(op.op_id);
            }
            _ => {}
        }
    }

    Ok(recovered)
}

fn build_recovery_ref(snapdb_dir: &Path, engine_name: &str, op_id: &str) -> String {
    if engine_name == "postgres" || engine_name == "mysql" {
        format!("snapdb_rec_{}", op_id.replace('-', "_"))
    } else {
        let filename = if engine_name == "duckdb" {
            "db.duckdb"
        } else {
            "db.sqlite"
        };
        snapdb_dir
            .join("recovery")
            .join(format!("pre_rewind_{op_id}"))
            .join(filename)
            .to_string_lossy()
            .into_owned()
    }
}
