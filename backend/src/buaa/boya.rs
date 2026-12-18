//! BUAA Boya (bykc.buaa.edu.cn) client, request crypto, and campus inference.

use std::sync::LazyLock;

use aes::Aes128;
use aes::cipher::KeyInit;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rand::RngExt;
use rand::seq::IndexedRandom;
use regex::Regex;
use rsa::{BoxedUint, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use super::webvpn::{from_webvpn_url, is_vpn_gateway_url, route_url};
use super::{BuaaError, Http, Net, Result, clear_state, http, is_auth_wall, load_state, save_state};
use super::{looks_like_login_page, sso, state_str};
use crate::App;
use crate::util::{Time, opt_text, parse_int, parse_sh, text, truthy};

const BASE: &str = "https://bykc.buaa.edu.cn/sscv";
const CAS_LOGIN: &str = "https://bykc.buaa.edu.cn/sscv/cas/login";
const CAS_EMPTY_TOKEN: &str = "https://bykc.buaa.edu.cn/cas-login?token=";
const REFERER: &str = "https://bykc.buaa.edu.cn/system/course-select";
const ORIGIN: &str = "https://bykc.buaa.edu.cn";
const RSA_MODULUS: &str = "e51cc4370791ac5a709eecd968d58886fd89877653a228e493e5a466e226aa612be1bd69b0722828c964ccfbc6efdbeb1fea74014435936382a6355ec3064d5e0e74c8428e84340df5939fed6022c45e08cf6c48c22bdb298b207ad9f093e9ca8e85b6a6241d257032513ba568d66dddcbe7c3d236f17c354104db7296d22c0d";
const KEY_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTWXYZabcdefhijkmnprstwxyz2345678";

static RSA_KEY: LazyLock<PublicKey> = LazyLock::new(|| {
    let n = hex::decode(RSA_MODULUS).expect("static rsa modulus");
    PublicKey::new(BoxedUint::from_be_slice_vartime(&n), BoxedUint::from_be_slice_vartime(&[1, 0, 1]))
        .expect("bykc public key")
});

/// Per-request key, sent encrypted in the `Ak` header.
struct Crypto([u8; 16]);

impl Crypto {
    fn new() -> Self {
        let mut rng = rand::rng();
        Self(std::array::from_fn(|_| *KEY_ALPHABET.choose(&mut rng).expect("non-empty alphabet")))
    }

    fn encrypt(&self, plaintext: &[u8]) -> Vec<u8> {
        let sealed = ecb::Encryptor::<Aes128>::new(&self.0.into()).encrypt_padded_vec::<Pkcs7>(plaintext);
        Value::String(STANDARD.encode(sealed)).to_string().into_bytes()
    }

    fn decrypt(&self, body: &[u8]) -> Option<Value> {
        let encoded: String = serde_json::from_slice(body).ok()?;
        let raw = STANDARD.decode(encoded).ok()?;
        let plain = ecb::Decryptor::<Aes128>::new(&self.0.into()).decrypt_padded_vec::<Pkcs7>(&raw).ok()?;
        serde_json::from_slice(&plain).ok()
    }

    fn rsa_b64(data: &[u8]) -> String {
        STANDARD.encode(RSA_KEY.pkcs1v15_encrypt(data).expect("rsa encrypt"))
    }

    /// Encrypted body plus the `Ak`/`Sk`/`Ts` signature headers.
    fn request(&self, payload: &Value) -> (Vec<u8>, [(&'static str, String); 3]) {
        let plaintext = payload.to_string();
        let digest = hex::encode(Sha1::digest(plaintext.as_bytes()));
        let headers = [
            ("Ak", Self::rsa_b64(&self.0)),
            ("Sk", Self::rsa_b64(digest.as_bytes())),
            ("Ts", crate::util::now().timestamp_millis().to_string()),
        ];
        (self.encrypt(plaintext.as_bytes()), headers)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Course {
    pub course_id: i64,
    pub name: String,
    pub location: String,
    pub category: String,
    pub sub_category: String,
    pub sign_method: String,
    pub has_autonomous_sign: bool,
    pub selected: bool,
    pub chosen_id: Option<i64>,
    pub course_start: Option<String>,
    pub course_end: Option<String>,
    pub select_start: Option<String>,
    pub select_end: Option<String>,
    pub cancel_end: Option<String>,
    pub current_count: Option<i64>,
    pub max_count: Option<i64>,
    pub campus: String,
    pub resolved_campus: String,
    pub sign_config: Value,
    pub checkin: Option<i64>,
    pub pass_status: Option<i64>,
    pub score: Option<i64>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Category {
    pub category: String,
    pub sub_category: String,
    pub required_count: i64,
    pub passed_count: i64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Stats {
    pub valid_count: i64,
    pub categories: Vec<Category>,
}

pub fn parse_dt(value: Option<&str>) -> Option<Time> {
    parse_sh(value?, &["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"])
}

/// (start, end) of the sign-in or sign-out window.
pub fn sign_window(config: &Value, sign_type: i64) -> (Option<Time>, Option<Time>) {
    let prefix = if sign_type == 1 { "sign" } else { "signOut" };
    let get = |suffix: &str| parse_dt(config.get(format!("{prefix}{suffix}")).and_then(Value::as_str));
    (get("StartDate"), get("EndDate"))
}

fn normalize_sub_category(name: &str) -> String {
    let val = name.trim();
    let val = val.split_once('|').map_or(val, |(_, rest)| rest.trim());
    if val == "劳育" { "劳动教育".into() } else { val.into() }
}

fn parse_sign_config(raw: Option<&Value>) -> Value {
    match raw {
        Some(v @ Value::Object(_)) => v.clone(),
        Some(Value::String(s)) if !s.trim().is_empty() => serde_json::from_str::<Value>(&s.replace("\\\"", "\""))
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        _ => json!({}),
    }
}

fn parse_course(raw: &Value) -> Course {
    let sign_config = parse_sign_config(raw.get("courseSignConfig"));
    let has_points = sign_config.get("signPointList").and_then(Value::as_array).is_some_and(|p| !p.is_empty());
    let has_auto = has_points || parse_int(raw.get("courseSignType")) == Some(2);
    let kind = |nested: &str, fallbacks: &[&str]| match raw.get(nested) {
        Some(k @ Value::Object(_)) => text(k.get("kindName")),
        _ => fallbacks.iter().map(|f| text(raw.get(*f))).find(|s| !s.is_empty()).unwrap_or_default(),
    };
    let campus = match raw.get("courseCampusList") {
        Some(Value::Array(items)) => {
            items.iter().map(|x| text(Some(x))).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(",")
        }
        other => text(other),
    };
    let selected = raw.get("selected").or_else(|| raw.get("isSelected"));
    let mut course = Course {
        course_id: parse_int(raw.get("id")).unwrap_or(0),
        name: opt_text(raw.get("courseName")).unwrap_or_else(|| text(raw.get("name"))),
        location: text(raw.get("coursePosition")),
        category: kind("courseNewKind1", &["courseKind"]),
        sub_category: normalize_sub_category(&kind("courseNewKind2", &["kindName", "courseKind"])),
        sign_method: if has_auto { "自主签到" } else { "常规签到" }.into(),
        has_autonomous_sign: has_auto,
        selected: truthy(selected),
        chosen_id: parse_int(raw.get("chosenCourseId")),
        course_start: opt_text(raw.get("courseStartDate")),
        course_end: opt_text(raw.get("courseEndDate")),
        select_start: opt_text(raw.get("courseSelectStartDate")),
        select_end: opt_text(raw.get("courseSelectEndDate")),
        cancel_end: opt_text(raw.get("courseCancelEndDate")),
        current_count: parse_int(raw.get("courseCurrentCount")),
        max_count: parse_int(raw.get("courseMaxCount")),
        campus,
        sign_config,
        checkin: parse_int(raw.get("checkin")),
        pass_status: parse_int(raw.get("pass")),
        score: parse_int(raw.get("score")),
        ..Default::default()
    };
    course.resolved_campus = infer_campus(&course);
    course
}

fn parse_chosen_course(raw: &Value) -> Course {
    let Some(Value::Object(info)) = raw.get("courseInfo") else { return parse_course(raw) };
    let mut merged: Map<String, Value> = info.clone();
    merged.insert("selected".into(), Value::Bool(true));
    merged.insert("chosenCourseId".into(), raw.get("id").cloned().unwrap_or(Value::Null));
    for key in ["selectDate", "checkin", "score", "pass", "signInfo"] {
        if let Some(v) = raw.get(key) {
            merged.insert(key.into(), v.clone());
        }
    }
    parse_course(&Value::Object(merged))
}

fn parse_statistics(raw: &Value) -> Stats {
    let mut categories = vec![];
    if let Some(Value::Object(stat)) = raw.get("statistical") {
        for (cat_key, children) in stat {
            let Value::Object(children) = children else { continue };
            let category = cat_key.split_once('|').map_or(cat_key.as_str(), |(_, c)| c).to_owned();
            for (sub_key, entry) in children.iter().filter(|(_, e)| e.is_object()) {
                categories.push(Category {
                    category: category.clone(),
                    sub_category: normalize_sub_category(sub_key),
                    required_count: parse_int(entry.get("assessmentCount")).unwrap_or(0),
                    passed_count: parse_int(entry.get("completeAssessmentCount")).unwrap_or(0),
                });
            }
        }
    }
    Stats { valid_count: parse_int(raw.get("validCount")).unwrap_or(0), categories }
}

static SHAHE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:J\d+|SH\d+|教\d+|实\d+)-\d+").expect("static shahe regex"));
static XUEYUANLU_MAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)主(?:楼|南|北|中|东|西|[A-Za-z])?\d+").expect("static xueyuanlu main regex"));
static XUEYUANLU_WING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9])[A-H]\d{3}(?:$|[^-\dA-Za-z])").expect("static xueyuanlu wing regex")
});
const XUEYUANLU_KEYWORDS: [&str; 13] = [
    "晨兴音乐厅",
    "音乐厅",
    "新主楼",
    "学术交流厅",
    "如心",
    "知行",
    "校史馆",
    "校友之家",
    "逸夫馆",
    "绿园",
    "教学（三）",
    "（三）",
    "(三)",
];

/// Actual campus: prefer one explicit open campus, then fall back to the location text.
fn infer_campus(course: &Course) -> String {
    let campuses: Vec<&str> = course.campus.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
    if let [only] = campuses[..]
        && !only.contains("全部")
    {
        return [("沙河", "沙河校区"), ("学院路", "学院路校区"), ("杭州", "杭州校区")]
            .iter()
            .find(|(k, _)| only.contains(k))
            .map_or(only, |(_, v)| v)
            .into();
    }
    let loc = course.location.trim();
    for (k, v) in [("沙河", "沙河校区"), ("学院路", "学院路校区"), ("杭州", "杭州校区")] {
        if loc.contains(k) {
            return v.into();
        }
    }
    if loc.contains("咏曼") || SHAHE_CODE.is_match(loc) {
        return "沙河校区".into();
    }
    if XUEYUANLU_KEYWORDS.iter().any(|k| loc.contains(k))
        || XUEYUANLU_MAIN.is_match(loc)
        || XUEYUANLU_WING.is_match(loc)
    {
        return "学院路校区".into();
    }
    if loc.contains("线上") || loc.contains("网络") {
        return "线上".into();
    }
    let name = course.name.trim();
    if name.contains("杭州") {
        return "杭州校区".into();
    }
    match (name.contains("沙河"), name.contains("学院路")) {
        (true, false) => return "沙河校区".into(),
        (false, true) => return "学院路校区".into(),
        _ => {}
    }
    if campuses.len() > 1 {
        return campuses.join(",");
    }
    if course.campus.is_empty() || course.campus.contains("全部") {
        "全部校区".into()
    } else {
        course.campus.clone()
    }
}

pub fn matches_campus(course: &Course, user_campus: &str) -> bool {
    let resolved = course.resolved_campus.as_str();
    let campus = course.campus.as_str();
    let combined = format!("{} {} {}", course.name, course.location, campus);
    let open_to = |k: &str| campus.contains("全部") || campus.is_empty() || campus.contains(k);
    if user_campus.contains("杭州") {
        match resolved {
            "杭州校区" => true,
            "沙河校区" | "学院路校区" => false,
            _ => combined.contains("杭州"),
        }
    } else if user_campus.contains("沙河") {
        match resolved {
            "沙河校区" => true,
            "学院路校区" | "杭州校区" => false,
            _ => open_to("沙河"),
        }
    } else if user_campus.contains("学院路") {
        match resolved {
            "学院路校区" => true,
            "沙河校区" | "杭州校区" => false,
            _ => open_to("学院路"),
        }
    } else {
        // 北京 = 学院路 + 沙河
        match resolved {
            "杭州校区" => false,
            "沙河校区" | "学院路校区" => true,
            _ if !campus.is_empty() && !campus.contains("全部") => {
                ["学院路", "沙河", "北京"].iter().any(|k| campus.contains(k))
            }
            _ => !combined.contains("杭州"),
        }
    }
}

/// A random point inside one configured sign point's radius.
pub fn sign_coordinates(config: &Value) -> Result<(f64, f64)> {
    let points: Vec<(f64, f64, f64)> = config
        .get("signPointList")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let radius = p.get("radius").and_then(Value::as_f64).filter(|r| *r != 0.0).unwrap_or(10.0);
            Some((p.get("lat")?.as_f64()?, p.get("lng")?.as_f64()?, radius))
        })
        .collect();
    let mut rng = rand::rng();
    let &(lat, lng, radius) =
        points.choose(&mut rng).ok_or_else(|| BuaaError::Terminal("课程平台缺少自主签到地点配置".into()))?;
    if radius <= 0.0 {
        return Ok((lat, lng));
    }
    let distance = radius * rng.random::<f64>().sqrt() * 0.65;
    let theta = rng.random::<f64>() * std::f64::consts::TAU;
    let dlat = distance * theta.sin() / 111_320.0;
    let dlng = distance * theta.cos() / (111_320.0 * lat.to_radians().cos().max(0.2));
    Ok((lat + dlat, lng + dlng))
}

