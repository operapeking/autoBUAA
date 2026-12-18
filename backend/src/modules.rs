//! Module settings, schedule reconciliation, and platform syncs that plan reminders and windows.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, NaiveDate, NaiveTime, TimeZone};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::App;
use crate::buaa::{self, BuaaError, Result, boya, classroom, td, ygdk};
use crate::db;
use crate::notify::{self, Notice, REMINDER_EVENTS};
use crate::scheduler::{Trigger, cancel_active, cancel_schedule, cancel_schedule_by_key, upsert_schedule};
use crate::util::{Time, fmt_sh, now, now_sh, parse_sh, tz};

pub const MODULES: [&str; 4] = ["classroom", "boya", "ygdk", "td"];
pub const BOYA_SELECT_POLL_SECS: i64 = 600;

/// Kinds of business work that can be scheduled. Handlers live in `tasks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskType {
    ClassroomSync,
    ClassroomAutoSign,
    BoyaSync,
    YgdkSync,
    TdSync,
    BoyaSelect,
    BoyaSignin,
    BoyaSignout,
}

impl TaskType {
    const ALL: [TaskType; 8] = [
        Self::ClassroomSync,
        Self::ClassroomAutoSign,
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
            Self::ClassroomAutoSign => "classroom.auto_signin",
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
        self.as_str().split('.').next().expect("task type has module prefix")
    }
}
const COURSE_REMINDERS: [&str; 3] = ["signup_reminder", "signin_reminder", "signout_reminder"];
const CLASSROOM_SIGNIN_BEFORE: i64 = 2;
const CLASSROOM_SIGNIN_AFTER: i64 = 30;

#[derive(Clone, Serialize, Deserialize)]
pub struct ModuleState {
    pub config: Map<String, Value>,
    pub health_status: String,
    pub last_error: Option<String>,
    pub last_checked_at: Option<Time>,
}

fn defaults(module: &str) -> Map<String, Value> {
    let v = match module {
        "classroom" => json!({"auto_sign": true}),
        "boya" => json!({"auto_sign": true, "filter_by_campus": true}),
        "ygdk" => json!({"reminder_time": "18:00"}),
        "td" => json!({"term_target": 32}),
        _ => json!({}),
    };
    v.as_object().cloned().expect("module defaults object")
}

