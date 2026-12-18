//! Unified BUAA SSO (CAS) login with automatic and interactive captcha recovery.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use serde_json::json;

use super::webvpn::{is_vpn_gateway_url, route_url};
use super::{BuaaError, Captcha, Http, Net, Resp, Result, captcha, clear_state, http, ibuaa, load_state};
use super::{looks_like_login_page, save_cookies, save_state, state_str};
use crate::App;
use crate::notify::{self, Notice};
use crate::util::now;

const SSO_LOGIN_URL: &str = "https://sso.buaa.edu.cn/login";
const SSO_CAPTCHA_URL: &str = "https://sso.buaa.edu.cn/captcha";
const UC_ACTIVATE_URL: &str =
    "https://uc.buaa.edu.cn/api/login?target=https%3A%2F%2Fuc.buaa.edu.cn%2F%23%2Fuser%2Flogin";
const UC_USERINFO_URL: &str = "https://uc.buaa.edu.cn/api/uc/userinfo";
/// Silent recognitions per login before asking the user (UBAA uses the same budget).
const MAX_AUTO_CAPTCHA: usize = 3;

static CAPTCHA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"config\.captcha\s*=\s*\{\s*type:\s*['"]([^'"]+)['"],\s*id:\s*['"]([^'"]+)['"]"#).unwrap()
});
static EXECUTION_RES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        Regex::new(r#"name=["']execution["'][^>]*value=["']([^"']+)["']"#).unwrap(),
        Regex::new(r#"value=["']([^"']+)["'][^>]*name=["']execution["']"#).unwrap(),
    ]
});
static LOGIN_ERROR_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)Invalid credentials\.",
        r#"(?i)Access Denied[^<"]*"#,
        r#"(?i)<div class="tip-text">([^<]+)</div>"#,
        r"(?i)<p[^>]*>([^<]*(?:错误|密码|验证码|失败)[^<]*)</p>",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

/// (captcha type, captcha id) announced by the CAS login page.
pub fn detect_captcha(html: &str) -> Option<(String, String)> {
    CAPTCHA_RE.captures(html).map(|m| (m[1].into(), m[2].into()))
}

fn extract_execution(html: &str) -> String {
    EXECUTION_RES.iter().find_map(|re| re.captures(html)).map(|m| m[1].to_owned()).unwrap_or_default()
}

/// Hidden fields of the first form plus credentials, as the browser would submit them.
pub fn build_login_params(html: &str, username: &str, password: &str, captcha: Option<&str>) -> Vec<(String, String)> {
    let doc = scraper::Html::parse_document(html);
    let form = scraper::Selector::parse("form").unwrap();
    let input = scraper::Selector::parse("input").unwrap();
    let mut params: Vec<(String, String)> = Vec::new();
    if let Some(form) = doc.select(&form).next() {
        for el in form.select(&input) {
            let attr = |n| el.value().attr(n).unwrap_or_default().trim().to_owned();
            let (name, kind, value) = (attr("name"), attr("type").to_lowercase(), attr("value"));
            if name.is_empty()
                || name == "username"
                || name == "password"
                || matches!(kind.as_str(), "submit" | "button" | "image")
                || value.is_empty()
            {
                continue;
            }
            params.retain(|(k, _)| *k != name);
            params.push((name, value));
        }
    }
    let mut set = |k: &str, v: String, overwrite: bool| match params.iter_mut().find(|(name, _)| name == k) {
        Some(entry) if overwrite => entry.1 = v,
        Some(_) => {}
        None => params.push((k.into(), v)),
    };
    set("username", username.into(), true);
    set("password", password.into(), true);
    set("submit", "登录".into(), true);
    set("type", "username_password".into(), false);
    set("execution", extract_execution(html), false);
    set("_eventId", "submit".into(), false);
    if let Some(code) = captcha {
        set("captcha", code.into(), true);
        set("captchaResponse", code.into(), true);
    }
    params
}

pub fn translate_error(msg: &str) -> String {
    let lower = msg.to_lowercase();
    if lower.contains("invalid credentials") {
        "统一认证账号或密码错误".into()
    } else if lower.contains("access denied") {
        "访问被拒绝".into()
    } else {
        msg.into()
    }
}

