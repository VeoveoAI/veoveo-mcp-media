//! Typed readers preserve current owner and label admission on every request.
use futures::{StreamExt, stream};
use rmcp::{ErrorData as McpError, RoleServer, service::RequestContext};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use veoveo_hub_sdk::{
    definition::ReadCollection,
    hosting::{
        ClientContext, ReadCache, ResourceBuilder, RoutePolicy, RoutesBuilder, hub_identity,
    },
    ontology::{OntologyDescription, RelatedNode, ShapePath, ShapeProperty, ontology_shape},
};
use veoveo_mcp_artifact::contract::{ArtifactResource, ArtifactState, ReadArtifact, artifact_type};
use veoveo_types::{Page, ResourceAddress as _};

use super::{
    MediaMcp,
    errors::{catalog_error, prediction_error, store_error},
    identity,
    requirements::{Target, require},
};
use crate::contract::{
    GENERATION_FORMAT, GenerationResult, MediaModelId, MediaPermission, MediaPredictionId,
    MediaResource, ModelCatalog, ModelFilters, ModelSchema, PredictionCollection, PredictionStatus,
    PredictionView, ReadModel, ReadModelDescription, ReadModels, ReadPrediction,
    ReadPredictionDescription, ReadPredictions, ReadResult, media_model_type, media_model_types,
    media_prediction_type, media_prediction_types, model_used_predicate,
    output_generated_predicate,
};

pub(super) fn register(routes: RoutesBuilder<MediaMcp>) -> RoutesBuilder<MediaMcp> {
    let models = || RoutePolicy::permission(MediaPermission::ModelsRead).expect("Media permission");
    let predictions =
        || RoutePolicy::permission(MediaPermission::PredictionsRead).expect("Media permission");
    routes
        .collection_resource::<ReadModels, _, _>(
            Some(ReadModels {
                filters: ModelFilters::default(),
            }),
            ResourceBuilder::new("Models")
                .reader(read_models)
                .policy(models())
                .cache(ReadCache::NoStore),
        )
        .template::<ReadModel, _, _>(
            ResourceBuilder::new("Model")
                .knowledge(super::knowledge::collection())
                .reader(read_model)
                .policy(models())
                .cache(ReadCache::NoStore),
        )
        .ontology_shaped::<ReadModel, ReadModelDescription, _, _>(
            ontology_shape(media_model_type(), vec![]).expect("Media model shape"),
            ResourceBuilder::new("Model description")
                .reader(read_model_description)
                .policy(models())
                .cache(ReadCache::NoStore),
        )
        .collection_resource::<ReadPredictions, _, _>(
            Some(ReadPredictions),
            ResourceBuilder::new("Your predictions")
                .reader(read_predictions)
                .policy(predictions())
                .cache(ReadCache::NoStore),
        )
        .template::<ReadPrediction, _, _>(
            ResourceBuilder::new("Prediction")
                .reader(read_prediction)
                .policy(predictions())
                .cache(ReadCache::NoStore),
        )
        .ontology_shaped::<ReadPrediction, ReadPredictionDescription, _, _>(
            ontology_shape(
                media_prediction_type(),
                vec![
                    ShapeProperty::new(
                        ShapePath::direct(model_used_predicate()),
                        media_model_type(),
                    ),
                    ShapeProperty::new(
                        ShapePath::direct(output_generated_predicate()),
                        artifact_type(),
                    ),
                ],
            )
            .expect("Media prediction shape"),
            ResourceBuilder::new("Prediction description")
                .reader(read_prediction_description)
                .policy(predictions())
                .cache(ReadCache::NoStore),
        )
        .template::<ReadResult, _, _>(
            ResourceBuilder::new("Generation result")
                .reader(read_result)
                .policy(predictions())
                .cache(ReadCache::NoStore),
        )
}

async fn read_models(
    domain: MediaMcp,
    read: ReadCollection<ReadModels>,
    context: RequestContext<RoleServer>,
) -> Result<Page<ModelCatalog>, McpError> {
    hub_identity(&context)?;
    domain
        .app
        .catalog
        .snapshot()
        .map_err(catalog_error)?
        .page(read.selection())
        .map_err(catalog_error)
}
async fn read_model(
    domain: MediaMcp,
    read: ReadModel,
    context: RequestContext<RoleServer>,
) -> Result<ModelSchema, McpError> {
    hub_identity(&context)?;
    domain
        .app
        .catalog
        .snapshot()
        .map_err(catalog_error)?
        .schema(&read.model)
        .map_err(catalog_error)
}
async fn read_model_description(
    domain: MediaMcp,
    read: ReadModelDescription,
    context: RequestContext<RoleServer>,
) -> Result<OntologyDescription, McpError> {
    let model = read.model;
    read_model(
        domain,
        ReadModel {
            model: model.clone(),
        },
        context,
    )
    .await?;
    Ok(OntologyDescription {
        id: MediaResource::Model(model)
            .to_uri()
            .map_err(|_| McpError::internal_error("invalid model address", None))?,
        types: media_model_types(),
        direct: Default::default(),
        reverse: Default::default(),
    })
}
async fn read_predictions(
    domain: MediaMcp,
    read: ReadCollection<ReadPredictions>,
    context: RequestContext<RoleServer>,
) -> Result<Page<PredictionCollection>, McpError> {
    let owner = identity::task_owner(&hub_identity(&context)?)?;
    domain
        .app
        .predictions
        .page(&owner, read.selection())
        .await
        .map_err(prediction_error)
}
async fn prediction_for(
    domain: &MediaMcp,
    prediction: &MediaPredictionId,
    context: &RequestContext<RoleServer>,
) -> Result<crate::predictions::Prediction, McpError> {
    let owner = identity::task_owner(&hub_identity(context)?)?;
    domain
        .app
        .predictions
        .prediction(&owner, prediction)
        .await
        .map_err(prediction_error)?
        .ok_or_else(missing)
}

