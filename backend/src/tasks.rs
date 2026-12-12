//! Business task handlers run by the scheduler.

use std::future::Future;

use crate::App;
use crate::buaa::{BuaaError, boya};
use crate::modules;
use crate::notify::{self, Notice};
use crate::scheduler::{CONFIRM_STAGE, Ctx, Outcome, TaskResult};
use crate::util::{now, text};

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

/// Reservations retry every 10 minutes while selection is open.
const SELECT_RETRY_SECONDS: i64 = 600;

/// Upstream messages meaning "not possible right now"; reservations keep polling on these.
const RETRY_LATER_WORDS: [&str; 7] =
    ["容量已满", "人数已满", "名额已满", "未到选课时间", "不在选课时间", "已选", "重复选择"];

fn captcha_wait(msg: String) -> TaskResult {
    TaskResult { wait_reason: Some(msg), ..TaskResult::wait("统一认证需要验证码，已暂停", 60) }
}

async fn sync(
    app: &App,
    module: &str,
    label: &str,
    run: impl Future<Output = crate::buaa::Result<String>>,
) -> TaskResult {
    match run.await {
        Ok(summary) => TaskResult::succeeded(summary),
        Err(BuaaError::Captcha(msg)) => captcha_wait(msg),
        Err(e) => {
            modules::mark_error(app, module, &e.to_string());
            TaskResult::failed(format!("{label}同步失败: {e}")).retryable(e)
        }
    }
}

pub async fn run(app: &App, ctx: &Ctx) -> TaskResult {
    match ctx.task {
        TaskType::ClassroomSync => {
            sync(app, "classroom", "课堂课表", async {
                let courses = modules::sync_classroom(app).await?;
                Ok(format!("课堂课表已同步: 当日 {} 门课程", courses.len()))
            })
            .await
        }
        TaskType::YgdkSync => {
            sync(app, "ygdk", "阳光打卡", async {
                let o = modules::sync_ygdk(app).await?;
                Ok(format!("阳光打卡已同步: 本学期累计 {} 次", o.term_count.map_or("None".into(), |c| c.to_string())))
            })
            .await
        }
        TaskType::TdSync => {
            sync(app, "td", "体能锻炼", async {
                Ok(match modules::sync_td(app).await?.term_count {
                    Some(count) => format!("体能锻炼已同步: 本学期累计 {count} 次"),
                    None => "体能锻炼已同步: 本学期暂无记录".into(),
                })
            })
            .await
        }
        TaskType::BoyaSync => {
            sync(app, "boya", "博雅课程", async {
                let (courses, chosen, valid) = modules::sync_boya(app).await?;
                Ok(format!("博雅课程已同步: 可选 {courses} 门，已选 {chosen} 门，有效次数 {valid}"))
            })
            .await
        }
        TaskType::BoyaSelect => select(app, ctx).await,
        TaskType::BoyaSignin => sign(app, ctx, 1).await,
        TaskType::BoyaSignout => sign(app, ctx, 2).await,
    }
}

fn course_params(ctx: &Ctx) -> (i64, String) {
    (ctx.params["course_id"].as_i64().unwrap_or(0), text(ctx.params.get("course_name")))
}

fn save_select_pending(app: &App, ctx: &Ctx, pending: bool) -> rusqlite::Result<()> {
    let mut data = ctx.data.clone();
    data["select_pending"] = pending.into();
    app.db
        .conn()
        .execute("UPDATE executions SET data = ? WHERE id = ?", rusqlite::params![data.to_string(), ctx.execution_id])
        .map(drop)
}

enum Step {
    Selected,
    Done(TaskResult),
}

/// Reservation: sign up once selection opens, polling while full; confirm unknown outcomes.
async fn select(app: &App, ctx: &Ctx) -> TaskResult {
    let (course_id, name) = course_params(ctx);
    let net = app.net();
    let mut pending = ctx.data["select_pending"].as_bool().unwrap_or(false);
    let attempt = async {
        let config = boya::all_config(app, net).await?;
        let window = boya::semester_window(&config, now());
        if boya::chosen_courses(app, net, &window).await?.iter().any(|c| c.course_id == course_id) {
            return Ok(Step::Selected);
        }
        if ctx.stage == CONFIRM_STAGE || pending {
            return Ok(Step::Done(TaskResult::wait(format!("等待平台确认报名结果: {name}"), 30)));
        }
        let course = boya::course_detail(app, net, course_id).await?;
        let start = boya::parse_dt(course.select_start.as_deref());
        let end = boya::parse_dt(course.select_end.as_deref());
        let (Some(start), Some(end)) = (start, end) else {
            return Ok(Step::Done(TaskResult::failed("选课窗口无效或已截止").complete()));
        };
        if now() >= end {
            return Ok(Step::Done(TaskResult::failed("选课窗口无效或已截止").complete()));
        }
        if now() < start {
            return Ok(Step::Done(TaskResult::wait_until("等待选课开始", start)));
        }
        if let (Some(max), Some(current)) = (course.max_count, course.current_count)
            && current >= max
        {
            return Ok(Step::Done(TaskResult::wait(format!("名额已满，等待空余名额: {name}"), SELECT_RETRY_SECONDS)));
        }
        // Persist the confirmation marker before sending a non-idempotent request.
        save_select_pending(app, ctx, true)?;
        pending = true;
        boya::select_course(app, net, course_id).await?;
        Ok(Step::Selected)
    };
    let awaiting = |e: BuaaError| TaskResult {
        confirm: true,
        error: Some(e.to_string()),
        ..TaskResult::new(Outcome::PendingConfirm, format!("报名结果待确认: {name}"))
    };
    match attempt.await {
        Ok(Step::Selected) => {
            if let Err(e) = modules::mark_boya_selected(app, course_id) {
                tracing::error!("mark boya selected: {e}");
            }
            TaskResult::succeeded(format!("博雅报名成功: {name}")).complete().event(Notice::new(
                "task_succeeded",
                format!("boya:select_ok:{}", ctx.schedule_id),
                "boya",
                format!("博雅报名成功: {name}"),
                format!("已报名《{name}》"),
            ))
        }
        Ok(Step::Done(result)) => result,
        Err(e @ BuaaError::OutcomeUnknown(_)) => awaiting(e),
        Err(BuaaError::Terminal(msg)) => {
            if let Err(e) = save_select_pending(app, ctx, false) {
                tracing::error!("clear select marker: {e}");
            }
            if RETRY_LATER_WORDS.iter().any(|w| msg.contains(w)) {
                TaskResult::wait(msg, SELECT_RETRY_SECONDS)
            } else {
                TaskResult::failed(format!("博雅报名失败: {msg}")).complete()
            }
        }
        Err(e) if pending => awaiting(e),
        Err(e) => TaskResult::wait(format!("报名出错，等待重试: {e}"), SELECT_RETRY_SECONDS),
    }
}

