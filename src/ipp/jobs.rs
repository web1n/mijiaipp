use std::time::Instant;

use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::job::{Job, JobOwner, JobState, Orientation, PrintSettings, QueueError, UploadError};
use crate::printer::{Printer, PrinterCapabilities};

use super::attributes::{
    color_name, date_time, media_collection_matches, media_name, resolution, resolution_matches,
    sides_name, text,
};
use super::wire::{
    Attribute, BOOLEAN, ENUM, Group, INTEGER, JOB, KEYWORD, MIME, NAME, NO_VALUE, RANGE, TEXT, URI,
    Value,
};
use super::{
    BAD_REQUEST, COMPRESSION_UNSUPPORTED, CONFLICTING_ATTRIBUTES, FORMAT_UNSUPPORTED,
    GET_PRINTER_ATTRIBUTES, NOT_FOUND, OK, OPERATION_UNSUPPORTED, OperationResponse,
    RequestContext, VALIDATE_JOB, attribute, required_string, target_uri, unsupported, validate,
};

pub const PRINT_JOB: u16 = 0x0002;
pub const CREATE_JOB: u16 = 0x0005;
pub const SEND_DOCUMENT: u16 = 0x0006;
const CANCEL_JOB: u16 = 0x0008;
const GET_JOB_ATTRIBUTES: u16 = 0x0009;
const GET_JOBS: u16 = 0x000a;
const CANCEL_MY_JOBS: u16 = 0x0039;
const CLOSE_JOB: u16 = 0x003b;

pub const OPERATIONS: [u16; 10] = [
    PRINT_JOB,
    VALIDATE_JOB,
    CREATE_JOB,
    SEND_DOCUMENT,
    CANCEL_JOB,
    GET_JOB_ATTRIBUTES,
    GET_JOBS,
    GET_PRINTER_ATTRIBUTES,
    CANCEL_MY_JOBS,
    CLOSE_JOB,
];

const FORBIDDEN: u16 = 0x0401;
const NOT_POSSIBLE: u16 = 0x0404;
const TOO_LARGE: u16 = 0x0408;
const INTERNAL_ERROR: u16 = 0x0500;
const NOT_ACCEPTING_JOBS: u16 = 0x0506;
const BUSY: u16 = 0x0507;
const JOB_CANCELED: u16 = 0x0508;
const MULTIPLE_DOCUMENTS: u16 = 0x0509;

pub(super) fn target(
    code: u16,
    operation: &[Attribute],
    context: &RequestContext<'_>,
) -> Result<Option<i32>, u16> {
    let attr = &operation[2];
    let job_op = matches!(
        code,
        SEND_DOCUMENT | CLOSE_JOB | CANCEL_JOB | GET_JOB_ATTRIBUTES
    );
    let path = context.queue_path;
    if attr.name == "job-uri" && job_op {
        if attribute(operation, "job-id").is_some() {
            return Err(BAD_REQUEST);
        }
        let uri = target_uri(attr, "job-uri", context.authority)?;
        let (parent, number) = uri.path().rsplit_once('/').ok_or(NOT_FOUND)?;
        if parent != path || (context.path != path && context.path != uri.path()) {
            return Err(NOT_FOUND);
        }
        return number
            .parse()
            .ok()
            .filter(|number| *number > 0)
            .map(Some)
            .ok_or(BAD_REQUEST);
    }

    let uri = target_uri(attr, "printer-uri", context.authority)?;
    if uri.path() != path {
        return Err(NOT_FOUND);
    }
    if job_op {
        let id = operation
            .get(3)
            .filter(|attribute| attribute.name == "job-id")
            .and_then(Attribute::single)
            .and_then(positive_number)
            .ok_or(BAD_REQUEST)?;
        if context.path != path && context.path != format!("{path}/{id}") {
            return Err(NOT_FOUND);
        }
        return Ok(Some(id));
    }
    if context.path != path {
        return Err(NOT_FOUND);
    }
    Ok(None)
}