fn readable_model(
    domain: &MediaMcp,
    model: &MediaModelId,
    context: &RequestContext<RoleServer>,
) -> Option<RelatedNode> {
    let id = MediaResource::Model(model.clone()).to_uri().ok()?;
    require(context, Target::Resource(id.as_str())).ok()?;
    domain.app.catalog.snapshot().ok()?.model(model)?;
    Some(RelatedNode {
        id,
        types: media_model_types(),
        referenced_by: vec![],
    })
}

async fn readable_artifacts(
    outputs: &[crate::contract::GeneratedArtifact],
    context: &RequestContext<RoleServer>,
) -> Vec<RelatedNode> {
    let Ok(client) = context.client() else {
        return vec![];
    };
    let mut observed = BTreeSet::new();
    let candidates = outputs
        .iter()
        .filter_map(|output| {
            let ArtifactResource::Artifact(artifact) =
                ArtifactResource::parse(output.artifact_uri.as_str()).ok()?
            else {
                return None;
            };
            observed
                .insert(artifact)
                .then_some((artifact, output.clone()))
        })
        .collect::<Vec<_>>();
    let mut reads = stream::iter(candidates.into_iter().map(move |(artifact, output)| {
        let client = client.clone();
        async move {
            let entry = client
                .read(ReadArtifact { artifact })
                .timeout(Duration::from_secs(3))
                .await
                .ok()?;
            let record = entry.artifact;
            if record.artifact_id != artifact
                || record.state != ArtifactState::Available
                || record.media_type.as_str() != output.media_type.as_str()
                || output.size.is_some_and(|size| {
                    record
                        .size
                        .as_ref()
                        .is_none_or(|actual| actual.bytes() != size)
                })
            {
                return None;
            }
            Some(RelatedNode {
                id: output.artifact_uri.clone(),
                types: vec![artifact_type()],
                referenced_by: vec![],
            })
        }
    }))
    .buffer_unordered(8);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut nodes = Vec::new();
    while let Ok(Some(node)) = tokio::time::timeout_at(deadline, reads.next()).await {
        if let Some(node) = node {
            nodes.push(node);
        }
    }
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes
}

async fn read_prediction_description(
    domain: MediaMcp,
    read: ReadPredictionDescription,
    context: RequestContext<RoleServer>,
) -> Result<OntologyDescription, McpError> {
    let found = prediction_for(&domain, &read.prediction, &context).await?;
    let summary = found.summary().map_err(store_error)?;
    let mut direct = BTreeMap::new();
    if let Some(model) = readable_model(&domain, &summary.model_id, &context) {
        direct.insert(model_used_predicate(), vec![model]);
    }
    if summary.status == PredictionStatus::Succeeded {
        let outputs = readable_artifacts(found.outputs(), &context).await;
        if !outputs.is_empty() {
            direct.insert(output_generated_predicate(), outputs);
        }
    }
    Ok(OntologyDescription {
        id: MediaResource::Prediction(read.prediction)
            .to_uri()
            .map_err(|_| McpError::internal_error("invalid prediction address", None))?,
        types: media_prediction_types(),
        direct,
        reverse: Default::default(),
    })
}
async fn read_prediction(
    domain: MediaMcp,
    read: ReadPrediction,
    context: RequestContext<RoleServer>,
) -> Result<PredictionView, McpError> {
    let found = prediction_for(&domain, &read.prediction, &context).await?;
    let prediction = found.summary().map_err(store_error)?;
    let result_uri = (prediction.status == PredictionStatus::Succeeded)
        .then_some(MediaResource::Result(read.prediction));
    Ok(PredictionView {
        prediction,
        result_uri,
    })
}
async fn read_result(
    domain: MediaMcp,
    read: ReadResult,
    context: RequestContext<RoleServer>,
) -> Result<GenerationResult, McpError> {
    let found = prediction_for(&domain, &read.prediction, &context).await?;
    let prediction = found.summary().map_err(store_error)?;
    if prediction.status != PredictionStatus::Succeeded {
        return Err(McpError::invalid_params(
            format!(
                "the run is {}, and only a succeeded run has a result",
                prediction.status
            ),
            None,
        ));
    }
    Ok(GenerationResult {
        format: GENERATION_FORMAT.into(),
        task_id: prediction.task_id,
        artifacts: found.outputs().to_vec(),
        prediction,
    })
}
fn missing() -> McpError {
    McpError::invalid_params("no such prediction", None)
}
