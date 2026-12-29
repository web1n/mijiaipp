use std::ops::RangeInclusive;

use crate::job::{Orientation, PageOverride};
use crate::printer::PrinterCapabilities;

use super::attributes::{color_name, number, text};
use super::media::media_name;
use super::validation::page_ranges;
use super::wire::{Attribute, ENUM, KEYWORD, RANGE, Value};
use super::{BAD_REQUEST, unique_names};

pub(super) const SUPPORTED: [&str; 5] = [
    "pages",
    "document-numbers",
    "media",
    "orientation-requested",
    "print-color-mode",
];

pub(super) fn parse(
    attr: &Attribute,
    caps: &PrinterCapabilities,
) -> Result<Vec<Option<PageOverride>>, u16> {
    let mut previous_document = 0;
    let mut rules = Vec::new();
    for value in &attr.values {
        let Value::Collection(members) = value else {
            return Err(BAD_REQUEST);
        };
        let [pages, rest @ ..] = members.as_slice() else {
            return Err(BAD_REQUEST);
        };
        if pages.name != "pages" || !unique_names(members) {
            return Err(BAD_REQUEST);
        }
        let pages = page_ranges(pages)?;
        let (documents, rest) = if let [attr, remaining @ ..] = rest
            && attr.name == "document-numbers"
        {
            let documents = page_ranges(attr)?;
            if *documents[0].start() <= previous_document {
                return Err(BAD_REQUEST);
            }
            previous_document = *documents.last().unwrap().end();
            (documents, remaining)
        } else {
            (Vec::new(), rest)
        };
        let (document_copies, options) = if let [attr, remaining @ ..] = rest
            && attr.name == "document-copies"
        {
            page_ranges(attr)?;
            (true, remaining)
        } else {
            (false, rest)
        };
        if options.is_empty()
            || options.iter().any(|attr| {
                matches!(
                    attr.name.as_str(),
                    "pages" | "document-numbers" | "document-copies"
                )
            })
        {
            return Err(BAD_REQUEST);
        }

        let mut rule = PageOverride {
            pages,
            document_numbers: documents,
            media: None,
            orientation: None,
            color: None,
        };
        let supported = !document_copies && options.iter().all(|attr| apply(&mut rule, attr, caps));
        rules.push(supported.then_some(rule));
    }
    Ok(rules)
}

fn apply(rule: &mut PageOverride, attr: &Attribute, caps: &PrinterCapabilities) -> bool {
    let Some(value) = attr.single() else {
        return false;
    };
    match attr.name.as_str() {
        "media" => {
            rule.media = caps
                .media
                .iter()
                .find(|media| value.as_str(KEYWORD) == Some(media_name(&media.key)))
                .map(|media| media.key.clone());
            rule.media.is_some()
        }
        "orientation-requested" => {
            rule.orientation = value.as_number(ENUM).and_then(Orientation::from_ipp);
            rule.orientation.is_some()
        }
        "print-color-mode" => {
            rule.color = caps
                .color_modes
                .iter()
                .find(|mode| value.as_str(KEYWORD) == Some(color_name(mode)))
                .copied();
            rule.color.is_some()
        }
        _ => false,
    }
}

pub(super) fn attribute(rules: &[PageOverride]) -> Option<Attribute> {
    (!rules.is_empty()).then(|| Attribute::many("overrides", rules.iter().map(collection)))
}

fn collection(rule: &PageOverride) -> Value {
    let mut members = vec![ranges("pages", &rule.pages)];
    if !rule.document_numbers.is_empty() {
        members.push(ranges("document-numbers", &rule.document_numbers));
    }
    if let Some(media) = &rule.media {
        members.push(text("media", KEYWORD, media_name(media)));
    }
    if let Some(orientation) = rule.orientation {
        members.push(number("orientation-requested", ENUM, orientation as i32));
    }
    if let Some(color) = &rule.color {
        members.push(text("print-color-mode", KEYWORD, color_name(color)));
    }
    Value::Collection(members)
}

fn ranges(name: &str, values: &[RangeInclusive<u32>]) -> Attribute {
    Attribute::many(
        name,
        values.iter().map(|range| {
            let low = (*range.start() as i32).to_be_bytes();
            let high = (*range.end() as i32).to_be_bytes();
            Value::scalar(RANGE, [low, high].concat())
        }),
    )
}
