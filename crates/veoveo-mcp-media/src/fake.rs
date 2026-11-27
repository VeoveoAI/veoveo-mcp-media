//! The fake provider: a stand-in for the generation provider that speaks its wire format,
//! so tests and the local installation never reach the real one. It serves a small
//! registry, accepts submissions, finishes each after a delay and posts the outcome to the
//! submission's webhook signed with the webhook secret, or keeps it at the prediction's
//! status endpoint when the submission named no webhook. It serves the outputs, answers
//! billing searches and price quotes and deletes predictions on cancellation. Tests can
//! hold outcomes back, send events by hand, redirect the outputs elsewhere, refuse quotes
//! and restart the fake.
//!
//! Predictions and events carry identities shaped like the provider's, 32 hexadecimal
//! digits, fresh in every process: a prediction's first event takes the prediction's
//! identity, as the provider's webhook does, and every later one a new identity. A
//! restarted fake therefore never repeats an identity an installation's database already
//! holds.
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::Bytes;
use chrono::Utc;
use futures::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::{
    contract::{MediaModelId, MediaPredictionId},
    provider::{
        webhook::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER, sign},
        wire::{
            BillingQuery, BillingRecord, BillingSearch, CancellationReceipt, CancellationRequest,
            Envelope, ModelEntry, Prediction, PredictionOutput,
        },
    },
};

/// The fake's image model: a prompt makes one small PNG-typed output.
pub const IMAGE_MODEL: &str = "fake/text-to-image";
/// The fake's large model: one output larger than one Artifact part.
pub const LARGE_MODEL: &str = "fake/large-video";
/// The fake's failing model: every run fails at the provider.
pub const FAILING_MODEL: &str = "fake/always-fails";
/// The fake's reading model: it answers inline, with [`TEXT_OUTPUT`] and then
/// [`data_output`], as the provider's OCR and transcription models do.
pub const TEXT_MODEL: &str = "fake/image-to-text";
/// The text the reading model answers with.
pub const TEXT_OUTPUT: &str = "Invoice 4471 for Bioma Robotics\nTotal due: 1,284.50 USD";

/// The data the reading model answers with, shaped like the provider's transcripts.
pub fn data_output() -> Value {
    json!({"duration": 6.08, "language": "en", "text": "Invoice 4471 is due on December 15th."})
}
/// What one run of any fake model costs, in US dollars: the quote for any input, and the
/// bill.
pub const PRICE_USD: f64 = 0.04;
/// Every fake model's base price in its registry entry, below what a run costs, as a
/// provider's base price is when the input's defaults raise it.
pub const BASE_PRICE_USD: f64 = 0.01;
/// The bytes of an image model's output.
pub const IMAGE_BYTES: u64 = 64 * 1024;
/// The bytes of the large model's output.
pub const LARGE_BYTES: u64 = 20 * 1024 * 1024 + 123;

/// The byte at `offset` of every fake output, so a test can check any range.
pub fn output_byte(offset: u64) -> u8 {
    (offset.wrapping_mul(0x9E37_79B1) >> 11) as u8
}

/// The fake's registry.
pub fn registry() -> Vec<ModelEntry> {
    let schema = |required: &[&str]| {
        json!({"api_schemas": [{"type": "model_run", "request_schema": {
            "type": "object",
            "required": required,
            "properties": {
                "prompt": {"type": "string", "minLength": 1},
                "image_url": {"type": "string", "format": "uri"}
            },
            "additionalProperties": false
        }}]})
    };
    let model = |id: &str, model_type: &str, description: &str, api_schema: Value| ModelEntry {
        model_id: MediaModelId::parse(id).expect("a fake model identity"),
        name: id.rsplit('/').next().unwrap_or(id).to_owned(),
        model_type: model_type.to_owned(),
        description: description.to_owned(),
        base_price: Some(BASE_PRICE_USD),
        formula: Some("per run".to_owned()),
        api_schema: Some(api_schema),
    };
    vec![
        model(
            IMAGE_MODEL,
            "text-to-image",
            "Makes one image from a prompt.",
            schema(&["prompt"]),
        ),
        model(
            LARGE_MODEL,
            "text-to-video",
            "Makes one large video from a prompt.",
            schema(&["prompt"]),
        ),
        model(
            FAILING_MODEL,
            "text-to-image",
            "Fails every run.",
            schema(&["prompt"]),
        ),
        model(
            TEXT_MODEL,
            "image-to-text",
            "Reads an image and answers with its text and its data inline.",
            schema(&["prompt"]),
        ),
    ]
}

