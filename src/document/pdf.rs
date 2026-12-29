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

use crate::job::{Orientation, PrintSettings};

use super::{check_canceled, invalid, output_color};

pub(super) const FORMAT: &str = "application/pdf";
const MAX_PAGES: usize = 512;

pub(super) fn render(
    mut source: impl Read,
    settings: &PrintSettings,
    sheet: (u32, u32),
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
    let (width, height) = (sheet.0 as u16, sheet.1 as u16);
    let mut selected = 0;
    for (index, page) in pages.iter().enumerate() {
        check_canceled(cancellation)?;
        if !settings.includes_page((index + 1) as u32) {
            continue;
        }
        let (page_width, page_height) = page.render_dimensions();
        let place = placement(
            (page_width.into(), page_height.into()),
            sheet,
            settings.orientation,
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
            settings.color,
        ))?;
        selected += 1;
    }
    Ok(selected)
}

fn placement(
    (width, height): (f64, f64),
    sheet: (u32, u32),
    orientation: Option<Orientation>,
) -> io::Result<Affine> {
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return Err(invalid("Invalid PDF page geometry"));
    }
    let angle = match orientation {
        Some(Orientation::Landscape) => -FRAC_PI_2,
        Some(Orientation::ReverseLandscape) => FRAC_PI_2,
        Some(Orientation::ReversePortrait) => PI,
        _ => 0.0,
    };
    let rotation = Affine::rotate(angle);
    let bounds = rotation.transform_rect_bbox(Rect::new(0.0, 0.0, width, height));
    let sheet = (f64::from(sheet.0), f64::from(sheet.1));
    let scale = (sheet.0 / bounds.width()).min(sheet.1 / bounds.height());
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
            copies: 1,
            page_ranges: std::iter::once(2..=2).collect(),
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
            (100, 100),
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
