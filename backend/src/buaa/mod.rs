//! Upstream BUAA adapters. Only session/account state is written from here.

pub mod atrust;
pub mod boya;
pub mod captcha;
mod cas;
pub mod classroom;
pub mod ibuaa;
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
    AtrustPanweb,
}

impl Net {
    pub fn as_str(self) -> &'static str {
        match self {
            Net::Direct => "direct",
            Net::Webvpn => "webvpn",
            Net::AtrustPanweb => "atrust_panweb",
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
    app.ibuaa.clear();
    app.atrust_jar.clear();
    app.db.conn().execute("DELETE FROM kv WHERE key LIKE 'session:%'", []).map(drop)
}

pub fn state_str(state: &Value, key: &str) -> String {
    crate::util::text(state.get(key))
}

/// Configured campus student id and decrypted password, or LoginFailed when incomplete.
pub(super) fn account_credentials(app: &App) -> Result<(String, String)> {
    let account = app.account();
    let password = account.password.as_deref().and_then(|p| app.cipher.decrypt(p));
    match (account.student_id, password) {
        (student_id, Some(password)) if !student_id.is_empty() => Ok((student_id, password)),
        _ => Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into())),
    }
}

// Cookie jar: domain cookies match subdomains, paths match by prefix, saved across requests.

#[derive(Clone, Serialize, Deserialize)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    path: String,
}

#[derive(Default)]
pub(super) struct Jar(Mutex<Vec<Cookie>>);

impl Jar {
    fn cookies(&self) -> std::sync::MutexGuard<'_, Vec<Cookie>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn snapshot(&self) -> Vec<Cookie> {
        self.cookies().clone()
    }

    fn set(&self, cookie: Cookie, keep: bool) {
        let mut cookies = self.cookies();
        cookies.retain(|c| !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path));
        if keep {
            cookies.push(cookie);
        }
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

fn load_jar(app: &App, net: Net) -> Arc<Jar> {
    let jar = Arc::new(Jar::default());
    let state = load_state(app, &format!("sso:{}", net.as_str()));
    if let Ok(cookies) = serde_json::from_value::<Vec<Cookie>>(state) {
        *jar.cookies() = cookies;
    }
    jar
}

/// Shared in-memory cookie jar for the aTrust PANWEB route, persisted through the normal session state.
#[derive(Default)]
pub struct JarCache(Mutex<Option<Arc<Jar>>>);

impl JarCache {
    fn get_or_init(&self, app: &App) -> Arc<Jar> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(jar) = slot.as_ref() {
            return jar.clone();
        }
        let jar = load_jar(app, Net::AtrustPanweb);
        *slot = Some(jar.clone());
        jar
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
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

    pub fn is_redirect_status(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308)
    }

    pub fn is_redirect(&self) -> bool {
        self.is_redirect_status() && self.location.is_some()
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

fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (url::Url::parse(a), url::Url::parse(b)) else { return false };
    a.scheme() == b.scheme() && a.host_str() == b.host_str() && a.port_or_known_default() == b.port_or_known_default()
}

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

pub struct Http {
    pub client: reqwest::Client,
    pub(super) jar: Arc<Jar>,
    no_redirect: reqwest::Client,
    follow_redirects: bool,
}

