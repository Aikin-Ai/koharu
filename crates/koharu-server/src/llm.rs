//! LLM selection routes. The translation model is a singleton resource at
//! `/llm/current`: `GET` describes it, `PUT` selects it, `DELETE` forgets it.
//!
//! The selection writes the `[pipeline]` translator's `model` reference —
//! `vendor/model`, optionally `vendor/model:quant` for local GGUF models —
//! like the desktop preferences do. Hosted providers need no load step; local
//! models load lazily when a pipeline first uses them, so both are reported
//! as `ready` once selected.

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
};
use koharu_llm::{KOHARU, VENDORS};
use serde::{Deserialize, Serialize};

use crate::{ApiError, ApiResult, AppState};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LlmTargetKind {
    Local,
    Provider,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LlmTargetRequest {
    kind: LlmTargetKind,
    model_id: String,
    #[serde(default)]
    provider_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LlmLoadRequest {
    target: LlmTargetRequest,
    /// Generation options are accepted and ignored; they live in the
    /// pipeline configuration (`[pipeline.translator]`).
    #[serde(default)]
    #[allow(dead_code)]
    options: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmTarget {
    pub kind: LlmTargetKind,
    pub model_id: String,
    pub provider_id: Option<String>,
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

    pub fn clear(&self) {
        *self.target.lock() = None;
    }

    pub fn target(&self) -> Option<LlmTarget> {
        self.target.lock().clone()
    }
}

// ---------------------------------------------------------------------------
// GET /llm/current
// ---------------------------------------------------------------------------
pub async fn get_current_llm(
    State(app): State<Arc<AppState>>,
) -> ApiResult<Json<LlmState>> {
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
    let vendor = match request.target.kind {
        LlmTargetKind::Local => KOHARU.to_owned(),
        LlmTargetKind::Provider => {
            let provider_id = request
                .target
                .provider_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("provider targets require `providerId`"))?;
            if !VENDORS.contains(&provider_id) {
                return Err(ApiError::bad_request(format!(
                    "unknown LLM provider {provider_id:?}"
                )));
            }
            provider_id.to_owned()
        }
    };
    let model_id = request.target.model_id.trim().to_owned();
    if model_id.is_empty() {
        return Err(ApiError::bad_request("the model id must not be empty"));
    }
    let reference = format!("{vendor}/{model_id}");
    crate::update_pipeline_config(&app, move |config| {
        config.translator.model = reference;
    })
    .await?;
    app.llm.set(LlmTarget {
        kind: request.target.kind,
        model_id: request.target.model_id.trim().to_owned(),
        provider_id: request.target.provider_id,
    });
    tracing::info!(%vendor, "selected translation model");
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// DELETE /llm/current — forget the selected model
// ---------------------------------------------------------------------------
pub async fn delete_current_llm(
    State(app): State<Arc<AppState>>,
) -> ApiResult<StatusCode> {
    app.llm.clear();
    Ok(StatusCode::NO_CONTENT)
}
