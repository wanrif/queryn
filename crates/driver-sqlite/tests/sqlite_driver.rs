//! Cross-platform SQLite driver tests (run on Windows, macOS, and Linux in CI
//! without requiring any external database server or OS keychain).

use std::sync::Arc;
use std::time::{Duration, Instant};

use queryn_core::{
    CellValue, ConnectionConfig, Driver, ObjectKind, QueryEvent, StagedMutation, TypedParam,
};
use queryn_driver_sqlite::SqliteDriver;

fn temp_db_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "queryn_sqlite_test_{label}_{}.db",
        uuid::Uuid::new_v4().simple()
    ))
}

#[tokio::test]
async fn introspects_tables_strict_without_rowid_views_indexes_fks_erd_and_ddl() {
    let db_path = temp_db_path("introspect");
    let cfg = ConnectionConfig::new_sqlite(
        "Introspect Test",
        db_path.to_string_lossy().to_string(),
        false,
        true,
    );
    let conn = SqliteDriver.connect(&cfg, None).await.expect("connect");

    conn.execute_batch(
        "
        CREATE TABLE users (
            id INTEGER PRIMARY KEY,
            email TEXT NOT NULL UNIQUE,
            name TEXT DEFAULT 'anon'
        ) STRICT;
        CREATE TABLE kv (
            k TEXT PRIMARY KEY,
            v BLOB
        ) WITHOUT ROWID;
        CREATE TABLE orders (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id),
            total REAL
        );
        CREATE INDEX idx_orders_user ON orders(user_id);
        CREATE VIEW active_orders AS SELECT id, user_id, total FROM orders WHERE total > 0;
        CREATE TRIGGER trg_orders_after_insert AFTER INSERT ON orders BEGIN SELECT 1; END;
        ",
    )
    .await
    .expect("setup schema");

    let schemas = conn.list_schemas().await.expect("list_schemas");
    assert!(schemas.iter().any(|s| s.name == "main"));

    let tables = conn
        .list_objects("main", ObjectKind::Table)
        .await
        .expect("list tables");
    let kv = tables.iter().find(|t| t.name == "kv").expect("kv table");
    assert!(
        kv.signature
            .as_deref()
            .is_some_and(|s| s.contains("WITHOUT ROWID"))
    );
    let users = tables
        .iter()
        .find(|t| t.name == "users")
        .expect("users table");
    assert!(
        users
            .signature
            .as_deref()
            .is_some_and(|s| s.contains("STRICT"))
    );

    let views = conn
        .list_objects("main", ObjectKind::View)
        .await
        .expect("list views");
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].name, "active_orders");

    let order_cols = conn
        .list_columns("main", "orders")
        .await
        .expect("list columns");
    let uid_col = order_cols
        .iter()
        .find(|c| c.name == "user_id")
        .expect("user_id col");
    assert!(uid_col.is_foreign_key);
    assert_eq!(uid_col.foreign_target.as_deref(), Some("users.id"));

    let idxs = conn
        .list_indexes("main", "orders")
        .await
        .expect("list indexes");
    assert!(idxs.iter().any(|i| i.name == "idx_orders_user"));

    let erd = conn
        .build_erd_graph("main", Some("orders"))
        .await
        .expect("build erd");
    assert_eq!(erd.edges.len(), 1);
    assert_eq!(erd.edges[0].from_table, "orders");
    assert_eq!(erd.edges[0].to_table, "users");

    let ddl = conn
        .get_object_ddl("table", "main", "orders")
        .await
        .expect("get_object_ddl");
    assert!(ddl.contains("CREATE TABLE orders"));
    assert!(ddl.contains("idx_orders_user"));
    assert!(ddl.contains("trg_orders_after_insert"));

    drop(conn);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn decodes_all_storage_classes_including_blobs_and_mixed_types() {
    let cfg = ConnectionConfig::new_sqlite("Memory Types", ":memory:", false, true);
    let conn = SqliteDriver.connect(&cfg, None).await.expect("connect");

    conn.execute_batch(
        "
        CREATE TABLE mixed (id INTEGER PRIMARY KEY, val WEIRD_CUSTOM_TYPE);
        INSERT INTO mixed VALUES (1, NULL);
        INSERT INTO mixed VALUES (2, 42);
        INSERT INTO mixed VALUES (3, 3.125);
        INSERT INTO mixed VALUES (4, 'hello');
        INSERT INTO mixed VALUES (5, X'DEADBEEF');
        ",
    )
    .await
    .expect("seed mixed");

    let mut rx =
        Arc::clone(&conn).execute_streaming("SELECT id, val FROM mixed ORDER BY id".into(), 100);
    let mut cols = Vec::new();
    let mut rows = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Columns(c) => cols = c,
            QueryEvent::Rows(b) => rows.extend(b),
            QueryEvent::Completed(_) => break,
            QueryEvent::Error(e) => panic!("unexpected error: {e}"),
        }
    }

    assert_eq!(cols[1].type_name, "WEIRD_CUSTOM_TYPE");
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0][1], CellValue::Null);
    assert_eq!(rows[1][1], CellValue::Int(42));
    assert_eq!(rows[2][1], CellValue::Float(3.125));
    assert_eq!(rows[3][1], CellValue::Text("hello".into()));
    assert_eq!(rows[4][1], CellValue::Bytes(vec![0xde, 0xad, 0xbe, 0xef]));
}

