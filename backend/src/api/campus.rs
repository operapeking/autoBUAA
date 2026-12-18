//! 校园事务: classroom, boya, ygdk and td routes.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Admin, ApiError, ApiResult, AppRef};
use crate::buaa::{self, BuaaError, boya, classroom};
use crate::modules::{self, BoyaCache, ClassroomCache, Snapshot};
use crate::scheduler::{TaskType, Trigger, cancel_schedule, upsert_schedule};
use crate::util::{iso, now, now_sh};
use crate::{App, db};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/classroom/courses", get(classroom_courses))
        .route("/classroom/sync", post(classroom_sync))
        .route("/classroom/signin-qr/{id}", get(classroom_qr))
        .route("/classroom/scan-auth", post(scan_auth_start))
        .route("/classroom/scan-auth/{key}", get(scan_auth_poll))
        .route("/classroom/scan-sign/{id}", post(scan_sign))
        .route("/classroom/auto-sign/{id}", post(auto_sign))
        .route("/boya/courses", get(boya_courses))
        .route("/boya/sync", post(boya_sync))
        .route("/boya/reserve/{id}", post(boya_reserve))
        .route("/boya/reserve/{id}/cancel", post(boya_cancel_reservation))
        .route("/boya/select/{id}", post(boya_select))
        .route("/boya/drop/{id}", post(boya_drop))
        .route("/boya/sign/{id}", post(boya_sign))
        .route("/ygdk/overview", get(ygdk_overview))
        .route("/ygdk/sync", post(ygdk_sync))
        .route("/td/overview", get(td_overview))
        .route("/td/sync", post(td_sync))
}

/// Run a manual refresh under the module lock; upstream failures become HTTP 400.
async fn run_sync<T>(app: &App, module: &str, sync: impl Future<Output = buaa::Result<T>>) -> ApiResult<T> {
    let _lock = app.lock(module).await;
    sync.await.map_err(|e| {
        if !matches!(e, BuaaError::Captcha(_)) {
            modules::mark_error(app, module, &e.to_string());
        }
        ApiError::from(e)
    })
}

#[derive(Deserialize)]
struct DateQuery {
    date: Option<String>,
}

async fn classroom_courses(_: Admin, State(app): State<AppRef>, Query(q): Query<DateQuery>) -> ApiResult {
    let date = q.date.unwrap_or_else(|| now_sh().format("%Y%m%d").to_string());
    let cache: ClassroomCache = app.db.get("classroom_courses").unwrap_or_default();
    let mut courses: Vec<_> = if cache.date == date { cache.courses } else { vec![] };
    courses.sort_by(|a, b| a.class_begin_time.cmp(&b.class_begin_time));
    let courses: Vec<Value> = courses
        .iter()
        .map(|c| {
            json!({
                "course_sched_id": c.course_sched_id,
                "course_name": c.course_name,
                "class_begin_time": c.class_begin_time,
                "class_end_time": c.class_end_time,
                "sign_status": c.sign_status,
                "signed": c.signed(),
                "synced_at": iso(cache.synced_at),
            })
        })
        .collect();
    Ok(Json(json!({ "date": date, "courses": courses })))
}

async fn classroom_sync(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let courses = run_sync(&app, "classroom", modules::sync_classroom(&app)).await?;
    Ok(Json(json!({ "ok": true, "count": courses.len() })))
}

async fn classroom_qr(_: Admin, State(app): State<AppRef>, Path(id): Path<String>) -> ApiResult {
    let (qr_url, timestamp) = classroom::sign_qr(&app, app.net(), &id).await?;
    Ok(Json(json!({ "qr_url": qr_url, "timestamp": timestamp })))
}

async fn scan_auth_start(_: Admin) -> ApiResult {
    let (key, png) = classroom::start_scan_auth().await?;
    Ok(Json(json!({ "key": key, "qr_png": png })))
}

#[derive(Deserialize)]
struct PollQuery {
    last_status: Option<String>,
}

async fn scan_auth_poll(_: Admin, Path(key): Path<String>, Query(q): Query<PollQuery>) -> ApiResult {
    let (status, auth_code) = classroom::poll_scan_auth(&key, q.last_status.as_deref()).await?;
    Ok(Json(json!({ "status": status, "auth_code": auth_code })))
}

#[derive(Deserialize)]
struct CodePayload {
    code: String,
}

async fn scan_sign(
    _: Admin,
    State(app): State<AppRef>,
    Path(id): Path<String>,
    Json(p): Json<CodePayload>,
) -> ApiResult {
    let date = now_sh().format("%Y%m%d").to_string();
    let _lock = app.lock("classroom").await;
    let result = classroom::scan_sign(&app, app.net(), &id, Some(&p.code), &date).await?;
    modules::sync_classroom(&app).await?;
    Ok(Json(json!({ "ok": result.success, "already_signed": result.already_signed, "message": result.message })))
}

