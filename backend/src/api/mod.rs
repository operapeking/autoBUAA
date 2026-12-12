//! JSON API consumed by the WebUI under /api/v1.

mod campus;

use std::sync::Arc;

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::Duration;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::buaa::{self, Account, BuaaError, Net};
use crate::crypto::{hash_password, random_token, sha256_hex, verify_password};
use crate::modules::{self, MODULES};
use crate::notify::{self, Bark, Notice, RULES};
use crate::util::{from_ms, iso, ms, now, random_hex};
use crate::{App, db};

pub type AppRef = Arc<App>;
type ApiResult<T = Json<Value>> = Result<T, ApiError>;

const SESSION_COOKIE: &str = "autobuaa_session";
const SESSION_TTL_HOURS: i64 = 168;

pub struct ApiError(StatusCode, String);

impl ApiError {
    pub fn bad(msg: impl ToString) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.to_string())
    }

    fn not_found(msg: &str) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }

    fn unauthorized(msg: &str) -> Self {
        Self(StatusCode::UNAUTHORIZED, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}

impl From<BuaaError> for ApiError {
    fn from(e: BuaaError) -> Self {
        Self::bad(e)
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!("database error: {e}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误".into())
    }
}

/// Requires an initialized admin password and a valid session cookie.
pub struct Admin;

impl FromRequestParts<AppRef> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppRef) -> Result<Self, ApiError> {
        if !initialized(app) {
            return Err(ApiError::unauthorized("管理员密码尚未初始化"));
        }
        if !session_valid(app, &parts.headers)? {
            return Err(ApiError::unauthorized("未登录或会话已过期"));
        }
        Ok(Admin)
    }
}

fn initialized(app: &App) -> bool {
    app.db.get::<String>("admin_password").is_some_and(|h| !h.is_empty())
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(&format!("{SESSION_COOKIE}=")).map(str::to_owned))
        .filter(|t| !t.is_empty())
}

fn session_valid(app: &App, headers: &HeaderMap) -> rusqlite::Result<bool> {
    let Some(token) = session_token(headers) else { return Ok(false) };
    let hash = sha256_hex(&token);
    let c = app.db.conn();
    let expires: Option<i64> =
        c.query_row("SELECT expires_at FROM admin_sessions WHERE token_hash = ?", [&hash], |r| r.get(0)).optional()?;
    match expires {
        Some(at) if at > ms(now()) => Ok(true),
        Some(_) => c.execute("DELETE FROM admin_sessions WHERE token_hash = ?", [&hash]).map(|_| false),
        None => Ok(false),
    }
}

fn issue_session(app: &App, body: Value) -> ApiResult<Response> {
    let token = random_token();
    let expires = now() + Duration::hours(SESSION_TTL_HOURS);
    app.db.conn().execute(
        "INSERT INTO admin_sessions (token_hash, expires_at) VALUES (?, ?)",
        params![sha256_hex(&token), ms(expires)],
    )?;
    let secure = if app.cookie_secure { "; Secure" } else { "" };
    let cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{secure}",
        SESSION_TTL_HOURS * 3600
    );
    Ok(([(header::SET_COOKIE, cookie)], Json(body)).into_response())
}

