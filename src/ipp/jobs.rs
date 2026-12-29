use std::time::Instant;

use tracing::warn;

use crate::job::{Job, JobOwner, JobState, QueueError};
use crate::printer::Printer;

use super::VALIDATE_JOB;
use super::attributes::text;
use super::wire::{Attribute, BOOLEAN, ENUM, Group, INTEGER, JOB, KEYWORD, MIME, NAME, URI, Value};
use super::{
    BAD_REQUEST, GET_PRINTER_ATTRIBUTES, NOT_FOUND, OK, OPERATION_UNSUPPORTED, OperationResponse,
    RequestContext, attribute, required_string, target_uri, unsupported,
};

const CANCEL_JOB: u16 = 0x0008;
const GET_JOB_ATTRIBUTES: u16 = 0x0009;
const GET_JOBS: u16 = 0x000a;
const CANCEL_MY_JOBS: u16 = 0x0039;
const CLOSE_JOB: u16 = 0x003b;

pub const OPERATIONS: [u16; 7] = [
    VALIDATE_JOB,
    CANCEL_JOB,
    GET_JOB_ATTRIBUTES,
    GET_JOBS,
    GET_PRINTER_ATTRIBUTES,
    CANCEL_MY_JOBS,
    CLOSE_JOB,
];

const FORBIDDEN: u16 = 0x0401;
const NOT_POSSIBLE: u16 = 0x0404;
const INTERNAL_ERROR: u16 = 0x0500;
const BUSY: u16 = 0x0507;
const MULTIPLE_DOCUMENTS: u16 = 0x0509;

pub(super) fn target(
    code: u16,
    operation: &[Attribute],
    printer: &Printer,
    context: &RequestContext<'_>,
) -> Result<Option<i32>, u16> {
    let attr = &operation[2];
    let job_op = matches!(code, CLOSE_JOB | CANCEL_JOB | GET_JOB_ATTRIBUTES);
    let path = printer.resource_path.as_str();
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

pub(super) fn printer_operation(
    code: u16,
    operation: &[Attribute],
    printer: &Printer,
    context: &RequestContext<'_>,
) -> Result<OperationResponse, u16> {
    let owner = owner(operation, context)?;
    match code {
        GET_JOBS => {
            let scope =
                optional_string(operation, "which-jobs", KEYWORD, 255)?.unwrap_or("not-completed");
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
                .map(|job| job_group(job, printer, context, &requested))
                .filter(|group| !group.attributes.is_empty())
                .collect();
            Ok((OK, groups))
        }
        CANCEL_MY_JOBS => {
            let ids = attribute(operation, "job-ids")
                .map(|attr| {
                    attr.values
                        .iter()
                        .map(|val| positive_number(val).ok_or(BAD_REQUEST))
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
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

pub(super) fn job_operation(
    code: u16,
    operation: &[Attribute],
    printer: &Printer,
    context: &RequestContext<'_>,
    id: i32,
) -> Result<OperationResponse, u16> {
    let owner = owner(operation, context)?;
    let jobs = context.jobs;
    match code {
        GET_JOB_ATTRIBUTES => {
            let job = jobs.get(printer.id, id).map_err(queue_error)?;
            let group = job_group(&job, printer, context, &requested(operation, &["all"])?);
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

fn job_uri(printer: &Printer, context: &RequestContext<'_>) -> String {
    format!("ipp://{}{}", context.authority, printer.resource_path)
}

fn submission_group(job: &Job, printer: &Printer, context: &RequestContext<'_>) -> Group {
    Group {
        tag: JOB,
        attributes: vec![
            text(
                "job-uri",
                URI,
                &format!("{}/{}", job_uri(printer, context), job.id),
            ),
            number("job-id", INTEGER, job.id),
            number("job-state", ENUM, job.state as i32),
            text("job-state-reasons", KEYWORD, job.reason),
        ],
    }
}

fn job_group(
    job: &Job,
    printer: &Printer,
    context: &RequestContext<'_>,
    requested: &[&str],
) -> Group {
    let mut group = submission_group(job, printer, context);
    group.attributes.extend([
        text("job-printer-uri", URI, &job_uri(printer, context)),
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
    if let Some(count) = job.impressions {
        group.attributes.push(number(
            "job-impressions",
            INTEGER,
            count.try_into().unwrap_or(i32::MAX),
        ));
    }
    if !requested.contains(&"all") {
        group.attributes.retain(|attr| {
            let shorthand = if attr.name == "copies" {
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
        .unwrap_or_else(|| Attribute::new(name, Value::scalar(0x13, [])))
}

fn seconds(started: Instant, date: Instant) -> i32 {
    date.saturating_duration_since(started)
        .as_secs()
        .saturating_add(1)
        .try_into()
        .unwrap_or(i32::MAX)
}
