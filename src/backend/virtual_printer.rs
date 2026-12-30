use std::io;
use std::io::Write;
use std::num::{NonZeroU8, NonZeroU16};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{Backend, DeviceKey, Discovery, DiscoveryEvent};
use crate::job::{Document, Job, JobProgress, TEXT};
use crate::printer::{
    ColorMode, InputTray, Margins, Media, PrintQuality, Printer, PrinterCapabilities,
    PrinterDescription, PrinterSite, PrinterState, PrinterStatus, Resolution, Sides,
};

pub struct VirtualBackend {
    resolution: Resolution,
    printers: NonZeroU8,
    site: PrinterSite,
    pages_per_minute: u16,
    color_pages_per_minute: u16,
}

impl VirtualBackend {
    pub const DEFAULT_PAGES_PER_MINUTE: u16 = 20;

    pub fn new(dpi: NonZeroU16, printers: NonZeroU8) -> Self {
        Self {
            resolution: Resolution {
                x_dpi: dpi,
                y_dpi: dpi,
            },
            printers,
            site: PrinterSite::default(),
            pages_per_minute: Self::DEFAULT_PAGES_PER_MINUTE,
            color_pages_per_minute: Self::DEFAULT_PAGES_PER_MINUTE,
        }
    }

    pub fn with_site(mut self, site: PrinterSite) -> Self {
        self.site = site;
        self
    }

    pub fn with_print_speed(mut self, pages_per_minute: u16, color_pages_per_minute: u16) -> Self {
        self.pages_per_minute = pages_per_minute;
        self.color_pages_per_minute = color_pages_per_minute;
        self
    }
}

#[async_trait]
impl Backend for VirtualBackend {
    fn name(&self) -> &'static str {
        "virtual"
    }

    async fn print(
        &self,
        printer: &Printer,
        job: &Job,
        document: &mut Document,
        progress: &JobProgress,
    ) -> io::Result<()> {
        tracing::debug!(printer_id = %printer.id, job_id = job.id, bytes = document.bytes, "Simulating printing");
        for (step, stage) in [(30u8, "transferring"), (60, "printing"), (90, "printing")] {
            tokio::time::sleep(Duration::from_secs(1)).await;
            progress.report_stage(step, stage);
        }
        Ok(())
    }

    fn identify_actions(&self, _printer: &Printer) -> &'static [&'static str] {
        &["display"]
    }

    async fn identify(
        &self,
        printer: &Printer,
        _actions: &[&str],
        message: Option<&str>,
    ) -> io::Result<()> {
        let name = printer.description.name.clone();
        let message = message.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let mut console = io::stderr().lock();
            match message {
                Some(message) => writeln!(console, "Identify printer {name:?}: {message:?}"),
                None => writeln!(console, "Identify printer {name:?}"),
            }
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn discover(
        &self,
        mut discovery: Discovery,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        let media = vec![
            Media {
                key: "a4".into(),
                width: 21_000,
                height: 29_700,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("stationery".into()),
            },
            Media {
                key: "na_letter_8.5x11in".into(),
                width: 21_590,
                height: 27_940,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("stationery".into()),
            },
            Media {
                key: "photo-2x3".into(),
                width: 5_080,
                height: 7_620,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("photographic-glossy".into()),
            },
        ];
        let status = PrinterStatus {
            state: PrinterState::Idle,
            accepting_jobs: true,
            ready_media: media.iter().map(|medium| medium.key.clone()).collect(),
            telemetry: None,
        };
        let capabilities = PrinterCapabilities {
            media,
            input_trays: vec![InputTray {
                name: "main".into(),
                tray_type: "sheetFeedAutoNonRemovableTray",
                media_feed: Some(29_700),
                media_xfeed: Some(21_000),
                max_capacity: 100,
                level: 100,
            }],
            resolutions: vec![self.resolution],
            color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
            qualities: vec![PrintQuality::Normal],
            output_bins: vec!["auto".into()],
            sides: vec![Sides::OneSided],
            document_formats: vec![
                crate::document::AUTO.into(),
                TEXT.into(),
                crate::document::PDF.into(),
                crate::document::JPEG.into(),
                crate::document::PWG_RASTER.into(),
                crate::document::URF.into(),
            ],
            copies: NonZeroU16::MIN..=NonZeroU16::new(99).unwrap(),
            pages_per_minute: Some(self.pages_per_minute),
            color_pages_per_minute: Some(self.color_pages_per_minute),
        };
        for index in 1..=self.printers.get() {
            let (key, name) = if index == 1 {
                (DeviceKey::Primary, "RustIPP Virtual Printer".into())
            } else {
                (
                    DeviceKey::Named(index.to_string()),
                    format!("RustIPP Virtual Printer {index}"),
                )
            };
            discovery.publish(DiscoveryEvent::Upsert {
                key,
                description: Box::new(PrinterDescription {
                    name,
                    make_and_model: "RustIPP Builtin Driver".into(),
                    site: self.site.clone(),
                    capabilities: capabilities.clone(),
                }),
                status: status.clone(),
            });
        }
        discovery.mark_ready();
        discovery.mark_ready();
        shutdown.cancelled().await;
        Ok(())
    }
}
