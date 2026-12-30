mod discovery;
mod print;
mod render;
mod spp;
mod status;

use std::io;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Backend, Discovery};
use crate::job::{Document, Job, JobProgress};
use crate::printer::{Printer, PrinterDescription, PrinterSite, PrinterStatus};
use crate::transport::bluetooth::{BluetoothHub, MacAddress};

pub struct MijiaBackend {
    pub(super) bluetooth: Arc<BluetoothHub>,
    site: PrinterSite,
    pub(super) status_tx: StdMutex<Option<mpsc::UnboundedSender<(MacAddress, PrinterStatus)>>>,
}

impl MijiaBackend {
    pub fn new(bluetooth: Arc<BluetoothHub>) -> Self {
        Self {
            bluetooth,
            site: PrinterSite::default(),
            status_tx: StdMutex::new(None),
        }
    }

    pub fn with_site(mut self, site: PrinterSite) -> Self {
        self.site = site;
        self
    }

    pub(super) fn description_for(&self, name: String) -> PrinterDescription {
        status::description_for(&self.site, name)
    }

    pub(super) fn publish_status(&self, mac: MacAddress, status: PrinterStatus) {
        if let Some(tx) = self.status_tx.lock().unwrap().as_ref() {
            let _ = tx.send((mac, status));
        }
    }
}

#[async_trait]
impl Backend for MijiaBackend {
    fn name(&self) -> &'static str {
        "mijia"
    }

    async fn print(
        &self,
        printer: &Printer,
        job: &Job,
        document: &mut Document,
        progress: &JobProgress,
    ) -> io::Result<()> {
        self.print_photo_job(printer, job, document, progress).await
    }

    fn supports_refresh(&self) -> bool {
        true
    }

    async fn discover(&self, discovery: Discovery, shutdown: CancellationToken) -> io::Result<()> {
        self.run_discovery(discovery, shutdown).await
    }
}
