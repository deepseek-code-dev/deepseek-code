//! Recognition by the Vision framework of iOS and macOS, in this process and
//! without model files. iOS allows no worker process. macOS uses it with
//! `no_subprocess`, which is how this is tested on a computer.

use super::{OcrError, OcrOptions, OcrText};
use deepseek_code_ocr_protocol::{
    bounded_text, ErrorCode, Line, Region, MAX_IMAGE_PIXELS, MAX_LINES, MAX_TEXT_BYTES,
};
use image::{imageops::FilterType, DynamicImage, ImageFormat, ImageReader};
use objc2::rc::{autoreleasepool, Retained};
use objc2::AnyThread as _;
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequestTextRecognitionLevel};
use std::io::Cursor;

/// Without a list, Vision reads English only.
const LANGUAGES: [&str; 5] = ["zh-Hans", "zh-Hant", "en-US", "ja-JP", "ko-KR"];

pub(super) fn recognize(bytes: &[u8], options: &OcrOptions) -> Result<OcrText, OcrError> {
    let unsupported =
        |error: image::ImageError| OcrError::new(ErrorCode::UnsupportedInput, error.to_string());
    let reader = || {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|error| OcrError::new(ErrorCode::UnsupportedInput, error.to_string()))
    };
    let (width, height) = reader()?.into_dimensions().map_err(unsupported)?;
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(OcrError::new(
            ErrorCode::LimitExceeded,
            format!("image is {width}x{height}; at most {MAX_IMAGE_PIXELS} pixels are read"),
        ));
    }
    let rotate = options.rotate.filter(|degrees| *degrees != 0);
    let scale = options.scale.filter(|scale| *scale > 1.0);
    let (mut origin, mut applied) = ((0, 0), 1.0);
    let (mut sent_width, mut sent_height) = (width, height);
    let mut changed = None;
    let mut region = None;
    if rotate.is_some() || scale.is_some() || options.region.is_some() {
        let mut image = reader()?.decode().map_err(unsupported)?;
        if let Some(asked) = options.region {
            if asked.width == 0 || asked.height == 0 || asked.x >= width || asked.y >= height {
                return Err(OcrError::new(
                    ErrorCode::UnsupportedInput,
                    format!("region is outside the {width}x{height} image"),
                ));
            }
            let kept = Region {
                width: asked.width.min(width - asked.x),
                height: asked.height.min(height - asked.y),
                ..asked
            };
            region = Some(kept);
            origin = (kept.x, kept.y);
            image = image.crop_imm(kept.x, kept.y, kept.width, kept.height);
        }
        if let Some(scale) = scale {
            let pixels = f64::from(image.width()) * f64::from(image.height());
            let largest = (MAX_IMAGE_PIXELS as f64 / pixels).sqrt() as f32;
            applied = scale.min(largest).max(1.0);
            let size = |side: u32| (side as f32 * applied) as u32;
            image = image.resize_exact(
                size(image.width()),
                size(image.height()),
                FilterType::CatmullRom,
            );
        }
        image = match rotate {
            Some(90) => image.rotate90(),
            Some(180) => image.rotate180(),
            Some(270) => image.rotate270(),
            _ => image,
        };
        (sent_width, sent_height) = (image.width(), image.height());
        changed = Some(png(&image)?);
    }
    let mut lines = read(changed.as_deref().unwrap_or(bytes))?;
    let least = options.min_confidence.unwrap_or(0.0);
    let found = lines.len();
    lines.retain(|line| line.confidence >= least);
    let dropped_low_confidence = found - lines.len();
    if lines.is_empty() {
        return Err(OcrError::new(ErrorCode::NoText, "no text was detected"));
    }
    for line in &mut lines {
        // Vision counts from the bottom left in parts of the image. A turned
        // image keeps its own coordinates, as with the worker.
        for [x, y] in &mut line.quad {
            *x = *x * sent_width as f32 / applied;
            *y = (1.0 - *y) * sent_height as f32 / applied;
            if rotate.is_none() {
                *x += origin.0 as f32;
                *y += origin.1 as f32;
            }
        }
    }
    let more = lines.len() > MAX_LINES;
    lines.truncate(MAX_LINES);
    let (text, kept, cut) = bounded_text(&lines, MAX_TEXT_BYTES);
    lines.truncate(kept);
    Ok(OcrText {
        text,
        truncated: more || cut,
        dropped_low_confidence,
        width,
        height,
        lines,
        region,
        scale: scale.map(|_| applied),
        backend: Some("apple-vision".into()),
        applied_rotation: rotate,
        ..OcrText::default()
    })
}

