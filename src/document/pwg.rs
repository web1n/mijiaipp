use std::io::{self, BufRead, Read};
use std::num::NonZeroU16;

use image::{DynamicImage, GrayImage, RgbImage};
use tokio_util::sync::CancellationToken;

use crate::job::PrintSettings;
use crate::printer::{Media, PrinterCapabilities, Resolution};

use super::{
    check_canceled, check_dimensions, invalid, media_pixels, output_color, place, target_size,
};

pub(super) const FORMAT: &str = "image/pwg-raster";
pub(super) const TYPES: [&str; 4] = ["black_1", "sgray_1", "sgray_8", "srgb_8"];
const HEADER_LEN: usize = 1796;
const MAX_PAGES: u32 = 512;

pub(super) fn render(
    mut input: impl BufRead,
    settings: &PrintSettings,
    capabilities: &PrinterCapabilities,
    token: &CancellationToken,
    mut emit: impl FnMut(DynamicImage) -> io::Result<()>,
) -> io::Result<u32> {
    let mut magic = [0; 4];
    exact(&mut input, &mut magic)?;
    if &magic != b"RaS2" {
        return Err(invalid("Invalid PWG Raster sync word"));
    }
    let mut pages = 0;
    let mut selected = 0;
    while !input.fill_buf()?.is_empty() {
        check_canceled(token)?;
        pages += 1;
        if pages > MAX_PAGES {
            return Err(invalid("PWG Raster page count exceeds the limit"));
        }
        let mut header = [0; HEADER_LEN];
        exact(&mut input, &mut header)?;
        let (page, source_resolution) = Layout::parse(&header)?;
        let source_media = raster_media(page.width, page.height, source_resolution, capabilities)?;
        let include = settings.includes_page(pages);
        let result = page.read(&mut input, include, token, false)?;
        if let Some(image) = result {
            emit(apply_raster_settings(
                image,
                &source_media.key,
                source_resolution,
                settings,
                capabilities,
            )?)?;
            selected += 1;
        }
    }
    if pages == 0 {
        return Err(invalid("PWG Raster contains no pages"));
    }
    Ok(selected)
}

pub(super) fn render_urf(
    mut input: impl BufRead,
    settings: &PrintSettings,
    capabilities: &PrinterCapabilities,
    token: &CancellationToken,
    mut emit: impl FnMut(DynamicImage) -> io::Result<()>,
) -> io::Result<u32> {
    let mut file_header = [0; 12];
    exact(&mut input, &mut file_header)?;
    if !file_header.starts_with(b"UNIRAST\0") {
        return Err(invalid("Invalid Apple Raster sync word"));
    }
    let declared = u32::from_be_bytes(file_header[8..].try_into().unwrap());
    let mut pages = 0;
    let mut selected = 0;
    while !input.fill_buf()?.is_empty() {
        check_canceled(token)?;
        pages += 1;
        if pages > MAX_PAGES {
            return Err(invalid("Apple Raster page count exceeds the limit"));
        }
        let mut header = [0; 32];
        exact(&mut input, &mut header)?;
        let (page, source_resolution) = Layout::parse_urf(&header)?;
        let source_media = raster_media(page.width, page.height, source_resolution, capabilities)?;
        if let Some(image) = page.read(&mut input, settings.includes_page(pages), token, true)? {
            emit(apply_raster_settings(
                image,
                &source_media.key,
                source_resolution,
                settings,
                capabilities,
            )?)?;
            selected += 1;
        }
    }
    if pages == 0 || (declared != 0 && declared != u32::MAX && pages != declared) {
        return Err(invalid("Apple Raster page count does not match its header"));
    }
    Ok(selected)
}

#[derive(Clone, Copy)]
enum Pixels {
    Black1,
    Gray1,
    Gray8,
    Rgb8,
}

struct Layout {
    width: u32,
    height: u32,
    pixels: Pixels,
    stride: usize,
}

