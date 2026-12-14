//! JSON API consumed by the WebUI under /api/v1.

mod account;
mod auth;
mod campus;
mod modules;
mod notifications;
mod tasks;

use std::sync::Arc;

use axum::extract::{FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Duration;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::App;
use crate::buaa::BuaaError;
use crate::modules::MODULES;
use crate::util::{iso, now};

pub type AppRef = Arc<App>;
type ApiResult<T = Json<Value>> = Result<T, ApiError>;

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
        if !auth::initialized(app) {
            return Err(ApiError::unauthorized("管理员密码尚未初始化"));
        }
        if !auth::session_valid(app, &parts.headers)? {
            return Err(ApiError::unauthorized("未登录或会话已过期"));
        }
        Ok(Admin)
    }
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

async fn health(State(app): State<AppRef>) -> Json<Value> {
    let heartbeat = *app.heartbeat.lock().unwrap();
    let net = app.net();
    let c = app.db.conn();
    let modules: Map<String, Value> = MODULES
        .iter()
        .map(|m| {
            let s = crate::modules::get_module(&c, m);
            let v = json!({
                "health_status": s.health_status,
                "last_error": s.last_error,
                "last_checked_at": iso(s.last_checked_at),
            });
            (m.to_string(), v)
        })
        .collect();
    let running = heartbeat.is_some_and(|t| now() - t < Duration::seconds(30));
    Json(json!({
        "status": if running { "ok" } else { "degraded" },
        "network_mode": net,
        "scheduler": {
            "running": running,
            "last_heartbeat_at": iso(heartbeat),
        },
        "modules": modules,
    }))
}

pub fn router(app: AppRef) -> Router {
    let api = Router::new()
        .merge(auth::routes())
        .merge(account::routes())
        .merge(modules::routes())
        .merge(tasks::routes())
        .merge(notifications::routes())
        .merge(campus::routes())
        .route("/health", get(health))
        .fallback(|| async { ApiError::not_found("Not Found") });
    Router::new().nest("/api/v1", api).route("/health", get(health)).with_state(app)
}
