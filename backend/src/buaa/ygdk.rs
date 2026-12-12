//! BUAA Sunshine Clock-in (ygdk.buaa.edu.cn) progress queries.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::webvpn::{from_webvpn_url, is_vpn_gateway_url, route_url};
use super::{BuaaError, Http, Net, Result, clear_state, err, http, is_auth_wall, load_state, save_state};
use super::{looks_like_login_page, sso, state_str};
use crate::App;
use crate::util::{opt_text, parse_int, text};

const OAUTH_URL: &str = "https://app.buaa.edu.cn/uc/api/oauth/index?redirect=https%3A%2F%2Fygdk.buaa.edu.cn%2F%23%2Fhome&appid=200230221144501510&state=STATE&qrcode=1";
const LOGIN_URL: &str = "https://ygdk.buaa.edu.cn/api/Front/Clockin/User/campusAppLogin";
const FRONT_BASE: &str = "https://ygdk.buaa.edu.cn";

static META_REFRESH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta[^>]+http-equiv=["']refresh["'][^>]+content=["'][^"']*url=([^"'>\s]+)"#).unwrap()
});

#[derive(Serialize, Deserialize)]
pub struct Overview {
    pub classify_id: i64,
    pub classify_name: String,
    pub term_id: Option<i64>,
    pub term_name: Option<String>,
    pub term_count: Option<i64>,
    pub term_target: Option<i64>,
    pub week_count: Option<i64>,
    pub week_target: Option<i64>,
}

fn decode(v: &str) -> String {
    percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned()
}

fn code_from_url(raw: &str) -> Option<String> {
    let u = url::Url::parse(&from_webvpn_url(raw)).ok()?;
    if u.host_str()?.to_lowercase() != "ygdk.buaa.edu.cn" {
        return None;
    }
    let fragment_query = u.fragment().and_then(|f| f.split_once('?')).map(|(_, q)| q);
    [u.query(), fragment_query].into_iter().flatten().flat_map(|q| q.split('&')).find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "code" && !v.trim().is_empty()).then(|| decode(v.trim()))
    })
}

fn envelope(payload: &Value) -> Result<Value> {
    match parse_int(payload.get("code")) {
        Some(1) => Ok(payload.get("result").cloned().unwrap_or(Value::Null)),
        Some(-98) => Err(BuaaError::SessionExpired("阳光打卡业务会话已失效".into())),
        _ => err(opt_text(payload.get("msg"))
            .or_else(|| opt_text(payload.get("errmsg")))
            .unwrap_or_else(|| "阳光打卡请求失败".into())),
    }
}

fn state_key(net: Net) -> String {
    format!("ygdk:{}", net.as_str())
}

async fn oauth_code(http: &Http, net: Net) -> Result<String> {
    let mut current = route_url(OAUTH_URL, net);
    let mut last_status = None;
    for _ in 0..10 {
        let resp = match http.get(&current).await {
            Err(BuaaError::Timeout(e)) => return err(format!("阳光打卡 OAuth 请求超时: {e}")),
            other => other?,
        };
        last_status = Some(resp.status);
        if let Some(code) = code_from_url(&resp.url) {
            return Ok(code);
        }
        if is_vpn_gateway_url(&resp.url) {
            return Err(BuaaError::SessionExpired("WebVPN 会话已过期".into()));
        }
        if resp.status >= 400 {
            return err(format!("阳光打卡 OAuth 跳转失败 (HTTP {})", resp.status));
        }
        let body = resp.text();
        if looks_like_login_page(&body) {
            return Err(BuaaError::SessionExpired("SSO 会话已过期".into()));
        }
        let location = resp.location.clone().or_else(|| META_REFRESH.captures(&body).map(|m| m[1].trim().to_owned()));
        let Some(location) = location else { break };
        let next = super::join_url(&resp.url, &location);
        if let Some(code) = code_from_url(&next) {
            return Ok(code);
        }
        if is_vpn_gateway_url(&next) {
            return Err(BuaaError::SessionExpired("WebVPN 会话已过期".into()));
        }
        current = route_url(&from_webvpn_url(&next), net);
    }
    let detail = last_status.map(|s| format!(" (HTTP {s})")).unwrap_or_default();
    Err(BuaaError::SessionExpired(format!("阳光打卡 OAuth 跳转未获取到 code{detail}")))
}

