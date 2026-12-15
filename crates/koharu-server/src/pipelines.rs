//! `POST /pipelines` — start a translation run as a background operation.
//!
//! The browser extension sends the engine ids chosen in its popup. These map
//! onto the current four pipeline stages: detection, recognition, inpainting,
//! and translation. Rendering happens at export time, so renderer, mask, and
//! upscaler ids are not stages; unrecognized ids are logged and ignored, and
//! an empty `steps` list runs every stage.

use std::sync::Arc;

use anyhow::Context as _;
use axum::{Json, extract::State};
use koharu_llm::rig::completion::Reasoning;
use koharu_pipeline::{Detector, Event, Inpainter, Outcome, Recognizer, Request, Stage, Target};
use koharu_scene::{LanguageIdentifier, PageId};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{ApiError, ApiResult, AppState, operations::OperationStatus};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartPipelineRequest {
    /// Engine ids to run; unrecognized ids are ignored.
    #[serde(default)]
    pub steps: Vec<String>,
    /// `None` runs the whole project, `Some` restricts to those pages.
    #[serde(default)]
    pub pages: Option<Vec<PageId>>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub target_language: Option<String>,
    /// Whether the translation stage shows the model the page image beside
    /// its texts, as the desktop application's vision toggle does.
    #[serde(default)]
    pub vision: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartPipelineResponse {
    pub operation_id: String,
}

/// The stages in each page's execution order.
const STAGES: [Stage; 4] = [
    Stage::Detect,
    Stage::Recognize,
    Stage::Inpaint,
    Stage::Translate,
];

/// The models an engine id selects, alongside the stage it names.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Engines {
    detector: Option<Detector>,
    recognizer: Option<Recognizer>,
    inpainter: Option<Inpainter>,
}

/// An engine id is what that stage's `[pipeline]` section names the model
/// with, so a model upstream adds or drops needs no change here; `llm` names
/// the translation stage alone, whose model `/llm/current` selects.
fn map_engine(engine: &str) -> Option<(Stage, Engines)> {
    let id = engine.trim().to_lowercase();
    if id == "llm" {
        return Some((Stage::Translate, Engines::default()));
    }
    let named = serde_json::Value::String(id.clone());
    let found = serde_json::from_value::<Detector>(named.clone())
        .ok()
        .map(|model| {
            (
                Stage::Detect,
                Engines {
                    detector: Some(model),
                    ..Default::default()
                },
            )
        })
        .or_else(|| {
            serde_json::from_value::<Recognizer>(named.clone())
                .ok()
                .map(|model| {
                    (
                        Stage::Recognize,
                        Engines {
                            recognizer: Some(model),
                            ..Default::default()
                        },
                    )
                })
        })
        .or_else(|| {
            serde_json::from_value::<Inpainter>(named)
                .ok()
                .map(|model| {
                    (
                        Stage::Inpaint,
                        Engines {
                            inpainter: Some(model),
                            ..Default::default()
                        },
                    )
                })
        });
    found.or_else(|| {
        tracing::warn!(engine = id, "unrecognized pipeline step ignored");
        None
    })
}

fn stages_from_steps(steps: &[String]) -> (Vec<Stage>, Engines) {
    let mut stages = Vec::new();
    let mut engines = Engines::default();
    for step in steps {
        let Some((stage, chosen)) = map_engine(step) else {
            continue;
        };
        if !stages.contains(&stage) {
            stages.push(stage);
        }
        engines.detector = chosen.detector.or(engines.detector);
        engines.recognizer = chosen.recognizer.or(engines.recognizer);
        engines.inpainter = chosen.inpainter.or(engines.inpainter);
    }
    if stages.is_empty() {
        stages = STAGES.to_vec();
    }
    // `Stage`'s declaration order is each page's execution order.
    let ordered = STAGES
        .into_iter()
        .filter(|stage| stages.contains(stage))
        .collect::<Vec<_>>();
    (ordered, engines)
}

/// Apply the request's configuration overrides to the live pipeline
/// configuration, saving them like the desktop preferences do, so the run —
/// and every later one — uses them.
async fn apply_overrides(
    app: &Arc<AppState>,
    request: &StartPipelineRequest,
    engines: Engines,
) -> ApiResult<()> {
    let target =
        match &request.target_language {
            Some(tag) => Some(tag.parse::<LanguageIdentifier>().map_err(|_| {
                ApiError::bad_request(format!("unsupported target language {tag:?}"))
            })?),
            None => None,
        };
    let instructions = request
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_owned);
    // Reject a target CLDR has no English name for before touching the file:
    // the section's own deserializer is the authority on what reads.
    let candidate = {
        let mut config = koharu_config::get::<koharu_pipeline::PipelineConfig>()
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
        if let Some(instructions) = &instructions {
            config.translator.instructions = instructions.clone();
        }
        if let Some(target) = target {
            config.translator.target = target;
        }
        if let Some(vision) = request.vision {
            config.translator.vision = vision;
        }
        // The server's runs answer from the schema alone: no thinking.
        config.translator.reasoning = Some(Reasoning::Off);
        if let Some(model) = engines.detector {
            config.detector.model = model;
        }
        if let Some(model) = engines.recognizer {
            config.recognizer.model = model;
        }
        if let Some(model) = engines.inpainter {
            config.inpainter.model = model;
        }
        serde_json::from_str(&serde_json::to_string(&config).unwrap_or_default())
            .map_err(|error| ApiError::bad_request(format!("{error}")))?
    };
    crate::update_pipeline_config(app, move |config| {
        *config = candidate;
    })
    .await
}

