mod virtual_printer;

use std::io;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::job::{Document, Job};
use crate::printer::{Printer, PrinterDescription, PrinterRegistry, PrinterStatus};

pub use virtual_printer::VirtualBackend;

#[async_trait]
pub trait Backend: Send + Sync {
    // This name is stable and unique among loaded backends
    fn name(&self) -> &'static str;

    // Publish initial devices and subsequent observations in order for each device
    async fn print(&self, printer: &Printer, job: &Job, document: &mut Document) -> io::Result<()>;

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

    async fn discover(&self, discovery: Discovery, shutdown: CancellationToken) -> io::Result<()>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeviceKey {
    Primary,
    Named(String),
}

pub enum DiscoveryEvent {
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
}

impl Discovery {
    pub fn publish(&mut self, event: DiscoveryEvent) {
        self.registry.apply(self.backend, event);
    }
}