/// Autonomous sign-in (1) / sign-out (2) inside the platform's sign window.
async fn sign(app: &App, ctx: &Ctx, sign_type: i64) -> TaskResult {
    let (course_id, name) = course_params(ctx);
    let label = if sign_type == 1 { "签到" } else { "签退" };
    let net = app.net();
    let attempt = async {
        let config = boya::all_config(app, net).await?;
        let window = boya::semester_window(&config, now());
        let chosen = boya::chosen_courses(app, net, &window).await?;
        let Some(course) = chosen.into_iter().find(|c| c.course_id == course_id) else {
            let shown = if name.is_empty() { course_id.to_string() } else { name.clone() };
            return Ok(TaskResult {
                error: Some("not_selected".into()),
                ..TaskResult::failed(format!("未在已选课程中找到: {shown}")).complete()
            });
        };
        if sign_type == 1 && !matches!(course.checkin, None | Some(0)) {
            return Ok(TaskResult::succeeded(format!("博雅已签到: {}", course.name)).complete());
        }
        if sign_type == 2 && course.pass_status == Some(1) {
            return Ok(TaskResult::succeeded(format!("博雅已通过考核: {}", course.name)).complete());
        }
        if ctx.stage == CONFIRM_STAGE {
            return Ok(TaskResult::failed(format!("平台状态显示博雅{label}尚未完成，继续尝试"))
                .retryable("pending_confirm_not_yet_done"));
        }
        let config = if course.sign_config.as_object().is_some_and(|o| !o.is_empty()) {
            course.sign_config.clone()
        } else {
            boya::course_detail(app, net, course_id).await?.sign_config
        };
        let (Some(start), Some(end)) = boya::sign_window(&config, sign_type) else {
            return Ok(TaskResult::failed(format!("博雅{label}窗口无效或已结束")).complete());
        };
        if now() >= end {
            return Ok(TaskResult::failed(format!("博雅{label}窗口无效或已结束")).complete());
        }
        if now() < start {
            return Ok(TaskResult::wait_until(format!("博雅{label}时间未到"), start));
        }
        boya::sign_course(app, net, course_id, boya::sign_coordinates(&config)?, sign_type).await?;
        let prefix = if sign_type == 1 { "signin_rem" } else { "signout_rem" };
        notify::expire(&app.db.conn(), "key LIKE ?", [format!("boya:{prefix}:{course_id}:%")])?;
        Ok(TaskResult::succeeded(format!("博雅{label}成功: {}", course.name)).complete().event(Notice::new(
            "task_succeeded",
            format!("boya:sign_ok:{sign_type}:{course_id}"),
            "boya",
            format!("博雅{label}成功: {}", course.name),
            format!("已完成博雅{label}"),
        )))
    };
    match attempt.await {
        Ok(result) => result,
        Err(BuaaError::OutcomeUnknown(msg)) => TaskResult {
            confirm: true,
            wait_reason: Some(msg.clone()),
            ..TaskResult::new(Outcome::PendingConfirm, msg.clone())
        }
        .event(Notice::new(
            "outcome_unknown",
            format!("boya:sign_unknown:{sign_type}:{}", ctx.execution_id),
            "boya",
            format!("博雅{label}结果待确认: {name}"),
            format!("原因: {msg}"),
        )),
        Err(BuaaError::Terminal(msg)) => TaskResult {
            error: Some(msg.clone()),
            ..TaskResult::failed(format!("博雅{label}失败: {msg}")).complete()
        },
        Err(BuaaError::Captcha(msg)) => captcha_wait(msg),
        Err(e) => TaskResult::failed(format!("博雅{label}失败: {e}")).retryable(e),
    }
}
