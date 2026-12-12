//! Upstream BUAA adapters. Only session/account state is written from here.

pub mod boya;
pub mod classroom;
pub mod sso;
pub mod td;
pub mod webvpn;
pub mod ygdk;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::App;
use crate::util::Time;

#[derive(Debug, thiserror::Error)]
pub enum BuaaError {
    #[error("{0}")]
    Other(String),
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    SessionExpired(String),
    /// Write request timed out or returned an ambiguous outcome; query to confirm.
    #[error("{0}")]
    OutcomeUnknown(String),
    /// Non-retryable business-layer error (e.g. course full, selection limit).
    #[error("{0}")]
    Terminal(String),
    #[error("{0}")]
    Captcha(String),
    #[error("{0}")]
    LoginFailed(String),
}

pub type Result<T> = std::result::Result<T, BuaaError>;

pub fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(BuaaError::Other(msg.into()))
}

impl From<reqwest::Error> for BuaaError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            Self::Timeout("网络请求超时".into())
        } else {
            Self::Other(format!("网络请求失败: {}", e.without_url()))
        }
    }
}

impl From<rusqlite::Error> for BuaaError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Other(format!("数据库错误: {e}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Net {
    Direct,
    Webvpn,
    VpnBuaa,
}

impl Net {
    pub fn as_str(self) -> &'static str {
        match self {
            Net::Direct => "direct",
            Net::Webvpn => "webvpn",
            Net::VpnBuaa => "vpn_buaa",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Captcha {
    pub id: String,
    pub kind: String,
    pub image: String,
    pub content_type: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub student_id: String,
    pub password: Option<String>,
    pub campus: String,
    pub display_name: Option<String>,
    pub auth_status: String,
    pub auth_error: Option<String>,
    pub captcha: Option<Captcha>,
    pub last_login_at: Option<Time>,
    pub updated_at: Time,
}

impl Default for Account {
    fn default() -> Self {
        Self {
            student_id: String::new(),
            password: None,
            campus: "北京".into(),
            display_name: None,
            auth_status: "unconfigured".into(),
            auth_error: None,
            captcha: None,
            last_login_at: None,
            updated_at: crate::util::now(),
        }
    }
}

// Encrypted per-domain session state (cookies, business tokens, pending captcha pages).

pub fn load_state(app: &App, domain: &str) -> Value {
    app.db
        .get::<String>(&format!("session:{domain}"))
        .and_then(|sealed| app.cipher.decrypt(&sealed))
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

pub fn save_state(app: &App, domain: &str, value: &Value) -> Result<()> {
    let sealed = app.cipher.encrypt(&value.to_string());
    Ok(app.db.put(&format!("session:{domain}"), &sealed)?)
}

pub fn clear_state(app: &App, domain: &str) -> Result<()> {
    Ok(app.db.delete(&format!("session:{domain}"))?)
}

pub fn clear_all_states(app: &App) -> rusqlite::Result<()> {
    app.db.conn().execute("DELETE FROM kv WHERE key LIKE 'session:%'", []).map(drop)
}

pub fn state_str(state: &Value, key: &str) -> String {
    crate::util::text(state.get(key))
}

// Cookie jar: domain cookies match subdomains, paths match by prefix, saved across requests.

#[derive(Clone, Serialize, Deserialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
}

#[derive(Default)]
pub struct Jar(Mutex<Vec<Cookie>>);

impl Jar {
    fn cookies(&self) -> std::sync::MutexGuard<'_, Vec<Cookie>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn snapshot(&self) -> Vec<Cookie> {
        self.cookies().clone()
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.cookies().iter().find(|c| c.name == name).map(|c| c.value.clone())
    }

    fn set(&self, cookie: Cookie, keep: bool) {
        let mut cookies = self.cookies();
        cookies.retain(|c| !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path));
        if keep {
            cookies.push(cookie);
        }
    }

    /// Scope TWFID to vpn.buaa.edu.cn so every Sangfor WebVPN subdomain receives it.
    pub fn pin_twfid(&self, value: &str) {
        if value.is_empty() {
            return;
        }
        self.cookies().retain(|c| c.name != "TWFID");
        self.set(
            Cookie {
                name: "TWFID".into(),
                value: value.into(),
                domain: webvpn::SANGFOR_VPN_HOST.into(),
                path: "/".into(),
            },
            true,
        );
    }
}

impl reqwest::cookie::CookieStore for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &url::Url) {
        let now = chrono::Utc::now().timestamp();
        for header in headers {
            let Some(parsed) = header.to_str().ok().and_then(|s| cookie::Cookie::parse(s.to_owned()).ok()) else {
                continue;
            };
            let domain = parsed
                .domain()
                .map(|d| d.trim_start_matches('.').to_lowercase())
                .unwrap_or_else(|| url.host_str().unwrap_or_default().to_lowercase());
            let expired = parsed.max_age().is_some_and(|age| age.whole_seconds() <= 0)
                || parsed.expires_datetime().is_some_and(|at| at.unix_timestamp() <= now);
            let path = parsed.path().filter(|p| p.starts_with('/')).unwrap_or("/");
            let cookie = Cookie { name: parsed.name().into(), value: parsed.value().into(), domain, path: path.into() };
            self.set(cookie, !expired);
        }
    }

    fn cookies(&self, url: &url::Url) -> Option<HeaderValue> {
        let host = url.host_str()?.to_lowercase();
        let header = self
            .cookies()
            .iter()
            .filter(|c| host == c.domain || host.ends_with(&format!(".{}", c.domain)))
            .filter(|c| url.path().starts_with(&c.path))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");
        HeaderValue::from_str(&header).ok().filter(|_| !header.is_empty())
    }
}