pub(super) async fn printer_operation(
    code: u16,
    operation: &[Attribute],
    template: &[Attribute],
    printer: &Printer,
    context: &RequestContext<'_>,
    document: &mut (impl AsyncRead + Unpin),
) -> Result<OperationResponse, u16> {
    let owner = owner(operation, context)?;
    let capabilities = &printer.description.capabilities;
    match code {
        PRINT_JOB | CREATE_JOB => {
            if !printer.status.accepting_jobs || capabilities.document_formats.is_empty() {
                return Err(NOT_ACCEPTING_JOBS);
            }
            let selected = (code == PRINT_JOB)
                .then(|| format(operation, capabilities))
                .transpose()?;
            let (status, groups) =
                validate(operation, template, capabilities, selected.as_deref())?;
            if status >= 0x0400 {
                return Ok((status, groups));
            }
            let name = optional_string(operation, "job-name", NAME, 255)?
                .unwrap_or("Untitled")
                .to_owned();
            let document = if let Some(format) = selected {
                Some(
                    context
                        .jobs
                        .spool(document, format, &CancellationToken::new())
                        .await
                        .map_err(upload_error)?
                        .ok_or(BAD_REQUEST)?,
                )
            } else {
                None
            };
            let (status, mut groups) = if let Some(document) = &document
                && document.supplied_format == crate::document::AUTO
            {
                if !capabilities.document_formats.contains(&document.format) {
                    return Err(FORMAT_UNSUPPORTED);
                }
                validate(operation, template, capabilities, Some(&document.format))?
            } else {
                (status, groups)
            };
            if status >= 0x0400 {
                return Ok((status, groups));
            }
            let settings = settings(template, capabilities, &groups);
            let job = context
                .jobs
                .create(printer.id, name, owner, settings, document)
                .map_err(queue_error)?;
            groups.push(submission_group(&job, context));
            Ok((status, groups))
        }
        GET_JOBS => {
            let ids = job_ids(operation)?;
            if ids.is_some() {
                let conflicts: Vec<_> = operation
                    .iter()
                    .filter(|attr| {
                        matches!(
                            attr.name.as_str(),
                            "job-ids" | "limit" | "my-jobs" | "which-jobs"
                        )
                    })
                    .cloned()
                    .collect();
                if conflicts.len() > 1 {
                    return Ok(unsupported(CONFLICTING_ATTRIBUTES, conflicts));
                }
            }
            let default_scope = if ids.is_some() {
                "all"
            } else {
                "not-completed"
            };
            let scope =
                optional_string(operation, "which-jobs", KEYWORD, 255)?.unwrap_or(default_scope);
            if !matches!(
                scope,
                "not-completed"
                    | "completed"
                    | "all"
                    | "pending"
                    | "pending-held"
                    | "processing"
                    | "canceled"
                    | "aborted"
            ) {
                return Ok(unsupported(
                    super::ATTRIBUTES_UNSUPPORTED,
                    [attribute(operation, "which-jobs").unwrap().clone()],
                ));
            }
            let my_jobs = boolean(operation, "my-jobs")?.unwrap_or(false);
            let first = optional_number(operation, "first-job-id")?.unwrap_or(1);
            let limit = optional_number(operation, "limit")?.unwrap_or(i32::MAX);
            let requested = requested(operation, &["job-uri", "job-id"])?;
            let mut entries = context.jobs.list(printer.id);
            if scope == "completed" {
                entries.sort_by_key(|job| std::cmp::Reverse(job.completed));
            }
            let groups = entries
                .iter()
                .filter(|job| {
                    job.id >= first
                        && ids.as_ref().is_none_or(|ids| ids.contains(&job.id))
                        && (!my_jobs || job.owner == owner)
                        && match scope {
                            "completed" => job.state.terminal(),
                            "not-completed" => !job.state.terminal(),
                            "pending" => job.state == JobState::Pending,
                            "pending-held" => job.state == JobState::Held,
                            "processing" => job.state == JobState::Processing,
                            "canceled" => job.state == JobState::Canceled,
                            "aborted" => job.state == JobState::Aborted,
                            _ => true,
                        }
                })
                .take(limit as usize)
                .map(|job| job_group(job, capabilities, context, &requested))
                .filter(|group| !group.attributes.is_empty())
                .collect();
            Ok((OK, groups))
        }
        CANCEL_MY_JOBS => {
            let ids = job_ids(operation)?;
            if let Err(error) = context.jobs.cancel_many(printer.id, ids.as_deref(), &owner) {
                let status = queue_error(error);
                if let Some(ids) = attribute(operation, "job-ids") {
                    return Ok(unsupported(status, [ids.clone()]));
                }
                return Err(status);
            }
            Ok((OK, Vec::new()))
        }
        _ => Err(OPERATION_UNSUPPORTED),
    }
}