fn find_login_error(html: &str) -> Option<String> {
    LOGIN_ERROR_RES.iter().find_map(|re| {
        let m = re.captures(html)?;
        let raw = m.get(1).unwrap_or_else(|| m.get(0).unwrap()).as_str();
        Some(raw.split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

fn form(params: &[(String, String)]) -> Vec<(&str, &str)> {
    params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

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
    if text.contains("continueForm") || text.contains("ignoreAndContinue") {
        let execution = extract_execution(&text);
        let url = current.url.split('?').next().unwrap_or_default().to_owned();
        let resp =
            http.post_form(&url, &[("execution", execution.as_str()), ("_eventId", "ignoreAndContinue")]).await?;
        current = follow_redirects(http, resp).await?;
    }
    Ok(current)
}

fn mark_login_failed(app: &App, msg: &str) -> Result<()> {
    app.with_account(|_, a| {
        a.auth_status = "failed".into();
        a.auth_error = Some(translate_error(msg));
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

async fn captcha_image(http: &Http, net: Net, id: &str) -> Result<Resp> {
    // The server re-renders the challenge on every fetch; only the latest image matches the expected answer.
    let resp = http.get(&route_url(&format!("{SSO_CAPTCHA_URL}?captchaId={id}"), net)).await?;
    if resp.status >= 400 {
        return Err(BuaaError::Other(format!("验证码图片获取失败 (HTTP {})", resp.status)));
    }
    Ok(resp)
}

/// Keep the challenge page for the manual answer, store the image and notify once.
async fn store_captcha(
    app: &App,
    http: &Http,
    net: Net,
    page: &str,
    (kind, id): (String, String),
    image: Option<Resp>,
    reason: Option<String>,
) -> Result<()> {
    let image = match image {
        Some(image) => image,
        None => captcha_image(http, net, &id).await?,
    };
    // A fresh GET /login would issue a new captcha id, so keep the challenge page.
    save_state(app, &format!("sso_pending:{}", net.as_str()), &json!({"html": page, "captcha_id": id}))?;
    save_cookies(app, net, &http.jar)?;
    let reason = reason.map(|r| translate_error(&r));
    app.with_account(|c, a| {
        let first = a.auth_status != "captcha_required";
        a.auth_status = "captcha_required".into();
        a.auth_error = Some(reason.clone().unwrap_or_else(|| "统一认证需要输入验证码".into()));
        a.captcha = Some(Captcha {
            id: id.clone(),
            kind,
            image: STANDARD.encode(&image.body),
            content_type: image.content_type.clone(),
        });
        if !first {
            return Ok(None);
        }
        let reason_line = reason.as_ref().map(|r| format!("\n原因: {r}")).unwrap_or_default();
        notify::publish(
            c,
            &Notice::new(
                "auth_captcha_required",
                format!("auth:captcha:{id}"),
                "auth",
                "统一认证需要验证码",
                format!("请打开 autoBUAA 输入统一认证验证码{reason_line}"),
            ),
        )
    })??;
    Ok(())
}

pub(super) async fn finish_login(app: &App, http: &Http, net: Net) -> Result<Option<String>> {
    clear_state(app, &format!("sso_pending:{}", net.as_str()))?;
    save_cookies(app, net, &http.jar)?;
    let mut name = None;
    if let Ok(resp) = http.get(&route_url(UC_ACTIVATE_URL, net)).await {
        let _ = follow_redirects(http, resp).await;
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

/// Log in to SSO; returns the display name if known. `captcha` answers the stored manual challenge.
pub async fn login(app: &App, net: Net, captcha: Option<&str>) -> Result<Option<String>> {
    // Concurrent logins would rotate each other's captcha/execution and overwrite the saved cookies.
    let _guard = app.auth.lock().await;
    let account = app.account();
    let password = account.password.as_deref().and_then(|p| app.cipher.decrypt(p));
    let (student_id, Some(password)) = (account.student_id, password) else {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    };
    if student_id.is_empty() {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    }
    match ibuaa::try_login(app, net, &student_id, &password).await {
        Ok(name) => return Ok(name),
        Err(e) => tracing::debug!("i北航原生登录未成功，回退统一认证: {e}"),
    }
    let http = http(app, net, false);
    let login_url = route_url(SSO_LOGIN_URL, net);
    let pending_key = format!("sso_pending:{}", net.as_str());
    let mut page = String::new();
    if captcha.is_some() {
        // Resume the challenge-issuing page so the typed code matches its captcha id.
        page = state_str(&load_state(app, &pending_key), "html");
    }
    if page.is_empty() {
        let resp = http.get(&login_url).await?;
        if resp.status >= 400 {
            return Err(BuaaError::LoginFailed(format!("统一认证登录页返回 HTTP {}", resp.status)));
        }
        page = resp.text();
        if resp.is_redirect() {
            // Already logged in through cookies: CAS redirects straight to the service.
            let followed = follow_redirects(&http, resp).await?;
            if !looks_like_login_page(&followed.text()) && !is_vpn_gateway_url(&followed.url) {
                return finish_login(app, &http, net).await;
            }
        }
    }

    let mut answer = captcha.map(str::to_owned);
    let mut recognized = 0;
    let mut error: Option<String> = None;
    loop {
        if answer.is_none()
            && let Some(challenge) = detect_captcha(&page)
        {
            let mut image = None;
            while answer.is_none() && recognized < MAX_AUTO_CAPTCHA {
                recognized += 1;
                let resp = captcha_image(&http, net, &challenge.1).await?;
                answer = captcha::recognize_async(resp.body.clone()).await;
                image = Some(resp);
            }
            if answer.is_none() {
                let message = match &error {
                    Some(_) if recognized > 0 => "验证码自动识别未通过，请手动输入".to_owned(),
                    Some(e) => translate_error(e),
                    None => "登录需要输入图形验证码".to_owned(),
                };
                store_captcha(app, &http, net, &page, challenge, image, error).await?;
                return Err(BuaaError::Captcha(message));
            }
        }
        let params = build_login_params(&page, &student_id, &password, answer.as_deref());
        let resp = http.post_form(&login_url, &form(&params)).await?;
        let last = follow_redirects_and_password_expiry(&http, resp).await?;
        let text = last.text();
        error = find_login_error(&text);
        if last.status < 400 && error.is_none() {
            return finish_login(app, &http, net).await;
        }
        if detect_captcha(&text).is_some() {
            // Wrong code (the server reuses the credentials error text) or a newly required captcha.
            page = text;
            answer = None;
            continue;
        }
        clear_state(app, &pending_key)?;
        if error.as_deref().is_some_and(|e| e.to_lowercase().contains("invalid credentials")) {
            ibuaa::discard(app, &student_id);
        }
        let reason =
            error.map(|e| translate_error(&e)).unwrap_or_else(|| format!("统一认证失败 (HTTP {})", last.status));
        mark_login_failed(app, &reason)?;
        return Err(BuaaError::LoginFailed(reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_form_and_captcha_parsing() {
        let html = r#"<html><script>config.captcha = { type: 'image', id: 'abc123' };</script>
            <form id="fm1"><input name="username"><input name="execution" value="e1s1">
            <input type="hidden" name="lt" value="LT-1"><input type="submit" name="go" value="x"></form></html>"#;
        assert_eq!(detect_captcha(html), Some(("image".into(), "abc123".into())));
        let params = build_login_params(html, "2405", "pw", Some("7k2a"));
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("execution"), Some("e1s1"));
        assert_eq!(get("lt"), Some("LT-1"));
        assert_eq!(get("username"), Some("2405"));
        assert_eq!(get("captchaResponse"), Some("7k2a"));
        assert_eq!(get("_eventId"), Some("submit"));
        assert_eq!(get("go"), None);
        assert_eq!(
            find_login_error(r#"<div class="tip-text">Invalid credentials.</div>"#).map(|e| translate_error(&e)),
            Some("统一认证账号或密码错误".into())
        );
    }
}
