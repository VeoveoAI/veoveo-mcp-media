//! Explicit preparation for the current model catalog's searchable index.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use veoveo_hub_sdk::knowledge::EmbeddingModel;
use veoveo_types::Sha256Digest;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[veoveo_hub_sdk::tool(provider=super::MediaProvider,output=IndexModelsResult,name="index_models",task=true)]
pub struct IndexModelsRequest {}

#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, veoveo_hub_sdk::SingleOutput,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IndexModelsResult {
    /// The existing catalog's immutable registry digest.
    #[schemars(with = "String")]
    pub catalog_digest: Sha256Digest,
    pub models: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<EmbeddingModel>,
}

// The only durable Task input is the server's admitted catalog identity.
#[cfg(feature = "server")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IndexModelsJob {
    pub catalog_digest: Sha256Digest,
}
