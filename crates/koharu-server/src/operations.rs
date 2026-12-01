//! Operation registry endpoints. Pipeline runs are tracked here so clients
//! can poll `GET /operations` while a run is in flight; the operation id is
//! the pipeline's own run id, and cancellation stops every run — the way the
//! desktop app's stop button does.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Serialize;

use crate::{ApiError, ApiResult, AppState};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OperationStatus {
    Running,
    Completed,
    CompletedWithErrors,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub status: OperationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListOperationsResponse {
    pub operations: Vec<Operation>,
}

#[derive(Default)]
pub struct OperationRegistry {
    operations: parking_lot::Mutex<HashMap<String, Operation>>,
}

impl OperationRegistry {
    pub fn register(&self, id: String, kind: &str) {
        self.operations.lock().insert(
            id.clone(),
            Operation {
                id,
                kind: kind.to_owned(),
                status: OperationStatus::Running,
                error: None,
                completed: Some(0),
                total: Some(0),
            },
        );
    }

    pub fn finish(&self, id: &str, status: OperationStatus, error: Option<String>) {
        if let Some(operation) = self.operations.lock().get_mut(id) {
            operation.status = status;
            operation.error = error;
        }
    }

    pub fn set_progress(&self, id: &str, completed: usize, total: usize) {
        if let Some(operation) = self.operations.lock().get_mut(id) {
            operation.completed = Some(completed);
            operation.total = Some(total);
        }
    }

    #[must_use]
    pub fn progress_snapshot(&self, id: &str) -> (usize, usize) {
        self
            .operations
            .lock()
            .get(id)
            .map(|operation| (operation.completed.unwrap_or(0), operation.total.unwrap_or(0)))
            .unwrap_or((0, 0))
    }

    pub fn list(&self) -> Vec<Operation> {
        let mut operations = self.operations.lock().values().cloned().collect::<Vec<_>>();
        operations.sort_by(|left, right| left.id.cmp(&right.id));
        operations
    }

    pub fn get(&self, id: &str) -> Option<Operation> {
        self.operations.lock().get(id).cloned()
    }
}

// ---------------------------------------------------------------------------
// GET /operations
// ---------------------------------------------------------------------------
pub async fn list_operations(
    State(app): State<std::sync::Arc<AppState>>,
) -> ApiResult<Json<ListOperationsResponse>> {
    Ok(Json(ListOperationsResponse {
        operations: app.operations.list(),
    }))
}

// ---------------------------------------------------------------------------
// GET /operations/{id}
// ---------------------------------------------------------------------------
pub async fn get_operation(
    State(app): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Operation>> {
    app.operations
        .get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("operation {id} is not known")))
}

// ---------------------------------------------------------------------------
// DELETE /operations/{id} — stop every run
// ---------------------------------------------------------------------------
pub async fn cancel_operation(
    State(app): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if app.operations.get(&id).is_none() {
        return Err(ApiError::not_found(format!("operation {id} is not known")));
    }
    app.pipeline.stop();
    Ok(StatusCode::NO_CONTENT)
}
