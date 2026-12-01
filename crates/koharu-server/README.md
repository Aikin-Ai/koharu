# koharu-server

Koharu's headless HTTP API server: the `/api/v1` contract used by the
Manga Image Translator browser extension (and any other client).

Run it beside — or instead of — the desktop app. Projects live in the same
folder the desktop app uses (its `projects` folder: beside the executable on
Windows releases, `%LOCALAPPDATA%/Koharu/projects` otherwise), and each
project is one `.khr` file, so anything created here opens in the desktop app
and vice versa.

```sh
cargo run -p koharu-server -- --host 127.0.0.1 --port 7890
# --projects <dir>   override the project root (default: the desktop app's)
```

`RUST_LOG` controls verbosity (default `koharu_server=info,koharu=info`).

## Endpoints

All paths below are under `/api/v1`.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/health` | liveness (outside `/api/v1`) |
| GET | `/projects` | list projects `{ projects: [{ id, name, path, updatedAtMs }] }` |
| POST | `/projects` | create `{ name }` → `201` |
| PUT | `/projects/current` | open `{ id }` |
| DELETE | `/projects/current` | close the open project |
| DELETE | `/projects/{id}` | remove a project file |
| POST | `/projects/current/export` | `{ format: "rendered" }` → PNG, or ZIP of PNGs for multi-page projects |
| POST | `/pages` | multipart: `file` (repeatable) + `replace` (`"true"` to clear existing pages) → `{ pages: [id] }` |
| GET | `/operations` | `{ operations: [{ id, kind, status, error?, completed?, total? }] }`; statuses: `running`, `completed`, `completedWithErrors`, `cancelled`, `failed` |
| GET | `/operations/{id}` | one operation |
| DELETE | `/operations/{id}` | stop every pipeline run |
| POST | `/pipelines` | start a run `{ steps: [...], pages?, systemPrompt?, targetLanguage? }` → `{ operationId }` |
| GET | `/llm/current` | `{ status: "ready" \| "empty", target?, error? }` |
| PUT | `/llm/current` | select the translation model `{ target: { kind: "provider" \| "local", providerId?, modelId } }` → `204` |
| DELETE | `/llm/current` | forget the selection |
| PUT | `/config/providers/{vendor}/secret` | `{ apiKey? }` (empty string removes it) and/or `{ baseUrl? }` → `204` |
| GET | `/config/providers` | vendor table (ids, base-URL support, key presence) |

## Pipeline steps

`steps` carries engine ids; the extension sends the current model ids chosen
in the popup (detector, OCR, `llm`, inpainter). Mapping onto the four current
stages (detection, recognition, inpainting, translation):

- Detection ids: `koharu-layout-highres` (the only layout model) — one pass
  covers panels, lettering, and bubbles. Legacy detector ids
  (`comic-text-bubble-detector`, `speech-bubble-segmentation`,
  `pp-doclayout-v3`, `anime-text`, `koharu-layout-rfdetr-seg-2xl`, …) also
  select the detection stage, so old stored popup values keep working.
- OCR ids: `manga-ocr`, `baberu-ocr`, `hayai-ocr` select the stage and set
  its model. Retired ids (`paddleocr-vl-1.6`, `pp-ocr-v6`) select the stage
  without changing the model.
- `llm` / `translation` select the translation stage.
- Inpainting ids: `lama`, `flux3-klein`, `qwen-image` select the stage and
  set its model. Retired `flux2-klein` maps to its successor `flux3-klein`;
  other retired ids (`aot-inpainting`, `rorem-mixed`) select the stage
  without changing the model.
- Renderer, font-detection, mask, and upscaler ids are accepted and ignored;
  rendering happens at export time.

Unrecognized ids are logged and ignored; an empty `steps` list runs all four
stages. `systemPrompt` and `targetLanguage` are applied to the shared pipeline
configuration (and persisted), exactly like the desktop preferences.

The operation id is the pipeline's own run id; progress counts page-stage
events, and cancellation stops every run — there is no per-run stop.

## Notes

- CORS is permissive (the extension calls from arbitrary page origins).
- The LLM selection is reported as `ready` immediately; hosted providers make
  requests per run, and local GGUF models load lazily on first use. Model
  ids are `vendor/model` references; `kind: "local"` maps to `koharu/<id>`.
- Provider API keys go to Koharu's shared secrets file (`~/.koharu/secrets.age`,
  keyed by the keyring) under the same vendor names the desktop app uses:
  `openai`, `anthropic`, `gcp.gemini`, `xai`, `deepseek`, `minimax`,
  `openrouter`, `chatgpt`, `grok`, `ollama`, `lmstudio`, `openai-compatible`.
- Page import stores each upload as the page's background file, like the
  desktop app's import; pages have no labels, so export names come from the
  project name and page order.
