//! Unified BUAA SSO (CAS) and Sangfor VPN login with interactive captcha recovery.

use std::collections::HashMap;
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use rsa::{BoxedUint, PublicKey};
use serde_json::json;

use super::webvpn::{SANGFOR_VPN_GATEWAY, is_vpn_gateway_url, route_url};
use super::{BuaaError, Captcha, Http, Net, Resp, Result, clear_state, http, load_state};
use super::{looks_like_login_page, save_cookies, save_state, state_str};
use crate::App;
use crate::notify::{self, Notice};
use crate::util::{now, random_hex};

const SSO_LOGIN_URL: &str = "https://sso.buaa.edu.cn/login";
const SSO_CAPTCHA_URL: &str = "https://sso.buaa.edu.cn/captcha";
const UC_ACTIVATE_URL: &str =
    "https://uc.buaa.edu.cn/api/login?target=https%3A%2F%2Fuc.buaa.edu.cn%2F%23%2Fuser%2Flogin";
const UC_USERINFO_URL: &str = "https://uc.buaa.edu.cn/api/uc/userinfo";
const SANGFOR_CAPTCHA_ERROR_CODES: [&str; 4] = ["20023", "20041", "20043", "20053"];

fn sangfor(path: &str) -> String {
    format!("{SANGFOR_VPN_GATEWAY}{path}")
}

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

