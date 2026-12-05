//! Real-PostgreSQL integration test suite for `queryn-driver-postgres`.
//!
//! Gated by the `DATABASE_URL` environment variable (e.g.
//! `DATABASE_URL=postgres://postgres:queryn_test_pw@localhost:5432/queryn_test`).
//! When `DATABASE_URL` is unset, each test returns early so `cargo test --workspace`
//! remains green without a running PostgreSQL instance.

use std::sync::Arc;
use std::time::{Duration, Instant};

use queryn_core::{CellValue, ObjectKind, QueryEvent, parse_connection_string};
use queryn_driver_postgres::PgConnection;

async fn connect_from_env() -> Option<Arc<PgConnection>> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let (cfg, pw) = parse_connection_string(&url).expect("valid DATABASE_URL");
    let conn = queryn_driver_postgres::connect(&cfg, pw.as_ref())
        .await
        .expect("connect to Postgres");
    Some(Arc::new(conn))
}

#[tokio::test]
async fn connect_and_introspect_pg_catalog() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    pg.ping().await.expect("ping should succeed");
    let dbs = pg.list_databases().await.expect("list_databases");
    assert!(!dbs.is_empty());

    let schemas = pg.list_schemas().await.expect("list_schemas");
    assert!(schemas.iter().any(|s| s.name == "public"));

    let tbl = format!("queryn_it_introspect_{}", uuid::Uuid::new_v4().simple());
    pg.client()
        .batch_execute(&format!(
            "CREATE TABLE public.\"{tbl}\" (\
                id BIGSERIAL PRIMARY KEY, \
                label TEXT NOT NULL DEFAULT 'hi'\
            ); \
            CREATE INDEX \"idx_{tbl}_label\" ON public.\"{tbl}\" (label);"
        ))
        .await
        .expect("create test table");

    let tables = pg
        .list_objects("public", ObjectKind::Table)
        .await
        .expect("list_objects");
    assert!(tables.iter().any(|o| o.name == tbl));

    let cols = pg.list_columns("public", &tbl).await.expect("list_columns");
    assert_eq!(cols.len(), 2);
    assert!(cols[0].is_primary_key);
    assert_eq!(cols[1].name, "label");
    assert!(!cols[1].is_nullable);
    assert!(cols[1].default_value.is_some());

    let idxs = pg.list_indexes("public", &tbl).await.expect("list_indexes");
    assert!(idxs.iter().any(|i| i.name == format!("idx_{tbl}_label")));

    let cons = pg
        .list_constraints("public", &tbl)
        .await
        .expect("list_constraints");
    assert!(cons.iter().any(|c| c.kind == "PRIMARY KEY"));

    pg.client()
        .batch_execute(&format!("DROP TABLE public.\"{tbl}\";"))
        .await
        .expect("cleanup test table");
}

