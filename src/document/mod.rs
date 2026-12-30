mod pdf;
mod pwg;

use std::io::{self, BufReader};

use image::codecs::jpeg::JpegDecoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageDecoder, Limits, Rgb, RgbImage};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::job::{Document, Job, Orientation, PrintSettings};
use crate::printer::{ColorMode, Media, PrinterCapabilities, Resolution};

pub(crate) const AUTO: &str = "application/octet-stream";
pub(crate) const JPEG: &str = "image/jpeg";
pub(crate) const PDF: &str = pdf::FORMAT;
pub(crate) const URF: &str = "image/urf";
pub(crate) const PWG_RASTER: &str = pwg::FORMAT;
pub(crate) const PWG_RASTER_TYPES: [&str; 4] = pwg::TYPES;
const MAX_PIXELS: u64 = 40_000_000;
const MAX_SIDE: u32 = 16_384;
static DECODERS: Semaphore = Semaphore::const_new(2);

pub(crate) async fn prepare(
    document: &mut Document,
    job: &Job,
    capabilities: &PrinterCapabilities,
    cancellation: &CancellationToken,
) -> io::Result<u32> {
    let permit = DECODERS.acquire().await.map_err(io::Error::other)?;
    let file = document.file.try_clone().await?.into_std().await;
    let format = document.format.clone();
    let settings = job.settings.clone();
    let capabilities = capabilities.clone();
    let token = cancellation.child_token();
    let _cancel_on_drop = token.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render(
            BufReader::new(file),
            &format,
            &settings,
            &capabilities,
            &token,
            |page| {
                tracing::trace!(
                    width = page.width(),
                    height = page.height(),
                    "Prepared raster page"
                );
                Ok(())
            },
        )
    })
    .await
    .map_err(io::Error::other)?
}

fn render(
    input: impl io::BufRead + io::Seek,
    format: &str,
    settings: &PrintSettings,
    capabilities: &PrinterCapabilities,
    cancellation: &CancellationToken,
    mut emit: impl FnMut(DynamicImage) -> io::Result<()>,
) -> io::Result<u32> {
    check_canceled(cancellation)?;
    match format {
        PDF => pdf::render(
            input,
            settings,
            |media| target_size(media, settings.resolution, capabilities),
            cancellation,
            emit,
        ),
        URF => pwg::render_urf(input, settings, capabilities, cancellation, emit),
        PWG_RASTER => pwg::render(input, settings, capabilities, cancellation, emit),
        JPEG => {
            let source = decode_jpeg(input)?;
            if !settings.includes_page(1) {
                return Ok(0);
            }
            let page = settings.page_settings(1, 1);
            let sheet = target_size(page.media, settings.resolution, capabilities)?;
            check_canceled(cancellation)?;
            emit(place(orient(source, page.orientation), sheet, page.color))?;
            Ok(1)
        }
        _ => Err(invalid("Unsupported document format")),
    }
}

fn decode_jpeg(input: impl io::BufRead + io::Seek) -> io::Result<DynamicImage> {
    let mut decoder = JpegDecoder::new(input).map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(4 * MAX_PIXELS);
    decoder.set_limits(limits).map_err(invalid)?;
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut source = DynamicImage::from_decoder(decoder).map_err(invalid)?;
    source.apply_orientation(orientation);
    Ok(source)
}

fn orient(image: DynamicImage, orientation: Option<Orientation>) -> DynamicImage {
    match orientation {
        Some(Orientation::Landscape) => image.rotate270(),
        Some(Orientation::ReverseLandscape) => image.rotate90(),
        Some(Orientation::ReversePortrait) => image.rotate180(),
        _ => image,
    }
}

fn target_size(
    media: Option<&str>,
    resolution: Option<Resolution>,
    capabilities: &PrinterCapabilities,
) -> io::Result<(u32, u32)> {
    let media = media
        .and_then(|key| capabilities.media.iter().find(|media| media.key == key))
        .or_else(|| capabilities.media.first())
        .ok_or_else(|| invalid("Missing page media size"))?;
    let dpi = resolution
        .or_else(|| capabilities.resolutions.first().copied())
        .ok_or_else(|| invalid("Missing page resolution"))?;
    let (width, height) = media_pixels(media, dpi);
    check_dimensions(width, height)?;
    Ok((width, height))
}

fn media_pixels(media: &Media, dpi: Resolution) -> (u32, u32) {
    let dots = |length: u32, dpi: u16| {
        ((u64::from(length) * u64::from(dpi) + 1270) / 2540).clamp(1, u64::from(u32::MAX)) as u32
    };
    (
        dots(media.width, dpi.x_dpi.get()),
        dots(media.height, dpi.y_dpi.get()),
    )
}

