use std::io;
use std::num::NonZeroU16;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{Backend, DeviceKey, Discovery, DiscoveryEvent};
use crate::printer::{
    ColorMode, Margins, Media, PrinterCapabilities, PrinterDescription, PrinterState,
    PrinterStatus, Resolution, Sides,
};

pub struct VirtualBackend {
    resolution: Resolution,
}

impl VirtualBackend {
    pub fn new(dpi: NonZeroU16) -> Self {
        Self {
            resolution: Resolution {
                x_dpi: dpi,
                y_dpi: dpi,
            },
        }
    }
}

#[async_trait]
impl Backend for VirtualBackend {
    fn name(&self) -> &'static str {
        "virtual"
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
            },
            Media {
                key: "photo-2x3".into(),
                width: 5_080,
                height: 7_620,
                margins: Margins::default(),
            },
        ];
        let ready_media = media.iter().map(|medium| medium.key.clone()).collect();
        discovery.publish(DiscoveryEvent::Upsert {
            key: DeviceKey::Primary,
            description: PrinterDescription {
                name: "Virtual Printer".into(),
                make_and_model: "rustipp Virtual Printer".into(),
                capabilities: PrinterCapabilities {
                    media,
                    resolutions: vec![self.resolution],
                    color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
                    sides: vec![Sides::OneSided],
                    copies: NonZeroU16::MIN..=NonZeroU16::new(99).unwrap(),
                },
            },
            status: PrinterStatus {
                state: PrinterState::Idle,
                accepting_jobs: true,
                ready_media,
            },
        });
        shutdown.cancelled().await;
        Ok(())
    }
}
