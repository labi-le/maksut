//! `GET`/`PUT /api/config`: the full `config.toml` tree and one-key writes.

use crate::web::WebState;
use crate::web_api::error;
use crate::*;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};

/// Returns the whole config tree with current values and defaults.
pub(crate) async fn get_config() -> Response {
    let editor = web_config::ConfigEditor::resolve();
    let file = match editor.current().await {
        Ok(file) => file,
        Err(failure) => {
            tracing::warn!(reason = failure.message(), "config.toml read failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, failure.message());
        }
    };
    match editor.describe(config(), &file) {
        Ok(sections) => Json(sections).into_response(),
        Err(failure) => {
            tracing::warn!(reason = failure.message(), "config describe failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, failure.message())
        }
    }
}

#[derive(serde::Deserialize)]
/// One config key update submitted by the Mini App.
pub(crate) struct ConfigEdit {
    /// Dotted key path.
    pub key: String,
    /// New value, validated against the key's kind; absent for a reset.
    #[serde(default)]
    pub value: Option<Value>,
    /// Remove the key from the file so the default applies.
    #[serde(default)]
    pub reset: bool,
}

/// Validates and writes one config key update.
pub(crate) async fn put_config(
    State(state): State<WebState>,
    Json(edit): Json<ConfigEdit>,
) -> Response {
    let _guard = state.config_lock.lock().await;
    let editor = web_config::ConfigEditor::resolve();
    match editor
        .write(&edit.key, edit.value.as_ref(), edit.reset)
        .await
    {
        Ok(value) => {
            tracing::info!(key = edit.key, "config.toml edited from mini app");
            Json(serde_json::json!({
                "key": edit.key,
                "value": value,
                "reset": edit.reset,
                "restart_required": true,
            }))
            .into_response()
        }
        Err(failure) => {
            if failure.is_internal() {
                tracing::error!(
                    key = edit.key,
                    reason = failure.message(),
                    "config.toml write failed"
                );
            }
            let status = if failure.is_internal() {
                StatusCode::INTERNAL_SERVER_ERROR
            } else if failure.is_conflict() {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            error(status, failure.message().to_owned())
        }
    }
}
