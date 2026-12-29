mod attributes;
mod http;
mod jobs;
mod wire;

use std::collections::HashSet;
use std::io;
use std::net::IpAddr;
use std::time::Instant;

use tokio::io::{AsyncRead, AsyncReadExt};

use hyper::Uri;
use hyper::http::uri::Authority;
use time::OffsetDateTime;

use crate::job::Jobs;
use crate::printer::{Printer, PrinterCapabilities};

use attributes::{
    color_name, date_time, media_collection_matches, media_name, printer_attributes,
    resolution_matches, sides_name, text,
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

struct RequestContext<'a> {
    printer: Option<&'a Printer>,
    authority: &'a Authority,
    path: &'a str,
    queue_path: &'a str,
    peer: IpAddr,
    jobs: &'a Jobs,
    started: Instant,
    started_utc: OffsetDateTime,
}

impl RequestContext<'_> {
    fn printer_uri(&self) -> String {
        format!("ipp://{}{}", self.authority, self.queue_path)
    }

    fn wall_time(&self, instant: Instant) -> Option<OffsetDateTime> {
        if let Some(elapsed) = instant.checked_duration_since(self.started) {
            self.started_utc.checked_add(elapsed.try_into().ok()?)
        } else {
            self.started_utc
                .checked_sub(self.started.duration_since(instant).try_into().ok()?)
        }
    }

    fn uptime_at(&self, instant: Instant) -> i32 {
        instant
            .saturating_duration_since(self.started)
            .as_secs()
            .saturating_add(1)
            .try_into()
            .unwrap_or(i32::MAX)
    }
}

