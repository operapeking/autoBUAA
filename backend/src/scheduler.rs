//! Persistent scheduler: schedules produce executions; executions run task handlers.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{Duration, NaiveTime, TimeZone};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::App;
use crate::notify::{self, Notice};
use crate::util::{Time, from_ms, ms, now, tz};

const QUERY_RETRY_DELAYS: [i64; 3] = [5, 15, 45];
const EXPIRED: &str = "已超过任务有效时间";
pub const CONFIRM_STAGE: &str = "confirm";

/// Kinds of business work that can be scheduled. Handlers live in `tasks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskType {
    ClassroomSync,
    BoyaSync,
    YgdkSync,
    TdSync,
    BoyaSelect,
    BoyaSignin,
    BoyaSignout,
}

impl TaskType {
    const ALL: [TaskType; 7] = [
        Self::ClassroomSync,
        Self::BoyaSync,
        Self::YgdkSync,
        Self::TdSync,
        Self::BoyaSelect,
        Self::BoyaSignin,
        Self::BoyaSignout,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClassroomSync => "classroom.sync_today",
            Self::BoyaSync => "boya.sync_courses",
            Self::YgdkSync => "ygdk.sync_overview",
            Self::TdSync => "td.sync_overview",
            Self::BoyaSelect => "boya.auto_select",
            Self::BoyaSignin => "boya.auto_signin",
            Self::BoyaSignout => "boya.auto_signout",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }

    pub fn module(self) -> &'static str {
        self.as_str().split('.').next().unwrap()
    }
}

/// Task handler dispatch wired in by the composition root.
pub type Runner = fn(Arc<App>, Ctx) -> Pin<Box<dyn Future<Output = TaskResult> + Send>>;

/// Business policy wired in by the composition root: what currently pauses
/// business tasks, and the task handler dispatch.
#[derive(Clone, Copy)]
pub struct Hooks {
    pub blocker: fn(&Connection) -> Option<String>,
    pub runner: Runner,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    Interval {
        seconds: i64,
    },
    /// Every day at "HH:MM" Shanghai time.
    Daily {
        time: String,
    },
    /// Poll every `poll_seconds` between `start` and `end`.
    Window {
        start: Time,
        end: Time,
        poll_seconds: i64,
    },
}

impl Trigger {
    pub fn window(start: Time, end: Time, poll_seconds: i64) -> Self {
        Self::Window { start, end, poll_seconds }
    }

    /// Next run at or after (`inclusive`) / strictly after `after`.
    pub fn next_run(&self, after: Time, inclusive: bool) -> Option<Time> {
        match self {
            Self::Interval { seconds } => Some(if inclusive { after } else { after + Duration::seconds(*seconds) }),
            Self::Daily { time } => {
                let tod = NaiveTime::parse_from_str(time, "%H:%M").ok()?;
                let local = after.with_timezone(&tz());
                let at = |day: chrono::NaiveDate| tz().from_local_datetime(&day.and_time(tod)).single();
                let today = at(local.date_naive())?;
                let ok = if inclusive { today >= local } else { today > local };
                let next = if ok { today } else { at(local.date_naive().succ_opt()?)? };
                Some(next.to_utc())
            }
            Self::Window { start, end, poll_seconds } => {
                if after >= *end {
                    return None;
                }
                if after < *start || (inclusive && after == *start) {
                    return Some(*start);
                }
                let step = Duration::seconds(*poll_seconds);
                let elapsed = (after - *start).num_milliseconds() / step.num_milliseconds();
                let mut candidate = *start + step * elapsed as i32;
                if candidate < after || (!inclusive && candidate <= after) {
                    candidate += step;
                }
                (candidate < *end).then_some(candidate)
            }
        }
    }

    /// Validity deadline of a run scheduled for `at`.
    pub fn deadline(&self, at: Time) -> Time {
        match self {
            Self::Window { end, .. } => *end,
            Self::Interval { seconds } => at + Duration::seconds((*seconds).max(60)),
            Self::Daily { .. } => at + Duration::minutes(15),
        }
    }
}