/// A fully read upstream response.
pub struct Resp {
    pub status: u16,
    pub url: String,
    pub location: Option<String>,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    pub fn is_redirect(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308) && self.location.is_some()
    }

    /// The redirect target resolved against the response URL.
    pub fn redirect_target(&self) -> Option<String> {
        let location = self.location.as_deref()?;
        Some(join_url(&self.url, location))
    }
}

pub fn join_url(base: &str, relative: &str) -> String {
    url::Url::parse(base).and_then(|b| b.join(relative)).map(String::from).unwrap_or_else(|_| relative.to_owned())
}

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

pub struct Http {
    pub client: reqwest::Client,
    pub jar: Arc<Jar>,
}

impl Http {
    pub fn new(jar: Arc<Jar>, follow_redirects: bool, timeout_secs: u64) -> Self {
        let client = reqwest::Client::builder()
            .cookie_provider(jar.clone())
            .redirect(if follow_redirects {
                reqwest::redirect::Policy::limited(20)
            } else {
                reqwest::redirect::Policy::none()
            })
            .timeout(Duration::from_secs(timeout_secs))
            .user_agent(USER_AGENT)
            .build()
            .expect("http client");
        Self { client, jar }
    }

    pub fn plain(timeout_secs: u64) -> Self {
        Self::new(Arc::default(), true, timeout_secs)
    }

    pub async fn send(&self, request: reqwest::RequestBuilder) -> Result<Resp> {
        let resp = request.send().await?;
        let header = |name| resp.headers().get(name).and_then(|v: &HeaderValue| v.to_str().ok()).map(str::to_owned);
        let location = header(reqwest::header::LOCATION);
        let content_type = header(reqwest::header::CONTENT_TYPE).unwrap_or_default();
        let status = resp.status().as_u16();
        let url = resp.url().to_string();
        let body = resp.bytes().await?.to_vec();
        Ok(Resp { status, url, location, content_type, body })
    }

    pub async fn get(&self, url: &str) -> Result<Resp> {
        self.send(self.client.get(url)).await
    }

    pub async fn get_query(&self, url: &str, query: &[(&str, &str)]) -> Result<Resp> {
        self.send(self.client.get(url).query(query)).await
    }

    pub async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Resp> {
        self.send(self.client.post(url).form(form)).await
    }
}

/// Client carrying the persisted SSO/WebVPN cookies for `net`.
pub fn http(app: &App, net: Net, follow_redirects: bool) -> Http {
    let jar = Arc::new(Jar::default());
    let state = load_state(app, &format!("sso:{}", net.as_str()));
    if let Ok(cookies) = serde_json::from_value::<Vec<Cookie>>(state) {
        *jar.cookies() = cookies;
    }
    if net == Net::VpnBuaa
        && let Some(twfid) = jar.get("TWFID")
    {
        jar.pin_twfid(&twfid);
    }
    Http::new(jar, follow_redirects, 25)
}

pub fn save_cookies(app: &App, net: Net, jar: &Jar) -> Result<()> {
    let cookies = serde_json::to_value(jar.snapshot()).expect("cookies serialize");
    save_state(app, &format!("sso:{}", net.as_str()), &cookies)
}

pub fn looks_like_login_page(text: &str) -> bool {
    let head: String = text.chars().take(1200).collect::<String>().to_lowercase();
    head.contains("<html")
        && (head.contains("cas login")
            || head.contains("loginform")
            || head.contains("sso.buaa.edu.cn")
            || head.contains("id=\"fm1\""))
}

/// Whether the response landed on a login page or WebVPN gateway instead of the service.
pub fn is_auth_wall(resp: &Resp) -> bool {
    looks_like_login_page(&resp.text()) || webvpn::is_vpn_gateway_url(&resp.url)
}
