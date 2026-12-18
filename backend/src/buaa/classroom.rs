//! BUAA iClass classroom schedule and scan-code sign-in.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use rand::seq::IndexedRandom;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;

use super::webvpn::{from_webvpn_url, is_vpn_gateway_url, route_url};
use super::{BuaaError, Http, Net, Result, clear_state, err, http, load_state, save_state, state_str};
use super::{ibuaa, looks_like_login_page, sso};
use crate::App;
use crate::util::{parse_int, text};

const ENTRY_URL: &str = "https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter";
const LOGIN_URL: &str = "https://iclass.buaa.edu.cn:8347/app/user/login.action";
const TODAY_URL: &str = "https://iclass.buaa.edu.cn:8347/app/course/get_stu_course_sched.action";
const SCAN_URL: &str = "http://iclass.buaa.edu.cn:8081/eschool/app/course/stu_scan_sign.action";
const TIMESTAMP_DIRECT_URL: &str = "http://iclass.buaa.edu.cn:8081/app/common/get_timestamp.action";
const TIMESTAMP_WEBVPN_URL: &str = "https://iclass.buaa.edu.cn:8347/app/common/get_timestamp.action";

// QR scan auth: the user scans once and the sign finishes server-side.
const QYWX_BASE_URL: &str = "https://qywx.buaa.edu.cn";
const SCAN_AUTH_APPID: &str = "ww11558f83e7dcb7cb";
const SCAN_AUTH_AGENTID: &str = "1000191";
const SECRET_URL: &str = "https://iclass.buaa.edu.cn:8346/app/course/get_sign_secret.action";
const SUBMIT_URL: &str = "https://iclass.buaa.edu.cn:8346/app/course/stu_scan_sign.action";
// Authorization client used by the i北航 native session to issue the sign authorization code without a scan.
const SCAN_OAUTH_URL: &str = "https://open.weixin.qq.com/connect/oauth2/authorize?appid=ww11558f83e7dcb7cb&redirect_uri=https%3A%2F%2Ficlass.buaa.edu.cn%3A8346%2F%3Ftype%3DjumpMyCenter%23%2FMyCenter&response_type=code&scope=snsapi_base&state=STATE&agentid=1000191#wechat_redirect";

static JSONP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^[^(]*\((.*)\)\s*;?\s*$").expect("static jsonp regex"));

#[derive(Clone, Serialize, Deserialize)]
pub struct Course {
    pub course_sched_id: String,
    pub course_name: String,
    pub class_begin_time: String,
    pub class_end_time: String,
    pub sign_status: i64,
}

impl Course {
    pub fn signed(&self) -> bool {
        self.sign_status == 1
    }
}

pub struct SignResult {
    pub success: bool,
    pub already_signed: bool,
    pub message: String,
}

impl SignResult {
    fn done(message: &str) -> Self {
        Self { success: true, already_signed: false, message: message.into() }
    }
}

fn is_success(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => matches!(s.as_str(), "0" | "200") || s.eq_ignore_ascii_case("success"),
        Some(Value::Number(n)) => matches!(n.as_i64(), Some(0 | 200)),
        _ => false,
    }
}

fn host_port(url: &str) -> Option<(String, String, Option<u16>)> {
    let u = url::Url::parse(&from_webvpn_url(url)).ok()?;
    Some((u.scheme().into(), u.host_str()?.to_lowercase(), u.port()))
}

fn is_allowed_login_hop(url: &str) -> bool {
    match host_port(url) {
        Some((scheme, host, port)) if scheme == "https" => match host.as_str() {
            "iclass.buaa.edu.cn" => matches!(port, None | Some(8346 | 8347)),
            "sso.buaa.edu.cn" => port.is_none(),
            _ => false,
        },
        _ => false,
    }
}

fn final_url_is_auth(url: &str) -> bool {
    is_vpn_gateway_url(url)
        || host_port(url)
            .is_none_or(|(_, host, _)| matches!(host.as_str(), "sso.buaa.edu.cn" | "d.buaa.edu.cn" | "vpn.buaa.edu.cn"))
}

fn extract_login_name(url: &str) -> Option<String> {
    let u = url::Url::parse(&from_webvpn_url(url)).ok()?;
    u.query_pairs()
        .find(|(k, v)| k.eq_ignore_ascii_case("loginname") && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_owned())
}

fn parse_jsonp(body: &str) -> Option<Value> {
    let m = JSONP_RE.captures(body.trim())?;
    serde_json::from_str::<Value>(&m[1]).ok().filter(Value::is_object)
}