impl Layout {
    fn parse(header: &[u8; HEADER_LEN]) -> io::Result<(Self, Resolution)> {
        if !header.starts_with(b"PwgRaster\0") {
            return Err(invalid("Invalid PWG Raster page header"));
        }
        let field = |offset| u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap());
        let width = field(372);
        let height = field(376);
        check_dimensions(width, height)?;
        if field(272) != 0 || field(396) != 0 {
            return Err(invalid(
                "Only simplex chunked PWG Raster pages are supported",
            ));
        }
        let dpi = |offset| u16::try_from(field(offset)).ok().and_then(NonZeroU16::new);
        let resolution = Resolution {
            x_dpi: dpi(276).ok_or_else(|| invalid("Invalid PWG Raster X resolution"))?,
            y_dpi: dpi(280).ok_or_else(|| invalid("Invalid PWG Raster Y resolution"))?,
        };
        let pixels = match (field(400), field(384), field(388), field(420)) {
            (3, 1, 1, 1) => Pixels::Black1,
            (18, 1, 1, 1) => Pixels::Gray1,
            (18, 8, 8, 1) => Pixels::Gray8,
            (19, 8, 24, 3) => Pixels::Rgb8,
            _ => return Err(invalid("Unsupported PWG Raster pixel layout")),
        };
        let stride = match pixels {
            Pixels::Black1 | Pixels::Gray1 => width.div_ceil(8) as usize,
            Pixels::Gray8 => width as usize,
            Pixels::Rgb8 => width as usize * 3,
        };
        if field(392) as usize != stride {
            return Err(invalid(
                "PWG Raster row length does not match its pixel layout",
            ));
        }
        Ok((
            Self {
                width,
                height,
                pixels,
                stride,
            },
            resolution,
        ))
    }

    fn parse_urf(header: &[u8; 32]) -> io::Result<(Self, Resolution)> {
        let field =
            |offset: usize| u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap());
        let (width, height) = (field(12), field(16));
        check_dimensions(width, height)?;
        let dpi = u16::try_from(field(20))
            .ok()
            .and_then(NonZeroU16::new)
            .ok_or_else(|| invalid("Invalid Apple Raster resolution"))?;
        let resolution = Resolution {
            x_dpi: dpi,
            y_dpi: dpi,
        };
        if header[2] >= 2 {
            return Err(invalid("Only simplex Apple Raster pages are supported"));
        }
        let (pixels, samples) = match (header[0], header[1]) {
            (8, 0) => (Pixels::Gray8, 1),
            (24, 1) => (Pixels::Rgb8, 3),
            _ => return Err(invalid("Unsupported Apple Raster pixel layout")),
        };
        Ok((
            Self {
                width,
                height,
                pixels,
                stride: width as usize * samples,
            },
            resolution,
        ))
    }

    fn read(
        &self,
        input: &mut impl Read,
        include: bool,
        token: &CancellationToken,
        white_fill: bool,
    ) -> io::Result<Option<DynamicImage>> {
        let mut rows = self.height;
        let pixel_bytes = if matches!(self.pixels, Pixels::Rgb8) {
            3
        } else {
            1
        };
        let mut row = vec![0; self.stride];
        let mut page = if include {
            Vec::with_capacity(self.width as usize * self.height as usize * pixel_bytes)
        } else {
            Vec::new()
        };
        while rows != 0 {
            check_canceled(token)?;
            let repeat = u32::from(octet(input)?) + 1;
            if repeat > rows {
                return Err(invalid("PWG Raster row repetition exceeds page height"));
            }
            unpack_row(input, &mut row, pixel_bytes, white_fill)?;
            if include {
                for _ in 0..repeat {
                    match self.pixels {
                        Pixels::Black1 | Pixels::Gray1 => {
                            let inverted = matches!(self.pixels, Pixels::Black1);
                            page.extend((0..self.width as usize).map(|x| {
                                let set = row[x / 8] & (0x80 >> (x % 8)) != 0;
                                if set ^ inverted { 255 } else { 0 }
                            }));
                        }
                        _ => page.extend_from_slice(&row),
                    }
                }
            }
            rows -= repeat;
        }
        if !include {
            return Ok(None);
        }
        let image = match self.pixels {
            Pixels::Rgb8 => {
                RgbImage::from_raw(self.width, self.height, page).map(DynamicImage::ImageRgb8)
            }
            _ => GrayImage::from_raw(self.width, self.height, page).map(DynamicImage::ImageLuma8),
        };
        image
            .map(Some)
            .ok_or_else(|| invalid("Invalid PWG Raster page data length"))
    }
}

