use std::collections::BTreeSet;

use time::OffsetDateTime;

use crate::printer::{
    ColorMode, Printer, PrinterCapabilities, PrinterState, Resolution, Sides, StopReason,
};

use super::jobs::OPERATIONS;
use super::media::{
    MARGINS, input_tray, media_col_supported, media_collection, media_name, media_size,
    media_source,
};
use super::wire::{
    Attribute, CHARSET, DATE_TIME, ENUM, INTEGER, KEYWORD, LANGUAGE, MIME, NAME, NO_VALUE, RANGE,
    RESOLUTION, TEXT, UNKNOWN, URI, Value,
};
use crate::job::{Compression, Orientation, PrintScaling};

pub(crate) fn printer_attributes(
    printer: &Printer,
    uri: &str,
    uptime: i32,
    effective_state: PrinterState,
    queued_job_count: i32,
    document_format: Option<&str>,
    identify_actions: &[&str],
) -> Vec<Attribute> {
    let capabilities = &printer.description.capabilities;
    let supports_orientation =
        super::validation::supports_orientation(capabilities, document_format);
    let site = &printer.description.site;
    let status = &printer.status;
    let (state, reason, message) = match effective_state {
        PrinterState::Idle => (3, "none", "Printer is idle"),
        PrinterState::Processing => (4, "none", "Printer is processing a job"),
        PrinterState::Stopped(StopReason::Offline) => (5, "offline-report", "Printer is offline"),
        PrinterState::Stopped(StopReason::MediaEmpty) => {
            (5, "media-empty-error", "Printer is out of media")
        }
        PrinterState::Stopped(StopReason::DeviceError) => {
            (5, "other-error", "Printer has a device error")
        }
    };
    let mut attributes = vec![
        text("printer-name", NAME, &printer.description.name),
        text("printer-info", TEXT, &printer.description.name),
        text("printer-location", TEXT, &site.location),
        Attribute::new("printer-geo-location", Value::scalar(UNKNOWN, [])),
        text("printer-organization", TEXT, &site.organization),
        text(
            "printer-organizational-unit",
            TEXT,
            &site.organizational_unit,
        ),
        text(
            "printer-make-and-model",
            TEXT,
            &printer.description.make_and_model,
        ),
        text("printer-uri-supported", URI, uri),
        text("printer-uuid", URI, &printer.id.urn().to_string()),
        text(
            "printer-get-attributes-supported",
            KEYWORD,
            "document-format",
        ),
        text("uri-authentication-supported", KEYWORD, "none"),
        text("uri-security-supported", KEYWORD, "none"),
        text("charset-configured", CHARSET, "utf-8"),
        text("charset-supported", CHARSET, "utf-8"),
        text("natural-language-configured", LANGUAGE, "en"),
        text("generated-natural-language-supported", LANGUAGE, "en"),
        strings("ipp-versions-supported", KEYWORD, ["1.1", "2.0"]),
        strings(
            "ipp-features-supported",
            KEYWORD,
            ipp_features(capabilities).iter().copied(),
        ),
        Attribute::many(
            "operations-supported",
            OPERATIONS
                .into_iter()
                .chain((!identify_actions.is_empty()).then_some(super::identify::OPERATION))
                .map(|op| Value::number(ENUM, i32::from(op))),
        ),
        number("printer-state", ENUM, state),
        text("printer-state-message", TEXT, message),
        text("printer-state-reasons", KEYWORD, reason),
        Attribute::new(
            "printer-is-accepting-jobs",
            Value::boolean(status.accepting_jobs && !capabilities.document_formats.is_empty()),
        ),
        Attribute::new("multiple-document-jobs-supported", Value::boolean(false)),
        Attribute::new("job-ids-supported", Value::boolean(true)),
        number(
            "multiple-operation-time-out",
            INTEGER,
            crate::job::HELD_TIMEOUT_SECS as i32,
        ),
        text("multiple-operation-time-out-action", KEYWORD, "abort-job"),
        Attribute::new("preferred-attributes-supported", Value::boolean(false)),
        strings(
            "which-jobs-supported",
            KEYWORD,
            [
                "not-completed",
                "completed",
                "all",
                "pending",
                "pending-held",
                "processing",
                "canceled",
                "aborted",
            ],
        ),
        number("queued-job-count", INTEGER, queued_job_count),
        number("printer-up-time", INTEGER, uptime),
        date_time("printer-current-time", Some(OffsetDateTime::now_utc())),
        Attribute::new("page-ranges-supported", Value::boolean(true)),
        strings(
            "compression-supported",
            KEYWORD,
            Compression::SUPPORTED.map(|(keyword, _)| keyword),
        ),
        text(
            "pdl-override-supported",
            KEYWORD,
            super::validation::pdl_override(capabilities, document_format),
        ),
        Attribute::new(
            "color-supported",
            Value::boolean(capabilities.color_modes.contains(&ColorMode::Color)),
        ),
        number(
            "copies-default",
            INTEGER,
            i32::from(capabilities.copies.start().get()),
        ),
        Attribute::new(
            "copies-supported",
            Value::scalar(
                RANGE,
                [
                    i32::from(capabilities.copies.start().get()).to_be_bytes(),
                    i32::from(capabilities.copies.end().get()).to_be_bytes(),
                ]
                .concat(),
            ),
        ),
        strings(
            "job-creation-attributes-supported",
            KEYWORD,
            [
                "copies",
                "page-ranges",
                "media",
                "media-col",
                "printer-resolution",
                "print-color-mode",
                "print-scaling",
                "sides",
            ]
            .into_iter()
            .chain(supports_orientation.then_some("orientation-requested"))
            .chain(supports_orientation.then_some("overrides"))
            .chain((!capabilities.qualities.is_empty()).then_some("print-quality"))
            .chain((!capabilities.output_bins.is_empty()).then_some("output-bin")),
        ),
        text(
            "print-scaling-default",
            KEYWORD,
            PrintScaling::Auto.as_ipp(),
        ),
        strings(
            "print-scaling-supported",
            KEYWORD,
            PrintScaling::SUPPORTED.map(|(keyword, _)| keyword),
        ),
    ];
    if let Some(default) = capabilities.output_bins.first() {
        attributes.extend([
            text("output-bin-default", KEYWORD, default),
            strings(
                "output-bin-supported",
                KEYWORD,
                capabilities.output_bins.iter().map(String::as_str),
            ),
        ]);
    }
    if let Some(default) = identify_actions.first() {
        attributes.extend([
            text("identify-actions-default", KEYWORD, default),
            strings(
                "identify-actions-supported",
                KEYWORD,
                identify_actions.iter().copied(),
            ),
        ]);
    }
    if let Some(default) = capabilities.qualities.first() {
        attributes.extend([
            number("print-quality-default", ENUM, *default as i32),
            Attribute::many(
                "print-quality-supported",
                capabilities
                    .qualities
                    .iter()
                    .map(|quality| Value::number(ENUM, *quality as i32)),
            ),
        ]);
    }
    if supports_orientation {
        attributes.extend([
            strings("overrides-supported", KEYWORD, super::overrides::SUPPORTED),
            number(
                "orientation-requested-default",
                ENUM,
                Orientation::Portrait as i32,
            ),
            Attribute::many(
                "orientation-requested-supported",
                Orientation::VALUES.map(|orientation| Value::number(ENUM, orientation as i32)),
            ),
        ]);
    }
    if let Some(format) = capabilities.document_formats.first() {
        attributes.extend([
            text("document-format-default", MIME, format),
            strings(
                "document-format-supported",
                MIME,
                capabilities.document_formats.iter().map(String::as_str),
            ),
        ]);
    }
    if capabilities
        .document_formats
        .iter()
        .any(|format| format == crate::document::PDF)
    {
        attributes.push(number("document-password-supported", INTEGER, 0));
    }
    if capabilities
        .document_formats
        .iter()
        .any(|format| format == crate::document::PWG_RASTER)
    {
        attributes.extend([
            strings(
                "pwg-raster-document-type-supported",
                KEYWORD,
                crate::document::PWG_RASTER_TYPES,
            ),
            Attribute::many(
                "pwg-raster-document-resolution-supported",
                capabilities.resolutions.iter().copied().map(resolution),
            ),
        ]);
    }
    let urf = crate::document::urf_capabilities(capabilities);
    if !urf.is_empty() {
        attributes.push(strings(
            "urf-supported",
            KEYWORD,
            urf.iter().map(String::as_str),
        ));
    }
    if let Some(media) = capabilities.media.first() {
        let ready = capabilities
            .media
            .iter()
            .filter(|medium| status.ready_media.contains(&medium.key));
        let mut media_sources = Vec::new();
        for tray in &capabilities.input_trays {
            if !media_sources.contains(&tray.name.as_str()) {
                media_sources.push(tray.name.as_str());
            }
        }
        for medium in &capabilities.media {
            let source = media_source(medium);
            if !media_sources.contains(&source) {
                media_sources.push(source);
            }
        }
        let mut media_types = Vec::new();
        for medium in &capabilities.media {
            if let Some(media_type) = medium.media_type.as_deref()
                && !media_types.contains(&media_type)
            {
                media_types.push(media_type);
            }
        }
        attributes.extend([
            text("media-default", KEYWORD, media_name(&media.key)),
            Attribute::new("media-col-default", media_collection(media)),
            strings(
                "media-supported",
                KEYWORD,
                capabilities
                    .media
                    .iter()
                    .map(|media| media_name(&media.key)),
            ),
            Attribute::many(
                "media-col-database",
                capabilities.media.iter().map(media_collection),
            ),
            Attribute::many(
                "media-size-supported",
                capabilities.media.iter().map(media_size),
            ),
            strings(
                "media-ready",
                KEYWORD,
                ready.clone().map(|media| media_name(&media.key)),
            ),
            Attribute::many("media-col-ready", ready.map(media_collection)),
            strings(
                "media-col-supported",
                KEYWORD,
                media_col_supported(!media_types.is_empty()),
            ),
        ]);
        if !media_sources.is_empty() {
            attributes.push(strings(
                "media-source-supported",
                KEYWORD,
                media_sources.iter().copied(),
            ));
        }
        if !media_types.is_empty() {
            attributes.push(strings(
                "media-type-supported",
                KEYWORD,
                media_types.iter().copied(),
            ));
        }
        if !capabilities.input_trays.is_empty()
            && capabilities.input_trays.len() == media_sources.len()
        {
            let tray_empty = matches!(
                effective_state,
                PrinterState::Stopped(StopReason::MediaEmpty)
            );
            attributes.push(Attribute::many(
                "printer-input-tray",
                capabilities
                    .input_trays
                    .iter()
                    .map(|tray| input_tray(tray, tray_empty)),
            ));
        }
        for (name, margin) in MARGINS {
            let margins: BTreeSet<_> = capabilities.media.iter().map(margin).collect();
            attributes.push(Attribute::many(
                &format!("{name}-supported"),
                margins
                    .into_iter()
                    .map(|margin| Value::number(INTEGER, margin)),
            ));
        }
    }
    if let Some(dpi) = capabilities.resolutions.first() {
        attributes.extend([
            Attribute::new("printer-resolution-default", resolution(*dpi)),
            Attribute::many(
                "printer-resolution-supported",
                capabilities.resolutions.iter().copied().map(resolution),
            ),
        ]);
    }
    if let Some(color) = capabilities.color_modes.first() {
        attributes.extend([
            text("print-color-mode-default", KEYWORD, color_name(color)),
            strings(
                "print-color-mode-supported",
                KEYWORD,
                capabilities.color_modes.iter().map(color_name),
            ),
        ]);
    }
    if let Some(sides) = capabilities.sides.first() {
        attributes.extend([
            text("sides-default", KEYWORD, sides_name(sides)),
            strings(
                "sides-supported",
                KEYWORD,
                capabilities.sides.iter().map(sides_name),
            ),
        ]);
    }
    attributes.retain(|attribute| !attribute.values.is_empty());
    attributes
}