fn token_from_url(url: &str) -> Option<String> {
    let u = url::Url::parse(&from_webvpn_url(url)).ok()?;
    u.query_pairs().find(|(k, v)| k == "token" && !v.is_empty()).map(|(_, v)| v.into_owned())
}

fn map_error(msg: &str, status: &Value) -> BuaaError {
    if text(Some(status)) == "98005399" || msg.contains("会话已失效") || msg.contains("重新登录") {
        return BuaaError::SessionExpired(if msg.is_empty() { "博雅会话已失效".into() } else { msg.into() });
    }
    const TERMINAL: [&str; 10] = [
        "容量已满",
        "人数已满",
        "名额已满",
        "选课上限",
        "达到上限",
        "未到选课时间",
        "不在选课时间",
        "已选",
        "重复选择",
        "选课已结束",
    ];
    if TERMINAL.iter().any(|k| msg.contains(k)) {
        return BuaaError::Terminal(msg.into());
    }
    BuaaError::Other(format!("博雅接口错误 (status={status}): {msg}"))
}

fn state_key(net: Net) -> String {
    format!("bykc:{}", net.as_str())
}

async fn follow_for_token(http: &Http, start: String, net: Net) -> Result<Option<String>> {
    let mut current = start;
    for _ in 0..10 {
        let resp = http.get(&current).await?;
        let token = token_from_url(&resp.url).or_else(|| resp.location.as_deref().and_then(token_from_url));
        if token.is_some() {
            return Ok(token);
        }
        if looks_like_login_page(&resp.text()) || is_vpn_gateway_url(&resp.url) {
            return Ok(None);
        }
        let Some(next) = resp.redirect_target().filter(|_| (300..400).contains(&resp.status)) else {
            return Ok(None);
        };
        if let Some(token) = token_from_url(&next) {
            return Ok(Some(token));
        }
        if is_vpn_gateway_url(&next) {
            return Ok(None);
        }
        current = route_url(&from_webvpn_url(&next), net);
    }
    Ok(None)
}