fn apply_raster_settings(
    image: DynamicImage,
    source_media: &str,
    source_resolution: Resolution,
    settings: &PrintSettings,
    capabilities: &PrinterCapabilities,
) -> io::Result<DynamicImage> {
    let media = settings.media.as_deref().unwrap_or(source_media);
    let resolution = settings.resolution.unwrap_or(source_resolution);
    if media != source_media || resolution != source_resolution {
        let sheet = target_size(Some(media), Some(resolution), capabilities)?;
        Ok(place(image, sheet, settings.color, settings.scaling))
    } else {
        Ok(output_color(image, settings.color))
    }
}

fn raster_media(
    width: u32,
    height: u32,
    resolution: Resolution,
    capabilities: &PrinterCapabilities,
) -> io::Result<&Media> {
    if !capabilities.resolutions.contains(&resolution) {
        return Err(invalid("Raster resolution is not supported by the printer"));
    }
    capabilities
        .media
        .iter()
        .find(|media| {
            let (x, y) = media_pixels(media, resolution);
            width.abs_diff(x) <= 1 && height.abs_diff(y) <= 1
        })
        .ok_or_else(|| invalid("Raster dimensions do not match supported job media"))
}

fn unpack_row(
    input: &mut impl Read,
    mut row: &mut [u8],
    pixel_bytes: usize,
    white_fill: bool,
) -> io::Result<()> {
    while !row.is_empty() {
        let code = octet(input)?;
        if code == 128 && white_fill {
            row.fill(255);
            return Ok(());
        }
        let count = match code {
            0..=127 => usize::from(code) + 1,
            129..=255 => 257 - usize::from(code),
            128 => return Err(invalid("Reserved PWG Raster run control")),
        };
        let (run, remaining) = row
            .split_at_mut_checked(count * pixel_bytes)
            .ok_or_else(|| invalid("PWG Raster run exceeds row length"))?;
        if code <= 127 {
            let mut pixel = [0; 3];
            exact(input, &mut pixel[..pixel_bytes])?;
            for sample in run.chunks_exact_mut(pixel_bytes) {
                sample.copy_from_slice(&pixel[..pixel_bytes]);
            }
        } else {
            exact(input, run)?;
        }
        row = remaining;
    }
    Ok(())
}

fn octet(input: &mut impl Read) -> io::Result<u8> {
    let mut byte = [0];
    exact(input, &mut byte)?;
    Ok(byte[0])
}

fn exact(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<()> {
    input.read_exact(buffer).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid("Truncated raster data")
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn decodes_literal_and_repeated_samples_in_one_row() {
        let data = [255, 1, 2, 3, 4, 5, 6, 1, 7, 8, 9];
        let mut row = [0; 12];
        unpack_row(&mut data.as_slice(), &mut row, 3, false).unwrap();
        assert_eq!(row, [1, 2, 3, 4, 5, 6, 7, 8, 9, 7, 8, 9]);
    }

    #[test]
    fn expands_packed_black_pixels_with_inverted_luminance() {
        let layout = Layout {
            width: 9,
            height: 2,
            pixels: Pixels::Black1,
            stride: 2,
        };
        let data = Cursor::new([1, 255, 0x80, 0x80]);
        let image = layout
            .read(
                &mut Cursor::new(data.into_inner()),
                true,
                &CancellationToken::new(),
                false,
            )
            .unwrap()
            .unwrap()
            .into_luma8();
        assert_eq!(image.dimensions(), (9, 2));
        assert_eq!(
            image.into_raw(),
            [0, 255, 255, 255, 255, 255, 255, 255, 0].repeat(2)
        );
    }

    #[test]
    fn rejects_reserved_runs_and_runs_longer_than_the_row() {
        for mut data in [&[128][..], &[2, 0][..], &[255, 0][..]] {
            assert!(unpack_row(&mut data, &mut [0; 2], 1, false).is_err());
        }
    }
}