/// Create or update the schedule identified by `key`; unchanged schedules keep their state.
pub fn upsert_schedule(
    c: &Connection,
    key: &str,
    name: &str,
    task: TaskType,
    params: &Value,
    trigger: &Trigger,
) -> rusqlite::Result<(i64, String)> {
    let now = now();
    let next = trigger.next_run(now, true);
    let status = "enabled";
    let trigger_json = serde_json::to_string(trigger).unwrap();
    let existing: Option<(i64, String, String, String)> = c
        .query_row("SELECT id, params, trigger, status FROM schedules WHERE key = ?", [key], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((id, old_params, old_trigger, old_status)) = existing else {
        c.execute(
            "INSERT INTO schedules (key, name, task_type, module, params, trigger, status, next_run_at, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                key,
                name,
                task.as_str(),
                task.module(),
                params.to_string(),
                trigger_json,
                status,
                next.map(ms),
                ms(now)
            ],
        )?;
        return Ok((c.last_insert_rowid(), status.into()));
    };
    if serde_json::from_str::<Value>(&old_params).ok().as_ref() == Some(params)
        && serde_json::from_str::<Trigger>(&old_trigger).ok().as_ref() == Some(trigger)
        && matches!(old_status.as_str(), "enabled" | "completed")
    {
        return Ok((id, old_status));
    }
    cancel_active(c, "schedule_id = ?", [id])?;
    c.execute(
        "UPDATE schedules SET name = ?, params = ?, trigger = ?, version = version + 1, status = ?, next_run_at = ?,
         blocking_reason = NULL WHERE id = ?",
        params![name, params.to_string(), trigger_json, status, next.map(ms), id],
    )?;
    Ok((id, status.into()))
}

/// Cancel queued or waiting executions matching an SQL filter.
pub fn cancel_active(c: &Connection, filter: &str, params: impl rusqlite::Params) -> rusqlite::Result<()> {
    c.execute(
        &format!(
            "UPDATE executions SET status = 'cancelled', retry_at = NULL, finished_at = {}
             WHERE status IN ('pending', 'waiting', 'pending_confirm') AND {filter}",
            ms(now())
        ),
        params,
    )?;
    Ok(())
}

pub fn cancel_schedule(c: &Connection, id: i64) -> rusqlite::Result<()> {
    c.execute("UPDATE schedules SET status = 'cancelled', next_run_at = NULL WHERE id = ?", [id])?;
    cancel_active(c, "schedule_id = ?", [id])
}

#[derive(Clone, Copy, PartialEq)]
pub enum Outcome {
    Succeeded,
    Failed,
    Waiting,
    PendingConfirm,
}

pub struct TaskResult {
    pub outcome: Outcome,
    pub summary: String,
    pub error: Option<String>,
    pub retryable: bool,
    pub wait_reason: Option<String>,
    pub resume_at: Option<Time>,
    /// Enter the confirm stage: the next run checks platform state before writing again.
    pub confirm: bool,
    /// The window's goal is settled; close the window schedule.
    pub complete_window: bool,
    pub events: Vec<Notice>,
}

impl TaskResult {
    pub fn new(outcome: Outcome, summary: impl Into<String>) -> Self {
        Self {
            outcome,
            summary: summary.into(),
            error: None,
            retryable: false,
            wait_reason: None,
            resume_at: None,
            confirm: false,
            complete_window: false,
            events: vec![],
        }
    }

    pub fn succeeded(summary: impl Into<String>) -> Self {
        Self::new(Outcome::Succeeded, summary)
    }

    pub fn failed(summary: impl Into<String>) -> Self {
        Self::new(Outcome::Failed, summary)
    }

    /// Wait and retry later in the same execution.
    pub fn wait(summary: impl Into<String>, seconds: i64) -> Self {
        let summary = summary.into();
        Self { wait_reason: Some(summary.clone()), ..Self::wait_until(summary, now() + Duration::seconds(seconds)) }
    }

    pub fn wait_until(summary: impl Into<String>, at: Time) -> Self {
        Self { resume_at: Some(at), ..Self::new(Outcome::Waiting, summary) }
    }

    pub fn complete(mut self) -> Self {
        self.complete_window = true;
        self
    }

    pub fn retryable(mut self, error: impl ToString) -> Self {
        self.retryable = true;
        self.error = Some(error.to_string());
        self
    }

    pub fn event(mut self, notice: Notice) -> Self {
        self.events.push(notice);
        self
    }
}

pub struct Ctx {
    pub execution_id: i64,
    pub schedule_id: i64,
    pub task: TaskType,
    pub stage: String,
    pub params: Value,
    pub data: Value,
}

struct Execution {
    id: i64,
    schedule_id: i64,
    version: i64,
    task_type: String,
    module: String,
    status: String,
    stage: String,
    data: String,
    retry_count: i64,
    deadline_at: Option<Time>,
}

