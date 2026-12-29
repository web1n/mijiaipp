mod attributes;
mod http;
mod wire;

use std::collections::HashSet;
use std::io;

use hyper::Uri;
use hyper::http::uri::Authority;

use crate::printer::{Printer, PrinterCapabilities};

use attributes::{
    color_name, media_collection_matches, media_name, printer_attributes, resolution_matches,
    sides_name, text,
};
use wire::{
    Attribute, BOOLEAN, CHARSET, Group, Header, INTEGER, JOB, KEYWORD, LANGUAGE, MIME, OPERATION,
    PRINTER, UNSUPPORTED, URI, Value,
};

pub use http::serve;

const VALIDATE_JOB: u16 = 0x0004;
const GET_PRINTER_ATTRIBUTES: u16 = 0x000b;

const OK: u16 = 0x0000;
const IGNORED_ATTRIBUTES: u16 = 0x0001;
const BAD_REQUEST: u16 = 0x0400;
const NOT_FOUND: u16 = 0x0406;
const FORMAT_UNSUPPORTED: u16 = 0x040a;
const ATTRIBUTES_UNSUPPORTED: u16 = 0x040b;
const URI_SCHEME_UNSUPPORTED: u16 = 0x040c;
const CHARSET_UNSUPPORTED: u16 = 0x040d;
const CONFLICTING_ATTRIBUTES: u16 = 0x040e;
const COMPRESSION_UNSUPPORTED: u16 = 0x040f;
const OPERATION_UNSUPPORTED: u16 = 0x0501;
const VERSION_UNSUPPORTED: u16 = 0x0503;

fn respond(
    input: &[u8],
    printer: Option<&Printer>,
    authority: &Authority,
    uptime: i32,
) -> io::Result<Vec<u8>> {
    let mut input = input;
    let request = Header::read(&mut input)?;
    let version = if request.version[0] <= 1 {
        [1, 1]
    } else {
        [2, 0]
    };
    let mut groups = vec![Group {
        tag: OPERATION,
        attributes: vec![
            text("attributes-charset", CHARSET, "utf-8"),
            text("attributes-natural-language", LANGUAGE, "en"),
        ],
    }];
    let (status, extra) =
        handle(request, input, printer, authority, uptime).unwrap_or_else(|error| (error, None));
    groups.extend(extra);
    Ok(wire::encode(
        Header {
            version,
            code: status,
            id: request.id,
        },
        &groups,
    ))
}

type OperationResponse = (u16, Option<Group>);

fn handle(
    request: Header,
    mut payload: &[u8],
    printer: Option<&Printer>,
    authority: &Authority,
    uptime: i32,
) -> Result<OperationResponse, u16> {
    if request.id < 1 {
        return Err(BAD_REQUEST);
    }
    if !matches!(request.version[0], 1 | 2) {
        return Err(VERSION_UNSUPPORTED);
    }
    if !matches!(request.code, VALIDATE_JOB | GET_PRINTER_ATTRIBUTES) {
        return Err(OPERATION_UNSUPPORTED);
    }
    let groups = wire::decode_groups(&mut payload).map_err(|_| BAD_REQUEST)?;
    if !payload.is_empty() {
        return Err(BAD_REQUEST);
    }

    let (operation, template) = match groups.as_slice() {
        [operation] if operation.tag == OPERATION => (&operation.attributes[..], &[][..]),
        [operation, template]
            if request.code == VALIDATE_JOB
                && operation.tag == OPERATION
                && template.tag == JOB =>
        {
            (&operation.attributes[..], &template.attributes[..])
        }
        _ => return Err(BAD_REQUEST),
    };
    if !unique_names(operation) || !unique_names(template) {
        return Err(BAD_REQUEST);
    }
    let [charset, language, target, ..] = operation else {
        return Err(BAD_REQUEST);
    };
    let charset = required_string(charset, "attributes-charset", CHARSET)?;
    required_string(language, "attributes-natural-language", LANGUAGE)?;
    if charset != "utf-8" {
        return Err(CHARSET_UNSUPPORTED);
    }
    let target = required_string(target, "printer-uri", URI)?
        .parse::<Uri>()
        .map_err(|_| BAD_REQUEST)?;
    if target.scheme_str() != Some("ipp") {
        return Err(URI_SCHEME_UNSUPPORTED);
    }
    let printer = printer.ok_or(NOT_FOUND)?;
    let target_host = target.authority().ok_or(BAD_REQUEST)?;
    if target.path() != printer.resource_path
        || target.query().is_some()
        || !same_authority(target_host, authority)
    {
        return Err(NOT_FOUND);
    }

    if let Some(format) = attribute(operation, "document-format") {
        let mime = required_string(format, "document-format", MIME)?;
        if !printer
            .description
            .capabilities
            .document_formats
            .iter()
            .any(|supported| supported == mime)
        {
            return Ok(unsupported(FORMAT_UNSUPPORTED, [format.clone()]));
        }
    }
    if request.code == VALIDATE_JOB {
        return validate(operation, template, &printer.description.capabilities);
    }

    let mut attributes = printer_attributes(
        printer,
        &format!("ipp://{authority}{}", printer.resource_path),
        uptime,
    );
    attributes.push(text(
        "printer-more-info",
        URI,
        &format!("http://{authority}/about"),
    ));
    let requested = attribute(operation, "requested-attributes")
        .map(|attribute| {
            attribute
                .values
                .iter()
                .map(|value| {
                    value
                        .as_str(KEYWORD)
                        .filter(|value| !value.is_empty())
                        .ok_or(BAD_REQUEST)
                })
                .collect::<Result<HashSet<_>, _>>()
        })
        .transpose()?
        .unwrap_or_else(|| HashSet::from(["all"]));
    attributes.retain(|attr| {
        if attr.name == "media-col-database" {
            return requested.contains("media-col-database");
        }
        let group = if job_template_description(&attr.name) {
            "job-template"
        } else {
            "printer-description"
        };
        requested.contains("all")
            || requested.contains(attr.name.as_str())
            || requested.contains(group)
    });
    Ok((
        OK,
        (!attributes.is_empty()).then_some(Group {
            tag: PRINTER,
            attributes,
        }),
    ))
}

