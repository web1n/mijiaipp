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
            source: None,
            media_type: None,
        }],
        input_trays: Vec::new(),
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
        scaling: None,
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
fn auto_rotates_landscape_jpeg_onto_portrait_sheet_when_orientation_is_omitted() {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode_image(&RgbImage::from_pixel(60, 40, Rgb([10, 20, 30])))
        .unwrap();
    let settings = PrintSettings {
        orientation: None,
        scaling: None,
        copies: 1,
        page_ranges: Vec::new(),
        overrides: Vec::new(),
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
            let rgb = page.as_rgb8().unwrap();
            assert_eq!(rgb.dimensions(), (200, 300));
            // Rotated 60x40 fills the entire 200x300 sheet without top/bottom white bars
            assert!(rgb.get_pixel(100, 5).0[0] < 50);
            assert!(rgb.get_pixel(100, 295).0[0] < 50);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn fill_scaling_crops_wider_jpeg_without_white_bars() {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode_image(&RgbImage::from_pixel(160, 90, Rgb([10, 20, 30])))
        .unwrap();
    let settings = PrintSettings {
        orientation: None,
        scaling: Some(PrintScaling::Fill),
        copies: 1,
        page_ranges: Vec::new(),
        overrides: Vec::new(),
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
            let rgb = page.as_rgb8().unwrap();
            assert_eq!(rgb.dimensions(), (200, 300));
            // 16:9 image rotated and scaled with fill leaves no white margins on any edge
            assert!(rgb.get_pixel(0, 150).0[0] < 50);
            assert!(rgb.get_pixel(199, 150).0[0] < 50);
            assert!(rgb.get_pixel(100, 0).0[0] < 50);
            assert!(rgb.get_pixel(100, 299).0[0] < 50);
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

#[test]
fn pwg_raster_uses_job_media_resolution_and_color() {
    let mut capabilities = sheet_capabilities();
    capabilities.media.push(Media {
        key: "square".into(),
        width: 5_080,
        height: 5_080,
        margins: Margins::default(),
        source: None,
        media_type: None,
    });
    let dpi = NonZeroU16::new(75).unwrap();
    let resolution = Resolution {
        x_dpi: dpi,
        y_dpi: dpi,
    };
    capabilities.resolutions.push(resolution);
    let settings = PrintSettings {
        orientation: None,
        scaling: None,
        copies: 1,
        page_ranges: Vec::new(),
        overrides: Vec::new(),
        media: Some("square".into()),
        resolution: Some(resolution),
        color: Some(ColorMode::Monochrome),
        quality: None,
        output_bin: None,
        sides: None,
    };
    let mut header = [0; 1796];
    header[..10].copy_from_slice(b"PwgRaster\0");
    for (offset, value) in [
        (276, 100u32),
        (280, 100),
        (372, 200),
        (376, 300),
        (384, 8),
        (388, 24),
        (392, 600),
        (400, 19),
        (420, 3),
    ] {
        header[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    let mut raster = b"RaS2".to_vec();
    raster.extend_from_slice(&header);
    for repeated_rows in [255, 43] {
        raster.extend_from_slice(&[repeated_rows, 127, 255, 0, 0, 71, 255, 0, 0]);
    }
    let pages = render(
        Cursor::new(raster),
        PWG_RASTER,
        &settings,
        &capabilities,
        &CancellationToken::new(),
        |page| {
            let gray = page.as_luma8().unwrap();
            assert_eq!(gray.dimensions(), (150, 150));
            assert_eq!(gray.get_pixel(0, 75).0, [255]);
            assert!(gray.get_pixel(75, 75).0[0] < 255);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);
}
