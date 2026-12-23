//! Resume parsing spec §6.2: DOCX text extraction and the hidden text rules on runs.

use std::io::Write as _;

use ats_workers::extraction::{ExtractError, docx};
use zip::write::SimpleFileOptions;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in parts {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn document(body: &str) -> String {
    format!(r#"<w:document xmlns:w="{W}"><w:body>{body}</w:body></w:document>"#)
}

fn run(properties: &str, text: &str) -> String {
    format!(r#"<w:r><w:rPr>{properties}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn paragraph(content: &str) -> String {
    format!("<w:p>{content}</w:p>")
}

fn cell(fill: &str, content: &str) -> String {
    format!(
        r#"<w:tbl><w:tr><w:tc><w:tcPr><w:shd w:val="clear" w:fill="{fill}"/></w:tcPr>{content}</w:tc></w:tr></w:tbl>"#
    )
}

/// A visible line, then `hidden` as its own paragraph.
fn assert_hidden(hidden: &str) {
    let body = paragraph(&run("", "Seen")) + hidden;
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    assert_eq!(extraction.source_text, "Seen", "{hidden}");
    assert_eq!(extraction.hidden_text_removed, 6, "{hidden}");
    assert_eq!(extraction.hidden_text, "Secret", "{hidden}");
}

fn assert_kept(kept: &str) {
    let extraction = docx::extract(&package(&[("word/document.xml", &document(kept))])).unwrap();
    assert_eq!(extraction.source_text, "Secret", "{kept}");
    assert_eq!(extraction.hidden_text_removed, 0, "{kept}");
}

#[test]
fn text_is_read_by_paragraph_with_tabs_and_breaks() {
    let body = paragraph(&(run("", "Ada ") + &run("<w:b/>", "Lovelace")))
        + &paragraph("<w:r><w:t>A</w:t><w:tab/><w:t>B</w:t><w:br/><w:t>C</w:t></w:r>")
        + &paragraph(r#"<w:del><w:r><w:delText>gone</w:delText></w:r></w:del>"#);
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    assert_eq!(extraction.source_text, "Ada Lovelace\nA\tB\nC");
}

#[test]
fn hidden_runs_are_removed() {
    for properties in [
        "<w:vanish/>",
        "<w:specVanish/>",
        r#"<w:color w:val="FEFEFE"/>"#,
        r#"<w:sz w:val="6"/>"#,
        r#"<w:w w:val="1"/>"#,
    ] {
        assert_hidden(&paragraph(&run(properties, "Secret")));
    }
    assert_hidden(&cell(
        "1F3A5F",
        &paragraph(&run(r#"<w:color w:val="1F3A5F"/>"#, "Secret")),
    ));
}

#[test]
fn legible_runs_are_kept() {
    for properties in [
        r#"<w:color w:val="999999"/>"#,
        r#"<w:color w:val="CCCCCC"/>"#,
        r#"<w:sz w:val="12"/>"#,
        r#"<w:vanish w:val="0"/>"#,
        r#"<w:color w:val="FFFFFF"/><w:shd w:val="clear" w:fill="000000"/>"#,
        r#"<w:color w:val="FFFFFF"/><w:highlight w:val="darkBlue"/>"#,
    ] {
        assert_kept(&paragraph(&run(properties, "Secret")));
    }
    assert_kept(&cell(
        "000000",
        &paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, "Secret")),
    ));
}

#[test]
fn properties_resolve_through_defaults_and_styles() {
    let styles = format!(
        r#"<w:styles xmlns:w="{W}">
        <w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
        <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr><w:color w:val="000000"/></w:rPr></w:style>
        <w:style w:type="character" w:styleId="Unseen"><w:rPr><w:vanish/></w:rPr></w:style>
        <w:style w:type="paragraph" w:styleId="Ghost"><w:rPr><w:vanish/></w:rPr></w:style>
        <w:style w:type="character" w:styleId="Tiny"><w:rPr><w:sz w:val="6"/></w:rPr></w:style>
        <w:style w:type="character" w:styleId="Tinier"><w:basedOn w:val="Tiny"/></w:style>
        </w:styles>"#
    );
    let body = paragraph(&run("", "Seen"))
        + &paragraph(&(r#"<w:pPr><w:pStyle w:val="Ghost"/></w:pPr>"#.to_owned() + &run("", "Sec")))
        + &paragraph(&run(r#"<w:rStyle w:val="Tinier"/>"#, "ret"))
        // A toggle set by both a paragraph and a character style is off (ECMA-376 17.7.3).
        + &paragraph(
            &(r#"<w:pPr><w:pStyle w:val="Ghost"/></w:pPr>"#.to_owned()
                + &run(r#"<w:rStyle w:val="Unseen"/>"#, "Twice")),
        )
        // Direct formatting wins over the style.
        + &paragraph(
            &(r#"<w:pPr><w:pStyle w:val="Ghost"/></w:pPr>"#.to_owned()
                + &run(r#"<w:vanish w:val="false"/>"#, "Shown")),
        );
    let bytes = package(&[
        ("word/document.xml", &document(&body)),
        ("word/styles.xml", &styles),
    ]);
    let extraction = docx::extract(&bytes).unwrap();
    assert_eq!(extraction.source_text, "Seen\nTwice\nShown");
    assert_eq!(extraction.hidden_text, "Secret");
}

#[test]
fn invisible_characters_are_removed_from_every_run() {
    let body = paragraph(&run(
        "",
        "a\u{200B}b\u{202E}c\u{E0041}d\u{2062}e\u{FE0F}f \u{2764}\u{FE0F}",
    ));
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    // The selector after the heart belongs to an emoji sequence.
    assert_eq!(extraction.source_text, "abcdef \u{2764}\u{FE0F}");
    assert_eq!(extraction.hidden_text_removed, 5);
}

#[test]
fn a_hostile_or_broken_package_is_refused() {
    let entity = format!(
        r#"<!DOCTYPE d [<!ENTITY x "boom">]><w:document xmlns:w="{W}"><w:body><w:p><w:r><w:t>&x;</w:t></w:r></w:p></w:body></w:document>"#
    );
    for bytes in [
        b"not a zip".to_vec(),
        package(&[("other.xml", "<a/>")]),
        package(&[("word/document.xml", "<w:document")]),
        package(&[("word/document.xml", &entity)]),
    ] {
        assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
    }
    let bomb = " ".repeat(docx::MAX_EXPANDED_BYTES + 1);
    let bytes = package(&[("word/document.xml", &bomb)]);
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::TooLarge));
    let long = document(&paragraph(&run("", &"a".repeat(docx::MAX_CHARACTERS + 1))));
    let bytes = package(&[("word/document.xml", &long)]);
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::TooLarge));
    let empty = package(&[("word/document.xml", &document(""))]);
    assert_eq!(docx::extract(&empty).err(), Some(ExtractError::NoText));
}

const NAMESPACES: &str = concat!(
    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
    r#"xmlns:x="urn:example:future""#,
);

fn extract_body(root_attributes: &str, body: &str) -> docx::Extraction {
    let document = format!(
        r#"<w:document xmlns:w="{W}" {NAMESPACES} {root_attributes}><w:body>{body}</w:body></w:document>"#
    );
    docx::extract(&package(&[("word/document.xml", &document)])).unwrap()
}

/// ECMA-376 Part 3: only the branch Word renders is read.
#[test]
fn alternate_content_is_read_as_word_renders_it() {
    let choice = |requires: &str, text: &str| {
        format!(
            r#"<mc:Choice Requires="{requires}">{}</mc:Choice>"#,
            run("", text)
        )
    };
    let fallback = |text: &str| format!("<mc:Fallback>{}</mc:Fallback>", run("", text));
    let alternate =
        |branches: String| paragraph(&format!("<mc:AlternateContent>{branches}</mc:AlternateContent>"));
    let body = alternate(choice("x", "Unknown ") + &fallback("Fallback"))
        + &alternate(choice("w14", "First") + &choice("w14", " Second") + &fallback(" Else"))
        // Every namespace a choice requires must be understood.
        + &alternate(choice("w14 x", "Half ") + &fallback("Both"));
    assert_eq!(extract_body("", &body).source_text, "Fallback\nFirst\nBoth");
}

#[test]
fn ignorable_content_is_dropped_unless_its_content_is_processed() {
    let body = paragraph(&(run("", "Seen") + &format!("<x:note>{}</x:note>", run("", " dropped"))))
        + &paragraph(&format!("<x:wrap>{}</x:wrap>", run("", "Processed")));
    let attributes = r#"mc:Ignorable="x" mc:ProcessContent="x:wrap""#;
    assert_eq!(extract_body(attributes, &body).source_text, "Seen\nProcessed");
}