struct Schedule {
    id: i64,
    key: String,
    name: String,
    task_type: String,
    module: String,
    params: String,
    trigger: Option<Trigger>,
    version: i64,
    status: String,
}

const EXECUTION_COLUMNS: &str =
    "id, schedule_id, schedule_version, task_type, module, status, stage, data, retry_count, deadline_at";

fn execution_row(r: &Row) -> rusqlite::Result<Execution> {
    Ok(Execution {
        id: r.get(0)?,
        schedule_id: r.get(1)?,
        version: r.get(2)?,
        task_type: r.get(3)?,
        module: r.get(4)?,
        status: r.get(5)?,
        stage: r.get(6)?,
        data: r.get(7)?,
        retry_count: r.get(8)?,
        deadline_at: from_ms(r.get(9)?),
    })
}

fn load_execution(c: &Connection, id: i64) -> rusqlite::Result<Option<Execution>> {
    c.query_row(&format!("SELECT {EXECUTION_COLUMNS} FROM executions WHERE id = ?"), [id], execution_row).optional()
}

fn load_schedule(c: &Connection, id: i64) -> rusqlite::Result<Option<Schedule>> {
    c.query_row(
        "SELECT id, key, name, task_type, module, params, trigger, version, status FROM schedules WHERE id = ?",
        [id],
        |r| {
            Ok(Schedule {
                id: r.get(0)?,
                key: r.get(1)?,
                name: r.get(2)?,
                task_type: r.get(3)?,
                module: r.get(4)?,
                params: r.get(5)?,
                trigger: serde_json::from_str(&r.get::<_, String>(6)?).ok(),
                version: r.get(7)?,
                status: r.get(8)?,
            })
        },
    )
    .optional()
}

fn publish_failure(
    c: &Connection,
    sched: &Schedule,
    module: &str,
    execution_id: i64,
    reason: &str,
) -> rusqlite::Result<()> {
    let title = match sched.name.split_once(": ") {
        Some((action, object)) => format!("{action}失败: {object}"),
        None => format!("{}失败", sched.name),
    };
    let key = format!("task:failed:{}:{}", sched.key, crate::util::now_sh().date_naive());
    let mut notice = Notice::new("task_failed", key, module, title, format!("原因: {reason}"));
    notice.execution_id = Some(execution_id);
    notify::publish(c, &notice).map(drop)
}

/// Mark an execution past its deadline and close a window schedule.
fn expire_execution(c: &Connection, ex: &Execution, sched: &Schedule, error: Option<&str>) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE executions SET status = 'expired', finished_at = ?, retry_at = NULL, result_summary = ?,
         error_message = COALESCE(?, error_message) WHERE id = ?",
        params![ms(now()), EXPIRED, error, ex.id],
    )?;
    publish_failure(c, sched, &ex.module, ex.id, EXPIRED)?;
    if matches!(sched.trigger, Some(Trigger::Window { .. })) {
        c.execute(
            "UPDATE schedules SET status = 'completed', next_run_at = NULL, last_result_status = 'expired',
             last_result_summary = ? WHERE id = ?",
            params![EXPIRED, sched.id],
        )?;
    }
    Ok(())
}

/// Recover executions interrupted by a restart and close windows that ended meanwhile.
pub fn recover(app: &App) -> rusqlite::Result<()> {
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let now = now();
    let running: Vec<Execution> = tx
        .prepare(&format!("SELECT {EXECUTION_COLUMNS} FROM executions WHERE status = 'running'"))?
        .query_map([], execution_row)?
        .collect::<rusqlite::Result<_>>()?;
    for ex in running {
        let sched = load_schedule(&tx, ex.schedule_id)?;
        match (ex.deadline_at, sched) {
            (Some(deadline), Some(sched)) if now >= deadline => {
                expire_execution(&tx, &ex, &sched, Some("服务停机期间已超过任务有效时间"))?
            }
            _ => {
                tx.execute(
                    "UPDATE executions SET status = 'pending', retry_at = ?, wait_reason = '服务重启，等待重新执行' WHERE id = ?",
                    params![ms(now), ex.id],
                )?;
            }
        }
    }
    let stale: Vec<(i64, String)> = tx
        .prepare("SELECT id, trigger FROM schedules WHERE status = 'enabled' AND next_run_at < ?")?
        .query_map([ms(now)], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, trigger) in stale {
        if let Ok(Trigger::Window { end, .. }) = serde_json::from_str(&trigger)
            && now >= end
        {
            tx.execute(
                "UPDATE schedules SET status = 'completed', next_run_at = NULL, last_result_status = 'expired',
                     last_result_summary = '服务停机期间已超过任务有效时间' WHERE id = ?",
                [id],
            )?;
        }
    }
    let cutoff = ms(now - Duration::days(60));
    tx.execute("DELETE FROM executions WHERE finished_at < ?", [cutoff])?;
    tx.execute("DELETE FROM notifications WHERE created_at < ? AND status != 'pending'", [cutoff])?;
    tx.commit()
}