async fn respond(
    input: &[u8],
    document: &mut (impl AsyncRead + Unpin),
    context: &RequestContext<'_>,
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
    let (status, extra) = handle(request, input, document, context)
        .await
        .unwrap_or_else(|error| (error, Vec::new()));
    tracing::debug!(operation = request.code, status, "IPP request handled");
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

type OperationResponse = (u16, Vec<Group>);

async fn handle(
    request: Header,
    mut payload: &[u8],
    document: &mut (impl AsyncRead + Unpin),
    context: &RequestContext<'_>,
) -> Result<OperationResponse, u16> {
    if request.id < 1 {
        return Err(BAD_REQUEST);
    }
    if !matches!(request.version[0], 1 | 2) {
        return Err(VERSION_UNSUPPORTED);
    }
    if !jobs::OPERATIONS.contains(&request.code) {
        return Err(OPERATION_UNSUPPORTED);
    }
    let groups = wire::decode_groups(&mut payload).map_err(|_| BAD_REQUEST)?;
    if !matches!(request.code, jobs::PRINT_JOB | jobs::SEND_DOCUMENT)
        && !document_empty(document).await?
    {
        return Err(BAD_REQUEST);
    }

    let (operation, template) = match groups.as_slice() {
        [operation] if operation.tag == OPERATION => (&operation.attributes[..], &[][..]),
        [operation, template]
            if matches!(
                request.code,
                VALIDATE_JOB | jobs::PRINT_JOB | jobs::CREATE_JOB
            ) && operation.tag == OPERATION
                && template.tag == JOB =>
        {
            (&operation.attributes[..], &template.attributes[..])
        }
        _ => return Err(BAD_REQUEST),
    };
    if !unique_names(operation) || !unique_names(template) {
        return Err(BAD_REQUEST);
    }
    let [charset, language, _, ..] = operation else {
        return Err(BAD_REQUEST);
    };
    let charset = required_string(charset, "attributes-charset", CHARSET)?;
    required_string(language, "attributes-natural-language", LANGUAGE)?;
    if charset != "utf-8" {
        return Err(CHARSET_UNSUPPORTED);
    }
    let printer = context.printer.ok_or(NOT_FOUND)?;
    let authority = context.authority;
    let target = jobs::target(request.code, operation, context)?;
    if let Some(id) = target {
        return jobs::job_operation(request.code, operation, printer, context, id, document).await;
    }

    let capabilities = &printer.description.capabilities;
    let default_format = capabilities.document_formats.first().map(String::as_str);
    let document_format = if let Some(format) = attribute(operation, "document-format") {
        let mime = required_string(format, "document-format", MIME)?;
        if !capabilities
            .document_formats
            .iter()
            .any(|supported| supported == mime)
        {
            return Ok(unsupported(FORMAT_UNSUPPORTED, [format.clone()]));
        }
        Some(mime)
    } else {
        default_format
    };
    if request.code == VALIDATE_JOB {
        return validate(operation, template, capabilities, default_format);
    }
    if request.code != GET_PRINTER_ATTRIBUTES {
        return jobs::printer_operation(
            request.code,
            operation,
            template,
            printer,
            context,
            document,
        )
        .await;
    }

    let (state, state_changed_at, queued_job_count) = context.jobs.printer_status(printer);
    let mut attributes = printer_attributes(
        printer,
        &context.printer_uri(),
        context.uptime_at(Instant::now()),
        state,
        queued_job_count,
        supports_orientation(capabilities, document_format),
    );
    attributes.extend([
        Attribute::new(
            "printer-state-change-time",
            Value::number(INTEGER, context.uptime_at(state_changed_at)),
        ),
        date_time(
            "printer-state-change-date-time",
            context.wall_time(state_changed_at),
        ),
        Attribute::new(
            "printer-config-change-time",
            Value::number(INTEGER, context.uptime_at(printer.configured_at)),
        ),
        date_time(
            "printer-config-change-date-time",
            context.wall_time(printer.configured_at),
        ),
    ]);
    attributes.push(text(
        "printer-more-info",
        URI,
        &format!("http://{authority}/about"),
    ));
    attributes.push(Attribute::many(
        "printer-icons",
        http::PRINTER_ICONS
            .map(|(path, _)| Value::scalar(URI, format!("http://{authority}{path}"))),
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
    let groups = (!attributes.is_empty()).then_some(Group {
        tag: PRINTER,
        attributes,
    });
    Ok((OK, groups.into_iter().collect()))
}

fn target_uri(attr: &Attribute, name: &str, authority: &Authority) -> Result<Uri, u16> {
    let value = required_string(attr, name, URI)?;
    if value.contains('#') {
        return Err(BAD_REQUEST);
    }
    let uri = value.parse::<Uri>().map_err(|_| BAD_REQUEST)?;
    if uri.scheme_str() != Some("ipp") {
        return Err(URI_SCHEME_UNSUPPORTED);
    }
    if uri.query().is_some() || !same_authority(uri.authority().ok_or(BAD_REQUEST)?, authority) {
        return Err(NOT_FOUND);
    }
    Ok(uri)
}

async fn document_empty(document: &mut (impl AsyncRead + Unpin)) -> Result<bool, u16> {
    document
        .read(&mut [0])
        .await
        .map(|read| read == 0)
        .map_err(|_| BAD_REQUEST)
}

fn same_authority(target: &Authority, host: &Authority) -> bool {
    valid_authority(target)
        && target
            .host()
            .trim_end_matches('.')
            .eq_ignore_ascii_case(host.host().trim_end_matches('.'))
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
        "page-ranges-",
        "orientation-requested-",
        "media-",
        "printer-resolution-",
        "print-color-mode-",
        "print-quality-",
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
        vec![Group {
            tag: UNSUPPORTED,
            attributes: attributes.into_iter().collect(),
        }],
    )
}

fn validate(
    operation: &[Attribute],
    template: &[Attribute],
    capabilities: &PrinterCapabilities,
    default_format: Option<&str>,
) -> Result<OperationResponse, u16> {
    if let Some(ranges) = attribute(template, "page-ranges") {
        jobs::page_ranges(ranges)?;
    }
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
    let document_format = attribute(operation, "document-format")
        .and_then(Attribute::single)
        .and_then(|value| value.as_str(MIME))
        .filter(|&format| format != crate::document::AUTO)
        .or(default_format);
    let accepts_orientation = supports_orientation(capabilities, document_format);
    let mut unsupported_values = Vec::new();
    let mut invalid_media_collection = false;
    for attr in template {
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
                    | "sides"
            ) {
                rejected.values = vec![Value::scalar(0x10, [])];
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

fn supports_orientation(capabilities: &PrinterCapabilities, format: Option<&str>) -> bool {
    if let Some(format) = format.filter(|&format| format != crate::document::AUTO) {
        crate::document::supports_orientation(format)
    } else {
        capabilities
            .document_formats
            .iter()
            .any(|format| crate::document::supports_orientation(format))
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

    #[tokio::test]
    async fn unsupported_major_version_returns_closest_version_and_original_id() {
        let header = Header {
            version: [3, 0],
            code: GET_PRINTER_ATTRIBUTES,
            id: 47,
        };
        let authority = "localhost:8631".parse().unwrap();
        let state = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(state.path());
        let context = RequestContext {
            printer: None,
            authority: &authority,
            path: "/ipp/virtual",
            queue_path: "/ipp/virtual",
            peer: "127.0.0.1".parse().unwrap(),
            jobs: &jobs,
            started: Instant::now(),
            started_utc: OffsetDateTime::now_utc(),
        };
        let response = respond(
            &wire::encode(header, &[]),
            &mut tokio::io::empty(),
            &context,
        )
        .await
        .unwrap();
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
