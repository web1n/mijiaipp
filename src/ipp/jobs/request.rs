use super::super::media::{media_collection_matches, media_name};
use crate::job::{JobOwner, Orientation, PrintScaling, PrintSettings};
use crate::printer::PrinterCapabilities;

use super::super::attributes::{color_name, resolution_matches, sides_name};
use super::super::validation::page_ranges;
use super::super::wire::{Attribute, BOOLEAN, ENUM, Group, INTEGER, KEYWORD, MIME, NAME, Value};
use super::super::{BAD_REQUEST, FORMAT_UNSUPPORTED, RequestContext, attribute, required_string};

pub(super) fn owner(
    operation: &[Attribute],
    context: &RequestContext<'_>,
) -> Result<JobOwner, u16> {
    Ok(JobOwner {
        address: context.peer,
        name: optional_string(operation, "requesting-user-name", NAME, 255)?
            .unwrap_or("anonymous")
            .into(),
    })
}

pub(super) fn format(
    operation: &[Attribute],
    capabilities: &PrinterCapabilities,
) -> Result<String, u16> {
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

pub(super) fn optional_string<'a>(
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

pub(super) fn boolean(operation: &[Attribute], name: &str) -> Result<Option<bool>, u16> {
    match attribute(operation, name) {
        None => Ok(None),
        Some(attr) => match attr.single().and_then(|value| value.bytes(BOOLEAN)) {
            Some([0]) => Ok(Some(false)),
            Some([1]) => Ok(Some(true)),
            _ => Err(BAD_REQUEST),
        },
    }
}

pub(super) fn positive_number(value: &Value) -> Option<i32> {
    value.as_number(INTEGER).filter(|number| *number > 0)
}

pub(super) fn job_ids(operation: &[Attribute]) -> Result<Option<Vec<i32>>, u16> {
    attribute(operation, "job-ids")
        .map(|attr| {
            attr.values
                .iter()
                .map(|value| positive_number(value).ok_or(BAD_REQUEST))
                .collect()
        })
        .transpose()
}

pub(super) fn optional_number(operation: &[Attribute], name: &str) -> Result<Option<i32>, u16> {
    attribute(operation, name)
        .map(|attr| attr.single().and_then(positive_number).ok_or(BAD_REQUEST))
        .transpose()
}

pub(super) fn requested<'a>(
    operation: &'a [Attribute],
    defaults: &[&'a str],
) -> Result<Vec<&'a str>, u16> {
    attribute(operation, "requested-attributes")
        .map(|attr| {
            attr.values
                .iter()
                .map(|value| value.as_str(KEYWORD).ok_or(BAD_REQUEST))
                .collect()
        })
        .unwrap_or_else(|| Ok(defaults.to_vec()))
}

pub(super) fn settings(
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
        scaling: value("print-scaling")
            .and_then(|value| value.as_str(KEYWORD))
            .and_then(PrintScaling::from_ipp),
        page_ranges: attribute(template, "page-ranges")
            .and_then(|attr| page_ranges(attr).ok())
            .unwrap_or_default(),
        overrides: attribute(template, "overrides")
            .and_then(|attr| {
                let rejected = rejected
                    .iter()
                    .find_map(|group| attribute(&group.attributes, "overrides"));
                let rules = super::super::overrides::parse(attr, caps).ok()?;
                Some(
                    attr.values
                        .iter()
                        .zip(rules)
                        .filter_map(|(value, rule)| {
                            if rejected.is_some_and(|attr| attr.values.contains(value)) {
                                None
                            } else {
                                rule
                            }
                        })
                        .collect(),
                )
            })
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
        output_bin: caps
            .output_bins
            .iter()
            .find(|bin| value("output-bin").and_then(|value| value.as_str(KEYWORD)) == Some(bin))
            .or_else(|| caps.output_bins.first())
            .cloned(),
        sides: caps
            .sides
            .iter()
            .find(|sides| value("sides").and_then(|v| v.as_str(KEYWORD)) == Some(sides_name(sides)))
            .or_else(|| caps.sides.first())
            .copied(),
    }
}
