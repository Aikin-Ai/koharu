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
| POST | `/upscale` | multipart: `files` → the image upscaled 2× as PNG (outside `/api/v1`) |
| GET | `/projects` | list projects `{ projects: [{ id, name, path, updatedAtMs }] }` |
| POST | `/projects` | create `{ name }` → `201` |
| PUT | `/projects/current` | open `{ id }` |
| DELETE | `/projects/current` | close the open project |
| POST | `/projects/current/export` | `{ format: "rendered" }` → PNG, or ZIP of PNGs for multi-page projects |
| POST | `/pages` | multipart: `file` (repeatable) + `replace` (`"true"` to clear existing pages) → `{ pages: [id] }` |
| GET | `/operations` | `{ operations: [{ id, kind, status, error?, completed?, total? }] }`; statuses: `running`, `completed`, `completedWithErrors`, `cancelled`, `failed` |
| POST | `/pipelines` | start a run `{ steps: [...], pages?, systemPrompt?, targetLanguage?, vision? }` → `{ operationId }` |
| GET | `/llm/current` | `{ status: "ready" \| "empty", target?, error? }` |
| PUT | `/llm/current` | select the translation model `{ target: { providerId, modelId } }` → `204` |
| PUT | `/config/providers/{vendor}/secret` | `{ apiKey? }` (empty string removes it) and/or `{ baseUrl? }` → `204` |

## Pipeline steps

`steps` carries engine ids, each of which is the id that stage's `[pipeline]`
section names its model with, so a model upstream adds or drops needs no
change here. The four stages are detection, recognition, inpainting, and
translation:

- `koharu-layout-highres` selects the detection stage — one pass covers
  panels, lettering, and bubbles.
- `manga-ocr-ar`, `baberu-ocr`, `hayai-ocr` select the recognition stage and
  set its model.
- `llm` selects the translation stage, whose model `/llm/current` picks.
- `lama`, `flux3-klein`, `qwen-image`, `qwen-image-uncensored`,
  `ideogram-4.6` select the inpainting stage and set its model.

Unrecognized ids are logged and ignored; an empty `steps` list runs all four
stages. Rendering happens at export time, so renderer and upscaler ids are
not stages. `systemPrompt`, `targetLanguage`, and `vision` are applied to the
shared pipeline configuration (and persisted), exactly like the desktop
preferences.

The operation id is the pipeline's own run id; progress counts page-stage
events.

## Notes

- CORS is permissive (the extension calls from arbitrary page origins).
- The LLM selection is reported as `ready` immediately; hosted providers make
  requests per run, and local GGUF models load lazily on first use. Model
  ids become `vendor/model` references in the pipeline configuration. `koharu`
  is a vendor of its own GGUF translation models, which need no key and no
  server, as `koharu/index-translate-9b`.
- Provider API keys go to Koharu's shared secrets file (`~/.koharu/secrets.age`,
  keyed by the keyring) under the same vendor names the desktop app uses, the
  ones `koharu_llm::VENDORS` lists: `openai`, `anthropic`, `gcp.gemini`, `xai`,
  `deepseek`, `minimax`, `moonshot`, `zai`, `mistral`, `xiaomimimo`, `cohere`,
  `openrouter`, `opencode`, `opencode-go`, `groq`, `together`, `huggingface`,
  `venice`, `doubleword`, `chatgpt`, `copilot`, `grok`, `ollama`, `lmstudio`,
  `openai-compatible`.
- Page import stores each upload as the page's background file and names the
  page after the uploaded file, like the desktop app's import. Export names
  each page's file after that name, or by its number in the project when no
  file named it, as the desktop app's folder export does; a lone page whose
  file named none is named after the project.