pub(super) async fn job_operation(
    code: u16,
    operation: &[Attribute],
    printer: &Printer,
    context: &RequestContext<'_>,
    id: i32,
    document: &mut (impl AsyncRead + Unpin),
) -> Result<OperationResponse, u16> {
    let owner = owner(operation, context)?;
    let jobs = context.jobs;
    match code {
        GET_JOB_ATTRIBUTES => {
            let job = jobs.get(printer.id, id).map_err(queue_error)?;
            let group = job_group(
                &job,
                &printer.description.capabilities,
                context,
                &requested(operation, &["all"])?,
            );
            Ok((
                OK,
                (!group.attributes.is_empty())
                    .then_some(group)
                    .into_iter()
                    .collect(),
            ))
        }
        CANCEL_JOB => {
            jobs.cancel(printer.id, id, &owner).map_err(queue_error)?;
            Ok((OK, Vec::new()))
        }
        CLOSE_JOB => {
            jobs.close(printer.id, id, &owner).map_err(queue_error)?;
            Ok((OK, Vec::new()))
        }
        SEND_DOCUMENT => {
            let last = boolean(operation, "last-document")?.ok_or(BAD_REQUEST)?;
            if let Some(compression) = attribute(operation, "compression")
                && required_string(compression, "compression", KEYWORD)? != "none"
            {
                return Ok(unsupported(COMPRESSION_UNSUPPORTED, [compression.clone()]));
            }
            let format = match format(operation, &printer.description.capabilities) {
                Err(FORMAT_UNSUPPORTED) if attribute(operation, "document-format").is_some() => {
                    return Ok(unsupported(
                        FORMAT_UNSUPPORTED,
                        [attribute(operation, "document-format").unwrap().clone()],
                    ));
                }
                result => result?,
            };
            let upload = jobs
                .begin_upload(printer.id, id, &owner)
                .map_err(queue_error)?;
            let document = jobs
                .spool(document, format, &upload.cancellation)
                .await
                .map_err(upload_error)?;
            if let Some(document) = &document
                && !printer
                    .description
                    .capabilities
                    .document_formats
                    .contains(&document.format)
            {
                return Err(FORMAT_UNSUPPORTED);
            }
            if let Some(document) = &document
                && let Some(orientation) = jobs
                    .get(printer.id, id)
                    .map_err(queue_error)?
                    .settings
                    .orientation
                && !crate::document::supports_orientation(&document.format)
            {
                return Ok(unsupported(
                    super::ATTRIBUTES_UNSUPPORTED,
                    [number("orientation-requested", ENUM, orientation as i32)],
                ));
            }
            let job = jobs.attach(&upload, document, last).map_err(queue_error)?;
            Ok((OK, vec![submission_group(&job, context)]))
        }
        _ => Err(OPERATION_UNSUPPORTED),
    }
}

