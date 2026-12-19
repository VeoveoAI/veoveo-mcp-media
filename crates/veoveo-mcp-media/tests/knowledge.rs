//! Explicit native catalog preparation and read-only search on the SDK mesh.
mod support;
use serde_json::{Value, json};
use std::{sync::atomic::Ordering, time::Duration};
use support::{Harness, harness, harness_granting, within};
use veoveo_mcp_media::{
    contract::{MediaModelId, MediaPermission},
    provider::wire::ModelEntry,
};

fn models(count: usize, preferred: &str) -> Vec<ModelEntry> {
    (0..count)
        .map(|index| ModelEntry {
            model_id: MediaModelId::parse(format!("fixture/model-{index:04}")).unwrap(),
            name: format!("Model {index}"),
            model_type: "image".into(),
            description: if index == count - 1 {
                preferred.to_owned()
            } else {
                "ordinary model".into()
            },
            base_price: None,
            formula: None,
            api_schema: None,
        })
        .collect()
}
async fn start(harness: &Harness) -> String {
    let result = harness
        .mesh
        .start_task("media", "index_models", json!({}))
        .await;
    result["result"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"))
        .to_owned()
}
async fn terminal(harness: &Harness, task: &str) -> Value {
    harness
        .until(task, |view| {
            matches!(
                view["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            )
        })
        .await
}
async fn search(harness: &Harness, text: &str) -> Value {
    harness.mesh.call("media","search_knowledge",json!({"parts":[{"type":"text","text":text}],"types":["https://veoveo.ai/vocab/MediaModel"],"limit":1})).await
}
fn calls(harness: &Harness) -> usize {
    harness.embedding_calls.load(Ordering::SeqCst)
}
fn cold(answer: &Value) {
    assert!(answer.to_string().contains("index_models"), "{answer}");
}

#[tokio::test]
async fn large_catalog_requires_explicit_index_and_warm_search_embeds_only_the_query() {
    within(async {
        let harness = harness(true).await;
        let snapshot = harness
            .catalog
            .install(models(513, "unique search target"))
            .unwrap();
        cold(&search(&harness, "unique").await);
        assert_eq!(calls(&harness), 0);
        let listed = harness
            .mesh
            .call("media", "models", json!({"filters":{"query":"unique"}}))
            .await;
        assert_eq!(
            listed["result"]["structuredContent"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(calls(&harness), 0, "ordinary filter does no indexing");
        let task = start(&harness).await;
        let prepared = terminal(&harness, &task).await;
        assert_eq!(prepared["status"], "completed", "{prepared}");
        let result = &prepared["result"]["structuredContent"];
        assert_eq!(result["models"], 513);
        assert_eq!(result["catalogDigest"], snapshot.digest().as_str());
        assert_eq!(calls(&harness), 65);
        let hits = search(&harness, "unique").await;
        assert_eq!(
            hits["result"]["structuredContent"]["hits"][0]["uri"],
            "media://model/fixture/model-0512",
            "{hits}"
        );
        assert_eq!(
            hits["result"]["structuredContent"]["hits"][0]["types"],
            json!([
                "http://www.w3.org/ns/prov#Entity",
                "https://veoveo.ai/vocab/MediaModel"
            ])
        );
        assert_eq!(calls(&harness), 66);

        // Refreshing identical native bytes keeps the existing index usable.
        harness
            .catalog
            .install(models(513, "unique search target"))
            .unwrap();
        let same = search(&harness, "unique").await;
        assert_eq!(
            same["result"]["structuredContent"]["hits"][0]["uri"],
            "media://model/fixture/model-0512"
        );
        assert_eq!(calls(&harness), 67);

        harness
            .catalog
            .install(models(513, "another searchable term"))
            .unwrap();
        cold(&search(&harness, "another").await);
        assert_eq!(calls(&harness), 67);
        let task = start(&harness).await;
        let refreshed = terminal(&harness, &task).await;
        assert_eq!(refreshed["status"], "completed", "{refreshed}");
        assert_eq!(
            calls(&harness),
            69,
            "fresh model probe and one changed document"
        );
        let hits = search(&harness, "another").await;
        assert_eq!(
            hits["result"]["structuredContent"]["hits"][0]["uri"],
            "media://model/fixture/model-0512"
        );
        assert_eq!(calls(&harness), 70);
        assert_eq!(harness.fake().submissions(), 0);
    })
    .await;
}

#[tokio::test]
async fn preparation_observes_cancellation_and_concurrent_work_leaves_no_partial_index() {
    within(async {
        let harness = harness(true).await;
        harness.catalog.install(models(17, "target")).unwrap();
        harness.embedding_gate.hold_next();
        let first = start(&harness).await;
        tokio::time::timeout(Duration::from_secs(20), harness.embedding_gate.entered())
            .await
            .unwrap();
        assert_eq!(calls(&harness), 1);
        let second = start(&harness).await;
        let running = terminal(&harness, &second).await;
        assert_eq!(running["status"], "failed", "{running}");
        assert!(running.to_string().contains("already running"), "{running}");
        cold(&search(&harness, "target").await);
        let cancelled = harness.mesh.cancel_task("media", &first).await;
        assert!(cancelled["error"].is_null(), "{cancelled}");
        harness.embedding_gate.release();
        let outcome = terminal(&harness, &first).await;
        assert_eq!(outcome["status"], "cancelled", "{outcome}");
        assert_eq!(calls(&harness), 1);
        cold(&search(&harness, "target").await);
        assert_eq!(calls(&harness), 1, "failed preparation published no index");
        assert_eq!(harness.fake().submissions(), 0);
    })
    .await;
}

#[tokio::test]
async fn indexing_needs_native_media_admission_and_delegated_embedding_permission() {
    within(async {
        let harness = harness_granting(true, vec![MediaPermission::ModelsRead.name()]).await;
        let task = start(&harness).await;
        let outcome = terminal(&harness, &task).await;
        assert_eq!(outcome["status"], "failed", "{outcome}");
        assert!(outcome.to_string().contains("Embedding"), "{outcome}");
        cold(&search(&harness, "anything").await);
        assert_eq!(calls(&harness), 0);
        let other = harness_granting(true, vec![]).await;
        let denied = other
            .mesh
            .start_task("media", "index_models", json!({}))
            .await;
        assert!(denied["error"].is_object(), "{denied}");
        assert_eq!(calls(&other), 0);
    })
    .await;
}
