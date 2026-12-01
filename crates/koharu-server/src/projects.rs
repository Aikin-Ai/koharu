//! Project lifecycle routes. Projects live in the same folder the desktop
//! application uses (its `projects` folder — beside the executable on Windows
//! releases, under the user's local data folder otherwise), so projects
//! created here open in the desktop app and vice versa. A project is one
//! `.khr` file; its `id` is the file stem. Clients never supply filesystem
//! paths.

use std::{path::PathBuf, time::UNIX_EPOCH};

use anyhow::Context as _;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use koharu_scene::{EXTENSION, Meta, Session};
use serde::{Deserialize, Serialize};

use crate::{ApiError, ApiResult, AppState, ServerProject};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    /// Stable identifier — the `.khr` file stem.
    pub id: String,
    pub name: String,
    /// Absolute filesystem path. Informational only.
    pub path: String,
    /// Last modification time of the project file, ms since epoch.
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectRequest {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenProjectRequest {
    pub id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListProjectsResponse {
    pub projects: Vec<ProjectSummary>,
}

pub struct ProjectLibrary {
    root: PathBuf,
}

impl ProjectLibrary {
    /// The desktop application's project folder: `koharu_runtime::root()`
    /// when there is one (a Windows release install), the local data folder
    /// under the app's identifier otherwise.
    pub fn new() -> ApiResult<Self> {
        let root = match koharu_runtime::root() {
            Some(folder) => folder.join("projects"),
            None => dirs::data_local_dir()
                .context("the user's local data folder is unknown")
                .map_err(ApiError::internal)?
                .join("Koharu")
                .join("projects"),
        };
        Self::with_root(root)
    }

    pub fn with_root(root: PathBuf) -> ApiResult<Self> {
        std::fs::create_dir_all(&root)
            .with_context(|| format!("failed to create {}", root.display()))
            .map_err(ApiError::internal)?;
        Ok(Self { root })
    }

    fn path_of(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.{EXTENSION}"))
    }

    /// New projects take the preferences' font styles, like the desktop app's
    /// library does.
    fn preferred() -> ApiResult<Meta> {
        let config: koharu_renderer::RendererConfig =
            koharu_config::get().map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
        let mut meta = Meta::default();
        for (kernel, faces) in config.styles {
            meta.styles.insert(kernel, faces.into_iter().collect());
        }
        Ok(meta)
    }

    pub fn list(&self) -> ApiResult<Vec<ProjectSummary>> {
        let mut projects = std::fs::read_dir(&self.root)
            .with_context(|| format!("failed to read {}", self.root.display()))
            .map_err(ApiError::internal)?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let path = entry.path();
                if !path.is_file()
                    || !path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
                {
                    return None;
                }
                let id = path.file_stem()?.to_str()?.to_owned();
                let updated = std::fs::metadata(&path)
                    .ok()?
                    .modified()
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                let updated_at_ms = updated
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX);
                Some((
                    updated_at_ms,
                    ProjectSummary {
                        id: id.clone(),
                        name: id,
                        path: path.display().to_string(),
                        updated_at_ms,
                    },
                ))
            })
            .collect::<Vec<_>>();
        projects.sort_unstable_by(|(left_used, left), (right_used, right)| {
            right_used
                .cmp(left_used)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        Ok(projects.into_iter().map(|(_, project)| project).collect())
    }

    pub async fn open(&self, id: &str) -> ApiResult<ServerProject> {
        let path = self.path_of(id);
        if !path.is_file() {
            return Err(ApiError::not_found(format!(
                "project {id:?} does not exist under {}",
                self.root.display()
            )));
        }
        let session = tokio::task::spawn_blocking(move || {
            Session::open(&path, Self::preferred()?).map_err(|error| anyhow::anyhow!(error))
        })
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
        .map_err(|error| ApiError::internal(error))?;
        Ok(ServerProject {
            name: id.to_owned(),
            session: std::sync::Arc::new(parking_lot::Mutex::new(session)),
        })
    }

    pub async fn create(&self, name: &str) -> ApiResult<ServerProject> {
        let path = self.path_of(name);
        if path.exists() {
            return Err(ApiError::bad_request(format!(
                "a project named {name:?} already exists"
            )));
        }
        let session = tokio::task::spawn_blocking(move || {
            Session::create(&path, Self::preferred()?).map_err(|error| anyhow::anyhow!(error))
        })
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
        .map_err(|error| ApiError::internal(error))?;
        Ok(ServerProject {
            name: name.to_owned(),
            session: std::sync::Arc::new(parking_lot::Mutex::new(session)),
        })
    }

    pub async fn delete(&self, id: &str) -> ApiResult<()> {
        let path = self.path_of(id);
        if !path.is_file() {
            return Err(ApiError::not_found(format!("project {id:?} does not exist")));
        }
        tokio::task::spawn_blocking(move || {
            Session::remove(&path)
                .with_context(|| format!("failed to delete {}", path.display()))
                .map_err(|error| anyhow::anyhow!(error))
        })
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
        .map_err(|error| ApiError::internal(error))
    }
}

/// Project names are file stems: reject anything unsafe on Windows.
fn validate_project_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("the project name must not be empty"));
    }
    if name.len() > 80 {
        return Err(ApiError::bad_request(
            "the project name must be at most 80 characters",
        ));
    }
    if name.chars().any(|character| {
        character.is_control() || matches!(character, '<' | '>' | ':' | '"' | '/' | '\\' | '?' | '*' | '|')
    }) {
        return Err(ApiError::bad_request(
            "the project name must not contain path separators or control characters",
        ));
    }
    if name.ends_with('.') || name.ends_with(' ') || name.starts_with('.') {
        return Err(ApiError::bad_request(
            "the project name must not start or end with dots or spaces",
        ));
    }
    Ok(name.to_owned())
}