async fn credential(app: &App, net: Net, force: bool) -> Result<(i64, String)> {
    if !force {
        let cached = load_state(app, &state_key(net));
        if let (Some(uid), token) = (parse_int(cached.get("uid")), state_str(&cached, "token"))
            && uid != 0
            && !token.is_empty()
        {
            return Ok((uid, token));
        }
    }
    let http = http(app, net, false);
    let code = oauth_code(&http, net).await?;
    let resp = http.get_query(&route_url(LOGIN_URL, net), &[("code", &code)]).await?;
    if resp.status != 200 || is_auth_wall(&resp) {
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) || is_auth_wall(&resp) {
            return Err(BuaaError::SessionExpired("阳光打卡登录重定向或会话过期".into()));
        }
        return err(format!("阳光打卡登录失败 (HTTP {})", resp.status));
    }
    let payload = resp.json().ok_or_else(|| BuaaError::Other("阳光打卡登录响应无法解析".into()))?;
    let result = envelope(&payload)?;
    let data = result.get("data").filter(|d| d.is_object()).unwrap_or(&result);
    let uid = parse_int(data.get("uid")).unwrap_or(0);
    let token = decode(text(data.get("token")).trim());
    if uid == 0 || token.is_empty() {
        return err("阳光打卡登录响应缺少 uid 或 token");
    }
    save_state(app, &state_key(net), &json!({"uid": uid, "token": token}))?;
    Ok((uid, token))
}

async fn post_form(app: &App, net: Net, path: &str, params: &[(&str, String)], with_user_id: bool) -> Result<Value> {
    let mut sso_refreshed = false;
    for attempt in 0..2 {
        let (uid, token) = match credential(app, net, attempt > 0).await {
            Err(BuaaError::SessionExpired(_)) if !sso_refreshed => {
                sso::login(app, net, None).await?;
                sso_refreshed = true;
                credential(app, net, true).await?
            }
            other => other?,
        };
        let mut form: Vec<(&str, String)> = params.to_vec();
        if with_user_id {
            form.push(("user_id", uid.to_string()));
        }
        form.push(("uid", uid.to_string()));
        form.push(("token", token));
        let http = http(app, net, true);
        let request = http
            .client
            .post(route_url(&format!("{FRONT_BASE}{path}"), net))
            .form(&form)
            .header("X-Requested-With", "XMLHttpRequest");
        let resp = match http.send(request).await {
            Err(BuaaError::Timeout(e)) => return err(format!("阳光打卡请求超时: {e}")),
            other => other?,
        };
        if resp.status != 200 || is_auth_wall(&resp) {
            clear_state(app, &state_key(net))?;
            if attempt == 0 {
                if !sso_refreshed {
                    sso::login(app, net, None).await?;
                    sso_refreshed = true;
                }
                continue;
            }
            return Err(BuaaError::SessionExpired("阳光打卡会话已失效".into()));
        }
        let payload = resp.json().ok_or_else(|| BuaaError::Other("阳光打卡响应无法解析".into()))?;
        match envelope(&payload) {
            Err(BuaaError::SessionExpired(_)) if attempt == 0 => clear_state(app, &state_key(net))?,
            Err(e) => {
                if matches!(e, BuaaError::SessionExpired(_)) {
                    clear_state(app, &state_key(net))?;
                }
                return Err(e);
            }
            ok => return ok,
        }
    }
    Err(BuaaError::SessionExpired("阳光打卡会话刷新失败".into()))
}

pub async fn overview(app: &App, net: Net) -> Result<Overview> {
    let classifies = post_form(app, net, "/api/Front/Clockin/Classify/getList", &[], false).await?;
    let rows = classifies.get("list").and_then(Value::as_array).cloned().unwrap_or_default();
    let selected = rows.iter().find(|r| text(r.get("name")).contains("体育")).or(rows.first());
    let Some((selected, classify_id)) =
        selected.and_then(|s| Some((s, parse_int(s.get("classify_id")).filter(|i| *i != 0)?)))
    else {
        return err("未获取到阳光打卡分类");
    };
    let count =
        post_form(app, net, "/api/Front/Clockin/Clockin/getCount", &[("classify_id", classify_id.to_string())], true)
            .await?;
    let term = post_form(app, net, "/api/Front/Clockin/Term/get", &[], false).await?;
    let nonzero = |v: Option<i64>| v.filter(|n| *n != 0);
    let term_count = ["term_good_count_show", "term_good_count", "term_count_show", "term_count"]
        .iter()
        .find_map(|k| parse_int(count.get(*k)));
    Ok(Overview {
        classify_id,
        classify_name: text(selected.get("name")),
        term_id: nonzero(parse_int(term.get("term_id"))).or_else(|| parse_int(term.get("id"))),
        term_name: term.get("name").and_then(Value::as_str).map(str::to_owned),
        term_count,
        term_target: nonzero(parse_int(count.get("term_num"))).or_else(|| parse_int(selected.get("term_num"))),
        week_count: parse_int(count.get("week_count")),
        week_target: nonzero(parse_int(count.get("week_num"))).or_else(|| parse_int(selected.get("week_num"))),
    })
}