/// One prediction the fake holds.
#[derive(Debug, Clone)]
struct Held {
    prediction: Prediction,
    webhook: Option<Url>,
    billed: bool,
    /// Whether an event of the prediction was posted, so the next one takes a fresh
    /// identity instead of the prediction's.
    posted: bool,
}

/// A fresh identity shaped like the provider's: 32 hexadecimal digits.
fn fresh_identity() -> String {
    Uuid::now_v7().simple().to_string()
}

struct FakeState {
    base: Url,
    api_bearer: Option<HeaderValue>,
    secret: String,
    deliver: AtomicBool,
    refuse_quotes: AtomicBool,
    delay: Duration,
    /// The identity the next submission takes instead of a fresh one.
    next_prediction: Mutex<Option<String>>,
    submissions: AtomicU64,
    cancellations: AtomicU64,
    status_reads: AtomicU64,
    quotes: AtomicU64,
    pending_quotes: AtomicU64,
    hold_quotes: tokio::sync::watch::Sender<bool>,
    quote_started: tokio::sync::Notify,
    output_reads: AtomicU64,
    predictions: Mutex<BTreeMap<String, Held>>,
    redirect: Mutex<Option<Url>>,
    http: reqwest::Client,
}

/// A running fake provider.
#[derive(Clone)]
pub struct FakeProvider {
    state: Arc<FakeState>,
    config: FakeProviderConfig,
    stop: CancellationToken,
    server: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

/// How long a stopping fake waits for its open requests.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How a fake provider starts.
#[derive(Debug, Clone)]
pub struct FakeProviderConfig {
    pub listen: SocketAddr,
    /// Public origin used in prediction status/output links. Omitted in-process
    /// fixtures advertise the bound socket; native exposures supply their HTTPS origin.
    pub advertised_base: Option<Url>,
    /// Optional public fixture bearer required only by /api/v3/**. Never a real provider key.
    pub api_bearer: Option<String>,
    /// The webhook secret, `whsec_` and the key.
    pub webhook_secret: String,
    /// How long a prediction runs before the fake posts its outcome.
    pub delay: Duration,
    /// Whether outcomes are posted on their own. A test that holds them back sends them
    /// with [`FakeProvider::complete`].
    pub deliver: bool,
}

fn validate_advertised_base(base: &Url) -> std::io::Result<()> {
    let unspecified = match base.host() {
        Some(url::Host::Ipv4(address)) => address.is_unspecified(),
        Some(url::Host::Ipv6(address)) => {
            address.is_unspecified()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_unspecified())
        }
        _ => false,
    };
    if !matches!(base.scheme(), "http" | "https")
        || !base.has_host()
        || base.port_or_known_default().is_none_or(|port| port == 0)
        || !base.username().is_empty()
        || base.password().is_some()
        || base.path() != "/"
        || base.query().is_some()
        || base.fragment().is_some()
        || unspecified
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "fake advertised base must be an HTTP(S) origin without credentials, path, query, fragment or unspecified address",
        ));
    }
    Ok(())
}

