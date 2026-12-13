//! Operation registry endpoints. Pipeline runs are tracked here so clients
//! can poll `GET /operations` while a run is in flight; the operation id is
//! the pipeline's own run id.

use std::collections::HashMap;

use axum::{Json, extract::State};
use serde::Serialize;

use crate::{ApiResult, AppState};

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
        self.operations
            .lock()
            .get(id)
            .map(|operation| {
                (
                    operation.completed.unwrap_or(0),
                    operation.total.unwrap_or(0),
                )
            })
            .unwrap_or((0, 0))
    }

    pub fn list(&self) -> Vec<Operation> {
        let mut operations = self.operations.lock().values().cloned().collect::<Vec<_>>();
        operations.sort_by(|left, right| left.id.cmp(&right.id));
        operations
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
