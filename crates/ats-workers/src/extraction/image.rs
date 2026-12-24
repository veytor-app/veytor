//! A photo is decoded and re-encoded in the extraction child (resume matching spec §6.1 step 4,
//! ADR 0016 A2). Only the pixels survive: no EXIF, XMP, IPTC, ICC profile, comment, or text
//! chunk of the original is copied. The EXIF orientation is applied to the pixels first, so a
//! phone photo stays upright.

use std::io::Cursor;

use ats_core::ai::{ImageFailure, ImageFormat, MAX_IMAGE_BYTES};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{DynamicImage, ImageDecoder, ImageReader};

/// The most pixels an image may have, checked before they are allocated.
pub const MAX_PIXELS: u64 = 40_000_000;
const JPEG_QUALITY: u8 = 85;

/// The first byte of the child's answer. The image follows [`CLEAN`].
const CLEAN: u8 = 0;
const UNREADABLE: u8 = 1;
const TOO_LARGE: u8 = 2;
/// The most a child answers: the status byte and the largest image.
pub(super) const MAX_ANSWER_BYTES: usize = MAX_IMAGE_BYTES + 1;

/// The child's answer for one image.
pub(super) fn answer(format: ImageFormat, document: &[u8]) -> Vec<u8> {
    match reencode(format, document) {
        Ok(mut image) => {
            image.insert(0, CLEAN);
            image
        }
        Err(ImageFailure::TooLarge) => vec![TOO_LARGE],
        Err(_) => vec![UNREADABLE],
    }
}

/// The parent's reading of [`answer`].
pub(super) fn read_answer(mut answer: Vec<u8>) -> Option<Result<Vec<u8>, ImageFailure>> {
    match *answer.first()? {
        CLEAN => {
            answer.remove(0);
            Some(Ok(answer))
        }
        UNREADABLE => Some(Err(ImageFailure::Unreadable)),
        TOO_LARGE => Some(Err(ImageFailure::TooLarge)),
        _ => None,
    }
}

fn reencode(format: ImageFormat, document: &[u8]) -> Result<Vec<u8>, ImageFailure> {
    let codec = match format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
    };
    let unreadable = |_| ImageFailure::Unreadable;
    let mut decoder = ImageReader::with_format(Cursor::new(document), codec)
        .into_decoder()
        .map_err(unreadable)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageFailure::TooLarge);
    }
    // An orientation that cannot be read is no reason to refuse the pixels.
    let orientation = decoder.orientation().ok();
    let mut pixels = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    if let Some(orientation) = orientation {
        pixels.apply_orientation(orientation);
    }

    let mut clean = Vec::new();
    match format {
        ImageFormat::Jpeg => pixels.write_with_encoder(JpegEncoder::new_with_quality(
            &mut clean,
            JPEG_QUALITY,
        )),
        ImageFormat::Png => pixels.write_with_encoder(PngEncoder::new(&mut clean)),
    }
    .map_err(unreadable)?;
    if clean.len() > MAX_IMAGE_BYTES {
        return Err(ImageFailure::TooLarge);
    }
    Ok(clean)
}
