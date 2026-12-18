//! Sangfor aTrust PANWEB carrier session for vpn.buaa.edu.cn.
//!
//! The carrier session is layer 1: a direct CAS ticket for `vpn.buaa.edu.cn` exchanged through the aTrust
//! passport endpoints. Business SSO on mapped subdomains is layer 2 and handled by `sso::login`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::webvpn::ATRUST_HOST;
use super::{BuaaError, Http, Net, Resp, Result, account_credentials, cas, clear_state, http, join_url, load_state};
use super::{save_cookies, state_str};
use crate::App;
use crate::util::random_hex;

const ATRUST_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) aTrustTray/2.4.10.50 Chrome/83.0.4103.94 Electron/9.0.2 Safari/537.36 aTrustTray-Linux-Plat-Ubuntu-x64 SPCClientType";
/// base64("vpn.buaa.edu.cn")
const X_SDP_RID: &str = "dnBuLmJ1YWEuZWR1LmNu";
const ATRUST_BASE: &str = "https://vpn.buaa.edu.cn";
const CAS_SERVICE: &str = "https://vpn.buaa.edu.cn:443/passport/v1/auth/cas?sfDomain=cas74102";
const SHARED_PARAMS: &str = "clientType=SDPClient&platform=Linux&lang=en-US";
const DIRECT_SSO_LOGIN: &str = "https://sso.buaa.edu.cn/login";
const DIRECT_SSO_CAPTCHA: &str = "https://sso.buaa.edu.cn/captcha";
const CARRIER_PENDING_KEY: &str = "sso_pending:atrust_carrier";
const DEVICE_KEY: &str = "atrust";

#[derive(Serialize, Deserialize)]
struct DeviceState {
    device_id: String,
}

fn request(http: &Http, method: reqwest::Method, url: &str, csrf: Option<&str>) -> reqwest::RequestBuilder {
    let mut req = http
        .client
        .request(method, url)
        .header(reqwest::header::USER_AGENT, ATRUST_UA)
        .header("x-sdp-rid", X_SDP_RID)
        .header("x-sdp-traceid", random_hex(4));
    if let Some(csrf) = csrf {
        req = req.header("x-csrf-token", csrf);
    }
    req
}

fn device_id(app: &App) -> Result<String> {
    if let Some(state) = app.db.get::<DeviceState>(DEVICE_KEY)
        && !state.device_id.is_empty()
    {
        return Ok(state.device_id);
    }
    let device_id = random_hex(16);
    app.db.put(DEVICE_KEY, &DeviceState { device_id: device_id.clone() })?;
    Ok(device_id)
}

struct AuthConfig {
    csrf: String,
    logged_in: bool,
}

async fn auth_config(http: &Http, mod_: bool) -> Result<AuthConfig> {
    let suffix = if mod_ { "&mod=1" } else { "&needTicket=1" };
    let url = format!("{ATRUST_BASE}/passport/v1/public/authConfig?{SHARED_PARAMS}{suffix}");
    let resp = http.send(request(http, reqwest::Method::GET, &url, None)).await?;
    if matches!(resp.status, 401 | 403) {
        return Ok(AuthConfig { csrf: String::new(), logged_in: false });
    }
    if resp.status != 200 {
        return Err(BuaaError::Other(format!("aTrust 会话状态查询失败 (状态 {})", resp.status)));
    }
    let payload = resp.json().ok_or_else(|| BuaaError::Other("aTrust 会话状态响应无法解析".into()))?;
    let csrf = payload.pointer("/data/security/csrfToken").and_then(Value::as_str).unwrap_or_default().to_owned();
    let logged_in = match payload.pointer("/data/isLogin") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => matches!(s.as_str(), "1" | "true"),
        _ => false,
    };
    Ok(AuthConfig { csrf, logged_in })
}

fn success_code(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(s)) => s.trim() == "0",
        _ => false,
    }
}

fn message_of(payload: &Value) -> String {
    let msg = crate::util::text(payload.get("msg"));
    if msg.is_empty() { crate::util::text(payload.get("message")) } else { msg }
}

fn portal_ticket(location: &str) -> Result<(String, bool)> {
    let url = Url::parse(location).map_err(|_| BuaaError::Other("aTrust 登录回调地址无效".into()))?;
    let Some(data) = url.query_pairs().find(|(k, _)| k == "data").map(|(_, v)| v.into_owned()) else {
        let err = url.query_pairs().find(|(k, _)| k == "err_info").map(|(_, v)| v.into_owned()).unwrap_or_default();
        let message = if err.is_empty() {
            "aTrust 票据校验失败".to_owned()
        } else {
            format!("aTrust 票据校验失败: {err}")
        };
        return Err(BuaaError::LoginFailed(message));
    };
    let payload: Value = serde_json::from_str(&data).map_err(|_| BuaaError::Other("aTrust 登录回调无法解析".into()))?;
    let ticket = payload
        .get("ticket")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| BuaaError::LoginFailed("aTrust 登录回调缺少票据".into()))?;
    let need_env = payload.pointer("/env/need").and_then(Value::as_bool).unwrap_or(true);
    Ok((ticket, need_env))
}

