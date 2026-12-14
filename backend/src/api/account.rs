//! Campus account, SSO login and network mode routes.

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Admin, ApiError, ApiResult, AppRef};
use crate::buaa::{self, Account, BuaaError, Net};
use crate::modules::{self, MODULES};
use crate::util::iso;
use crate::{App, db};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/account", get(account_get).put(account_update))
        .route("/account/login", post(account_login))
        .route("/account/captcha", post(account_captcha))
        .route("/account/captcha/image", get(account_captcha_image))
        .route("/network", get(network_get).put(network_put))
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