fn parse_today_courses(payload: &Value) -> Result<Vec<Course>> {
    let status = payload.get("STATUS");
    if matches!(status, Some(v) if v == 2 || v == "2") {
        return Ok(vec![]);
    }
    if !is_success(status) {
        return Err(BuaaError::SessionExpired(format!("课堂接口返回非成功状态: {status:?}")));
    }
    let rows = payload.get("result").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(rows
        .iter()
        .filter_map(|row| {
            let id =
                Some(text(row.get("courseSchedId"))).filter(|s| !s.is_empty()).unwrap_or_else(|| text(row.get("id")));
            let id = id.trim().to_owned();
            (!id.is_empty()).then(|| Course {
                course_sched_id: id,
                course_name: text(row.get("courseName")),
                class_begin_time: text(row.get("classBeginTime")),
                class_end_time: text(row.get("classEndTime")),
                sign_status: parse_int(row.get("signStatus")).unwrap_or(0),
            })
        })
        .collect())
}

fn state_key(net: Net) -> String {
    format!("iclass:{}", net.as_str())
}

async fn resolve_login_name(http: &Http, net: Net) -> Result<String> {
    let mut current = route_url(ENTRY_URL, net);
    for _ in 0..8 {
        if let Some(name) = extract_login_name(&current) {
            return Ok(name);
        }
        let resp = http.get(&current).await?;
        if let Some(name) = extract_login_name(&resp.url) {
            return Ok(name);
        }
        if looks_like_login_page(&resp.text()) || is_vpn_gateway_url(&resp.url) {
            return Err(BuaaError::SessionExpired("统一认证会话未建立或已过期".into()));
        }
        if !is_allowed_login_hop(&resp.url) {
            return err("课堂签到登录跳转到未允许的主机");
        }
        let Some(next) = resp.redirect_target() else { break };
        if let Some(name) = extract_login_name(&next) {
            return Ok(name);
        }
        if is_vpn_gateway_url(&next) {
            return Err(BuaaError::SessionExpired("校外访问会话未建立或已过期".into()));
        }
        if !is_allowed_login_hop(&next) {
            return err("课堂签到登录跳转到未允许的主机");
        }
        current = route_url(&from_webvpn_url(&next), net);
    }
    Err(BuaaError::SessionExpired("无法从课堂跳转流程解析 loginName，可能需要重新登录统一认证".into()))
}

/// (user_id, session_id) for iClass, logging in through the redirect chain when needed.
async fn credential(app: &App, net: Net, force: bool) -> Result<(String, String)> {
    if !force {
        let cached = load_state(app, &state_key(net));
        let (user, session) = (state_str(&cached, "user_id"), state_str(&cached, "session_id"));
        if !user.is_empty() && !session.is_empty() {
            return Ok((user, session));
        }
    }
    let http = http(app, net, false);
    let login_name = resolve_login_name(&http, net).await?;
    let resp = http
        .get_query(
            &route_url(LOGIN_URL, net),
            &[
                ("password", ""),
                ("phone", &login_name),
                ("userLevel", "1"),
                ("verificationType", "2"),
                ("verificationUrl", ""),
            ],
        )
        .await?;
    if resp.status != 200 {
        return err(format!("课堂业务登录失败 (状态 {})", resp.status));
    }
    let data = resp.json().ok_or_else(|| BuaaError::Other("课堂业务登录响应无法解析".into()))?;
    if !is_success(data.get("STATUS")) {
        return err("课堂业务登录返回失败状态");
    }
    let result = data.get("result").cloned().unwrap_or_default();
    let user = text(result.get("id")).trim().to_owned();
    let session = text(result.get("sessionId")).trim().to_owned();
    if user.is_empty() || session.is_empty() {
        return err("课堂登录响应缺少 user_id 或 sessionId");
    }
    save_state(app, &state_key(net), &json!({"user_id": user, "session_id": session}))?;
    Ok((user, session))
}

/// Courses for `date` (YYYYMMDD), refreshing the iClass session if expired.
pub async fn today_courses(app: &App, net: Net, date: &str) -> Result<Vec<Course>> {
    for attempt in 0..2 {
        let (user, session) = match credential(app, net, attempt > 0).await {
            Err(BuaaError::SessionExpired(_)) => {
                sso::login(app, net, None).await?;
                credential(app, net, true).await?
            }
            other => other?,
        };
        let http = http(app, net, true);
        let request = http
            .client
            .get(route_url(TODAY_URL, net))
            .query(&[("id", user.as_str()), ("dateStr", date)])
            .header("sessionId", session);
        let resp = http.send_get(request).await?;
        if resp.status != 200 || final_url_is_auth(&resp.url) {
            clear_state(app, &state_key(net))?;
            if attempt == 0 {
                sso::login(app, net, None).await?;
                continue;
            }
            return Err(BuaaError::SessionExpired("课堂课程查询认证失效".into()));
        }
        let data = resp.json().ok_or_else(|| BuaaError::Other("课堂课程响应无法解析".into()))?;
        match parse_today_courses(&data) {
            Err(BuaaError::SessionExpired(_)) if attempt == 0 => clear_state(app, &state_key(net))?,
            Err(e) => {
                clear_state(app, &state_key(net))?;
                return Err(e);
            }
            ok => return ok,
        }
    }
    Ok(vec![])
}

