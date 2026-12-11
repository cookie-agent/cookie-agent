//! Composing the daemon: its catalog at startup and the hourly refresh.

use super::*;

#[tokio::test]
async fn empty_startup_uses_injected_offline_catalog_and_composes_before_frontend() {
    let temporary = tempfile::tempdir().unwrap();
    private_directory(temporary.path());
    let workspace = temporary.path().join("workspace");
    let cache_anchor = temporary.path().join("cache-anchor");
    let provider_store = temporary.path().join("provider-store");
    let data = temporary.path().join("data");
    write_empty_config(&workspace);
    private_directory(&cache_anchor);
    let fetches = Arc::new(AtomicUsize::new(0));
    let mut runtime = compose_isolated(
        &workspace,
        || {
            Ok(OfflineTransport {
                fetches: Arc::clone(&fetches),
                body: unsupported_catalog(),
            })
        },
        |transport| CatalogManager::in_directory(transport, &cache_anchor, "catalog"),
        || ProviderStore::open(&provider_store),
        || Ok(data),
    )
    .await
    .unwrap();
    // Startup itself never waits on the network.
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
    await_initial_catalog_refresh(&runtime).await;
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let snapshot = runtime.engine.runtime_snapshot().unwrap();
    assert!(snapshot.snapshot.models.is_empty());
    // The catalog's one provider and the built-in ChatGPT sign-in.
    assert_eq!(snapshot.snapshot.providers.len(), 2);
    assert!(
        snapshot
            .snapshot
            .providers
            .iter()
            .any(|provider| provider.id.as_str() == "chatgpt"
                && !provider.sign_in_methods.is_empty())
    );
    runtime.server.shutdown();
    runtime.stop_catalog_refresh().await;
    runtime.engine.shutdown().await;
}

