//! Media's public types. Consumers select `default-features = false,
//! features = ["contract"]`, which builds without a database, runtime or provider
//! dependency.

mod calls;
mod index;
#[cfg(feature = "server")]
pub(crate) use index::IndexModelsJob;
pub use index::{IndexModelsRequest, IndexModelsResult};
mod catalog;
mod collections;
mod generation;
mod ids;
mod permissions;
mod resource;

pub use calls::{
    MediaProvider, ReadModel, ReadModelDescription, ReadModels, ReadPrediction,
    ReadPredictionDescription, ReadPredictions, ReadResult,
};
pub use catalog::{
    ModelCatalog, ModelCatalogItem, ModelFilters, ModelSchema, ModelSchemaRequest, ModelsTool,
};
pub use collections::{PredictionCollection, PredictionKeyset, PredictionPosition};
pub use generation::{
    CompletionMode, GENERATION_COMPLETED, GENERATION_FORMAT, GeneratedArtifact, GenerationResult,
    InvalidQuoteLimit, PredictionEntry, PredictionStatus, PredictionSummary, PredictionView,
    QuoteLimitUsd, RunFailureCode, RunRequest,
};
pub use ids::{
    MAX_MODEL_ID_BYTES, MAX_PREDICTION_ID_BYTES, MediaIdError, MediaModelId, MediaPredictionId,
};
pub use permissions::{MediaPermission, MediaScope};
pub use resource::{
    CatalogFilter, MAX_FILTER_BYTES, MediaDocument, MediaResource, MediaResourceError,
};

mod ontology;
pub use ontology::*;
