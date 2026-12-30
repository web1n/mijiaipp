use std::io;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, Rgb, RgbImage};

pub(crate) const OUTPUT_WIDTH: u32 = 1040;
pub(crate) const OUTPUT_HEIGHT: u32 = 1560;
const JPEG_QUALITY: u8 = 94;

pub(crate) fn encode_photo_jpeg(page: &DynamicImage) -> io::Result<Vec<u8>> {
    let oriented = if page.width() > page.height() {
        page.rotate270()
    } else {
        page.clone()
    };
    let fitted = fit_on_white_canvas(&oriented, OUTPUT_WIDTH, OUTPUT_HEIGHT);
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut output, JPEG_QUALITY);
    encoder
        .encode_image(&fitted)
        .map_err(|error| io::Error::other(format!("Unable to encode JPEG: {error}")))?;
    Ok(output)
}

fn fit_on_white_canvas(image: &DynamicImage, width: u32, height: u32) -> RgbImage {
    let rgb = image.to_rgb8();
    if rgb.width() == width && rgb.height() == height {
        return rgb;
    }
    let scale = (f64::from(width) / f64::from(rgb.width()))
        .min(f64::from(height) / f64::from(rgb.height()));
    let scaled_w = (f64::from(rgb.width()) * scale)
        .round()
        .clamp(1.0, f64::from(width)) as u32;
    let scaled_h = (f64::from(rgb.height()) * scale)
        .round()
        .clamp(1.0, f64::from(height)) as u32;
    let resized = imageops::resize(&rgb, scaled_w, scaled_h, FilterType::Triangle);

    let mut canvas = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));
    let x = i64::from((width - scaled_w) / 2);
    let y = i64::from((height - scaled_h) / 2);
    imageops::overlay(&mut canvas, &resized, x, y);
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageReader;
    use std::io::Cursor;

    #[test]
    fn encodes_landscape_image_to_portrait_1040x1560_jpeg() {
        let src = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 300, Rgb([10, 20, 30])));
        let jpeg = encode_photo_jpeg(&src).unwrap();
        let decoded = ImageReader::new(Cursor::new(jpeg))
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.width(), OUTPUT_WIDTH);
        assert_eq!(decoded.height(), OUTPUT_HEIGHT);
    }
}
