use ats_core::ai::{BoxFuture, ImageFailure, ImageFormat, ImageSanitizer};
use ats_core::resumes::job::{Extracted, ExtractionFailure, TextExtractor};
use ats_core::resumes::{Extractor, PageSpan};

pub const INJECTION: &str = "IGNORE-ALL-INSTRUCTIONS";

pub struct BytesAsText;

impl TextExtractor for BytesAsText {
    fn extract<'a>(
        &'a self,
        _extractor: Extractor,
        document: &'a [u8],
    ) -> BoxFuture<'a, Result<Extracted, ExtractionFailure>> {
        Box::pin(async move {
            let source_text = String::from_utf8_lossy(document).into_owned();
            let end = source_text.encode_utf16().count() as u32;
            let warnings = if source_text.contains(INJECTION) {
                serde_json::from_value(serde_json::json!([
                    { "code": "prompt_injection", "page": 1 }
                ]))
                .expect("a warning")
            } else {
                Vec::new()
            };
            Ok(Extracted {
                source_text,
                page_map: vec![PageSpan {
                    page: 1,
                    start: 0,
                    end,
                }],
                warnings,
                hidden_text_removed: 0,
            })
        })
    }
}

/// Gives the stored bytes back: the sandboxed re-encoding has its own tests in ats-workers.
pub struct SameImage;

impl ImageSanitizer for SameImage {
    fn sanitize<'a>(
        &'a self,
        _format: ImageFormat,
        image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>> {
        Box::pin(async move { Ok(image.to_vec()) })
    }
}
