//! Generations: the arguments of `run`, a prediction as Media tracks it, and the result a
//! finished run returns. A result links its outputs by their Artifact addresses and never
//! carries a download URL.
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use veoveo_types::{ResourceUri, TaskId, Vocabulary};

use super::{MediaModelId, MediaPredictionId, MediaResource};

/// The format of a generation result.
pub const GENERATION_FORMAT: &str = "https://veoveo.ai/formats/media-generation";
/// The text a finished run returns beside its structured result.
pub const GENERATION_COMPLETED: &str = "Generation completed.";

/// The arguments of `run`, which runs as a Task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[veoveo_hub_sdk::tool(provider = super::MediaProvider, output = veoveo_hub_sdk::definition::Product<GenerationResult>, name = "run", task = true)]
pub struct RunRequest {
    /// The model to run. Browse `media://models` or complete the model template.
    pub model: MediaModelId,
    /// The model's input, which must satisfy the schema at `media://model/{+model_id}`.
    pub input: Map<String, Value>,
    /// Maximum undiscounted provider quote for this input in US dollars.
    #[serde(
        default,
        deserialize_with = "present_quote_limit",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "QuoteLimitUsd")]
    pub max_quote_usd: Option<QuoteLimitUsd>,
}

/// A finite, non-negative quote limit in US dollars.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64")]
pub struct QuoteLimitUsd(f64);

impl QuoteLimitUsd {
    pub const fn get(self) -> f64 {
        self.0
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the maximum quote must be a finite, non-negative number of US dollars")]
pub struct InvalidQuoteLimit;

impl TryFrom<f64> for QuoteLimitUsd {
    type Error = InvalidQuoteLimit;

    fn try_from(amount: f64) -> Result<Self, Self::Error> {
        if amount.is_finite() && amount >= 0.0 {
            Ok(Self(amount))
        } else {
            Err(InvalidQuoteLimit)
        }
    }
}

impl JsonSchema for QuoteLimitUsd {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "QuoteLimitUsd".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let mut schema = f64::json_schema(generator);
        schema.insert("minimum".into(), 0.into());
        schema
    }
}

fn present_quote_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<QuoteLimitUsd>, D::Error> {
    QuoteLimitUsd::deserialize(deserializer).map(Some)
}

/// Where a generation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Vocabulary)]
pub enum PredictionStatus {
    /// The run waits for a worker.
    Queued,
    /// The run works: it checks and prices its input, or waits for the provider's
    /// outcome.
    Processing,
    /// The provider finished, and Media stores the outputs in Artifact.
    Storing,
    /// The caller cancelled the run, and the cancellation is on its way to the provider.
    Cancelling,
    /// Every output is stored.
    Succeeded,
    /// The provider or Media could not finish the run.
    Failed,
    /// The run was cancelled.
    Cancelled,
    /// The provider reported no outcome before the deadline. A late report still
    /// settles the provider's job, but the run has ended.
    Unresolved,
}

impl PredictionStatus {
    /// Whether the run has ended.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Unresolved
        )
    }
}

/// How the provider's outcome reaches a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Vocabulary)]
pub enum CompletionMode {
    /// The provider posts its signed webhook to the run's callback under the
    /// deployment's public base.
    Events,
    /// Media reads the prediction's status endpoint on a bounded schedule.
    Checks,
}

/// Why a run failed: the error code its Task records, beside a message that names no
/// secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Vocabulary)]
pub enum RunFailureCode {
    /// The catalog could not be read when the run started.
    CatalogUnavailable,
    /// The catalog holds no such model.
    UnknownModel,
    /// The model's schema refuses the input.
    InvalidInput,
    /// The provider could not quote the run's price, so the run never reached it.
    PriceUnavailable,
    /// The provider's quote exceeds the caller's limit, so no generation was submitted.
    QuoteLimitExceeded,
    /// The provider refused the submission.
    ProviderRefused,
    /// The provider named a prediction that another run already holds.
    PredictionConflict,
    /// The provider failed, timed out, cancelled or deleted the prediction.
    GenerationFailed,
    /// The provider reported no outcome before the deadline.
    GenerationUnresolved,
    /// An output could not be fetched or stored in Artifact.
    OutputNotStored,
    /// The installation database refused a write the run needed.
    StoreRefused,
    /// The run stopped on an error Media does not classify. Media's log holds its details.
    RunError,
}

