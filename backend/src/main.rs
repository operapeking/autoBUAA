mod api;
mod buaa;
mod crypto;
mod db;
mod modules;
mod notify;
mod scheduler;
mod tasks;
mod util;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rusqlite::Connection;
use tokio::sync::Semaphore;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::buaa::{Account, Net};
use crate::crypto::Cipher;
use crate::db::Db;
use crate::util::Time;

/// Process-wide state shared by the API and the scheduler.
pub struct App {
    pub db: Db,
    pub cipher: Cipher,
    pub cookie_secure: bool,
    /// One lock per business module: scheduled tasks and manual actions never interleave.
    module_locks: [tokio::sync::Mutex<()>; modules::MODULES.len()],
    pub jobs: Semaphore,
    inflight: Mutex<HashSet<i64>>,
    heartbeat: Mutex<Option<Time>>,
    pub delivery: tokio::sync::Mutex<()>,
    /// Serializes logins across modules and the API.
    pub auth: tokio::sync::Mutex<()>,
    /// Cached i北航 native session for the native-login path.
    pub ibuaa: buaa::ibuaa::Cache,
    /// Shared cookie jar for the aTrust PANWEB route.
    pub atrust_jar: buaa::JarCache,
}

impl App {
    pub fn has_module(&self, module: &str) -> bool {
        modules::MODULES.contains(&module)
    }

    pub async fn try_lock(&self, module: &str) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let index = modules::MODULES.iter().position(|m| *m == module)?;
        Some(self.module_locks[index].lock().await)
    }

    pub async fn lock(&self, module: &str) -> tokio::sync::MutexGuard<'_, ()> {
        self.try_lock(module).await.expect("known module")
    }

    pub fn heartbeat(&self) -> Option<Time> {
        *self.heartbeat.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_heartbeat(&self, at: Time) {
        *self.heartbeat.lock().unwrap_or_else(PoisonError::into_inner) = Some(at);
    }

    pub fn inflight(&self) -> MutexGuard<'_, HashSet<i64>> {
        self.inflight.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn net(&self) -> Net {
        self.db.get("network_mode").unwrap_or(Net::Webvpn)
    }

    pub fn account(&self) -> Account {
        self.db.get("account").unwrap_or_default()
    }

    /// Read-modify-write the campus account under the database lock.
    pub fn with_account<R>(&self, f: impl FnOnce(&Connection, &mut Account) -> R) -> rusqlite::Result<R> {
        let c = self.db.conn();
        let mut account: Account = db::get(&c, "account").unwrap_or_default();
        let result = f(&c, &mut account);
        account.updated_at = util::now();
        db::put(&c, "account", &account)?;
        Ok(result)
    }
}

fn env(name: &str, default: &str) -> String {
    std::env::var(format!("AUTOBUAA_{name}")).unwrap_or_else(|_| default.into())
}

async fn healthcheck(bind: &str) -> std::process::ExitCode {
    let port = bind.rsplit(':').next().unwrap_or("8080");
    let ok = buaa::Http::plain(3)
        .get(&format!("http://127.0.0.1:{port}/health"))
        .await
        .is_ok_and(|r| r.status == 200 && r.json().is_some_and(|v| v["status"] == "ok"));
    if ok { std::process::ExitCode::SUCCESS } else { std::process::ExitCode::FAILURE }
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    if let Err(e) = ctrl_c.await {
        tracing::warn!("ctrl_c listener failed: {e}");
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let bind = env("BIND", "0.0.0.0:8080");
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return healthcheck(&bind).await;
    }
    let filter = tracing_subscriber::EnvFilter::new(format!(
        "{},hyper=warn,reqwest=warn,html5ever=warn,selectors=warn",
        env("LOG_LEVEL", "info").to_lowercase()
    ));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let data_dir = PathBuf::from(env("DATA_DIR", "./data"));
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    let app = Arc::new(App {
        db: Db::open(&data_dir.join("autobuaa.sqlite3")).expect("open database"),
        cipher: Cipher::load_or_create(&data_dir.join("secret.key")).expect("load secret key"),
        cookie_secure: env("COOKIE_SECURE", "false").eq_ignore_ascii_case("true"),
        module_locks: Default::default(),
        jobs: Semaphore::new(4),
        inflight: Mutex::default(),
        heartbeat: Mutex::default(),
        delivery: tokio::sync::Mutex::default(),
        auth: tokio::sync::Mutex::default(),
        ibuaa: Default::default(),
        atrust_jar: Default::default(),
    });
    {
        let c = app.db.conn();
        if let Err(e) = notify::seed_rules(&c).and_then(|_| modules::reconcile(&c, &[])) {
            tracing::error!("数据库初始化失败，请删除 data 目录后重新启动: {e}");
            return std::process::ExitCode::FAILURE;
        }
    }
    scheduler::start(app.clone(), scheduler::Hooks { blocker: modules::blocking_reason, runner: tasks::run_boxed });

    let dist = PathBuf::from(env("FRONTEND_DIST_DIR", "frontend/dist"));
    let mut router = api::router(app);
    if dist.join("index.html").exists() {
        router = router.fallback_service(ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html"))));
    }
    let router = router.layer(CatchPanicLayer::new());

    let listener = tokio::net::TcpListener::bind(&bind).await.expect("bind listener");
    tracing::info!("autoBUAA listening on {bind}");
    axum::serve(listener, router).with_graceful_shutdown(shutdown_signal()).await.expect("server");
    std::process::ExitCode::SUCCESS
}