fn place(
    source: DynamicImage,
    (width, height): (u32, u32),
    color: Option<ColorMode>,
) -> DynamicImage {
    let source = if source.width() == width && source.height() == height {
        source.into_rgb8()
    } else {
        source
            .resize(width, height, FilterType::Triangle)
            .into_rgb8()
    };
    let page = if source.width() == width && source.height() == height {
        source
    } else {
        let mut sheet = RgbImage::from_pixel(width, height, Rgb([255; 3]));
        let left = i64::from((width - source.width()) / 2);
        let top = i64::from((height - source.height()) / 2);
        imageops::replace(&mut sheet, &source, left, top);
        sheet
    };
    output_color(DynamicImage::ImageRgb8(page), color)
}

fn output_color(image: DynamicImage, color: Option<ColorMode>) -> DynamicImage {
    if color == Some(ColorMode::Monochrome) {
        DynamicImage::ImageLuma8(image.into_luma8())
    } else {
        image
    }
}

fn check_dimensions(width: u32, height: u32) -> io::Result<()> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(invalid("Raster dimensions exceed the page limit"));
    }
    Ok(())
}

fn check_canceled(token: &CancellationToken) -> io::Result<()> {
    if token.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Document processing was canceled",
        ));
    }
    Ok(())
}

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

pub(crate) fn detect_format(prefix: &[u8]) -> Option<&'static str> {
    if prefix.starts_with(b"RaS2") {
        Some(PWG_RASTER)
    } else if prefix.starts_with(b"UNIRAST\0") {
        Some(URF)
    } else if prefix.starts_with(b"\xff\xd8\xff") {
        Some(JPEG)
    } else if prefix.windows(5).any(|window| window == b"%PDF-") {
        Some(PDF)
    } else if !prefix.is_empty()
        && std::str::from_utf8(prefix)
            .err()
            .is_none_or(|error| error.error_len().is_none())
        && prefix
            .iter()
            .all(|&byte| byte >= 0x20 || matches!(byte, b'\n' | b'\r' | b'\t' | b'\x0c'))
    {
        Some(crate::job::TEXT)
    } else {
        None
    }
}

pub(crate) fn supports_orientation(format: &str) -> bool {
    matches!(format, JPEG | PDF)
}

pub(crate) fn urf_capabilities(capabilities: &PrinterCapabilities) -> Vec<String> {
    if !capabilities
        .document_formats
        .iter()
        .any(|format| format == URF)
    {
        return Vec::new();
    }
    let mut resolutions: Vec<_> = capabilities
        .resolutions
        .iter()
        .filter(|dpi| dpi.x_dpi == dpi.y_dpi)
        .map(|dpi| dpi.x_dpi.to_string())
        .collect();
    resolutions.dedup();
    if resolutions.is_empty() {
        return Vec::new();
    }
    let mut values = vec![
        "V1.4".into(),
        "W8".into(),
        format!("RS{}", resolutions.join("-")),
    ];
    if capabilities.color_modes.contains(&ColorMode::Color) {
        values.push("SRGB24".into());
    }
    values
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::num::NonZeroU16;

    use image::codecs::jpeg::JpegEncoder;

    use super::*;
    use crate::printer::{Margins, Sides};

    fn sheet_capabilities() -> PrinterCapabilities {
        let dpi = NonZeroU16::new(100).unwrap();
        PrinterCapabilities {
            media: vec![Media {
                key: "photo-2x3".into(),
                width: 5080,
                height: 7620,
                margins: Margins::default(),
            }],
            resolutions: vec![Resolution {
                x_dpi: dpi,
                y_dpi: dpi,
            }],
            color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
            qualities: Vec::new(),
            output_bins: Vec::new(),
            sides: vec![Sides::OneSided],
            document_formats: vec![JPEG.into()],
            copies: dpi..=dpi,
            pages_per_minute: None,
            color_pages_per_minute: None,
        }
    }

    #[test]
    fn renders_oriented_jpeg_to_selected_media_in_grayscale() {
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .encode_image(&RgbImage::from_pixel(60, 20, Rgb([0, 0, 0])))
            .unwrap();
        let settings = PrintSettings {
            orientation: None,
            copies: 1,
            page_ranges: Vec::new(),
            overrides: vec![crate::job::PageOverride {
                pages: std::iter::once(1..=1).collect(),
                document_numbers: Vec::new(),
                media: Some("photo-2x3".into()),
                orientation: Some(Orientation::Landscape),
                color: Some(ColorMode::Monochrome),
            }],
            media: None,
            resolution: None,
            color: Some(ColorMode::Color),
            quality: None,
            output_bin: None,
            sides: None,
        };
        let count = render(
            Cursor::new(jpeg),
            JPEG,
            &settings,
            &sheet_capabilities(),
            &CancellationToken::new(),
            |page| {
                let gray = page.as_luma8().unwrap();
                assert_eq!(gray.dimensions(), (200, 300));
                assert_eq!(gray.get_pixel(0, 150).0, [255]);
                assert_eq!(gray.get_pixel(100, 0).0, [0]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn rejects_invalid_jpeg() {
        assert!(decode_jpeg(Cursor::new(b"not a jpeg")).is_err());
    }
}
