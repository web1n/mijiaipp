use std::collections::BTreeSet;

use time::OffsetDateTime;

use crate::printer::{ColorMode, Media, Printer, PrinterState, Resolution, Sides, StopReason};

use super::jobs::OPERATIONS;
use super::wire::{
    Attribute, CHARSET, DATE_TIME, ENUM, INTEGER, KEYWORD, LANGUAGE, MIME, NAME, NO_VALUE, RANGE,
    RESOLUTION, TEXT, URI, Value,
};
use crate::job::{Job, JobState, Orientation};

pub(crate) fn printer_attributes(
    printer: &Printer,
    uri: &str,
    uptime: i32,
    jobs: &[Job],
    supports_orientation: bool,
) -> Vec<Attribute> {
    let capabilities = &printer.description.capabilities;
    let site = &printer.description.site;
    let status = &printer.status;
    let effective_state = match status.state {
        PrinterState::Idle if jobs.iter().any(|job| job.state == JobState::Processing) => {
            PrinterState::Processing
        }
        state => state,
    };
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
        Attribute::many(
            "operations-supported",
            OPERATIONS.map(|op| Value::number(ENUM, i32::from(op))),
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
        number(
            "queued-job-count",
            INTEGER,
            jobs.iter().filter(|job| !job.state.terminal()).count() as i32,
        ),
        number("printer-up-time", INTEGER, uptime),
        date_time("printer-current-time", Some(OffsetDateTime::now_utc())),
        Attribute::new("page-ranges-supported", Value::boolean(true)),
        text("compression-supported", KEYWORD, "none"),
        text("pdl-override-supported", KEYWORD, "not-attempted"),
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
                "sides",
            ]
            .into_iter()
            .chain(supports_orientation.then_some("orientation-requested"))
            .chain((!capabilities.qualities.is_empty()).then_some("print-quality")),
        ),
    ];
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
            strings("media-col-supported", KEYWORD, MEDIA_MEMBERS),
        ]);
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

const MEDIA_MEMBERS: [&str; 7] = [
    "media-key",
    "media-size-name",
    "media-size",
    "media-top-margin",
    "media-right-margin",
    "media-bottom-margin",
    "media-left-margin",
];

type Margin = (&'static str, fn(&Media) -> i32);
const MARGINS: [Margin; 4] = [
    ("media-top-margin", |media| media.margins.top as i32),
    ("media-right-margin", |media| media.margins.right as i32),
    ("media-bottom-margin", |media| media.margins.bottom as i32),
    ("media-left-margin", |media| media.margins.left as i32),
];

pub(super) fn media_name(key: &str) -> &str {
    match key {
        "a4" => "iso_a4_210x297mm",
        "photo-2x3" => "custom_photo-2x3_2x3in",
        key => key,
    }
}

fn media_collection(media: &Media) -> Value {
    let mut members = vec![
        text("media-key", KEYWORD, media_name(&media.key)),
        Attribute::new("media-size", media_size(media)),
    ];
    members.extend(MARGINS.map(|(name, margin)| number(name, INTEGER, margin(media))));
    Value::Collection(members)
}

fn media_size(media: &Media) -> Value {
    Value::Collection(vec![
        number("x-dimension", INTEGER, media.width as i32),
        number("y-dimension", INTEGER, media.height as i32),
    ])
}

pub(crate) fn media_collection_matches(media: &Media, members: &[Attribute]) -> bool {
    !members.is_empty() && members.iter().all(|member| {
        let Some(value) = member.single() else {
            return false;
        };
        match member.name.as_str() {
            "media-key" | "media-size-name" => value.as_str(KEYWORD) == Some(media_name(&media.key)),
            "media-size" => matches!(value, Value::Collection(dimensions)
                if dimensions.len() == 2
                    && dimensions.iter().any(|dimension| matches_dimension(dimension, "x-dimension", media.width))
                    && dimensions.iter().any(|dimension| matches_dimension(dimension, "y-dimension", media.height))),
            name => MARGINS.iter().any(|(keyword, get)| {
                *keyword == name && value.as_number(INTEGER) == Some(get(media))
            }),
        }
    })
}

fn matches_dimension(attribute: &Attribute, name: &str, length: u32) -> bool {
    attribute.name == name
        && attribute
            .single()
            .and_then(|value| value.as_number(INTEGER))
            == Some(length as i32)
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

pub(crate) fn text(name: &str, tag: u32, text: &str) -> Attribute {
    Attribute::new(name, Value::string(tag, text))
}

fn strings<'a>(name: &str, tag: u32, values: impl IntoIterator<Item = &'a str>) -> Attribute {
    Attribute::many(
        name,
        values.into_iter().map(|item| Value::string(tag, item)),
    )
}

fn number(name: &str, tag: u32, value: i32) -> Attribute {
    Attribute::new(name, Value::number(tag, value))
}
