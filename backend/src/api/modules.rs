//! Module configuration routes.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Admin, ApiError, ApiResult, AppRef};
use crate::modules::{self, MODULES};
use crate::util::iso;

pub fn routes() -> Router<AppRef> {
    Router::new().route("/modules", get(modules_list)).route("/modules/{module}", put(module_update))
}

fn module_json(module: &str, s: &modules::ModuleState) -> Value {
    json!({
        "module": module,
        "config_json": s.config,
        "health_status": s.health_status,
        "last_error": s.last_error,
        "last_checked_at": iso(s.last_checked_at),
    })
}

async fn modules_list(_: Admin, State(app): State<AppRef>) -> ApiResult {
    let c = app.db.conn();
    let mut names = MODULES.to_vec();
    names.sort();
    Ok(Json(names.iter().map(|m| module_json(m, &modules::get_module(&c, m))).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleUpdate {
    #[serde(default)]
    config_json: Map<String, Value>,
}

async fn module_update(
    _: Admin,
    State(app): State<AppRef>,
    Path(module): Path<String>,
    Json(p): Json<ModuleUpdate>,
) -> ApiResult {
    if !MODULES.contains(&module.as_str()) {
        return Err(ApiError::not_found(&format!("未知模块: {module}")));
    }
    let mut c = app.db.conn();
    let tx = c.transaction()?;
    let mut state = modules::get_module(&tx, &module);
    let config = modules::validate_config(&module, &state.config, &p.config_json)
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    if state.config != config {
        state.config = config;
        modules::put_module(&tx, &module, &state)?;
        modules::reconcile(&tx, &[module.as_str()])?;
    }
    tx.commit()?;
    Ok(Json(module_json(&module, &state)))
}