fn same_authority(target: &Authority, host: &Authority) -> bool {
    valid_authority(target)
        && target.host().eq_ignore_ascii_case(host.host())
        && target.port_u16().unwrap_or(631) == host.port_u16().unwrap_or(631)
}

fn valid_authority(authority: &Authority) -> bool {
    let host = authority.host();
    !host.is_empty()
        && !authority.as_str().contains('@')
        && (authority.as_str() == host || authority.port_u16().is_some_and(|port| port != 0))
}

fn required_string<'a>(attr: &'a Attribute, name: &str, tag: u32) -> Result<&'a str, u16> {
    if attr.name != name {
        return Err(BAD_REQUEST);
    }
    attr.single()
        .and_then(|value| value.as_str(tag))
        .filter(|value| !value.is_empty() && !value.contains('\0'))
        .ok_or(BAD_REQUEST)
}

fn unique_names(attributes: &[Attribute]) -> bool {
    let mut names = HashSet::new();
    attributes.iter().all(|attr| names.insert(&attr.name))
}

fn job_template_description(name: &str) -> bool {
    [
        "copies-",
        "media-",
        "printer-resolution-",
        "print-color-mode-",
        "sides-",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

fn attribute<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
    attributes.iter().find(|attr| attr.name == name)
}

fn unsupported(status: u16, attributes: impl IntoIterator<Item = Attribute>) -> OperationResponse {
    (
        status,
        Some(Group {
            tag: UNSUPPORTED,
            attributes: attributes.into_iter().collect(),
        }),
    )
}

fn validate(
    operation: &[Attribute],
    template: &[Attribute],
    capabilities: &PrinterCapabilities,
) -> Result<OperationResponse, u16> {
    let strict = match attribute(operation, "ipp-attribute-fidelity") {
        Some(attr) => match attr.single().and_then(|value| value.bytes(BOOLEAN)) {
            Some([0]) => false,
            Some([1]) => true,
            _ => return Err(BAD_REQUEST),
        },
        None => false,
    };
    if let Some(compression) = attribute(operation, "compression") {
        let value = required_string(compression, "compression", KEYWORD)?;
        if value != "none" {
            return Ok(unsupported(COMPRESSION_UNSUPPORTED, [compression.clone()]));
        }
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
    let mut unsupported_values = Vec::new();
    let mut invalid_media_collection = false;
    for attr in template {
        if attr.name == "media-col"
            && matches!(attr.single(), Some(Value::Collection(members)) if has_conflicting_media_size(members))
        {
            invalid_media_collection = true;
        }
        if !template_supported(attr, capabilities) {
            let mut rejected = attr.clone();
            if !matches!(
                attr.name.as_str(),
                "copies"
                    | "media"
                    | "media-col"
                    | "printer-resolution"
                    | "print-color-mode"
                    | "sides"
            ) {
                rejected.values = vec![Value::scalar(0x10, [])];
            }
            unsupported_values.push(rejected);
        }
    }
    if unsupported_values.is_empty() {
        Ok((OK, None))
    } else {
        let status = if strict || invalid_media_collection {
            ATTRIBUTES_UNSUPPORTED
        } else {
            IGNORED_ATTRIBUTES
        };
        Ok(unsupported(status, unsupported_values))
    }
}

fn template_supported(attr: &Attribute, capabilities: &PrinterCapabilities) -> bool {
    let Some(value) = attr.single() else {
        return false;
    };
    match attr.name.as_str() {
        "copies" => value.as_number(INTEGER).is_some_and(|number| {
            let minimum = i32::from(capabilities.copies.start().get());
            let maximum = i32::from(capabilities.copies.end().get());
            (minimum..=maximum).contains(&number)
        }),
        "media" => capabilities
            .media
            .iter()
            .any(|media| value.as_str(KEYWORD) == Some(media_name(media))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_major_version_returns_closest_version_and_original_id() {
        let header = Header {
            version: [3, 0],
            code: GET_PRINTER_ATTRIBUTES,
            id: 47,
        };
        let authority = "localhost:8631".parse().unwrap();
        let response = respond(&wire::encode(header, &[]), None, &authority, 1).unwrap();
        let actual = Header::read(&mut response.as_slice()).unwrap();
        assert_eq!(
            actual,
            Header {
                version: [2, 0],
                code: VERSION_UNSUPPORTED,
                id: 47,
            }
        );
    }

    #[test]
    fn invalid_host_port_does_not_default_to_631() {
        assert!(!valid_authority(&"printer:65536".parse().unwrap()));
        assert!(valid_authority(&"[::1]:8631".parse().unwrap()));
    }
}
