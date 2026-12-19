//! A native Task prepares one complete revision of the uniform model catalog.
use crate::{
    catalog::Catalog,
    contract::{IndexModelsJob, IndexModelsRequest, IndexModelsResult},
    mcp::knowledge::{MODEL_SCOPE, documents},
};
use veoveo_hub_sdk::{
    durable_tasks::{TaskContext, TaskStop, mcp_task_completion},
    hosting::task_result,
    knowledge::{SnapshotError, prepare_snapshot},
};
use veoveo_mcp_embedding::client::EmbeddingClient;
use veoveo_task::{TaskFailure, TaskTransition};
use veoveo_types::TaskTypeName;

pub(crate) const INDEX_MODELS: TaskTypeName = TaskTypeName::from_static("media.index_models");

fn failed(code: &str, message: &str) -> TaskTransition {
    TaskTransition::Failed(TaskFailure::new(code, message))
}

pub(crate) async fn prepare(ctx: TaskContext, catalog: &Catalog) -> anyhow::Result<TaskTransition> {
    match ctx.checkpoint().await {
        Ok(()) => {}
        Err(TaskStop::Cancelled) => return Ok(TaskTransition::Cancelled),
        Err(stop) => return Err(stop.into()),
    }
    let Ok(_preparing) = catalog.indexing.try_lock() else {
        return Ok(failed(
            "index_in_progress",
            "A model index preparation is already running. Check the catalog search again after it finishes.",
        ));
    };
    let request: IndexModelsJob = serde_json::from_value(ctx.task().request.clone())?;
    let snapshot = catalog.snapshot()?;
    if snapshot.digest() != &request.catalog_digest {
        return Ok(failed(
            "index_catalog_changed",
            "The catalog changed before preparation. Run index_models for the current catalog.",
        ));
    }
    let docs = match documents(&snapshot) {
        Ok(docs) => docs,
        Err(_) => {
            return Ok(failed(
                "index_invalid_catalog",
                "The catalog could not be represented as searchable models.",
            ));
        }
    };
    let client = match ctx.client() {
        Ok(client) => client,
        Err(_) => {
            return Ok(failed(
                "index_embedding_unavailable",
                "Embedding is unavailable for this Task. Check the current grant and run index_models again.",
            ));
        }
    };
    let previous = catalog.previous_index();
    let cancel = ctx.cancellation_token();
    let prepared = prepare_snapshot(
        &EmbeddingClient,
        &client,
        (*MODEL_SCOPE).clone(),
        docs,
        previous.as_deref(),
        &cancel,
        |progress| {
            let ctx = ctx.clone();
            async move {
                if ctx.checkpoint().await.is_err() {
                    return false;
                }
                let fraction = if progress.total == 0 {
                    1.0
                } else {
                    progress.completed as f64 / progress.total as f64
                };
                ctx.update(TaskTransition::Running {
                    message: format!(
                        "Prepared {} of {} models ({} reused).",
                        progress.completed, progress.total, progress.reused
                    ),
                    progress: fraction,
                })
                .await
                .is_ok()
            }
        },
    )
    .await;
    // Re-establish ownership and cancellation state after the final batch,
    // including failures while recording progress.
    match ctx.checkpoint().await {
        Ok(()) => {}
        Err(TaskStop::Cancelled) => return Ok(TaskTransition::Cancelled),
        Err(stop) => return Err(stop.into()),
    }
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(SnapshotError::Bound) => {
            return Ok(failed(
                "index_bound",
                "The complete catalog exceeds the model index bounds.",
            ));
        }
        Err(SnapshotError::Embedding(_)) => {
            return Ok(failed(
                "index_embedding_unavailable",
                "Embedding is unavailable or denied for this Task. Check its grant and run index_models again.",
            ));
        }
        Err(SnapshotError::Interrupted) => {
            return Ok(failed(
                "index_interrupted",
                "Preparation was interrupted before publishing a complete index.",
            ));
        }
        Err(_) => {
            return Ok(failed(
                "index_incompatible",
                "The catalog or Embedding response cannot form a complete compatible index. Run index_models again.",
            ));
        }
    };
    let result = IndexModelsResult {
        catalog_digest: request.catalog_digest.clone(),
        models: prepared.len(),
        embedding_model: prepared.model().cloned(),
    };
    let completion = mcp_task_completion(
        "Model index prepared.",
        task_result::<IndexModelsRequest>(&result)?,
    )?;
    if !catalog.install_index(&request.catalog_digest, prepared, &cancel) {
        return Ok(if cancel.is_cancelled() {
            TaskTransition::Cancelled
        } else {
            failed(
                "index_catalog_changed",
                "The catalog changed during preparation. Run index_models for the current catalog.",
            )
        });
    }
    Ok(completion)
}
