//! LLM selection routes. The translation model is a singleton resource at
//! `/llm/current`: `GET` describes it, `PUT` selects it.
//!
//! The selection writes the `[pipeline]` translator's `model` reference —
//! `vendor/model`, optionally `vendor/model:quant` for local GGUF models —
//! like the desktop preferences do. Models load lazily when a pipeline first
//! uses them, so a selection is reported as `ready` immediately.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use koharu_llm::{KOHARU, VENDORS};
use serde::{Deserialize, Serialize};

use crate::{ApiError, ApiResult, AppState};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LlmTargetRequest {
    provider_id: String,
    model_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LlmLoadRequest {
    target: LlmTargetRequest,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmTarget {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LlmStateStatus {
    Empty,
    Ready,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LlmState {
    status: LlmStateStatus,
    target: Option<LlmTarget>,
    error: Option<String>,
}

#[derive(Default)]
pub struct LlmRegistry {
    target: parking_lot::Mutex<Option<LlmTarget>>,
}

impl LlmRegistry {
    pub fn set(&self, target: LlmTarget) {
        *self.target.lock() = Some(target);
    }

    pub fn target(&self) -> Option<LlmTarget> {
        self.target.lock().clone()
    }
}

// ---------------------------------------------------------------------------
// GET /llm/current
// ---------------------------------------------------------------------------
pub async fn get_current_llm(State(app): State<Arc<AppState>>) -> ApiResult<Json<LlmState>> {
    Ok(Json(LlmState {
        status: match app.llm.target() {
            Some(_) => LlmStateStatus::Ready,
            None => LlmStateStatus::Empty,
        },
        target: app.llm.target(),
        error: None,
    }))
}

// ---------------------------------------------------------------------------
// PUT /llm/current — select the translation model (204, load is lazy)
// ---------------------------------------------------------------------------
pub async fn put_current_llm(
    State(app): State<Arc<AppState>>,
    Json(request): Json<LlmLoadRequest>,
) -> ApiResult<StatusCode> {
    let provider_id = request.target.provider_id.trim().to_owned();
    // Koharu's own GGUF models are a vendor of theirs, with no key and no
    // server; `koharu/index-translate-9b` selects one.
    if provider_id != KOHARU && !VENDORS.contains(&provider_id.as_str()) {
        return Err(ApiError::bad_request(format!(
            "unknown LLM provider {provider_id:?}"
        )));
    }
    let model_id = request.target.model_id.trim().to_owned();
    if model_id.is_empty() {
        return Err(ApiError::bad_request("the model id must not be empty"));
    }
    let reference = format!("{provider_id}/{model_id}");
    crate::update_pipeline_config(&app, move |config| {
        config.translator.model = reference;
    })
    .await?;
    app.llm.set(LlmTarget {
        provider_id: provider_id.clone(),
        model_id,
    });
    tracing::info!(%provider_id, "selected translation model");
    Ok(StatusCode::NO_CONTENT)
}