#[tokio::test]
async fn decodes_all_postgres_types_without_null_coercion() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    let enum_name = format!("queryn_status_{}", uuid::Uuid::new_v4().simple());
    pg.client()
        .batch_execute(&format!(
            "CREATE TYPE public.\"{enum_name}\" AS ENUM ('active', 'archived');"
        ))
        .await
        .expect("create enum");

    let sql = format!(
        "SELECT \
            NULL::text AS real_null, \
            ''::text AS empty_str, \
            '123456789012345678901234567890.1234567890'::numeric(40,10) AS big_num, \
            'NaN'::numeric AS num_nan, \
            'Infinity'::numeric AS num_inf, \
            '-Infinity'::numeric AS num_ninf, \
            '14:30:05.5+07:00'::timetz AS col_timetz, \
            '1 year 2 mons 3 days 04:05:06'::interval AS col_interval, \
            '-123.45'::money AS col_money, \
            '192.168.1.10'::inet AS col_inet, \
            '10.0.0.0/8'::cidr AS col_cidr, \
            'active'::public.\"{enum_name}\" AS col_enum, \
            int4range(1, 10) AS col_range, \
            ARRAY['550e8400-e29b-41d4-a716-446655440000'::uuid, NULL] AS arr_uuid, \
            ARRAY['123456789012345678901234567890.12'::numeric, 'NaN'::numeric] AS arr_num, \
            ARRAY[1::int2, 2::int2] AS arr_int2, \
            ARRAY[1.5::float4, 2.5::float4] AS arr_float4, \
            ARRAY['{{\"a\":1}}'::jsonb] AS arr_jsonb, \
            E'\\\\xDEADBEEF'::bytea AS col_bytea, \
            point(1, 2) AS col_unknown"
    );

    let mut rx = pg.execute_streaming(sql, 10);
    let mut rows = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Rows(batch) => rows.extend(batch),
            QueryEvent::Error(e) => panic!("query failed: {e}"),
            QueryEvent::Completed(_) => break,
            QueryEvent::Columns(_) => {}
        }
    }

    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r[0], CellValue::Null);
    assert_eq!(r[1], CellValue::Text(String::new()));
    assert_eq!(
        r[2],
        CellValue::Numeric("123456789012345678901234567890.1234567890".into())
    );
    assert_eq!(r[3], CellValue::Numeric("NaN".into()));
    assert_eq!(r[4], CellValue::Numeric("Infinity".into()));
    assert_eq!(r[5], CellValue::Numeric("-Infinity".into()));
    assert!(r[6].display_text().starts_with("14:30:05.5"));
    assert_eq!(r[7].display_text(), "1 year 2 mons 3 days 04:05:06");
    assert_eq!(r[8].display_text(), "-$123.45");
    assert_eq!(r[9].display_text(), "192.168.1.10");
    assert_eq!(r[10].display_text(), "10.0.0.0/8");
    assert_eq!(r[11].display_text(), "active");
    assert_eq!(r[12].display_text(), "[1,10)");
    assert_eq!(
        r[13].display_text(),
        "{550e8400-e29b-41d4-a716-446655440000, NULL}"
    );
    assert_eq!(
        r[14].display_text(),
        "{123456789012345678901234567890.12, NaN}"
    );
    assert_eq!(r[15].display_text(), "{1, 2}");
    assert_eq!(r[16].display_text(), "{1.5, 2.5}");
    assert_eq!(r[17].display_text(), "{{\"a\":1}}");
    assert_eq!(r[18], CellValue::Bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    // Unknown type (point) must NOT become NULL and must NOT become CellValue::Bytes (raw hex).
    assert!(!matches!(r[19], CellValue::Null | CellValue::Bytes(_)));

    let _ = pg
        .client()
        .batch_execute(&format!("DROP TYPE public.\"{enum_name}\";"))
        .await;
}

#[tokio::test]
async fn cancel_pg_sleep_within_1_5_seconds() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    let mut rx = pg.execute_streaming("SELECT pg_sleep(60)".into(), 100);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let cancel_start = Instant::now();
    pg.cancel_query().await.expect("cancel_query");

    let mut saw_error = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Error(msg) => {
                assert!(
                    msg.contains("57014") || msg.to_lowercase().contains("cancel"),
                    "unexpected error after cancel: {msg}"
                );
                saw_error = true;
                break;
            }
            QueryEvent::Completed(_) => break,
            _ => {}
        }
    }

    let elapsed = cancel_start.elapsed();
    assert!(saw_error, "expected query cancellation error");
    assert!(
        elapsed < Duration::from_millis(1500),
        "cancel took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn streaming_limit_and_100k_csv_json_export() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    // Streaming with row limit stops at 1000 and sets has_more = true.
    let mut rx = pg.execute_streaming(
        "SELECT g AS id FROM generate_series(1, 5000) g".into(),
        1000,
    );
    let mut loaded = 0usize;
    let mut has_more = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            QueryEvent::Rows(batch) => loaded += batch.len(),
            QueryEvent::Completed(sum) => {
                has_more = sum.has_more;
                break;
            }
            QueryEvent::Error(e) => panic!("streaming query failed: {e}"),
            QueryEvent::Columns(_) => {}
        }
    }
    assert_eq!(loaded, 1000);
    assert!(has_more);

    // 100k-row streaming CSV & JSON export.
    let dir = std::env::temp_dir();
    let csv_path = dir.join(format!("queryn_100k_{}.csv", uuid::Uuid::new_v4()));
    let json_path = dir.join(format!("queryn_100k_{}.json", uuid::Uuid::new_v4()));

    let sql = "SELECT g AS id, 'row-' || g::text AS label FROM generate_series(1, 100000) g";
    let csv_count = pg
        .export_query_to_csv(sql, &csv_path)
        .await
        .expect("export 100k CSV");
    assert_eq!(csv_count, 100_000);

    let json_count = pg
        .export_query_to_json(sql, &json_path)
        .await
        .expect("export 100k JSON");
    assert_eq!(json_count, 100_000);

    let _ = std::fs::remove_file(&csv_path);
    let _ = std::fs::remove_file(&json_path);
}