/// Turn a due schedule into a pending execution; missed runs coalesce into one.
fn claim(c: &Connection, sched: &Schedule, due_at: Time, now: Time, hooks: Hooks) -> rusqlite::Result<Option<i64>> {
    let Some(trigger) = &sched.trigger else {
        cancel_schedule(c, sched.id)?;
        return Ok(None);
    };
    let next = trigger.next_run(now.max(due_at), false);
    c.execute("UPDATE schedules SET next_run_at = ? WHERE id = ?", params![next.map(ms), sched.id])?;
    let (task_type, module) = (&sched.task_type, &sched.module);
    let scheduled_for = if matches!(trigger, Trigger::Window { .. }) { due_at } else { now };
    let deadline = trigger.deadline(scheduled_for);
    let insert = |status: &str| {
        c.execute(
            "INSERT INTO executions (schedule_id, schedule_version, task_type, module, status, scheduled_for, deadline_at,
             retry_at, finished_at, result_summary) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                sched.id,
                sched.version,
                task_type,
                module,
                status,
                ms(scheduled_for),
                ms(deadline),
                (status == "pending").then(|| ms(now)),
                (status == "expired").then(|| ms(now)),
                (status == "expired").then_some(EXPIRED),
            ],
        )
        .map(|_| c.last_insert_rowid())
    };
    if now >= deadline {
        let id = insert("expired")?;
        publish_failure(c, sched, module, id, EXPIRED)?;
        let closed = matches!(trigger, Trigger::Window { .. }) && next.is_none();
        c.execute(
            "UPDATE schedules SET status = CASE WHEN ?1 THEN 'completed' ELSE status END,
             last_result_status = 'expired', last_result_summary = ?2 WHERE id = ?3",
            params![closed, EXPIRED, sched.id],
        )?;
        return Ok(None);
    }
    let block = (hooks.blocker)(c);
    c.execute("UPDATE schedules SET blocking_reason = ? WHERE id = ?", params![block, sched.id])?;
    let active: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM executions WHERE schedule_id = ? AND status IN ('pending', 'running', 'waiting', 'pending_confirm'))",
        [sched.id],
        |r| r.get(0),
    )?;
    if block.is_some() || active {
        return Ok(None);
    }
    insert("pending").map(Some)
}

/// One scheduler cycle: claim due schedules and executions, spawn them, send notifications.
pub async fn tick(app: &Arc<App>, hooks: Hooks) -> rusqlite::Result<()> {
    let now = now();
    *app.heartbeat.lock().unwrap() = Some(now);
    let claimed = {
        let mut c = app.db.conn();
        let tx = c.transaction()?;
        let mut claimed = vec![];
        let due: Vec<(i64, i64)> = tx
            .prepare("SELECT id, next_run_at FROM schedules WHERE status = 'enabled' AND next_run_at <= ? ORDER BY next_run_at, id")?
            .query_map([ms(now)], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, due_at) in due {
            if let Some(sched) = load_schedule(&tx, id)? {
                claimed.extend(claim(&tx, &sched, from_ms(Some(due_at)).unwrap(), now, hooks)?);
            }
        }
        let retries: Vec<Execution> = tx
            .prepare(&format!(
                "SELECT {EXECUTION_COLUMNS} FROM executions WHERE status IN ('pending', 'pending_confirm', 'waiting')
                 AND (retry_at IS NULL OR retry_at <= ?) ORDER BY id LIMIT 20"
            ))?
            .query_map([ms(now)], execution_row)?
            .collect::<rusqlite::Result<_>>()?;
        let mut skip = app.inflight.lock().unwrap().clone();
        skip.extend(claimed.iter().copied());
        for ex in retries.into_iter().filter(|ex| !skip.contains(&ex.id)) {
            let Some(sched) = load_schedule(&tx, ex.schedule_id)? else { continue };
            if ex.deadline_at.is_some_and(|d| now >= d) {
                expire_execution(&tx, &ex, &sched, None)?;
                continue;
            }
            if sched.status == "cancelled" {
                continue;
            }
            if let Some(reason) = (hooks.blocker)(&tx) {
                tx.execute("UPDATE schedules SET blocking_reason = ? WHERE id = ?", params![reason, sched.id])?;
                tx.execute(
                    "UPDATE executions SET status = 'waiting', wait_reason = ?, retry_at = ? WHERE id = ?",
                    params![reason, ms(now + Duration::seconds(30)), ex.id],
                )?;
                continue;
            }
            claimed.push(ex.id);
        }
        tx.commit()?;
        claimed
    };
    for id in claimed {
        if app.inflight.lock().unwrap().insert(id) {
            let app = app.clone();
            tokio::spawn(async move {
                let _guard = InflightGuard(app.clone(), id);
                if let Err(e) = execute(&app, id, hooks).await {
                    tracing::error!("execution {id} failed: {e}");
                }
            });
        }
    }
    notify::dispatch_due(app).await
}

