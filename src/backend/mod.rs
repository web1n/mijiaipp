mod manager;
#[cfg(feature = "mijia")]
mod mijia;
mod virtual_printer;

use std::io;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::job::{Document, Job, JobProgress};
use crate::printer::{Printer, PrinterDescription, PrinterRegistry, PrinterStatus};

pub use manager::BackendManager;
pub(crate) use manager::validate_backend_name;
#[cfg(feature = "mijia")]
pub use mijia::MijiaBackend;
pub use virtual_printer::VirtualBackend;

#[async_trait]
pub trait Backend: Send + Sync {
    // This name is stable and unique among loaded backends
    fn name(&self) -> &'static str;

    // Publish initial devices and subsequent observations in order for each device
    async fn print(
        &self,
        printer: &Printer,
        job: &Job,
        document: &mut Document,
        progress: &JobProgress,
    ) -> io::Result<()>;

    fn identify_actions(&self, _printer: &Printer) -> &'static [&'static str] {
        &[]
    }

    async fn identify(
        &self,
        _printer: &Printer,
        _actions: &[&str],
        _message: Option<&str>,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn supports_refresh(&self) -> bool {
        false
    }

    async fn discover(&self, discovery: Discovery, shutdown: CancellationToken) -> io::Result<()>;
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DeviceKey {
    Primary,
    Named(String),
}

pub enum DiscoveryEvent {
    Observed {
        key: DeviceKey,
        name: String,
        address: Option<String>,
        online: bool,
    },
    DeviceGone {
        key: DeviceKey,
    },
    Upsert {
        key: DeviceKey,
        description: Box<PrinterDescription>,
        status: PrinterStatus,
    },
    Status {
        key: DeviceKey,
        status: PrinterStatus,
    },
    Removed {
        key: DeviceKey,
    },
}

pub struct Discovery {
    pub(crate) registry: PrinterRegistry,
    pub(crate) backend: &'static str,
    pub(crate) refresh: watch::Receiver<u64>,
    pub(crate) refresh_completed: Option<watch::Sender<u64>>,
    pub(crate) ready: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Discovery {
    pub fn publish(&mut self, event: DiscoveryEvent) {
        self.registry.apply(self.backend, event);
    }

    pub fn mark_ready(&mut self) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(());
        }
    }

    pub async fn wait_refresh(&mut self) -> bool {
        self.wait_refresh_generation().await.is_some()
    }

    pub async fn wait_refresh_generation(&mut self) -> Option<u64> {
        self.refresh.changed().await.ok()?;
        Some(*self.refresh.borrow_and_update())
    }

    pub fn finish_refresh(&self, generation: u64) {
        if let Some(completed) = &self.refresh_completed {
            completed.send_replace(generation);
        }
    }
}
