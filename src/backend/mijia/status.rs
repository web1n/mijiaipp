use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::time::SystemTime;

use crate::printer::{
    ColorMode, DeviceTelemetry, InputTray, Margins, Media, PrintQuality, PrinterCapabilities,
    PrinterDescription, PrinterSite, PrinterState, PrinterStatus, Resolution, Sides, StopReason,
};

use super::spp::{MixedStatus, PrinterDeviceInfo};

pub(super) fn description_for(site: &PrinterSite, name: String) -> PrinterDescription {
    PrinterDescription {
        name,
        make_and_model: "Xiaomi Portable Photo Printer Pro".into(),
        site: site.clone(),
        capabilities: photo_capabilities(),
    }
}

pub(super) fn telemetry_from(info: &PrinterDeviceInfo, mixed: &MixedStatus) -> DeviceTelemetry {
    let mut details = BTreeMap::new();
    if !info.sku.is_empty() {
        details.insert("sku".into(), info.sku.clone());
    }
    if !mixed.category.is_empty() {
        details.insert("category".into(), mixed.category.clone());
    }
    DeviceTelemetry {
        firmware_version: Some(info.fw_ver.clone()),
        hardware_version: (!info.hw_ver.is_empty()).then(|| info.hw_ver.clone()),
        model_id: Some(info.model.clone()),
        serial_number: (!info.sn_all.is_empty()).then(|| info.sn_all.clone()),
        battery_level: mixed.battery_level,
        details,
        updated_at: Some(SystemTime::now()),
    }
}

pub(super) fn mijia_offline_status() -> PrinterStatus {
    PrinterStatus {
        state: PrinterState::Stopped(StopReason::Offline),
        accepting_jobs: true,
        ready_media: vec!["photo-2x3".into()],
        telemetry: None,
    }
}

pub(super) fn map_mixed_status(
    mixed: &MixedStatus,
    telemetry: Option<DeviceTelemetry>,
) -> PrinterStatus {
    // Only report the physical 2x3 sheet as loaded so AirPrint defaults to 2x3 while Android falls back to media-supported
    let media_ready = vec!["photo-2x3".into()];
    if mixed.error != 0 {
        return PrinterStatus {
            state: PrinterState::Stopped(StopReason::DeviceError),
            accepting_jobs: true,
            ready_media: media_ready,
            telemetry,
        };
    }
    PrinterStatus {
        state: PrinterState::Idle,
        accepting_jobs: true,
        ready_media: media_ready,
        telemetry,
    }
}

fn photo_capabilities() -> PrinterCapabilities {
    let dpi = NonZeroU16::new(300).unwrap();
    PrinterCapabilities {
        media: vec![
            Media {
                key: "photo-2x3".into(),
                width: 5_080,
                height: 7_620,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("photographic-glossy".into()),
            },
            // Standard 2:3 photo size for clients (such as Android BuiltInPrintService) that ignore custom_* media names
            Media {
                key: "na_index-4x6_4x6in".into(),
                width: 10_160,
                height: 15_240,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("photographic-glossy".into()),
            },
        ],
        input_trays: vec![InputTray {
            name: "main".into(),
            tray_type: "sheetFeedAutoNonRemovableTray",
            media_feed: Some(7_620),
            media_xfeed: Some(5_080),
            max_capacity: 10,
            level: -3,
        }],
        resolutions: vec![Resolution {
            x_dpi: dpi,
            y_dpi: dpi,
        }],
        color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
        qualities: vec![PrintQuality::Normal],
        output_bins: vec!["auto".into()],
        sides: vec![Sides::OneSided],
        document_formats: vec![
            crate::document::AUTO.into(),
            crate::document::PDF.into(),
            crate::document::JPEG.into(),
            crate::document::PWG_RASTER.into(),
            crate::document::URF.into(),
        ],
        copies: NonZeroU16::MIN..=NonZeroU16::new(99).unwrap(),
        pages_per_minute: Some(1),
        color_pages_per_minute: Some(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_bit_3_alone_does_not_report_media_empty() {
        let mixed = MixedStatus {
            category: "idle".into(),
            sub_category: "idle".into(),
            error: 0,
            battery_level: Some(80),
            sensor: 12,
        };
        let status = map_mixed_status(&mixed, None);
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.accepting_jobs);
    }

    #[test]
    fn device_error_and_offline_still_accept_jobs_for_live_recheck() {
        let mixed = MixedStatus {
            category: "error".into(),
            sub_category: "idle".into(),
            error: 42,
            battery_level: Some(50),
            sensor: 4,
        };
        let errored = map_mixed_status(&mixed, None);
        assert_eq!(
            errored.state,
            PrinterState::Stopped(StopReason::DeviceError)
        );
        assert!(errored.accepting_jobs);

        let offline = mijia_offline_status();
        assert_eq!(offline.state, PrinterState::Stopped(StopReason::Offline));
        assert!(offline.accepting_jobs);
    }
}