// ---------------------------------------------------------------------------
// POST /pipelines
// ---------------------------------------------------------------------------
pub async fn start_pipeline(
    State(app): State<Arc<AppState>>,
    Json(request): Json<StartPipelineRequest>,
) -> ApiResult<Json<StartPipelineResponse>> {
    let (stages, engines) = stages_from_steps(&request.steps);
    apply_overrides(&app, &request, engines).await?;

    let session = {
        let current = app.current.lock().await;
        current
            .as_ref()
            .context("no project is open")
            .map_err(ApiError::bad_request)?
            .session
            .clone()
    };
    let target = match request.pages {
        Some(pages) if !pages.is_empty() => Target::Pages(pages),
        _ => Target::Project,
    };

    // Subscribe before the run is queued so its first event is never missed.
    let events = app.pipeline.events();
    let run = app
        .pipeline
        .run(
            session,
            Request {
                target,
                stages: stages.iter().copied().collect(),
                config: None,
            },
        )
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
    let operation_id = run.0.to_string();
    app.operations.register(operation_id.clone(), "pipeline");
    tracing::info!(
        operation_id = operation_id.as_str(),
        ?stages,
        "pipeline started"
    );

    let state = Arc::clone(&app);
    tokio::spawn(track_run(state, run, operation_id.clone(), events));

    Ok(Json(StartPipelineResponse { operation_id }))
}

/// Follows `run`'s events, keeping the registry's progress current, and
/// settles the operation once the run ends.
async fn track_run(
    app: Arc<AppState>,
    run: koharu_pipeline::RunId,
    id: String,
    mut events: broadcast::Receiver<Event>,
) {
    let mut failures = 0;
    loop {
        match events.recv().await {
            Ok(event) => match event {
                Event::Queued { run: other, steps } if other == run => {
                    app.operations.set_progress(&id, 0, steps);
                }
                Event::Finished { run: other, .. } if other == run => {
                    let (completed, total) = app.operations.progress_snapshot(&id);
                    app.operations
                        .set_progress(&id, completed.saturating_add(1), total);
                }
                Event::Failed { run: other, .. } if other == run => {
                    failures += 1;
                    let (completed, total) = app.operations.progress_snapshot(&id);
                    app.operations
                        .set_progress(&id, completed.saturating_add(1), total);
                }
                Event::Ended {
                    run: other,
                    outcome,
                } if other == run => {
                    let (status, error) = match outcome {
                        Outcome::Done if failures > 0 => {
                            (OperationStatus::CompletedWithErrors, None)
                        }
                        Outcome::Done => (OperationStatus::Completed, None),
                        Outcome::Stopped => (OperationStatus::Cancelled, None),
                        Outcome::Failed { reason, .. } => (OperationStatus::Failed, Some(reason)),
                    };
                    app.operations.finish(&id, status, error);
                    return;
                }
                _ => {}
            },
            // A slow listener: recount from the run's recorded history,
            // which never misses an event.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let history = app
                    .pipeline
                    .history(run, std::time::Duration::ZERO)
                    .await
                    .unwrap_or_default();
                let total = history.iter().find_map(|event| match event {
                    Event::Queued { steps, .. } => Some(*steps),
                    _ => None,
                });
                let completed = history
                    .iter()
                    .filter(|event| matches!(event, Event::Finished { .. } | Event::Failed { .. }))
                    .count();
                if let Some(total) = total {
                    app.operations.set_progress(&id, completed, total);
                }
            }
            Err(broadcast::error::RecvError::Closed) => {
                app.operations.finish(
                    &id,
                    OperationStatus::Failed,
                    Some("the pipeline ended".to_owned()),
                );
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_current_model_ids_to_stages_and_models() {
        let steps: Vec<String> = ["koharu-layout-highres", "hayai-ocr", "llm", "qwen-image"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let (stages, engines) = stages_from_steps(&steps);
        assert_eq!(stages, STAGES.to_vec());
        assert_eq!(engines.detector, Some(Detector::KoharuLayoutHighres));
        assert_eq!(engines.recognizer, Some(Recognizer::HayaiOcr));
        assert_eq!(engines.inpainter, Some(Inpainter::QwenImage));
    }

    #[test]
    fn maps_the_models_upstream_added() {
        let (stages, engines) = stages_from_steps(&["manga-ocr-ar".to_owned(), "lama".to_owned()]);
        assert!(stages.contains(&Stage::Recognize));
        assert!(stages.contains(&Stage::Inpaint));
        assert_eq!(engines.recognizer, Some(Recognizer::MangaOcrAr));
        assert_eq!(engines.inpainter, Some(Inpainter::Lama));

        let (_, engines) = stages_from_steps(&["qwen-image-uncensored".to_owned()]);
        assert_eq!(engines.inpainter, Some(Inpainter::QwenImageUncensored));

        let (_, engines) = stages_from_steps(&["ideogram-4.6".to_owned()]);
        assert_eq!(engines.inpainter, Some(Inpainter::Ideogram46));
    }

    #[test]
    fn unknown_ids_are_ignored_and_empty_steps_run_all_stages() {
        let steps = vec![
            "comic-text-bubble-detector".to_owned(),
            "paddleocr-vl-1.6".to_owned(),
            "koharu-renderer".to_owned(),
        ];
        let (stages, engines) = stages_from_steps(&steps);
        assert_eq!(stages, STAGES.to_vec()); // all ignored -> default stages
        assert_eq!(engines, Engines::default());

        let (stages, engines) = stages_from_steps(&[]);
        assert_eq!(stages, STAGES.to_vec());
        assert_eq!(engines, Engines::default());
    }
}