/// A prediction as Media tracks it, without the run's input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PredictionSummary {
    /// The Task that runs the generation.
    #[schemars(with = "String")]
    pub task_id: TaskId,
    /// The provider's identity of the generation, once the provider accepted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prediction_id: Option<MediaPredictionId>,
    pub model_id: MediaModelId,
    pub status: PredictionStatus,
    /// How the provider's outcome reaches the run, once the run reached the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionMode>,
    /// Why the run failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub output_count: u32,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// One output of a generation, stored in Artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GeneratedArtifact {
    /// The output's position in the provider's output order.
    pub index: u32,
    /// The artifact's address, `artifact://artifacts/{artifact_id}`. Read it, or call
    /// Artifact's `create_download`, to reach the bytes.
    #[schemars(with = "String")]
    pub artifact_uri: ResourceUri,
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// What a finished run returns: the prediction, its result address and its outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(veoveo_hub_sdk::SingleOutput)]
pub struct GenerationResult {
    /// `https://veoveo.ai/formats/media-generation`.
    pub format: String,
    #[schemars(with = "String")]
    pub task_id: TaskId,
    pub prediction: PredictionSummary,
    pub artifacts: Vec<GeneratedArtifact>,
}

/// One prediction in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PredictionEntry {
    /// `media://prediction/{prediction_id}`, once the provider accepted the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prediction_uri: Option<MediaResource>,
    pub prediction: PredictionSummary,
}

/// One prediction and, once it succeeded, its result's address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[derive(veoveo_hub_sdk::SingleOutput)]
pub struct PredictionView {
    pub prediction: PredictionSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_uri: Option<MediaResource>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_codes_use_snake_case() {
        assert_eq!(
            RunFailureCode::PredictionConflict.as_str(),
            "prediction_conflict"
        );
        assert_eq!(
            RunFailureCode::GenerationUnresolved.as_str(),
            "generation_unresolved"
        );
        assert_eq!(
            RunFailureCode::QuoteLimitExceeded.as_str(),
            "quote_limit_exceeded"
        );
        assert_eq!(
            "output_not_stored".parse::<RunFailureCode>().unwrap(),
            RunFailureCode::OutputNotStored
        );
    }

    #[test]
    fn quote_limit_has_a_nonnegative_numeric_schema_and_preserves_old_requests() {
        let quote_schema = serde_json::to_value(schemars::schema_for!(QuoteLimitUsd)).unwrap();
        assert_eq!(quote_schema["type"], "number");
        assert_eq!(quote_schema["minimum"], 0);
        assert!(QuoteLimitUsd::try_from(f64::NAN).is_err());
        assert!(QuoteLimitUsd::try_from(f64::INFINITY).is_err());

        let run_schema = serde_json::to_value(schemars::schema_for!(RunRequest)).unwrap();
        assert!(run_schema["properties"]["max_quote_usd"].is_object());
        assert!(
            !run_schema["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("max_quote_usd"))
        );

        let original = serde_json::json!({"model":"test/image","input":{"prompt":"hello"}});
        let decoded: RunRequest = serde_json::from_value(original.clone()).unwrap();
        assert!(decoded.max_quote_usd.is_none());
        assert_eq!(serde_json::to_value(decoded).unwrap(), original);
        let mut capped = original;
        capped["max_quote_usd"] = serde_json::json!(0.05);
        let decoded: RunRequest = serde_json::from_value(capped.clone()).unwrap();
        assert_eq!(decoded.max_quote_usd.unwrap().get(), 0.05);
        assert_eq!(serde_json::to_value(decoded).unwrap(), capped);
    }

    #[test]
    fn statuses_use_snake_case_and_final_ones_end_the_run() {
        assert_eq!(PredictionStatus::Processing.as_str(), "processing");
        for status in PredictionStatus::ALL {
            assert_eq!(
                status.is_final(),
                !matches!(
                    status,
                    PredictionStatus::Queued
                        | PredictionStatus::Processing
                        | PredictionStatus::Storing
                        | PredictionStatus::Cancelling
                ),
                "{status}"
            );
        }
    }
}
