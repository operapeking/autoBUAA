//! Admin authentication: sessions, setup, login, logout and password change.

use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Duration;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Admin, ApiError, ApiResult, AppRef};
use crate::App;
use crate::crypto::{hash_password, random_token, sha256_hex, verify_password};
use crate::util::{ms, now};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/auth/status", get(auth_status))
        .route("/auth/setup", post(auth_setup))
        .route("/auth/login", post(auth_login))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/change-password", post(auth_change_password))
}

const SESSION_COOKIE: &str = "autobuaa_session";
const SESSION_TTL_HOURS: i64 = 168;

pub(super) fn initialized(app: &App) -> bool {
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

pub(super) fn session_valid(app: &App, headers: &HeaderMap) -> rusqlite::Result<bool> {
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