#[tokio::test]
async fn streaming_respects_row_limit_and_interrupt_cancels_long_query() {
    let cfg = ConnectionConfig::new_sqlite("Stream & Cancel", ":memory:", false, true);
    let conn = SqliteDriver.connect(&cfg, None).await.expect("connect");

    // 1. Streaming row limit
    let mut rx = Arc::clone(&conn).execute_streaming(
        "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt WHERE x < 500) SELECT x FROM cnt".into(),
        100,
    );
    let mut loaded = 0usize;
    let mut has_more = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Rows(b) => loaded += b.len(),
            QueryEvent::Completed(s) => {
                has_more = s.has_more;
                break;
            }
            QueryEvent::Error(e) => panic!("unexpected error: {e}"),
            _ => {}
        }
    }
    assert_eq!(loaded, 100);
    assert!(has_more);

    // 2. Interrupt-based cancellation on a heavy recursive query
    let cancel_handle = conn.cancel_handle().expect("sqlite cancel handle");
    let mut long_rx = Arc::clone(&conn).execute_streaming(
        "WITH RECURSIVE inf(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM inf WHERE x < 50000000) SELECT SUM(x) FROM inf".into(),
        100,
    );

    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(60)).await;
    cancel_handle.cancel().await.expect("send interrupt");

    let mut got_error = false;
    while let Some(ev) = long_rx.recv().await {
        if matches!(ev, QueryEvent::Error(_)) {
            got_error = true;
            break;
        }
    }
    assert!(got_error, "expected interrupt error from cancelled query");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel took too long: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn staged_edits_with_pk_and_rowid_and_atomic_rollback() {
    let cfg = ConnectionConfig::new_sqlite("Staged Edits", ":memory:", false, true);
    let conn = SqliteDriver.connect(&cfg, None).await.expect("connect");

    conn.execute_batch(
        "
        CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, raw BLOB);
        INSERT INTO items VALUES (1, 'alpha', X'0102');
        INSERT INTO items VALUES (2, 'beta', NULL);
        CREATE TABLE notes (body TEXT);
        INSERT INTO notes VALUES ('first');
        ",
    )
    .await
    .expect("setup tables");

    let committed = conn
        .commit_staged_mutations(&[
            StagedMutation::Update {
                schema: "main".into(),
                table: "items".into(),
                assignments: vec![
                    (
                        "name".into(),
                        TypedParam {
                            value: Some("alpha-updated".into()),
                            pg_type: "TEXT".into(),
                        },
                    ),
                    (
                        "raw".into(),
                        TypedParam {
                            value: Some("\\xdeadbeef".into()),
                            pg_type: "BLOB".into(),
                        },
                    ),
                ],
                predicates: vec![(
                    "id".into(),
                    TypedParam {
                        value: Some("1".into()),
                        pg_type: "INTEGER".into(),
                    },
                )],
            },
            StagedMutation::Delete {
                schema: "main".into(),
                table: "items".into(),
                predicates: vec![(
                    "id".into(),
                    TypedParam {
                        value: Some("2".into()),
                        pg_type: "INTEGER".into(),
                    },
                )],
            },
            StagedMutation::Insert {
                schema: "main".into(),
                table: "items".into(),
                columns: vec![
                    (
                        "id".into(),
                        TypedParam {
                            value: Some("3".into()),
                            pg_type: "INTEGER".into(),
                        },
                    ),
                    (
                        "name".into(),
                        TypedParam {
                            value: Some("gamma".into()),
                            pg_type: "TEXT".into(),
                        },
                    ),
                ],
            },
            // Rowid-based edit on a table without a primary key
            StagedMutation::Update {
                schema: "main".into(),
                table: "notes".into(),
                assignments: vec![(
                    "body".into(),
                    TypedParam {
                        value: Some("updated-via-rowid".into()),
                        pg_type: "TEXT".into(),
                    },
                )],
                predicates: vec![(
                    "rowid".into(),
                    TypedParam {
                        value: Some("1".into()),
                        pg_type: "INTEGER".into(),
                    },
                )],
            },
        ])
        .await
        .expect("commit staged");
    assert_eq!(committed, 4);

    // Verify rollback when a later mutation fails (NOT NULL violation)
    let err = conn
        .commit_staged_mutations(&[
            StagedMutation::Insert {
                schema: "main".into(),
                table: "items".into(),
                columns: vec![
                    (
                        "id".into(),
                        TypedParam {
                            value: Some("99".into()),
                            pg_type: "INTEGER".into(),
                        },
                    ),
                    (
                        "name".into(),
                        TypedParam {
                            value: Some("should-rollback".into()),
                            pg_type: "TEXT".into(),
                        },
                    ),
                ],
            },
            StagedMutation::Insert {
                schema: "main".into(),
                table: "items".into(),
                columns: vec![
                    (
                        "id".into(),
                        TypedParam {
                            value: Some("100".into()),
                            pg_type: "INTEGER".into(),
                        },
                    ),
                    (
                        "name".into(),
                        TypedParam {
                            value: None,
                            pg_type: "TEXT".into(),
                        },
                    ),
                ],
            },
        ])
        .await;
    assert!(err.is_err());

    // Confirm row 99 was rolled back
    let mut rx =
        Arc::clone(&conn).execute_streaming("SELECT COUNT(*) FROM items WHERE id = 99".into(), 10);
    let mut count = -1i64;
    while let Some(ev) = rx.recv().await {
        if let QueryEvent::Rows(b) = ev
            && let CellValue::Int(n) = b[0][0]
        {
            count = n;
        }
    }
    assert_eq!(count, 0);
}

