//! HTTP handlers for delegation settings — the web-mode mirror of the
//! Tauri commands in `commands::delegation`.
//!
//! Both endpoints share the same core helpers (`load_delegation_settings`,
//! `set_delegation_settings_core`) so the clamp + persist + broker
//! re-apply behavior stays identical across transports.

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::delegation::{
    list_observability, load_delegation_preferences, patch_delegation_settings,
    DelegationObservabilityPage, DelegationObservabilityQuery, DelegationPreferences,
    DelegationSettingsPatch,
};

#[derive(Deserialize)]
pub struct DelegationObservabilityParams {
    query: Option<DelegationObservabilityQuery>,
}

pub async fn delegation_list_observability(
    Extension(state): Extension<Arc<AppState>>,
    body: Option<Json<DelegationObservabilityParams>>,
) -> Result<Json<DelegationObservabilityPage>, AppCommandError> {
    let query = body.and_then(|Json(params)| params.query);
    list_observability(
        &state.db.conn,
        &state.delegation_broker,
        Some(&state),
        query,
    )
    .await
    .map(Json)
}

pub async fn get_delegation_settings(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<DelegationPreferences>, AppCommandError> {
    Ok(Json(load_delegation_preferences(&state.db.conn).await))
}

#[derive(Deserialize)]
pub struct SetDelegationSettingsParams {
    pub settings: DelegationSettingsPatch,
}

pub async fn set_delegation_settings(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetDelegationSettingsParams>,
) -> Result<Json<DelegationPreferences>, AppCommandError> {
    let saved = patch_delegation_settings(
        &state.db.conn,
        &state.delegation_broker,
        &state.emitter,
        params.settings,
    )
    .await?;
    Ok(Json(saved))
}
