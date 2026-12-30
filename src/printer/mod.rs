mod identity;
mod registry;

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::ops::RangeInclusive;
use std::time::{Instant, SystemTime};

use uuid::Uuid;

use crate::backend::DeviceKey;

pub use identity::load_or_create_namespace;
pub use registry::{PrinterRegistry, RegistrySnapshot};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceTelemetry {
    pub firmware_version: Option<String>,
    pub hardware_version: Option<String>,
    pub model_id: Option<String>,
    pub serial_number: Option<String>,
    pub battery_level: Option<u8>,
    pub details: BTreeMap<String, String>,
    pub updated_at: Option<SystemTime>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedDevice {
    pub backend: &'static str,
    pub device_key: DeviceKey,
    pub name: String,
    pub address: Option<String>,
    pub online: bool,
    pub printer_id: Option<Uuid>,
    pub telemetry: Option<DeviceTelemetry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Printer {
    pub id: Uuid,
    pub backend: &'static str,
    pub device_key: DeviceKey,
    pub resource_path: String,
    pub(crate) discovery_path: String,
    pub description: PrinterDescription,
    pub(crate) configured_at: Instant,
    pub(crate) state_changed_at: Instant,
    pub status: PrinterStatus,
}

impl Printer {
    pub(crate) fn update_status(&mut self, status: PrinterStatus) {
        if !self.status.same_state(&status) {
            self.state_changed_at = Instant::now();
        }
        self.status = status;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrinterDescription {
    pub name: String,
    pub make_and_model: String,
    pub site: PrinterSite,
    pub capabilities: PrinterCapabilities,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PrinterSite {
    pub location: String,
    pub organization: String,
    pub organizational_unit: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrinterCapabilities {
    // The first value in each list is the backend default
    pub media: Vec<Media>,
    pub input_trays: Vec<InputTray>,
    pub resolutions: Vec<Resolution>,
    pub color_modes: Vec<ColorMode>,
    pub qualities: Vec<PrintQuality>,
    pub output_bins: Vec<String>,
    pub sides: Vec<Sides>,
    pub document_formats: Vec<String>,
    pub copies: RangeInclusive<NonZeroU16>,
    pub pages_per_minute: Option<u16>,
    pub color_pages_per_minute: Option<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Media {
    pub key: String,
    // Dimensions and margins are in hundredths of a millimeter
    pub width: u32,
    pub height: u32,
    pub margins: Margins,
    pub source: Option<String>,
    pub media_type: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputTray {
    pub name: String,
    pub tray_type: &'static str,
    // Dimensions in hundredths of a millimeter, or None when variable
    pub media_feed: Option<u32>,
    pub media_xfeed: Option<u32>,
    // Capacity and level per PWG 5100.13 (-2 = unknown, -3 = some remaining)
    pub max_capacity: i32,
    pub level: i32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Margins {
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub left: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Resolution {
    pub x_dpi: NonZeroU16,
    pub y_dpi: NonZeroU16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorMode {
    Color,
    Monochrome,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum PrintQuality {
    Draft = 3,
    Normal = 4,
    High = 5,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sides {
    OneSided,
    TwoSidedLongEdge,
    TwoSidedShortEdge,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrinterStatus {
    pub state: PrinterState,
    pub accepting_jobs: bool,
    pub ready_media: Vec<String>,
    pub telemetry: Option<DeviceTelemetry>,
}

impl PrinterStatus {
    pub(crate) fn same_state(&self, other: &Self) -> bool {
        self.state == other.state && self.accepting_jobs == other.accepting_jobs
    }

    pub(crate) fn offline() -> Self {
        Self {
            state: PrinterState::Stopped(StopReason::Offline),
            accepting_jobs: false,
            ready_media: Vec::new(),
            telemetry: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrinterState {
    Idle,
    Processing,
    Stopped(StopReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    Offline,
    MediaEmpty,
    DeviceError,
}
