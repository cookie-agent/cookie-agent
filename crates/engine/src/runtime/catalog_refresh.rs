//! Manual and scheduled checks share the same in-flight work. Fetching does
//! not take the runtime mutation lock; each source publishes independently
//! through its normal runtime publication path.

use std::sync::{
    Arc, Mutex, OnceLock, PoisonError,
    atomic::{AtomicBool, Ordering},
};

use cookie_agent_models::catalog::{
    CatalogError, CatalogManager, CatalogSnapshot, CatalogSource, CatalogTransport,
};
use cookie_agent_protocol::{CatalogRefreshOutcome, CatalogRefreshResult};
use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Engine, on_blocking_pool};

type ModelsDevRefresh =
    dyn Fn() -> BoxFuture<'static, Result<CatalogSnapshot, CatalogError>> + Send + Sync;

#[derive(Default)]
pub(super) struct CatalogRefresh {
    models_dev: OnceLock<Box<ModelsDevRefresh>>,
    in_flight: Mutex<Option<watch::Receiver<Option<CatalogRefreshResult>>>>,
    pub(super) shutdown: CancellationToken,
    /// A check ended since the janitor last looked. Reading and compiling a
    /// catalog frees tens of megabytes at once, also when agents never pause.
    pub(super) freed_memory: AtomicBool,
}

const INTERRUPTED: CatalogRefreshResult = CatalogRefreshResult {
    models_dev: CatalogRefreshOutcome::Unavailable,
    chatgpt: CatalogRefreshOutcome::Unavailable,
};

impl Engine {
    /// The daemon cancels this token to stop scheduled and manual refreshes
    /// together. Dropping an individual request does not cancel the flight.
    #[must_use]
    pub fn catalog_refresh_shutdown_token(&self) -> CancellationToken {
        self.inner.catalog_refresh.shutdown.clone()
    }

    /// Stops new catalog checks, cancels pending I/O, and waits for any
    /// publication which already started.
    pub async fn stop_model_catalog_refresh(&self) {
        let refresh = &self.inner.catalog_refresh;
        refresh.shutdown.cancel();
        let in_flight = refresh
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(mut result) = in_flight {
            let _ = result.wait_for(Option::is_some).await;
        }
    }

    /// Installs the models.dev manager used to load the startup catalog, so
    /// refreshes reuse its cache and transport. Call once, before serving.
    pub fn set_catalog_manager<T: CatalogTransport + 'static>(&self, manager: CatalogManager<T>) {
        let manager = Arc::new(manager);
        assert!(
            self.inner
                .catalog_refresh
                .models_dev
                .set(Box::new(move || {
                    let manager = Arc::clone(&manager);
                    Box::pin(async move { manager.refresh().await })
                }))
                .is_ok(),
            "catalog manager is already configured"
        );
    }

    /// Checks models.dev and the signed-in ChatGPT plan's model list now.
    /// Overlapping callers receive the same outcomes; a cancelled waiter
    /// does not stop work which another caller may be waiting for.
    pub async fn refresh_model_catalog(&self) -> CatalogRefreshResult {
        let refresh = &self.inner.catalog_refresh;
        let mut result = {
            let mut in_flight = refresh
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if refresh.shutdown.is_cancelled() {
                return INTERRUPTED;
            }
            if let Some(result) = in_flight
                .as_ref()
                .filter(|result| result.has_changed().is_ok() && result.borrow().is_none())
            {
                result.clone()
            } else {
                let (send, result) = watch::channel(None);
                *in_flight = Some(result.clone());
                let engine = self.clone();
                tokio::spawn(async move {
                    let (models_dev, chatgpt) = tokio::join!(
                        engine.refresh_models_dev(),
                        engine.refresh_chatgpt_models_outcome()
                    );
                    engine
                        .inner
                        .catalog_refresh
                        .freed_memory
                        .store(true, Ordering::Relaxed);
                    send.send_replace(Some(CatalogRefreshResult {
                        models_dev,
                        chatgpt,
                    }));
                });
                result
            }
        };
        result
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|result| *result)
            .unwrap_or(INTERRUPTED)
    }

    async fn refresh_models_dev(&self) -> CatalogRefreshOutcome {
        use CatalogRefreshOutcome::{Changed, Unavailable, Unchanged};

        let Some(refresh) = self.inner.catalog_refresh.models_dev.get() else {
            return Unavailable;
        };
        let Some(Ok(catalog)) = self
            .inner
            .catalog_refresh
            .shutdown
            .run_until_cancelled(refresh())
            .await
        else {
            return Unavailable;
        };
        let failed = catalog.source != CatalogSource::Network;
        let current = self.current_runtime();
        let current = current.models.catalog();
        let changed = current.revision != catalog.revision;
        // A network failure can mark the last-good catalog stale, but must
        // not replace it if the disk cache is older or has since been lost.
        if failed && changed {
            return Unavailable;
        }
        // Only a revision or availability change is worth recompiling every
        // model. A 304 or an identical body only publishes if it restores
        // availability.
        if changed || current.state.availability != catalog.state.availability {
            let engine = self.clone();
            if on_blocking_pool(move || engine.refresh_catalog(Arc::new(catalog)))
                .await
                .is_err()
            {
                return Unavailable;
            }
        }
        if failed {
            Unavailable
        } else if changed {
            Changed
        } else {
            Unchanged
        }
    }
}