#[tokio::test]
async fn leftover_schema_field_fails_before_catalog_or_provider_store_open() {
    let temporary = tempfile::tempdir().unwrap();
    private_directory(temporary.path());
    let workspace = temporary.path().join("workspace");
    write_empty_config(&workspace);
    std::fs::write(
        workspace.join(".cookie-agent/config.toml"),
        "schema_version = 10\n",
    )
    .unwrap();
    let fetches = Arc::new(AtomicUsize::new(0));
    let catalog_opens = Arc::new(AtomicUsize::new(0));
    let provider_opens = Arc::new(AtomicUsize::new(0));
    let catalog_anchor = temporary.path().to_owned();
    let provider_path = temporary.path().join("providers");
    let data_path = temporary.path().join("data");
    let result = compose_isolated(
        &workspace,
        || {
            Ok(OfflineTransport {
                fetches: Arc::clone(&fetches),
                body: unsupported_catalog(),
            })
        },
        {
            let catalog_opens = Arc::clone(&catalog_opens);
            move |transport| {
                catalog_opens.fetch_add(1, Ordering::SeqCst);
                CatalogManager::in_directory(transport, catalog_anchor, "catalog")
            }
        },
        {
            let provider_opens = Arc::clone(&provider_opens);
            move || {
                provider_opens.fetch_add(1, Ordering::SeqCst);
                ProviderStore::open(provider_path)
            }
        },
        || Ok(data_path),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(catalog_opens.load(Ordering::SeqCst), 0);
    assert_eq!(provider_opens.load(Ordering::SeqCst), 0);
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn hourly_catalog_refresh_skips_noops_publishes_fallback_once_and_cancels() {
    let temporary = tempfile::tempdir().unwrap();
    private_directory(temporary.path());
    let workspace = temporary.path().join("workspace");
    let cache_anchor = temporary.path().join("cache-anchor");
    write_empty_config(&workspace);
    private_directory(&cache_anchor);
    let fetches = Arc::new(AtomicUsize::new(0));
    let steps = Arc::new(Mutex::new(VecDeque::from([
        CatalogStep::Body(unsupported_catalog()),
        CatalogStep::NotModified,
        CatalogStep::Fail,
        CatalogStep::NotModified,
        CatalogStep::NotModified,
    ])));
    let mut runtime = compose_isolated(
        &workspace,
        || {
            Ok(ScriptedTransport {
                fetches: Arc::clone(&fetches),
                steps: Arc::clone(&steps),
            })
        },
        |transport| CatalogManager::in_directory(transport, &cache_anchor, "catalog"),
        || ProviderStore::open(temporary.path().join("providers")),
        || Ok(temporary.path().join("data")),
    )
    .await
    .unwrap();
    let mut changes = runtime.engine.subscribe_runtime_changes();
    // The first refresh runs right after startup, replacing the bundled catalog.
    await_initial_catalog_refresh(&runtime).await;
    catalog_refresh_settled().await;
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let changed = changes.recv().await.unwrap();
    assert_eq!(
        changed.reasons,
        vec![cookie_agent_protocol::RuntimeChangeReason::CatalogRefreshed]
    );

    tokio::time::advance(CATALOG_REFRESH_INTERVAL).await;
    catalog_refresh_settled().await;
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));

    tokio::time::advance(CATALOG_REFRESH_INTERVAL).await;
    tokio::task::yield_now().await;
    let changed = changes.recv().await.unwrap();
    assert_eq!(
        changed.reasons,
        vec![cookie_agent_protocol::RuntimeChangeReason::CatalogFallback]
    );
    catalog_refresh_settled().await;

    tokio::time::advance(CATALOG_REFRESH_INTERVAL).await;
    tokio::task::yield_now().await;
    let changed = changes.recv().await.unwrap();
    assert_eq!(
        changed.reasons,
        vec![cookie_agent_protocol::RuntimeChangeReason::CatalogRefreshed]
    );
    catalog_refresh_settled().await;

    tokio::time::advance(CATALOG_REFRESH_INTERVAL).await;
    catalog_refresh_settled().await;
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    let before_shutdown = fetches.load(Ordering::SeqCst);
    runtime.stop_catalog_refresh().await;
    tokio::time::advance(CATALOG_REFRESH_INTERVAL).await;
    tokio::task::yield_now().await;
    assert_eq!(fetches.load(Ordering::SeqCst), before_shutdown);
    runtime.server.shutdown();
    runtime.engine.shutdown().await;
}

/// Holds the daemon's startup refresh on the wire until both manual callers
/// are waiting for it, then provides an identical 200 and a transport error.
#[derive(Default)]
struct CatalogGate {
    fetches: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    exited: tokio::sync::Notify,
}

struct GatedCatalog(Arc<CatalogGate>);

struct NotifyOnDrop<'a>(&'a tokio::sync::Notify);

impl Drop for NotifyOnDrop<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl CatalogTransport for GatedCatalog {
    fn fetch(&self, _: Option<String>) -> cookie_agent_models::catalog::CatalogTransportFuture<'_> {
        Box::pin(async move {
            use cookie_agent_models::catalog::{CatalogTransportError, CatalogTransportResponse};

            let check = self.0.fetches.fetch_add(1, Ordering::SeqCst);
            if check == 0 {
                let _exited = NotifyOnDrop(&self.0.exited);
                self.0.entered.notify_one();
                self.0.release.notified().await;
            }
            if check < 2 {
                Ok(CatalogTransportResponse::from_bytes(
                    200,
                    unsupported_catalog().as_ref().clone(),
                ))
            } else {
                Err(CatalogTransportError::RequestFailed)
            }
        })
    }
}

async fn compose_with_blocked_startup_catalog(root: &Path, gate: &Arc<CatalogGate>) -> Runtime {
    private_directory(root);
    let workspace = root.join("workspace");
    let cache_anchor = root.join("cache-anchor");
    write_empty_config(&workspace);
    private_directory(&cache_anchor);
    let runtime = compose_isolated(
        &workspace,
        || Ok(GatedCatalog(Arc::clone(gate))),
        |transport| CatalogManager::in_directory(transport, &cache_anchor, "catalog"),
        || ProviderStore::open(root.join("providers")),
        || Ok(root.join("data")),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(30), gate.entered.notified())
        .await
        .expect("scheduled startup refresh to reach the fake catalog");
    runtime
}

