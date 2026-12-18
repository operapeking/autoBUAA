//! Shared BUAA CAS HTML form parsing, password-expiry bypass, and captcha challenge handling.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use serde_json::{Value, json};

use super::{BuaaError, Captcha, Http, Net, Resp, Result, captcha, join_url, save_cookies, save_state};
use crate::App;
use crate::notify::{self, Notice};

/// Silent recognitions per login before asking the user.
pub(super) const MAX_AUTO_CAPTCHA: usize = 3;

static CAPTCHA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"config\.captcha\s*=\s*\{\s*type:\s*['"]([^'"]+)['"],\s*id:\s*['"]([^'"]+)['"]"#)
        .expect("static captcha regex")
});
static EXECUTION_RES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        Regex::new(r#"name=["']execution["'][^>]*value=["']([^"']+)["']"#).expect("static execution regex"),
        Regex::new(r#"value=["']([^"']+)["'][^>]*name=["']execution["']"#).expect("static execution regex"),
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
    .map(|p| Regex::new(p).expect("static login error regex"))
    .collect()
});

/// (captcha type, captcha id) announced by the login page.
pub(super) fn detect_captcha(html: &str) -> Option<(String, String)> {
    CAPTCHA_RE.captures(html).map(|m| (m[1].into(), m[2].into()))
}

pub(super) fn extract_execution(html: &str) -> String {
    EXECUTION_RES.iter().find_map(|re| re.captures(html)).map(|m| m[1].to_owned()).unwrap_or_default()
}

/// Resolve the first form's submit target against the page URL, as a browser would.
pub(super) fn form_action(html: &str, base: &str) -> Option<String> {
    let doc = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("form").ok()?;
    let action = doc.select(&selector).next().and_then(|f| f.value().attr("action")).map(str::trim).unwrap_or_default();
    Some(if action.is_empty() { base.to_owned() } else { join_url(base, action) })
}

/// Hidden fields of the first form plus credentials, as the browser would submit them.
pub(super) fn build_login_params(
    html: &str,
    username: &str,
    password: &str,
    captcha: Option<&str>,
) -> Vec<(String, String)> {
    let doc = scraper::Html::parse_document(html);
    let form = scraper::Selector::parse("form").expect("static form selector");
    let input = scraper::Selector::parse("input").expect("static input selector");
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

pub(super) fn translate_error(msg: &str) -> String {
    let lower = msg.to_lowercase();
    if lower.contains("invalid credentials") {
        "统一认证账号或密码错误".into()
    } else if lower.contains("access denied") {
        "访问被拒绝".into()
    } else {
        msg.into()
    }
}

pub(super) fn is_invalid_credentials(error: Option<&str>) -> bool {
    error.is_some_and(|e| e.to_lowercase().contains("invalid credentials"))
}

pub(super) fn find_login_error(html: &str) -> Option<String> {
    LOGIN_ERROR_RES.iter().find_map(|re| {
        let m = re.captures(html)?;
        let raw = m.get(1).or_else(|| m.get(0))?.as_str();
        Some(raw.split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

pub(super) fn form(params: &[(String, String)]) -> Vec<(&str, &str)> {
    params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

/// Submit the CAS "ignoreAndContinue" form when a password-expiry interstitial appears.
pub(super) async fn bypass_password_expiry(http: &Http, resp: &Resp, text: &str) -> Result<Option<Resp>> {
    if !text.contains("continueForm") && !text.contains("ignoreAndContinue") {
        return Ok(None);
    }
    let execution = extract_execution(text);
    let url = resp.url.split('?').next().unwrap_or_default().to_owned();
    let next = http.post_form(&url, &[("execution", execution.as_str()), ("_eventId", "ignoreAndContinue")]).await?;
    Ok(Some(next))
}

async fn captcha_image(http: &Http, url: &str) -> Result<Resp> {
    // The server re-renders the challenge on every fetch; only the latest image matches the expected answer.
    let resp = http.get(url).await?;
    if resp.status >= 400 {
        return Err(BuaaError::Other(format!("验证码图片获取失败 (状态 {})", resp.status)));
    }
    Ok(resp)
}

struct PendingCaptcha<'a> {
    key: &'a str,
    state: Value,
    image_url: &'a str,
}

/// Keep the challenge page for the manual answer, store the image and notify once.
async fn store_captcha(
    app: &App,
    http: &Http,
    net: Net,
    pending: PendingCaptcha<'_>,
    (kind, id): (String, String),
    image: Option<Resp>,
    reason: Option<String>,
) -> Result<()> {
    let image = match image {
        Some(image) => image,
        None => captcha_image(http, pending.image_url).await?,
    };
    // A fresh GET /login would issue a new captcha id, so keep the challenge page.
    save_state(app, pending.key, &pending.state)?;
    save_cookies(app, net, &http.jar)?;
    let reason = reason.map(|r| translate_error(&r));
    app.with_account(|c, a| {
        let first = a.auth_status != "captcha_required";
        a.auth_status = "captcha_required".into();
        a.auth_error = Some(reason.clone().unwrap_or_else(|| "统一认证需要验证码".into()));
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
                format!("统一认证需要验证码{reason_line}"),
            ),
        )
    })??;
    Ok(())
}

/// Detect and automatically recognize a captcha challenge, or persist it for manual entry.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_captcha(
    app: &App,
    http: &Http,
    net: Net,
    pending_key: &str,
    page: &str,
    page_url: Option<&str>,
    image_url_for: impl Fn(&str) -> String,
    recognized: &mut usize,
    error: Option<&str>,
) -> Result<Option<String>> {
    let Some(challenge) = detect_captcha(page) else {
        return Ok(None);
    };
    let image_url = image_url_for(&challenge.1);
    let mut answer = None;
    let mut image = None;
    while answer.is_none() && *recognized < MAX_AUTO_CAPTCHA {
        *recognized += 1;
        let resp = captcha_image(http, &image_url).await?;
        answer = captcha::recognize_async(resp.body.clone()).await;
        image = Some(resp);
    }
    if let Some(code) = answer {
        return Ok(Some(code));
    }
    let message = match error {
        Some(_) if *recognized > 0 => "验证码自动识别未通过".to_owned(),
        Some(e) => translate_error(e),
        None => "需要图形验证码".to_owned(),
    };
    let state = match page_url {
        Some(url) => json!({"html": page, "captcha_id": challenge.1, "url": url}),
        None => json!({"html": page, "captcha_id": challenge.1}),
    };
    let pending = PendingCaptcha { key: pending_key, state, image_url: &image_url };
    store_captcha(app, http, net, pending, challenge, image, error.map(str::to_owned)).await?;
    Err(BuaaError::Captcha(message))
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
        let base = "https://sso.buaa.edu.cn/login?service=abc";
        assert_eq!(
            form_action(r#"<form method="post" action="login"></form>"#, base).as_deref(),
            Some("https://sso.buaa.edu.cn/login")
        );
        assert_eq!(form_action("<form></form>", base).as_deref(), Some(base));
    }
}
