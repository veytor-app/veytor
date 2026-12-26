//! The metadata-free re-encoding of a photo resume through the sandboxed child (resume matching
//! spec §6.1 step 4 and §7.2; ADR 0016 A2).

#![cfg(target_os = "linux")]

use ats_core::ai::{ImageFailure, ImageFormat, ImageSanitizer, MAX_IMAGE_BYTES};
use ats_core::resumes::fixtures;
use ats_workers::extraction::{Launcher, MAX_PIXELS};
use ats_workers::resume_jobs::SandboxExtractor;
use image::{DynamicImage, ImageBuffer, ImageDecoder, ImageReader, Luma, Rgb};
use sha2::{Digest, Sha256};

/// Every committed fixture carries it in its EXIF, XMP, comment, and text chunks.
const CANARY: &[u8] = b"VEYTOR-CANARY";
const JPEG: &[u8] = include_bytes!("fixtures/resume-with-metadata.jpg");
const PNG: &[u8] = include_bytes!("fixtures/resume-with-metadata.png");

fn sanitizer() -> SandboxExtractor {
    SandboxExtractor::with(Launcher::new(env!("CARGO_BIN_EXE_ats-sandbox-probe")))
}

fn contains(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

fn dimensions(bytes: &[u8]) -> (u32, u32) {
    ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .unwrap()
        .into_decoder()
        .unwrap()
        .dimensions()
}

#[tokio::test]
async fn a_photo_keeps_its_pixels_upright_and_none_of_its_metadata() {
    let markers: [&[u8]; 8] = [
        CANARY,
        b"Exif",
        b"eXIf",
        b"ns.adobe.com/xap",
        b"XML:com.adobe.xmp",
        b"tEXt",
        b"iTXt",
        b"iCCP",
    ];
    for (format, photo) in [(ImageFormat::Jpeg, JPEG), (ImageFormat::Png, PNG)] {
        assert!(contains(photo, CANARY), "the fixture has its metadata");
        let clean = sanitizer().sanitize(format, photo).await.unwrap();
        assert_eq!(ImageFormat::of_magic(&clean), Some(format));
        assert!(clean.len() <= MAX_IMAGE_BYTES);
        for marker in markers {
            assert!(
                !contains(&clean, marker),
                "{format:?} keeps {}",
                String::from_utf8_lossy(marker)
            );
        }
        // Both fixtures are 64 by 32 with the EXIF orientation "rotate 90 degrees".
        assert_eq!(dimensions(photo), (64, 32));
        assert_eq!(dimensions(&clean), (32, 64), "{format:?}");
        // The same input always gives the same bytes.
        assert_eq!(sanitizer().sanitize(format, photo).await.unwrap(), clean);
    }
}

#[tokio::test]
async fn a_hostile_photo_fails_with_a_document_cause() {
    for format in [ImageFormat::Jpeg, ImageFormat::Png] {
        let failure = sanitizer().sanitize(format, b"not an image").await;
        assert_eq!(failure, Err(ImageFailure::Unreadable));
    }
    // One row past the pixel limit, refused from the header.
    let side = u32::try_from(MAX_PIXELS / 8_000).unwrap();
    let wide: ImageBuffer<Luma<u8>, _> = ImageBuffer::new(8_000, side + 1);
    let mut large = std::io::Cursor::new(Vec::new());
    DynamicImage::from(wide)
        .write_to(&mut large, image::ImageFormat::Png)
        .unwrap();
    let failure = sanitizer()
        .sanitize(ImageFormat::Png, large.get_ref())
        .await;
    assert_eq!(failure, Err(ImageFailure::TooLarge));
}

#[tokio::test]
async fn an_image_that_grows_past_the_limit_is_too_large() {
    // Noise in a lossy file re-encodes near its size; noise in a PNG past 10 MiB stays past it.
    let mut state = 1_u32;
    let noise: ImageBuffer<Rgb<u8>, _> = ImageBuffer::from_fn(2_200, 1_800, |_, _| {
        Rgb(std::array::from_fn(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        }))
    });
    let mut png = std::io::Cursor::new(Vec::new());
    DynamicImage::from(noise)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    assert!(png.get_ref().len() > MAX_IMAGE_BYTES);
    let failure = sanitizer().sanitize(ImageFormat::Png, png.get_ref()).await;
    assert_eq!(failure, Err(ImageFailure::TooLarge));
}

#[tokio::test]
async fn a_host_that_cannot_start_the_child_is_no_fault_of_the_photo() {
    let extractor = SandboxExtractor::with(Launcher::new("/nonexistent/veytor-extract"));
    let failure = extractor.sanitize(ImageFormat::Jpeg, JPEG).await;
    assert_eq!(failure, Err(ImageFailure::Operator));
}

/// The fake provider's `resume.ocr` rule knows exactly these bytes (ADR 0016 A9).
#[tokio::test]
async fn the_fake_provider_knows_the_sanitized_fixtures() {
    for (index, (format, photo)) in [(ImageFormat::Jpeg, JPEG), (ImageFormat::Png, PNG)]
        .into_iter()
        .enumerate()
    {
        let clean = sanitizer().sanitize(format, photo).await.unwrap();
        assert_eq!(
            hex::encode(Sha256::digest(&clean)),
            fixtures::PHOTO_DIGESTS[index],
            "{format:?}"
        );
        // The parse job's test reads these bytes without the sandbox.
        if format == ImageFormat::Png {
            assert_eq!(
                clean,
                include_bytes!("../../ats-core/tests/fixtures/resumes/photo-sanitized.png")
            );
        }
    }
}
