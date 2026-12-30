use std::f64::consts::{FRAC_PI_2, PI};
use std::io::{self, Read};

use hayro::hayro_interpret::{InterpreterSettings, TransformExt};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{Affine, Rect};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use image::{DynamicImage, RgbaImage};
use tokio_util::sync::CancellationToken;

use crate::job::{Orientation, PrintScaling, PrintSettings};

use super::{check_canceled, invalid, output_color};

pub(super) const FORMAT: &str = "application/pdf";
const MAX_PAGES: usize = 512;

pub(super) fn render(
    mut source: impl Read,
    settings: &PrintSettings,
    sheet_size: impl Fn(Option<&str>) -> io::Result<(u32, u32)>,
    cancellation: &CancellationToken,
    mut emit: impl FnMut(DynamicImage) -> io::Result<()>,
) -> io::Result<u32> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    if !bytes[..bytes.len().min(1024)]
        .windows(5)
        .any(|window| window == b"%PDF-")
    {
        return Err(invalid("Invalid PDF header"));
    }
    check_canceled(cancellation)?;
    let pdf = Pdf::new(bytes).map_err(invalid)?;
    let pages = pdf.pages();
    if pages.is_empty() || pages.len() > MAX_PAGES {
        return Err(invalid("PDF page count is outside the supported range"));
    }

    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let rendering = RenderSettings::default();
    let mut selected = 0;
    for (index, page) in pages.iter().enumerate() {
        check_canceled(cancellation)?;
        let page_number = (index + 1) as u32;
        if !settings.includes_page(page_number) {
            continue;
        }
        let page_settings = settings.page_settings(page_number, pages.len() as u32);
        let sheet = sheet_size(page_settings.media)?;
        let (width, height) = (sheet.0 as u16, sheet.1 as u16);
        let (page_width, page_height) = page.render_dimensions();
        let place = placement(
            (page_width.into(), page_height.into()),
            sheet,
            page_settings.orientation,
            settings.scaling,
        )?;
        let mut context = RenderContext::new(width, height);
        render_into(
            page,
            &cache,
            &interpreter,
            &rendering,
            &mut context,
            place * page.initial_transform(true).to_kurbo(),
        );
        context.flush();
        let mut pixmap = Pixmap::new(width, height);
        context.render_with(
            &mut pixmap,
            &mut Resources::default(),
            RasterizerSettings {
                target_init: TargetInit::Clear(WHITE),
                ..RasterizerSettings::default()
            },
        );
        check_canceled(cancellation)?;
        let raster = RgbaImage::from_raw(sheet.0, sheet.1, pixmap.data_as_u8_slice().to_vec())
            .ok_or_else(|| invalid("PDF renderer produced an invalid page buffer"))?;
        emit(output_color(
            DynamicImage::ImageRgba8(raster),
            page_settings.color,
        ))?;
        selected += 1;
    }
    Ok(selected)
}

