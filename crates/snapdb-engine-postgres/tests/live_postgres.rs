use snapdb_cow::{CloneMethod, FsCapability};
use snapdb_engine::DatabaseEngine;
use snapdb_engine_postgres::PostgresEngine;
use tempfile::tempdir;
use tokio_postgres::NoTls;
use ulid::Ulid;
use zeroize::Zeroizing;

#[tokio::test]
async fn live_postgres_snapshot_branch_introspect_and_force_rewind() {
    let Ok(base_url) = std::env::var("SNAPDB_TEST_PG_URL") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    let engine = PostgresEngine::new(
        Zeroizing::new(base_url.clone()),
        dir.path().to_path_buf(),
        None,
        false,
    )
    .expect("engine");

    let suffix = Ulid::new().to_string().to_lowercase();
    let src_db = format!("snapdb_it_src_{suffix}");
    let snap_db = format!("snapdb_it_snap_{suffix}");
    let branch_db = format!("snapdb_it_br_{suffix}");
    let rec_db = format!("snapdb_it_rec_{suffix}");

    let (admin, admin_conn) = tokio_postgres::connect(&base_url, NoTls)
        .await
        .expect("connect admin");
    tokio::spawn(async move {
        let _ = admin_conn.await;
    });

    admin
        .batch_execute(&format!("CREATE DATABASE \"{src_db}\""))
        .await
        .expect("create src db");

    let src_dsn = engine.dsn_for_database(&src_db).expect("src dsn");
    {
        let (client, conn) = tokio_postgres::connect(&src_dsn, NoTls)
            .await
            .expect("connect src");
        let handle = tokio::spawn(async move {
            let _ = conn.await;
        });
        client
            .batch_execute(
                "CREATE TYPE billing_plan AS ENUM ('free', 'pro');
                 CREATE TABLE parents (
                    tenant_id INTEGER NOT NULL,
                    id INTEGER NOT NULL,
                    label VARCHAR(50) NOT NULL,
                    PRIMARY KEY (tenant_id, id)
                 );
                 CREATE TABLE children (
                    id INTEGER PRIMARY KEY,
                    tenant_id INTEGER NOT NULL,
                    parent_id INTEGER NOT NULL,
                    amount NUMERIC(10,2) DEFAULT 0,
                    CONSTRAINT fk_parent FOREIGN KEY (tenant_id, parent_id)
                        REFERENCES parents (tenant_id, id) ON DELETE CASCADE
                 );
                 CREATE VIEW active_parents AS SELECT tenant_id, id, label FROM parents;
                 INSERT INTO parents VALUES (1, 10, 'alpha'), (1, 20, 'beta');
                 INSERT INTO children VALUES (1, 1, 10, 12.50);",
            )
            .await
            .expect("seed src");
        drop(client);
        let _ = handle.await;
    }

    let snap_receipt = engine
        .create_snapshot(&src_db, &snap_db)
        .await
        .expect("create snapshot");
    assert!(snap_receipt.verified);
    assert!(snap_receipt.size_bytes > 0);

    let fs_cap = FsCapability {
        mount_point: dir.path().to_path_buf(),
        supports_cow: false,
        method: CloneMethod::FallbackCopy,
    };
    engine
        .create_branch(&snap_db, &branch_db, &fs_cap)
        .await
        .expect("create branch");

    let schema = engine
        .introspect_schema(&branch_db)
        .await
        .expect("introspect");
    let children = schema.tables.get("children").expect("children table");
    assert_eq!(children.foreign_keys.len(), 1);
    assert_eq!(
        children.foreign_keys[0].columns,
        vec!["tenant_id".to_string(), "parent_id".to_string()]
    );
    assert_eq!(
        children.foreign_keys[0].ref_columns,
        vec!["tenant_id".to_string(), "id".to_string()]
    );
    assert_eq!(
        children.foreign_keys[0].on_delete.as_deref(),
        Some("CASCADE")
    );
    assert!(schema.views.contains_key("active_parents"));
    assert_eq!(
        schema.enums.get("billing_plan"),
        Some(&vec!["free".to_string(), "pro".to_string()])
    );

    let parents = schema.tables.get("parents").expect("parents table");
    let label_col = parents
        .columns
        .iter()
        .find(|c| c.name == "label")
        .expect("label col");
    assert!(
        label_col.sql_type.contains("50"),
        "expected length preserved in {}",
        label_col.sql_type
    );

    let chunk1 = engine
        .fetch_pk_chunk(&branch_db, parents, None, 1)
        .await
        .expect("chunk 1");
    assert_eq!(chunk1.len(), 1);
    let chunk2 = engine
        .fetch_pk_chunk(&branch_db, parents, Some(&chunk1[0].pk), 10)
        .await
        .expect("chunk 2");
    assert_eq!(chunk2.len(), 1);

    let session = engine
        .open_read_session(&branch_db)
        .await
        .expect("open read session");
    let session_schema = session.introspect_schema().await.expect("session schema");
    assert!(session_schema.tables.contains_key("parents"));
    assert_eq!(
        session
            .estimate_row_count("parents")
            .await
            .expect("session count"),
        2
    );
    let s_chunk = session
        .fetch_pk_chunk(parents, None, 10)
        .await
        .expect("session chunk");
    assert_eq!(s_chunk.len(), 2);
    drop(session);

    let branch_dsn = engine.dsn_for_database(&branch_db).expect("branch dsn");
    let (_idle_client, idle_conn) = tokio_postgres::connect(&branch_dsn, NoTls)
        .await
        .expect("open idle blocker");
    tokio::spawn(async move {
        let _ = idle_conn.await;
    });

    let quiesce_snap_db = format!("snapdb_it_qsnap_{suffix}");
    let q_receipt = engine
        .create_snapshot_quiesced(&branch_db, &quiesce_snap_db, true)
        .await
        .expect("quiesce snapshot must succeed even with idle blocker");
    assert!(q_receipt.verified);
    let _ = engine.drop_storage(&quiesce_snap_db).await;

    let (_idle_client2, idle_conn2) = tokio_postgres::connect(&branch_dsn, NoTls)
        .await
        .expect("open second idle blocker");
    tokio::spawn(async move {
        let _ = idle_conn2.await;
    });

    engine
        .preserve_target(&branch_db, &rec_db, true)
        .await
        .expect("force preserve must terminate active connections");
    engine
        .swap_from_snapshot(&branch_db, &snap_db, &fs_cap, true)
        .await
        .expect("swap");
    engine.health_check(&branch_db).await.expect("health");

    let _ = engine.drop_storage(&rec_db).await;
    let _ = engine.drop_storage(&branch_db).await;
    let _ = engine.drop_storage(&snap_db).await;
    let _ = engine.drop_storage(&src_db).await;
}

#[tokio::test]
async fn live_postgres_tls_require_connects_and_checks_health() {
    let Ok(tls_url) = std::env::var("SNAPDB_TEST_PG_TLS_URL") else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    let engine = PostgresEngine::new(
        Zeroizing::new(tls_url.clone()),
        dir.path().to_path_buf(),
        None,
        false,
    )
    .expect("tls engine");

    let db_name = snapdb_engine_postgres::extract_database_name(&tls_url).expect("db name");
    engine.health_check(&db_name).await.expect("tls health");
    let session = engine
        .open_read_session(&db_name)
        .await
        .expect("tls read session");
    let _ = session.introspect_schema().await.expect("tls introspect");
}