#[tokio::test]
async fn manual_and_scheduled_catalog_refresh_share_the_in_flight_check() {
    use cookie_agent_protocol::CatalogRefreshOutcome::{Changed, Skipped, Unavailable, Unchanged};

    let temporary = tempfile::tempdir().unwrap();
    let gate = Arc::new(CatalogGate::default());
    let mut runtime = compose_with_blocked_startup_catalog(temporary.path(), &gate).await;
    let mut changes = runtime.engine.subscribe_runtime_changes();
    let engine = runtime.engine.clone();
    let mut first = std::pin::pin!(engine.refresh_model_catalog());
    let mut second = std::pin::pin!(engine.refresh_model_catalog());
    tokio::select! {
        biased;
        result = &mut first => panic!("refresh returned before the response: {result:?}"),
        result = &mut second => panic!("refresh returned before the response: {result:?}"),
        () = std::future::ready(()) => {}
    }
    gate.release.notify_one();
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first, second);
    assert_eq!(first.models_dev, Changed);
    assert_eq!(first.chatgpt, Skipped);
    assert_eq!(gate.fetches.load(Ordering::SeqCst), 1);
    let changed = changes.try_recv().unwrap();
    assert_eq!(
        changed.reasons,
        vec![cookie_agent_protocol::RuntimeChangeReason::CatalogRefreshed]
    );

    let catalog_revision = engine.current_runtime().models.catalog().revision.clone();
    assert_eq!(engine.refresh_model_catalog().await.models_dev, Unchanged);
    assert_eq!(gate.fetches.load(Ordering::SeqCst), 2);
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));

    let failed = engine.refresh_model_catalog().await;
    assert_eq!(failed.models_dev, Unavailable);
    assert_eq!(failed.chatgpt, Skipped);
    assert_eq!(gate.fetches.load(Ordering::SeqCst), 3);
    assert_eq!(
        engine.current_runtime().models.catalog().revision,
        catalog_revision
    );
    let fallback = changes.try_recv().unwrap();
    assert_eq!(
        fallback.reasons,
        vec![cookie_agent_protocol::RuntimeChangeReason::CatalogFallback]
    );
    runtime.stop_catalog_refresh().await;
    runtime.server.shutdown();
    engine.shutdown().await;
}

#[tokio::test]
async fn catalog_refresh_shutdown_cancels_the_shared_fetch_and_does_not_publish() {
    use cookie_agent_protocol::CatalogRefreshOutcome::Unavailable;

    let temporary = tempfile::tempdir().unwrap();
    let gate = Arc::new(CatalogGate::default());
    let mut runtime = compose_with_blocked_startup_catalog(temporary.path(), &gate).await;
    let mut changes = runtime.engine.subscribe_runtime_changes();
    let engine = runtime.engine.clone();
    let mut manual = std::pin::pin!(engine.refresh_model_catalog());
    tokio::select! {
        biased;
        result = &mut manual => panic!("refresh returned before shutdown: {result:?}"),
        () = std::future::ready(()) => {}
    }
    tokio::time::timeout(Duration::from_secs(30), runtime.stop_catalog_refresh())
        .await
        .expect("shutdown to cancel the gated fetch without a response");
    tokio::time::timeout(Duration::from_secs(1), gate.exited.notified())
        .await
        .expect("the gated fetch future to have been dropped");
    assert_eq!(manual.await.models_dev, Unavailable);
    assert_eq!(engine.refresh_model_catalog().await.models_dev, Unavailable);
    assert_eq!(gate.fetches.load(Ordering::SeqCst), 1);
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    runtime.server.shutdown();
    engine.shutdown().await;
}