async fn fetch_sign_timestamp(app: &App, net: Net) -> Result<i64> {
    let upstream = if net == Net::Direct { TIMESTAMP_DIRECT_URL } else { TIMESTAMP_WEBVPN_URL };
    let resp = http(app, net, false).get(&route_url(upstream, net)).await?;
    if final_url_is_auth(&resp.url) {
        return Err(BuaaError::SessionExpired("扫码签到时间戳接口认证失效".into()));
    }
    if let Some(target) = resp.redirect_target().filter(|_| resp.is_redirect()) {
        if final_url_is_auth(&target) {
            return Err(BuaaError::SessionExpired("扫码签到时间戳接口认证失效".into()));
        }
        return err(format!("扫码签到时间戳接口异常跳转 (状态 {})", resp.status));
    }
    if resp.status != 200 {
        return err(format!("扫码签到时间戳接口失败 (状态 {})", resp.status));
    }
    let data = resp.json().ok_or_else(|| BuaaError::Other("扫码签到时间戳响应无法解析".into()))?;
    if !is_success(data.get("STATUS")) {
        return err(format!("扫码签到时间戳接口返回失败状态: {:?}", data.get("STATUS")));
    }
    let value = data.get("timestamp").or_else(|| data.get("result").and_then(|r| r.get("timestamp")));
    parse_int(value).filter(|t| *t > 0).ok_or_else(|| BuaaError::Other("扫码签到时间戳响应缺少有效 timestamp".into()))
}