pub(super) fn date_time(name: &str, utc: Option<OffsetDateTime>) -> Attribute {
    let value = match utc {
        Some(utc) => {
            let [year_high, year_low] = (utc.year() as u16).to_be_bytes();
            Value::scalar(
                DATE_TIME,
                [
                    year_high,
                    year_low,
                    u8::from(utc.month()),
                    utc.day(),
                    utc.hour(),
                    utc.minute(),
                    utc.second(),
                    (utc.millisecond() / 100) as u8,
                    b'+',
                    0,
                    0,
                ],
            )
        }
        None => Value::scalar(NO_VALUE, []),
    };
    Attribute::new(name, value)
}

pub(super) fn resolution(dpi: Resolution) -> Value {
    let mut bytes = Vec::with_capacity(9);
    bytes.extend(i32::from(dpi.x_dpi.get()).to_be_bytes());
    bytes.extend(i32::from(dpi.y_dpi.get()).to_be_bytes());
    bytes.push(3);
    Value::scalar(RESOLUTION, bytes)
}

pub(crate) fn resolution_matches(dpi: Resolution, value: &Value) -> bool {
    let Some([a, b, c, d, e, f, g, h, units]) = value.bytes(RESOLUTION) else {
        return false;
    };
    let x = i64::from(i32::from_be_bytes([*a, *b, *c, *d]));
    let y = i64::from(i32::from_be_bytes([*e, *f, *g, *h]));
    let (request_scale, dpi_scale) = match units {
        3 => (1, 1),
        4 => (254, 100),
        _ => return false,
    };
    x * request_scale == i64::from(dpi.x_dpi.get()) * dpi_scale
        && y * request_scale == i64::from(dpi.y_dpi.get()) * dpi_scale
}

