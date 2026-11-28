//! Integration tests against real MySQL 8.x (`MYSQL_URL`) and MariaDB (`MARIADB_URL`).
//!
//! Skipped cleanly when the corresponding environment variable is unset so `cargo test --workspace`
//! passes locally without Docker. Executed automatically in GitHub Actions CI on Ubuntu.

use std::sync::Arc;
use std::time::{Duration, Instant};

use queryn_core::{
    CellValue, Driver, ObjectKind, QueryEvent, StagedMutation, TypedParam,
    parse_mysql_connection_string,
};
use queryn_driver_mysql::MySqlDriver;

async fn connect_from_env(var_name: &str) -> Option<(Arc<dyn queryn_core::DbConnection>, String)> {
    let url = std::env::var(var_name).ok()?;
    let (cfg, pw) = parse_mysql_connection_string(&url).expect("parse mysql url");
    let db = cfg.database.clone();
    let conn = MySqlDriver
        .connect(&cfg, pw.as_ref())
        .await
        .expect("connect to mysql/mariadb");
    Some((conn, db))
}

async fn run_full_mysql_suite(var_name: &str, expect_mariadb: bool) {
    let Some((conn, db)) = connect_from_env(var_name).await else {
        eprintln!("Skipping {var_name} integration test ({var_name} not set)");
        return;
    };

    // 1. Version & flavor detection
    let ver = conn.server_version().await.expect("server_version");
    if expect_mariadb {
        assert!(ver.to_ascii_lowercase().contains("mariadb"), "got {ver}");
    } else {
        assert!(ver.to_ascii_lowercase().contains("mysql"), "got {ver}");
    }

    // 2. DDL & introspection
    let tbl = format!("q_test_{}", uuid::Uuid::new_v4().simple());
    conn.execute_ddl_script(&[format!(
        "CREATE TABLE `{tbl}` (
            id INT PRIMARY KEY,
            amount DECIMAL(30,10) NOT NULL,
            flags BIT(8),
            meta JSON,
            status ENUM('open','closed'),
            tags SET('a','b','c'),
            yr YEAR,
            created_on DATE
        ) ENGINE=InnoDB;"
    )])
    .await
    .expect("create table");

    let tables = conn
        .list_objects(&db, ObjectKind::Table)
        .await
        .expect("list tables");
    assert!(tables.iter().any(|t| t.name == tbl));

    let cols = conn.list_columns(&db, &tbl).await.expect("list columns");
    assert!(cols.iter().any(|c| c.name == "id" && c.is_primary_key));

    let ddl = conn
        .get_object_ddl("table", &db, &tbl)
        .await
        .expect("SHOW CREATE TABLE");
    assert!(ddl.contains(&tbl));

    // 3. Staged edits + lossless type decoding
    let committed = conn
        .commit_staged_mutations(&[StagedMutation::Insert {
            schema: db.clone(),
            table: tbl.clone(),
            columns: vec![
                (
                    "id".into(),
                    TypedParam {
                        value: Some("1".into()),
                        pg_type: "int".into(),
                    },
                ),
                (
                    "amount".into(),
                    TypedParam {
                        value: Some("12345678901234567890.1234567890".into()),
                        pg_type: "decimal".into(),
                    },
                ),
                (
                    "meta".into(),
                    TypedParam {
                        value: Some("{\"k\":1}".into()),
                        pg_type: "json".into(),
                    },
                ),
                (
                    "status".into(),
                    TypedParam {
                        value: Some("open".into()),
                        pg_type: "enum".into(),
                    },
                ),
                (
                    "tags".into(),
                    TypedParam {
                        value: Some("a,c".into()),
                        pg_type: "set".into(),
                    },
                ),
                (
                    "yr".into(),
                    TypedParam {
                        value: Some("2026".into()),
                        pg_type: "year".into(),
                    },
                ),
                (
                    "created_on".into(),
                    TypedParam {
                        value: Some("2026-11-22".into()),
                        pg_type: "date".into(),
                    },
                ),
            ],
        }])
        .await
        .expect("staged insert");
    assert_eq!(committed, 1);

    let mut rx = Arc::clone(&conn).execute_streaming(
        format!("SELECT id, amount, status, tags, yr FROM `{tbl}`"),
        100,
    );
    let mut rows = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Rows(b) => rows.extend(b),
            QueryEvent::Completed(_) => break,
            QueryEvent::Error(e) => panic!("query error: {e}"),
            _ => {}
        }
    }
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], CellValue::Int(1));
    assert_eq!(
        rows[0][1],
        CellValue::Numeric("12345678901234567890.1234567890".into())
    );

    // 4. EXPLAIN
    let plan = conn
        .explain_query(&format!("SELECT * FROM `{tbl}`"), false)
        .await
        .expect("explain");
    assert!(!plan.raw_json.is_empty());

    // 5. KILL QUERY cancel on SELECT SLEEP(60)
    let cancel_handle = conn.cancel_handle().expect("cancel handle");
    let mut sleep_rx = Arc::clone(&conn).execute_streaming("SELECT SLEEP(60)".into(), 10);
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(250)).await;
    cancel_handle.cancel().await.expect("KILL QUERY");
    while let Some(ev) = sleep_rx.recv().await {
        if matches!(ev, QueryEvent::Completed(_) | QueryEvent::Error(_)) {
            break;
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "KILL QUERY took too long: {:?}",
        started.elapsed()
    );

    // 6. Export CSV & JSON
    let csv_path = std::env::temp_dir().join(format!("queryn_mysql_{tbl}.csv"));
    let json_path = std::env::temp_dir().join(format!("queryn_mysql_{tbl}.json"));
    assert_eq!(
        conn.export_query_to_csv(&format!("SELECT * FROM `{tbl}`"), &csv_path)
            .await
            .expect("csv"),
        1
    );
    assert_eq!(
        conn.export_query_to_json(&format!("SELECT * FROM `{tbl}`"), &json_path)
            .await
            .expect("json"),
        1
    );

    let _ = std::fs::remove_file(&csv_path);
    let _ = std::fs::remove_file(&json_path);
    let _ = conn.execute_batch(&format!("DROP TABLE `{tbl}`;")).await;
}

#[tokio::test]
async fn mysql_8_integration_suite() {
    run_full_mysql_suite("MYSQL_URL", false).await;
}

#[tokio::test]
async fn mariadb_integration_suite() {
    run_full_mysql_suite("MARIADB_URL", true).await;
}
