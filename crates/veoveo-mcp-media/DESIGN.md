# Media MCP Design

This document is the design and operational contract for the `veoveo-mcp-media` crate.

Media runs a provider's models: models that generate images, video and audio, and models
that answer with text or data, such as OCR, transcription and captioning. A run is a
durable Task: Media hands the generation to the provider, parks the Task until the
provider reports the outcome, stores each output in Artifact for the run's caller and
records what the run cost. Callers see provider-neutral models, predictions and results; the
provider's identity stays inside the server.

## Service Identity

```text
crate        veoveo-mcp-media
binary       veoveo-mcp-media
repository   veoveo-mcp-media
slug         media
URI scheme   media
permissions  media.*; uses artifact.artifacts.read and artifact.artifacts.write
MCP          /media/mcp
callbacks    /media/operations/{operation_id}/{token}
liveness     /livez
readiness    /readyz
port         8802
```

## Standards And Protocols

| Standard or protocol | Implemented profile |
|---|---|
| [Model Context Protocol](https://modelcontextprotocol.io/specification/) | Version `2026-07-28`, JSON-RPC 2.0 over Streamable HTTP, under the [hosted MCP contract](https://veoveo.ai/contracts/hosted-mcp) that `veoveo-hub-sdk` implements. The server exposes tools, `run` as a Task through the Tasks extension, resources and templates, prompts, completions of model identities, `subscriptions/listen`, typed structured content and skills. |
| [MCP Skills extension](https://github.com/modelcontextprotocol/ext-skills) `io.modelcontextprotocol/skills`, SEP-2640, and the [Agent Skills](https://agentskills.io/specification) format | The skills under `skills/`, embedded at build time and served at `skill://media/{name}/{path}` through the SDK; see [Skills](#skills) |
| [JSON Schema Draft 2020-12](https://json-schema.org/draft/2020-12/) | Tool inputs and results and resource contents. A run's input is checked with jsonschema 0.58.6 against the JSON Schema the provider publishes for the model; that schema's shape is the provider's. |
| [URI Template RFC 6570](https://www.rfc-editor.org/rfc/rfc6570) | Discovery declares simple variables, one `{+model_id}` reserved expansion for a model's `/`-separated components, and collection pages that continue through a `cursor` query parameter. |
| [JWT access tokens RFC 9068](https://www.rfc-editor.org/rfc/rfc9068.html) and [Token Exchange RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html) | The Hub forwards each request with an access token naming the caller. A run calls Artifact through the Hub with a token the SDK obtains by exchange for the run's Task, narrowed to Media's declared uses of Artifact that the caller holds. |
| [HMAC-SHA256, RFC 2104](https://www.rfc-editor.org/rfc/rfc2104) | The provider signs each webhook over `{webhook-id}.{webhook-timestamp}.{body}` with the account's webhook secret; the `webhook-signature` header carries `v3,<hex>` signatures. Media refuses a signing time more than 300 seconds from its clock. |
| [FOCUS 1.4](https://focus.finops.org/focus-specification/) usage records in core's [usage ledger](https://github.com/VeoveoAI/veoveo-core/blob/9a6b3ff95469ff19f9ccb513421a57ba6751aa9e/platform/usage/DESIGN.md) | One usage kind, `media.generation`, in the FOCUS service category "AI and Machine Learning" with the unit `Requests`, and amounts in [ISO 4217](https://www.iso.org/iso-4217-currency-codes.html) US dollars. |
| [Veoveo server registration](https://github.com/VeoveoAI/veoveo-hub-sdk) | Media initially registers through RFC 7591, resumes saved RFC7592 credentials on process restart, and declares its permissions and its uses of Artifact in `ai.veoveo/authorization`. |
| TLS 1.3 | The SDK's [TLS profile](https://github.com/VeoveoAI/veoveo-hub-sdk/blob/main/crates/veoveo-hub-sdk/DESIGN.md#tls-profile), which the binary and the fake provider install first at startup: `TLS_AES_256_GCM_SHA384` with `MLKEM1024`, then `X25519MLKEM768`, then `secp384r1`. |
| [PostgreSQL 19](https://www.postgresql.org/docs/19/) | Server 19.0 through sqlx 0.9.1 on AWS-LC, under the [installation database design](https://github.com/VeoveoAI/veoveo-core/blob/9a6b3ff95469ff19f9ccb513421a57ba6751aa9e/docs/DATABASE.md) of `veoveo-core`. Media owns the schema `media`, applies its own migrations and runs every statement from a `.sql` file that sqlx checks. Row triggers publish changes on the `media` channel. |
| The provider's HTTP API | The subset Media calls: the model registry, a price quote for a model and an input, a submission with an optional webhook, a prediction's status endpoint, a billing search and a prediction's deletion. Every response is wrapped in `{code, message, data}`. |

## Domain Contract

Media answers these questions for a caller:

- Which models can generate what, from what base price, and what input does each take?
- What did my runs produce, where are the outputs, and what did each run cost?

A run's input belongs to the model and passes through to the provider. Everything else
Media serves is typed: model and prediction identities, catalog pages, predictions and
generation results.

## Architecture

### Library Features

| Feature | Holds | Depends on |
|---|---|---|
| `contract` | The identities, resource addresses, tool requests and results, `MediaPermission`, and `MediaProvider` with a `ToolCall` for each tool | `veoveo-types`, the SDK's `contract` feature, Serde and Schemars |
| `server` (default) | The hosted server, the run worker, the provider client, the catalog and the `media` schema | The SDK's `server` feature, core's Task runtime and store, Artifact's `client` feature, sqlx, reqwest and jsonschema |
| `testing` | The fake provider and its binary, `veoveo-mcp-media-fake-provider` | `server` |

### Hosted Process

`veoveo-mcp-media` reads the configuration, registers with the Hub, connects with
the registration's database login, applies its migrations, declares its usage kind and
serves MCP and the callback route. Beside them run the run worker on the SDK's
`TaskWorker`, the catalog refresh, the change watcher and the sweep. SIGTERM stops
claiming runs, lets running ones finish for up to 30 seconds and leaves the rest for
another instance of the same deployment's recovery. Process shutdown preserves
native registration; explicit retirement deletes it, and the Hub's existing orphan
grace still applies.

Required `VEOVEO_DEPLOYMENT_ID` (`--deployment-id`) is one trusted-allocated UUIDv7
shared by registration, forwarded-token trust and the Task runtime. Keep it and the
private key directory on ordinary restart. A new contract/build/endpoint has a new
admitted deployment. Both serving and offline `--describe-registration` use native
`KeyDirectory::prepare` with authorization derived from the typed routes. Describe
requires only deployment ID, public-base URL and key directory, and exits before
telemetry, provider, Hub or database initialization; it prints public ClientMetadata
and creates/reuses the private worker key only.

Serving uses `resume_or_register`, validating saved native ClientInformation against
the exact metadata/key/Hub authority. Its private database grant is retained only for
that same verified registration. Missing or expired registration requires fresh
trusted scoped admission; no global initial credential fallback is used. Independent
deployments cannot claim/recover each other's Core Tasks despite an explicitly shared
logical domain schema. Qualify provider delivery to each deployment separately from
the MCP and Task identity checks.

## MCP Surface

### Tools

| Tool | Does | Requires |
|---|---|---|
| `models` | A page of the catalog, filtered by `filters.query` or `filters.type` | `media.models.read` |
| `model_schema` | One model with its input schema | `media.models.read` |
| `search_knowledge` | Search the complete prepared model catalog | `media.models.read` and delegated Embedding permission |
| `index_models` | Prepare the current complete searchable catalog as a Task | `media.models.read` and delegated Embedding permission |
| `run` | Runs a model as a Task; a plain call is refused | `media.generations.run` (billed) |

The ready typed route table binds each tool request and resource reader to its output,
policy and descriptor. `models` uses `List<ModelsTool>` and `Page<ModelCatalog>`; its
JSON selection is `{filters, limit?, cursor?}`. Both collection resources use
`ReadCollection` for central limit/cursor URI admission. Owner address definitions
contain only path and filter fields; the SDK derives paging query arguments.

Canonical collection responses are `{items, limit, nextCursor}`. A terminal cursor
is null. Cursor tokens are opaque to callers, bounded to 4096 bytes, and refused if
the effective family, filters or limit changes. The public model registry is global:
its scope is the fixed `catalog` identity plus the immutable registry revision digest,
with current route authorization on every request. Prediction cursors instead bind
the current tenant, admitted principal and Hub profile. Core's Task query reapplies
current labels and owner admission on every page; tokens carry no authority. Predictions use live descending `(created_at,
task_id)` keysets, so concurrent insertion before the seek position is not included
in the remaining traversal; deletions can reduce it. On unchanged data the order and
unique task tiebreaker visit each selected run once.

`run` returns a typed `Product<GenerationResult>`: `{resultUri, metadata}` with the
same canonical URI as its generated MCP resource link. The result resource reads the
metadata record itself. Output artifact arrays describe the single run; they are not
collection tools.

`run` checks its arguments before it creates the Task, including the model and input
against the catalog. Its optional `max_quote_usd` is a finite, non-negative JSON number
in US dollars. When the argument is present, Media submits the run only if the
provider's quote for that input is at or below the limit.

### Resources

| Address | Holds |
|---|---|
| `media://docs`, `media://docs/{doc_id}`, `media://contract` | The embedded documents and the contract declaration |
| `media://models{?query,type,limit,cursor}` | A catalog page of 20 models by default and at most 100, in model identity order |
| `media://model/{+model_id}` | One model and the JSON Schema of its input |
| `media://predictions{?limit,cursor}` | A page of the caller's runs, newest first, 100 by default and at most 100 |
| `media://prediction/{prediction_id}` | One of the caller's runs by the provider's prediction |
| `media://prediction/{prediction_id}/result` | A succeeded run's result |

A run is its Task's: a caller sees the runs whose Tasks core's Task runtime selects
for them as their owner, the principal who started the run on the same Hub profile
while they hold every data label the run carries.
A run the reader may not see reads as missing. The prediction listing and single
predictions accept subscriptions; the catalog, documents and results do not change.
A run changes when its Task does, which core's Task runtime announces on Media's Task
channel, or when its row does, which Media's own trigger announces on the `media`
channel; the watcher listens to both.

### Skills

How an agent uses Media is in its skills, which a host loads when a task needs one. The
server's `instructions` say what it is and name each skill's address, and the skill text
names the tools as callers see them through the Hub, `media__{tool}`:

| Skill | Guidance |
|---|---|
| `generate-media` | choosing a model from `models`, reading its schema with `model_schema`, drafting an input that satisfies it, `run` as a Task, and its outputs as the person's artifacts, with Artifact's skills for fetching and sharing them. It says that `run` is listed only for a person whose role allows billed tools, so a caller who does not see `media__run` asks an administrator instead of looking for another tool; the server's `instructions` say the same |
| `review-a-run` | a finished run's status, outputs and estimated and actual cost |

Each skill file is a resource of the server under its document policy, `media.models.read`.

### Prompts

Each prompt states its task and names the skill that says how: `media-model-select`,
`media-image-edit` and `media-video-generate` draft a run from a goal without starting it
(`generate-media`), and `media-task-review` reviews a finished run (`review-a-run`).

## Runs

A run's Task follows these steps, and a restarted Task resumes at the first one that
has not finished:

1. Record the run for the caller's listing.
2. Before the run reaches the provider: check the input against the model's schema,
   stop if the Task was cancelled, ask the provider to quote the run's price for this
   input, and compare that quote to any caller-supplied `max_quote_usd` before
   recording the estimate. An unavailable quote or one above the limit ends the
   Task before it reserves usage or submits a generation.
3. Dispatch the generation as a core operation. The runtime records the operation
   before the provider is called. A submission whose outcome is unknown, or a restarted
   dispatch that may have reached the provider, waits for the provider's report and
   never submits again. A submission the provider refuses fails the run.
4. Wait. The Task parks without a worker until the outcome arrives or the deadline
   passes. Nothing checks for cancellation between the dispatch and the wait, so a
   cancellation always reaches the provider through the wait.
5. On success, store each output as one durable step (below), reconcile the bill and
   complete with the result. On a provider failure, reconcile the bill and fail with
   the provider's reason. At the deadline, the run ends unresolved.

### Completion

The installation chooses how runs learn their outcome, and Media never falls back from
one to the other:

| Configuration | Completion |
|---|---|
| `MEDIA_COMPLETION=webhook` | Events. The submission names `{public_base}/operations/{operation_id}/{token}` as the webhook. The Hub issues the deployment's HTTPS public base at registration and routes the callback to that deployment. Media requires that base at startup and admits its authority for callback requests. The SDK's declaration of `/media/operations/` supplies the Hub's event body and rate limits. The callback route checks the signature and signing time. The runtime matches the token's digest and stores each event once, and the first final event wins. |
| `MEDIA_COMPLETION=status-checks` (default) | Checks. The submission names no webhook. Media checks the prediction's status endpoint, the provider's `urls.get`, first after 3 seconds, then every 3 seconds growing by a quarter each time, at most 40 times before the deadline. A status endpoint off the provider's origin is never called. |

The registration response's `veoveo_public_base` is the authority for webhook URLs.
`VEOVEO_PUBLIC_BASE_URL` names the server endpoint the Hub reaches. The public route
uses the Hub's shared ingress, with no Media-specific public hostname or service exposure.

A prediction names its completion, `events` or `checks`, once the run reached the
provider; the run's operation records the mode it was dispatched with, so a run
resumed under another configuration keeps it. Both end at the deadline, two hours
after dispatch by default. An expired wait never proves failure: a later report still
settles the provider's job, and the run's Task fails as `generation_unresolved`, which
the prediction reads as unresolved.

### Outputs

Each output is one durable step. The provider reports a prediction's outputs as a list
whose entries are a file it serves, named by an `http` or `https` URL, or a value it
returns inline: any other string is text, and any other JSON value is data, such as a
transcript with its language or a document's layout. A model's own input decides which:
`wavespeed-ai/paddle-ocr` names a Markdown file for `output_format: markdown` and returns
its layout inline for `json`, and `wavespeed-ai/openai-whisper-turbo` returns
`{duration, language, text}` inline. Every output is stored through `ArtifactClient`,
bound to the run's Task, so the artifact belongs to the run's caller and records Media as
the acting server and the Task as its provenance.

A file output is fetched from its URL and streamed into Artifact. The fetch reaches only
allowed hosts, the provider's own by default, and is bounded by `MEDIA_OUTPUT_MAX_BYTES`
and a 15-minute timeout. Media follows at most three redirects, each to an allowed host
over HTTP or HTTPS; a redirect anywhere else fails the output. A URL on a host that is
not allowed fails the output: it is never stored as text instead. No output is held in
memory whole. The media type is the response's, or, when the response names none or
`application/octet-stream`, the one its URL's extension names.

An inline output is stored as it came: text as `text/plain`, named `output-{index}.txt`,
and data as its compact JSON, `application/json`, named `output-{index}.json`. It
arrives inside the provider's report, which the SDK's operation callbacks bound at 1 MiB,
and `MEDIA_OUTPUT_MAX_BYTES` bounds it as it bounds a file.

Every upload carries the idempotency key `media:{task}:output:{index}`, the
caller's labels and metadata naming the Task, the prediction, the model and the index,
and resolves after Artifact completes create-only storage and validates size. A result links each output by its address,
`artifact://artifacts/{artifact_id}`, and never carries a download URL.

### Costs

The estimate is the provider's quote for the model and the run's input, recorded
before the dispatch. A model's base price in the catalog leaves out what the input and
its defaults add, and a quote evaluates the provider's pricing formula over both, so a
run's estimate can exceed its model's base price several times. Media reserves the
quote's undiscounted price: the provider does not document its discount fields, and a
reservation may exceed the bill. The quote is a durable step, so a run resumed before
its dispatch compares the same unrounded quote to the limit and records the same
estimate. The limit applies to that pre-dispatch quote. After the outcome, a second operation
checks the provider's billing records for the prediction on a bounded schedule, and
their net amount becomes the run's actual cost. A bill that does not appear before the
billing deadline leaves the estimate as the run's cost. Every Task view carries its
costs in its `ai.veoveo/usage` metadata.

### Failures

A failed run's Task records one of these codes beside a message that names no secret:

| Code | The run failed because |
|---|---|
| `catalog_unavailable` | The catalog could not be read when the run started |
| `unknown_model` | The catalog holds no such model |
| `invalid_input` | The model's schema refuses the input |
| `price_unavailable` | The provider could not quote the run's price, so the run never reached it |
| `quote_limit_exceeded` | The provider's quote exceeded `max_quote_usd`, so Media submitted no generation |
| `provider_refused` | The provider refused the submission |
| `prediction_conflict` | The provider named a prediction that another run already holds |
| `generation_failed` | The provider failed, timed out, cancelled or deleted the prediction |
| `generation_unresolved` | The provider reported no outcome before the deadline; the prediction reads as unresolved |
| `output_not_stored` | An output could not be fetched or stored in Artifact |
| `store_refused` | The installation database refused a write the run needed |
| `run_error` | The run stopped on an error Media does not classify; Media's log holds the details |

A run that stops on an error none of its steps handles fails under the code that
names the cause, unless its Task parked, stopped with its process, or left the
worker: those Tasks stay with their wait or their recovery.

A prediction's status is its Task's: `queued`, then `processing` while the run works
or waits for the provider, `storing` while Media stores the outputs, which Media names
in the Task's status message, and `cancelling` once a cancellation is requested. It
ends `succeeded`, `failed` with the Task's failure message, `cancelled`, or
`unresolved` when the Task failed as `generation_unresolved`.

### Cancellation

A run cancelled before a worker claims it never reaches the provider. A claimed run
stops at the check before dispatch, or, once dispatched, sends the provider its
deletion through the wait and keeps the provider's receipt. A cancelled run keeps its
estimate.

## Provider

The provider's identity stays in `src/provider/`. Its address is required
configuration with no default, so every installation and test names the provider it
calls; tests and the local installation run the fake provider from the `testing`
feature. Every call carries a timeout: 60 seconds for the registry, 30 for a
submission, 15 for a quote, a status read and a billing search, and 10 for a deletion. No error
names a URL, because a submission's URL carries the callback's token.

## Catalog

The catalog is an immutable snapshot of the provider's registry, read at startup and
every hour, and replaced whole when a refresh reads a valid registry: unique models and
finite prices. A model's base price is what a run costs before its input enters the
provider's pricing formula; a run's own price comes from a quote. A failed refresh keeps the current snapshot. Catalog cursors are bound
to the snapshot's SHA-256, the filters and the limit, so a cursor never pages another
registry. Probes never call the provider.

## Search and lineage

The `media.models` [knowledge collection](https://github.com/VeoveoAI/veoveo-hub-sdk/blob/main/crates/veoveo-hub-sdk/DESIGN.md#knowledge)
searches model names and plain descriptions in the admitted catalog
snapshot under `media.models.read`. Use the existing model URI and
the same snapshot for ranking, type checks and hits. A search invokes
no generation, quote or provider schema lookup. Rank through the SDK with the
caller-bound Embedding client. Discard a result whose
snapshot changed before delivery.

Prepare the full model index through the explicit `index_models` Task
under `media.models.read` and the caller's delegated Embedding permission.
The worker uses the SDK's bounded catalog index. Report progress and
observe cancellation between batches. Coalesce concurrent preparation for
the same catalog digest or report an already-running preparation. Admission
checks ModelsRead, each embedding uses the Task-bound grant and each batch
checks Task ownership and cancellation. Record aggregate counts in progress.
The final Task checkpoint precedes an atomic digest check and complete index
installation under the catalog lock. A failed or interrupted preparation
leaves no partial index. This Task is interrupted rather than replayed after
loss of its worker. Every search independently checks the current ModelsRead
grant. Share only
derived document vectors within this server's uniform model listing. Keep
no caller data, queries, raw text or access tokens in that index.

An hourly refresh with the same digest keeps the index usable. Reuse an
unchanged model's vector during explicit preparation only if the searchable
text, identity, checkpoint and dimension agree. After a restart or a change
of catalog or checkpoint, a cold semantic search directs the caller to
`index_models`. The ordinary `models` listing and its text filter always
work independently. An indexed search embeds just the caller's query and
ranks every eligible model, including the last page. Discovery, listing and
description never trigger preparation or wait for the worker.

Pair `media://model/{+model_id}` with
`media://descriptions/model/{+model_id}`. Preserve the complete model
identity, including its path separators. It is a `prov:Entity` and a
`https://veoveo.ai/vocab/MediaModel` in both search and description.
Pair `media://prediction/{prediction_id}` with
`media://prediction/{prediction_id}/description`. A prediction is a
`prov:Activity` and a `https://veoveo.ai/vocab/MediaPrediction`.
Use the [PROV vocabulary](https://www.w3.org/TR/prov-o/) with expanded IRIs.

Read the prediction through its owner's ordinary Task query under
`media.predictions.read`. Link it to its model with `prov:used` only
while the same caller can read the model. Link it to each confirmed
output of a succeeded prediction with `prov:generated` only after a fresh
Artifact read by that caller verifies the output identity and available state.
Bound concurrent reads and the total observation time, keeping independently
confirmed outputs if another read cannot finish. Omit any inaccessible participant and expose no count of
omissions. Keep provider addresses, generation inputs, webhook metadata,
error text, credentials and transfer URLs out of these descriptions.
An output grant by itself gives no access to a prediction.

Register a SHACL shape on each pair using those same expanded IRIs.
The model shape has target class `MediaModel`. The prediction shape
has target class `MediaPrediction` and declares the optional outgoing
`prov:used` path to `MediaModel` and `prov:generated` path to `prov:Entity`.

## Persistence

| Table | Holds | Retention |
|---|---|---|
| `media.prediction` | One row per run, what only Media knows about it: tenant, Task, model, the provider's prediction and status endpoint, its completion, its stored outputs and when Media recorded it | From 30 days after Media recorded the run until the sweep finds its Task gone |

Core's Task runtime holds the Task, its owner, status, failure and times, its steps,
its operations and their events; core's usage ledger holds its costs. Media's SQL
touches only the `media` schema and reads Tasks through the runtime's API: a single
prediction through the caller's own Task query, and the listing as a newest-first page
of the caller's `media.run` Tasks, which Media completes with its rows of those Tasks. No row
copies a Task's state, so a prediction always reads as its Task stands.

Every hour the sweep walks the rows recorded more than the retention ago, oldest first,
reads each batch's Tasks in one call to the runtime, and deletes the rows whose Task
the runtime no longer holds, so a row outlives its Task by at most one sweep and never
the other way round. A Task keeps its own retention
after it ends, which Media sets to the same 30 days.

## Authorization

| Permission | Resource | Access | Risks |
|---|---|---|---|
| `media.models.read` | `media.model` | read | |
| `media.predictions.read` | `media.prediction` | read | |
| `media.generations.run` | `media.generation` | write | billed |

Media declares `artifact.artifacts.read` and `artifact.artifacts.write` as its uses of
Artifact and `embedding.embeddings.create` for knowledge search. A run's calls
to Artifact carry only those of the two the caller holds. Search calls Embedding
with the caller's own grant.

## Registration

Media registers its identity and the URL where the Hub reaches it,
`{VEOVEO_PUBLIC_BASE_URL}/media/mcp`, with the requirement table and its uses of
Artifact and Embedding. Its key in `VEOVEO_KEY_DIRECTORY` keeps its namespace across restarts and
signs the client assertions of its token exchanges.

## Deployment

| Variable | Meaning |
|---|---|
| `VEOVEO_PUBLIC_BASE_URL`, `VEOVEO_PORT` | Where the Hub reaches Media, and the port, 8802 by default |
| `VEOVEO_HUB_ISSUER`, `VEOVEO_REGISTRATION_SECRET`, `VEOVEO_KEY_DIRECTORY` | Registration with the Hub |
| `MEDIA_PROVIDER_URL` | The provider's API origin; required |
| `MEDIA_PROVIDER_API_KEY`, `MEDIA_PROVIDER_WEBHOOK_SECRET` | The provider's API key and webhook secret |
| `MEDIA_COMPLETION` | `webhook` uses the Hub's HTTPS public base for this deployment and requires that base at startup. `status-checks` uses bounded provider status checks and is the default. |
| `MEDIA_OUTPUT_HOSTS` | The hosts outputs may come from, beside the provider's own |
| `MEDIA_OUTPUT_MAX_BYTES`, `MEDIA_GENERATION_TIMEOUT_SECS`, `MEDIA_RUN_RETENTION_DAYS`, `MEDIA_OUTPUT_RETENTION_DAYS` | Output bound, generation deadline, run retention and output retention |

## Contract Compliance

| Area | State |
|---|---|
| Helm chart | Pending (C15) |
| Installed Discover and list readiness | Pending (C31) |
| Owner naming producers and consumers | Pending (C33) |
| The Studio App | Arrives with the TypeScript SDK |
| Subscription delivery across tenants | A prediction listing's change notifies every listener of `media://predictions`, who rereads only their own runs |

## Verification

| Suite | Covers |
|---|---|
| Unit tests | Identities, resource routes, permissions, webhook signatures, the provider client's address, status-endpoint and redaction rules, the catalog's pages, cursors and input checks, the requirement table and tool annotations, prompts and configuration |
| `tests/store.rs` | The `media` schema on PostgreSQL: a run's submission and outputs, reads by Task and by prediction per tenant, a repeated prediction, and the sweep's walk through runs past their retention |
| `tests/run.rs` | Runs on the SDK's in-process mesh against the fake provider, with Artifact in process over a private SeaweedFS: a run stored and billed; a refused input; a forged, repeated and late webhook; a restart while parked; cancellation before and after dispatch; an output redirected off the allowed hosts; a large output in parts; a provider failure; a caller without the run permission; completion through status checks; a fake provider restarted against the same database; a provider that repeats a prediction's identity, which fails the second run as `prediction_conflict`; a model that answers with inline text and inline JSON, in both completion modes, whose outputs read back through Artifact as `text/plain` and `application/json` with the provider's text and value; a run whose outputs the database refuses to record, which fails as `store_refused` and reads as its Task ended; the listing newest first, each run as its Task stands; an estimate from the provider's quote above the base price; a run the provider cannot price |
| `tests/database_conformance.rs` | Core's database rules over every statement and the schema |
| `tests/sql_confinement.rs` | Every statement and migration names only the `media` schema, through the SDK's `assert_sql_confined` |
| `tests/acceptance.rs` | Ignored by default: a run through the Hub of a running installation against the fake provider, its output read through Artifact, and the member refused the billed run; gated by `MEDIA_PROVIDER_QUALIFICATION=1`, one billed run through the installation against the real provider, its outputs read through Artifact, its estimate and actual cost in the Hub's cost view, and its completion matching the configuration |
| `tests/provider_qualification.rs` | Ignored by default and gated by `MEDIA_PROVIDER_QUALIFICATION=1`: one billed generation with the real provider through the full flow, on the model with the lowest quote for its input, whose bill the quote covers |
