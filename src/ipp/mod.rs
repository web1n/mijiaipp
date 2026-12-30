mod attributes;
mod http;
mod identify;
mod jobs;
mod media;
mod overrides;
mod validation;
mod wire;

use std::collections::HashSet;
use std::io;
use std::net::IpAddr;
use std::time::Instant;

use tokio::io::{AsyncRead, AsyncReadExt};

use hyper::Uri;
use hyper::http::uri::Authority;
use time::OffsetDateTime;

use crate::backend::Backend;
use crate::job::Jobs;
use crate::printer::{ColorMode, Printer};

use attributes::{date_time, printer_attributes, text};
use validation::validate;
use wire::{
    Attribute, CHARSET, Group, Header, INTEGER, JOB, KEYWORD, LANGUAGE, MIME, OPERATION, PRINTER,
    UNSUPPORTED, URI, Value,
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
    local_port: u16,
    path: &'a str,
    queue_path: &'a str,
    peer: IpAddr,
    jobs: &'a Jobs,
    backend: &'a dyn Backend,
    started: Instant,
    started_utc: OffsetDateTime,
}

impl RequestContext<'_> {
    fn response_authority(&self) -> String {
        if self.authority.port_u16().is_some() {
            self.authority.as_str().to_owned()
        } else {
            format!("{}:{}", self.authority.host(), self.local_port)
        }
    }

    fn printer_uri(&self) -> String {
        format!("ipp://{}{}", self.response_authority(), self.queue_path)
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
    tracing::debug!(
        peer = %context.peer,
        authority = %context.authority,
        path = %context.path,
        operation = request.code,
        status,
        "IPP request handled"
    );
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
    if request.code != identify::OPERATION && !jobs::OPERATIONS.contains(&request.code) {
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
    let target = jobs::target(request.code, operation, context)?;
    if matches!(
        request.code,
        VALIDATE_JOB | jobs::PRINT_JOB | jobs::SEND_DOCUMENT
    ) && attribute(operation, "document-password").is_some()
    {
        return Ok(unsupported(
            ATTRIBUTES_UNSUPPORTED,
            [Attribute::new(
                "document-password",
                Value::scalar(wire::UNSUPPORTED_VALUE, []),
            )],
        ));
    }
    if let Some(id) = target {
        return jobs::job_operation(request.code, operation, printer, context, id, document).await;
    }
    if request.code == identify::OPERATION {
        return identify::respond(operation, printer, context.backend).await;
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
        document_format,
        identify::actions(printer, context.backend),
    );
    if let Some(speed) = capabilities.pages_per_minute {
        attributes.push(Attribute::new(
            "pages-per-minute",
            Value::number(INTEGER, i32::from(speed)),
        ));
    }
    if let Some(speed) = capabilities.color_pages_per_minute
        && capabilities.color_modes.contains(&ColorMode::Color)
    {
        attributes.push(Attribute::new(
            "pages-per-minute-color",
            Value::number(INTEGER, i32::from(speed)),
        ));
    }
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
    let response_authority = context.response_authority();
    attributes.push(text(
        "printer-more-info",
        URI,
        &format!("http://{response_authority}/about"),
    ));
    attributes.push(Attribute::many(
        "printer-icons",
        http::PRINTER_ICONS
            .map(|(path, _)| Value::scalar(URI, format!("http://{response_authority}{path}"))),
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
    let returned: Vec<&str> = attributes.iter().map(|attr| attr.name.as_str()).collect();
    tracing::debug!(
        peer = %context.peer,
        ?requested,
        returned = returned.len(),
        has_model = returned.contains(&"printer-make-and-model"),
        has_media_db = returned.contains(&"media-col-database"),
        "Served Get-Printer-Attributes"
    );
    let groups = (!attributes.is_empty()).then_some(Group {
        tag: PRINTER,
        attributes,
    });
    Ok((OK, groups.into_iter().collect()))
}

fn target_uri(
    attr: &Attribute,
    name: &str,
    authority: &Authority,
    local_port: u16,
) -> Result<Uri, u16> {
    let value = required_string(attr, name, URI)?;
    if value.contains('#') {
        return Err(BAD_REQUEST);
    }
    let uri = value.parse::<Uri>().map_err(|_| BAD_REQUEST)?;
    if uri.scheme_str() != Some("ipp") {
        return Err(URI_SCHEME_UNSUPPORTED);
    }
    let target = uri.authority().ok_or(BAD_REQUEST)?;
    if uri.query().is_some() || !compatible_authority(target, authority, local_port) {
        tracing::debug!(
            uri = %value,
            host = %authority,
            local_port,
            "Rejected IPP target URI authority"
        );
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

fn compatible_authority(target: &Authority, host: &Authority, local_port: u16) -> bool {
    if !valid_authority(target) {
        return false;
    }
    let allowed_port = host.port_u16().unwrap_or(local_port);
    target
        .port_u16()
        .is_none_or(|port| port == allowed_port || port == local_port)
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
        "print-scaling-",
        "output-bin-",
        "overrides-",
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

#[cfg(test)]
mod tests;