/// Merge `update` over the module's settings, rejecting unknown keys and invalid values.
pub fn validate_config(
    module: &str,
    current: &Map<String, Value>,
    update: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, String> {
    let mut merged = defaults(module);
    for (key, value) in current.iter().chain(update) {
        let Some(default) = merged.get(key) else {
            if update.contains_key(key) {
                return Err(format!("不支持的设置项: {key}"));
            }
            continue;
        };
        let valid = match key.as_str() {
            "reminder_time" => {
                value.as_str().is_some_and(|t| t.len() == 5 && NaiveTime::parse_from_str(t, "%H:%M").is_ok())
            }
            "term_target" => value.as_i64().is_some_and(|n| (1..=10000).contains(&n)),
            _ => std::mem::discriminant(default) == std::mem::discriminant(value),
        };
        if !valid {
            return Err(format!("设置项 {key} 的值无效"));
        }
        merged.insert(key.clone(), value.clone());
    }
    Ok(merged)
}

pub fn get_module(c: &Connection, module: &str) -> ModuleState {
    let mut state = db::get(c, &format!("module:{module}")).unwrap_or_else(|| ModuleState {
        config: defaults(module),
        health_status: "unknown".into(),
        last_error: None,
        last_checked_at: None,
    });
    for (key, value) in defaults(module) {
        state.config.entry(key).or_insert(value);
    }
    state
}

pub fn put_module(c: &Connection, module: &str, state: &ModuleState) -> rusqlite::Result<()> {
    db::put(c, &format!("module:{module}"), state)
}

fn flag(state: &ModuleState, key: &str) -> bool {
    state.config.get(key).and_then(Value::as_bool).unwrap_or(true)
}

fn set_health(c: &Connection, module: &str, error: Option<&str>) -> rusqlite::Result<()> {
    let mut state = get_module(c, module);
    state.health_status = if error.is_some() { "error" } else { "healthy" }.into();
    state.last_error = error.map(str::to_owned);
    state.last_checked_at = Some(now());
    put_module(c, module, &state)
}

pub fn mark_error(app: &App, module: &str, error: &str) {
    if let Err(e) = set_health(&app.db.conn(), module, Some(error)) {
        tracing::error!("mark {module} error: {e}");
    }
}

/// Why business tasks cannot run right now, if anything.
pub fn blocking_reason(c: &Connection) -> Option<String> {
    let account: buaa::Account = db::get(c, "account").unwrap_or_default();
    if account.student_id.is_empty() || account.password.is_none() {
        Some("校园账号尚未配置".into())
    } else if account.auth_status == "captcha_required" {
        Some("统一认证需要验证码，已暂停业务任务".into())
    } else {
        None
    }
}

/// The periodic refresh schedule of each module.
fn refresh_plan(module: &str, state: &ModuleState) -> (TaskType, &'static str, Trigger) {
    let interval = |period| Trigger::Interval { interval: period };
    match module {
        "classroom" => (TaskType::ClassroomSync, "课堂课程更新", interval(3600)),
        "boya" => (TaskType::BoyaSync, "博雅课程更新", interval(3600)),
        "ygdk" => {
            let time = state.config.get("reminder_time").and_then(Value::as_str).unwrap_or("18:00");
            (TaskType::YgdkSync, "阳光打卡进度更新", Trigger::Daily { time: time.into() })
        }
        _ => (TaskType::TdSync, "体能锻炼状态更新", interval(86400)),
    }
}

fn refresh_key(task: TaskType) -> String {
    task.as_str().replace('.', ":")
}

/// Ensure every module's refresh schedule exists. Modules named in `rebuild` had their settings,
/// account or network changed: their course windows and reminders are dropped and refreshed now.
pub fn reconcile(c: &Connection, rebuild: &[&str]) -> rusqlite::Result<()> {
    for module in MODULES {
        let state = get_module(c, module);
        let (task, name, trigger) = refresh_plan(module, &state);
        let (refresh_id, _) =
            upsert_schedule(c, &refresh_key(task), name, task.as_str(), task.module(), &json!({}), &trigger)?;
        if !rebuild.contains(&module) {
            continue;
        }
        cancel_active(c, "schedule_id = ?", [refresh_id])?;
        request_refresh(c, module)?;
        // Course windows are re-planned by the refresh; reservations are user intent and stay.
        let windows: Vec<i64> = c
            .prepare(
                "SELECT id FROM schedules WHERE module = ?1 AND status = 'enabled' AND key != ?2 AND task_type != ?3",
            )?
            .query_map(params![module, refresh_key(task), TaskType::BoyaSelect.as_str()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in windows {
            cancel_schedule(c, id)?;
        }
        notify::expire(c, &format!("module = ? AND event_type IN ('{}')", REMINDER_EVENTS.join("','")), [module])?;
    }
    Ok(())
}

/// Run the module's refresh schedule as soon as possible.
pub fn request_refresh(c: &Connection, module: &str) -> rusqlite::Result<()> {
    let (task, ..) = refresh_plan(module, &get_module(c, module));
    c.execute(
        "UPDATE schedules SET next_run_at = ? WHERE key = ? AND status = 'enabled'",
        params![crate::util::epoch(now()), refresh_key(task)],
    )
    .map(drop)
}

/// Tracks the course windows and reminders one refresh still wants; `finish` drops the rest,
/// so cancelled or rescheduled courses leave no stale work behind.
struct CourseRefresh<'a> {
    c: &'a Connection,
    module: &'static str,
    rules: HashMap<String, (bool, i64)>,
    windows: HashSet<String>,
    reminders: HashSet<String>,
}

impl<'a> CourseRefresh<'a> {
    fn new(c: &'a Connection, module: &'static str) -> rusqlite::Result<Self> {
        let rules = c
            .prepare("SELECT event_type, enabled, advance FROM notification_rules WHERE module = ?")?
            .query_map([module], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { c, module, rules, windows: HashSet::new(), reminders: HashSet::new() })
    }

    /// Queue a reminder `advance` before `starts_at`, reviving one whose time moved.
    fn remind(
        &mut self,
        event_type: &'static str,
        key: String,
        title: String,
        body: String,
        starts_at: Time,
        expires_at: Time,
    ) -> rusqlite::Result<()> {
        let (enabled, advance) =
            self.rules.get(event_type).copied().unwrap_or((true, if event_type == "signup_reminder" { 5 } else { 15 }));
        let send_at = starts_at - Duration::minutes(advance);
        if !enabled || send_at >= expires_at {
            return Ok(());
        }
        self.reminders.insert(key.clone());
        let mut notice = Notice::new(event_type, key, self.module, title, body);
        notice.send_at = Some(send_at);
        notice.expires_at = Some(expires_at);
        notice.reschedule = true;
        notify::publish(self.c, &notice).map(drop)
    }

    fn plan_window(
        &mut self,
        name: String,
        task: TaskType,
        key: String,
        params: Value,
        start: Time,
        end: Time,
    ) -> rusqlite::Result<()> {
        upsert_schedule(self.c, &key, &name, task.as_str(), task.module(), &params, &Trigger::window(start, end, 30))?;
        self.windows.insert(key);
        Ok(())
    }

    /// Whether the window ending at `end` already succeeded (the action is done).
    fn window_completed(&self, key: &str, end: Time) -> rusqlite::Result<bool> {
        let trigger: Option<String> = rusqlite::OptionalExtension::optional(self.c.query_row(
            "SELECT trigger FROM schedules WHERE key = ? AND status = 'completed' AND last_result_status = 'succeeded'",
            [key],
            |r| r.get(0),
        ))?;
        Ok(
            matches!(trigger.and_then(|t| serde_json::from_str(&t).ok()), Some(Trigger::Window { end: e, .. }) if e == end),
        )
    }

    fn finish(self) -> rusqlite::Result<()> {
        let windows: Vec<(i64, String, String)> = self
            .c
            .prepare(
                "SELECT id, key, trigger FROM schedules WHERE module = ? AND status = 'enabled' AND task_type != ?",
            )?
            .query_map(params![self.module, TaskType::BoyaSelect.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, key, trigger) in windows {
            let is_window = matches!(serde_json::from_str(&trigger), Ok(Trigger::Window { .. }));
            if is_window && !self.windows.contains(&key) {
                cancel_schedule(self.c, id)?;
            }
        }
        let pending: Vec<(i64, String)> = self
            .c
            .prepare(
                "SELECT id, key FROM notifications WHERE module = ? AND status = 'pending' AND event_type IN (?, ?, ?)",
            )?
            .query_map(params![self.module, COURSE_REMINDERS[0], COURSE_REMINDERS[1], COURSE_REMINDERS[2]], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (id, _) in pending.into_iter().filter(|(_, k)| !self.reminders.contains(k)) {
            notify::expire(self.c, "id = ?", [id])?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Default)]
pub struct ClassroomCache {
    pub date: String,
    pub courses: Vec<classroom::Course>,
    pub synced_at: Option<Time>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct BoyaCache {
    pub courses: Vec<boya::Course>,
    pub synced_at: Option<Time>,
}

#[derive(Serialize, Deserialize)]
pub struct Snapshot<T> {
    pub payload: T,
    pub synced_at: Time,
}

fn parse_classroom_dt(value: &str, date: &str) -> Option<Time> {
    let formats = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y/%m/%d %H:%M:%S", "%Y/%m/%d %H:%M"];
    parse_sh(value, &formats).or_else(|| {
        let text = value.trim();
        let tod = match text.len() {
            5 => NaiveTime::parse_from_str(text, "%H:%M").ok()?,
            8 => NaiveTime::parse_from_str(text, "%H:%M:%S").ok()?,
            _ => return None,
        };
        let day = NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
        Some(tz().from_local_datetime(&day.and_time(tod)).single()?.to_utc())
    })
}

/// Auto sign-in window around class time.
fn classroom_signin_window(begin: Time, end: Time) -> Option<(Time, Time)> {
    let start = begin - Duration::minutes(CLASSROOM_SIGNIN_BEFORE);
    let finish = (begin + Duration::minutes(CLASSROOM_SIGNIN_AFTER)).min(end);
    (start < finish).then_some((start, finish))
}

pub async fn sync_classroom(app: &App) -> Result<Vec<classroom::Course>> {
    let date = now_sh().format("%Y%m%d").to_string();
    let mut courses = classroom::today_courses(app, app.net(), &date).await?;
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let mut refresh = CourseRefresh::new(&tx, "classroom")?;
    let auto_sign = flag(&get_module(&tx, "classroom"), "auto_sign");
    for course in courses.iter_mut().filter(|c| !c.signed()) {
        let begin = parse_classroom_dt(&course.class_begin_time, &date);
        let end = parse_classroom_dt(&course.class_end_time, &date);
        let (Some(begin), Some(end)) = (begin, end) else { continue };
        if now() >= end {
            continue;
        }
        let key = format!("classroom:signin:{}:{date}", course.course_sched_id);
        let window = classroom_signin_window(begin, end);
        if let Some((_, window_end)) = window
            && refresh.window_completed(&key, window_end)?
        {
            course.sign_status = 1;
            continue;
        }
        refresh.remind(
            "signin_reminder",
            format!("classroom:reminder:{}:{date}", course.course_sched_id),
            format!("课堂签到提醒: {}", course.course_name),
            format!("上课时间 {} ~ {}", fmt_sh(begin, "%H:%M"), fmt_sh(end, "%H:%M")),
            begin,
            end,
        )?;
        if auto_sign
            && let Some((window_start, window_end)) = window
            && now() < window_end
        {
            let params = json!({
                "course_sched_id": course.course_sched_id,
                "course_name": course.course_name,
                "date": date,
            });
            refresh.plan_window(
                format!("课堂自动签到: {}", course.course_name),
                TaskType::ClassroomAutoSign,
                key,
                params,
                window_start,
                window_end,
            )?;
        }
    }
    db::put(
        &tx,
        "classroom_courses",
        &ClassroomCache { date: date.clone(), courses: courses.clone(), synced_at: Some(now()) },
    )?;
    refresh.finish()?;
    set_health(&tx, "classroom", None)?;
    tx.commit()?;
    Ok(courses)
}

/// Mark a course signed in the classroom cache and expire its pending reminder.
pub fn mark_classroom_signed(app: &App, course_sched_id: &str, date: &str) -> rusqlite::Result<()> {
    let c = app.db.conn();
    let mut cache: ClassroomCache = db::get(&c, "classroom_courses").unwrap_or_default();
    if cache.date == date
        && let Some(course) = cache.courses.iter_mut().find(|x| x.course_sched_id == course_sched_id)
    {
        course.sign_status = 1;
        db::put(&c, "classroom_courses", &cache)?;
    }
    notify::expire(&c, "key = ?", [format!("classroom:reminder:{course_sched_id}:{date}")])
}

pub async fn sync_td(app: &App) -> Result<td::Overview> {
    let student_id = app.account().student_id;
    if student_id.is_empty() {
        return Err(BuaaError::Other("校园账号尚未配置".into()));
    }
    let overview = td::overview(app, app.net()).await?;
    let c = app.db.conn();
    if db::get::<buaa::Account>(&c, "account").unwrap_or_default().student_id != student_id {
        return Err(BuaaError::Other("校园账号已变更，体能锻炼状态需刷新".into()));
    }
    db::put(
        &c,
        "snapshot:td",
        &Snapshot { payload: json!({"student_id": student_id, "overview": &overview}), synced_at: now() },
    )?;
    set_health(&c, "td", None)?;
    Ok(overview)
}

pub async fn sync_ygdk(app: &App) -> Result<ygdk::Overview> {
    let overview = ygdk::overview(app, app.net()).await?;
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    db::put(&tx, "snapshot:ygdk", &Snapshot { payload: &overview, synced_at: now() })?;
    let state = get_module(&tx, "ygdk");
    let reminder_time = state.config.get("reminder_time").and_then(Value::as_str).unwrap_or("18:00");
    let local = now_sh();
    // Remind only while both cumulative and current progress are below their platform targets.
    let behind = |count: Option<i64>, target: Option<i64>| count.is_some_and(|n| 0 <= n && n < target.unwrap_or(0));
    let due = behind(overview.term_count, overview.term_target) && behind(overview.week_count, overview.week_target);
    if local.format("%H:%M").to_string().as_str() >= reminder_time && due {
        let tomorrow = local.date_naive().succ_opt().and_then(|d| d.and_hms_opt(0, 0, 0));
        let show = |v: Option<i64>| v.map_or("None".into(), |n| n.to_string());
        let mut notice = Notice::new(
            "exercise_reminder",
            format!("ygdk:reminder:{}:{}", show(overview.term_id), local.date_naive()),
            "ygdk",
            "阳光打卡提醒",
            format!(
                "本学期 {}/{}，当前 {}/{}，记得打卡。",
                show(overview.term_count),
                show(overview.term_target),
                show(overview.week_count),
                show(overview.week_target)
            ),
        );
        notice.expires_at = tomorrow.and_then(|dt| tz().from_local_datetime(&dt).single()).map(|t| t.to_utc());
        notify::publish(&tx, &notice)?;
    } else {
        notify::expire(&tx, "module = 'ygdk' AND event_type = 'exercise_reminder'", [])?;
    }
    set_health(&tx, "ygdk", None)?;
    tx.commit()?;
    Ok(overview)
}

/// Overlay enrollment state from the chosen list onto the catalogue courses.
fn merge_chosen(courses: &[boya::Course], chosen: &[boya::Course]) -> Vec<boya::Course> {
    let mut merged = courses.to_vec();
    for ch in chosen {
        match merged.iter_mut().find(|c| c.course_id == ch.course_id) {
            None => merged.push(ch.clone()),
            Some(base) => {
                base.selected = true;
                base.chosen_id = ch.chosen_id;
                base.checkin = ch.checkin;
                base.pass_status = ch.pass_status;
                base.score = ch.score;
                let empty = |v: &Value| v.as_object().is_none_or(Map::is_empty);
                if empty(&base.sign_config) && !empty(&ch.sign_config) {
                    base.sign_config = ch.sign_config.clone();
                    base.has_autonomous_sign = ch.has_autonomous_sign;
                    base.sign_method = ch.sign_method.clone();
                }
            }
        }
    }
    merged
}

fn remind_signup(refresh: &mut CourseRefresh, c: &boya::Course, user_campus: &str) -> rusqlite::Result<()> {
    let (Some(start), Some(end)) = (boya::parse_dt(c.select_start.as_deref()), boya::parse_dt(c.select_end.as_deref()))
    else {
        return Ok(());
    };
    let full = c.max_count.is_some_and(|max| max != 0 && c.current_count.unwrap_or(0) >= max);
    if start >= end
        || c.selected
        || now() >= end
        || full
        || (user_campus != "全部" && !boya::matches_campus(c, user_campus))
    {
        return Ok(());
    }
    let sub = if c.sub_category.is_empty() { "未分类" } else { &c.sub_category };
    let head = format!("分类: {sub} / {}\n地点: {} {}", c.sign_method, c.resolved_campus, c.location);
    refresh.remind(
        "signup_reminder",
        format!("boya:signup_rem:{}:{}", c.course_id, c.select_start.as_deref().unwrap_or_default()),
        format!("博雅选课提醒: {}", c.name),
        format!("{}\n选课: {} ~ {}", head.trim_end(), fmt_sh(start, "%m-%d %H:%M"), fmt_sh(end, "%m-%d %H:%M")),
        start,
        end,
    )
}

pub fn boya_sign_key(course_id: i64, sign_type: i64) -> String {
    let prefix = if sign_type == 1 { "sign" } else { "signout" };
    format!("boya:{prefix}:{course_id}")
}

pub fn boya_reservation_key(course_id: i64) -> String {
    format!("boya:reserve:{course_id}")
}

pub fn boya_schedule_states(c: &Connection) -> rusqlite::Result<(HashSet<String>, HashMap<String, String>)> {
    let completed: HashSet<String> = c
        .prepare(
            "SELECT key FROM schedules WHERE module = 'boya' AND status = 'completed' AND last_result_status = 'succeeded'",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let reservations: HashMap<String, String> = c
        .prepare("SELECT key, status FROM schedules WHERE task_type = ?")?
        .query_map([TaskType::BoyaSelect.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok((completed, reservations))
}

pub fn upsert_boya_reservation(
    c: &Connection,
    course_id: i64,
    course_name: &str,
    start: Time,
    end: Time,
) -> rusqlite::Result<String> {
    let params = json!({"course_id": course_id, "course_name": course_name});
    let name = format!("博雅预约报名: {course_name}");
    let trigger = Trigger::window(start, end, BOYA_SELECT_POLL_SECS);
    let task = TaskType::BoyaSelect;
    let (_, status) =
        upsert_schedule(c, &boya_reservation_key(course_id), &name, task.as_str(), task.module(), &params, &trigger)?;
    Ok(status)
}

pub fn cancel_boya_reservation(c: &Connection, course_id: i64) -> rusqlite::Result<()> {
    cancel_schedule_by_key(c, &boya_reservation_key(course_id))
}

fn sync_sign_windows(refresh: &mut CourseRefresh, c: &boya::Course, auto_sign: bool) -> rusqlite::Result<()> {
    // (action, label, sign type, attendance codes meaning "not done yet",
    //  course time bounds used when the course has no sign window)
    let actions = [
        ("signin", "签到", 1, &[None, Some(0)][..], (&c.course_start, &c.course_end)),
        ("signout", "签退", 2, &[None, Some(0), Some(5), Some(6)][..], (&c.course_end, &None)),
    ];
    for (action, label, sign_type, pending, (course_time, course_time_end)) in actions {
        let (start, end) = boya::sign_window(&c.sign_config, sign_type);
        let key = boya_sign_key(c.course_id, sign_type);
        if !pending.contains(&c.checkin) || end.map(|e| refresh.window_completed(&key, e)).transpose()? == Some(true) {
            continue;
        }
        // Regular courses have no sign window; remind around the course time instead.
        let reminder_start = start.or_else(|| boya::parse_dt(course_time.as_deref()));
        let reminder_end = end
            .or_else(|| boya::parse_dt(course_time_end.as_deref()))
            .or_else(|| reminder_start.map(|s| s + Duration::minutes(15)));
        if let (Some(rs), Some(re)) = (reminder_start, reminder_end)
            && now() < re
        {
            let field = if sign_type == 1 { "signStartDate" } else { "signOutStartDate" };
            let start_key = crate::util::opt_text(c.sign_config.get(field))
                .or_else(|| course_time.clone())
                .unwrap_or_else(|| "None".into());
            let body = match (start, end) {
                (Some(s), Some(e)) => format!("{label}时间 {} ~ {}", fmt_sh(s, "%m-%d %H:%M"), fmt_sh(e, "%H:%M")),
                _ => format!("课程{}时间 {}", if sign_type == 1 { "开始" } else { "结束" }, fmt_sh(rs, "%m-%d %H:%M")),
            };
            let event = if sign_type == 1 { "signin_reminder" } else { "signout_reminder" };
            refresh.remind(
                event,
                format!("boya:{action}_rem:{}:{start_key}", c.course_id),
                format!("博雅{label}提醒: {}", c.name),
                body,
                rs,
                re,
            )?;
        }
        if let (true, true, Some(s), Some(e)) = (auto_sign, c.has_autonomous_sign, start, end)
            && s < e
            && now() < e
        {
            let task = if sign_type == 1 { TaskType::BoyaSignin } else { TaskType::BoyaSignout };
            let params = json!({"course_id": c.course_id, "course_name": c.name});
            refresh.plan_window(format!("博雅自主{label}: {}", c.name), task, key, params, s, e)?;
        }
    }
    Ok(())
}

/// Refresh catalogue, enrollment and statistics; returns (catalogue, chosen, valid count).
pub async fn sync_boya(app: &App) -> Result<(usize, usize, i64)> {
    let net = app.net();
    let config = boya::all_config(app, net).await?;
    let window = boya::semester_window(&config, now());
    let courses = boya::query_courses(app, net).await?;
    let chosen = boya::chosen_courses(app, net, &window).await?;
    let stats = boya::statistics(app, net).await?;

    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let mut refresh = CourseRefresh::new(&tx, "boya")?;
    let state = get_module(&tx, "boya");
    let account: buaa::Account = db::get(&tx, "account").unwrap_or_default();
    let user_campus = if flag(&state, "filter_by_campus") { account.campus } else { "全部".into() };
    let merged = merge_chosen(&courses, &chosen);
    for course in &merged {
        remind_signup(&mut refresh, course, &user_campus)?;
        if course.selected && course.pass_status != Some(1) {
            sync_sign_windows(&mut refresh, course, flag(&state, "auto_sign"))?;
        }
    }
    db::put(&tx, "boya_courses", &BoyaCache { courses: merged, synced_at: Some(now()) })?;
    db::put(&tx, "snapshot:boya_stats", &Snapshot { payload: &stats, synced_at: now() })?;
    refresh.finish()?;
    set_health(&tx, "boya", None)?;
    tx.commit()?;
    Ok((courses.len(), chosen.len(), stats.valid_count))
}

pub fn mark_boya_selected(app: &App, course_id: i64) -> rusqlite::Result<()> {
    let c = app.db.conn();
    let mut cache: BoyaCache = db::get(&c, "boya_courses").unwrap_or_default();
    if let Some(course) = cache.courses.iter_mut().find(|x| x.course_id == course_id) {
        course.selected = true;
        db::put(&c, "boya_courses", &cache)?;
    }
    request_refresh(&c, "boya")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_config_validation() {
        let empty = Map::new();
        let ok = validate_config("ygdk", &empty, json!({"reminder_time": "07:30"}).as_object().unwrap()).unwrap();
        assert_eq!(ok["reminder_time"], "07:30");
        assert!(validate_config("ygdk", &empty, json!({"reminder_time": "25:00"}).as_object().unwrap()).is_err());
        assert!(validate_config("td", &empty, json!({"term_target": 0}).as_object().unwrap()).is_err());
        assert!(validate_config("boya", &empty, json!({"bogus": 1}).as_object().unwrap()).is_err());
        let boya = validate_config("boya", &empty, json!({"auto_sign": false}).as_object().unwrap()).unwrap();
        assert_eq!(boya["filter_by_campus"], true);
        let classroom = validate_config("classroom", &empty, json!({"auto_sign": false}).as_object().unwrap()).unwrap();
        assert_eq!(classroom["auto_sign"], false);
        assert!(validate_config("classroom", &empty, json!({"auto_sign": "no"}).as_object().unwrap()).is_err());
    }

    #[test]
    fn classroom_signin_window_bounds() {
        let begin = parse_sh("2026-12-18 10:00:00", &["%Y-%m-%d %H:%M:%S"]).unwrap();
        let end = parse_sh("2026-12-18 11:40:00", &["%Y-%m-%d %H:%M:%S"]).unwrap();
        assert_eq!(
            classroom_signin_window(begin, end),
            Some((
                parse_sh("2026-12-18 09:58:00", &["%Y-%m-%d %H:%M:%S"]).unwrap(),
                parse_sh("2026-12-18 10:30:00", &["%Y-%m-%d %H:%M:%S"]).unwrap()
            ))
        );
        let short_end = parse_sh("2026-12-18 10:15:00", &["%Y-%m-%d %H:%M:%S"]).unwrap();
        assert_eq!(
            classroom_signin_window(begin, short_end),
            Some((parse_sh("2026-12-18 09:58:00", &["%Y-%m-%d %H:%M:%S"]).unwrap(), short_end))
        );
    }

    #[test]
    fn task_types_roundtrip() {
        assert_eq!(TaskType::parse("classroom.auto_signin"), Some(TaskType::ClassroomAutoSign));
        assert_eq!(TaskType::ClassroomAutoSign.module(), "classroom");
    }
}