impl FakeProvider {
    /// Start the fake on `config.listen` and serve until the process ends or the fake
    /// restarts.
    pub async fn start(mut config: FakeProviderConfig) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(config.listen).await?;
        let address = listener.local_addr()?;
        config.listen = address;
        let base = config.advertised_base.clone().unwrap_or_else(|| {
            Url::parse(&format!("http://{address}")).expect("a socket-address HTTP URL")
        });
        validate_advertised_base(&base)?;
        let api_bearer = config
            .api_bearer
            .as_ref()
            .map(|value| {
                HeaderValue::from_str(&format!("Bearer {value}")).map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid fake API bearer")
                })
            })
            .transpose()?;
        let state = Arc::new(FakeState {
            base,
            api_bearer,
            secret: config.webhook_secret.clone(),
            deliver: AtomicBool::new(config.deliver),
            refuse_quotes: AtomicBool::new(false),
            delay: config.delay,
            next_prediction: Mutex::new(None),
            submissions: AtomicU64::new(0),
            cancellations: AtomicU64::new(0),
            status_reads: AtomicU64::new(0),
            quotes: AtomicU64::new(0),
            pending_quotes: AtomicU64::new(0),
            hold_quotes: tokio::sync::watch::channel(false).0,
            quote_started: tokio::sync::Notify::new(),
            output_reads: AtomicU64::new(0),
            predictions: Mutex::new(BTreeMap::new()),
            redirect: Mutex::new(None),
            http: reqwest::Client::new(),
        });
        let router = Router::new()
            .route("/api/v3/models", get(models))
            .route("/api/v3/billings/search", post(billing))
            .route("/api/v3/model/price", post(price))
            .route("/api/v3/predictions/delete", post(cancel))
            .route("/api/v3/predictions/{prediction}/result", get(status))
            .route("/api/v3/{*model}", post(submit))
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                api_authorization,
            ))
            .route("/outputs/{prediction}/{file}", get(output))
            // Testing feature only. Production provider admission must exclude this namespace.
            .route("/testing/state", get(observe))
            .route("/testing/quotes", post(control_quotes))
            .route("/testing/delivery", post(control_delivery))
            .route(
                "/testing/predictions/{prediction}/complete",
                post(control_complete),
            )
            .with_state(state.clone());
        let stop = CancellationToken::new();
        let server = tokio::spawn({
            let stop = stop.clone();
            async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(stop.cancelled_owned())
                    .await;
            }
        });
        Ok(Self {
            state,
            config,
            stop,
            server: Arc::new(Mutex::new(Some(server))),
        })
    }

    /// Stop this fake and start a new one on the same address with the same settings and
    /// none of its predictions, as a restarted process does. The stop closes every open
    /// connection, so nothing reaches the old fake afterward.
    pub async fn restarted(self) -> std::io::Result<Self> {
        self.stop.cancel();
        let server = self.server.lock().expect("fake server lock").take();
        if let Some(server) = server {
            let _ = tokio::time::timeout(STOP_TIMEOUT, server).await;
        }
        Self::start(self.config.clone()).await
    }

    /// Give the next submission `prediction` instead of a fresh identity, as a provider
    /// that repeats an identity would.
    pub fn name_next_prediction(&self, prediction: &MediaPredictionId) {
        *self
            .state
            .next_prediction
            .lock()
            .expect("fake identity lock") = Some(prediction.as_str().to_owned());
    }

    /// The fake's API origin, which Media's provider address names.
    pub fn base(&self) -> &Url {
        &self.state.base
    }

    /// How many submissions the fake accepted.
    pub fn submissions(&self) -> u64 {
        self.state.submissions.load(Ordering::SeqCst)
    }

    /// How many cancellations the fake received.
    pub fn cancellations(&self) -> u64 {
        self.state.cancellations.load(Ordering::SeqCst)
    }

    /// Answer every output request with a redirect to `target` from now on, or serve the
    /// outputs again with `None`.
    pub fn redirect_outputs(&self, target: Option<Url>) {
        *self.state.redirect.lock().expect("fake redirect lock") = target;
    }

    /// Hold input quotes until explicitly released, independently of generation delivery.
    pub fn hold_quotes(&self, hold: bool) {
        self.state.hold_quotes.send_replace(hold);
    }

    /// An explicit in-process barrier: a quote reached the held response boundary.
    pub async fn quote_is_held(&self) {
        loop {
            let notified = self.state.quote_started.notified();
            if self.state.pending_quotes.load(Ordering::SeqCst) > 0 {
                return;
            }
            notified.await;
        }
    }

    /// Whether price quotes fail from now on, as an unavailable pricing service's do.
    pub fn refuse_quotes(&self, refuse: bool) {
        self.state.refuse_quotes.store(refuse, Ordering::SeqCst);
    }

    /// Whether outcomes are posted on their own from now on.
    pub fn deliver_outcomes(&self, deliver: bool) {
        self.state.deliver.store(deliver, Ordering::SeqCst);
    }

    /// The predictions the fake holds, oldest first.
    pub fn predictions(&self) -> Vec<MediaPredictionId> {
        let held = self
            .state
            .predictions
            .lock()
            .expect("fake predictions lock");
        let mut ids: Vec<_> = held.values().map(|held| held.prediction.clone()).collect();
        ids.sort_by_key(|prediction| prediction.created_at);
        ids.into_iter().map(|prediction| prediction.id).collect()
    }

    /// Finish `prediction` without posting its outcome, as for a submission that named no
    /// webhook: its status endpoint reports it.
    pub fn finish(&self, prediction: &MediaPredictionId) -> bool {
        finish(&self.state, prediction.as_str()).is_some()
    }

    /// How many status reads the fake answered.
    pub fn status_reads(&self) -> u64 {
        self.state.status_reads.load(Ordering::SeqCst)
    }

    /// Finish `prediction` and post its outcome now: under the prediction's identity the
    /// first time, as the provider does, and under a fresh identity after that.
    pub async fn complete(&self, prediction: &MediaPredictionId) -> Result<StatusCode, String> {
        let event = finish(&self.state, prediction.as_str()).ok_or("no such prediction")?;
        let event_id = next_event(&self.state, prediction.as_str());
        self.post(&event, &event_id, true).await
    }

    /// Post the prediction's current state under `event_id`, signed or forged.
    pub async fn post_event(
        &self,
        prediction: &MediaPredictionId,
        event_id: &str,
        signed: bool,
    ) -> Result<StatusCode, String> {
        let held = self
            .state
            .predictions
            .lock()
            .expect("fake predictions lock")
            .get(prediction.as_str())
            .cloned()
            .ok_or("no such prediction")?;
        self.post(&held, event_id, signed).await
    }

    async fn post(&self, held: &Held, event_id: &str, signed: bool) -> Result<StatusCode, String> {
        post_webhook(&self.state, held, event_id, signed).await
    }
}

