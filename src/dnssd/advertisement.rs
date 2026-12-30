use crate::printer::{ColorMode, Printer, Sides};

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Advertisement {
    pub instance: String,
    pub suffix: u32,
    pub hostname: String,
    pub txt: Vec<(&'static str, String)>,
}

impl Advertisement {
    pub fn new(printer: &Printer, instance: String, suffix: u32, port: u16) -> Self {
        let capabilities = &printer.description.capabilities;
        let hostname = format!("rustipp-{}.local", printer.id.simple());
        let mut pdl = String::new();
        for format in &capabilities.document_formats {
            if format == "application/octet-stream" || format.is_empty() {
                continue;
            }
            if pdl.len() + usize::from(!pdl.is_empty()) + format.len() > 251 {
                break;
            }
            if !pdl.is_empty() {
                pdl.push(',');
            }
            pdl.push_str(format);
        }
        let mut txt = vec![
            ("rp", printer.discovery_path.trim_start_matches('/').into()),
            ("txtvers", "1".into()),
            ("adminurl", format!("http://{hostname}:{port}/about")),
            ("UUID", printer.id.to_string()),
            (
                "ty",
                truncate(&printer.description.make_and_model, 252).into(),
            ),
            (
                "product",
                format!("({})", truncate(&printer.description.make_and_model, 245)),
            ),
            (
                "Color",
                flag(capabilities.color_modes.contains(&ColorMode::Color)),
            ),
            (
                "Duplex",
                flag(
                    capabilities
                        .sides
                        .iter()
                        .any(|sides| *sides != Sides::OneSided),
                ),
            ),
            ("pdl", pdl),
        ];
        if !printer.description.site.location.is_empty() {
            txt.push((
                "note",
                truncate(&printer.description.site.location, 250).into(),
            ));
        }
        let urf = crate::document::urf_capabilities(capabilities);
        if !urf.is_empty() {
            txt.push(("URF", urf.join(",")));
        }
        Self {
            instance,
            suffix,
            hostname: format!("{hostname}."),
            txt,
        }
    }
}

pub(super) fn instance_name(name: &str, suffix: u32) -> String {
    let mut name = name.trim().replace(char::is_control, " ");
    if name.is_empty() {
        name = "Printer".into();
    }
    let suffix = if suffix <= 1 {
        String::new()
    } else {
        format!(" ({suffix})")
    };
    format!("{}{suffix}", truncate(&name, 63 - suffix.len()))
}

fn flag(value: bool) -> String {
    if value { "T" } else { "F" }.into()
}

fn truncate(value: &str, limit: usize) -> &str {
    &value[..value.floor_char_boundary(limit)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_labels_keep_the_conflict_suffix_and_fit_the_dns_limit() {
        let original = "虚拟打印机".repeat(8);
        let instance = instance_name(&original, 2);
        assert!(instance.len() <= 63);
        let prefix = instance.strip_suffix(" (2)").unwrap();
        assert!(original.starts_with(prefix));
        assert_eq!(instance_name(" \n ", 1), "Printer");
    }
}