#[tokio::test]
async fn generated_ddl_create_truncate_drop() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    let tbl = format!("queryn_it_ddl_{}", uuid::Uuid::new_v4().simple());
    pg.client()
        .batch_execute(&format!(
            "CREATE TABLE public.\"{tbl}\" (\
                \"id\" BIGSERIAL NOT NULL, \
                \"name\" TEXT NOT NULL, \
                PRIMARY KEY (\"id\")\
            );"
        ))
        .await
        .expect("CREATE TABLE");

    pg.client()
        .batch_execute(&format!(
            "INSERT INTO public.\"{tbl}\" (\"name\") VALUES ('a'), ('b');"
        ))
        .await
        .expect("INSERT");

    pg.client()
        .batch_execute(&format!("TRUNCATE TABLE public.\"{tbl}\";"))
        .await
        .expect("TRUNCATE TABLE");

    let count: i64 = pg
        .client()
        .query_one(&format!("SELECT COUNT(*) FROM public.\"{tbl}\""), &[])
        .await
        .expect("COUNT")
        .get(0);
    assert_eq!(count, 0);

    pg.client()
        .batch_execute(&format!("DROP TABLE public.\"{tbl}\";"))
        .await
        .expect("DROP TABLE");
}

#[tokio::test]
async fn sslmode_prefer_connects_and_surfaces_auth_error() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let (mut cfg, pw) = parse_connection_string(&url).expect("valid DATABASE_URL");
    cfg.ssl_mode = queryn_core::SslMode::Prefer;

    // Valid credentials with SslMode::Prefer must succeed even against non-TLS Postgres.
    let conn = queryn_driver_postgres::connect(&cfg, pw.as_ref())
        .await
        .expect("prefer should connect");
    conn.ping().await.expect("ping");

    // Wrong password must fail cleanly with authentication error.
    let bad_pw = queryn_core::SecretPassword::new("definitely_wrong_password_12345");
    let err = queryn_driver_postgres::connect(&cfg, Some(&bad_pw))
        .await
        .err()
        .expect("wrong password must fail");
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("password") || msg.contains("28p01") || msg.contains("auth"),
        "expected auth error, got: {msg}"
    );
}

