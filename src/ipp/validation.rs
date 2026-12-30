use super::media::{media_collection_matches, media_name};
use crate::job::Compression;
use crate::printer::PrinterCapabilities;

use super::attributes::{color_name, resolution_matches, sides_name};
use super::wire::{self, Attribute, BOOLEAN, INTEGER, KEYWORD, MIME, RANGE, Value};
use super::{
    ATTRIBUTES_UNSUPPORTED, BAD_REQUEST, COMPRESSION_UNSUPPORTED, CONFLICTING_ATTRIBUTES,
    IGNORED_ATTRIBUTES, OK, OperationResponse, attribute, required_string, unique_names,
    unsupported,
};

pub(super) fn validate(
    operation: &[Attribute],
    template: &[Attribute],
    capabilities: &PrinterCapabilities,
    default_format: Option<&str>,
) -> Result<OperationResponse, u16> {
    if let Some(ranges) = attribute(template, "page-ranges") {
        page_ranges(ranges)?;
    }
    let strict = match attribute(operation, "ipp-attribute-fidelity") {
        Some(attr) => match attr.single().and_then(|value| value.bytes(BOOLEAN)) {
            Some([0]) => false,
            Some([1]) => true,
            _ => return Err(BAD_REQUEST),
        },
        None => false,
    };
    if let Err(code) = compression(operation) {
        return compression_error(operation, code);
    }

    if let (Some(media), Some(media_col)) = (
        attribute(template, "media"),
        attribute(template, "media-col"),
    ) {
        return Ok(unsupported(
            CONFLICTING_ATTRIBUTES,
            [media.clone(), media_col.clone()],
        ));
    }
    let document_format = attribute(operation, "document-format")
        .and_then(Attribute::single)
        .and_then(|value| value.as_str(MIME))
        .filter(|&format| format != crate::document::AUTO)
        .or(default_format);
    let accepts_orientation = supports_orientation(capabilities, document_format);
    let mut unsupported_values = Vec::new();
    let mut invalid_media_collection = false;
    for attr in template {
        if attr.name == "overrides" && accepts_orientation {
            let parsed = super::overrides::parse(attr, capabilities)?;
            let rejected: Vec<_> = attr
                .values
                .iter()
                .zip(parsed)
                .filter_map(|(value, rule)| rule.is_none().then_some(value.clone()))
                .collect();
            if !rejected.is_empty() {
                unsupported_values.push(Attribute::many("overrides", rejected));
            }
            continue;
        }
        if attr.name == "media-col"
            && matches!(attr.single(), Some(Value::Collection(members)) if has_conflicting_media_size(members))
        {
            invalid_media_collection = true;
        }
        if !template_supported(attr, capabilities)
            || (attr.name == "orientation-requested" && !accepts_orientation)
        {
            let mut rejected = attr.clone();
            if !matches!(
                attr.name.as_str(),
                "copies"
                    | "media"
                    | "media-col"
                    | "printer-resolution"
                    | "orientation-requested"
                    | "print-color-mode"
                    | "print-quality"
                    | "print-scaling"
                    | "output-bin"
                    | "overrides"
                    | "sides"
            ) {
                rejected.values = vec![Value::scalar(wire::UNSUPPORTED_VALUE, [])];
            }
            unsupported_values.push(rejected);
        }
    }
    if unsupported_values.is_empty() {
        Ok((OK, Vec::new()))
    } else {
        let status = if strict || invalid_media_collection {
            ATTRIBUTES_UNSUPPORTED
        } else {
            IGNORED_ATTRIBUTES
        };
        Ok(unsupported(status, unsupported_values))
    }
}

pub(super) fn compression(operation: &[Attribute]) -> Result<Compression, u16> {
    let Some(attr) = attribute(operation, "compression") else {
        return Ok(Compression::None);
    };
    let name = required_string(attr, "compression", KEYWORD)?;
    Compression::SUPPORTED
        .into_iter()
        .find(|(keyword, _)| *keyword == name)
        .map(|(_, compression)| compression)
        .ok_or(COMPRESSION_UNSUPPORTED)
}

pub(super) fn compression_error(
    operation: &[Attribute],
    code: u16,
) -> Result<OperationResponse, u16> {
    if code == COMPRESSION_UNSUPPORTED
        && let Some(attr) = attribute(operation, "compression")
    {
        return Ok(unsupported(code, [attr.clone()]));
    }
    Err(code)
}

pub(super) fn supports_orientation(
    capabilities: &PrinterCapabilities,
    format: Option<&str>,
) -> bool {
    if let Some(format) = format.filter(|&format| format != crate::document::AUTO) {
        crate::document::supports_orientation(format)
    } else {
        capabilities
            .document_formats
            .iter()
            .any(|format| crate::document::supports_orientation(format))
    }
}

pub(super) fn pdl_override(
    capabilities: &PrinterCapabilities,
    format: Option<&str>,
) -> &'static str {
    use crate::document::{AUTO, attempts_pdl_override};

    let attempted = if let Some(format) = format.filter(|&format| format != AUTO) {
        attempts_pdl_override(format)
    } else {
        capabilities
            .document_formats
            .iter()
            .any(|format| attempts_pdl_override(format))
    };
    if attempted {
        "attempted"
    } else {
        "not-attempted"
    }
}

fn template_supported(attr: &Attribute, capabilities: &PrinterCapabilities) -> bool {
    if attr.name == "page-ranges" {
        return true;
    }
    let Some(value) = attr.single() else {
        return false;
    };
    match attr.name.as_str() {
        "orientation-requested" => value
            .as_number(wire::ENUM)
            .and_then(crate::job::Orientation::from_ipp)
            .is_some(),
        "copies" => value.as_number(INTEGER).is_some_and(|number| {
            let minimum = i32::from(capabilities.copies.start().get());
            let maximum = i32::from(capabilities.copies.end().get());
            (minimum..=maximum).contains(&number)
        }),
        "media" => capabilities
            .media
            .iter()
            .any(|media| value.as_str(KEYWORD) == Some(media_name(&media.key))),
        "media-col" => matches!(value, Value::Collection(members) if unique_names(members)
            && !has_conflicting_media_size(members)
            && capabilities.media.iter().any(|media| media_collection_matches(media, members))),
        "printer-resolution" => capabilities
            .resolutions
            .iter()
            .any(|dpi| resolution_matches(*dpi, value)),
        "print-color-mode" => capabilities
            .color_modes
            .iter()
            .any(|mode| value.as_str(KEYWORD) == Some(color_name(mode))),
        "print-quality" => capabilities
            .qualities
            .iter()
            .any(|quality| value.as_number(wire::ENUM) == Some(*quality as i32)),
        "print-scaling" => value
            .as_str(KEYWORD)
            .and_then(crate::job::PrintScaling::from_ipp)
            .is_some(),
        "output-bin" => capabilities
            .output_bins
            .iter()
            .any(|bin| value.as_str(KEYWORD) == Some(bin)),
        "sides" => capabilities
            .sides
            .iter()
            .any(|sides| value.as_str(KEYWORD) == Some(sides_name(sides))),
        _ => false,
    }
}

fn has_conflicting_media_size(members: &[Attribute]) -> bool {
    attribute(members, "media-size").is_some() && attribute(members, "media-size-name").is_some()
}

pub(super) fn page_ranges(
    attribute: &Attribute,
) -> Result<Vec<std::ops::RangeInclusive<u32>>, u16> {
    if attribute.values.is_empty() {
        return Err(BAD_REQUEST);
    }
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