async fn consume_ticket(http: &Http, csrf: &str, ticket: &str) -> Result<(String, bool)> {
    let mut url = Url::parse(&format!("{ATRUST_BASE}/passport/v1/auth/cas?sfDomain=cas74102")).expect("static url");
    url.query_pairs_mut().append_pair("ticket", ticket);
    let resp = http.send(request(http, reqwest::Method::GET, url.as_str(), Some(csrf))).await?;
    let Some(location) = resp.location.as_deref() else {
        return Err(BuaaError::LoginFailed(format!("aTrust 票据校验失败 (状态 {})", resp.status)));
    };
    portal_ticket(&join_url(&resp.url, location))
}

fn parse_ok_json(resp: &Resp, action: &str) -> Result<Value> {
    if resp.status != 200 {
        return Err(BuaaError::Other(format!("{action}失败 (状态 {})", resp.status)));
    }
    let data = resp.json().ok_or_else(|| BuaaError::Other(format!("{action}响应无法解析")))?;
    if !success_code(data.get("code")) {
        let msg = message_of(&data);
        let message = if msg.is_empty() { format!("{action}失败") } else { format!("{action}失败: {msg}") };
        return Err(BuaaError::Other(message));
    }
    Ok(data)
}

async fn report_env(http: &Http, csrf: &str, ticket: &str, device_id: &str) -> Result<()> {
    let url = format!("{ATRUST_BASE}/controller/v1/public/reportEnv?{SHARED_PARAMS}");
    let payload = json!({
        "ticket": ticket,
        "deviceId": device_id,
        "env": { "endpoint": { "device_id": device_id, "device": { "type": "browser" } } }
    });
    let resp = http.send(request(http, reqwest::Method::POST, &url, Some(csrf)).json(&payload)).await?;
    parse_ok_json(&resp, "aTrust 环境上报").map(drop)
}

async fn auth_check(http: &Http, csrf: &str) -> Result<()> {
    let url = format!("{ATRUST_BASE}/passport/v1/auth/authCheck?{SHARED_PARAMS}");
    let resp = http.send(request(http, reqwest::Method::GET, &url, Some(csrf))).await?;
    let data = parse_ok_json(&resp, "aTrust 认证检查")?;
    let next = crate::util::text(data.pointer("/data/nextService"));
    if !next.trim().is_empty() {
        return Err(BuaaError::LoginFailed(format!("aTrust 需要完成二次认证: {}", next.trim())));
    }
    Ok(())
}

fn direct_login_url() -> String {
    let mut url = Url::parse(DIRECT_SSO_LOGIN).expect("static url");
    url.query_pairs_mut().append_pair("service", CAS_SERVICE);
    url.to_string()
}

fn ticket_in_url(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if !u.host_str()?.eq_ignore_ascii_case(ATRUST_HOST) || !u.path().starts_with("/passport/v1/auth/cas") {
        return None;
    }
    u.query_pairs().find(|(k, v)| k == "ticket" && !v.is_empty()).map(|(_, v)| v.into_owned())
}

fn ticket_from_response(resp: &Resp) -> Option<String> {
    resp.location
        .as_deref()
        .map(|location| join_url(&resp.url, location))
        .as_deref()
        .and_then(ticket_in_url)
        .or_else(|| ticket_in_url(&resp.url))
}

async fn follow_until_ticket(http: &Http, mut resp: Resp) -> Result<(Option<String>, Resp)> {
    for _ in 0..10 {
        if let Some(ticket) = ticket_from_response(&resp) {
            return Ok((Some(ticket), resp));
        }
        if resp.is_redirect() {
            let Some(target) = resp.redirect_target() else { break };
            resp = http.get(&target).await?;
            continue;
        }
        let text = resp.text();
        if let Some(next) = cas::bypass_password_expiry(http, &resp, &text).await? {
            resp = next;
            continue;
        }
        return Ok((None, resp));
    }
    Ok((None, resp))
}