pub(crate) fn color_name(mode: &ColorMode) -> &'static str {
    match mode {
        ColorMode::Color => "color",
        ColorMode::Monochrome => "monochrome",
    }
}

pub(crate) fn sides_name(sides: &Sides) -> &'static str {
    match sides {
        Sides::OneSided => "one-sided",
        Sides::TwoSidedLongEdge => "two-sided-long-edge",
        Sides::TwoSidedShortEdge => "two-sided-short-edge",
    }
}

pub(crate) fn ipp_features(capabilities: &PrinterCapabilities) -> &'static [&'static str] {
    let has_pwg_raster = capabilities
        .document_formats
        .iter()
        .any(|format| format == crate::document::PWG_RASTER);
    let has_color = capabilities.color_modes.contains(&ColorMode::Color);
    let has_jpeg = capabilities
        .document_formats
        .iter()
        .any(|format| format == crate::document::JPEG);
    if has_pwg_raster && (!has_color || has_jpeg) {
        &["ipp-everywhere", "ipp-everywhere-server"]
    } else {
        &[]
    }
}

pub(crate) fn text(name: &str, tag: u32, text: &str) -> Attribute {
    Attribute::new(name, Value::string(tag, text))
}

fn strings<'a>(name: &str, tag: u32, values: impl IntoIterator<Item = &'a str>) -> Attribute {
    Attribute::many(
        name,
        values.into_iter().map(|item| Value::string(tag, item)),
    )
}

pub(super) fn number(name: &str, tag: u32, value: i32) -> Attribute {
    Attribute::new(name, Value::number(tag, value))
}