fn check_password(password: &str) -> ApiResult<()> {
    match password.chars().count() {
        0..6 => Err(ApiError::bad("管理员密码长度不能少于 6 位")),
        129.. => Err(ApiError::bad("管理员密码长度不能超过 128 位")),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
struct PasswordPayload {
    password: String,
}

async fn auth_status(State(app): State<AppRef>, headers: HeaderMap) -> ApiResult {
    let initialized = initialized(&app);
    let authenticated = initialized && session_valid(&app, &headers)?;
    Ok(Json(json!({ "initialized": initialized, "authenticated": authenticated })))
}

async fn auth_setup(State(app): State<AppRef>, Json(p): Json<PasswordPayload>) -> ApiResult<Response> {
    if initialized(&app) {
        return Err(ApiError::bad("管理员密码已初始化"));
    }
    check_password(&p.password)?;
    app.db.put("admin_password", &hash_password(&p.password))?;
    issue_session(&app, json!({ "ok": true, "initialized": true, "authenticated": true }))
}

async fn auth_login(State(app): State<AppRef>, Json(p): Json<PasswordPayload>) -> ApiResult<Response> {
    let Some(stored) = app.db.get::<String>("admin_password").filter(|h| !h.is_empty()) else {
        return Err(ApiError::bad("请先设置管理员密码"));
    };
    if !verify_password(&p.password, &stored) {
        return Err(ApiError::unauthorized("管理员密码错误"));
    }
    issue_session(&app, json!({ "ok": true, "authenticated": true }))
}

async fn auth_logout(State(app): State<AppRef>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = session_token(&headers) {
        app.db.conn().execute("DELETE FROM admin_sessions WHERE token_hash = ?", [sha256_hex(&token)])?;
    }
    let cookie = format!("{SESSION_COOKIE}=; Path=/; Max-Age=0");
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

#[derive(Deserialize)]
struct ChangePassword {
    old_password: String,
    new_password: String,
}

async fn auth_change_password(_: Admin, State(app): State<AppRef>, Json(p): Json<ChangePassword>) -> ApiResult {
    let stored: String = app.db.get("admin_password").unwrap_or_default();
    if !verify_password(&p.old_password, &stored) {
        return Err(ApiError::bad("原密码不正确"));
    }
    check_password(&p.new_password)?;
    app.db.put("admin_password", &hash_password(&p.new_password))?;
    Ok(Json(json!({ "ok": true })))
}

fn account_json(a: &Account) -> Value {
    json!({
        "student_id": a.student_id,
        "has_password": a.password.is_some(),
        "campus": a.campus,
        "display_name": a.display_name,
        "auth_status": a.auth_status,
        "auth_error": a.auth_error,
        "captcha_required": a.auth_status == "captcha_required",
        "captcha_id": a.captcha.as_ref().map(|c| &c.id),
        "captcha_type": a.captcha.as_ref().map(|c| &c.kind),
        "has_captcha_image": a.captcha.is_some(),
        "last_login_at": iso(a.last_login_at),
        "updated_at": iso(Some(a.updated_at)),
    })
}

async fn account_get(_: Admin, State(app): State<AppRef>) -> ApiResult {
    Ok(Json(account_json(&app.account())))
}

#[derive(Deserialize)]
struct AccountUpdate {
    student_id: String,
    password: Option<String>,
    #[serde(default = "default_campus")]
    campus: String,
}

fn default_campus() -> String {
    "北京".into()
}

fn yes() -> bool {
    true
}

async fn account_update(_: Admin, State(app): State<AppRef>, Json(p): Json<AccountUpdate>) -> ApiResult {
    let student_id = p.student_id.trim().to_owned();
    if student_id.is_empty() || student_id.len() > 64 {
        return Err(ApiError::bad("学号无效"));
    }
    if !["北京", "学院路", "沙河", "杭州"].contains(&p.campus.as_str()) {
        return Err(ApiError::bad("校区无效"));
    }
    let password = p.password.filter(|pw| !pw.is_empty());
    if password.as_ref().is_some_and(|pw| pw.chars().count() > 128) {
        return Err(ApiError::bad("密码过长"));
    }
    let (changed, account) = app.with_account(|_, a| {
        let changed = a.student_id != student_id || password.is_some();
        a.student_id = student_id;
        if let Some(pw) = &password {
            a.password = Some(app.cipher.encrypt(pw));
        }
        a.campus = p.campus;
        if changed {
            a.auth_status = if a.password.is_some() { "configured" } else { "unconfigured" }.into();
            a.auth_error = None;
        }
        (changed, a.clone())
    })?;
    if changed {
        buaa::clear_all_states(&app)?;
    }
    Ok(Json(account_json(&account)))
}

async fn login(app: &App, captcha: Option<&str>) -> ApiResult {
    match buaa::sso::login(app, app.net(), captcha).await {
        Err(BuaaError::Captcha(message)) => Ok(Json(json!({
            "ok": false,
            "status": "captcha_required",
            "message": message,
            "account": account_json(&app.account()),
        }))),
        Err(BuaaError::LoginFailed(message)) => Err(ApiError::bad(message)),
        Err(e) => Err(ApiError(StatusCode::BAD_GATEWAY, format!("认证请求异常: {e}"))),
        Ok(name) => {
            modules::reconcile(&app.db.conn(), &MODULES)?;
            let account = app.account();
            Ok(Json(json!({
                "ok": true,
                "status": "authenticated",
                "display_name": name.or(account.display_name.clone()).unwrap_or_default(),
                "account": account_json(&account),
            })))
        }
    }
}

async fn account_login(_: Admin, State(app): State<AppRef>) -> ApiResult {
    login(&app, None).await
}

#[derive(Deserialize)]
struct CaptchaPayload {
    code: String,
}

async fn account_captcha(_: Admin, State(app): State<AppRef>, Json(p): Json<CaptchaPayload>) -> ApiResult {
    let code = p.code.trim();
    if code.is_empty() || code.len() > 32 {
        return Err(ApiError::bad("验证码无效"));
    }
    login(&app, Some(code)).await
}

async fn account_captcha_image(_: Admin, State(app): State<AppRef>) -> ApiResult<Response> {
    let captcha = app.account().captcha.ok_or_else(|| ApiError::not_found("当前没有待处理的验证码"))?;
    let image = STANDARD.decode(&captcha.image).map_err(|_| ApiError::not_found("验证码图片文件不存在"))?;
    let content_type = if captcha.content_type.is_empty() { "image/jpeg".into() } else { captcha.content_type };
    Ok(([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-store".into())], image).into_response())
}

#[derive(Deserialize)]
struct NetworkPayload {
    network_mode: Net,
}

async fn network_get(_: Admin, State(app): State<AppRef>) -> ApiResult {
    Ok(Json(json!({ "network_mode": app.net() })))
}

async fn network_put(_: Admin, State(app): State<AppRef>, Json(p): Json<NetworkPayload>) -> ApiResult {
    if app.net() != p.network_mode {
        let mut c = app.db.conn();
        let tx = c.transaction()?;
        db::put(&tx, "network_mode", &p.network_mode)?;
        modules::reconcile(&tx, &MODULES)?;
        tx.commit()?;
    }
    Ok(Json(json!({ "network_mode": p.network_mode })))
}

fn module_json(module: &str, s: &modules::ModuleState) -> Value {
    json!({
        "module": module,
        "config_json": s.config,
        "health_status": s.health_status,
        "last_error": s.last_error,
        "last_checked_at": iso(s.last_checked_at),
    })
}

async fn modules_list(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let c = app.db.conn();
    let mut names = MODULES.to_vec();
    names.sort();
    Ok(Json(names.iter().map(|m| module_json(m, &modules::get_module(&c, m))).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleUpdate {
    #[serde(default)]
    config_json: Map<String, Value>,
}

async fn module_update(
    _: Admin,
    State(app): State<AppRef>,
    Path(module): Path<String>,
    Json(p): Json<ModuleUpdate>,
) -> ApiResult {
    if !MODULES.contains(&module.as_str()) {
        return Err(ApiError::not_found(&format!("未知模块: {module}")));
    }
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let mut state = modules::get_module(&tx, &module);
    let config = modules::validate_config(&module, &state.config, &p.config_json)
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    if state.config != config {
        state.config = config;
        modules::put_module(&tx, &module, &state)?;
        modules::reconcile(&tx, &[module.as_str()])?;
    }
    tx.commit()?;
    Ok(Json(module_json(&module, &state)))
}

#[derive(Deserialize)]
struct ListQuery {
    module: Option<String>,
    status: Option<String>,
    #[serde(default)]
    active_only: bool,
    limit: Option<i64>,
}

impl ListQuery {
    fn module(&self) -> &str {
        self.module.as_deref().unwrap_or("")
    }

    fn status(&self) -> &str {
        self.status.as_deref().unwrap_or("")
    }

    fn limit(&self) -> i64 {
        self.limit.unwrap_or(50).clamp(1, 200)
    }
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
                "next_run_at": iso(from_ms(r.get(6)?)),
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
    let time = |r: &rusqlite::Row, i| r.get::<_, Option<i64>>(i).map(|v| iso(from_ms(v)));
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

async fn health(State(app): State<AppRef>) -> Json<Value> {
    let heartbeat = *app.heartbeat.lock().unwrap();
    let net = app.net();
    let c = app.db.conn();
    let modules: Map<String, Value> = MODULES
        .iter()
        .map(|m| {
            let s = modules::get_module(&c, m);
            let v = json!({
                "health_status": s.health_status,
                "last_error": s.last_error,
                "last_checked_at": iso(s.last_checked_at),
            });
            (m.to_string(), v)
        })
        .collect();
    Json(json!({
        "status": "ok",
        "network_mode": net,
        "scheduler": {
            "running": heartbeat.is_some_and(|t| now() - t < Duration::seconds(30)),
            "last_heartbeat_at": iso(heartbeat),
        },
        "modules": modules,
    }))
}

pub fn router(app: AppRef) -> Router {
    let api = Router::new()
        .route("/auth/status", get(auth_status))
        .route("/auth/setup", post(auth_setup))
        .route("/auth/login", post(auth_login))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/change-password", post(auth_change_password))
        .route("/account", get(account_get).put(account_update))
        .route("/account/login", post(account_login))
        .route("/account/captcha", post(account_captcha))
        .route("/account/captcha/image", get(account_captcha_image))
        .route("/network", get(network_get).put(network_put))
        .route("/modules", get(modules_list))
        .route("/modules/{module}", put(module_update))
        .route("/tasks/schedules", get(schedules))
        .route("/tasks/executions", get(executions))
        .route("/notifications/channels", get(channels))
        .route("/notifications/channels/{id}", put(channel_update))
        .route("/notifications/channels/{id}/test", post(channel_test))
        .route("/notifications/rules", get(rules))
        .route("/notifications/rules/{id}", put(rule_update))
        .route("/notifications/events", get(events))
        .route("/health", get(health))
        .merge(campus::routes())
        .fallback(|| async { ApiError::not_found("Not Found") });
    Router::new().nest("/api/v1", api).route("/health", get(health)).with_state(app)
}
