//! Schedule and execution listing routes.

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::params;
use serde_json::json;

use super::{Admin, ApiResult, AppRef, ListQuery};
use crate::util::{from_epoch, iso};

pub fn routes() -> Router<AppRef> {
    Router::new().route("/tasks/schedules", get(schedules)).route("/tasks/executions", get(executions))
}

async fn schedules(_: Admin, State(app): State<AppRef>, Query(q): Query<ListQuery>) -> ApiResult {
    let c = app.db.conn();
    let order = if q.active_only { "next_run_at IS NULL, next_run_at, id DESC" } else { "id DESC" };
    let mut stmt = c.prepare(&format!(
        "SELECT id, name, task_type, module, key, status, next_run_at, last_result_status, last_result_summary, blocking_reason
         FROM schedules WHERE (?1 = '' OR module = ?1) AND (?2 = '' OR status = ?2)
           AND (NOT ?3 OR status = 'enabled') ORDER BY {order}"
    ))?;
    let rows = stmt
        .query_map(params![q.module(), q.status(), q.active_only], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "name": r.get::<_, String>(1)?,
                "task_type": r.get::<_, String>(2)?,
                "module": r.get::<_, String>(3)?,
                "business_key": r.get::<_, String>(4)?,
                "status": r.get::<_, String>(5)?,
                "next_run_at": iso(from_epoch(r.get(6)?)),
                "last_result_status": r.get::<_, Option<String>>(7)?,
                "last_result_summary": r.get::<_, Option<String>>(8)?,
                "blocking_reason": r.get::<_, Option<String>>(9)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(rows.into()))
}

async fn executions(_: Admin, State(app): State<AppRef>, Query(q): Query<ListQuery>) -> ApiResult {
    let c = app.db.conn();
    let mut stmt = c.prepare(
        "SELECT id, schedule_id, task_type, module, status, stage, retry_count, scheduled_for, deadline_at, started_at,
                finished_at, retry_at, wait_reason, result_summary, error_message
         FROM executions WHERE (?1 = '' OR module = ?1) AND (?2 = '' OR status = ?2) ORDER BY id DESC LIMIT ?3",
    )?;
    let time = |r: &rusqlite::Row, i| r.get::<_, Option<i64>>(i).map(|v| iso(from_epoch(v)));
    let rows = stmt
        .query_map(params![q.module(), q.status(), q.limit()], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "schedule_id": r.get::<_, i64>(1)?,
                "task_type": r.get::<_, String>(2)?,
                "module": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "stage": r.get::<_, String>(5)?,
                "retry_count": r.get::<_, i64>(6)?,
                "scheduled_for": time(r, 7)?,
                "deadline_at": time(r, 8)?,
                "started_at": time(r, 9)?,
                "finished_at": time(r, 10)?,
                "next_retry_at": time(r, 11)?,
                "wait_reason": r.get::<_, Option<String>>(12)?,
                "result_summary": r.get::<_, Option<String>>(13)?,
                "error_message": r.get::<_, Option<String>>(14)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(rows.into()))
}
