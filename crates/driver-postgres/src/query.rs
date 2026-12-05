use std::sync::Arc;
use std::time::Instant;

use futures_util::TryStreamExt as _;
use futures_util::pin_mut;
use queryn_core::{CellValue, ColumnInfo, QueryEvent, QuerySummary};
use tokio::sync::mpsc;
use tokio_postgres::SimpleQueryMessage;

use crate::types::row_to_cells;
use crate::{PgConnection, format_pg_error};

const STREAM_BATCH_SIZE: usize = 200;

impl PgConnection {
    /// Execute SQL and stream results incrementally over a bounded mpsc channel.
    ///
    /// Stops after `row_limit` rows (setting `has_more = true` if additional rows exist)
    /// so very large result sets never blow up memory.
    pub fn execute_streaming(
        self: &Arc<Self>,
        sql: String,
        row_limit: usize,
    ) -> mpsc::Receiver<QueryEvent> {
        let (tx, rx) = mpsc::channel(32);
        let conn = Arc::clone(self);

        tokio::spawn(async move {
            let started = Instant::now();
            match conn.client().prepare(&sql).await {
                Ok(stmt) => {
                    let cols: Vec<ColumnInfo> = stmt
                        .columns()
                        .iter()
                        .map(|c| ColumnInfo {
                            name: c.name().to_string(),
                            type_name: c.type_().name().to_string(),
                        })
                        .collect();

                    if cols.is_empty() {
                        // Non-returning statement (INSERT/UPDATE/DELETE/DDL).
                        match conn.client().execute(&stmt, &[]).await {
                            Ok(affected) => {
                                let _ = tx
                                    .send(QueryEvent::Completed(QuerySummary {
                                        rows_loaded: 0,
                                        rows_affected: Some(affected),
                                        has_more: false,
                                        duration: started.elapsed(),
                                        command_tag: Some(format!("{affected} row(s) affected")),
                                    }))
                                    .await;
                            }
                            Err(err) => {
                                let _ = tx.send(QueryEvent::Error(format_pg_error(&err))).await;
                            }
                        }
                        return;
                    }

                    if tx.send(QueryEvent::Columns(cols)).await.is_err() {
                        return;
                    }

                    let empty_params: [&(dyn tokio_postgres::types::ToSql + Sync); 0] = [];
                    match conn.client().query_raw(&stmt, empty_params).await {
                        Ok(stream) => {
                            pin_mut!(stream);
                            let mut batch: Vec<Vec<CellValue>> =
                                Vec::with_capacity(STREAM_BATCH_SIZE);
                            let mut total_loaded = 0usize;
                            let mut has_more = false;

                            loop {
                                match stream.try_next().await {
                                    Ok(Some(row)) => {
                                        if total_loaded >= row_limit {
                                            has_more = true;
                                            break;
                                        }
                                        batch.push(row_to_cells(&row));
                                        total_loaded += 1;
                                        if batch.len() >= STREAM_BATCH_SIZE {
                                            let to_send = std::mem::replace(
                                                &mut batch,
                                                Vec::with_capacity(STREAM_BATCH_SIZE),
                                            );
                                            if tx.send(QueryEvent::Rows(to_send)).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                    Ok(None) => break,
                                    Err(err) => {
                                        if !batch.is_empty() {
                                            let _ = tx.send(QueryEvent::Rows(batch)).await;
                                        }
                                        let _ =
                                            tx.send(QueryEvent::Error(format_pg_error(&err))).await;
                                        return;
                                    }
                                }
                            }

                            if !batch.is_empty() && tx.send(QueryEvent::Rows(batch)).await.is_err()
                            {
                                return;
                            }

                            let _ = tx
                                .send(QueryEvent::Completed(QuerySummary {
                                    rows_loaded: total_loaded,
                                    rows_affected: None,
                                    has_more,
                                    duration: started.elapsed(),
                                    command_tag: None,
                                }))
                                .await;
                        }
                        Err(err) => {
                            let _ = tx.send(QueryEvent::Error(format_pg_error(&err))).await;
                        }
                    }
                }
                Err(prepare_err) => {
                    // Multi-statement scripts cannot be prepared via extended protocol;
                    // fall back to simple_query when appropriate.
                    if let Some(db_err) = prepare_err.as_db_error()
                        && db_err.code().code() == "42601"
                        && sql.contains(';')
                    {
                        run_simple_query(&conn, &sql, row_limit, started, &tx).await;
                        return;
                    }
                    let _ = tx
                        .send(QueryEvent::Error(format_pg_error(&prepare_err)))
                        .await;
                }
            }
        });

        rx
    }
}

async fn run_simple_query(
    conn: &PgConnection,
    sql: &str,
    row_limit: usize,
    started: Instant,
    tx: &mpsc::Sender<QueryEvent>,
) {
    match conn.client().simple_query(sql).await {
        Ok(messages) => {
            let mut cols_sent = false;
            let mut rows_out = Vec::new();
            let mut total_affected = 0u64;
            let mut has_more = false;

            for msg in messages {
                match msg {
                    SimpleQueryMessage::Row(row) => {
                        if !cols_sent {
                            let cols = row
                                .columns()
                                .iter()
                                .map(|c| ColumnInfo {
                                    name: c.name().to_string(),
                                    type_name: "text".into(),
                                })
                                .collect();
                            if tx.send(QueryEvent::Columns(cols)).await.is_err() {
                                return;
                            }
                            cols_sent = true;
                        }
                        if rows_out.len() >= row_limit {
                            has_more = true;
                            continue;
                        }
                        let mut cells = Vec::with_capacity(row.len());
                        for i in 0..row.len() {
                            match row.get(i) {
                                Some(s) => cells.push(CellValue::Text(s.to_string())),
                                None => cells.push(CellValue::Null),
                            }
                        }
                        rows_out.push(cells);
                    }
                    SimpleQueryMessage::CommandComplete(n) => {
                        total_affected += n;
                    }
                    _ => {}
                }
            }

            let count = rows_out.len();
            if !rows_out.is_empty() && tx.send(QueryEvent::Rows(rows_out)).await.is_err() {
                return;
            }
            let _ = tx
                .send(QueryEvent::Completed(QuerySummary {
                    rows_loaded: count,
                    rows_affected: if cols_sent {
                        None
                    } else {
                        Some(total_affected)
                    },
                    has_more,
                    duration: started.elapsed(),
                    command_tag: None,
                }))
                .await;
        }
        Err(err) => {
            let _ = tx.send(QueryEvent::Error(format_pg_error(&err))).await;
        }
    }
}