/// Releases the inflight slot even when the execution task panics.
struct InflightGuard(Arc<App>, i64);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.inflight.lock().unwrap().remove(&self.1);
    }
}

async fn execute(app: &Arc<App>, id: i64, hooks: Hooks) -> rusqlite::Result<()> {
    let _permit = app.jobs.acquire().await.expect("semaphore open");
    let ctx = {
        let c = app.db.conn();
        let Some(ex) = load_execution(&c, id)? else { return Ok(()) };
        let Some(sched) = load_schedule(&c, ex.schedule_id)? else { return Ok(()) };
        if !matches!(ex.status.as_str(), "pending" | "pending_confirm" | "waiting") || sched.status == "cancelled" {
            return Ok(());
        }
        if ex.deadline_at.is_some_and(|d| now() >= d) {
            return expire_execution(&c, &ex, &sched, None);
        }
        let Some(task) = TaskType::parse(&ex.task_type) else { return Ok(()) };
        c.execute(
            "UPDATE executions SET status = 'running', started_at = COALESCE(started_at, ?) WHERE id = ?",
            params![ms(now()), id],
        )?;
        Ctx {
            execution_id: id,
            schedule_id: sched.id,
            task,
            stage: ex.stage,
            params: serde_json::from_str(&sched.params).unwrap_or_default(),
            data: serde_json::from_str(&ex.data).unwrap_or_default(),
        }
    };

    let _module = app.lock(ctx.task.module()).await;
    {
        let c = app.db.conn();
        let (Some(ex), Some(sched)) = (load_execution(&c, id)?, load_schedule(&c, ctx.schedule_id)?) else {
            return Ok(());
        };
        if ex.status != "running" {
            return Ok(());
        }
        let blocked = (hooks.blocker)(&c);
        if blocked.is_some() || sched.status != "enabled" || sched.version != ex.version {
            c.execute(
                "UPDATE executions SET status = 'cancelled', finished_at = ?, result_summary = ?, retry_at = NULL WHERE id = ?",
                params![ms(now()), blocked.as_deref().unwrap_or("计划已停止"), id],
            )?;
            return Ok(());
        }
        if ex.deadline_at.is_some_and(|d| now() >= d) {
            return expire_execution(&c, &ex, &sched, None);
        }
    }
    tracing::debug!("executing task {id} ({})", ctx.task.as_str());
    let task = ctx.task;
    let result = (hooks.runner)(app.clone(), ctx).await;
    tracing::debug!("task {id} ({}): {}", task.as_str(), result.summary);
    finalize(app, id, result)?;
    drop(_module);
    notify::dispatch_due(app).await
}

