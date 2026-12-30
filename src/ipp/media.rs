use crate::printer::{InputTray, Media};

use super::attributes::{number, text};
use super::wire::{Attribute, INTEGER, KEYWORD, NAME, OCTET_STRING, Value};

const BASE_MEDIA_MEMBERS: [&str; 8] = [
    "media-key",
    "media-size-name",
    "media-size",
    "media-source",
    "media-top-margin",
    "media-right-margin",
    "media-bottom-margin",
    "media-left-margin",
];

type Margin = (&'static str, fn(&Media) -> i32);
pub(super) const MARGINS: [Margin; 4] = [
    ("media-top-margin", |media| media.margins.top as i32),
    ("media-right-margin", |media| media.margins.right as i32),
    ("media-bottom-margin", |media| media.margins.bottom as i32),
    ("media-left-margin", |media| media.margins.left as i32),
];

pub(super) fn media_col_supported(has_type: bool) -> Vec<&'static str> {
    let mut members = BASE_MEDIA_MEMBERS.to_vec();
    if has_type {
        members.push("media-type");
    }
    members
}

pub(super) fn media_source(media: &Media) -> &str {
    media.source.as_deref().unwrap_or("main")
}

pub(super) fn media_name(key: &str) -> &str {
    match key {
        "a4" => "iso_a4_210x297mm",
        "photo-2x3" => "custom_photo-2x3_2x3in",
        key => key,
    }
}

pub(super) fn media_collection(media: &Media) -> Value {
    let mut members = vec![
        text("media-key", KEYWORD, media_name(&media.key)),
        Attribute::new("media-size", media_size(media)),
        text("media-source", KEYWORD, media_source(media)),
    ];
    members.extend(MARGINS.map(|(name, margin)| number(name, INTEGER, margin(media))));
    if let Some(media_type) = &media.media_type {
        members.push(text("media-type", KEYWORD, media_type));
    }
    Value::Collection(members)
}

pub(super) fn input_tray(tray: &InputTray, empty: bool) -> Value {
    let feed = tray.media_feed.map_or(-2, |v| v as i32);
    let xfeed = tray.media_xfeed.map_or(-2, |v| v as i32);
    let (level, status) = if empty { (0, 8) } else { (tray.level, 0) };
    Value::string(
        OCTET_STRING,
        &format!(
            "type={};mediafeed={feed};mediaxfeed={xfeed};maxcapacity={};level={level};status={status};name={};",
            tray.tray_type, tray.max_capacity, tray.name
        ),
    )
}

pub(super) fn media_size(media: &Media) -> Value {
    Value::Collection(vec![
        number("x-dimension", INTEGER, media.width as i32),
        number("y-dimension", INTEGER, media.height as i32),
    ])
}

pub(crate) fn media_collection_matches(media: &Media, members: &[Attribute]) -> bool {
    !members.is_empty() && members.iter().all(|member| {
        let Some(value) = member.single() else {
            return false;
        };
        let keyword_or_name = || value.as_str(KEYWORD).or_else(|| value.as_str(NAME));
        match member.name.as_str() {
            "media-key" | "media-size-name" => keyword_or_name() == Some(media_name(&media.key)),
            "media-source" => keyword_or_name()
                .is_some_and(|actual| actual == media_source(media) || actual == "auto"),
            "media-type" => media
                .media_type
                .as_deref()
                .is_some_and(|kind| keyword_or_name() == Some(kind)),
            "media-size" => matches!(value, Value::Collection(dimensions)
                if dimensions.len() == 2
                    && dimensions.iter().any(|dimension| matches_dimension(dimension, "x-dimension", media.width))
                    && dimensions.iter().any(|dimension| matches_dimension(dimension, "y-dimension", media.height))),
            name => MARGINS.iter().any(|(keyword, get)| {
                *keyword == name && value.as_number(INTEGER) == Some(get(media))
            }),
        }
    })
}

fn matches_dimension(attribute: &Attribute, name: &str, length: u32) -> bool {
    attribute.name == name
        && attribute
            .single()
            .and_then(|value| value.as_number(INTEGER))
            == Some(length as i32)
}
