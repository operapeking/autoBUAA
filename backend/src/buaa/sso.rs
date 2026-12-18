//! Unified BUAA login with automatic and interactive captcha recovery.

use super::webvpn::{is_vpn_gateway_url, looks_like_atrust_shortcut, route_url};
use super::{BuaaError, Http, Net, Resp, Result, account_credentials, atrust, cas, clear_state, http, ibuaa};
use super::{load_state, looks_like_login_page, save_cookies, state_str};
use crate::App;
use crate::notify;
use crate::util::now;

const SSO_LOGIN_URL: &str = "https://sso.buaa.edu.cn/login";
const SSO_CAPTCHA_URL: &str = "https://sso.buaa.edu.cn/captcha";
const UC_ACTIVATE_URL: &str =
    "https://uc.buaa.edu.cn/api/login?target=https%3A%2F%2Fuc.buaa.edu.cn%2F%23%2Fuser%2Flogin";
const UC_USERINFO_URL: &str = "https://uc.buaa.edu.cn/api/uc/userinfo";

async fn follow_redirects(http: &Http, mut resp: Resp) -> Result<Resp> {
    for _ in 0..10 {
        let Some(target) = resp.redirect_target().filter(|_| (300..400).contains(&resp.status)) else {
            break;
        };
        resp = http.get(&target).await?;
    }
    Ok(resp)
}

async fn follow_redirects_and_password_expiry(http: &Http, resp: Resp) -> Result<Resp> {
    let mut current = follow_redirects(http, resp).await?;
    let text = current.text();
    if let Some(next) = cas::bypass_password_expiry(http, &current, &text).await? {
        current = follow_redirects(http, next).await?;
    }
    Ok(current)
}

fn mark_login_failed(app: &App, msg: &str) -> Result<()> {
    app.with_account(|_, a| {
        a.auth_status = "failed".into();
        a.auth_error = Some(cas::translate_error(msg));
    })?;
    Ok(())
}

fn mark_login_success(app: &App, name: Option<String>) -> Result<()> {
    app.with_account(|c, a| {
        a.auth_status = "authenticated".into();
        a.auth_error = None;
        a.captcha = None;
        a.last_login_at = Some(now());
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            a.display_name = Some(name);
        }
        notify::expire(c, "event_type = 'auth_captcha_required'", [])
    })??;
    Ok(())
}

async fn finish_login(app: &App, http: &Http, net: Net) -> Result<Option<String>> {
    clear_state(app, &format!("sso_pending:{}", net.as_str()))?;
    save_cookies(app, net, &http.jar)?;
    let mut name = None;
    if let Ok(resp) = http.get(&route_url(UC_ACTIVATE_URL, net)).await {
        if let Err(e) = follow_redirects(http, resp).await {
            tracing::debug!("UC 激活跳转失败: {e}");
        }
        if let Ok(info) = http.get(&route_url(UC_USERINFO_URL, net)).await {
            save_cookies(app, net, &http.jar)?;
            let data = info.json().filter(|_| info.status == 200).unwrap_or_default();
            let inner = data.get("data").filter(|d| d.is_object()).unwrap_or(&data);
            name = crate::util::opt_text(inner.get("name")).or_else(|| crate::util::opt_text(inner.get("realname")));
        }
    }
    mark_login_success(app, name.clone())?;
    Ok(name)
}

async fn ensure_carrier(app: &App, force: bool, captcha: Option<&str>) -> Result<()> {
    let result = if force {
        atrust::relogin_locked(app, captcha).await
    } else {
        atrust::ensure_session_locked(app, captcha).await
    };
    if let Err(BuaaError::LoginFailed(msg)) = &result {
        mark_login_failed(app, msg)?;
    }
    result
}

enum LoginPage {
    AlreadyLoggedIn,
    Form(String),
}

async fn load_login_page(
    app: &App,
    http: &Http,
    net: Net,
    login_url: &str,
    pending_key: &str,
    has_captcha: bool,
) -> Result<LoginPage> {
    if has_captcha {
        // Resume the challenge-issuing page so the typed code matches its captcha id.
        let saved = state_str(&load_state(app, pending_key), "html");
        if !saved.is_empty() {
            return Ok(LoginPage::Form(saved));
        }
    }
    let mut resp = http.get(login_url).await?;
    if net == Net::AtrustPanweb && is_vpn_gateway_url(&resp.url) {
        ensure_carrier(app, true, None).await?;
        resp = http.get(login_url).await?;
        if is_vpn_gateway_url(&resp.url) {
            return Err(BuaaError::LoginFailed("aTrust VPN 载体会话未生效".into()));
        }
    }
    if resp.status >= 400 {
        return Err(BuaaError::LoginFailed(format!("统一认证登录页返回状态 {}", resp.status)));
    }
    if !resp.is_redirect() {
        return Ok(LoginPage::Form(resp.text()));
    }
    // Already logged in through cookies: the login service redirects straight to the service.
    let followed = follow_redirects(http, resp).await?;
    let text = followed.text();
    if net == Net::AtrustPanweb && is_vpn_gateway_url(&followed.url) {
        return Err(BuaaError::LoginFailed("aTrust VPN 载体会话未生效".into()));
    }
    if !looks_like_login_page(&text) && !is_vpn_gateway_url(&followed.url) {
        return Ok(LoginPage::AlreadyLoggedIn);
    }
    Ok(LoginPage::Form(if looks_like_login_page(&text) { text } else { String::new() }))
}

