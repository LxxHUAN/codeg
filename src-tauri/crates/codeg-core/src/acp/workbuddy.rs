//! Shared WorkBuddy setting used both at launch and in database services.
use std::collections::BTreeMap;
use sea_orm::DatabaseConnection;
use crate::db::{error::DbError, service::agent_setting_service};
use crate::models::AgentType;

pub const NO_AUTO_LAUNCH_ENV: &str = "CODEG_WORKBUDDY_NO_AUTO_LAUNCH";
pub fn launch_env_value(runtime_env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    // The spawn applies the sorted env map in order. Windows treats aliases
    // with different casing as the same key, so the last entry wins.
    #[cfg(windows)]
    let configured = runtime_env
        .iter()
        .rev()
        .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then_some(value));
    #[cfg(not(windows))]
    let configured = runtime_env.get(key);
    configured
        .cloned()
        .or_else(|| std::env::var(key).ok())
}

pub fn no_auto_launch(runtime_env: &BTreeMap<String, String>) -> bool {
    runtime_env
        .get(NO_AUTO_LAUNCH_ENV)
        .cloned()
        .or_else(|| launch_env_value(runtime_env, NO_AUTO_LAUNCH_ENV))
        .is_some_and(|value| {
            value.trim() == "1" || value.trim().eq_ignore_ascii_case("true")
        })
}

pub async fn read_no_auto_launch(db: &DatabaseConnection) -> Result<bool, DbError> {
    let setting = agent_setting_service::get_by_agent_type(db, AgentType::WorkBuddy).await?;
    let env = setting.as_ref().and_then(|row| row.env_json.as_deref())
        .and_then(|raw| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok())
        .unwrap_or_default().into_iter()
        .filter_map(|(k,v)| v.as_str().map(|v| (k,v.to_owned()))).collect();
    Ok(no_auto_launch(&env))
}
pub const INSTALL_URL: &str = "https://www.workbuddy.cn/";
pub const DESKTOP_REQUIRED_CODE: &str = "workbuddy_desktop_required";