/// The current scan-sign QR payload (url, platform timestamp).
pub async fn sign_qr(app: &App, net: Net, course_sched_id: &str) -> Result<(String, i64)> {
    let id = course_sched_id.trim();
    if id.is_empty() {
        return Err(BuaaError::Terminal("课程安排 ID 为空".into()));
    }
    let timestamp = match fetch_sign_timestamp(app, net).await {
        Err(BuaaError::SessionExpired(_)) => {
            sso::login(app, net, None).await?;
            fetch_sign_timestamp(app, net).await?
        }
        other => other?,
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("courseSchedId", id)
        .append_pair("timestamp", &timestamp.to_string())
        .finish();
    Ok((format!("{SCAN_URL}?{query}"), timestamp))
}

/// Issue a QR-login key; returns (key, image).
pub async fn start_scan_auth() -> Result<(String, String)> {
    let http = Http::plain(20);
    let resp = http
        .get_query(
            &format!("{QYWX_BASE_URL}/wwopen/sso/getQRCodeKey"),
            &[("appid", SCAN_AUTH_APPID), ("agentid", SCAN_AUTH_AGENTID), ("redirect_uri", ENTRY_URL)],
        )
        .await?;
    let data = parse_jsonp(&resp.text()).unwrap_or_default();
    let key = text(data.get("qrcode_key")).trim().to_owned();
    if resp.status != 200 || data.get("status").and_then(Value::as_str) != Some("SUCC") || key.is_empty() {
        return err("企业微信授权二维码获取失败");
    }
    let img = http.get_query(&format!("{QYWX_BASE_URL}/wwopen/sso/qrImg"), &[("key", &key)]).await?;
    if img.status != 200 || !img.body.starts_with(b"\x89PNG") {
        return err("企业微信授权二维码图片获取失败");
    }
    Ok((key, STANDARD.encode(&img.body)))
}

/// Poll QR scan state; returns (status, auth_code once confirmed).
pub async fn poll_scan_auth(key: &str, last_status: Option<&str>) -> Result<(String, Option<String>)> {
    let mut query = vec![("key", key)];
    query.extend(last_status.map(|s| ("lastStatus", s)));
    let resp = Http::plain(20).get_query(&format!("{QYWX_BASE_URL}/wwopen/sso/l/qrConnect"), &query).await?;
    let data = parse_jsonp(&resp.text()).filter(|_| resp.status == 200);
    let data = data.ok_or_else(|| BuaaError::Other("企业微信扫码状态查询失败".into()))?;
    let code = Some(text(data.get("auth_code"))).filter(|c| !c.is_empty());
    Ok((text(data.get("status")), code))
}

async fn fetch_sign_secret(http: &Http, net: Net, code: &str) -> Result<Option<(String, String)>> {
    let resp = http.get_query(&route_url(SECRET_URL, net), &[("code", code)]).await?;
    if resp.is_redirect() || final_url_is_auth(&resp.url) {
        return Err(BuaaError::SessionExpired("扫码签到密钥接口认证失效".into()));
    }
    if resp.status == 401 {
        return Ok(None);
    }
    if resp.status != 200 {
        return err(format!("扫码签到密钥接口失败 (状态 {})", resp.status));
    }
    let data = resp.json().ok_or_else(|| BuaaError::Other("扫码签到密钥响应无法解析".into()))?;
    if !is_success(data.get("STATUS")) {
        let msg = text(data.get("ERRMSG"));
        if msg.to_lowercase().contains("code") || msg.contains("授权") {
            return Err(BuaaError::Terminal("企业微信授权码已失效".into()));
        }
        return err(format!("扫码签到密钥接口返回失败状态: {:?}", data.get("STATUS")));
    }
    let result = data.get("result").filter(|r| r.is_object()).unwrap_or(&data);
    let task = text(result.get("taskid")).trim().to_owned();
    let secret = text(result.get("signSecret")).trim().to_owned();
    if task.is_empty() || secret.is_empty() {
        return err("扫码签到密钥响应缺少 taskid 或 signSecret");
    }
    Ok(Some((task, secret)))
}

fn oauth_code_from_callback(callback: &url::Url) -> Option<String> {
    if callback.scheme() != "https"
        || callback.host_str() != Some("iclass.buaa.edu.cn")
        || callback.port() != Some(8346)
        || !callback.username().is_empty()
        || callback.password().is_some()
    {
        return None;
    }
    callback
        .query_pairs()
        .find(|(name, value)| name == "code" && !value.trim().is_empty())
        .map(|(_, value)| value.trim().to_owned())
}

/// Obtain the iClass authorization code from the i北航 native session instead of a QR scan.
async fn native_auth_code(app: &App) -> Result<String> {
    let authorization = url::Url::parse(SCAN_OAUTH_URL).map_err(|_| BuaaError::Other("扫码授权地址无效".into()))?;
    let callback = ibuaa::authorize_url(app, &authorization).await?;
    oauth_code_from_callback(&callback).ok_or_else(|| BuaaError::Other("i 北航未返回有效的 iClass 授权码".into()))
}

/// (user_id, session_id, taskid, signSecret); `code` is a scan auth code, or None for the native session.
async fn sign_material(app: &App, net: Net, code: Option<&str>) -> Result<(String, String, String, String)> {
    let (user, session) = credential(app, net, false).await?;
    let client = http(app, net, false);
    let first = match code {
        Some(code) => code.trim().to_owned(),
        None => native_auth_code(app).await?,
    };
    if let Some((task, secret)) = fetch_sign_secret(&client, net, &first).await? {
        return Ok((user, session, task, secret));
    }
    clear_state(app, &state_key(net))?;
    if code.is_some() {
        return Err(BuaaError::SessionExpired("课堂业务会话已失效".into()));
    }
    let (user, session) = credential(app, net, true).await?;
    let client = http(app, net, false);
    let code = native_auth_code(app).await?;
    match fetch_sign_secret(&client, net, &code).await? {
        Some((task, secret)) => Ok((user, session, task, secret)),
        None => {
            clear_state(app, &state_key(net))?;
            Err(BuaaError::SessionExpired("课堂业务会话已失效".into()))
        }
    }
}

/// Best-effort readback after a sign write; a negative result proves nothing.
async fn confirmed(app: &App, net: Net, id: &str, date: &str) -> Option<SignResult> {
    let courses = today_courses(app, net, date).await.ok()?;
    courses
        .iter()
        .any(|c| c.course_sched_id == id && c.signed())
        .then(|| SignResult::done("课堂签到成功（平台已确认）"))
}

async fn unknown(app: &App, net: Net, id: &str, date: &str, msg: &str) -> Result<SignResult> {
    confirmed(app, net, id, date).await.ok_or_else(|| BuaaError::OutcomeUnknown(msg.into()))
}

async fn not_done(app: &App, net: Net, id: &str, date: &str) -> Result<SignResult> {
    Ok(confirmed(app, net, id, date).await.unwrap_or(SignResult {
        success: false,
        already_signed: false,
        message: "签到未完成".into(),
    }))
}

/// Sign in without any scan authorization: the iClass authorization code comes from the i北航 native session.
pub async fn auto_sign(app: &App, net: Net, id: &str, date: &str) -> Result<SignResult> {
    scan_sign(app, net, id, None, date).await
}

/// Complete the scan-sign server-side with an authorization code (from scan auth, or native when None).
pub async fn scan_sign(app: &App, net: Net, id: &str, code: Option<&str>, date: &str) -> Result<SignResult> {
    if code.is_some_and(|code| code.trim().is_empty()) {
        return Err(BuaaError::Terminal("缺少企业微信授权码".into()));
    }
    let courses = today_courses(app, net, date).await?;
    let Some(target) = courses.iter().find(|c| c.course_sched_id == id) else {
        return Err(BuaaError::Terminal("当日课表中未找到该课程安排".into()));
    };
    if target.signed() {
        return Ok(SignResult { success: true, already_signed: true, message: "该课程已签到".into() });
    }

    let (user, session, task, secret) = sign_material(app, net, code).await?;
    let http = http(app, net, false);
    let timestamp = fetch_sign_timestamp(app, net).await?.to_string();
    let alphabet: Vec<char> = ('a'..='z').chain('A'..='Z').chain('0'..='9').collect();
    let nonce: String = (0..8).map(|_| *alphabet.choose(&mut rand::rng()).expect("non-empty alphabet")).collect();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(format!("JYDSIGN{task}{nonce}stu_scan_sign").as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    let request = http
        .client
        .post(route_url(SUBMIT_URL, net))
        .query(&[
            ("courseSchedId", id),
            ("timestamp", &timestamp),
            ("id", &user),
            ("taskid", &task),
            ("nonce", &nonce),
            ("signature", &signature),
        ])
        .header("sessionid", session);
    let resp = match http.send_post(request).await {
        Err(BuaaError::Timeout(_)) => return unknown(app, net, id, date, "课堂签到请求超时，结果待确认").await,
        other => other?,
    };
    if let Some(target) = resp.redirect_target().filter(|_| resp.is_redirect()) {
        if target.contains("error.jsp") {
            return confirmed(app, net, id, date)
                .await
                .ok_or_else(|| BuaaError::Terminal("学校拒绝了该签到请求".into()));
        }
        let msg = format!("课堂签到异常跳转 (状态 {})，结果待确认", resp.status);
        return unknown(app, net, id, date, &msg).await;
    }
    if resp.status != 200 {
        return unknown(app, net, id, date, "课堂签到响应异常，结果待确认").await;
    }
    let Some(body) = resp.json() else {
        return unknown(app, net, id, date, "课堂签到响应无法解析，结果待确认").await;
    };
    let action = match body.get("STATUS") {
        Some(Value::String(s)) if s.eq_ignore_ascii_case("success") => Some(0),
        status => parse_int(status),
    };
    let Some(action) = action else {
        let msg = format!("课堂签到返回未知状态: {:?}", body.get("STATUS"));
        return unknown(app, net, id, date, &msg).await;
    };
    if action != 0 && action != 200 {
        let msg = text(body.get("ERRMSG"));
        if msg.contains("过期") || msg.contains("时间") || msg.to_lowercase().contains("timestamp") {
            let msg = if msg.is_empty() { "签到已过期".into() } else { msg };
            return confirmed(app, net, id, date).await.ok_or(BuaaError::Terminal(msg));
        }
        return not_done(app, net, id, date).await;
    }
    match parse_int(body.get("result").and_then(|r| r.get("stuSignStatus"))) {
        Some(1) => Ok(SignResult::done("课堂签到成功")),
        Some(0) => not_done(app, net, id, date).await,
        _ => unknown(app, net, id, date, "课堂签到响应缺少 stuSignStatus，结果待确认").await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_oauth_callback_requires_iclass_and_code() {
        let ok = url::Url::parse("https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter&code=abc123#/MyCenter").unwrap();
        assert_eq!(oauth_code_from_callback(&ok).as_deref(), Some("abc123"));
        for bad in [
            "https://iclass.buaa.edu.cn/?code=abc",
            "http://iclass.buaa.edu.cn:8346/?code=abc",
            "https://evil.example:8346/?code=abc",
            "https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter",
            "https://iclass.buaa.edu.cn:8346/?code=",
            "https://user@iclass.buaa.edu.cn:8346/?code=abc",
        ] {
            assert_eq!(oauth_code_from_callback(&url::Url::parse(bad).unwrap()), None, "{bad}");
        }
    }
}