impl Http {
    pub(super) fn new(jar: Arc<Jar>, follow_redirects: bool, timeout: u64) -> Self {
        let policy = if follow_redirects {
            reqwest::redirect::Policy::custom(|attempt| {
                if webvpn::is_atrust_verify_url(attempt.url().as_str()) {
                    attempt.stop()
                } else if attempt.previous().len() >= 20 {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            })
        } else {
            reqwest::redirect::Policy::none()
        };
        let build = |policy| {
            reqwest::Client::builder()
                .cookie_provider(jar.clone())
                .redirect(policy)
                .timeout(Duration::from_secs(timeout))
                .user_agent(USER_AGENT)
                .build()
                .expect("http client")
        };
        let client = build(policy);
        let no_redirect = build(reqwest::redirect::Policy::none());
        Self { client, jar, no_redirect, follow_redirects }
    }

    pub fn plain(timeout: u64) -> Self {
        Self::new(Arc::default(), true, timeout)
    }

    async fn execute(&self, request: reqwest::RequestBuilder) -> Result<Resp> {
        let resp = request.send().await?;
        let header = |name| resp.headers().get(name).and_then(|v: &HeaderValue| v.to_str().ok()).map(str::to_owned);
        let location = header(reqwest::header::LOCATION);
        let content_type = header(reqwest::header::CONTENT_TYPE).unwrap_or_default();
        let status = resp.status().as_u16();
        let url = resp.url().to_string();
        let body = resp.bytes().await?.to_vec();
        Ok(Resp { status, url, location, content_type, body })
    }

    /// Complete the aTrust PANWEB verify handshake and return the response for the mapped URL.
    async fn verify_chain(&self, target: &str) -> Result<Option<Resp>> {
        let mut current = target.to_owned();
        for _ in 0..8 {
            let resp = self.execute(self.no_redirect.get(&current)).await?;
            let Some(next) = resp.redirect_target().filter(|_| resp.is_redirect()) else {
                return Ok(Some(resp));
            };
            if webvpn::is_atrust_verify_url(&next) {
                current = next;
                continue;
            }
            if webvpn::is_vpn_gateway_url(&next) {
                let mut portal = self.execute(self.no_redirect.get(&next)).await?;
                for _ in 0..4 {
                    let Some(more) = portal.redirect_target().filter(|_| portal.is_redirect()) else { break };
                    if !webvpn::is_vpn_gateway_url(&more) {
                        break;
                    }
                    portal = self.execute(self.no_redirect.get(&more)).await?;
                }
                return Ok(Some(portal));
            }
            // Verify succeeded: follow back to the mapped URL. PANWEB first appends `sdpAppCode` and then
            // redirects to the clean URL, which finally sets `_zte_sid_`.
            let mut next = next;
            for _ in 0..4 {
                let had_app_code =
                    url::Url::parse(&next).ok().is_some_and(|u| u.query_pairs().any(|(k, _)| k == "sdpAppCode"));
                let mapped = self.execute(self.no_redirect.get(&next)).await?;
                if had_app_code
                    && let Some(target) = mapped.redirect_target().filter(|_| mapped.is_redirect())
                    && same_origin(&target, &next)
                {
                    next = target;
                    continue;
                }
                return Ok(Some(mapped));
            }
            return Ok(None);
        }
        Ok(None)
    }

    /// Prime a mapped subdomain's verify cookie with a harmless root GET instead of replaying a write as GET.
    async fn prime_verify(&self, url: &str) -> Result<Option<Resp>> {
        let Ok(mut probe) = url::Url::parse(url) else { return Ok(None) };
        probe.set_path("/");
        probe.set_query(None);
        probe.set_fragment(None);
        let resp = self.execute(self.no_redirect.get(probe.as_str())).await?;
        let Some(target) =
            resp.redirect_target().filter(|_| resp.is_redirect()).filter(|target| webvpn::is_atrust_verify_url(target))
        else {
            return Ok(None);
        };
        self.verify_chain(&target).await
    }

    async fn send_as(&self, request: reqwest::RequestBuilder, method: Option<reqwest::Method>) -> Result<Resp> {
        let mut pending = Some(request);
        for attempt in 0..3 {
            let request = pending.take().expect("request");
            let retry = request.try_clone();
            let resp = self.execute(request).await?;
            let Some(target) = resp
                .redirect_target()
                .filter(|_| resp.is_redirect())
                .filter(|target| webvpn::is_atrust_verify_url(target))
            else {
                return Ok(resp);
            };
            let Some(retry) = retry else { return Ok(resp) };
            let chain = if method == Some(reqwest::Method::GET) {
                self.verify_chain(&target).await?
            } else {
                self.prime_verify(&resp.url).await?
            };
            let Some(chain) = chain else {
                return self.execute(retry).await;
            };
            if webvpn::is_vpn_gateway_url(&chain.url) {
                return Ok(chain);
            }
            if method == Some(reqwest::Method::GET) && (!self.follow_redirects || !chain.is_redirect()) {
                return Ok(chain);
            }
            if attempt == 2 {
                return self.execute(retry).await;
            }
            pending = Some(retry);
        }
        unreachable!("request returned in the final attempt")
    }

    pub async fn send(&self, request: reqwest::RequestBuilder) -> Result<Resp> {
        self.send_as(request, None).await
    }

    pub async fn send_get(&self, request: reqwest::RequestBuilder) -> Result<Resp> {
        self.send_as(request, Some(reqwest::Method::GET)).await
    }

    pub async fn send_post(&self, request: reqwest::RequestBuilder) -> Result<Resp> {
        self.send_as(request, Some(reqwest::Method::POST)).await
    }

    pub async fn get(&self, url: &str) -> Result<Resp> {
        self.send_get(self.client.get(url)).await
    }

    pub async fn get_query(&self, url: &str, query: &[(&str, &str)]) -> Result<Resp> {
        self.send_get(self.client.get(url).query(query)).await
    }

    pub async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Resp> {
        self.send_post(self.client.post(url).form(form)).await
    }
}

/// Client carrying the persisted session cookies for `net`.
pub fn http(app: &App, net: Net, follow_redirects: bool) -> Http {
    let jar = match net {
        Net::AtrustPanweb => app.atrust_jar.get_or_init(app),
        _ => load_jar(app, net),
    };
    Http::new(jar, follow_redirects, 25)
}

pub(super) fn save_cookies(app: &App, net: Net, jar: &Jar) -> Result<()> {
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

/// Whether the response landed on a login page or gateway instead of the service.
pub fn is_auth_wall(resp: &Resp) -> bool {
    let text = resp.text();
    looks_like_login_page(&text) || webvpn::is_vpn_gateway_url(&resp.url) || webvpn::looks_like_atrust_shortcut(&text)
}
