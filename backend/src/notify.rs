//! Deduplicated notification events and Bark delivery with retries.

use std::sync::LazyLock;

use chrono::Duration;
use rusqlite::{Connection, OptionalExtension, Params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::App;
use crate::util::{Time, epoch, from_epoch, now};

const RETRY_DELAYS: [i64; 3] = [5, 30, 120];
static BARK_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().expect("bark http client")
});

pub const REMINDER_EVENTS: [&str; 4] = ["signup_reminder", "signin_reminder", "signout_reminder", "exercise_reminder"];

/// (event_type, module, advance, description) of the reminders users can switch off.
/// Other events (task results, captcha prompts) are always sent.
pub const RULES: [(&str, &str, i64, &str); 5] = [
    ("exercise_reminder", "ygdk", 0, "阳光打卡进度提醒"),
    ("signup_reminder", "boya", 5, "博雅选课提醒"),
    ("signin_reminder", "classroom", 15, "课堂签到开始前提醒"),
    ("signin_reminder", "boya", 15, "博雅签到提醒"),
    ("signout_reminder", "boya", 15, "博雅签退提醒"),
];

#[derive(Serialize, Deserialize)]
pub struct Bark {
    pub enabled: bool,
    pub server_url: String,
    pub device_key: Option<String>,
    pub group: String,
    pub sound: Option<String>,
}

impl Default for Bark {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: "https://api.day.app".into(),
            device_key: None,
            group: "autoBUAA".into(),
            sound: None,
        }
    }
}

pub struct Notice {
    pub event_type: &'static str,
    pub key: String,
    pub module: String,
    pub title: String,
    pub body: String,
    pub send_at: Option<Time>,
    pub expires_at: Option<Time>,
    pub execution_id: Option<i64>,
    /// Revive an unsent event with the same key (e.g. a course whose time moved).
    pub reschedule: bool,
}

impl Notice {
    pub fn new(
        event_type: &'static str,
        key: impl Into<String>,
        module: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            event_type,
            key: key.into(),
            module: module.into(),
            title: title.into(),
            body: body.into(),
            send_at: None,
            expires_at: None,
            execution_id: None,
            reschedule: false,
        }
    }
}

pub fn seed_rules(c: &Connection) -> rusqlite::Result<()> {
    for (event_type, module, advance, _) in RULES {
        c.execute(
            "INSERT OR IGNORE INTO notification_rules (event_type, module, enabled, advance) VALUES (?, ?, 1, ?)",
            params![event_type, module, advance],
        )?;
    }
    Ok(())
}