fn owner(operation: &[Attribute], context: &RequestContext<'_>) -> Result<JobOwner, u16> {
    Ok(JobOwner {
        address: context.peer,
        name: optional_string(operation, "requesting-user-name", NAME, 255)?
            .unwrap_or("anonymous")
            .into(),
    })
}

fn format(operation: &[Attribute], capabilities: &PrinterCapabilities) -> Result<String, u16> {
    if let Some(format) = optional_string(operation, "document-format", MIME, 255)? {
        return capabilities
            .document_formats
            .iter()
            .find(|supported| supported.as_str() == format)
            .cloned()
            .ok_or(FORMAT_UNSUPPORTED);
    }
    capabilities
        .document_formats
        .first()
        .cloned()
        .ok_or(FORMAT_UNSUPPORTED)
}

fn optional_string<'a>(
    operation: &'a [Attribute],
    name: &str,
    tag: u32,
    limit: usize,
) -> Result<Option<&'a str>, u16> {
    attribute(operation, name)
        .map(|attr| {
            required_string(attr, name, tag).and_then(|value| {
                if value.len() > limit {
                    Err(BAD_REQUEST)
                } else {
                    Ok(value)
                }
            })
        })
        .transpose()
}

fn boolean(operation: &[Attribute], name: &str) -> Result<Option<bool>, u16> {
    match attribute(operation, name) {
        None => Ok(None),
        Some(attr) => match attr.single().and_then(|value| value.bytes(BOOLEAN)) {
            Some([0]) => Ok(Some(false)),
            Some([1]) => Ok(Some(true)),
            _ => Err(BAD_REQUEST),
        },
    }
}

fn positive_number(value: &Value) -> Option<i32> {
    value.as_number(INTEGER).filter(|number| *number > 0)
}

fn job_ids(operation: &[Attribute]) -> Result<Option<Vec<i32>>, u16> {
    attribute(operation, "job-ids")
        .map(|attr| {
            attr.values
                .iter()
                .map(|value| positive_number(value).ok_or(BAD_REQUEST))
                .collect()
        })
        .transpose()
}

fn optional_number(operation: &[Attribute], name: &str) -> Result<Option<i32>, u16> {
    attribute(operation, name)
        .map(|attr| attr.single().and_then(positive_number).ok_or(BAD_REQUEST))
        .transpose()
}

