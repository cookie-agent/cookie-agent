use cookie_agent_models::catalog::{
    CatalogManager, CatalogTransport, CatalogTransportFuture, CatalogTransportResponse,
};
use cookie_agent_protocol::{CatalogRefreshOutcome, RuntimeChangeReason};

use super::*;

struct SampleCatalog;

impl CatalogTransport for SampleCatalog {
    fn fetch(&self, etag: Option<String>) -> CatalogTransportFuture<'_> {
        Box::pin(async move {
            if etag.as_deref() == Some("\"sample\"") {
                return Ok(CatalogTransportResponse::not_modified());
            }
            let mut response = CatalogTransportResponse::from_bytes(
                200,
                include_bytes!(
                    "../../../models/tests/fixtures/models-dev-live-sample-2026-09-28.json"
                )
                .to_vec(),
            );
            response.etag = Some("\"sample\"".into());
            Ok(response)
        })
    }
}

#[tokio::test]
async fn manual_catalog_refresh_reaches_another_connected_client_without_a_restart() {
    let harness = harness();
    harness
        .engine
        .set_catalog_manager(CatalogManager::in_directory(
            SampleCatalog,
            harness._directory.path(),
            "catalog-cache",
        ));
    let observer = Arc::clone(&harness.server).connect_in_process();
    let mut deliveries = observer.subscribe_deliveries().expect("listen");
    observer.handshake().await.expect("observer handshake");
    let requester = Arc::clone(&harness.server).connect_in_process();
    requester.handshake().await.expect("requester handshake");

    let old_revision = harness
        .engine
        .current_runtime()
        .result
        .snapshot
        .revision
        .clone();
    let result = requester
        .refresh_model_catalog()
        .await
        .expect("manual refresh");
    assert_eq!(result.models_dev, CatalogRefreshOutcome::Changed);
    assert_eq!(result.chatgpt, CatalogRefreshOutcome::Skipped);
    let updated = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let ClientDelivery::RuntimeChanged(change) = deliveries.recv().await.expect("stream")
                && change
                    .reasons
                    .contains(&RuntimeChangeReason::CatalogRefreshed)
            {
                break change;
            }
        }
    })
    .await
    .expect("catalog notification on other client");
    assert_eq!(updated.previous_revision, Some(old_revision));
    assert!(
        updated
            .snapshot
            .providers
            .iter()
            .any(|p| p.id.as_str() == "anthropic")
    );

    // The observer can refresh too: the source confirms the cached body,
    // so the caller gets an outcome without another runtime publication.
    let again = observer
        .refresh_model_catalog()
        .await
        .expect("check unchanged");
    assert_eq!(again.models_dev, CatalogRefreshOutcome::Unchanged);
    assert_eq!(
        harness.engine.current_runtime().result.snapshot.revision,
        updated.snapshot.revision
    );
    requester.shutdown();
    observer.shutdown();
    harness.server.shutdown();
    harness.engine.shutdown().await;
}