/// Mark a prediction finished: completed with its output, or failed for the failing
/// model. Returns its state for the webhook.
fn finish(state: &FakeState, prediction: &str) -> Option<Held> {
    let mut held = state.predictions.lock().expect("fake predictions lock");
    let entry = held.get_mut(prediction)?;
    if entry.prediction.status == "processing" {
        if entry.prediction.model.as_str() == FAILING_MODEL {
            entry.prediction.status = "failed".into();
            entry.prediction.error = Some("the fake model always fails".into());
        } else if entry.prediction.model.as_str() == TEXT_MODEL {
            entry.prediction.status = "completed".into();
            entry.prediction.outputs = vec![
                PredictionOutput::Text(TEXT_OUTPUT.into()),
                PredictionOutput::Data(data_output()),
            ];
            entry.prediction.execution_time = Some(0.5);
        } else {
            entry.prediction.status = "completed".into();
            let extension = if entry.prediction.model.as_str() == LARGE_MODEL {
                "mp4"
            } else {
                "png"
            };
            let mut url = state.base.clone();
            url.path_segments_mut().expect("an http URL").extend([
                "outputs",
                prediction,
                &format!("output-0.{extension}"),
            ]);
            entry.prediction.outputs = vec![url.to_string().into()];
            entry.prediction.execution_time = Some(1.5);
        }
        entry.billed = true;
    }
    Some(entry.clone())
}

