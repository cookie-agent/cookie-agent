use tokio::sync::oneshot;

use super::*;
use crate::runtime::tests::support::{FakeRuntimeTemplate, custom_fixture, private_tempdir};

/// Only the first start waits; a second getting through is observable.
struct Held {
    inner: Arc<FakeRuntimeTemplate>,
    first: Mutex<Option<oneshot::Receiver<Result<(), StartError>>>>,
}

impl Held {
    fn new(
        inner: Arc<FakeRuntimeTemplate>,
    ) -> (Arc<Self>, oneshot::Sender<Result<(), StartError>>) {
        let (release, first) = oneshot::channel();
        (
            Arc::new(Self {
                inner,
                first: Mutex::new(Some(first)),
            }),
            release,
        )
    }
}

#[async_trait]
impl RuntimeTemplate for Held {
    fn runtime_id(&self) -> &str {
        self.inner.runtime_id()
    }

    async fn capabilities(&self) -> Result<Vec<RuntimeCapabilityInfo>, String> {
        self.inner.capabilities().await
    }

    fn listing(&self) -> RuntimeListingState {
        self.inner.listing()
    }

    async fn start(
        &self,
        capability: &CapabilityName,
        workspace: Option<&Path>,
    ) -> Result<StartedRuntime, StartError> {
        let first = self.first.lock().unwrap().take();
        if let Some(first) = first {
            first.await.unwrap()?;
        }
        self.inner.start(capability, workspace).await
    }
}

fn fake(id: &'static str, home: &Path) -> Arc<FakeRuntimeTemplate> {
    FakeRuntimeTemplate::with_home(id, home, Arc::new(|_| vec![]))
}

/// Compare overlapping opens with the same requests made one at a time.
async fn open_pair(
    home: &Path,
    a: &Path,
    b: &Path,
    overlap: bool,
) -> (bool, usize, Vec<RuntimeInstanceSummary>) {
    let (fixture, _) = custom_fixture();
    let registry = &fixture.engine.inner.runtimes;
    let inner = fake("shared", home);
    let (held, release) = Held::new(inner.clone());
    registry.register_template(held).unwrap();
    let mut first =
        std::pin::pin!(registry.ensure("shared", None, Some(a), Some(SessionId::new_v7())));
    let mut second = std::pin::pin!(registry.ensure(
        "shared",
        Some("coding"),
        Some(b),
        Some(SessionId::new_v7())
    ));
    assert!(futures_util::poll!(first.as_mut()).is_pending());
    if overlap {
        assert!(futures_util::poll!(second.as_mut()).is_pending());
    }
    release.send(Ok(())).unwrap();
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    for (path, expected) in [(a, &first), (b, &second)] {
        let again = registry
            .ensure("shared", None, Some(path), None)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&again, expected));
    }
    let slots = registry
        .instances()
        .into_iter()
        .filter(|slot| slot.runtime_id == "shared")
        .collect();
    fixture.engine.shutdown().await;
    (
        Arc::ptr_eq(&first, &second),
        inner.starts.load(Ordering::SeqCst),
        slots,
    )
}

#[tokio::test]
async fn overlapping_shared_opens_match_serial_opens_including_aliases() {
    let home = private_tempdir();
    let root = crate::WorkspaceContext::new(home.path()).unwrap();
    let root = root.root();
    let alias = Path::new("~");
    let other = private_tempdir();
    // An unknown second spelling still needs the runtime to resolve it.
    for (a, b, same, starts) in [
        (root, root, true, 1),
        (alias, alias, true, 1),
        (alias, root, true, 1),
        (root, alias, true, 2),
        (root, other.path(), false, 2),
    ] {
        let serial = open_pair(root, a, b, false).await;
        let concurrent = open_pair(root, a, b, true).await;
        assert_eq!(concurrent, serial);
        assert_eq!((concurrent.0, concurrent.1), (same, starts));
        assert_eq!(concurrent.2.len(), if same { 1 } else { 2 });
    }
}