async fn submit_login_form(
    app: &App,
    http: &Http,
    net: Net,
    creds: (&str, &str),
    mut page: String,
    captcha: Option<&str>,
) -> Result<Option<String>> {
    let (student_id, password) = creds;
    let login_url = route_url(SSO_LOGIN_URL, net);
    let pending_key = format!("sso_pending:{}", net.as_str());
    let mut answer = captcha.map(str::to_owned);
    let mut recognized = 0;
    let mut error: Option<String> = None;
    loop {
        if answer.is_none() {
            answer = cas::resolve_captcha(
                app,
                http,
                net,
                &pending_key,
                &page,
                None,
                |id| route_url(&format!("{SSO_CAPTCHA_URL}?captchaId={id}"), net),
                &mut recognized,
                error.as_deref(),
            )
            .await?;
        }
        let params = cas::build_login_params(&page, student_id, password, answer.as_deref());
        let resp = http.post_form(&login_url, &cas::form(&params)).await?;
        let last = follow_redirects_and_password_expiry(http, resp).await?;
        let text = last.text();
        if net == Net::AtrustPanweb && (is_vpn_gateway_url(&last.url) || looks_like_atrust_shortcut(&text)) {
            return Err(BuaaError::LoginFailed("aTrust VPN 载体会话未生效".into()));
        }
        error = cas::find_login_error(&text);
        if last.status < 400 && error.is_none() {
            return finish_login(app, http, net).await;
        }
        if cas::detect_captcha(&text).is_some() {
            // Wrong code (the server reuses the credentials error text) or a newly required captcha.
            page = text;
            answer = None;
            continue;
        }
        clear_state(app, &pending_key)?;
        if cas::is_invalid_credentials(error.as_deref()) {
            ibuaa::discard(app, student_id);
        }
        let reason =
            error.map(|e| cas::translate_error(&e)).unwrap_or_else(|| format!("统一认证失败 (状态 {})", last.status));
        mark_login_failed(app, &reason)?;
        return Err(BuaaError::LoginFailed(reason));
    }
}

async fn try_native_login(app: &App, net: Net, student_id: &str, password: &str) -> Option<Option<String>> {
    match ibuaa::try_login(app, net, student_id, password).await {
        Ok(bridged) => match finish_login(app, &bridged, net).await {
            Ok(name) => Some(name),
            Err(e) => {
                tracing::debug!("i北航桥接验证失败，回退统一认证: {e}");
                None
            }
        },
        Err(e) => {
            tracing::debug!("i北航原生登录未成功，回退统一认证: {e}");
            None
        }
    }
}

/// Log in; returns the display name if known. `captcha` answers the stored manual challenge.
pub async fn login(app: &App, net: Net, captcha: Option<&str>) -> Result<Option<String>> {
    // Concurrent logins would rotate each other's captcha/execution and overwrite the saved cookies.
    let _guard = app.auth.lock().await;
    let (student_id, password) = account_credentials(app)?;
    let mut captcha = captcha;
    if net == Net::AtrustPanweb {
        let carrier_captcha = if atrust::has_pending_captcha(app) { captcha.take() } else { None };
        ensure_carrier(app, false, carrier_captcha).await?;
    }
    if captcha.is_none()
        && let Some(name) = try_native_login(app, net, &student_id, &password).await
    {
        return Ok(name);
    }
    let http = http(app, net, false);
    let login_url = route_url(SSO_LOGIN_URL, net);
    let pending_key = format!("sso_pending:{}", net.as_str());
    let page = match load_login_page(app, &http, net, &login_url, &pending_key, captcha.is_some()).await? {
        LoginPage::AlreadyLoggedIn => return finish_login(app, &http, net).await,
        LoginPage::Form(html) => html,
    };
    submit_login_form(app, &http, net, (&student_id, &password), page, captcha).await
}