async fn auto_sign(_: Admin, State(app): State<AppRef>, Path(id): Path<String>) -> ApiResult {
    let date = now_sh().format("%Y%m%d").to_string();
    let _lock = app.lock("classroom").await;
    let result = classroom::auto_sign(&app, app.net(), &id, &date).await?;
    modules::sync_classroom(&app).await?;
    Ok(Json(json!({ "ok": result.success, "already_signed": result.already_signed, "message": result.message })))
}

fn reservation_key(course_id: i64) -> String {
    format!("boya:reserve:{course_id}")
}

async fn boya_courses(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let now = now();
    let (cache, stats, completed, reservations, campus, filter) = {
        let c = app.db.conn();
        let keys = |sql: &str| -> rusqlite::Result<Vec<(String, String)>> {
            c.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        };
        let completed: HashSet<String> = keys(
            "SELECT key, status FROM schedules WHERE module = 'boya' AND status = 'completed' AND last_result_status = 'succeeded'",
        )?
        .into_iter()
        .map(|(k, _)| k)
        .collect();
        let reservations: HashMap<String, String> =
            keys(&format!("SELECT key, status FROM schedules WHERE task_type = '{}'", TaskType::BoyaSelect.as_str()))?
                .into_iter()
                .collect();
        let account: buaa::Account = db::get(&c, "account").unwrap_or_default();
        let filter =
            modules::get_module(&c, "boya").config.get("filter_by_campus").and_then(Value::as_bool).unwrap_or(true);
        let cache: BoyaCache = db::get(&c, "boya_courses").unwrap_or_default();
        let stats: Option<Snapshot<Value>> = db::get(&c, "snapshot:boya_stats");
        (cache, stats, completed, reservations, account.campus, filter)
    };
    let mut courses = cache.courses;
    courses.sort_by_key(|c| std::cmp::Reverse(c.course_id));
    let items: Vec<Value> = courses
        .iter()
        .filter(|c| c.selected || boya::parse_dt(c.course_start.as_deref()).is_none_or(|s| s > now))
        .filter(|c| !filter || c.selected || boya::matches_campus(c, &campus))
        .map(|c| {
            let dt = |v: &Option<String>| boya::parse_dt(v.as_deref());
            let (course_start, course_end, select_start) = (dt(&c.course_start), dt(&c.course_end), dt(&c.select_start));
            let (signin_start, signin_end) = boya::sign_window(&c.sign_config, 1);
            let (signout_start, signout_end) = boya::sign_window(&c.sign_config, 2);
            json!({
                "course_id": c.course_id,
                "name": c.name,
                "location": c.location,
                "category": c.category,
                "sub_category": c.sub_category,
                "sign_method": c.sign_method,
                "has_autonomous_sign": c.has_autonomous_sign,
                "selected": c.selected,
                "reservation_status": reservations.get(&reservation_key(c.course_id)),
                "chosen_id": c.chosen_id,
                "course_start": iso(course_start),
                "course_end": iso(course_end),
                "is_ended": course_end.is_some_and(|e| e <= now),
                "select_start": iso(select_start),
                "select_end": iso(dt(&c.select_end)),
                "cancel_end": iso(dt(&c.cancel_end)),
                "current_count": c.current_count,
                "max_count": c.max_count,
                "campus": c.campus,
                "resolved_campus": c.resolved_campus,
                "is_preview": select_start.is_some_and(|s| now < s),
                "signin_start": iso(signin_start),
                "signin_end": iso(signin_end),
                "signout_start": iso(signout_start),
                "signout_end": iso(signout_end),
                "signin_done": !matches!(c.checkin, None | Some(0)) || completed.contains(&format!("boya:sign:{}", c.course_id)),
                "signout_done": c.pass_status == Some(1) || completed.contains(&format!("boya:signout:{}", c.course_id)),
                "checkin": c.checkin,
                "pass_status": c.pass_status,
                "score": c.score,
                "synced_at": iso(cache.synced_at),
            })
        })
        .collect();
    let statistics = stats.map_or_else(|| json!({ "valid_count": 0, "categories": [] }), |s| s.payload);
    Ok(Json(json!({ "courses": items, "statistics": statistics, "user_campus": campus })))
}

async fn boya_sync(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let (courses, chosen, valid) = run_sync(&app, "boya", modules::sync_boya(&app)).await?;
    Ok(Json(json!({ "ok": true, "courses": courses, "chosen": chosen, "valid_count": valid })))
}

