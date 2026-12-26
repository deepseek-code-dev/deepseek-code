//! Validate the captured bytes before Read publishes or persists an image result.
use anyhow::{ensure, Result};
use image::{ImageDecoder, ImageFormat};
use std::io::Cursor;

/// Bounds the decoding work. Providers accept at most 8000 x 8000.
const MAX_IMAGE_PIXELS: u64 = 64_000_000;

fn check_pixels(width: u32, height: u32) -> Result<()> {
    ensure!(
        (1..=MAX_IMAGE_PIXELS).contains(&(u64::from(width) * u64::from(height))),
        "invalid dimensions or image exceeds {MAX_IMAGE_PIXELS} pixels; crop or resize it first"
    );
    Ok(())
}

pub(super) fn validate(bytes: &[u8], mime: &str) -> Result<()> {
    if mime == "image/png" {
        // A pixel decoder alone can succeed even when the final chunk is missing.
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.ignore_checksums(false);
        let header = decoder.read_header_info()?;
        check_pixels(header.width, header.height)?;
        let mut reader = decoder.read_info()?;
        while reader.next_row()?.is_some() {}
        reader.finish()?;
    } else {
        let format = ImageFormat::from_mime_type(mime)
            .ok_or_else(|| anyhow::anyhow!("unsupported format"))?;
        let decoder = image::ImageReader::with_format(Cursor::new(bytes), format).into_decoder()?;
        let (width, height) = decoder.dimensions();
        check_pixels(width, height)?;
        image::DynamicImage::from_decoder(decoder)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::read::tests::pixel;

    #[test]
    fn checks_pixels_and_complete_png_stream_before_attaching() {
        let png = pixel(ImageFormat::Png);
        for end in [12, 33, png.len() - 12, png.len() - 1] {
            assert!(validate(&png[..end], "image/png").is_err(), "length {end}");
        }
        let mut bad_pixels = png.clone();
        let idat = png.windows(4).position(|chunk| chunk == b"IDAT").unwrap();
        bad_pixels[idat + 4] ^= 0xff;
        assert!(validate(&bad_pixels, "image/png").is_err());
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Gif,
        ] {
            validate(&pixel(format), format.to_mime_type()).unwrap();
        }
    }

    #[test]
    fn rejects_large_png_dimensions_before_reading_pixels() {
        let mut bytes = Vec::new();
        png::Encoder::new(&mut bytes, 8192, 8192)
            .write_header()
            .unwrap();
        let error = validate(&bytes, "image/png").unwrap_err();
        assert!(error.to_string().contains("pixels"), "{error}");
    }
}