async fn ensure_token(app: &App, net: Net, force: bool) -> Result<String> {
    if !force {
        let token = state_str(&load_state(app, &state_key(net)), "token");
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let http = http(app, net, false);
    for start in [CAS_LOGIN, CAS_EMPTY_TOKEN] {
        if let Some(token) = follow_for_token(&http, route_url(start, net), net).await? {
            save_state(app, &state_key(net), &json!({ "token": token }))?;
            return Ok(token);
        }
    }
    Err(BuaaError::SessionExpired("无法获取博雅业务 token，可能需要重新登录统一认证".into()))
}

/// Call a BYKC API. Writes (`non_idempotent`) never retry and report ambiguous outcomes.
async fn call(app: &App, net: Net, api: &str, payload: Value, non_idempotent: bool) -> Result<Value> {
    let unknown = |what: &str| BuaaError::OutcomeUnknown(format!("博雅操作 {api} {what}，结果待确认"));
    for attempt in 0..2 {
        let token = match ensure_token(app, net, attempt > 0).await {
            Err(BuaaError::SessionExpired(_)) if attempt == 0 && !non_idempotent => {
                sso::login(app, net, None).await?;
                ensure_token(app, net, true).await?
            }
            other => other?,
        };
        let crypto = Crypto::new();
        let (body, signed) = crypto.request(&payload);
        let http = http(app, net, true);
        let mut request = http
            .client
            .post(route_url(&format!("{BASE}/{api}"), net))
            .body(body)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Referer", route_url(REFERER, net))
            .header("Origin", route_url(ORIGIN, net))
            .header("Authtoken", &token)
            .header("auth_token", &token);
        for (name, value) in signed {
            request = request.header(name, value);
        }
        let resp = match http.send_post(request).await {
            Err(BuaaError::Timeout(_)) if non_idempotent => return Err(unknown("超时")),
            Err(BuaaError::Timeout(e)) => return Err(BuaaError::Other(format!("博雅请求 {api} 超时: {e}"))),
            other => other?,
        };
        if resp.status != 200 || is_auth_wall(&resp) {
            clear_state(app, &state_key(net))?;
            if non_idempotent {
                return Err(unknown("响应异常"));
            }
            if attempt == 0 {
                sso::login(app, net, None).await?;
                continue;
            }
            return Err(BuaaError::SessionExpired("博雅会话已失效".into()));
        }
        let Some(decoded) = crypto.decrypt(&resp.body).or_else(|| resp.json()) else {
            if non_idempotent {
                return Err(unknown("响应无法解密"));
            }
            return Err(BuaaError::Other(format!("无法解密博雅响应 ({api})")));
        };
        let status = decoded.get("status").cloned().unwrap_or(Value::Null);
        let ok = match &status {
            Value::Null => true,
            Value::Number(n) => matches!(n.as_i64(), Some(0 | 200)),
            Value::String(s) => s == "0" || s == "200",
            _ => false,
        };
        if !ok {
            let msg = opt_text(decoded.get("errmsg")).unwrap_or_else(|| text(decoded.get("msg")));
            let error = map_error(&msg, &status);
            if matches!(error, BuaaError::SessionExpired(_)) {
                clear_state(app, &state_key(net))?;
                if attempt == 0 && !non_idempotent {
                    continue;
                }
            }
            return Err(error);
        }
        return Ok(decoded);
    }
    Err(BuaaError::SessionExpired("博雅会话刷新失败".into()))
}

fn data(mut resp: Value) -> Value {
    resp.get_mut("data").map(Value::take).filter(|d| !d.is_null()).unwrap_or_else(|| json!({}))
}

pub async fn all_config(app: &App, net: Net) -> Result<Value> {
    Ok(data(call(app, net, "getAllConfig", json!({}), false).await?))
}

pub async fn query_courses(app: &App, net: Net) -> Result<Vec<Course>> {
    let mut courses = vec![];
    for page in 1.. {
        let resp = data(
            call(app, net, "queryStudentSemesterCourseByPage", json!({"pageNumber": page, "pageSize": 100}), false)
                .await?,
        );
        let content = resp.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
        courses.extend(content.iter().map(parse_course));
        let total_elements = parse_int(resp.get("totalElements"));
        let total_pages = parse_int(resp.get("totalPages"));
        if resp.get("last") == Some(&Value::Bool(true))
            || total_elements.is_some_and(|t| courses.len() as i64 >= t)
            || total_pages.is_some_and(|t| page >= t)
            || content.is_empty()
        {
            break;
        }
    }
    Ok(courses)
}

pub async fn course_detail(app: &App, net: Net, course_id: i64) -> Result<Course> {
    Ok(parse_course(&data(call(app, net, "queryCourseById", json!({"id": course_id}), false).await?)))
}

pub async fn chosen_courses(app: &App, net: Net, (start, end): &(String, String)) -> Result<Vec<Course>> {
    let resp = data(call(app, net, "queryChosenCourse", json!({"startDate": start, "endDate": end}), false).await?);
    let items = resp.get("courseList").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(items.iter().map(parse_chosen_course).collect())
}

pub async fn statistics(app: &App, net: Net) -> Result<Stats> {
    Ok(parse_statistics(&data(call(app, net, "queryStatisticByUserId", json!({}), false).await?)))
}

pub async fn select_course(app: &App, net: Net, course_id: i64) -> Result<Value> {
    call(app, net, "choseCourse", json!({"courseId": course_id}), true).await
}

pub async fn drop_course(app: &App, net: Net, chosen_id: i64) -> Result<Value> {
    call(app, net, "delChosenCourse", json!({"id": chosen_id}), true).await
}

pub async fn sign_course(app: &App, net: Net, course_id: i64, (lat, lng): (f64, f64), sign_type: i64) -> Result<Value> {
    let payload = json!({"courseId": course_id, "signLat": lat, "signLng": lng, "signType": sign_type});
    call(app, net, "signCourseByUser", payload, true).await
}

/// The current semester's (start, end) strings, as BYKC expects them in queries.
pub fn semester_window(config: &Value, now: Time) -> (String, String) {
    let semesters = config.get("semester").and_then(Value::as_array).cloned().unwrap_or_default();
    let field = |s: &Value, k: &str| s.get(k).and_then(Value::as_str).map(str::to_owned);
    for s in &semesters {
        let (Some(start), Some(end)) = (field(s, "semesterStartDate"), field(s, "semesterEndDate")) else {
            continue;
        };
        if let (Some(a), Some(b)) = (parse_dt(Some(&start)), parse_dt(Some(&end)))
            && a <= now
            && now <= b
        {
            return (start, end);
        }
    }
    let latest = semesters.iter().max_by_key(|s| field(s, "semesterEndDate").unwrap_or_default());
    if let Some((Some(start), Some(end))) = latest.map(|s| (field(s, "semesterStartDate"), field(s, "semesterEndDate")))
        && !start.is_empty()
        && !end.is_empty()
    {
        return (start, end);
    }
    let local = now.with_timezone(&crate::util::tz());
    let year = chrono::Datelike::year(&local);
    if chrono::Datelike::month(&local) >= 8 {
        (format!("{year}-08-01 00:00:00"), format!("{}-02-28 23:59:59", year + 1))
    } else {
        (format!("{year}-01-01 00:00:00"), format!("{year}-08-31 23:59:59"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_roundtrip() {
        let crypto = Crypto::new();
        let (body, headers) = crypto.request(&json!({"courseId": 1, "名称": "博雅"}));
        assert_eq!(crypto.decrypt(&body), Some(json!({"courseId": 1, "名称": "博雅"})));
        assert_eq!(headers[0].0, "Ak");
        assert_eq!(STANDARD.decode(&headers[0].1).unwrap().len(), 128);
    }

    #[test]
    fn campus_inference() {
        for (loc, expected) in [
            ("主M201", "学院路校区"),
            ("J3-201", "沙河校区"),
            ("A301教室", "学院路校区"),
            ("线上", "线上"),
            ("咏曼剧场", "沙河校区"),
        ] {
            let course = parse_course(&json!({"id": 1, "coursePosition": loc}));
            assert_eq!(course.resolved_campus, expected, "{loc}");
        }
        let hz = parse_course(&json!({"id": 2, "courseCampusList": ["杭州"]}));
        assert!(matches_campus(&hz, "杭州") && !matches_campus(&hz, "北京"));
    }
}
