//! `POST /pipelines` — start a translation run as a background operation.
//!
//! The browser extension sends engine ids from older Koharu releases (model
//! names per step). These map onto the current four pipeline stages:
//! detection, recognition, inpainting, and translation. Model names supported
//! by the current configuration also select that stage's model; retired
//! detector, OCR, inpainting, and renderer names map to their stage (or are
//! dropped) without changing models.

use std::sync::Arc;

use anyhow::Context as _;
use axum::{
    Json,
    extract::State,
};
use koharu_pipeline::{
    Event, Inpainter, Outcome, Recognizer, Request, Stage, Target,
};
use koharu_scene::{LanguageIdentifier, PageId};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
    ApiError, ApiResult, AppState, operations::OperationStatus,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartPipelineRequest {
    /// Engine ids to run; unknown legacy ids map to their stage.
    #[serde(default)]
    pub steps: Vec<String>,
    /// `None` runs the whole project, `Some` restricts to those pages.
    #[serde(default)]
    pub pages: Option<Vec<PageId>>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub target_language: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartPipelineResponse {
    pub operation_id: String,
}

/// The stages in each page's execution order.
const STAGES: [Stage; 4] = [Stage::Detect, Stage::Recognize, Stage::Inpaint, Stage::Translate];

struct EngineMapping {
    stage: Stage,
    recognizer: Option<Recognizer>,
    inpainter: Option<Inpainter>,
}

fn map_engine(engine: &str) -> Option<EngineMapping> {
    let stage = |stage: Stage| Some(EngineMapping {
        stage,
        recognizer: None,
        inpainter: None,
    });
    match engine.trim().to_lowercase().as_str() {
        // Detection engines: the current layout model covers panels,
        // lettering, and speech bubbles in one pass.
        "detection"
        | "koharu-layout-highres"
        | "koharu-layout-rfdetr-seg-2xl"
        | "comic-text-bubble-detector"
        | "comic-text-detector"
        | "comic-text-detector-seg"
        | "speech-bubble-segmentation"
        | "speech-bubble-yolo11n"
        | "speech-bubble-yolov8m"
        | "comic-layout-yolo26s"
        | "pp-doclayout-v3"
        | "anime-text" => stage(Stage::Detect),
        // Recognition engines. PaddleOCR VL is retired: its id selects the
        // stage without changing the model.
        "ocr" => stage(Stage::Recognize),
        "manga-ocr" => Some(EngineMapping {
            stage: Stage::Recognize,
            recognizer: Some(Recognizer::MangaOcrAr),
            inpainter: None,
        }),
        "baberu-ocr" => Some(EngineMapping {
            stage: Stage::Recognize,
            recognizer: Some(Recognizer::BaberuOcr),
            inpainter: None,
        }),
        "hayai-ocr" => Some(EngineMapping {
            stage: Stage::Recognize,
            recognizer: Some(Recognizer::HayaiOcr),
            inpainter: None,
        }),
        "paddleocr-vl-1.6" | "paddle-ocr-vl-1.6" | "paddle-ocr-vl" | "pp-ocr-v6" => {
            stage(Stage::Recognize)
        }
        // Translation engines.
        "llm" | "translation" => stage(Stage::Translate),
        // Inpainting engines. AOT, FLUX.2 Klein, and Rorem are retired:
        // their ids select the stage without changing the model.
        "inpainting" => stage(Stage::Inpaint),
        "lama" | "laama" | "lama-manga" | "aot-inpainting" | "aot-inpainting-manga" => {
            Some(EngineMapping {
                stage: Stage::Inpaint,
                recognizer: None,
                inpainter: Some(Inpainter::Lama),
            })
        }
        "flux2-klein" | "flux3-klein" => Some(EngineMapping {
            stage: Stage::Inpaint,
            recognizer: None,
            inpainter: Some(Inpainter::Flux3Klein),
        }),
        "qwen-image" | "qwen-image-2.1-turbo" => Some(EngineMapping {
            stage: Stage::Inpaint,
            recognizer: None,
            inpainter: Some(Inpainter::QwenImage),
        }),
        "rorem-mixed" => stage(Stage::Inpaint),
        // Renderers, font detection, masks, and upscalers are no longer
        // pipeline stages; the renderer runs at export time.
        "koharu-renderer" | "renderer" | "yuzumarker-font-detection" | "manga-text-mask"
        | "upscale" | "esrgan" | "real-esrgan" | "bootstrap" => None,
        unknown => {
            tracing::warn!(engine = unknown, "unrecognized pipeline step ignored");
            None
        }
    }
}

fn stages_from_steps(steps: &[String]) -> (Vec<Stage>, Option<Recognizer>, Option<Inpainter>) {
    let mut stages = Vec::new();
    let mut recognizer = None;
    let mut inpainter = None;
    for step in steps {
        let Some(mapping) = map_engine(step) else {
            continue;
        };
        if !stages.contains(&mapping.stage) {
            stages.push(mapping.stage);
        }
        if mapping.recognizer.is_some() {
            recognizer = mapping.recognizer;
        }
        if mapping.inpainter.is_some() {
            inpainter = mapping.inpainter;
        }
    }
    if stages.is_empty() {
        stages = STAGES.to_vec();
    }
    // `Stage`'s declaration order is each page's execution order.
    let ordered = STAGES
        .into_iter()
        .filter(|stage| stages.contains(stage))
        .collect::<Vec<_>>();
    (ordered, recognizer, inpainter)
}

/// Apply the request's configuration overrides to the live pipeline
/// configuration, saving them like the desktop preferences do, so the run —
/// and every later one — uses them.
async fn apply_overrides(
    app: &Arc<AppState>,
    request: &StartPipelineRequest,
    recognizer: Option<Recognizer>,
    inpainter: Option<Inpainter>,
) -> ApiResult<()> {
    let target = match &request.target_language {
        Some(tag) => Some(
            tag
                .parse::<LanguageIdentifier>()
                .map_err(|_| ApiError::bad_request(format!("unsupported target language {tag:?}")))?,
        ),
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
        if let Some(model) = recognizer {
            config.recognizer.model = model;
        }
        if let Some(model) = inpainter {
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
    let (stages, recognizer, inpainter) = stages_from_steps(&request.steps);
    apply_overrides(&app, &request, recognizer, inpainter).await?;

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
        .run(session, Request { target, stages: stages.iter().copied().collect(), config: None })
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
                    app.operations.set_progress(&id, completed.saturating_add(1), total);
                }
                Event::Failed { run: other, .. } if other == run => {
                    failures += 1;
                    let (completed, total) = app.operations.progress_snapshot(&id);
                    app.operations.set_progress(&id, completed.saturating_add(1), total);
                }
                Event::Ended { run: other, outcome } if other == run => {
                    let (status, error) = match outcome {
                        Outcome::Done if failures > 0 => (OperationStatus::CompletedWithErrors, None),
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
                    .filter(|event| {
                        matches!(event, Event::Finished { .. } | Event::Failed { .. })
                    })
                    .count();
                if let Some(total) = total {
                    app.operations.set_progress(&id, completed, total);
                }
            }
            Err(broadcast::error::RecvError::Closed) => {
                app.operations
                    .finish(&id, OperationStatus::Failed, Some("the pipeline ended".to_owned()));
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
        let steps: Vec<String> = [
            "koharu-layout-highres",
            "hayai-ocr",
            "llm",
            "qwen-image",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let (stages, recognizer, inpainter) = stages_from_steps(&steps);
        assert_eq!(stages, STAGES.to_vec());
        assert_eq!(recognizer, Some(Recognizer::HayaiOcr));
        assert_eq!(inpainter, Some(Inpainter::QwenImage));
    }

    #[test]
    fn maps_lama_and_manga_ocr() {
        let steps = vec!["lama".to_owned(), "manga-ocr".to_owned()];
        let (stages, recognizer, inpainter) = stages_from_steps(&steps);
        assert!(stages.contains(&Stage::Recognize));
        assert!(stages.contains(&Stage::Inpaint));
        assert_eq!(recognizer, Some(Recognizer::MangaOcrAr));
        assert_eq!(inpainter, Some(Inpainter::Lama));
    }

    #[test]
    fn legacy_ids_still_map_and_empty_steps_run_all_stages() {
        let steps = vec![
            "lama-manga".to_owned(),
            "comic-text-bubble-detector".to_owned(),
            "flux2-klein".to_owned(),
            "paddleocr-vl-1.6".to_owned(),
        ];
        let (stages, recognizer, inpainter) = stages_from_steps(&steps);
        assert!(stages.contains(&Stage::Detect));
        assert!(stages.contains(&Stage::Recognize));
        assert!(stages.contains(&Stage::Inpaint));
        assert_eq!(recognizer, None); // retired OCR id keeps the configured model
        assert_eq!(inpainter, Some(Inpainter::Flux3Klein)); // retired FLUX.2 maps to its successor

        let (stages, recognizer, inpainter) = stages_from_steps(&[]);
        assert_eq!(stages, STAGES.to_vec());
        assert_eq!(recognizer, None);
        assert_eq!(inpainter, None);
    }

    #[test]
    fn renderer_and_upscale_ids_are_dropped() {
        let steps = vec![
            "koharu-renderer".to_owned(),
            "yuzumarker-font-detection".to_owned(),
            "real-esrgan".to_owned(),
        ];
        let (stages, _, _) = stages_from_steps(&steps);
        assert_eq!(stages, STAGES.to_vec()); // all dropped -> default stages
    }
}