fn png(image: &DynamicImage) -> Result<Vec<u8>, OcrError> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .map_err(|error| OcrError::new(ErrorCode::Internal, error.to_string()))?;
    Ok(bytes.into_inner())
}

/// The lines from top to bottom, with corners in Vision's own coordinates.
fn read(bytes: &[u8]) -> Result<Vec<Line>, OcrError> {
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(true);
        request.setRecognitionLanguages(&NSArray::from_retained_slice(
            &LANGUAGES.map(NSString::from_str),
        ));
        let data = NSData::with_bytes(bytes);
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &data,
            &NSDictionary::new(),
        );
        let requests = [Retained::into_super(Retained::into_super(request.clone()))];
        handler
            .performRequests_error(&NSArray::from_retained_slice(&requests))
            .map_err(|error| {
                OcrError::new(
                    ErrorCode::Internal,
                    error.localizedDescription().to_string(),
                )
            })?;
        let mut lines = Vec::new();
        for found in request.results().iter().flat_map(|results| results.iter()) {
            let Some(best) = found.topCandidates(1).firstObject() else {
                continue;
            };
            // SAFETY: these only read the four corners.
            let corners = unsafe {
                [
                    found.topLeft(),
                    found.topRight(),
                    found.bottomRight(),
                    found.bottomLeft(),
                ]
            };
            lines.push(Line {
                text: best.string().to_string(),
                confidence: best.confidence(),
                quad: corners.map(|corner| [corner.x as f32, corner.y as f32]),
                // SAFETY: this only reads a number.
                det_score: Some(unsafe { found.confidence() }),
            });
        }
        Ok(lines)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrService;

    const IMAGE: &[u8] = include_bytes!("../../tests/fixtures/ocr/hello-ocr.png");

    #[tokio::test]
    async fn reads_an_image_without_a_worker() {
        let service = OcrService::in_process(None);
        let whole = service.recognize(IMAGE).await.unwrap();
        assert!(whole.text.contains("Hello OCR 2048"), "{}", whole.text);
        assert!(whole.text.contains("你好世界"), "{}", whole.text);
        assert_eq!(whole.backend.as_deref(), Some("apple-vision"));
        let first = &whole.lines[0].quad;
        let middle = whole.height / 2;
        assert!(
            first[0][1] < first[3][1] && first[3][1] < middle as f32,
            "{first:?}"
        );

        let options = OcrOptions {
            region: Some(Region {
                x: 0,
                y: middle,
                width: whole.width,
                // Reaches below the image.
                height: whole.height,
            }),
            scale: Some(2.0),
            ..OcrOptions::default()
        };
        let lower = service.recognize_with(IMAGE, options).await.unwrap();
        assert!(
            !lower.text.contains("2048") && lower.text.contains("你好世界"),
            "{}",
            lower.text
        );
        assert!(
            lower.lines[0].quad[0][1] >= middle as f32,
            "{:?}",
            lower.lines[0].quad
        );
        assert!(!service.is_worker_running().await);
    }

    #[test]
    fn refuses_what_is_no_image_or_outside_it() {
        let refused = |bytes: &[u8], region| {
            let options = OcrOptions {
                region,
                ..OcrOptions::default()
            };
            recognize(bytes, &options).unwrap_err().code
        };
        assert_eq!(refused(b"text", None), ErrorCode::UnsupportedInput);
        let region = Region {
            x: 100_000,
            y: 0,
            width: 1,
            height: 1,
        };
        assert_eq!(refused(IMAGE, Some(region)), ErrorCode::UnsupportedInput);
    }
}
