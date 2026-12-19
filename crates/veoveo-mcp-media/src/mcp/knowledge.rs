//! Search the native admitted registry snapshot without another provider call.
use super::{MediaMcp, errors::catalog_error};
use crate::{
    catalog::Snapshot,
    contract::{MediaResource, media_model_types},
};
use rmcp::ErrorData;
use sha2::{Digest as _, Sha384};
use std::sync::LazyLock;
use veoveo_hub_sdk::{
    hosting::{ClientContext, ToolError},
    knowledge::{
        KnowledgeCollection, KnowledgeHit, KnowledgeQuery, KnowledgeSearch, KnowledgeTypes,
        SearchContext, SnapshotDocument, SnapshotError, Snippet, rank_prepared,
    },
};
use veoveo_mcp_embedding::client::EmbeddingClient;
use veoveo_types::ResourceAddress as _;
use veoveo_types::Sha384Digest;

pub(super) fn collection() -> KnowledgeCollection {
    KnowledgeCollection::parse("media.models").expect("Media model collection")
}
fn model_types() -> KnowledgeTypes {
    KnowledgeTypes::new(media_model_types()).expect("Media model classes")
}

pub(crate) fn documents(snapshot: &Snapshot) -> Result<Vec<SnapshotDocument>, ToolError> {
    snapshot
        .models()
        .map(|model| {
            Ok(SnapshotDocument {
                hit: KnowledgeHit {
                    uri: MediaResource::Model(model.model_id.clone())
                        .to_uri()
                        .map_err(|_| ErrorData::internal_error("invalid model address", None))?,
                    collection: collection(),
                    types: model_types(),
                    title: if model.name.trim().is_empty() {
                        model.model_id.as_str().to_owned()
                    } else {
                        model.name.clone()
                    },
                    snippet: Snippet::new(model.description.clone()),
                    modified_at: None,
                },
                text: format!(
                    "{}\n{}\n{}\n{}",
                    model.model_id, model.name, model.model_type, model.description
                ),
            })
        })
        .collect()
}

/// This catalog is uniform under the native ModelsRead permission. The
/// scope is stable across refreshes; the existing catalog digest pins content.
pub(crate) static MODEL_SCOPE: LazyLock<Sha384Digest> = LazyLock::new(|| {
    Sha384Digest::from_bytes(Sha384::digest(b"media.models under media.models.read").into())
});

pub(super) struct Models;
impl KnowledgeSearch<MediaMcp> for Models {
    async fn search(
        &self,
        context: SearchContext<MediaMcp>,
        query: KnowledgeQuery,
    ) -> Result<Vec<KnowledgeHit>, ToolError> {
        if !query.searches(&collection()) || !query.types.matches(&model_types()) {
            return Ok(vec![]);
        }
        let catalog = &context.domain.app.catalog;
        let (snapshot, prepared) = catalog.searchable().map_err(catalog_error)?;
        if snapshot.is_empty() {
            return Ok(vec![]);
        }
        let prepared=prepared.ok_or_else(||ToolError::Rejected("model search index is unavailable. Run index_models as a Task for the current catalog.".into()))?;
        let docs = documents(&snapshot)?;
        let result=rank_prepared(&EmbeddingClient,&context.request.client()?,&query,&MODEL_SCOPE,docs,&prepared).await.map_err(|error|{
            match error{
                SnapshotError::Incompatible|SnapshotError::StaleIndex|SnapshotError::Scope=>ToolError::Rejected("model search index no longer matches the catalog or Embedding checkpoint. Run index_models.".into()),
                _=>ToolError::Rejected(error.to_string()),
            }
        })?;
        if snapshot.digest() != catalog.snapshot().map_err(catalog_error)?.digest() {
            return Err(ToolError::Rejected(
                "model catalog changed during search. Run index_models.".into(),
            ));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{contract::MediaModelId, provider::wire::ModelEntry};

    #[test]
    fn snapshot_documents_keep_native_identity_and_only_searchable_fields() {
        let model = ModelEntry {
            model_id: MediaModelId::parse("example/model/variant").unwrap(),
            name: String::new(),
            model_type: "image".into(),
            description: "An example model".into(),
            base_price: Some(1.0),
            formula: Some("private formula".into()),
            api_schema: Some(serde_json::json!({"privateSchema": "never embed"})),
        };
        let snapshot = Snapshot::new(vec![model], chrono::Utc::now()).unwrap();
        let docs = documents(&snapshot).unwrap();
        assert_eq!(docs.len(), 1);
        let doc = &docs[0];
        assert_eq!(doc.hit.uri.as_str(), "media://model/example/model/variant");
        assert_eq!(doc.hit.title, "example/model/variant");
        assert_eq!(doc.hit.types, model_types());
        assert_eq!(doc.hit.collection, collection());
        assert!(!doc.text.contains("private formula"));
        assert!(!doc.text.contains("never embed"));
        assert!(doc.text.contains("An example model"));
    }
}