#[tokio::test]
async fn ddl_export_backup_explain_and_read_only_mode() {
    let db_path = temp_db_path("ddl_export");
    let cfg = ConnectionConfig::new_sqlite(
        "DDL & Export",
        db_path.to_string_lossy().to_string(),
        false,
        true,
    );
    let conn = SqliteDriver.connect(&cfg, None).await.expect("connect");
    let d = conn.dialect();

    conn.execute_ddl_script(&[
        "CREATE TABLE products (id INTEGER PRIMARY KEY, title TEXT NOT NULL);".into(),
        d.ddl_add_column("main", "products", "price", "REAL", false, Some("0.0")),
        d.ddl_rename_column("main", "products", "title", "name"),
        d.ddl_create_index(
            "main",
            "products",
            "idx_products_name",
            &["name".into()],
            false,
            false,
            None,
            None,
        ),
    ])
    .await
    .expect("ddl script");

    conn.execute_batch(
        "INSERT INTO products (id, name, price) VALUES (1, 'Widget', 9.99), (2, 'Gadget', 19.5);",
    )
    .await
    .expect("insert rows");

    // EXPLAIN QUERY PLAN
    let plan = conn
        .explain_query("SELECT * FROM products WHERE name = 'Widget'", false)
        .await
        .expect("explain");
    assert!(!plan.root.node_type.is_empty());

    // CSV & JSON export
    let csv_path = std::env::temp_dir().join(format!(
        "queryn_sqlite_export_{}.csv",
        uuid::Uuid::new_v4().simple()
    ));
    let json_path = std::env::temp_dir().join(format!(
        "queryn_sqlite_export_{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    assert_eq!(
        conn.export_query_to_csv("SELECT * FROM products ORDER BY id", &csv_path)
            .await
            .expect("csv"),
        2
    );
    assert_eq!(
        conn.export_query_to_json("SELECT * FROM products ORDER BY id", &json_path)
            .await
            .expect("json"),
        2
    );

    // VACUUM INTO backup (.db) and SQL dump backup (.sql)
    let vac_path = temp_db_path("vacuum_backup");
    let sql_path = std::env::temp_dir().join(format!(
        "queryn_sqlite_backup_{}.sql",
        uuid::Uuid::new_v4().simple()
    ));
    assert!(
        conn.backup_database("main", &vac_path, None)
            .await
            .expect("vacuum backup")
            .is_none()
    );
    assert!(vac_path.exists());
    let report = conn
        .backup_database("main", &sql_path, None)
        .await
        .expect("sql dump")
        .expect("fallback report");
    assert_eq!(report.tables, 1);
    assert_eq!(report.rows, 2);

    // Read-only open mode rejects writes
    let ro_cfg = ConnectionConfig::new_sqlite(
        "Read Only",
        db_path.to_string_lossy().to_string(),
        true,
        false,
    );
    let ro_conn = SqliteDriver
        .connect(&ro_cfg, None)
        .await
        .expect("ro connect");
    assert!(
        ro_conn
            .execute_batch("INSERT INTO products (id, name, price) VALUES (3, 'Fail', 1.0);")
            .await
            .is_err()
    );

    drop(ro_conn);
    drop(conn);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(&vac_path);
    let _ = std::fs::remove_file(&csv_path);
    let _ = std::fs::remove_file(&json_path);
    let _ = std::fs::remove_file(&sql_path);
}