fn placement(
    (width, height): (f64, f64),
    sheet: (u32, u32),
    orientation: Option<Orientation>,
    scaling: Option<PrintScaling>,
) -> io::Result<Affine> {
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return Err(invalid("Invalid PDF page geometry"));
    }
    let effective = orientation.or_else(|| {
        (width != height && sheet.0 != sheet.1 && (width > height) != (sheet.0 > sheet.1))
            .then_some(Orientation::Landscape)
    });
    let angle = match effective {
        Some(Orientation::Landscape) => -FRAC_PI_2,
        Some(Orientation::ReverseLandscape) => FRAC_PI_2,
        Some(Orientation::ReversePortrait) => PI,
        _ => 0.0,
    };
    let rotation = Affine::rotate(angle);
    let bounds = rotation.transform_rect_bbox(Rect::new(0.0, 0.0, width, height));
    let sheet = (f64::from(sheet.0), f64::from(sheet.1));
    let scale = if scaling == Some(PrintScaling::Fill) {
        (sheet.0 / bounds.width()).max(sheet.1 / bounds.height())
    } else {
        (sheet.0 / bounds.width()).min(sheet.1 / bounds.height())
    };
    let offset = (
        (sheet.0 - bounds.width() * scale) / 2.0 - scale * bounds.x0,
        (sheet.1 - bounds.height() * scale) / 2.0 - scale * bounds.y0,
    );
    Ok(Affine::translate(offset) * Affine::scale(scale) * rotation)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn renders_only_the_selected_pdf_page_with_white_margins() {
        let settings = PrintSettings {
            orientation: Some(Orientation::Portrait),
            scaling: None,
            copies: 1,
            page_ranges: std::iter::once(2..=2).collect(),
            overrides: Vec::new(),
            media: None,
            resolution: None,
            color: None,
            quality: None,
            output_bin: None,
            sides: None,
        };
        let count = render(
            pdf_fixture().as_slice(),
            &settings,
            |_| Ok((100, 100)),
            &CancellationToken::new(),
            |image| {
                let image = image.into_rgba8();
                assert_eq!(image.dimensions(), (100, 100));
                assert_eq!(image.get_pixel(0, 0).0, [255, 255, 255, 255]);
                assert_eq!(image.get_pixel(50, 50).0, [0, 255, 0, 255]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn applies_media_orientation_and_color_to_the_last_page() {
        use crate::job::PageOverride;
        use crate::printer::ColorMode;

        let last = i32::MAX as u32;
        let settings = PrintSettings {
            orientation: None,
            scaling: None,
            copies: 1,
            page_ranges: Vec::new(),
            overrides: vec![PageOverride {
                pages: std::iter::once(last..=last).collect(),
                document_numbers: Vec::new(),
                media: Some("photo".into()),
                orientation: Some(Orientation::Landscape),
                color: Some(ColorMode::Monochrome),
            }],
            media: None,
            resolution: None,
            color: None,
            quality: None,
            output_bin: None,
            sides: None,
        };
        let mut images = Vec::new();
        let count = render(
            pdf_fixture().as_slice(),
            &settings,
            |media| {
                Ok(if media == Some("photo") {
                    (100, 200)
                } else {
                    (100, 100)
                })
            },
            &CancellationToken::new(),
            |image| {
                images.push(image);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            images[0].as_rgba8().unwrap().get_pixel(50, 50).0,
            [255, 0, 0, 255]
        );
        let second = images[1].as_luma8().unwrap();
        assert_eq!(second.dimensions(), (100, 200));
        assert!(second.get_pixel(8, 8).0[0] < 255);
    }

    #[test]
    fn auto_rotates_landscape_pdf_onto_portrait_sheet_when_orientation_is_omitted() {
        let settings = PrintSettings {
            orientation: None,
            scaling: None,
            copies: 1,
            page_ranges: std::iter::once(1..=1).collect(),
            overrides: Vec::new(),
            media: None,
            resolution: None,
            color: None,
            quality: None,
            output_bin: None,
            sides: None,
        };
        let count = render(
            pdf_fixture().as_slice(),
            &settings,
            |_| Ok((100, 200)),
            &CancellationToken::new(),
            |image| {
                let rgba = image.into_rgba8();
                assert_eq!(rgba.dimensions(), (100, 200));
                // Rotated 200x100 landscape page fills the full 100x200 portrait sheet
                assert_eq!(rgba.get_pixel(5, 5).0, [255, 0, 0, 255]);
                assert_eq!(rgba.get_pixel(50, 195).0, [255, 0, 0, 255]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn fill_scaling_covers_entire_pdf_sheet_without_white_margins() {
        let settings = PrintSettings {
            orientation: None,
            scaling: Some(PrintScaling::Fill),
            copies: 1,
            page_ranges: std::iter::once(1..=1).collect(),
            overrides: Vec::new(),
            media: None,
            resolution: None,
            color: None,
            quality: None,
            output_bin: None,
            sides: None,
        };
        let count = render(
            pdf_fixture().as_slice(),
            &settings,
            |_| Ok((100, 100)),
            &CancellationToken::new(),
            |image| {
                let rgba = image.into_rgba8();
                assert_eq!(rgba.dimensions(), (100, 100));
                // 200x100 red page scaled with fill covers corners without white bars
                assert_eq!(rgba.get_pixel(0, 0).0, [255, 0, 0, 255]);
                assert_eq!(rgba.get_pixel(99, 99).0, [255, 0, 0, 255]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    fn pdf_fixture() -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] /MediaBox [0 0 200 100] /Resources << >> >>",
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>",
            "<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>",
            "<< /Length 24 >>\nstream\n1 0 0 rg 0 0 200 100 re f\nendstream",
            "<< /Length 24 >>\nstream\n0 1 0 rg 0 0 200 100 re f\nendstream",
        ].iter().enumerate() {
            offsets.push(bytes.len());
            writeln!(bytes, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let xref = bytes.len();
        writeln!(bytes, "xref\n0 7\n0000000000 65535 f ").unwrap();
        for offset in offsets {
            writeln!(bytes, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            bytes,
            "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        bytes
    }
}
