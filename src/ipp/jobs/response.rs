use super::super::media::media_name;
use std::time::Instant;

use crate::job::{Job, JobState};
use crate::printer::PrinterCapabilities;

use super::super::RequestContext;
use super::super::attributes::{color_name, date_time, resolution, sides_name, text};
use super::super::wire::{
    Attribute, ENUM, Group, INTEGER, JOB, KEYWORD, MIME, NAME, NO_VALUE, RANGE, TEXT, URI, Value,
};

pub(super) fn submission_group(job: &Job, context: &RequestContext<'_>) -> Group {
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

pub(super) fn job_group(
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
    if let Some(scaling) = job.settings.scaling {
        group
            .attributes
            .push(text("print-scaling", KEYWORD, scaling.as_ipp()));
    }
    if let Some(bin) = &job.settings.output_bin {
        group.attributes.push(text("output-bin", KEYWORD, bin));
    }
    group
        .attributes
        .extend(super::super::overrides::attribute(&job.settings.overrides));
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
                    | "print-scaling"
                    | "output-bin"
                    | "overrides"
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
