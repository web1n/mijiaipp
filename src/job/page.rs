use std::ops::RangeInclusive;

use crate::printer::ColorMode;

use super::{Orientation, PrintSettings};

#[derive(Clone, Debug)]
pub struct PageOverride {
    pub pages: Vec<RangeInclusive<u32>>,
    pub document_numbers: Vec<RangeInclusive<u32>>,
    pub media: Option<String>,
    pub orientation: Option<Orientation>,
    pub color: Option<ColorMode>,
}

pub(crate) struct PageSettings<'a> {
    pub media: Option<&'a str>,
    pub orientation: Option<Orientation>,
    pub color: Option<ColorMode>,
}

impl PrintSettings {
    pub(crate) fn page_settings(&self, page: u32, page_count: u32) -> PageSettings<'_> {
        let mut settings = PageSettings {
            media: self.media.as_deref(),
            orientation: self.orientation,
            color: self.color,
        };
        for rule in &self.overrides {
            let document_matches =
                rule.document_numbers.is_empty() || contains(&rule.document_numbers, 1, 1);
            if document_matches && contains(&rule.pages, page, page_count) {
                settings.media = rule.media.as_deref().or(settings.media);
                settings.orientation = rule.orientation.or(settings.orientation);
                settings.color = rule.color.or(settings.color);
            }
        }
        settings
    }
}

fn contains(ranges: &[RangeInclusive<u32>], number: u32, total: u32) -> bool {
    const LAST: u32 = i32::MAX as u32;
    const PENULTIMATE: u32 = LAST - 1;
    let resolve = |index| match index {
        LAST => total,
        PENULTIMATE => total.saturating_sub(1),
        value => value,
    };
    ranges.iter().any(|range| {
        let start = resolve(*range.start());
        start != 0 && (start..=resolve(*range.end())).contains(&number)
    })
}
