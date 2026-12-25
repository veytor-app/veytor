//! Sandboxed document extraction (resume parsing spec §6.2, ADR 0016 A1).
//!
//! A hostile file is parsed only in a child process. [`Launcher`] starts it with an empty
//! environment and two pipes; [`child_main`] is the child's side, which isolates itself
//! ([`sandbox`]) before it reads the first byte of the document.

mod color;
pub mod docx;
mod image;
mod launcher;
pub mod pdf;
pub mod sandbox;
mod text;

pub use launcher::{ChildError, Launcher, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, TIME_LIMIT};

pub use self::image::MAX_PIXELS;
pub use text::{ExtractError, Extraction, MAX_CHARACTERS};

use std::io::{Read, Write};

use ats_core::ai::ImageFormat;

/// The formats the child extracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pdf,
    Docx,
    Jpeg,
    Png,
}

impl Format {
    /// The argument that names the format to a child.
    pub fn from_argument(name: &str) -> Option<Self> {
        match name {
            "pdf" => Some(Self::Pdf),
            "docx" => Some(Self::Docx),
            "jpeg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }
}

/// The extraction child's `handle` for [`child_main`]: what [`Launcher::extract`] reads.
pub fn answer(format: Format, document: &[u8]) -> Vec<u8> {
    let outcome = match format {
        Format::Pdf => pdf::extract(document),
        Format::Docx => docx::extract(document),
        Format::Jpeg => return image::answer(ImageFormat::Jpeg, document),
        Format::Png => return image::answer(ImageFormat::Png, document),
    };
    // Strings, numbers and unit variants always serialize; an empty answer is a failure.
    serde_json::to_vec(&outcome).unwrap_or_default()
}

/// Exit status of a child that could not isolate itself. It has read nothing.
const EXIT_NOT_ISOLATED: i32 = 71;
/// Exit status of a child that could not read its input or write its result.
const EXIT_PIPE: i32 = 74;

/// The child's side of the boundary: isolate, read the input, run `handle`, write its result.
///
/// Call it first thing in `main`, before anything starts a thread. It never returns.
pub fn child_main(handle: impl FnOnce(&[u8]) -> Vec<u8>) -> ! {
    if sandbox::enter().is_err() {
        std::process::exit(EXIT_NOT_ISOLATED);
    }
    let mut input = Vec::new();
    if std::io::stdin()
        .take(MAX_INPUT_BYTES as u64)
        .read_to_end(&mut input)
        .is_err()
    {
        std::process::exit(EXIT_PIPE);
    }
    let output = handle(&input);
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&output)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        std::process::exit(EXIT_PIPE);
    }
    std::process::exit(0);
}