fn finalize(app: &App, id: i64, result: TaskResult) -> rusqlite::Result<()> {
    let now = now();
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let Some(ex) = load_execution(&tx, id)? else { return Ok(()) };
    let Some(sched) = load_schedule(&tx, ex.schedule_id)? else { return Ok(()) };
    if sched.version != ex.version || sched.status == "cancelled" {
        tx.execute(
            "UPDATE executions SET status = 'cancelled', finished_at = ?, retry_at = NULL WHERE id = ?",
            params![ms(now), id],
        )?;
        return tx.commit();
    }
    let stage = if result.confirm { CONFIRM_STAGE } else { ex.stage.as_str() };
    let is_window = matches!(sched.trigger, Some(Trigger::Window { .. }));
    let mut close_schedule = false;
    let (status, retry_at, finished, retry_count) = match result.outcome {
        Outcome::Succeeded => {
            close_schedule = is_window && result.complete_window;
            ("succeeded", None, true, ex.retry_count)
        }
        Outcome::Waiting => {
            ("waiting", Some(result.resume_at.unwrap_or(now + Duration::seconds(30))), false, ex.retry_count)
        }
        Outcome::PendingConfirm => ("pending_confirm", Some(now + Duration::seconds(10)), false, ex.retry_count),
        Outcome::Failed => {
            let next_try = QUERY_RETRY_DELAYS
                .get(ex.retry_count as usize)
                .filter(|_| result.retryable)
                .map(|s| now + Duration::seconds(*s));
            match next_try {
                Some(at) if ex.deadline_at.is_none_or(|d| at < d) => ("pending", Some(at), false, ex.retry_count + 1),
                // A retry that would land past the deadline expires instead of failing.
                Some(_) => ("expired", None, true, ex.retry_count),
                None => {
                    close_schedule = result.complete_window;
                    ("failed", None, true, ex.retry_count)
                }
            }
        }
    };
    let wait_reason = match result.outcome {
        Outcome::Waiting => result.wait_reason.clone(),
        Outcome::PendingConfirm => {
            Some(result.wait_reason.clone().unwrap_or_else(|| "写操作超时或状态不明确，等待查询确认".into()))
        }
        _ => None,
    };
    let error = match result.outcome {
        Outcome::Failed => Some(result.error.clone().unwrap_or_else(|| result.summary.clone())),
        Outcome::Succeeded => None,
        _ => result.error.clone(),
    };
    tx.execute(
        "UPDATE executions SET status = ?, stage = ?, retry_at = ?, retry_count = ?, wait_reason = ?, result_summary = ?,
         error_message = ?, finished_at = CASE WHEN ? THEN ? ELSE finished_at END WHERE id = ?",
        params![status, stage, retry_at.map(ms), retry_count, wait_reason, result.summary, error, finished, ms(now), id],
    )?;
    tx.execute(
        "UPDATE schedules SET last_result_status = ?, last_result_summary = ?,
         status = CASE WHEN ? THEN 'completed' ELSE status END,
         next_run_at = CASE WHEN ? THEN NULL ELSE next_run_at END WHERE id = ?",
        params![status, result.summary, close_schedule, close_schedule, sched.id],
    )?;
    if matches!(status, "failed" | "expired") {
        publish_failure(&tx, &sched, &ex.module, id, error.as_deref().unwrap_or(EXPIRED))?;
    }
    for mut notice in result.events {
        notice.execution_id = Some(id);
        notify::publish(&tx, &notice)?;
    }
    tx.commit()
}

pub fn start(app: Arc<App>, hooks: Hooks) {
    if let Err(e) = recover(&app) {
        tracing::error!("scheduler recovery failed: {e}");
    }
    tokio::spawn(async move {
        loop {
            let a = app.clone();
            match tokio::spawn(async move { tick(&a, hooks).await }).await {
                Ok(Err(e)) => tracing::error!("scheduler tick failed: {e}"),
                Err(e) => tracing::error!("scheduler tick panicked: {e}"),
                Ok(Ok(())) => {}
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_sh;

    fn t(s: &str) -> Time {
        parse_sh(s, &["%Y-%m-%d %H:%M:%S"]).unwrap()
    }

    #[test]
    fn trigger_next_runs() {
        let window = Trigger::window(t("2026-12-01 10:00:00"), t("2026-12-01 10:02:00"), 30);
        assert_eq!(window.next_run(t("2026-12-01 09:00:00"), true), Some(t("2026-12-01 10:00:00")));
        assert_eq!(window.next_run(t("2026-12-01 10:00:00"), false), Some(t("2026-12-01 10:00:30")));
        assert_eq!(window.next_run(t("2026-12-01 10:00:31"), true), Some(t("2026-12-01 10:01:00")));
        assert_eq!(window.next_run(t("2026-12-01 10:01:45"), false), None);

        let daily = Trigger::Daily { time: "18:00".into() };
        assert_eq!(daily.next_run(t("2026-12-01 17:00:00"), true), Some(t("2026-12-01 18:00:00")));
        assert_eq!(daily.next_run(t("2026-12-01 18:00:00"), false), Some(t("2026-12-02 18:00:00")));
        assert_eq!(daily.deadline(t("2026-12-01 18:00:00")), t("2026-12-01 18:15:00"));
    }
}
