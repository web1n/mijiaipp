mod request;
mod response;

use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::job::{Compression, JobState, QueueError, UploadError};
use crate::printer::Printer;

use self::request::{
    boolean, format, job_ids, optional_number, optional_string, owner, positive_number, requested,
    settings,
};
use self::response::{job_group, submission_group};
use super::validation::{compression, compression_error};
use super::wire::{Attribute, ENUM, KEYWORD, NAME, Value};
use super::{
    BAD_REQUEST, CONFLICTING_ATTRIBUTES, FORMAT_UNSUPPORTED, GET_PRINTER_ATTRIBUTES, NOT_FOUND, OK,
    OPERATION_UNSUPPORTED, OperationResponse, RequestContext, VALIDATE_JOB, attribute, target_uri,
    unsupported, validate,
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
const COMPRESSION_ERROR: u16 = 0x0410;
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
        let uri = target_uri(attr, "job-uri", context.authority, context.local_port)?;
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

    let uri = target_uri(attr, "printer-uri", context.authority, context.local_port)?;
    let uri_path = uri.path().trim_end_matches('/');
    if uri_path != path {
        tracing::debug!(uri_path, queue_path = path, "IPP printer-uri path mismatch");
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
            let compression = match compression(operation) {
                Ok(compression) => compression,
                Err(code) => return compression_error(operation, code),
            };
            let (status, groups) =
                validate(operation, template, capabilities, selected.as_deref())?;
            if status >= 0x0400 && (selected.is_none() || matches!(compression, Compression::None))
            {
                return Ok((status, groups));
            }
            let name = optional_string(operation, "job-name", NAME, 255)?
                .unwrap_or("Untitled")
                .to_owned();
            let document = if let Some(format) = selected {
                Some(
                    context
                        .jobs
                        .spool(document, format, &CancellationToken::new(), compression)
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
            let compression = match compression(operation) {
                Ok(compression) => compression,
                Err(code) => return compression_error(operation, code),
            };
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
                .spool(document, format, &upload.cancellation, compression)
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
                && !crate::document::supports_orientation(&document.format)
            {
                let settings = jobs.get(printer.id, id).map_err(queue_error)?.settings;
                let mut rejected: Vec<_> = settings
                    .orientation
                    .map(|orientation| {
                        Attribute::new(
                            "orientation-requested",
                            Value::number(ENUM, orientation as i32),
                        )
                    })
                    .into_iter()
                    .collect();
                rejected.extend(super::overrides::attribute(&settings.overrides));
                if !rejected.is_empty() {
                    return Ok(unsupported(super::ATTRIBUTES_UNSUPPORTED, rejected));
                }
            }
            let job = jobs.attach(&upload, document, last).map_err(queue_error)?;
            Ok((OK, vec![submission_group(&job, context)]))
        }
        _ => Err(OPERATION_UNSUPPORTED),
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
        UploadError::Compression => COMPRESSION_ERROR,
        UploadError::Io(error) => {
            warn!(%error, "Unable to spool document");
            INTERNAL_ERROR
        }
    }
}
