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
| POST | `/projects/current/export` | `{ format: "rendered" }` → PNG, or ZIP of PNGs for multi-page projects |
| POST | `/pages` | multipart: `file` (repeatable) + `replace` (`"true"` to clear existing pages) → `{ pages: [id] }` |
| GET | `/operations` | `{ operations: [{ id, kind, status, error?, completed?, total? }] }`; statuses: `running`, `completed`, `completedWithErrors`, `cancelled`, `failed` |
| POST | `/pipelines` | start a run `{ steps: [...], pages?, systemPrompt?, targetLanguage? }` → `{ operationId }` |
| GET | `/llm/current` | `{ status: "ready" \| "empty", target?, error? }` |
| PUT | `/llm/current` | select the translation model `{ target: { providerId, modelId } }` → `204` |
| PUT | `/config/providers/{vendor}/secret` | `{ apiKey? }` (empty string removes it) and/or `{ baseUrl? }` → `204` |

## Pipeline steps

`steps` carries engine ids; the extension sends the model ids chosen in the
popup, mapped onto the four current stages (detection, recognition,
inpainting, translation):

- `koharu-layout-highres` selects the detection stage — one pass covers
  panels, lettering, and bubbles.
- `manga-ocr`, `baberu-ocr`, `hayai-ocr` select the recognition stage and
  set its model.
- `llm` selects the translation stage.
- `lama`, `flux3-klein`, `qwen-image` select the inpainting stage and set
  its model.

Unrecognized ids are logged and ignored; an empty `steps` list runs all four
stages. Rendering happens at export time, so renderer and upscaler ids are
not stages. `systemPrompt` and `targetLanguage` are applied to the shared
pipeline configuration (and persisted), exactly like the desktop preferences.

The operation id is the pipeline's own run id; progress counts page-stage
events.

## Notes

- CORS is permissive (the extension calls from arbitrary page origins).
- The LLM selection is reported as `ready` immediately; hosted providers make
  requests per run, and local GGUF models load lazily on first use. Model
  ids become `vendor/model` references in the pipeline configuration.
- Provider API keys go to Koharu's shared secrets file (`~/.koharu/secrets.age`,
  keyed by the keyring) under the same vendor names the desktop app uses:
  `openai`, `anthropic`, `gcp.gemini`, `xai`, `deepseek`, `minimax`,
  `openrouter`, `chatgpt`, `grok`, `ollama`, `lmstudio`, `openai-compatible`.
- Page import stores each upload as the page's background file, like the
  desktop app's import; pages have no labels, so export names come from the
  project name and page order.