/// The identity of the next event the fake posts for `prediction`: the prediction's own
/// the first time, a fresh one after that.
fn next_event(state: &FakeState, prediction: &str) -> String {
    let mut held = state.predictions.lock().expect("fake predictions lock");
    match held.get_mut(prediction) {
        Some(entry) if !entry.posted => {
            entry.posted = true;
            prediction.to_owned()
        }
        _ => fresh_identity(),
    }
}

async fn post_webhook(
    state: &FakeState,
    held: &Held,
    event_id: &str,
    signed: bool,
) -> Result<StatusCode, String> {
    let webhook = held
        .webhook
        .clone()
        .ok_or("the submission named no webhook")?;
    let body = serde_json::to_vec(&held.prediction).map_err(|error| error.to_string())?;
    let timestamp = Utc::now().timestamp().to_string();
    let signature = if signed {
        sign(&state.secret, event_id, &timestamp, &body)
    } else {
        sign("whsec_forged", event_id, &timestamp, &body)
    };
    let response = state
        .http
        .post(webhook)
        .header(header::CONTENT_TYPE, "application/json")
        .header(ID_HEADER, event_id)
        .header(TIMESTAMP_HEADER, timestamp)
        .header(SIGNATURE_HEADER, signature)
        .body(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    Ok(response.status())
}

async fn models(State(_): State<Arc<FakeState>>) -> Json<Envelope<Vec<ModelEntry>>> {
    Json(Envelope::ok(registry()))
}

#[derive(Deserialize)]
struct SubmitQuery {
    webhook: Option<Url>,
}

async fn submit(
    State(state): State<Arc<FakeState>>,
    Path(model): Path<String>,
    Query(query): Query<SubmitQuery>,
    Json(input): Json<Map<String, Value>>,
) -> Response {
    let Ok(model) = MediaModelId::parse(model) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !registry().iter().any(|entry| entry.model_id == model) {
        return Json(Envelope {
            code: 404,
            message: "unknown model".into(),
            data: Value::Null,
        })
        .into_response();
    }
    if input
        .get("prompt")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Json(Envelope {
            code: 400,
            message: "a prompt is required".into(),
            data: Value::Null,
        })
        .into_response();
    }
    state.submissions.fetch_add(1, Ordering::SeqCst);
    let id = state
        .next_prediction
        .lock()
        .expect("fake identity lock")
        .take()
        .unwrap_or_else(fresh_identity);
    let mut status_url = state.base.clone();
    status_url
        .path_segments_mut()
        .expect("an http URL")
        .extend(["api", "v3", "predictions", &id, "result"]);
    let prediction = Prediction {
        id: MediaPredictionId::parse(id.clone()).expect("a fake prediction identity"),
        model,
        outputs: Vec::new(),
        urls: Some(crate::provider::wire::PredictionUrls {
            get: status_url.to_string(),
        }),
        status: "processing".into(),
        created_at: Some(Utc::now()),
        error: None,
        execution_time: None,
    };
    state
        .predictions
        .lock()
        .expect("fake predictions lock")
        .insert(
            id.clone(),
            Held {
                prediction: prediction.clone(),
                webhook: query.webhook,
                billed: false,
                posted: false,
            },
        );
    if state.deliver.load(Ordering::SeqCst) {
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(state.delay).await;
            if !state.deliver.load(Ordering::SeqCst) {
                return;
            }
            if let Some(held) = finish(&state, &id)
                && held.webhook.is_some()
            {
                let event_id = next_event(&state, &id);
                if let Err(error) = post_webhook(&state, &held, &event_id, true).await {
                    eprintln!("the fake provider could not post its webhook: {error}");
                }
            }
        });
    }
    Json(Envelope::ok(prediction)).into_response()
}

