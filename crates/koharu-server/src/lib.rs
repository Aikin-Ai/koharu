//! Koharu's headless HTTP API server.
//!
//! Serves the `/api/v1` contract consumed by browser extensions (project
//! lifecycle, page import, pipeline runs, operations polling, rendered export,
//! LLM selection, provider credentials). All state lives in the same places
//! the desktop application uses: projects in the `projects` folder beside the
//! app's data, configuration in `~/.koharu/config.toml`, credentials in the
//! age-encrypted secrets file the desktop app shares.

mod config_routes;
mod error;
mod export;
mod llm;
mod operations;
mod pages;
mod pipelines;
mod projects;

use std::{path::PathBuf, sync::Arc};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    routing::{delete, get, post, put},
};
use tower_http::cors::CorsLayer;

pub use error::{ApiError, ApiResult};
pub use projects::ProjectLibrary;

/// One open project backed by a durable scene session on disk.
pub struct ServerProject {
    pub name: String,
    pub session: Arc<parking_lot::Mutex<koharu_scene::Session>>,
}

/// Shared state threaded through every handler.
pub struct AppState {
    pub library: ProjectLibrary,
    pub pipeline: koharu_pipeline::Pipeline,
    pub current: tokio::sync::Mutex<Option<ServerProject>>,
    pub operations: Arc<operations::OperationRegistry>,
    pub llm: Arc<llm::LlmRegistry>,
    pub renderer: koharu_renderer::Renderer,
}

/// Multipart page uploads carry full-resolution manga scans.
const MAX_BODY_SIZE: usize = 1024 * 1024 * 1024;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .nest(
            "/api/v1",
            Router::new()
                .route(
                    "/projects",
                    get(projects::list_projects).post(projects::create_project),
                )
                .route(
                    "/projects/current",
                    put(projects::put_current_project).delete(projects::delete_current_project),
                )
                .route("/projects/current/export", post(export::export_current_project))
                .route("/projects/{id}", delete(projects::delete_project))
                .route("/pages", post(pages::create_pages))
                .route("/pipelines", post(pipelines::start_pipeline))
                .route(
                    "/operations",
                    get(operations::list_operations),
                )
                .route(
                    "/operations/{id}",
                    get(operations::get_operation).delete(operations::cancel_operation),
                )
                .route(
                    "/llm/current",
                    get(llm::get_current_llm)
                        .put(llm::put_current_llm)
                        .delete(llm::delete_current_llm),
                )
                .route(
                    "/config/providers/{provider_id}/secret",
                    put(config_routes::put_provider_secret),
                )
                .route("/config/providers", get(config_routes::list_providers)),
        )
        .layer(CorsLayer::very_permissive())
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(state)
}

async fn health() -> StatusCode {
    StatusCode::OK
}

/// Runs `edit` on the live `[pipeline]` section: saves it like the desktop
/// preferences do, then hands the saved section to the pipeline so runs pick
/// it up. Saves are file I/O with a lock file, hence the blocking thread.
pub(crate) async fn update_pipeline_config(
    app: &AppState,
    edit: impl FnOnce(&mut koharu_pipeline::PipelineConfig) + Send + 'static,
) -> ApiResult<()> {
    let pipeline = app.pipeline.clone();
    let config = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        koharu_config::update::<koharu_pipeline::PipelineConfig>(edit)?;
        Ok(koharu_config::get::<koharu_pipeline::PipelineConfig>()?)
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
    pipeline.set_config(config);
    Ok(())
}

/// Server startup options.
pub struct Options {
    pub host: String,
    pub port: u16,
    pub projects: Option<PathBuf>,
}

#[tracing::instrument(skip_all)]
pub async fn serve(options: Options) -> anyhow::Result<()> {
    // The process-wide renderer and the GPU its rasterization draws on, as
    // the desktop app acquires them at startup.
    let renderer = koharu_renderer::Renderer::get().clone();
    koharu_renderer::Gpu::get()?;
    let pipeline = koharu_pipeline::Pipeline::new(koharu_config::get::<
        koharu_pipeline::PipelineConfig,
    >()?);
    let library = match &options.projects {
        Some(root) => ProjectLibrary::with_root(root.clone())?,
        None => ProjectLibrary::new()?,
    };

    let state = Arc::new(AppState {
        library,
        pipeline,
        current: tokio::sync::Mutex::new(None),
        operations: Arc::new(operations::OperationRegistry::default()),
        llm: Arc::new(llm::LlmRegistry::default()),
        renderer,
    });

    let listener = tokio::net::TcpListener::bind((options.host.as_str(), options.port)).await?;
    tracing::info!(
        host = options.host.as_str(),
        port = listener.local_addr()?.port(),
        "Koharu HTTP API listening"
    );
    axum::serve(listener, router(state)).await?;
    Ok(())
}
