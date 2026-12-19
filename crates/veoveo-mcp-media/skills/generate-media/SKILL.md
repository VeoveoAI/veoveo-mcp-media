---
name: generate-media
description: Generate images, video, audio or 3D, or read text from images, audio and video (OCR, transcription, captions), with a provider model, from choosing the model and reading its input schema to running it as a Task and finding its outputs in Artifact. Use whenever a task asks to create or edit media or to extract text from it.
---

# Generate media

A run costs money: choose the model deliberately and check the input against its schema
before you start it.

`media__run` is listed only for a person whose role allows billed tools. If you see
`media__models` and `media__model_schema` but no `media__run`, the person cannot start
runs: tell them to ask their administrator for a role that allows billed tools. No other
tool runs a model.

## Choose a model

Use `media__search_knowledge` for meaning and words when the current catalog
has a complete prepared index. A cold index or changed Embedding checkpoint
returns an explicit request to run `media__index_models` as a Task. Preparation
does actual Embedding work under the caller's delegated grant and reports
aggregate progress. Wait for completion before retrying semantic search.
Only start preparation explicitly when needed. The ordinary catalog filter
below always works, even with a cold index.


1. Call `media__models`, or read `media://models`, with `filters.query` for what you
   want and `filters.type` for the kind of model, such as `text-to-image`, `image-to-video`,
   `image-to-text` (OCR, captions) or `speech-to-text`; continue with
   `nextCursor` as `cursor`, keeping the same filters and limit. Each model names its
   type, a description and, when the provider publishes one, its base price of one run.
2. For each candidate, call `media__model_schema` with its `model`, or read
   `media://model/{+model_id}`: the JSON Schema `run` checks the input against.
3. Prefer the model whose schema fits the task: an edit or image-to-image model to change
   an image, a video model for a brief. Tell the person the model and its price before an
   expensive run.

## Run it

1. Draft the `input` object to satisfy the schema exactly: required fields, enumerations,
   ranges and URL fields that must be reachable by the provider. For an artifact, sign its
   download with `artifact__create_download` right before the run and pass the `url`: it
   lives 5 minutes.
2. Call `media__run` with `model` and `input` as a Task (call it with Task support). Follow
   the Task's status until it finishes. For a caller's per-run USD limit, set
   `max_quote_usd` to that number, for example `0.05`. If the provider's quote for this
   input exceeds the limit, the Task fails with `quote_limit_exceeded` before submitting a
   generation. The final bill is reconciled separately after generation.
3. The finished Task returns the Artifact address of each output, and its
   `ai.veoveo/usage` metadata holds the estimated and actual cost.

## The outputs

Every output is an artifact owned by the person you work for, private to them until
shared, with the run in its provenance. A file the model makes keeps its own type, such as
`image/png` or `text/markdown`; text a model answers with inline is stored as
`text/plain`, and data it answers with inline, such as a transcript with its language or a
document's layout, as `application/json`. Fetch it with `artifact__create_download` (skill
`skill://artifact/download-an-artifact/SKILL.md`) and share it with
`artifact__grant_artifact` (skill `skill://artifact/share-an-artifact/SKILL.md`).