async fn cas_ticket(app: &App, http: &Http, student_id: &str, password: &str, captcha: Option<&str>) -> Result<String> {
    let pending = load_state(app, CARRIER_PENDING_KEY);
    let mut page = String::new();
    let mut page_url = String::new();
    if captcha.is_some() {
        page = state_str(&pending, "html");
        page_url = state_str(&pending, "url");
    }
    if page.is_empty() {
        let resp = http.get(&direct_login_url()).await?;
        let (ticket, resp) = follow_until_ticket(http, resp).await?;
        if let Some(ticket) = ticket {
            return Ok(ticket);
        }
        if resp.status >= 400 {
            return Err(BuaaError::LoginFailed(format!("统一认证登录页返回状态 {}", resp.status)));
        }
        page_url = resp.url.clone();
        page = resp.text();
    }
    let mut answer = captcha.map(str::to_owned);
    let mut recognized = 0;
    let mut error: Option<String> = None;
    loop {
        if answer.is_none() {
            answer = cas::resolve_captcha(
                app,
                http,
                Net::AtrustPanweb,
                CARRIER_PENDING_KEY,
                &page,
                Some(&page_url),
                |id| format!("{DIRECT_SSO_CAPTCHA}?captchaId={id}"),
                &mut recognized,
                error.as_deref(),
            )
            .await?;
        }
        let params = cas::build_login_params(&page, student_id, password, answer.as_deref());
        let base = if page_url.is_empty() { direct_login_url() } else { page_url.clone() };
        let post_url = cas::form_action(&page, &base).unwrap_or_else(|| DIRECT_SSO_LOGIN.to_owned());
        let resp = http.post_form(&post_url, &cas::form(&params)).await?;
        let (ticket, last) = follow_until_ticket(http, resp).await?;
        if let Some(ticket) = ticket {
            return Ok(ticket);
        }
        let text = last.text();
        error = cas::find_login_error(&text);
        if cas::detect_captcha(&text).is_some() {
            page = text;
            page_url = last.url.clone();
            answer = None;
            continue;
        }
        clear_state(app, CARRIER_PENDING_KEY)?;
        if cas::is_invalid_credentials(error.as_deref()) {
            super::ibuaa::discard(app, student_id);
        }
        let reason =
            error.map(|e| cas::translate_error(&e)).unwrap_or_else(|| format!("统一认证失败 (状态 {})", last.status));
        return Err(BuaaError::LoginFailed(reason));
    }
}

async fn login_carrier(app: &App, http: &Http, student_id: &str, password: &str, captcha: Option<&str>) -> Result<()> {
    let ticket = cas_ticket(app, http, student_id, password, captcha).await?;
    clear_state(app, CARRIER_PENDING_KEY)?;
    save_cookies(app, Net::AtrustPanweb, &http.jar)?;
    let config = auth_config(http, false).await?;
    if config.csrf.is_empty() {
        return Err(BuaaError::Other("aTrust 会话缺少 csrfToken".into()));
    }
    let (portal_ticket, need_env) = consume_ticket(http, &config.csrf, &ticket).await?;
    // The portal refreshes the pre-login session with `mod=1` before reporting the environment.
    let refreshed = auth_config(http, true).await?;
    let csrf = if refreshed.csrf.is_empty() { config.csrf } else { refreshed.csrf };
    if need_env {
        let device_id = device_id(app)?;
        report_env(http, &csrf, &portal_ticket, &device_id).await?;
    }
    auth_check(http, &csrf).await?;
    save_cookies(app, Net::AtrustPanweb, &http.jar)?;
    Ok(())
}

async fn ensure(app: &App, captcha: Option<&str>, force: bool) -> Result<()> {
    let (student_id, password) = account_credentials(app)?;
    let http = http(app, Net::AtrustPanweb, false);
    if !force {
        let status = auth_config(&http, true).await?;
        save_cookies(app, Net::AtrustPanweb, &http.jar)?;
        if status.logged_in {
            clear_state(app, CARRIER_PENDING_KEY)?;
            return Ok(());
        }
    }
    let use_captcha = if has_pending_captcha(app) { captcha } else { None };
    login_carrier(app, &http, &student_id, &password, use_captcha).await?;
    Ok(())
}

pub fn has_pending_captcha(app: &App) -> bool {
    !state_str(&load_state(app, CARRIER_PENDING_KEY), "html").is_empty()
}

/// Ensure the aTrust carrier session is valid. The caller must hold `app.auth`.
pub async fn ensure_session_locked(app: &App, captcha: Option<&str>) -> Result<()> {
    ensure(app, captcha, false).await
}

/// Force a fresh carrier login (used when a mapped request still hits the portal shortcut).
/// The caller must hold `app.auth`.
pub async fn relogin_locked(app: &App, captcha: Option<&str>) -> Result<()> {
    ensure(app, captcha, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_ticket_and_service_urls() {
        let location = "https://vpn.buaa.edu.cn/portal/shortcut.html?source=auth_cas&data=%7B%22env%22%3A%7B%22need%22%3Atrue%7D%2C%22ticket%22%3A%22pt-1%22%7D";
        assert_eq!(portal_ticket(location).ok(), Some(("pt-1".into(), true)));
        let no_data = "https://vpn.buaa.edu.cn/portal/shortcut.html?err_info=bad";
        assert!(matches!(portal_ticket(no_data), Err(BuaaError::LoginFailed(_))));
        let login = direct_login_url();
        assert!(login.starts_with("https://sso.buaa.edu.cn/login?service="));
        assert!(login.contains("sfDomain%3Dcas74102"));
        let ticket_url = "https://vpn.buaa.edu.cn:443/passport/v1/auth/cas?sfDomain=cas74102&ticket=ST-1";
        assert_eq!(ticket_in_url(ticket_url).as_deref(), Some("ST-1"));
        assert_eq!(ticket_in_url("https://example.com/?ticket=ST-1"), None);
    }
}