/// (enabled, advance) of the rule for this event, if it has one.
pub fn rule(c: &Connection, event_type: &str, module: &str) -> rusqlite::Result<Option<(bool, i64)>> {
    c.query_row(
        "SELECT enabled, advance FROM notification_rules WHERE event_type = ? AND module = ?",
        params![event_type, module],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Persist a deduplicated event in the caller's transaction; returns its id when queued.
pub fn publish(c: &Connection, n: &Notice) -> rusqlite::Result<Option<i64>> {
    let now = now();
    let existing: Option<(i64, i64, String)> = c
        .query_row("SELECT id, attempts, status FROM notifications WHERE key = ?", [&n.key], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    if let Some((_, attempts, status)) = &existing
        && (!n.reschedule || *attempts > 0 || !matches!(status.as_str(), "pending" | "expired"))
    {
        return Ok(None);
    }
    if rule(c, n.event_type, &n.module)?.is_some_and(|(enabled, _)| !enabled) {
        return Ok(None);
    }
    let send_at = n.send_at.map_or(now, |t| t.max(now));
    let expires_at = n.expires_at.unwrap_or(send_at + Duration::hours(24));
    if expires_at <= now || expires_at <= send_at {
        return Ok(None);
    }
    let title: String = n.title.chars().take(250).collect();
    if let Some((id, ..)) = existing {
        c.execute(
            "UPDATE notifications SET title = ?, body = ?, status = 'pending', send_at = ?, expires_at = ? WHERE id = ?",
            params![title, n.body, epoch(send_at), epoch(expires_at), id],
        )?;
        return Ok(Some(id));
    }
    c.execute(
        "INSERT INTO notifications (key, event_type, module, execution_id, title, body, status, send_at, expires_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)",
        params![n.key, n.event_type, n.module, n.execution_id, title, n.body, epoch(send_at), epoch(expires_at), epoch(now)],
    )?;
    Ok(Some(c.last_insert_rowid()))
}

/// Expire pending events matching an SQL filter.
pub fn expire(c: &Connection, filter: &str, params: impl Params) -> rusqlite::Result<()> {
    c.execute(
        &format!("UPDATE notifications SET status = 'expired', send_at = NULL WHERE status = 'pending' AND {filter}"),
        params,
    )?;
    Ok(())
}

pub async fn dispatch_due(app: &App) -> rusqlite::Result<()> {
    let ids: Vec<i64> = {
        let c = app.db.conn();
        let mut stmt = c.prepare(
            "SELECT id FROM notifications WHERE status = 'pending' AND (send_at IS NULL OR send_at <= ?) ORDER BY id LIMIT 20",
        )?;
        stmt.query_map([epoch(now())], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    for id in ids {
        deliver(app, id).await?;
    }
    Ok(())
}

async fn send_bark(bark: &Bark, device_key: &str, title: &str, body: &str) -> Result<(), String> {
    let base = bark.server_url.trim().trim_end_matches('/');
    let base = if base.is_empty() { "https://api.day.app" } else { base };
    let url = if base.ends_with("/push") { base.to_owned() } else { format!("{base}/push") };
    let mut payload = json!({"device_key": device_key, "title": title, "body": body, "group": bark.group});
    if let Some(sound) = bark.sound.as_deref().filter(|s| !s.is_empty()) {
        payload["sound"] = sound.into();
    }
    let resp = BARK_CLIENT.post(url).json(&payload).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("状态 {}", resp.status()));
    }
    let Some(data) = resp.json::<Value>().await.ok() else { return Ok(()) };
    match data.get("code") {
        None | Some(Value::Null) => Ok(()),
        Some(code) if code == 200 || code == "200" => Ok(()),
        Some(code) => Err(crate::util::opt_text(data.get("message")).unwrap_or(format!("推送服务返回状态 {code}"))),
    }
}

/// Attempt delivery of one event; returns its resulting status.
pub async fn deliver(app: &App, id: i64) -> rusqlite::Result<Option<String>> {
    let _serial = app.delivery.lock().await;
    let now = now();
    let prepared = {
        let c = app.db.conn();
        let row: Option<(String, String, String, String, Option<i64>, i64)> = c
            .query_row(
                "SELECT event_type, module, title, body, send_at, expires_at FROM notifications WHERE id = ? AND status = 'pending'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((event_type, module, title, body, send_at, expires_at)) = row else {
            return status(&c, id);
        };
        if from_epoch(send_at).is_some_and(|t| now < t) {
            return Ok(Some("pending".into()));
        }
        if now.timestamp_millis() >= expires_at || rule(&c, &event_type, &module)?.is_some_and(|(on, _)| !on) {
            c.execute("UPDATE notifications SET status = 'expired', send_at = NULL WHERE id = ?", [id])?;
            return status(&c, id);
        }
        let bark: Bark = crate::db::get(&c, "bark").unwrap_or_default();
        let key = bark.device_key.as_deref().and_then(|k| app.cipher.decrypt(k)).filter(|k| !k.is_empty());
        match (bark.enabled, key) {
            (false, _) => Err("没有已启用的通知渠道".to_owned()),
            (true, None) => Err("Bark 设备密钥未配置".to_owned()),
            (true, Some(key)) => Ok((bark, key, title, body)),
        }
    };
    let outcome = match prepared {
        Ok((bark, key, title, body)) => send_bark(&bark, &key, &title, &body).await,
        Err(e) => Err(e),
    };

    let c = app.db.conn();
    let attempts: i64 = c.query_row("SELECT attempts + 1 FROM notifications WHERE id = ?", [id], |r| r.get(0))?;
    let expires_at: i64 = c.query_row("SELECT expires_at FROM notifications WHERE id = ?", [id], |r| r.get(0))?;
    let (state, send_at) = match &outcome {
        Ok(()) => ("sent", None),
        Err(_) => match RETRY_DELAYS.get(attempts as usize - 1) {
            Some(delay) if epoch(now + Duration::seconds(*delay)) < expires_at => {
                ("pending", Some(epoch(now + Duration::seconds(*delay))))
            }
            Some(_) => ("expired", None),
            None => ("failed", None),
        },
    };
    c.execute(
        "UPDATE notifications SET attempts = ?, status = ?, send_at = ?, last_attempt_at = ?, last_error = ? WHERE id = ?",
        params![attempts, state, send_at, epoch(now), outcome.err(), id],
    )?;
    Ok(Some(state.into()))
}

fn status(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row("SELECT status FROM notifications WHERE id = ?", [id], |r| r.get(0)).optional()
}