fn summary_of(project: &ServerProject) -> ProjectSummary {
    let path = project.session.lock().path().to_owned();
    ProjectSummary {
        id: project.name.clone(),
        name: project.name.clone(),
        path: path.display().to_string(),
        updated_at_ms: file_ms(&path),
    }
}

// ---------------------------------------------------------------------------
// GET /projects
// ---------------------------------------------------------------------------
pub async fn list_projects(
    State(app): State<std::sync::Arc<AppState>>,
) -> ApiResult<Json<ListProjectsResponse>> {
    Ok(Json(ListProjectsResponse {
        projects: app.library.list()?,
    }))
}

// ---------------------------------------------------------------------------
// POST /projects — create a new project and make it the current one
// ---------------------------------------------------------------------------
pub async fn create_project(
    State(app): State<std::sync::Arc<AppState>>,
    Json(request): Json<CreateProjectRequest>,
) -> ApiResult<(StatusCode, Json<ProjectSummary>)> {
    let name = validate_project_name(&request.name)?;
    let project = app.library.create(&name).await?;
    let summary = summary_of(&project);
    *app.current.lock().await = Some(project);
    tracing::info!(%name, "created project");
    Ok((StatusCode::CREATED, Json(summary)))
}

// ---------------------------------------------------------------------------
// PUT /projects/current — open a managed project by id
// ---------------------------------------------------------------------------
pub async fn put_current_project(
    State(app): State<std::sync::Arc<AppState>>,
    Json(request): Json<OpenProjectRequest>,
) -> ApiResult<Json<ProjectSummary>> {
    let id = validate_project_name(&request.id)?;
    let current = app.current.lock().await;
    if current.as_ref().is_some_and(|project| project.name == id) {
        return Ok(Json(summary_of(current.as_ref().expect("checked above"))));
    }
    drop(current);
    let project = app.library.open(&id).await?;
    let summary = summary_of(&project);
    *app.current.lock().await = Some(project);
    tracing::info!(%id, "opened project");
    Ok(Json(summary))
}

// ---------------------------------------------------------------------------
// DELETE /projects/current — close the current project
// ---------------------------------------------------------------------------
pub async fn delete_current_project(
    State(app): State<std::sync::Arc<AppState>>,
) -> ApiResult<StatusCode> {
    let closed = app.current.lock().await.take();
    if let Some(project) = closed {
        app.pipeline.close(project.session.lock().id());
        tracing::info!(name = %project.name, "closed project");
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// DELETE /projects/{id} — delete a managed project
// ---------------------------------------------------------------------------
pub async fn delete_project(
    State(app): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let id = validate_project_name(&id)?;
    if app.current.lock().await.as_ref().is_some_and(|project| project.name == id) {
        return Err(ApiError::bad_request(format!(
            "project {id:?} is currently open; close it before deleting"
        )));
    }
    app.library.delete(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn file_ms(path: &std::path::Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}


