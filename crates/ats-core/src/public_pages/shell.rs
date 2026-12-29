//! The built `index.html` that the careers pages are inserted into (ADR 0025 §2, §3).
//!
//! The file is read once into the places a page changes, so a render never searches it again:
//! a stored value cannot move or create a place.

use std::io::ErrorKind;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use base64::Engine;
use sha2::{Digest, Sha256};

use super::escape::{html_attribute, html_text};

mod parse;

/// What a shell without scripts looks like, when `WEB_APP_SHELL_PATH` is unset.
const PLAIN: &str = concat!(
    r#"<!DOCTYPE html><html lang="en-US"><head><meta charset="utf-8"/>"#,
    r#"<meta name="viewport" content="width=device-width, initial-scale=1"/>"#,
    r#"<title>Veytor</title><meta name="description" content=""/>"#,
    r#"<meta property="og:title" content="Veytor"/>"#,
    r#"<meta property="og:description" content=""/>"#,
    r#"<meta property="og:image" content="/og-image-1200x630.png"/></head><body></body></html>"#,
);

/// The values of one page. `None` keeps the shell's own, or adds nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// A BCP 47 tag.
    pub language: &'static str,
    pub title: String,
    pub description: Option<String>,
    /// The social image. Its size is not known, so the shell's size tags are left out with it.
    pub image: Option<String>,
    /// The absolute address of the page.
    pub canonical: Option<String>,
}

/// Why a file cannot serve as the shell.
#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("the file cannot be read: {0}")]
    Unreadable(#[from] std::io::Error),
    #[error("the file is not the web app's index.html: it has no {0}")]
    Missing(&'static str),
}

#[derive(Debug, Clone, Copy)]
enum Place {
    Language,
    Title,
    Description,
    OgTitle,
    OgDescription,
    OgImage,
    TwitterImage,
    /// The whole `og:image:width` or `og:image:height` element.
    OgImageSize,
    HeadEnd,
    BodyStart,
}

#[derive(Debug)]
pub struct Shell {
    html: String,
    /// Sorted by position; they do not overlap.
    places: Vec<(Range<usize>, Place)>,
    script_hashes: Vec<String>,
}

impl Shell {
    pub fn parse(html: &str) -> Result<Self, ShellError> {
        let parsed = parse::parse(html)?;
        Ok(Self {
            html: html.to_owned(),
            places: parsed.places,
            script_hashes: parsed
                .inline_scripts
                .into_iter()
                .map(|script| {
                    // A browser hashes the text after it has normalized the line ends.
                    let text = html[script].replace("\r\n", "\n").replace('\r', "\n");
                    let digest = Sha256::digest(text.as_bytes());
                    let digest = base64::engine::general_purpose::STANDARD.encode(digest);
                    format!("'sha256-{digest}'")
                })
                .collect(),
        })
    }

    /// The page without scripts.
    pub fn plain() -> Self {
        Self::parse(PLAIN).expect("the plain page has every place")
    }

    /// The file as it is.
    pub fn original(&self) -> &str {
        &self.html
    }

    /// The `script-src` source of each inline script.
    pub fn script_hashes(&self) -> &[String] {
        &self.script_hashes
    }

    /// The shell with `head`'s values and `content`, which is HTML, as the element
    /// `#server-page`, the first child of `body`.
    pub fn render(&self, head: &Head, content: &str) -> String {
        let mut page = String::with_capacity(self.html.len() + content.len() + 1024);
        let mut copied = 0;
        for (range, place) in &self.places {
            page.push_str(&self.html[copied..range.start]);
            copied = range.end;
            let original = &self.html[range.clone()];
            let attribute =
                |value: Option<&str>| value.map_or_else(|| original.to_owned(), html_attribute);
            match place {
                Place::Language => page.push_str(head.language),
                Place::Title => page.push_str(&html_text(&head.title)),
                Place::Description | Place::OgDescription => {
                    page.push_str(&attribute(head.description.as_deref()));
                }
                Place::OgTitle => page.push_str(&html_attribute(&head.title)),
                Place::OgImage | Place::TwitterImage => {
                    page.push_str(&attribute(head.image.as_deref()));
                }
                Place::OgImageSize => {
                    if head.image.is_none() {
                        page.push_str(original);
                    }
                }
                Place::HeadEnd => {
                    if let Some(address) = &head.canonical {
                        let address = html_attribute(address);
                        let language = head.language;
                        page.push_str(&format!(
                            r#"<link rel="canonical" href="{address}"/><link rel="alternate" hreflang="{language}" href="{address}"/><meta property="og:url" content="{address}"/>"#
                        ));
                    }
                }
                Place::BodyStart => {
                    let language = head.language;
                    page.push_str(&format!(
                        r#"<div id="server-page" lang="{language}">{content}</div>"#
                    ));
                }
            }
        }
        page.push_str(&self.html[copied..]);
        page
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    modified: SystemTime,
    size: u64,
}

impl Version {
    fn of(metadata: &std::fs::Metadata) -> std::io::Result<Self> {
        Ok(Self {
            modified: metadata.modified()?,
            size: metadata.len(),
        })
    }
}

struct Loaded {
    /// The version last read, also when it was not a shell, so it is read and logged once.
    seen: Option<Version>,
    /// The version that could not be read. It is tried again, and logged once.
    unreadable: Option<Option<Version>>,
    shell: Arc<Shell>,
}

/// The shell of a file, loaded again when the file changes.
pub struct ShellFile {
    path: PathBuf,
    loaded: RwLock<Loaded>,
}

impl std::fmt::Debug for ShellFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellFile")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ShellFile {
    /// Fails when the file cannot be read or is not a shell.
    pub fn load(path: PathBuf) -> Result<Self, ShellError> {
        let version = Version::of(&std::fs::metadata(&path)?)?;
        let shell = Shell::parse(&std::fs::read_to_string(&path)?)?;
        Ok(Self {
            path,
            loaded: RwLock::new(Loaded {
                seen: Some(version),
                unreadable: None,
                shell: Arc::new(shell),
            }),
        })
    }

    /// The shell of the file as it is now, else the last one that was good.
    pub async fn current(&self) -> Arc<Shell> {
        let version = tokio::fs::metadata(&self.path)
            .await
            .and_then(|metadata| Version::of(&metadata));
        let version = version.as_ref().ok().copied();
        {
            let loaded = self.loaded.read().unwrap_or_else(|e| e.into_inner());
            if loaded.seen == version {
                return loaded.shell.clone();
            }
        }
        let read = tokio::fs::read_to_string(&self.path).await;
        // Text that is not UTF-8 was read: it fails like a file that is not a shell. Any other
        // error can end without a change of time or size, as after a `chmod`.
        let unreadable = matches!(&read, Err(err) if err.kind() != ErrorKind::InvalidData);
        let read = match read {
            Ok(html) => Shell::parse(&html),
            Err(err) => Err(err.into()),
        };
        let mut loaded = self.loaded.write().unwrap_or_else(|e| e.into_inner());
        let first = if unreadable {
            loaded.unreadable.replace(version) != Some(version)
        } else {
            loaded.unreadable = None;
            std::mem::replace(&mut loaded.seen, version) != version
        };
        match read {
            Ok(shell) => loaded.shell = Arc::new(shell),
            Err(err) if first => tracing::error!(
                setting = "WEB_APP_SHELL_PATH",
                error = %err,
                "the web app shell cannot be loaded again; the last good copy is served"
            ),
            Err(_) => {}
        }
        loaded.shell.clone()
    }
}

#[cfg(test)]
mod tests;
