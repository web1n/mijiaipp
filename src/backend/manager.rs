use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::error;

use super::{Backend, Discovery};
use crate::job::{Document, Job, JobProgress};
use crate::printer::{Printer, PrinterRegistry};

pub struct BackendManager {
    backends: Vec<Arc<dyn Backend>>,
    by_name: HashMap<&'static str, Arc<dyn Backend>>,
    refresh: watch::Sender<u64>,
    ready: watch::Sender<bool>,
    refresh_receivers: Mutex<Vec<watch::Receiver<u64>>>,
    manual_refresh: tokio::sync::Mutex<()>,
}

impl Default for BackendManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BackendManager {
    pub fn new() -> Self {
        let (refresh, _) = watch::channel(0);
        let (ready, _) = watch::channel(false);
        Self {
            backends: Vec::new(),
            by_name: HashMap::new(),
            refresh,
            ready,
            refresh_receivers: Mutex::new(Vec::new()),
            manual_refresh: tokio::sync::Mutex::new(()),
        }
    }

    pub fn register(&mut self, backend: Arc<dyn Backend>) -> io::Result<&mut Self> {
        let name = backend.name();
        validate_backend_name(name)?;
        if self.by_name.contains_key(name) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Backend {name:?} is already registered"),
            ));
        }
        self.by_name.insert(name, backend.clone());
        self.backends.push(backend);
        Ok(self)
    }

    pub fn is_empty(&self) -> bool {
        self.backends.is_empty()
    }

    pub fn trigger_refresh(&self) {
        self.next_refresh_generation();
    }

    fn next_refresh_generation(&self) -> u64 {
        let mut requested = 0;
        self.refresh.send_modify(|generation| {
            *generation = generation.wrapping_add(1);
            requested = *generation;
        });
        requested
    }

    pub async fn refresh_and_wait(&self) -> io::Result<()> {
        let Ok(_guard) = self.manual_refresh.try_lock() else {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "已有刷新正在进行",
            ));
        };
        self.wait_ready().await;
        let receivers = self.refresh_receivers.lock().unwrap().clone();
        let generation = self.next_refresh_generation();
        for mut completed in receivers {
            completed
                .wait_for(|current| *current >= generation)
                .await
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub async fn wait_ready(&self) {
        let mut rx = self.ready.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    pub async fn discover_all(
        &self,
        registry: &PrinterRegistry,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        self.ready.send_replace(false);
        if self.backends.is_empty() {
            self.ready.send_replace(true);
            shutdown.cancelled().await;
            return Ok(());
        }
        let mut ready_rxs = Vec::with_capacity(self.backends.len());
        let mut tasks = JoinSet::new();
        let mut refresh_receivers = Vec::new();
        for backend in &self.backends {
            let backend = backend.clone();
            let registry = registry.clone();
            let refresh = self.refresh.subscribe();
            let shutdown = shutdown.clone();
            let refresh_completed = backend.supports_refresh().then(|| {
                let (sender, receiver) = watch::channel(*refresh.borrow());
                refresh_receivers.push(receiver);
                sender
            });
            let (ready_tx, ready_rx) = oneshot::channel();
            ready_rxs.push(ready_rx);
            tasks.spawn(async move {
                let name = backend.name();
                let result = registry
                    .discover_with_options(
                        backend.as_ref(),
                        refresh,
                        refresh_completed,
                        Some(ready_tx),
                        shutdown,
                    )
                    .await;
                (name, result)
            });
        }
        *self.refresh_receivers.lock().unwrap() = refresh_receivers;
        let ready_tx = self.ready.clone();
        let ready_tracker = tokio::spawn(async move {
            for rx in ready_rxs {
                let _ = rx.await;
            }
            ready_tx.send_replace(true);
        });
        let mut first_error = None;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((name, Ok(()))) => {
                    if !shutdown.is_cancelled() {
                        error!(backend = name, "Backend discovery exited unexpectedly");
                    }
                }
                Ok((name, Err(error))) => {
                    error!(backend = name, %error, "Backend discovery failed");
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Err(error) => {
                    error!(%error, "Backend discovery task panicked");
                    if first_error.is_none() {
                        first_error = Some(io::Error::other(error));
                    }
                }
            }
        }
        ready_tracker.abort();
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }

    fn backend_for(&self, printer: &Printer) -> Option<&Arc<dyn Backend>> {
        self.by_name.get(printer.backend)
    }
}