async fn billing(
    State(state): State<Arc<FakeState>>,
    Json(query): Json<BillingQuery>,
) -> Json<Envelope<BillingSearch>> {
    let held = state.predictions.lock().expect("fake predictions lock");
    let items = query
        .prediction_uuids
        .iter()
        .filter_map(|prediction| held.get(prediction.as_str()))
        .filter(|held| held.billed)
        .map(|held| BillingRecord {
            uuid: format!("bill-{}", held.prediction.id),
            billing_type: "deduct".into(),
            price: Some(PRICE_USD),
            created_at: Some(Utc::now()),
        })
        .collect();
    Json(Envelope::ok(BillingSearch { items }))
}

/// A price quote: the run's price for a registry model and any input, or its base price
/// when the request names no input.
async fn price(
    State(state): State<Arc<FakeState>>,
    Json(request): Json<Value>,
) -> Json<Envelope<Value>> {
    state.quotes.fetch_add(1, Ordering::SeqCst);
    let mut hold = state.hold_quotes.subscribe();
    if *hold.borrow_and_update() {
        // Dropped HTTP requests must not leave a stale waiter in fixture observations.
        struct Pending<'a>(&'a AtomicU64);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        state.pending_quotes.fetch_add(1, Ordering::SeqCst);
        let _pending = Pending(&state.pending_quotes);
        state.quote_started.notify_one();
        let _ = hold.wait_for(|held| !held).await;
    }
    let model = request
        .get("model_id")
        .and_then(Value::as_str)
        .and_then(|model| MediaModelId::parse(model).ok())
        .filter(|model| registry().iter().any(|entry| entry.model_id == *model));
    let Some(model) = model.filter(|_| !state.refuse_quotes.load(Ordering::SeqCst)) else {
        return Json(Envelope {
            code: 500,
            message: "no price".into(),
            data: Value::Null,
        });
    };
    let price = if request.get("inputs").is_some() {
        PRICE_USD
    } else {
        BASE_PRICE_USD
    };
    Json(Envelope::ok(json!({
        "model_id": model,
        "price": price,
        "discounted_price": price,
        "discount_rate": 100,
        "currency": "USD"
    })))
}

async fn cancel(
    State(state): State<Arc<FakeState>>,
    Json(request): Json<CancellationRequest>,
) -> Json<Envelope<CancellationReceipt>> {
    state.cancellations.fetch_add(1, Ordering::SeqCst);
    let mut held = state.predictions.lock().expect("fake predictions lock");
    let mut deleted = 0;
    for prediction in &request.ids {
        if let Some(entry) = held.get_mut(prediction.as_str())
            && entry.prediction.status == "processing"
        {
            entry.prediction.status = "cancelled".into();
            deleted += 1;
        }
    }
    Json(Envelope::ok(CancellationReceipt {
        deleted_count: deleted,
    }))
}

async fn status(State(state): State<Arc<FakeState>>, Path(prediction): Path<String>) -> Response {
    state.status_reads.fetch_add(1, Ordering::SeqCst);
    let held = state.predictions.lock().expect("fake predictions lock");
    match held.get(&prediction) {
        Some(entry) => Json(Envelope::ok(entry.prediction.clone())).into_response(),
        None => Json(Envelope {
            code: 404,
            message: "unknown prediction".into(),
            data: Value::Null,
        })
        .into_response(),
    }
}

