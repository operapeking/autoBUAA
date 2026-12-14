//! Notification channel, rule and event routes.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Admin, ApiError, ApiResult, AppRef, ListQuery};
use crate::notify::{self, Bark, Notice, RULES};
use crate::util::{from_ms, iso, random_hex};
use crate::{App, modules};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/notifications/channels", get(channels))
        .route("/notifications/channels/{id}", put(channel_update))
        .route("/notifications/channels/{id}/test", post(channel_test))
        .route("/notifications/rules", get(rules))
        .route("/notifications/rules/{id}", put(rule_update))
        .route("/notifications/events", get(events))
}

fn yes() -> bool {
    true
}

fn bark_json(app: &App, bark: &Bark) -> Value {
    let has_key = bark.device_key.as_deref().and_then(|k| app.cipher.decrypt(k)).is_some_and(|k| !k.is_empty());
    json!({
        "id": 1,
        "channel_type": "bark",
        "name": "Bark",
        "enabled": bark.enabled,
        "server_url": bark.server_url,
        "has_device_key": has_key,
        "extra": { "group": bark.group, "sound": bark.sound },
    })
}

fn check_channel(id: i64) -> ApiResult<()> {
    if id == 1 { Ok(()) } else { Err(ApiError::not_found("通知渠道不存在")) }
}

async fn channels(_: Admin, State(app): State<AppRef>) -> ApiResult {
    Ok(Json(json!([bark_json(&app, &app.db.get("bark").unwrap_or_default())])))
}

#[derive(Deserialize)]
struct ChannelUpdate {
    #[serde(default = "yes")]
    enabled: bool,
    server_url: Option<String>,
    device_key: Option<String>,
    group: Option<String>,
    sound: Option<String>,
}

async fn channel_update(
    _: Admin,
    State(app): State<AppRef>,
    Path(id): Path<i64>,
    Json(p): Json<ChannelUpdate>,
) -> ApiResult {
    check_channel(id)?;
    let mut bark: Bark = app.db.get("bark").unwrap_or_default();
    bark.enabled = p.enabled;
    let server = p.server_url.unwrap_or_default().trim().trim_end_matches('/').to_owned();
    bark.server_url = if server.is_empty() { Bark::default().server_url } else { server };
    if let Some(key) = p.device_key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()) {
        bark.device_key = Some(app.cipher.encrypt(&key));
    }
    bark.group = p.group.filter(|g| !g.is_empty()).unwrap_or_else(|| "autoBUAA".into());
    if p.sound.is_some() {
        bark.sound = p.sound;
    }
    app.db.put("bark", &bark)?;
    Ok(Json(bark_json(&app, &bark)))
}

async fn channel_test(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>) -> ApiResult {
    check_channel(id)?;
    let notice = Notice::new(
        "test",
        format!("test:{id}:{}", random_hex(8)),
        "system",
        "autoBUAA 测试推送",
        "收到这条消息说明 Bark 通知配置正常。",
    );
    let event_id = notify::publish(&app.db.conn(), &notice)?.ok_or_else(|| ApiError::bad("创建测试通知事件失败"))?;
    let status = notify::deliver(&app, event_id).await?.unwrap_or_else(|| "unknown".into());
    let error: Option<String> =
        app.db.conn().query_row("SELECT last_error FROM notifications WHERE id = ?", [event_id], |r| r.get(0))?;
    Ok(Json(json!({ "ok": status == "sent", "event_id": event_id, "status": status, "message": error })))
}

fn rule_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let (event_type, module): (String, String) = (r.get(1)?, r.get(2)?);
    let description = RULES.iter().find(|x| x.0 == event_type && x.1 == module).map_or("", |x| x.3);
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "event_type": event_type,
        "module": module,
        "enabled": r.get::<_, bool>(3)?,
        "advance_minutes": r.get::<_, i64>(4)?,
        "description": description,
    }))
}

const RULE_COLUMNS: &str = "id, event_type, module, enabled, advance_minutes";

async fn rules(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let c = app.db.conn();
    let rows = c
        .prepare(&format!("SELECT {RULE_COLUMNS} FROM notification_rules ORDER BY id"))?
        .query_map([], rule_json)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(rows.into()))
}

#[derive(Deserialize)]
struct RuleUpdate {
    enabled: bool,
    #[serde(default = "default_advance")]
    advance_minutes: i64,
}

fn default_advance() -> i64 {
    15
}

async fn rule_update(_: Admin, State(app): State<AppRef>, Path(id): Path<i64>, Json(p): Json<RuleUpdate>) -> ApiResult {
    if !(0..=180).contains(&p.advance_minutes) {
        return Err(ApiError::bad("提前分钟数需在 0 到 180 之间"));
    }
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let old: Option<(String, String, bool, i64)> = tx
        .query_row(
            "SELECT event_type, module, enabled, advance_minutes FROM notification_rules WHERE id = ?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (event_type, module, enabled, advance) = old.ok_or_else(|| ApiError::not_found("通知规则不存在"))?;
    tx.execute(
        "UPDATE notification_rules SET enabled = ?, advance_minutes = ? WHERE id = ?",
        params![p.enabled, p.advance_minutes, id],
    )?;
    // Course reminders are planned during refreshes; rebuild them with the new timing.
    if !p.enabled && notify::REMINDER_EVENTS.contains(&event_type.as_str()) {
        notify::expire(&tx, "module = ? AND event_type = ?", [&module, &event_type])?;
    } else if (enabled != p.enabled || advance != p.advance_minutes) && matches!(module.as_str(), "classroom" | "boya")
    {
        modules::request_refresh(&tx, &module)?;
    }
    let row = tx.query_row(&format!("SELECT {RULE_COLUMNS} FROM notification_rules WHERE id = ?"), [id], rule_json)?;
    tx.commit()?;
    Ok(Json(row))
}

async fn events(_: Admin, State(app): State<AppRef>, Query(q): Query<ListQuery>) -> ApiResult {
    let c = app.db.conn();
    let mut stmt = c.prepare(
        "SELECT id, key, event_type, module, execution_id, title, body, status, attempts, send_at, expires_at, created_at,
                last_attempt_at, last_error
         FROM notifications WHERE (?1 = '' OR module = ?1) AND (?2 = '' OR status = ?2) ORDER BY id DESC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![q.module(), q.status(), q.limit()], |r| {
            let status: String = r.get(7)?;
            let last_error: Option<String> = r.get(13)?;
            let attempted = from_ms(r.get(12)?);
            let deliveries: Vec<Value> = attempted
                .map(|at| {
                    json!({
                        "status": if last_error.is_some() { "failed" } else { "succeeded" },
                        "attempted_at": iso(Some(at)),
                        "error_message": last_error,
                    })
                })
                .into_iter()
                .collect();
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "event_key": r.get::<_, String>(1)?,
                "event_type": r.get::<_, String>(2)?,
                "module": r.get::<_, String>(3)?,
                "execution_id": r.get::<_, Option<i64>>(4)?,
                "title": r.get::<_, String>(5)?,
                "body": r.get::<_, String>(6)?,
                "status": status,
                "attempts": r.get::<_, i64>(8)?,
                "next_retry_at": iso(from_ms(r.get(9)?)),
                "expires_at": iso(from_ms(r.get(10)?)),
                "created_at": iso(from_ms(r.get(11)?)),
                "deliveries": deliveries,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(rows.into()))
}