#[async_trait]
impl Backend for BackendManager {
    fn name(&self) -> &'static str {
        "manager"
    }

    async fn print(
        &self,
        printer: &Printer,
        job: &Job,
        document: &mut Document,
        progress: &JobProgress,
    ) -> io::Result<()> {
        let Some(backend) = self.backend_for(printer) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No backend registered for {:?}", printer.backend),
            ));
        };
        backend.print(printer, job, document, progress).await
    }

    fn identify_actions(&self, printer: &Printer) -> &'static [&'static str] {
        self.backend_for(printer)
            .map_or(&[], |backend| backend.identify_actions(printer))
    }

    async fn identify(
        &self,
        printer: &Printer,
        actions: &[&str],
        message: Option<&str>,
    ) -> io::Result<()> {
        let Some(backend) = self.backend_for(printer) else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        backend.identify(printer, actions, message).await
    }

    async fn discover(&self, discovery: Discovery, shutdown: CancellationToken) -> io::Result<()> {
        self.discover_all(&discovery.registry, shutdown).await
    }
}

pub(crate) fn validate_backend_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Backend name must contain only lowercase letters, digits or hyphens",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU8, NonZeroU16};

    use super::*;
    use crate::backend::{DeviceKey, DiscoveryEvent, VirtualBackend};
    use uuid::Uuid;

    struct DummyBackend(&'static str);

    #[async_trait]
    impl Backend for DummyBackend {
        fn name(&self) -> &'static str {
            self.0
        }

        async fn print(
            &self,
            _printer: &Printer,
            _job: &Job,
            _document: &mut Document,
            _progress: &JobProgress,
        ) -> io::Result<()> {
            Ok(())
        }

        async fn discover(
            &self,
            mut discovery: Discovery,
            shutdown: CancellationToken,
        ) -> io::Result<()> {
            discovery.publish(DiscoveryEvent::Observed {
                key: DeviceKey::Named("aa:bb:cc:dd:ee:ff".into()),
                name: "Unverified Printer".into(),
                address: Some("AA:BB:CC:DD:EE:FF".into()),
                online: true,
            });
            discovery.mark_ready();
            let _ = discovery.wait_refresh().await;
            shutdown.cancelled().await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn manual_refresh_waits_for_backend_and_rejects_overlap() {
        let manager = BackendManager::new();
        let (completed, receiver) = watch::channel(0);
        manager.refresh_receivers.lock().unwrap().push(receiver);
        manager.ready.send_replace(true);

        let mut request = std::pin::pin!(manager.refresh_and_wait());
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(request.as_mut(), &mut context).is_pending());
        assert_eq!(
            manager.refresh_and_wait().await.unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
        );

        completed.send_replace(1);
        request.await.unwrap();
    }

    #[tokio::test]
    async fn manages_multiple_backends_and_tracks_devices_before_verification() {
        let mut manager = BackendManager::new();
        manager
            .register(Arc::new(VirtualBackend::new(
                NonZeroU16::new(300).unwrap(),
                NonZeroU8::MIN,
            )))
            .unwrap();
        manager
            .register(Arc::new(DummyBackend("nearby-test")))
            .unwrap();
        let manager = Arc::new(manager);

        let registry = PrinterRegistry::new(Uuid::new_v4());
        let mut snapshots = registry.subscribe();
        let shutdown = CancellationToken::new();

        let task = tokio::spawn({
            let manager = manager.clone();
            let registry = registry.clone();
            let shutdown = shutdown.clone();
            async move { manager.discover_all(&registry, shutdown).await }
        });

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let snapshot = snapshots.borrow_and_update().clone();
                if snapshot.printers.len() == 1 && snapshot.devices.len() == 2 {
                    break;
                }
                snapshots.changed().await.unwrap();
            }
        })
        .await
        .unwrap();

        let snapshot = snapshots.borrow().clone();
        assert_eq!(snapshot.printers.len(), 1);
        assert_eq!(
            snapshot.printers.values().next().unwrap().backend,
            "virtual"
        );
        let observed = snapshot
            .devices
            .values()
            .find(|device| device.backend == "nearby-test")
            .unwrap();
        assert!(observed.online);
        assert!(observed.printer_id.is_none());

        manager.trigger_refresh();
        shutdown.cancel();
        task.await.unwrap().unwrap();
    }
}
