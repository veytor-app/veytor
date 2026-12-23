//! Resume parsing spec §6.2: DOCX text extraction and the hidden text rules on runs.

use std::io::Write as _;

use ats_core::resumes::{HiddenTextLimit, PageSpan};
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
    assert_eq!(extraction.hidden_text, "Sec ret");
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
    let alternate = |branches: String| {
        paragraph(&format!(
            "<mc:AlternateContent>{branches}</mc:AlternateContent>"
        ))
    };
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
    assert_eq!(
        extract_body(attributes, &body).source_text,
        "Seen\nProcessed"
    );
}

fn theme() -> String {
    let color = |name: &str, hex: &str| format!(r#"<a:{name}><a:srgbClr val="{hex}"/></a:{name}>"#);
    format!(
        r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:themeElements><a:clrScheme name="t">{}{}{}{}</a:clrScheme></a:themeElements></a:theme>"#,
        r#"<a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1>"#,
        r#"<a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>"#,
        color("dk2", "1F3A5F"),
        color("accent1", "4472C4"),
    )
}

/// The paragraphs of `body` as a package with a theme and, when given, document settings.
fn extract_themed(background: &str, body: &str, settings: &str) -> docx::Extraction {
    let document = format!(
        r#"<w:document xmlns:w="{W}" {NAMESPACES}>{background}<w:body>{}{body}</w:body></w:document>"#,
        paragraph(&run(r#"<w:color w:val="808080"/>"#, "Seen")),
    );
    let settings = format!(r#"<w:settings xmlns:w="{W}">{settings}</w:settings>"#);
    docx::extract(&package(&[
        ("word/document.xml", &document),
        ("word/theme/theme1.xml", &theme()),
        ("word/settings.xml", &settings),
    ]))
    .unwrap()
}

fn text_fill(color: &str, alpha: u32) -> String {
    format!(
        r#"<w14:textFill><w14:solidFill><w14:srgbClr w14:val="{color}"><w14:alpha w14:val="{alpha}"/></w14:srgbClr></w14:solidFill></w14:textFill>"#
    )
}

fn assert_seen(properties: &str, shown: bool) {
    let body = paragraph(&run(properties, "Secret"));
    let extraction = extract_themed("", &body, "");
    let expected = if shown { "Seen\nSecret" } else { "Seen" };
    assert_eq!(extraction.source_text, expected, "{properties}");
}

#[test]
fn theme_colours_are_judged_as_resolved() {
    assert_seen(
        r#"<w:color w:val="000000" w:themeColor="background1"/>"#,
        false,
    );
    assert_seen(
        r#"<w:color w:val="000000" w:themeColor="text2" w:themeTint="05"/>"#,
        false,
    );
    assert_seen(r#"<w:color w:val="FFFFFF" w:themeColor="text2"/>"#, true);
    assert_seen(
        r#"<w:color w:themeColor="accent1" w:themeShade="BF"/>"#,
        true,
    );
    // A theme fill under the run is the background.
    assert_seen(
        r#"<w:color w:val="FFFFFF"/><w:shd w:val="clear" w:fill="FFFFFF" w:themeFill="text2"/>"#,
        true,
    );
}

#[test]
fn text_effects_replace_the_colour() {
    let white = r#"<w:color w:val="FFFFFF"/>"#;
    let outline = |color: &str| {
        format!(
            r#"<w14:textOutline w14:w="9525"><w14:solidFill><w14:srgbClr w14:val="{color}"/></w14:solidFill></w14:textOutline>"#
        )
    };
    let no_fill = "<w14:textFill><w14:noFill/></w14:textFill>";
    assert_seen(&text_fill("000000", 0), false);
    assert_seen(&text_fill("000000", 12_000), false);
    assert_seen(&(white.to_owned() + &text_fill("000000", 100_000)), true);
    assert_seen(no_fill, false);
    assert_seen(&format!("{no_fill}{}", outline("FEFEFE")), false);
    assert_seen(&format!("{no_fill}{}", outline("202020")), true);
    // A gradient is judged by its most legible stop.
    let gradient = |second: &str| {
        format!(
            r#"<w14:textFill><w14:gradFill><w14:gsLst><w14:gs w14:pos="0"><w14:srgbClr w14:val="FFFFFF"/></w14:gs><w14:gs w14:pos="100000"><w14:schemeClr w14:val="{second}"/></w14:gs></w14:gsLst></w14:gradFill></w14:textFill>"#
        )
    };
    assert_seen(&gradient("tx1"), true);
    assert_seen(&gradient("bg1"), false);
}

#[test]
fn the_page_background_counts_only_when_word_displays_it() {
    let background = r#"<w:background w:color="000000"/>"#;
    let body = paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, "Secret"));
    let shown = extract_themed(background, &body, "<w:displayBackgroundShape/>");
    assert_eq!(shown.source_text, "Seen\nSecret");
    assert_eq!(extract_themed(background, &body, "").source_text, "Seen");
}

#[test]
fn symbol_fonts_hide_their_characters() {
    for font in ["Wingdings", "Webdings", "Symbol", "Marlett"] {
        assert_hidden(&paragraph(&run(
            &format!(r#"<w:rFonts w:ascii="{font}" w:hAnsi="{font}"/>"#),
            "Secret",
        )));
    }
    // A font the font table declares as symbol encoded.
    let table = format!(
        r#"<w:fonts xmlns:w="{W}"><w:font w:name="Glyphs"><w:charset w:val="02"/></w:font></w:fonts>"#
    );
    let body = paragraph(&run("", "Seen"))
        + &paragraph(&run(r#"<w:rFonts w:ascii="Glyphs"/>"#, "Secret"))
        + &paragraph(r#"<w:r><w:sym w:font="Wingdings" w:char="F04A"/></w:r>"#);
    let extraction = docx::extract(&package(&[
        ("word/document.xml", &document(&body)),
        ("word/fontTable.xml", &table),
    ]))
    .unwrap();
    assert_eq!(extraction.source_text, "Seen");
    assert_eq!(extraction.hidden_text, "Secret \u{F04A}");
    assert_kept(&paragraph(&run(r#"<w:rFonts w:ascii="Arial"/>"#, "Secret")));
}

#[test]
fn squeezed_and_overprinted_text_is_hidden() {
    // Six characters of 11 points are about 33 points, 660 twips, wide.
    let size = r#"<w:sz w:val="22"/>"#;
    let fit = |width: u32| format!(r#"{size}<w:fitText w:val="{width}" w:id="1"/>"#);
    assert_hidden(&paragraph(&run(&fit(33), "Secret")));
    assert_kept(&paragraph(&run(&fit(600), "Secret")));
    // Runs sharing an id are squeezed into the width together.
    let body =
        paragraph(&run("", "Seen")) + &paragraph(&(run(&fit(200), "Sec") + &run(&fit(200), "ret")));
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    assert_eq!(extraction.source_text, "Seen\nSecret");
    let body = paragraph(&run("", "Seen"))
        + &paragraph(&(run(&fit(100), &"a".repeat(30)) + &run(&fit(100), &"b".repeat(30))));
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    assert_eq!(extraction.source_text, "Seen");

    let spacing = |twips: i32| format!(r#"{size}<w:spacing w:val="{twips}"/>"#);
    assert_hidden(&paragraph(&run(&spacing(-110), "Secret")));
    assert_kept(&paragraph(&run(&spacing(-20), "Secret")));
}

const DRAWING: &str = concat!(
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
    r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
    r#"xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" "#,
    r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape""#,
);

/// EMU per twip.
const EMU: i64 = 635;

fn source_text(body: &str) -> String {
    extract_body(DRAWING, body).source_text
}

/// A run holding a shape anchored at `(x, y)` twips from the page's corner.
fn anchored(behind: u8, at: (i64, i64), size: (i64, i64), graphic: &str) -> String {
    format!(
        r#"<w:r><w:drawing><wp:anchor behindDoc="{behind}" relativeHeight="1"><wp:positionH relativeFrom="page"><wp:posOffset>{}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{}</wp:posOffset></wp:positionV><wp:extent cx="{}" cy="{}"/><a:graphic><a:graphicData>{graphic}</a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
        at.0 * EMU,
        at.1 * EMU,
        size.0 * EMU,
        size.1 * EMU,
    )
}

fn rectangle(color: &str, alpha: u32) -> String {
    format!(
        r#"<wps:wsp><wps:spPr><a:solidFill><a:srgbClr val="{color}"><a:alpha val="{alpha}"/></a:srgbClr></a:solidFill></wps:spPr><wps:bodyPr/></wps:wsp>"#
    )
}

/// The whole text width, from the top margin down `height` twips.
fn band(behind: u8, height: i64, graphic: &str) -> String {
    anchored(behind, (1000, 1440), (10_000, height), graphic)
}

#[test]
fn a_shape_in_front_hides_the_lines_under_it() {
    let below = paragraph(&run("", "First")) + &paragraph(&run("", "Second"));
    let over_first = |graphic: &str| below.clone() + &paragraph(&band(0, 260, graphic));
    assert_eq!(
        source_text(&over_first(&rectangle("FFFFFF", 100_000))),
        "Second"
    );
    let picture = r#"<pic:pic><pic:blipFill/></pic:pic>"#;
    assert_eq!(source_text(&over_first(picture)), "Second");
    // Black under white at 86 % is too faint; at 50 % it still reads.
    assert_eq!(
        source_text(&over_first(&rectangle("FFFFFF", 86_000))),
        "Second"
    );
    assert_eq!(
        source_text(&over_first(&rectangle("FFFFFF", 50_000))),
        "First\nSecond"
    );
    // Beside the text, not over it.
    let beside = below.clone() + &paragraph(&anchored(0, (8000, 1440), (2000, 600), picture));
    assert_eq!(source_text(&beside), "First\nSecond");
}

#[test]
fn a_shape_behind_the_text_is_its_background() {
    let text = |color: &str| {
        paragraph(&run(&format!(r#"<w:color w:val="{color}"/>"#), "Secret"))
            + &paragraph(&(run("", "Seen") + &band(1, 260, &rectangle("101010", 100_000))))
    };
    assert_eq!(source_text(&text("FFFFFF")), "Secret\nSeen");
    assert_eq!(source_text(&text("111111")), "Seen");
}

#[test]
fn lines_past_an_exact_height_are_clipped() {
    let row = |rule: &str, height: u32| {
        format!(
            r#"<w:tbl><w:tr><w:trPr><w:trHeight w:val="{height}" w:hRule="{rule}"/></w:trPr><w:tc>{}{}</w:tc></w:tr></w:tbl>"#,
            paragraph(&run("", "One")),
            paragraph(&run("", "Two")),
        )
    };
    let seen = paragraph(&run("", "Seen"));
    assert_eq!(source_text(&(seen.clone() + &row("exact", 1))), "Seen");
    assert_eq!(
        source_text(&(seen.clone() + &row("exact", 260))),
        "Seen\nOne"
    );
    assert_eq!(
        source_text(&(seen.clone() + &row("atLeast", 1))),
        "Seen\nOne\nTwo"
    );

    let frame = |text: &str| {
        paragraph(&format!(
            r#"<w:pPr><w:framePr w:w="4000" w:h="260" w:hRule="exact"/></w:pPr>{}"#,
            run("", text)
        ))
    };
    assert_eq!(source_text(&(frame("One") + &frame("Two"))), "One");
}

#[test]
fn a_text_box_is_read_as_far_as_it_shows() {
    let text_box = |at: (i64, i64), autofit: &str| {
        let graphic = format!(
            r#"<wps:wsp><wps:spPr/><wps:txbx><w:txbxContent>{}{}</w:txbxContent></wps:txbx><wps:bodyPr tIns="0" bIns="0">{autofit}</wps:bodyPr></wps:wsp>"#,
            paragraph(&run("", "Boxed")),
            paragraph(&run("", "Over")),
        );
        paragraph(&(run("", "Seen") + &anchored(0, at, (3000, 260), &graphic)))
    };
    let inside = (1440, 5000);
    assert_eq!(source_text(&text_box(inside, "")), "Seen\nBoxed");
    assert_eq!(
        source_text(&text_box(inside, "<a:spAutoFit/>")),
        "Seen\nBoxed\nOver"
    );
    assert_eq!(source_text(&text_box((20_000, 5000), "")), "Seen");
}

fn limits(parts: &[(&str, &str)], body: &str) -> Vec<HiddenTextLimit> {
    let document = format!(
        r#"<w:document xmlns:w="{W}" {NAMESPACES} {DRAWING} xmlns:v="urn:schemas-microsoft-com:vml"><w:body>{body}</w:body></w:document>"#
    );
    let mut all = vec![("word/document.xml", document.as_str())];
    all.extend_from_slice(parts);
    let extraction = docx::extract(&package(&all)).unwrap();
    extraction
        .unchecked
        .into_iter()
        .map(|(_, limit)| limit)
        .collect()
}

/// Spec §6.2: the closed list of DOCX limits.
#[test]
fn each_limit_is_reported_with_its_code() {
    use HiddenTextLimit::{
        EmbeddedFont, MultiShapeCover, PictureBackground, UnplacedLine, VmlShape,
    };
    let text = paragraph(&run("", "Seen"));
    assert_eq!(limits(&[], &text), Vec::new());

    let picture = r#"<pic:pic><pic:blipFill/></pic:pic>"#;
    let under = text.clone() + &paragraph(&band(1, 600, picture));
    assert_eq!(limits(&[], &under), [PictureBackground]);
    let pattern = paragraph(&format!(
        r#"<w:pPr><w:shd w:val="pct50" w:color="000000" w:fill="FFFFFF"/></w:pPr>{}"#,
        run("", "Seen")
    ));
    assert_eq!(limits(&[], &pattern), [PictureBackground]);

    // Two shapes that only together cover the first line.
    let left = anchored(0, (1000, 1440), (600, 260), &rectangle("FFFFFF", 100_000));
    let right = anchored(0, (1600, 1440), (9000, 260), &rectangle("FFFFFF", 100_000));
    let covered = paragraph(&run("", "Seen words")) + &paragraph(&(left + &right));
    assert_eq!(limits(&[], &covered), [MultiShapeCover]);

    let vml = text.clone() + &paragraph("<w:r><w:pict><v:shape/></w:pict></w:r>");
    assert_eq!(limits(&[], &vml), [VmlShape]);

    let table = format!(
        r#"<w:fonts xmlns:w="{W}"><w:font w:name="Own"><w:embedRegular/></w:font></w:fonts>"#
    );
    assert_eq!(
        limits(&[("word/fontTable.xml", &table)], &text),
        [EmbeddedFont]
    );

    let floating = format!(
        r#"<w:tbl><w:tblPr><w:tblpPr w:tblpY="200"/></w:tblPr><w:tr><w:tc>{text}</w:tc></w:tr></w:tbl>"#
    );
    assert_eq!(limits(&[], &floating), [UnplacedLine]);
    let odd = anchored(0, (6000, 9000), (100, 100), picture)
        .replace(r#"relativeFrom="page""#, r#"relativeFrom="insideMargin""#);
    assert_eq!(
        limits(&[], &(text.clone() + &paragraph(&odd))),
        [UnplacedLine]
    );
}

#[test]
fn a_solid_shading_is_painted_in_its_pattern_colour() {
    // Black text on what looks like a white fill, painted black by the solid pattern.
    let solid =
        r#"<w:color w:val="000000"/><w:shd w:val="solid" w:color="000000" w:fill="FFFFFF"/>"#;
    assert_hidden(&paragraph(&run(solid, "Secret")));
}

/// Spec §5.1: one page for DOCX, in UTF-16 offsets.
#[test]
fn the_page_map_has_one_page() {
    let body = paragraph(&run("", "a\u{1F600}")) + &paragraph(&run("", "b"));
    let extraction = docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
    assert_eq!(
        extraction.page_map,
        [PageSpan {
            page: 1,
            start: 0,
            end: 5
        }]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_isolated_child_extracts_a_docx() {
    let launcher =
        ats_workers::extraction::Launcher::new(env!("CARGO_BIN_EXE_ats-sandbox-probe")).arg("docx");
    let body = paragraph(&run("", "Seen"));
    let bytes = package(&[("word/document.xml", &document(&body))]);
    let outcome = launcher.extract(&bytes).await.unwrap();
    assert_eq!(outcome.ok().unwrap().source_text, "Seen");
}