async fn boya_reserve(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>) -> ApiResult {
    let _lock = app.lock("boya").await;
    let mut c = app.db.conn();
    let cache: BoyaCache = db::get(&c, "boya_courses").unwrap_or_default();
    let course = cache.courses.iter().find(|x| x.course_id == id).ok_or_else(|| ApiError::not_found("课程不存在"))?;
    if course.selected {
        return Err(ApiError::bad("课程已报名"));
    }
    let (Some(start), Some(end)) =
        (boya::parse_dt(course.select_start.as_deref()), boya::parse_dt(course.select_end.as_deref()))
    else {
        return Err(ApiError::bad("课程选课时间无效或已截止"));
    };
    if start >= end || now() >= end {
        return Err(ApiError::bad("课程选课时间无效或已截止"));
    }
    let tx = c.transaction()?;
    let params = json!({"course_id": id, "course_name": course.name});
    let name = format!("博雅预约报名: {}", course.name);
    // Try every 10 minutes while selection is open.
    let trigger = Trigger::window(start, end, 600);
    let (_, status) = upsert_schedule(&tx, &reservation_key(id), &name, TaskType::BoyaSelect, &params, &trigger)?;
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "status": status })))
}

async fn boya_cancel_reservation(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>) -> ApiResult {
    let _lock = app.lock("boya").await;
    let c = app.db.conn();
    let schedule: Option<i64> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT id FROM schedules WHERE key = ?",
        [reservation_key(id)],
        |r| r.get(0),
    ))?;
    if let Some(schedule) = schedule {
        cancel_schedule(&c, schedule)?;
    }
    Ok(Json(json!({ "ok": true })))
}

/// A manual Boya write followed by a refresh, under the module lock.
async fn boya_write(app: &App, write: impl Future<Output = buaa::Result<Value>>) -> ApiResult {
    let _lock = app.lock("boya").await;
    let mut resp = write.await?;
    modules::sync_boya(app).await?;
    Ok(Json(json!({ "ok": true, "data": resp.get_mut("data").map(Value::take) })))
}

async fn boya_select(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>) -> ApiResult {
    boya_write(&app, boya::select_course(&app, app.net(), id)).await
}

async fn boya_drop(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>) -> ApiResult {
    boya_write(&app, boya::drop_course(&app, app.net(), id)).await
}

#[derive(Deserialize)]
struct SignQuery {
    sign_type: Option<i64>,
}

async fn boya_sign(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>, Query(q): Query<SignQuery>) -> ApiResult {
    let sign_type = q.sign_type.unwrap_or(1);
    if !(1..=2).contains(&sign_type) {
        return Err(ApiError::bad("sign_type 只能为 1 或 2"));
    }
    let app = &*app;
    boya_write(app, async move {
        modules::sync_boya(app).await?;
        let cache: BoyaCache = app.db.get("boya_courses").unwrap_or_default();
        let course = cache.courses.into_iter().find(|c| c.course_id == id && c.selected && c.has_autonomous_sign);
        let course = course.ok_or_else(|| BuaaError::Other("课程需要已选且支持自主签到".into()))?;
        let (start, end) = boya::sign_window(&course.sign_config, sign_type);
        if !matches!((start, end), (Some(s), Some(e)) if s <= now() && now() < e) {
            return Err(BuaaError::Other("当前时间不在课程签到或签退窗口内".into()));
        }
        let coordinates = boya::sign_coordinates(&course.sign_config)?;
        boya::sign_course(app, app.net(), id, coordinates, sign_type).await
    })
    .await
}

async fn ygdk_overview(_: Admin, State(app): State<AppRef>) -> ApiResult {
    Ok(Json(match app.db.get::<Snapshot<Value>>("snapshot:ygdk") {
        Some(s) => json!({ "synced": true, "overview": s.payload, "synced_at": iso(Some(s.synced_at)) }),
        None => json!({ "synced": false, "overview": null, "synced_at": null }),
    }))
}

async fn ygdk_sync(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let overview = run_sync(&app, "ygdk", modules::sync_ygdk(&app)).await?;
    Ok(Json(json!({ "ok": true, "term_count": overview.term_count })))
}

async fn td_overview(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let snapshot: Option<Snapshot<Value>> = app.db.get("snapshot:td");
    // The snapshot belongs to whichever account synced it; hide it after an account switch.
    let Some(s) = snapshot.filter(|s| s.payload["student_id"] == app.account().student_id.as_str()) else {
        return Ok(Json(json!({ "synced": false, "overview": null, "synced_at": null })));
    };
    let mut overview = s.payload["overview"].clone();
    let target = modules::get_module(&app.db.conn(), "td").config.get("term_target").cloned().unwrap_or(32.into());
    overview["term_target"] = target;
    Ok(Json(json!({ "synced": true, "overview": overview, "synced_at": iso(Some(s.synced_at)) })))
}

async fn td_sync(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let overview = run_sync(&app, "td", modules::sync_td(&app)).await?;
    Ok(Json(json!({ "ok": true, "term_count": overview.term_count })))
}