fn requested<'a>(operation: &'a [Attribute], defaults: &[&'a str]) -> Result<Vec<&'a str>, u16> {
    attribute(operation, "requested-attributes")
        .map(|attr| {
            attr.values
                .iter()
                .map(|value| value.as_str(KEYWORD).ok_or(BAD_REQUEST))
                .collect()
        })
        .unwrap_or_else(|| Ok(defaults.to_vec()))
}

fn settings(
    template: &[Attribute],
    caps: &PrinterCapabilities,
    rejected: &[Group],
) -> PrintSettings {
    let value = |name| {
        if rejected
            .iter()
            .any(|group| attribute(&group.attributes, name).is_some())
        {
            None
        } else {
            attribute(template, name).and_then(Attribute::single)
        }
    };
    let media = caps.media.iter().find(|media| {
        value("media").and_then(|v| v.as_str(KEYWORD)) == Some(media_name(&media.key))
            || matches!(value("media-col"), Some(Value::Collection(members)) if media_collection_matches(media, members))
    }).map(|media| media.key.clone());
    PrintSettings {
        orientation: value("orientation-requested")
            .and_then(|value| value.as_number(ENUM))
            .and_then(Orientation::from_ipp),
        page_ranges: attribute(template, "page-ranges")
            .and_then(|attr| page_ranges(attr).ok())
            .unwrap_or_default(),
        copies: value("copies")
            .and_then(positive_number)
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(caps.copies.start().get()),
        media,
        resolution: caps
            .resolutions
            .iter()
            .find(|dpi| value("printer-resolution").is_some_and(|v| resolution_matches(**dpi, v)))
            .copied(),
        color: caps
            .color_modes
            .iter()
            .find(|mode| {
                value("print-color-mode").and_then(|v| v.as_str(KEYWORD)) == Some(color_name(mode))
            })
            .or_else(|| caps.color_modes.first())
            .copied(),
        quality: caps
            .qualities
            .iter()
            .find(|quality| {
                value("print-quality").and_then(|v| v.as_number(ENUM)) == Some(**quality as i32)
            })
            .or_else(|| caps.qualities.first())
            .copied(),
        sides: caps
            .sides
            .iter()
            .find(|sides| value("sides").and_then(|v| v.as_str(KEYWORD)) == Some(sides_name(sides)))
            .or_else(|| caps.sides.first())
            .copied(),
    }
}

fn queue_error(error: QueueError) -> u16 {
    match error {
        QueueError::Busy => BUSY,
        QueueError::NotFound => NOT_FOUND,
        QueueError::Forbidden => FORBIDDEN,
        QueueError::NotPossible => NOT_POSSIBLE,
        QueueError::MultipleDocuments => MULTIPLE_DOCUMENTS,
        QueueError::Io(error) => {
            warn!(%error, "Unable to allocate job ID");
            INTERNAL_ERROR
        }
    }
}

fn upload_error(error: UploadError) -> u16 {
    match error {
        UploadError::TooLarge => TOO_LARGE,
        UploadError::Busy => BUSY,
        UploadError::Canceled => JOB_CANCELED,
        UploadError::UnknownFormat => FORMAT_UNSUPPORTED,
        UploadError::Io(error) => {
            warn!(%error, "Unable to spool document");
            INTERNAL_ERROR
        }
    }
}

fn submission_group(job: &Job, context: &RequestContext<'_>) -> Group {
    let message = match job.state {
        JobState::Pending => "Job is queued",
        JobState::Held => "Waiting for the document",
        JobState::Processing => "Job is printing",
        JobState::Canceled => "Job was canceled",
        JobState::Aborted => "Job was aborted",
        JobState::Completed => "Job completed successfully",
    };
    Group {
        tag: JOB,
        attributes: vec![
            text(
                "job-uri",
                URI,
                &format!("{}/{}", context.printer_uri(), job.id),
            ),
            number("job-id", INTEGER, job.id),
            number("job-state", ENUM, job.state as i32),
            text("job-state-message", TEXT, message),
            text("job-state-reasons", KEYWORD, job.reason),
        ],
    }
}

fn job_group(
    job: &Job,
    capabilities: &PrinterCapabilities,
    context: &RequestContext<'_>,
    requested: &[&str],
) -> Group {
    let mut group = submission_group(job, context);
    group.attributes.extend([
        text("job-printer-uri", URI, &context.printer_uri()),
        text("job-uuid", URI, &format!("urn:uuid:{}", job.uuid)),
        text("job-name", NAME, &job.name),
        text("job-originating-user-name", NAME, &job.owner.name),
        number("copies", INTEGER, i32::from(job.settings.copies)),
        number(
            "number-of-documents",
            INTEGER,
            i32::from(job.document_bytes.is_some()),
        ),
        timestamp("time-at-creation", context.started, Some(job.created)),
        timestamp("time-at-processing", context.started, job.processing),
        timestamp("time-at-completed", context.started, job.completed),
        date_time("date-time-at-creation", context.wall_time(job.created)),
        date_time(
            "date-time-at-processing",
            job.processing
                .and_then(|instant| context.wall_time(instant)),
        ),
        date_time(
            "date-time-at-completed",
            job.completed.and_then(|instant| context.wall_time(instant)),
        ),
        number(
            "job-printer-up-time",
            INTEGER,
            seconds(context.started, Instant::now()),
        ),
        number(
            "job-impressions-completed",
            INTEGER,
            job.impressions.unwrap_or(0).try_into().unwrap_or(i32::MAX),
        ),
    ]);
    if let Some(media) = job
        .settings
        .media
        .as_deref()
        .or_else(|| capabilities.media.first().map(|media| media.key.as_str()))
    {
        group
            .attributes
            .push(text("media", KEYWORD, media_name(media)));
    }
    if let Some(dpi) = job
        .settings
        .resolution
        .or_else(|| capabilities.resolutions.first().copied())
    {
        group
            .attributes
            .push(Attribute::new("printer-resolution", resolution(dpi)));
    }
    if let Some(color) = &job.settings.color {
        group
            .attributes
            .push(text("print-color-mode", KEYWORD, color_name(color)));
    }
    if let Some(sides) = &job.settings.sides {
        group
            .attributes
            .push(text("sides", KEYWORD, sides_name(sides)));
    }
    if let Some(quality) = job.settings.quality {
        group
            .attributes
            .push(number("print-quality", ENUM, quality as i32));
    }
    if let Some(orientation) = job.settings.orientation {
        group
            .attributes
            .push(number("orientation-requested", ENUM, orientation as i32));
    }
    if !job.settings.page_ranges.is_empty() {
        group.attributes.push(Attribute::many(
            "page-ranges",
            job.settings.page_ranges.iter().map(|range| {
                let low = (*range.start() as i32).to_be_bytes();
                let high = (*range.end() as i32).to_be_bytes();
                Value::scalar(RANGE, [low, high].concat())
            }),
        ));
    }
    if let Some(bytes) = job.document_bytes {
        group.attributes.push(number(
            "job-k-octets",
            INTEGER,
            bytes.div_ceil(1024).try_into().unwrap_or(i32::MAX),
        ));
    }
    if let Some(format) = &job.document_format {
        group
            .attributes
            .push(text("document-format-supplied", MIME, format));
    }
    group.attributes.push(Attribute::new(
        "job-impressions",
        job.impressions.map_or_else(
            || Value::scalar(NO_VALUE, []),
            |count| Value::number(INTEGER, count.try_into().unwrap_or(i32::MAX)),
        ),
    ));
    if !requested.contains(&"all") {
        group.attributes.retain(|attr| {
            let shorthand = if matches!(
                attr.name.as_str(),
                "copies"
                    | "page-ranges"
                    | "orientation-requested"
                    | "media"
                    | "printer-resolution"
                    | "print-color-mode"
                    | "print-quality"
                    | "sides"
            ) {
                "job-template"
            } else {
                "job-description"
            };
            requested.contains(&attr.name.as_str()) || requested.contains(&shorthand)
        });
    }
    group
}

fn number(name: &str, tag: u32, value: i32) -> Attribute {
    Attribute::new(name, Value::number(tag, value))
}

fn timestamp(name: &str, started: Instant, date: Option<Instant>) -> Attribute {
    date.map(|date| number(name, INTEGER, seconds(started, date)))
        .unwrap_or_else(|| Attribute::new(name, Value::scalar(NO_VALUE, [])))
}

fn seconds(started: Instant, date: Instant) -> i32 {
    date.saturating_duration_since(started)
        .as_secs()
        .saturating_add(1)
        .try_into()
        .unwrap_or(i32::MAX)
}

pub(super) fn page_ranges(
    attribute: &Attribute,
) -> Result<Vec<std::ops::RangeInclusive<u32>>, u16> {
    let mut last = 0;
    attribute
        .values
        .iter()
        .map(|value| {
            let bytes = value
                .bytes(RANGE)
                .filter(|bytes| bytes.len() == 8)
                .ok_or(BAD_REQUEST)?;
            let start = i32::from_be_bytes(bytes[..4].try_into().unwrap());
            let end = i32::from_be_bytes(bytes[4..].try_into().unwrap());
            if start <= last || end < start {
                return Err(BAD_REQUEST);
            }
            last = end;
            Ok(start as u32..=end as u32)
        })
        .collect()
}