async fn output(
    State(state): State<Arc<FakeState>>,
    Path((prediction, file)): Path<(String, String)>,
) -> Response {
    let model = {
        let held = state.predictions.lock().expect("fake predictions lock");
        let Some(entry) = held.get(&prediction) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if entry.prediction.status != "completed" || !file.starts_with("output-0.") {
            return StatusCode::NOT_FOUND.into_response();
        }
        entry.prediction.model.clone()
    };
    if let Some(target) = state.redirect.lock().expect("fake redirect lock").clone() {
        return (StatusCode::FOUND, [(header::LOCATION, target.to_string())]).into_response();
    }
    state.output_reads.fetch_add(1, Ordering::SeqCst);
    let (length, media_type) = if model.as_str() == LARGE_MODEL {
        (LARGE_BYTES, "video/mp4")
    } else {
        (IMAGE_BYTES, "image/png")
    };
    const CHUNK: u64 = 256 * 1024;
    let chunks = stream::iter((0..length.div_ceil(CHUNK)).map(move |index| {
        let start = index * CHUNK;
        let end = (start + CHUNK).min(length);
        Ok::<_, std::io::Error>(Bytes::from(
            (start..end).map(output_byte).collect::<Vec<_>>(),
        ))
    }));
    let mut response = Response::new(Body::from_stream(chunks));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

async fn api_authorization(
    State(state): State<Arc<FakeState>>,
    request: Request,
    next: Next,
) -> Response {
    if state
        .api_bearer
        .as_ref()
        .is_some_and(|expected| request.headers().get(header::AUTHORIZATION) != Some(expected))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

/// Test-only observations contain no prompts, callback URLs, credentials or output URLs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FakeObservation {
    pub quotes: u64,
    pub pending_quotes: u64,
    pub submissions: u64,
    pub cancellations: u64,
    pub status_reads: u64,
    pub output_reads: u64,
    pub predictions: Vec<FakePrediction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FakePrediction {
    pub prediction_id: MediaPredictionId,
    pub status: String,
}

async fn observe(State(state): State<Arc<FakeState>>) -> Json<FakeObservation> {
    let predictions = state.predictions.lock().expect("fake predictions lock");
    Json(FakeObservation {
        quotes: state.quotes.load(Ordering::SeqCst),
        pending_quotes: state.pending_quotes.load(Ordering::SeqCst),
        submissions: state.submissions.load(Ordering::SeqCst),
        cancellations: state.cancellations.load(Ordering::SeqCst),
        status_reads: state.status_reads.load(Ordering::SeqCst),
        output_reads: state.output_reads.load(Ordering::SeqCst),
        predictions: predictions
            .values()
            .map(|held| FakePrediction {
                prediction_id: held.prediction.id.clone(),
                status: held.prediction.status.clone(),
            })
            .collect(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuoteControl {
    hold: bool,
}

async fn control_quotes(
    State(state): State<Arc<FakeState>>,
    Json(control): Json<QuoteControl>,
) -> StatusCode {
    state.hold_quotes.send_replace(control.hold);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryControl {
    automatic: bool,
}

async fn control_delivery(
    State(state): State<Arc<FakeState>>,
    Json(control): Json<DeliveryControl>,
) -> StatusCode {
    state.deliver.store(control.automatic, Ordering::SeqCst);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionControl {
    #[serde(default)]
    deliver: bool,
}

async fn control_complete(
    State(state): State<Arc<FakeState>>,
    Path(prediction): Path<String>,
    Json(control): Json<CompletionControl>,
) -> StatusCode {
    let Some(held) = finish(&state, &prediction) else {
        return StatusCode::NOT_FOUND;
    };
    if !control.deliver {
        return StatusCode::NO_CONTENT;
    }
    match post_webhook(&state, &held, &next_event(&state, &prediction), true).await {
        Ok(status) => status,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertised_base_accepts_only_concrete_http_origins() {
        for value in [
            "http://127.0.0.1:8803",
            "http://[::1]:8803/",
            "https://provider.example.test:17670/",
        ] {
            assert!(validate_advertised_base(&Url::parse(value).unwrap()).is_ok());
        }
        for value in [
            "ftp://provider.example.test/",
            "http://secret-user:secret-key@provider.example.test/",
            "https://provider.example.test/api/",
            "https://provider.example.test/?secret-query",
            "https://provider.example.test/#secret-fragment",
            "http://0.0.0.0:8803/",
            "http://[::]:8803/",
            "http://[::ffff:0.0.0.0]:8803/",
            "http://provider.example.test:0/",
        ] {
            let error = validate_advertised_base(&Url::parse(value).unwrap()).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(!error.to_string().contains("secret-"));
        }
    }

    #[tokio::test]
    async fn api_bearer_is_exact_and_does_not_gate_controls_or_outputs() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let fake = FakeProvider::start(FakeProviderConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            advertised_base: None,
            api_bearer: Some("fake-generation-key".into()),
            webhook_secret: "whsec_fixture".into(),
            delay: Duration::from_millis(1),
            deliver: false,
        })
        .await
        .unwrap();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let models = fake.base().join("api/v3/models").unwrap();
        assert_eq!(
            http.get(models.clone()).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            http.get(models.clone())
                .bearer_auth("wrong-fixture-value")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            http.get(models)
                .bearer_auth("fake-generation-key")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            http.get(fake.base().join("testing/state").unwrap())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let prediction: Envelope<Prediction> = http
            .post(fake.base().join(&format!("api/v3/{IMAGE_MODEL}")).unwrap())
            .bearer_auth("fake-generation-key")
            .json(&json!({"prompt":"not-in-observations"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = prediction.data.id;
        assert_eq!(
            http.post(
                fake.base()
                    .join(&format!("testing/predictions/{id}/complete"))
                    .unwrap()
            )
            .json(&json!({"deliver":false}))
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            http.get(
                fake.base()
                    .join(&format!("outputs/{id}/output-0.png"))
                    .unwrap()
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK
        );
        let observation: Value = http
            .get(fake.base().join("testing/state").unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(observation["submissions"], 1);
        assert_eq!(observation["outputReads"], 1);
        assert!(!observation.to_string().contains("not-in-observations"));
        assert!(!observation.to_string().contains("fake-generation-key"));
        assert!(!observation.to_string().contains("http"));
    }

    #[tokio::test]
    async fn prediction_status_and_output_links_use_the_advertised_origin() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for advertised_base in [
            None,
            Some(Url::parse("https://provider.example.test:17670/").unwrap()),
        ] {
            let fake = FakeProvider::start(FakeProviderConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                advertised_base: advertised_base.clone(),
                api_bearer: None,
                webhook_secret: "whsec_fixture".into(),
                delay: Duration::from_millis(1),
                deliver: false,
            })
            .await
            .unwrap();
            let local = Url::parse(&format!("http://{}/", fake.config.listen)).unwrap();
            assert_eq!(fake.base(), advertised_base.as_ref().unwrap_or(&local));
            let submitted: Envelope<Prediction> = http
                .post(local.join(&format!("api/v3/{IMAGE_MODEL}")).unwrap())
                .json(&json!({"prompt": "a fixture image"}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(submitted.code, 200);
            let id = &submitted.data.id;
            let status_path = format!("api/v3/predictions/{id}/result");
            assert_eq!(
                submitted.data.urls.unwrap().get,
                fake.base().join(&status_path).unwrap().to_string()
            );
            assert!(fake.finish(id));
            let finished: Envelope<Prediction> = http
                .get(local.join(&status_path).unwrap())
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(finished.data.status, "completed");
            assert_eq!(
                finished.data.outputs,
                [PredictionOutput::Text(
                    fake.base()
                        .join(&format!("outputs/{id}/output-0.png"))
                        .unwrap()
                        .to_string()
                )]
            );
            fake.stop.cancel();
            let server = fake.server.lock().unwrap().take().unwrap();
            tokio::time::timeout(STOP_TIMEOUT, server)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