fn parse_sangfor_xml(text: &str) -> HashMap<String, String> {
    roxmltree::Document::parse(text.trim())
        .map(|doc| {
            doc.root_element()
                .children()
                .filter(|n| n.is_element())
                .map(|n| (n.tag_name().name().to_owned(), n.text().unwrap_or("").trim().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// RSA PKCS#1 v1.5 encryption of "<password>_<csrf>" with the Sangfor public key, hex encoded.
fn encrypt_sangfor_password(password: &str, csrf: &str, key_hex: &str, exp: &str) -> Result<String> {
    let invalid = || BuaaError::LoginFailed("vpn.buaa.edu.cn RSA 公钥无效".into());
    let padded = if key_hex.len() % 2 == 1 { format!("0{key_hex}") } else { key_hex.to_owned() };
    let modulus = hex::decode(padded).map_err(|_| invalid())?;
    let exponent: u64 = exp.parse().unwrap_or(65537);
    let key = PublicKey::new(
        BoxedUint::from_be_slice_vartime(&modulus),
        BoxedUint::from_be_slice_vartime(&exponent.to_be_bytes()),
    )
    .map_err(|_| invalid())?;
    let sealed = key.pkcs1v15_encrypt(format!("{password}_{csrf}").as_bytes()).map_err(|_| invalid())?;
    Ok(hex::encode(sealed))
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

/// Store the challenge and notify once when the account first needs a captcha.
async fn require_captcha(
    app: &App,
    http: &Http,
    net: Net,
    image_url: &str,
    (kind, id): (&str, String),
    reason: Option<String>,
    message: String,
) -> BuaaError {
    let image = match http.get(image_url).await {
        Ok(resp) if resp.status < 400 => resp,
        Ok(resp) => return BuaaError::Other(format!("验证码图片获取失败 (HTTP {})", resp.status)),
        Err(e) => return e,
    };
    if net == Net::VpnBuaa
        && let Some(twfid) = http.jar.get("TWFID")
    {
        http.jar.pin_twfid(&twfid);
    }
    if let Err(e) = save_cookies(app, net, &http.jar) {
        return e;
    }
    let reason = reason.map(|r| translate_error(&r));
    let marked = app.with_account(|c, a| {
        let first = a.auth_status != "captcha_required";
        a.auth_status = "captcha_required".into();
        a.auth_error = Some(reason.clone().unwrap_or_else(|| "统一认证需要输入验证码".into()));
        a.captcha = Some(Captcha {
            id: id.clone(),
            kind: kind.into(),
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
    });
    match marked {
        Ok(Ok(_)) => BuaaError::Captcha(message),
        Ok(Err(e)) | Err(e) => e.into(),
    }
}

async fn sso_captcha(
    app: &App,
    http: &Http,
    net: Net,
    page: &str,
    (kind, id): (String, String),
    error: Option<String>,
    message: &str,
) -> BuaaError {
    // A fresh GET /login would issue a new captcha id, so keep the challenge page.
    let pending = json!({"html": page, "captcha_id": id});
    if let Err(e) = save_state(app, &format!("sso_pending:{}", net.as_str()), &pending) {
        return e;
    }
    let image_url = route_url(&format!("{SSO_CAPTCHA_URL}?captchaId={id}"), net);
    let message = error.clone().unwrap_or_else(|| message.into());
    require_captcha(app, http, net, &image_url, (&kind, id), error, message).await
}

async fn sangfor_captcha(
    app: &App,
    http: &Http,
    net: Net,
    csrf: &str,
    rsa_key: &str,
    rsa_exp: &str,
    error: Option<String>,
) -> BuaaError {
    let pending = json!({"csrf_rand_code": csrf, "rsa_key": rsa_key, "rsa_exp": rsa_exp});
    if let Err(e) = save_state(app, &format!("vpn_pending:{}", net.as_str()), &pending) {
        return e;
    }
    let image_url = sangfor(&format!("/por/rand_code.csp?rnd={}", random_hex(4)));
    let message = error.unwrap_or_else(|| "vpn.buaa.edu.cn 需要输入验证码".into());
    let id = format!("vpn-{}", random_hex(6));
    require_captcha(app, http, net, &image_url, ("sangfor_vpn", id), Some(message.clone()), message).await
}

/// Ensure the Sangfor SSL VPN session; returns whether `captcha` was consumed here.
async fn sangfor_login(
    app: &App,
    http: &Http,
    net: Net,
    student_id: &str,
    password: &str,
    captcha: Option<&str>,
    force: bool,
) -> Result<bool> {
    let pending_key = format!("vpn_pending:{}", net.as_str());
    let pending = load_state(app, &pending_key);
    let (csrf, rsa_key, rsa_exp);
    if pending.is_object() && captcha.is_some() && !force {
        csrf = state_str(&pending, "csrf_rand_code");
        rsa_key = state_str(&pending, "rsa_key");
        rsa_exp = Some(state_str(&pending, "rsa_exp")).filter(|e| !e.is_empty()).unwrap_or("65537".into());
    } else {
        if !force && http.jar.get("TWFID").is_some() {
            let tq = parse_sangfor_xml(&http.get(&sangfor("/por/timequery.csp?apiversion=1")).await?.text());
            let alive = tq.get("data").and_then(|d| d.trim().parse::<u64>().ok()).is_some_and(|ttl| ttl > 0);
            if tq.get("ErrorCode").map(String::as_str) == Some("1") && alive {
                let twfid = tq.get("twfID").cloned().filter(|t| !t.is_empty());
                http.jar.pin_twfid(&twfid.or_else(|| http.jar.get("TWFID")).unwrap_or_default());
                return Ok(false);
            }
        }
        let mut fetch = HashMap::new();
        for (path, label) in
            [("/por/login_auth.csp?apiversion=1", "登录初始化"), ("/public/psw_config?apiversion=1", "获取密码配置")]
        {
            let resp = http.get(&sangfor(path)).await?;
            if resp.status >= 400 {
                return Err(BuaaError::LoginFailed(format!("vpn.buaa.edu.cn {label}失败 (HTTP {})", resp.status)));
            }
            fetch.insert(label, parse_sangfor_xml(&resp.text()));
        }
        let (auth, cfg) = (&fetch["登录初始化"], &fetch["获取密码配置"]);
        let pick = |k: &str| cfg.get(k).filter(|v| !v.is_empty()).or_else(|| auth.get(k)).cloned().unwrap_or_default();
        csrf = pick("CSRF_RAND_CODE");
        rsa_key = pick("RSA_ENCRYPT_KEY");
        rsa_exp = Some(pick("RSA_ENCRYPT_EXP")).filter(|e| !e.is_empty()).unwrap_or("65537".into());
        if rsa_key.is_empty() || csrf.is_empty() {
            return Err(BuaaError::LoginFailed("vpn.buaa.edu.cn 登录配置缺少 RSA 公钥或随机码".into()));
        }
        let need_captcha =
            cfg.get("USE_RAND_CODE").is_some_and(|v| v == "1") || auth.get("RndImg").is_some_and(|v| v == "1");
        if need_captcha && captcha.is_none() {
            return Err(sangfor_captcha(app, http, net, &csrf, &rsa_key, &rsa_exp, None).await);
        }
    }
    let used_captcha = captcha.is_some();

    let encrypted = encrypt_sangfor_password(password, &csrf, &rsa_key, &rsa_exp)?;
    let resp = http
        .post_form(
            &sangfor("/por/login_psw.csp?anti_replay=1&encrypt=1&apiversion=1"),
            &[
                ("mitm_result", ""),
                ("svpn_req_randcode", &csrf),
                ("svpn_name", student_id),
                ("svpn_password", &encrypted),
                ("svpn_rand_code", captcha.unwrap_or("")),
            ],
        )
        .await?;
    let login = parse_sangfor_xml(&resp.text());
    let field = |k: &str| login.get(k).cloned().filter(|v| !v.is_empty());
    let code = field("ErrorCode").unwrap_or_default();
    if code == "1" || code == "20021" {
        let twfid = field("TwfID").or_else(|| http.jar.get("TWFID")).unwrap_or_default();
        http.jar.pin_twfid(&twfid);
        clear_state(app, &pending_key)?;
        save_cookies(app, net, &http.jar)?;
        return Ok(used_captcha);
    }
    if SANGFOR_CAPTCHA_ERROR_CODES.contains(&code.as_str()) {
        let next_csrf = field("CSRF_RAND_CODE").unwrap_or(csrf);
        let msg = field("Note").or_else(|| field("Message")).unwrap_or_else(|| "vpn.buaa.edu.cn 需要输入验证码".into());
        let error = used_captcha.then_some(msg);
        return Err(sangfor_captcha(app, http, net, &next_csrf, &rsa_key, &rsa_exp, error).await);
    }
    clear_state(app, &pending_key)?;
    let msg = field("Message").or_else(|| field("Note")).unwrap_or_else(|| {
        let code = if code.is_empty() { resp.status.to_string() } else { code };
        format!("vpn.buaa.edu.cn 登录失败 (ErrorCode={code})")
    });
    mark_login_failed(app, &msg)?;
    Err(BuaaError::LoginFailed(translate_error(&msg)))
}

async fn finish_login(app: &App, http: &Http, net: Net) -> Result<Option<String>> {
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

/// Log in to SSO (and Sangfor VPN when needed); returns the display name if known.
pub async fn login(app: &App, net: Net, captcha: Option<&str>) -> Result<Option<String>> {
    let account = app.account();
    let password = account.password.as_deref().and_then(|p| app.cipher.decrypt(p));
    let (student_id, Some(password)) = (account.student_id, password) else {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    };
    if student_id.is_empty() {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    }
    let http = http(app, net, false);
    let mut sso_captcha_code = captcha;
    if net == Net::VpnBuaa && sangfor_login(app, &http, net, &student_id, &password, captcha, false).await? {
        sso_captcha_code = None;
    }

    let login_url = route_url(SSO_LOGIN_URL, net);
    let pending_key = format!("sso_pending:{}", net.as_str());
    let mut html = String::new();
    if sso_captcha_code.is_some() {
        // Resume the challenge-issuing page so the typed code matches its captcha id.
        html = state_str(&load_state(app, &pending_key), "html");
    }
    if html.is_empty() {
        let mut resp = http.get(&login_url).await?;
        if net == Net::VpnBuaa && resp.is_redirect() && is_vpn_gateway_url(resp.location.as_deref().unwrap_or_default())
        {
            // Cached TWFID was rejected by the WebVPN reverse proxy; re-auth Sangfor once.
            sangfor_login(app, &http, net, &student_id, &password, sso_captcha_code, true).await?;
            sso_captcha_code = None;
            resp = http.get(&login_url).await?;
        }
        if resp.status >= 400 {
            return Err(BuaaError::LoginFailed(format!("统一认证登录页返回 HTTP {}", resp.status)));
        }
        html = resp.text();
        if resp.is_redirect() {
            // Already logged in through cookies: CAS redirects straight to the service.
            let followed = follow_redirects(&http, resp).await?;
            if !looks_like_login_page(&followed.text()) && !is_vpn_gateway_url(&followed.url) {
                return finish_login(app, &http, net).await;
            }
        }
        if let Some(challenge) = detect_captcha(&html) {
            return Err(sso_captcha(app, &http, net, &html, challenge, None, "登录需要输入图形验证码").await);
        }
    }

    let params = build_login_params(&html, &student_id, &password, sso_captcha_code);
    let resp = http.post_form(&login_url, &form(&params)).await?;
    let last = follow_redirects_and_password_expiry(&http, resp).await?;
    let text = last.text();
    let error = find_login_error(&text);
    if last.status >= 400 || error.is_some() {
        if let Some(challenge) = detect_captcha(&text) {
            let msg = "验证码校验未通过，请重新输入";
            return Err(sso_captcha(app, &http, net, &text, challenge, error, msg).await);
        }
        clear_state(app, &pending_key)?;
        let reason =
            error.map(|e| translate_error(&e)).unwrap_or_else(|| format!("统一认证失败 (HTTP {})", last.status));
        mark_login_failed(app, &reason)?;
        return Err(BuaaError::LoginFailed(reason));
    }
    finish_login(app, &http, net).await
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