#[tokio::test]
async fn staged_mutations_commit_atomically_with_complex_types() {
    let Some(pg) = connect_from_env().await else {
        return;
    };
    use queryn_driver_postgres::mutate::{StagedMutation, TypedParam};

    let tbl = format!("queryn_it_stage_{}", uuid::Uuid::new_v4().simple());
    pg.client()
        .batch_execute(&format!(
            "CREATE TABLE public.\"{tbl}\" (\
                id INT PRIMARY KEY, \
                amount NUMERIC(30, 6), \
                meta JSONB, \
                tags TEXT[], \
                raw BYTEA\
            ); \
            INSERT INTO public.\"{tbl}\" VALUES \
                (1, 10.5, '{{\"v\":1}}', ARRAY['a'], E'\\\\x01'), \
                (2, 20.0, '{{\"v\":2}}', ARRAY['b'], E'\\\\x02');"
        ))
        .await
        .expect("setup table");

    let mutations = vec![
        StagedMutation::Update {
            schema: "public".into(),
            table: tbl.clone(),
            assignments: vec![
                (
                    "amount".into(),
                    TypedParam {
                        value: Some("99999999999999999999.123456".into()),
                        pg_type: "numeric".into(),
                    },
                ),
                (
                    "meta".into(),
                    TypedParam {
                        value: Some("{\"updated\":true}".into()),
                        pg_type: "jsonb".into(),
                    },
                ),
                (
                    "tags".into(),
                    TypedParam {
                        value: Some("{x,y}".into()),
                        pg_type: "_text".into(),
                    },
                ),
                (
                    "raw".into(),
                    TypedParam {
                        value: Some("\\xdeadbeef".into()),
                        pg_type: "bytea".into(),
                    },
                ),
            ],
            predicates: vec![(
                "id".into(),
                TypedParam {
                    value: Some("1".into()),
                    pg_type: "int4".into(),
                },
            )],
        },
        StagedMutation::Delete {
            schema: "public".into(),
            table: tbl.clone(),
            predicates: vec![(
                "id".into(),
                TypedParam {
                    value: Some("2".into()),
                    pg_type: "int4".into(),
                },
            )],
        },
        StagedMutation::Insert {
            schema: "public".into(),
            table: tbl.clone(),
            columns: vec![
                (
                    "id".into(),
                    TypedParam {
                        value: Some("3".into()),
                        pg_type: "int4".into(),
                    },
                ),
                (
                    "amount".into(),
                    TypedParam {
                        value: Some("42.000000".into()),
                        pg_type: "numeric".into(),
                    },
                ),
            ],
        },
    ];

    let committed = pg
        .commit_staged_mutations(&mutations)
        .await
        .expect("commit staged batch");
    assert_eq!(committed, 3);

    let count: i64 = pg
        .client()
        .query_one(&format!("SELECT COUNT(*) FROM public.\"{tbl}\""), &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(count, 2);

    let _ = pg
        .client()
        .batch_execute(&format!("DROP TABLE public.\"{tbl}\";"))
        .await;
}

#[tokio::test]
async fn pure_rust_sql_dump_fallback_roundtrips_into_empty_database() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let src_db = format!("queryn_dump_src_{suffix}");
    let dst_db = format!("queryn_dump_dst_{suffix}");

    pg.client()
        .batch_execute(&format!("CREATE DATABASE \"{src_db}\";"))
        .await
        .expect("create src db");
    pg.client()
        .batch_execute(&format!("CREATE DATABASE \"{dst_db}\";"))
        .await
        .expect("create dst db");

    // Populate source DB with parent + child FK tables, index, and rows.
    let src_conn = pg.connect_database(&src_db).await.expect("connect src db");
    src_conn
        .client()
        .batch_execute(
            "CREATE TABLE public.parents (\
                id BIGSERIAL PRIMARY KEY, \
                name TEXT NOT NULL\
            ); \
            CREATE TABLE public.children (\
                id BIGSERIAL PRIMARY KEY, \
                parent_id BIGINT NOT NULL REFERENCES public.parents(id), \
                note TEXT\
            ); \
            CREATE INDEX idx_children_parent ON public.children (parent_id); \
            INSERT INTO public.parents (name) VALUES ('p1'), ('p2'); \
            INSERT INTO public.children (parent_id, note) VALUES (1, 'c1'), (1, 'c2'), (2, 'c3');",
        )
        .await
        .expect("seed src db");
    drop(src_conn);

    // Dump using the pure-Rust SQL fallback.
    let dump_path = std::env::temp_dir().join(format!("queryn_fallback_{suffix}.sql"));
    let report = pg
        .dump_database_sql_fallback(&src_db, &dump_path)
        .await
        .expect("fallback dump");
    assert_eq!(report.tables, 2);
    assert_eq!(report.rows, 5);
    assert!(report.indexes >= 1);

    // Restore the dumped SQL into the empty destination database.
    let dump_sql = std::fs::read_to_string(&dump_path).expect("read dump file");
    let dst_conn = pg.connect_database(&dst_db).await.expect("connect dst db");
    dst_conn
        .client()
        .batch_execute(&dump_sql)
        .await
        .expect("restore fallback sql into empty db");

    let parent_count: i64 = dst_conn
        .client()
        .query_one("SELECT COUNT(*) FROM public.parents", &[])
        .await
        .expect("count parents")
        .get(0);
    let child_count: i64 = dst_conn
        .client()
        .query_one("SELECT COUNT(*) FROM public.children", &[])
        .await
        .expect("count children")
        .get(0);
    assert_eq!(parent_count, 2);
    assert_eq!(child_count, 3);
    drop(dst_conn);

    let _ = std::fs::remove_file(&dump_path);
    let _ = pg
        .client()
        .batch_execute(&format!("DROP DATABASE \"{src_db}\" WITH (FORCE);"))
        .await;
    let _ = pg
        .client()
        .batch_execute(&format!("DROP DATABASE \"{dst_db}\" WITH (FORCE);"))
        .await;
}

#[tokio::test]
async fn explain_analyze_returns_parsed_plan_tree() {
    let Some(pg) = connect_from_env().await else {
        return;
    };

    let plan = pg
        .explain_query("SELECT generate_series(1, 50) AS n", true)
        .await
        .expect("explain analyze");
    assert!(plan.planning_time_ms.is_some());
    assert!(plan.execution_time_ms.is_some());
    assert!(!plan.root.node_type.is_empty());
    assert_eq!(plan.root.actual_rows, Some(50.0));
}