#[tokio::test]
async fn an_unrelated_template_opens_while_one_is_stalled() {
    let (fixture, _) = custom_fixture();
    let registry = &fixture.engine.inner.runtimes;
    let home = private_tempdir();
    let (held, release) = Held::new(fake("slow", home.path()));
    registry.register_template(held).unwrap();
    registry
        .register_template(fake("fast", home.path()))
        .unwrap();
    let open = |id| registry.ensure(id, None, Some(home.path()), None);
    let mut slow = std::pin::pin!(open("slow"));
    assert!(futures_util::poll!(slow.as_mut()).is_pending());
    // The fake has no other await points: fast must finish in one poll.
    assert!(matches!(
        futures_util::poll!(Box::pin(open("fast"))),
        std::task::Poll::Ready(Ok(_))
    ));
    release.send(Ok(())).unwrap();
    slow.await.unwrap();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_failed_start_reports_its_error_before_a_queued_retry() {
    let (fixture, _) = custom_fixture();
    let registry = &fixture.engine.inner.runtimes;
    let home = private_tempdir();
    let workspace = Some(home.path());
    let (held, release) = Held::new(fake("retry", home.path()));
    registry.register_template(held).unwrap();
    let mut failures = registry.subscribe_failures();
    let mut first =
        std::pin::pin!(registry.open("retry", Some("coding"), workspace, None, Record::Always));
    let mut retry = std::pin::pin!(registry.ensure("retry", None, workspace, None));
    assert!(futures_util::poll!(first.as_mut()).is_pending());
    assert!(futures_util::poll!(retry.as_mut()).is_pending());
    release
        .send(Err(StartError::Open("not available".into())))
        .unwrap();
    let error = first.await.err().unwrap().to_string();
    assert!(error.contains("not available"));
    let failure = failures.try_recv().unwrap();
    assert!(error.contains(&failure.reason));
    let ready = retry.await.unwrap();
    assert!(matches!(
        registry.slot(&ready.key()),
        Some(InstanceSlot::Ready(_))
    ));
    assert!(failures.try_recv().is_err());
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn stopping_a_template_also_fences_opens_queued_before_the_stop() {
    for action in ["idle", "disconnect", "shutdown"] {
        let (fixture, _) = custom_fixture();
        let registry = &fixture.engine.inner.runtimes;
        let home = private_tempdir();
        let inner = fake("slow", home.path());
        let (held, release) = Held::new(inner.clone());
        registry.register_template(held).unwrap();
        let open = || registry.ensure("slow", None, Some(home.path()), None);
        let mut first = std::pin::pin!(open());
        let mut queued = std::pin::pin!(open());
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        assert!(futures_util::poll!(queued.as_mut()).is_pending());
        match action {
            "idle" => drop(registry.stop_owner("slow", None)),
            "disconnect" => drop(registry.disconnect("slow").unwrap()),
            _ => fixture.engine.shutdown().await,
        }
        release.send(Ok(())).unwrap();
        assert!(first.await.is_err());
        assert!(queued.await.is_err(), "{action}");
        assert!(
            registry
                .instances()
                .iter()
                .all(|slot| slot.runtime_id != "slow")
        );
        assert_eq!(inner.starts.load(Ordering::SeqCst), 1);
        if action != "shutdown" {
            assert!(registry.is_parked("slow"));
            open().await.unwrap();
            assert!(!registry.is_parked("slow"));
            fixture.engine.shutdown().await;
        }
    }
}

/// Like PerSessionTemplate, only the owned templates are started.
struct Split(BTreeMap<SessionId, Arc<dyn RuntimeTemplate>>);

#[async_trait]
impl RuntimeTemplate for Split {
    fn runtime_id(&self) -> &str {
        "split"
    }

    fn per_session(&self) -> bool {
        true
    }

    fn owned(&self, owner: SessionId) -> Option<Arc<dyn RuntimeTemplate>> {
        self.0.get(&owner).cloned()
    }

    async fn capabilities(&self) -> Result<Vec<RuntimeCapabilityInfo>, String> {
        unreachable!()
    }

    fn listing(&self) -> RuntimeListingState {
        RuntimeListingState::default()
    }

    async fn start(
        &self,
        _: &CapabilityName,
        _: Option<&Path>,
    ) -> Result<StartedRuntime, StartError> {
        unreachable!()
    }
}

#[tokio::test]
async fn session_templates_start_and_stop_independently_by_root() {
    let (fixture, _) = custom_fixture();
    let registry = &fixture.engine.inner.runtimes;
    let home = private_tempdir();
    let (a, b) = (SessionId::new_v7(), SessionId::new_v7());
    let (held, release) = Held::new(fake("split", home.path()));
    let mut owners = BTreeMap::<_, Arc<dyn RuntimeTemplate>>::new();
    owners.insert(a, held);
    owners.insert(b, fake("split", home.path()));
    registry.register_template(Arc::new(Split(owners))).unwrap();
    let open = |owner| registry.ensure("split", None, Some(home.path()), owner);
    assert!(open(None).await.is_err());
    let mut first = std::pin::pin!(open(Some(a)));
    let mut queued = std::pin::pin!(open(Some(a)));
    assert!(futures_util::poll!(first.as_mut()).is_pending());
    assert!(futures_util::poll!(queued.as_mut()).is_pending());
    let std::task::Poll::Ready(Ok(other)) = futures_util::poll!(Box::pin(open(Some(b)))) else {
        panic!("another root must not wait");
    };
    drop(registry.stop_owner("split", Some(a)));
    // A use after the stop may restart, but only after the previous start
    // has unwound and put its pending slot back.
    let mut restart = std::pin::pin!(open(Some(a)));
    assert!(futures_util::poll!(restart.as_mut()).is_pending());
    release.send(Ok(())).unwrap();
    assert!(first.await.is_err());
    assert!(queued.await.is_err());
    assert!(Arc::ptr_eq(&other, &open(Some(b)).await.unwrap()));
    let restarted = restart.await.unwrap();
    assert!(!Arc::ptr_eq(&other, &restarted));
    assert!(Arc::ptr_eq(&restarted, &open(Some(a)).await.unwrap()));
    fixture.engine.shutdown().await;
}
