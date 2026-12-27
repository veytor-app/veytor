//! Resume parsing spec §6.2: DOCX text extraction and the hidden text rules on runs.

use std::io::Write as _;

use ats_core::resumes::{HiddenTextLimit, PageSpan};
use ats_workers::extraction::{ExtractError, docx};
use zip::write::SimpleFileOptions;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut all = parts.to_vec();
    let package_rels = relationships(&[("officeDocument", "word/document.xml", "")]);
    let present: Vec<_> = [
        ("styles", "styles.xml", ""),
        ("theme", "theme/theme1.xml", ""),
        ("settings", "settings.xml", ""),
        ("fontTable", "fontTable.xml", ""),
    ]
    .into_iter()
    .filter(|(_, target, _)| {
        parts
            .iter()
            .any(|(part, _)| part.strip_prefix("word/") == Some(target))
    })
    .collect();
    let part_rels = relationships(&present);
    for (name, content) in [
        ("_rels/.rels", &package_rels),
        ("word/_rels/document.xml.rels", &part_rels),
    ] {
        if !parts.iter().any(|(part, _)| *part == name) {
            all.push((name, content));
        }
    }
    zipped(&all)
}

/// `(type, target, mode)` of each relationship.
fn relationships(entries: &[(&str, &str, &str)]) -> String {
    let entries: String = entries
        .iter()
        .enumerate()
        .map(|(id, (kind, target, mode))| {
            format!(
                r#"<Relationship Id="rId{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{target}" {mode}/>"#
            )
        })
        .collect();
    format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{entries}</Relationships>"#
    )
}

fn zipped(parts: &[(&str, &str)]) -> Vec<u8> {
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
    assert_seen(&text_fill("000000", 100_000), false);
    assert_seen(&text_fill("000000", 88_000), false);
    assert_seen(&(white.to_owned() + &text_fill("000000", 0)), true);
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
        r#"<w:r><w:drawing><wp:anchor behindDoc="{behind}" relativeHeight="1"><wp:positionH relativeFrom="page"><wp:posOffset>{}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{}</wp:posOffset></wp:positionV><wp:extent cx="{}" cy="{}"/><wp:wrapNone/><a:graphic><a:graphicData>{graphic}</a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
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

/// A fill whose colour is not read keeps its alpha, and a see-through one deletes nothing.
#[test]
fn a_see_through_shape_of_an_unread_colour_keeps_the_text_under_it() {
    let below = paragraph(&run("", "First")) + &paragraph(&run("", "Second"));
    let over_first = |fill: &str| {
        let shape = format!("<wps:wsp><wps:spPr>{fill}</wps:spPr><wps:bodyPr/></wps:wsp>");
        below.clone() + &paragraph(&band(0, 260, &shape))
    };
    let red = |modifiers: &str| {
        format!(r#"<a:solidFill><a:prstClr val="red">{modifiers}</a:prstClr></a:solidFill>"#)
    };
    let faint = r#"<a:alpha val="20000"/>"#;
    for fill in [
        red(faint),
        red(r#"<a:alphaMod val="20000"/>"#),
        format!(
            r#"<a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="FFFFFF">{faint}</a:srgbClr></a:gs></a:gsLst></a:gradFill>"#
        ),
        format!(
            r#"<a:pattFill><a:fgClr><a:srgbClr val="FFFFFF">{faint}</a:srgbClr></a:fgClr></a:pattFill>"#
        ),
        r#"<a:blipFill><a:blip><a:alphaModFix amt="20000"/></a:blip></a:blipFill>"#.to_owned(),
    ] {
        assert_eq!(source_text(&over_first(&fill)), "First\nSecond", "{fill}");
        assert_eq!(
            limits(&[], &over_first(&fill)),
            [HiddenTextLimit::PictureBackground],
            "{fill}"
        );
    }
    assert_eq!(source_text(&over_first(&red(""))), "Second");
}

/// A fill that may be see-through through a modifier or a value that is not read deletes
/// nothing; a fully opaque one still does.
#[test]
fn a_fill_of_an_unread_alpha_keeps_the_text_under_it() {
    let below = paragraph(&run("", "First")) + &paragraph(&run("", "Second"));
    let over_first = |fill: &str| {
        let shape = format!("<wps:wsp><wps:spPr>{fill}</wps:spPr><wps:bodyPr/></wps:wsp>");
        below.clone() + &paragraph(&band(0, 260, &shape))
    };
    let color = |modifier: &str| format!(r#"<a:srgbClr val="101010">{modifier}</a:srgbClr>"#);
    let gradient = |modifier: &str| {
        let color = color(modifier);
        format!(
            r#"<a:gradFill><a:gsLst><a:gs pos="0">{color}</a:gs><a:gs pos="100000">{color}</a:gs></a:gsLst></a:gradFill>"#
        )
    };
    let pattern = |modifier: &str| {
        let color = color(modifier);
        format!(r#"<a:pattFill><a:fgClr>{color}</a:fgClr><a:bgClr>{color}</a:bgClr></a:pattFill>"#)
    };
    let picture = |effect: &str| format!(r#"<a:blipFill><a:blip>{effect}</a:blip></a:blipFill>"#);
    let solid = |modifier: &str| format!("<a:solidFill>{}</a:solidFill>", color(modifier));
    let mut see_through = Vec::new();
    for modifier in [
        r#"<a:alphaMod val="20000"/>"#,
        r#"<a:alphaOff val="-80000"/>"#,
        r#"<a:alpha val="20%"/>"#,
        r#"<a:alpha val="NaN"/>"#,
        r#"<a:alphaMod val="x"/>"#,
        "<a:alphaOff/>",
    ] {
        see_through.extend([gradient(modifier), pattern(modifier), solid(modifier)]);
        see_through.push(picture(&format!(
            "<a:clrChange><a:clrTo>{}</a:clrTo></a:clrChange>",
            color(modifier)
        )));
    }
    see_through.extend([
        picture(r#"<a:alphaModFix amt="20%"/>"#),
        picture(r#"<a:alphaRepl a="20000"/>"#),
        picture("<a:alphaInv/>"),
    ]);
    for fill in see_through {
        assert_eq!(source_text(&over_first(&fill)), "First\nSecond", "{fill}");
        assert_eq!(
            limits(&[], &over_first(&fill)),
            [HiddenTextLimit::PictureBackground],
            "{fill}"
        );
    }
    for fill in [
        gradient(""),
        gradient(r#"<a:alphaMod val="100000"/><a:alphaOff val="0"/>"#),
        pattern(""),
        picture("<a:alphaModFix/>"),
    ] {
        assert_eq!(source_text(&over_first(&fill)), "Second", "{fill}");
    }
}

/// A colour with a modifier that is not handled is not judged against.
#[test]
fn a_shape_colour_with_an_unhandled_modifier_is_not_read() {
    for modifier in [
        "<a:inv/>",
        r#"<a:satMod val="5000"/>"#,
        r#"<a:lumMod val="x"/>"#,
    ] {
        let shape = format!(
            r#"<wps:wsp><wps:spPr><a:solidFill><a:srgbClr val="000000">{modifier}</a:srgbClr></a:solidFill></wps:spPr><wps:bodyPr/></wps:wsp>"#
        );
        let body =
            paragraph(&(run(r#"<w:color w:val="FFFFFF"/>"#, "Secret") + &band(1, 260, &shape)));
        assert_eq!(source_text(&body), "Secret", "{modifier}");
        assert_eq!(
            limits(&[], &body),
            [HiddenTextLimit::PictureBackground],
            "{modifier}"
        );
    }
}

/// A shape behind the text whose colour is not read leaves the background unjudged.
#[test]
fn a_fading_gradient_behind_white_text_keeps_it() {
    let shape = r#"<wps:wsp><wps:spPr><a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="101010"/></a:gs><a:gs pos="100000"><a:srgbClr val="101010"><a:alpha val="0"/></a:srgbClr></a:gs></a:gsLst></a:gradFill></wps:spPr><wps:bodyPr/></wps:wsp>"#;
    let body = paragraph(&(run(r#"<w:color w:val="FFFFFF"/>"#, "Secret") + &band(1, 260, shape)));
    assert_eq!(source_text(&body), "Secret");
    assert_eq!(limits(&[], &body), [HiddenTextLimit::PictureBackground]);
}

/// The alpha of a picture's shadow does not make the picture see-through.
#[test]
fn the_shadow_of_a_picture_does_not_make_it_see_through() {
    let picture = r#"<pic:pic><pic:blipFill/><pic:spPr><a:effectLst><a:outerShdw><a:srgbClr val="000000"><a:alpha val="20000"/></a:srgbClr></a:outerShdw></a:effectLst></pic:spPr></pic:pic>"#;
    let body = paragraph(&run("", "First"))
        + &paragraph(&run("", "Second"))
        + &paragraph(&band(0, 260, picture));
    assert_eq!(source_text(&body), "Second");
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

/// Word opens the part the package relationships name, whatever else is in the package.
#[test]
fn the_main_part_and_its_parts_are_found_through_relationships() {
    let decoy = document(&paragraph(&run("", "Decoy")));
    let main = document(&paragraph(&run(r#"<w:rStyle w:val="Gone"/>"#, "Secret"))).replace(
        "<w:body>",
        &format!("<w:body>{}", paragraph(&run("", "Seen"))),
    );
    let styles = format!(
        r#"<w:styles xmlns:w="{W}"><w:style w:type="character" w:styleId="Gone"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"#
    );
    let package_rels = relationships(&[("officeDocument", "/word/document2.xml", "")]);
    let part_rels = relationships(&[("styles", "../custom/looks.xml", "")]);
    let bytes = package(&[
        ("_rels/.rels", &package_rels),
        ("word/document.xml", &decoy),
        ("word/document2.xml", &main),
        ("word/_rels/document2.xml.rels", &part_rels),
        ("custom/looks.xml", &styles),
    ]);
    let extraction = docx::extract(&bytes).unwrap();
    assert_eq!(extraction.source_text, "Seen");
    assert_eq!(extraction.hidden_text, "Secret");

    for target in [
        ("officeDocument", "word/absent.xml", ""),
        (
            "officeDocument",
            "word/document.xml",
            r#"TargetMode="External""#,
        ),
        ("officeDocument", "../word/document.xml", ""),
    ] {
        let package_rels = relationships(&[target]);
        let bytes = package(&[
            ("_rels/.rels", &package_rels),
            ("word/document.xml", &decoy),
        ]);
        assert_eq!(
            docx::extract(&bytes).err(),
            Some(ExtractError::Unreadable),
            "{target:?}"
        );
    }
    let bytes = zipped(&[("word/document.xml", &decoy)]);
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
}

/// Text flows around a wrapped shape, so it neither covers it nor lies on it.
#[test]
fn only_a_shape_without_wrapping_covers_text() {
    let picture = r#"<pic:pic><pic:blipFill/></pic:pic>"#;
    for wrap in ["wrapSquare", "wrapTight", "wrapThrough", "wrapTopAndBottom"] {
        let body = paragraph(&run("", "Name"))
            + &paragraph(&band(0, 260, picture).replace("wrapNone", wrap));
        assert_eq!(source_text(&body), "Name", "{wrap}");
    }
}

fn white(text: &str) -> String {
    run(r#"<w:color w:val="FFFFFF"/>"#, text)
}

/// A front text box over the first lines of the body, with the shape properties `fill`.
fn front_box(z: u32, fill: &str, text: &str) -> String {
    let graphic = format!(
        r#"<wps:wsp><wps:spPr>{fill}</wps:spPr><wps:txbx><w:txbxContent>{}</w:txbxContent></wps:txbx><wps:bodyPr lIns="0" tIns="0" rIns="0" bIns="0"/></wps:wsp>"#,
        paragraph(&white(text)),
    );
    anchored(0, (2000, 5000), (3000, 600), &graphic)
        .replace(r#"relativeHeight="1""#, &format!(r#"relativeHeight="{z}""#))
}

fn under_box(graphic: &str) -> String {
    anchored(0, (1000, 4000), (8000, 3000), graphic)
}

#[test]
fn a_text_box_is_judged_against_every_shape_under_it() {
    let body = |shape: &str| {
        paragraph(&(run("", "Seen") + &under_box(shape) + &front_box(5, "", "Boxed")))
    };
    let dark = rectangle("101010", 100_000);
    assert_eq!(source_text(&body(&dark)), "Seen\nBoxed");
    let light = rectangle("FFFFFF", 100_000);
    assert_eq!(source_text(&body(&light)), "Seen");
    // Contrast is judged on one uniform fill only.
    let picture = r#"<pic:pic><pic:blipFill/></pic:pic>"#;
    let gradient = r#"<wps:wsp><wps:spPr><a:gradFill/></wps:spPr><wps:bodyPr/></wps:wsp>"#;
    for graphic in [picture, gradient] {
        assert_eq!(source_text(&body(graphic)), "Seen\nBoxed", "{graphic}");
        assert_eq!(
            limits(&[], &body(graphic)),
            [HiddenTextLimit::PictureBackground],
            "{graphic}"
        );
    }
    let own = paragraph(&(run("", "Seen") + &front_box(5, "<a:gradFill/>", "Boxed")));
    assert_eq!(source_text(&own), "Seen\nBoxed");
}

#[test]
fn a_text_box_of_a_group_is_not_judged_on_contrast() {
    let group = format!(
        r#"<wpg:wgp xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup"><wps:wsp><wps:spPr/><wps:txbx><w:txbxContent>{}</w:txbxContent></wps:txbx><wps:bodyPr/></wps:wsp></wpg:wgp>"#,
        paragraph(&white("Grouped")),
    );
    let body = paragraph(&(run("", "Seen") + &anchored(0, (2000, 5000), (3000, 600), &group)));
    assert_eq!(source_text(&body), "Seen\nGrouped");
}

#[test]
fn a_pattern_or_picture_background_keeps_the_text() {
    let pattern =
        r#"<w:color w:val="FFFFFF"/><w:shd w:val="pct50" w:color="000000" w:fill="FFFFFF"/>"#;
    assert_kept(&paragraph(&run(pattern, "Secret")));
    let extraction = extract_themed(
        r#"<w:background w:color="FFFFFF"><v:background xmlns:v="urn:schemas-microsoft-com:vml"/></w:background>"#,
        &paragraph(&white("Secret")),
        "<w:displayBackgroundShape/>",
    );
    assert_eq!(extraction.source_text, "Seen\nSecret");
}

#[test]
fn a_table_style_shades_the_cells_its_look_turns_on() {
    let styles = format!(
        r#"<w:styles xmlns:w="{W}"><w:style w:type="table" w:styleId="Banded">
        <w:tblStylePr w:type="firstRow"><w:tcPr><w:shd w:val="clear" w:fill="1F3A5F"/></w:tcPr></w:tblStylePr>
        <w:tblStylePr w:type="firstCol"><w:tcPr><w:shd w:val="clear" w:fill="000000"/></w:tcPr></w:tblStylePr>
        <w:tblStylePr w:type="band1Horz"><w:tcPr><w:shd w:val="clear" w:fill="222222"/></w:tcPr></w:tblStylePr>
        </w:style></w:styles>"#
    );
    let cell = |text: &str| format!("<w:tc>{}</w:tc>", paragraph(&white(text)));
    let row = |a: &str, b: &str| format!("<w:tr>{}{}</w:tr>", cell(a), cell(b));
    let text = |look: &str| {
        let body = paragraph(&run("", "Seen"))
            + &format!(
                r#"<w:tbl><w:tblPr><w:tblStyle w:val="Banded"/>{look}</w:tblPr>{}{}{}</w:tbl>"#,
                row("a", "b"),
                row("c", "d"),
                row("e", "f"),
            );
        docx::extract(&package(&[
            ("word/document.xml", &document(&body)),
            ("word/styles.xml", &styles),
        ]))
        .unwrap()
        .source_text
    };
    // Header row, first column, and the first of each pair of body rows.
    let on = r#"<w:tblLook w:firstRow="1" w:firstColumn="1" w:noHBand="0" w:noVBand="1"/>"#;
    assert_eq!(text(on), "Seen\na\nb\nc\nd\ne");
    assert_eq!(text(r#"<w:tblLook w:val="0620"/>"#), "Seen\na\nb");
}

#[test]
fn complex_script_runs_take_their_size_from_sz_cs() {
    for toggle in ["<w:rtl/>", "<w:cs/>"] {
        assert_hidden(&paragraph(&run(
            &format!(r#"{toggle}<w:sz w:val="22"/><w:szCs w:val="2"/>"#),
            "Secret",
        )));
        assert_kept(&paragraph(&run(
            &format!(r#"{toggle}<w:sz w:val="2"/><w:szCs w:val="22"/>"#),
            "Secret",
        )));
    }
}

#[test]
fn theme_colours_follow_the_scheme_mapping_and_the_system_colours() {
    let mapped = extract_themed(
        "",
        &paragraph(&run(r#"<w:color w:themeColor="text1"/>"#, "Secret")),
        r#"<w:clrSchemeMapping w:t1="light1" w:bg1="light1"/>"#,
    );
    assert_eq!(mapped.source_text, "Seen");

    // The last colour a system colour had is not what it is.
    let stale = theme().replace(r#"lastClr="FFFFFF""#, r#"lastClr="000000""#);
    let body = paragraph(&run("", "Seen"))
        + &paragraph(&run(r#"<w:color w:themeColor="light1"/>"#, "Secret"));
    let bytes = package(&[
        ("word/document.xml", &document(&body)),
        ("word/theme/theme1.xml", &stale),
    ]);
    assert_eq!(docx::extract(&bytes).unwrap().source_text, "Seen");
}

fn gone_styles() -> String {
    format!(
        r#"<w:styles xmlns:w="{W}"><w:style w:type="character" w:styleId="Gone"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"#
    )
}

fn gone_body() -> String {
    paragraph(&run("", "Seen")) + &paragraph(&run(r#"<w:rStyle w:val="Gone"/>"#, "Secret"))
}

/// A relationship of another vocabulary that only ends like ours is not ours.
#[test]
fn a_relationship_is_matched_by_its_whole_type() {
    let decoy = document(&paragraph(&run("", "Decoy")));
    let main = document(&paragraph(&run("", "Seen")));
    let kind = |id: u32, base: &str, target: &str| {
        format!(r#"<Relationship Id="rId{id}" Type="{base}/officeDocument" Target="{target}"/>"#)
    };
    for base in [
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
        "http://purl.oclc.org/ooxml/officeDocument/relationships",
    ] {
        let package_rels = format!(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}{}</Relationships>"#,
            kind(1, "http://example.org", "word/decoy.xml"),
            kind(2, base, "word/document.xml"),
        );
        let bytes = package(&[
            ("_rels/.rels", &package_rels),
            ("word/decoy.xml", &decoy),
            ("word/document.xml", &main),
        ]);
        assert_eq!(docx::extract(&bytes).unwrap().source_text, "Seen", "{base}");
    }
}

/// Part names are equal without regard to ASCII case, and may be percent encoded.
#[test]
fn a_part_is_found_whatever_the_case_of_its_name() {
    let body = document(&gone_body());
    let styles = gone_styles();
    for target in ["Styles.xml", "%73tyles.xml", "/WORD/STYLES.XML"] {
        let part_rels = relationships(&[("styles", target, "")]);
        let bytes = package(&[
            ("word/document.xml", &body),
            ("word/_rels/Document.xml.rels", &part_rels),
            ("word/styles.xml", &styles),
        ]);
        // `package` adds its own relationships part only under the exact name.
        let bytes = without_part(&bytes, "word/_rels/document.xml.rels");
        assert_eq!(
            docx::extract(&bytes).unwrap().source_text,
            "Seen",
            "{target}"
        );
    }
    for kind in ["styles", "theme", "settings", "fontTable"] {
        let part_rels = relationships(&[(kind, "absent.xml", "")]);
        let bytes = package(&[
            ("word/document.xml", &body),
            ("word/_rels/document.xml.rels", &part_rels),
        ]);
        assert_eq!(
            docx::extract(&bytes).err(),
            Some(ExtractError::Unreadable),
            "{kind}"
        );
    }
}

fn without_part(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let file = archive.by_index(index).unwrap();
        if file.name().unwrap() != name {
            writer.raw_copy_file(file).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

/// A direct "no fill" clears the fill of the style, and what lies beneath shows.
#[test]
fn a_cleared_fill_overrides_the_style_under_it() {
    let styles = format!(
        r#"<w:styles xmlns:w="{W}">
        <w:style w:type="table" w:styleId="Dark"><w:tcPr><w:shd w:val="clear" w:fill="000000"/></w:tcPr></w:style>
        <w:style w:type="paragraph" w:styleId="Inked"><w:pPr><w:shd w:val="clear" w:fill="000000"/></w:pPr></w:style>
        <w:style w:type="character" w:styleId="Marked"><w:rPr><w:shd w:val="clear" w:fill="000000"/></w:rPr></w:style>
        </w:styles>"#
    );
    let cleared = r#"<w:shd w:val="clear" w:color="auto" w:fill="auto"/>"#;
    let nil = r#"<w:shd w:val="nil"/>"#;
    for none in [cleared, nil] {
        let cell = format!(
            r#"<w:tbl><w:tblPr><w:tblStyle w:val="Dark"/></w:tblPr><w:tr><w:tc><w:tcPr>{none}</w:tcPr>{}</w:tc></w:tr></w:tbl>"#,
            paragraph(&white("Secret")),
        );
        let inked = paragraph(
            &(format!(r#"<w:pPr><w:pStyle w:val="Inked"/>{none}</w:pPr>"#) + &white("Secret")),
        );
        let marked = paragraph(&run(
            &format!(r#"<w:rStyle w:val="Marked"/><w:color w:val="FFFFFF"/>{none}"#),
            "Secret",
        ));
        for hidden in [cell, inked, marked] {
            let body = paragraph(&run("", "Seen")) + &hidden;
            let bytes = package(&[
                ("word/document.xml", &document(&body)),
                ("word/styles.xml", &styles),
            ]);
            let extraction = docx::extract(&bytes).unwrap();
            assert_eq!(extraction.source_text, "Seen", "{hidden}");
        }
    }
}

/// Only body text flows around a wrapped shape; the text of another box does not.
#[test]
fn a_wrapped_shape_still_lies_over_and_under_a_text_box() {
    let boxed = |shape: &str, order: u32| {
        let shape = anchored(0, (1000, 4000), (8000, 3000), shape)
            .replace("wrapNone", "wrapSquare")
            .replace(
                r#"relativeHeight="1""#,
                &format!(r#"relativeHeight="{order}""#),
            );
        paragraph(&(run("", "Seen") + &shape + &front_box(5, "", "Boxed")))
    };
    let picture = r#"<pic:pic><pic:blipFill/></pic:pic>"#;
    assert_eq!(source_text(&boxed(picture, 9)), "Seen");
    assert_eq!(
        source_text(&boxed(&rectangle("101010", 100_000), 1)),
        "Seen\nBoxed"
    );
}

/// A box behind the text is covered by the shapes behind the text that lie above it.
#[test]
fn a_text_box_behind_the_text_has_its_depth_among_the_shapes_behind() {
    let cover = anchored(1, (1000, 4000), (8000, 3000), &rectangle("FFFFFF", 100_000))
        .replace(r#"relativeHeight="1""#, r#"relativeHeight="9""#);
    let behind = front_box(5, "", "Boxed")
        .replace(r#"behindDoc="0""#, r#"behindDoc="1""#)
        .replace("FFFFFF", "000000");
    let body = paragraph(&(run("", "Seen") + &behind));
    assert_eq!(source_text(&body), "Seen\nBoxed");
    let body = paragraph(&(run("", "Seen") + &behind + &cover));
    assert_eq!(source_text(&body), "Seen");
}

#[test]
fn a_table_style_formats_the_runs_of_its_cells() {
    let table = |style: &str, extra_style: &str| {
        let styles = format!(
            r#"<w:styles xmlns:w="{W}"><w:style w:type="table" w:styleId="T">{style}</w:style>{extra_style}</w:styles>"#
        );
        let cell = |text: &str| format!("<w:tc>{}</w:tc>", paragraph(&run("", text)));
        let body = format!(
            r#"<w:tbl><w:tblPr><w:tblStyle w:val="T"/><w:tblLook w:firstRow="1"/></w:tblPr><w:tr>{}</w:tr><w:tr>{}</w:tr></w:tbl>"#,
            cell("Head"),
            cell("Body"),
        ) + &paragraph(&run("", "After"));
        docx::extract(&package(&[
            ("word/document.xml", &document(&body)),
            ("word/styles.xml", &styles),
        ]))
        .unwrap()
        .source_text
    };
    for properties in [
        "<w:vanish/>",
        r#"<w:color w:val="FFFFFF"/>"#,
        r#"<w:sz w:val="2"/>"#,
    ] {
        assert_eq!(
            table(&format!("<w:rPr>{properties}</w:rPr>"), ""),
            "After",
            "{properties}"
        );
        let header = format!(
            r#"<w:tblStylePr w:type="firstRow"><w:rPr>{properties}</w:rPr></w:tblStylePr>"#
        );
        assert_eq!(table(&header, ""), "Body\nAfter", "{properties}");
    }
    // The paragraph style wins over the table style.
    let black = r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr><w:color w:val="000000"/></w:rPr></w:style>"#;
    assert_eq!(
        table(r#"<w:rPr><w:color w:val="FFFFFF"/></w:rPr>"#, black),
        "Head\nBody\nAfter"
    );
}

/// The paragraphs of `body`, with `scheme` as the only colours of the theme when it is given.
fn read_with_scheme(scheme: Option<&str>, background: &str, body: &str) -> docx::Extraction {
    let document = format!(
        r#"<w:document xmlns:w="{W}" {NAMESPACES} {DRAWING} xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">{background}<w:body>{body}</w:body></w:document>"#
    );
    let settings = format!(r#"<w:settings xmlns:w="{W}"><w:displayBackgroundShape/></w:settings>"#);
    let theme = scheme.map(|scheme| {
        format!(
            r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:themeElements><a:clrScheme name="t">{scheme}</a:clrScheme></a:themeElements></a:theme>"#
        )
    });
    let mut parts = vec![
        ("word/document.xml", document.as_str()),
        ("word/settings.xml", settings.as_str()),
    ];
    if let Some(theme) = &theme {
        parts.push(("word/theme/theme1.xml", theme));
    }
    docx::extract(&package(&parts)).unwrap()
}

/// `Secret` is kept and the document gets the limit of a construct that is not read.
fn assert_unread(extraction: &docx::Extraction, case: &str) {
    assert_eq!(extraction.source_text, "Secret", "{case}");
    assert!(
        extraction
            .unchecked
            .contains(&(1, HiddenTextLimit::UnreadConstruct)),
        "{case}: {:?}",
        extraction.unchecked
    );
}

#[test]
fn a_text_effect_colour_that_cannot_be_resolved_keeps_its_text() {
    let scheme = r#"<w14:schemeClr w14:val="accent1"/>"#;
    for effect in [
        format!("<w14:textFill><w14:solidFill>{scheme}</w14:solidFill></w14:textFill>"),
        format!(
            r#"<w14:textFill><w14:gradFill><w14:gsLst><w14:gs w14:pos="0">{scheme}</w14:gs></w14:gsLst><w14:lin w14:ang="0"/></w14:gradFill></w14:textFill>"#
        ),
        r#"<w14:textFill><w14:other/></w14:textFill>"#.to_owned(),
        r#"<w14:textFill><w14:solidFill><w14:srgbClr w14:val="000000"><w14:satMod w14:val="5"/></w14:srgbClr></w14:solidFill></w14:textFill>"#.to_owned(),
    ] {
        let extraction = read_with_scheme(None, "", &paragraph(&run(&effect, "Secret")));
        assert_unread(&extraction, &effect);
    }
}

#[test]
fn a_theme_colour_of_another_kind_is_a_limit_where_it_is_used() {
    let scheme = r#"<a:accent1><a:prstClr val="white"/></a:accent1>"#;
    let themed = r#"<w:color w:val="000000" w:themeColor="accent1"/>"#;
    let shaded = r#"<w:shd w:val="clear" w:fill="000000" w:themeFill="accent1"/>"#;
    for (background, properties) in [
        ("", themed.to_owned()),
        ("", format!(r#"<w:color w:val="FFFFFF"/>{shaded}"#)),
        (
            r#"<w:background w:color="000000" w:themeColor="accent1"/>"#,
            r#"<w:color w:val="FFFFFF"/>"#.to_owned(),
        ),
    ] {
        let body = paragraph(&run(&properties, "Secret"));
        let extraction = read_with_scheme(Some(scheme), background, &body);
        assert_unread(&extraction, &properties);
    }
    let unused = read_with_scheme(Some(scheme), "", &paragraph(&run("", "Secret")));
    assert!(unused.unchecked.is_empty(), "{:?}", unused.unchecked);
}

#[test]
fn a_graphic_that_is_not_read_is_a_limit_over_a_line() {
    let chart = r#"<c:chart/>"#;
    let text = paragraph(&run("", "Secret"));
    let over = text.clone() + &paragraph(&band(0, 600, chart));
    assert_unread(&read_with_scheme(None, "", &over), "in front");
    let wrapped = text.clone()
        + &paragraph(&band(0, 600, chart).replace("<wp:wrapNone/>", "<wp:wrapSquare/>"));
    let inline = text.clone()
        + &paragraph(
            r#"<w:r><w:drawing><wp:inline><wp:extent cx="1000" cy="1000"/><a:graphic><a:graphicData><c:chart/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#,
        );
    let apart = text + &paragraph(&anchored(0, (1000, 9000), (100, 100), chart));
    for body in [wrapped, inline, apart] {
        let extraction = read_with_scheme(None, "", &body);
        assert!(extraction.unchecked.is_empty(), "{body}");
    }
}

#[test]
fn a_construct_the_reader_does_not_handle_keeps_its_text_with_a_limit() {
    let white = r#"<w:color w:val="FFFFFF"/>"#;
    for properties in [
        format!("{white}<w:outline/>"),
        r#"<w:color w:val="red"/>"#.to_owned(),
        r#"<w:sz w:val="large"/>"#.to_owned(),
        format!(r#"{white}<w:highlight w:val="plaid"/>"#),
    ] {
        let extraction = read_with_scheme(None, "", &paragraph(&run(&properties, "Secret")));
        assert_unread(&extraction, &properties);
    }
    let object = paragraph(&(run("", "Secret") + "<w:r><w:object/></w:r>"));
    assert_unread(&read_with_scheme(None, "", &object), "object");

    let lookalike = relationships(&[("styles", "styles.xml", "")])
        .replace("schemas.openxmlformats.org/officeDocument", "example.org");
    let main = document(&paragraph(&run("", "Secret")));
    let bytes = package(&[
        ("word/document.xml", &main),
        ("word/_rels/document.xml.rels", &lookalike),
    ]);
    assert_unread(&docx::extract(&bytes).unwrap(), "relationship");
}

/// The parts and properties an ordinary file has bring no warning.
#[test]
fn an_ordinary_document_has_no_limit() {
    let properties = r#"<w:b/><w:i w:val="0"/><w:kern w:val="2"/><w:lang w:val="en-US"/><w:outline w:val="0"/><w:noProof/><w14:ligatures w14:val="standard"/>"#;
    let body = format!(
        r#"<w:hyperlink><w:r><w:rPr>{properties}</w:rPr><w:lastRenderedPageBreak/><w:t>Secret</w:t></w:r></w:hyperlink>"#
    );
    let main = document(&paragraph(&body)).replace(
        "<w:document ",
        r#"<w:document xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
    );
    let rels = relationships(&[
        ("webSettings", "webSettings.xml", ""),
        ("customXml", "../customXml/item1.xml", ""),
        (
            "hyperlink",
            "https://example.org",
            r#"TargetMode="External""#,
        ),
    ]);
    let bytes = package(&[
        ("word/document.xml", &main),
        ("word/_rels/document.xml.rels", &rels),
        ("word/webSettings.xml", "<a/>"),
        ("customXml/item1.xml", "<a/>"),
        ("docProps/core.xml", "<a/>"),
    ]);
    let extraction = docx::extract(&bytes).unwrap();
    assert_eq!(extraction.source_text, "Secret");
    assert!(
        extraction.unchecked.is_empty(),
        "{:?}",
        extraction.unchecked
    );
}

/// A package with the main part and a second one, `word/documenX.xml`, that says other text.
/// The names are of one length, so either can be rewritten in a header.
fn package_with_decoy() -> Vec<u8> {
    package(&[
        (
            "word/document.xml",
            &document(&paragraph(&run("", "Listed"))),
        ),
        (
            "word/documenX.xml",
            &document(&paragraph(&run("", "Decoy"))),
        ),
    ])
}

/// The headers that carry `name`: the local one first, then the central directory's.
fn headers_naming(bytes: &[u8], name: &str) -> [usize; 2] {
    let at: Vec<usize> = (0..=bytes.len() - name.len())
        .filter(|&at| bytes[at..].starts_with(name.as_bytes()))
        .collect();
    at.try_into().unwrap()
}

fn rename(bytes: &mut [u8], at: usize, name: &str) {
    bytes[at..at + name.len()].copy_from_slice(name.as_bytes());
}

#[test]
fn two_entries_for_one_part_name_are_refused() {
    let bytes = package(&[
        ("word/document.xml", &document("")),
        ("word/Document.xml", &document("")),
    ]);
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
}

#[test]
fn two_entries_of_exactly_one_name_are_refused() {
    let mut bytes = package_with_decoy();
    for at in headers_naming(&bytes, "word/documenX.xml") {
        rename(&mut bytes, at, "word/document.xml");
    }
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
}

/// Only the name in the central directory counts; the one in a local header is ignored.
#[test]
fn an_entry_is_named_by_the_central_directory_alone() {
    // The local header of the main part names another part: it is still the main part.
    let mut bytes = package_with_decoy();
    let [local, _] = headers_naming(&bytes, "word/document.xml");
    rename(&mut bytes, local, "word/documenY.xml");
    assert_eq!(docx::extract(&bytes).unwrap().source_text, "Listed");

    // The local header of another part names the main part: it is not read as that.
    let mut bytes = package_with_decoy();
    let [local, _] = headers_naming(&bytes, "word/documenX.xml");
    rename(&mut bytes, local, "word/document.xml");
    assert_eq!(docx::extract(&bytes).unwrap().source_text, "Listed");

    // Only a local header names the main part: the package has none.
    let mut bytes = package_with_decoy();
    let [_, central] = headers_naming(&bytes, "word/document.xml");
    rename(&mut bytes, central, "word/documenY.xml");
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
}

/// Position, border and animation decide no paint, so the colour is still judged.
#[test]
fn an_unhandled_property_that_paints_nothing_leaves_contrast_judged() {
    let white = r#"<w:color w:val="FFFFFF"/>"#;
    for property in [
        r#"<w:position w:val="24"/>"#,
        r#"<w:bdr w:val="single"/>"#,
        r#"<w:effect w:val="shimmer"/>"#,
    ] {
        assert_hidden(&paragraph(&run(&format!("{white}{property}"), "Secret")));
        let extraction = read_with_scheme(None, "", &paragraph(&run(property, "Secret")));
        assert_unread(&extraction, property);
    }
}

#[test]
fn a_font_slot_hides_only_its_own_characters() {
    let read = |fonts: &str, text: &str| {
        let body = paragraph(&run(&format!("<w:rFonts {fonts}/>"), text));
        let extraction =
            docx::extract(&package(&[("word/document.xml", &document(&body))])).unwrap();
        (extraction.source_text, extraction.hidden_text)
    };
    let kept = (String::from("Secret"), String::new());
    // A theme font wins over the named one.
    assert_eq!(
        read(
            r#"w:ascii="Wingdings" w:asciiTheme="minorHAnsi" w:hAnsi="Wingdings" w:hAnsiTheme="minorHAnsi""#,
            "Secret"
        ),
        kept
    );
    assert_eq!(
        read(r#"w:ascii="Arial" w:hAnsi="Wingdings""#, "Secret"),
        kept
    );
    assert_eq!(
        read(r#"w:ascii="Wingdings" w:hAnsi="Arial""#, "abc\u{e9}\u{e8}"),
        (String::from("\u{e9}\u{e8}"), String::from("abc"))
    );
}

/// An entry that expands past the size it declares is refused, not read on.
#[test]
fn an_entry_past_its_declared_size_is_unreadable() {
    let main = document(&paragraph(&run("", "Secret")));
    let mut bytes = package(&[("word/document.xml", &main)]);
    assert!(docx::extract(&bytes).is_ok());
    // The uncompressed size sits 22 bytes into a local header and 24 into a central one.
    for start in 0..bytes.len() - 4 {
        let at = match &bytes[start..start + 4] {
            b"PK\x03\x04" => start + 22,
            b"PK\x01\x02" => start + 24,
            _ => continue,
        };
        bytes[at..at + 4].copy_from_slice(&1_u32.to_le_bytes());
    }
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::Unreadable));
}

#[test]
fn a_run_moved_off_its_line_over_a_shape_is_not_judged_on_contrast() {
    let banner = paragraph(&anchored(
        1,
        (0, 0),
        (7_000_000, 900_000),
        &rectangle("000000", 100_000),
    ));
    let raised = paragraph(&run(
        r#"<w:color w:val="FFFFFF"/><w:position w:val="24"/>"#,
        "Secret",
    ));
    let spacer = paragraph(&run("", "Seen")).repeat(8);
    let extraction = read_with_scheme(None, "", &(banner + &spacer + &raised));
    assert!(extraction.source_text.ends_with("Secret"));
    assert_eq!(extraction.hidden_text, "");
    assert!(
        extraction
            .unchecked
            .contains(&(1, HiddenTextLimit::UnreadConstruct))
    );
}

#[test]
fn a_character_is_judged_by_the_font_of_its_own_slot() {
    let read = |properties: &str, text: &str| {
        let body = paragraph(&run(properties, text)) + &paragraph(&run("", "Seen"));
        docx::extract(&package(&[("word/document.xml", &document(&body))]))
            .unwrap()
            .hidden_text
    };
    let latin = r#"<w:rFonts w:ascii="Wingdings" w:hAnsi="Wingdings"/>"#;
    assert_eq!(read(latin, "\u{4f60}\u{597d}"), "");
    let east = r#"<w:rFonts w:eastAsia="Wingdings"/>"#;
    assert_eq!(read(east, "\u{4f60}\u{597d}"), "\u{4f60}\u{597d}");
    let complex = r#"<w:rFonts w:ascii="Wingdings" w:hAnsi="Wingdings" w:cs="Arial"/><w:rtl/>"#;
    assert_eq!(read(complex, "\u{5e9}\u{5dc}abc"), "");
    let symbol_complex = r#"<w:rFonts w:cs="Wingdings"/><w:cs/>"#;
    assert_eq!(read(symbol_complex, "abc"), "abc");
    // Ambiguous: hidden only when every slot it may take is a symbol font.
    let hinted = r#"<w:rFonts w:hAnsi="Wingdings" w:hint="eastAsia"/>"#;
    assert_eq!(read(hinted, "\u{e9}"), "");
    assert_eq!(read(latin, "\u{f04a}"), "\u{f04a}");
}

const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// A part the main part relates to: its relationship id, type and name, and its content, which
/// is wrapped in the root element of the type.
struct Part<'a>(&'a str, &'a str, &'a str, String);

fn root(kind: &str) -> &'static str {
    match kind {
        "header" => "hdr",
        "footer" => "ftr",
        "footnotes" => "footnotes",
        "endnotes" => "endnotes",
        _ => "settings",
    }
}

/// The package of a `body`, with its section properties in it, and these parts.
fn with_parts(body: &str, parts: &[Part<'_>]) -> Vec<u8> {
    let document = format!(
        r#"<w:document xmlns:w="{W}" xmlns:r="{R}" {DRAWING}><w:body>{body}</w:body></w:document>"#
    );
    let entries: String = parts
        .iter()
        .map(|Part(id, kind, name, _)| {
            format!(r#"<Relationship Id="{id}" Type="{R}/{kind}" Target="{name}"/>"#)
        })
        .collect();
    let rels = format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{entries}</Relationships>"#
    );
    let files: Vec<(String, String)> = parts
        .iter()
        .filter(|Part(.., content)| !content.is_empty())
        .map(|Part(_, kind, name, content)| {
            let root = root(kind);
            (
                format!("word/{name}"),
                format!(r#"<w:{root} xmlns:w="{W}" {DRAWING}>{content}</w:{root}>"#),
            )
        })
        .collect();
    let mut all = vec![
        ("word/document.xml", document.as_str()),
        ("word/_rels/document.xml.rels", rels.as_str()),
    ];
    all.extend(files.iter().map(|(n, c)| (n.as_str(), c.as_str())));
    package(&all)
}

fn read_parts(body: &str, parts: &[Part<'_>]) -> docx::Extraction {
    docx::extract(&with_parts(body, parts)).unwrap()
}

fn line(text: &str) -> String {
    paragraph(&run("", text))
}

/// `kind` is `header` or `footer`, `of` is `first`, `default` or `even`.
fn reference(kind: &str, of: &str, id: &str) -> String {
    format!(r#"<w:{kind}Reference w:type="{of}" r:id="{id}"/>"#)
}

fn section(content: &str) -> String {
    format!("<w:sectPr>{content}</w:sectPr>")
}

fn section_end(content: &str) -> String {
    format!("<w:p><w:pPr>{}</w:pPr></w:p>", section(content))
}

fn note_of(kind: &str, id: u32, content: &str) -> String {
    format!(r#"<w:{kind} w:id="{id}">{content}</w:{kind}>"#)
}

fn refer(kind: &str, id: u32, properties: &str) -> String {
    format!(r#"<w:r><w:rPr>{properties}</w:rPr><w:{kind}Reference w:id="{id}"/></w:r>"#)
}

fn codes(extraction: &docx::Extraction) -> Vec<HiddenTextLimit> {
    extraction.unchecked.iter().map(|(_, code)| *code).collect()
}

/// A shape from the page's top left corner, `height` twips high.
fn page_band(behind: u8, color: &str, height: i64) -> String {
    let graphic = rectangle(color, 100_000);
    paragraph(&anchored(behind, (0, 0), (12_240, height), &graphic))
}

#[test]
fn white_text_over_a_dark_shape_of_the_header_is_kept() {
    let body = paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, "Ada Lovelace"))
        + &section(&reference("header", "default", "h"));
    let header = page_band(1, "101010", 4000);
    let parts = [Part("h", "header", "header1.xml", header)];
    let extraction = read_parts(&body, &parts);
    assert_eq!(extraction.source_text, "Ada Lovelace");
    assert_eq!(extraction.hidden_text_removed, 0);
}

#[test]
fn headers_come_first_footers_last_and_a_shared_part_once() {
    let references = reference("header", "default", "h") + &reference("footer", "default", "f");
    let body =
        line("Body one") + &section_end(&references) + &line("Body two") + &section(&references);
    let parts = [
        Part("f", "footer", "footer1.xml", line("References on request")),
        Part(
            "h",
            "header",
            "header1.xml",
            line("Ada Lovelace") + &line("ada@example.com +44 20 7946 0000"),
        ),
    ];
    let extraction = read_parts(&body, &parts);
    assert_eq!(
        extraction.source_text,
        "Ada Lovelace\nada@example.com +44 20 7946 0000\nBody one\nBody two\nReferences on request"
    );
}

#[test]
fn first_and_even_parts_are_read_only_when_switched_on() {
    let references = reference("header", "first", "a")
        + &reference("header", "default", "b")
        + &reference("header", "even", "c");
    let parts = |settings: &str| {
        [
            Part("a", "header", "header1.xml", line("First")),
            Part("b", "header", "header2.xml", line("Default")),
            Part("c", "header", "header3.xml", line("Even")),
            Part("s", "settings", "settings.xml", settings.to_owned()),
        ]
    };
    // The second section switches its first page on and inherits the references.
    let body = line("One") + &section_end(&references) + &line("Two") + &section("<w:titlePg/>");
    let on = read_parts(&body, &parts("<w:evenAndOddHeaders/>"));
    assert_eq!(on.source_text, "Default\nEven\nFirst\nOne\nTwo");
    let body = line("One") + &section_end(&references) + &line("Two") + &section("");
    let off = read_parts(&body, &parts("<w:zoom/>"));
    assert_eq!(off.source_text, "Default\nOne\nTwo");
    assert_eq!(codes(&off), vec![]);
}

#[test]
fn hidden_text_of_headers_footers_and_notes_is_removed() {
    let content = |part: &str| {
        paragraph(&run("", part))
            + &paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, "white"))
            + &paragraph(&run("<w:vanish/>", "gone"))
            + &paragraph(&run(r#"<w:sz w:val="6"/>"#, "tiny"))
    };
    let body = paragraph(&(run("", "Body") + &refer("footnote", 1, "") + &refer("endnote", 1, "")))
        + &section(&(reference("header", "default", "h") + &reference("footer", "default", "f")));
    let parts = [
        Part("h", "header", "header1.xml", content("Head")),
        Part("f", "footer", "footer1.xml", content("Foot")),
        Part(
            "n",
            "footnotes",
            "footnotes.xml",
            note_of("footnote", 1, &content("Note")),
        ),
        Part(
            "e",
            "endnotes",
            "endnotes.xml",
            note_of("endnote", 1, &content("End")),
        ),
    ];
    let extraction = read_parts(&body, &parts);
    assert_eq!(extraction.source_text, "Head\nBody\nNote\nEnd\nFoot");
    assert_eq!(extraction.hidden_text_removed, 4 * "whitegonetiny".len());
}

/// A referenced footnote of `content`, after `body_extra`.
fn footnoted(body_extra: &str, content: &str) -> docx::Extraction {
    let body = paragraph(&(run("", "Body") + &refer("footnote", 1, ""))) + body_extra;
    let note = note_of("footnote", 1, content);
    read_parts(&body, &[Part("n", "footnotes", "footnotes.xml", note)])
}

#[test]
fn white_text_on_its_own_shading_in_a_footnote_is_kept() {
    let properties = r#"<w:color w:val="FFFFFF"/><w:shd w:val="clear" w:fill="101010"/>"#;
    let extraction = footnoted("", &paragraph(&run(properties, "Note")));
    assert_eq!(extraction.source_text, "Body\nNote");
}

#[test]
fn a_white_footnote_is_judged_against_the_page_only_without_shapes() {
    let note = paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, "Note"));
    let shape = page_band(1, "101010", 100);
    let kept = footnoted(&shape, &note);
    assert_eq!(kept.source_text, "Body\nNote");
    assert_eq!(codes(&kept), vec![HiddenTextLimit::UnplacedLine]);
    let removed = footnoted("", &note);
    assert_eq!(removed.source_text, "Body");
    assert_eq!(removed.hidden_text, "Note");
}

#[test]
fn a_header_line_is_hidden_only_under_a_shape_on_every_page_that_shows_it() {
    let parts = [Part("h", "header", "header1.xml", line("Name"))];
    let cover = page_band(0, "FFFFFF", 1300);
    let properties = section(&reference("header", "default", "h"));
    let one = read_parts(&(cover.clone() + &line("Body") + &properties), &parts);
    assert_eq!(one.source_text, "Body");
    assert_eq!(one.hidden_text, "Name");
    let second = "<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Two</w:t></w:r></w:p>";
    let two = read_parts(&(cover + &line("Body") + second + &properties), &parts);
    assert_eq!(two.source_text, "Name\nBody\nTwo");
    assert_eq!(codes(&two), vec![HiddenTextLimit::UnplacedLine]);
}

#[test]
fn a_note_follows_its_reference() {
    let body = paragraph(&(run("", "Body") + &refer("footnote", 2, "<w:vanish/>")));
    let notes = r#"<w:footnote w:id="0" w:type="separator"><w:p><w:r><w:t>Rule</w:t></w:r></w:p></w:footnote>"#
        .to_owned()
        + &note_of("footnote", 2, &line("Concealed"))
        + &note_of("footnote", 3, &line("Unreferenced"));
    let extraction = read_parts(&body, &[Part("n", "footnotes", "footnotes.xml", notes)]);
    assert_eq!(extraction.source_text, "Body");
    assert_eq!(extraction.hidden_text, "Concealed");
    assert_eq!(codes(&extraction), vec![]);
}

#[test]
fn ruby_hyphens_and_position_tabs_are_read_in_place() {
    let ruby = format!(
        "<w:r><w:ruby><w:rubyPr/><w:rt>{}</w:rt><w:rubyBase>{}</w:rubyBase></w:ruby></w:r>",
        run("", "yamada"),
        run("", "Yamada")
    );
    let body = paragraph(&(run("", "Name ") + &ruby + &run("", " Taro")))
        + &paragraph(
            "<w:r><w:t>2019</w:t><w:noBreakHyphen/><w:t>2021</w:t><w:ptab/><w:t>Acme</w:t></w:r>",
        );
    let extraction = read_parts(&body, &[]);
    assert_eq!(extraction.source_text, "Name Yamada Taro\n2019-2021\tAcme");
    assert_eq!(codes(&extraction), vec![HiddenTextLimit::UnreadConstruct]);
}

#[test]
fn a_header_that_cannot_be_read_is_a_limit_or_the_existing_error() {
    let body = line("Body") + &section(&reference("header", "default", "h"));
    for parts in [
        vec![Part("h", "header", "header1.xml", String::new())],
        vec![],
    ] {
        let extraction = read_parts(&body, &parts);
        assert_eq!(extraction.source_text, "Body");
        assert_eq!(codes(&extraction), vec![HiddenTextLimit::UnreadConstruct]);
    }
    let lookalike = relationships(&[("officeDocument", "word/document.xml", "")]);
    let rels = lookalike.replace("</Relationships>", r#"<Relationship Id="x" Type="urn:example/header" Target="header1.xml"/></Relationships>"#)
        .replace("officeDocument/2006/relationships/officeDocument", "officeDocument/2006/relationships/unused");
    let bytes = package(&[
        ("word/document.xml", &document(&line("Body"))),
        ("word/_rels/document.xml.rels", &rels),
    ]);
    let extraction = docx::extract(&bytes).unwrap();
    assert_eq!(codes(&extraction), vec![HiddenTextLimit::UnreadConstruct]);
    let bomb = line(&" ".repeat(docx::MAX_EXPANDED_BYTES));
    let bytes = with_parts(&body, &[Part("h", "header", "header1.xml", bomb)]);
    assert_eq!(docx::extract(&bytes).err(), Some(ExtractError::TooLarge));
}

#[test]
fn a_tracked_section_change_does_not_change_the_header_read() {
    let old = section(&reference("header", "default", "o"));
    let current = reference("header", "default", "h")
        + &format!(r#"<w:sectPrChange w:id="1">{old}</w:sectPrChange>"#);
    let parts = [
        Part("h", "header", "header1.xml", line("Current")),
        Part("o", "header", "header2.xml", line("Old")),
    ];
    let extraction = read_parts(&(line("Body") + &section(&current)), &parts);
    assert_eq!(extraction.source_text, "Current\nBody");
}

#[test]
fn an_ordinary_header_and_footer_give_no_warning() {
    let body = line("Body")
        + &section(&(reference("header", "default", "h") + &reference("footer", "default", "f")));
    let parts = [
        Part("h", "header", "header1.xml", line("Ada Lovelace")),
        Part(
            "f",
            "footer",
            "footer1.xml",
            paragraph("<w:r><w:pgNum/></w:r><w:r><w:t>1</w:t></w:r>"),
        ),
    ];
    let extraction = read_parts(&body, &parts);
    assert_eq!(extraction.source_text, "Ada Lovelace\nBody\n1");
    assert_eq!(codes(&extraction), vec![]);
    assert!(extraction.warnings().is_empty());
}

#[test]
fn a_shape_of_the_header_or_footer_is_a_background_of_the_other() {
    let white = |text: &str| paragraph(&run(r#"<w:color w:val="FFFFFF"/>"#, text));
    let body = line("Body")
        + &section(&(reference("header", "default", "h") + &reference("footer", "default", "f")));
    let read = |header: String, footer: String| {
        let parts = [
            Part("h", "header", "header1.xml", header),
            Part("f", "footer", "footer1.xml", footer),
        ];
        read_parts(&body, &parts)
    };
    let band = page_band(1, "101010", 15_840);
    for extraction in [
        read(band.clone(), white("ada@example.com")),
        read(white("ada@example.com"), band),
    ] {
        assert!(extraction.source_text.contains("ada@example.com"));
        assert_eq!(extraction.hidden_text_removed, 0);
    }
    // Which of the two lies in front is not certain.
    let front = read(page_band(0, "101010", 15_840), line("ada@example.com"));
    assert!(front.source_text.contains("ada@example.com"));
    assert!(codes(&front).contains(&HiddenTextLimit::UnplacedLine));
}

#[test]
fn a_header_line_covered_before_a_section_break_is_kept() {
    let references = reference("header", "default", "h");
    let cover = page_band(0, "101010", 1400);
    let parts = [Part("h", "header", "header1.xml", line("Ada Lovelace"))];
    let read = |next: &str| {
        let body = cover.clone()
            + &section_end(&references)
            + &line("Two")
            + &format!("<w:sectPr>{next}</w:sectPr>");
        read_parts(&body, &parts)
    };
    let extraction = read("");
    assert!(extraction.source_text.contains("Ada Lovelace"));
    assert!(codes(&extraction).contains(&HiddenTextLimit::UnplacedLine));
    // A continuous section adds no page, so the cover is the one page there is.
    let continuous = read(r#"<w:type w:val="continuous"/>"#);
    assert!(!continuous.source_text.contains("Ada Lovelace"));
}

#[test]
fn a_section_the_body_walk_skips_shows_no_header() {
    let unread = section_end(&reference("header", "default", "u"));
    let body = |skipped: &str| {
        skipped.to_owned() + &line("Body") + &section(&reference("header", "default", "h"))
    };
    let parts = [
        Part("h", "header", "header1.xml", line("Current")),
        Part("u", "header", "header2.xml", line("Unseen")),
    ];
    let fallback = format!(
        r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice Requires="wps">{}</mc:Choice><mc:Fallback>{unread}</mc:Fallback></mc:AlternateContent>"#,
        line("Choice")
    );
    let ignorable = format!(
        r#"<x:gone xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:x="urn:example:newer" mc:Ignorable="x">{unread}</x:gone>"#
    );
    let boxed = paragraph(&anchored(
        0,
        (0, 3000),
        (6000, 1000),
        &format!(
            r#"<wps:wsp><wps:spPr/><wps:txbx><w:txbxContent>{unread}</w:txbxContent></wps:txbx><wps:bodyPr/></wps:wsp>"#
        ),
    ));
    for skipped in [fallback, ignorable, boxed] {
        let extraction = read_parts(&body(&skipped), &parts);
        assert!(extraction.source_text.starts_with("Current\n"));
        assert!(!extraction.source_text.contains("Unseen"));
    }
}

#[test]
fn a_header_that_leaves_no_room_does_not_move_the_body() {
    let body = line("Ada Lovelace") + &section(&reference("header", "default", "h"));
    let row = |properties: &str| {
        format!(
            r#"<w:tbl><w:tblPr>{properties}</w:tblPr><w:tr><w:trPr><w:trHeight w:val="15200" w:hRule="exact"/></w:trPr><w:tc>{}</w:tc></w:tr></w:tbl>"#,
            line("Sidebar")
        )
    };
    let read = |header: String| read_parts(&body, &[Part("h", "header", "header1.xml", header)]);
    let tall = read(row(""));
    assert_eq!(tall.source_text, "Sidebar\nAda Lovelace");
    assert_eq!(tall.hidden_text_removed, 0);
    assert!(codes(&tall).contains(&HiddenTextLimit::UnplacedLine));

    // What floats beside the text makes a header no taller, nor moves the text after it.
    let frame = paragraph(&format!(
        r#"<w:pPr><w:framePr w:x="200" w:y="200"/><w:spacing w:after="15200"/></w:pPr>{}"#,
        run("", "Sidebar")
    ));
    for floating in [row(r#"<w:tblpPr w:tblpY="200"/>"#), frame] {
        let extraction = read(floating + &line("Contact"));
        assert_eq!(extraction.source_text, "Sidebar\nContact\nAda Lovelace");
        assert_eq!(extraction.hidden_text_removed, 0);
    }
}

#[test]
fn floating_content_of_a_footer_stays_on_the_page() {
    let body = line("Ada Lovelace") + &section(&reference("footer", "default", "f"));
    let lines = ["One", "Two", "Three", "Four", "Five", "Six"];
    let framed: String = lines
        .iter()
        .map(|text| {
            paragraph(&format!(
                r#"<w:pPr><w:framePr w:x="200" w:y="200"/></w:pPr>{}"#,
                run("", text)
            ))
        })
        .collect();
    let rows: String = lines
        .iter()
        .map(|text| format!("<w:tr><w:tc>{}</w:tc></w:tr>", line(text)))
        .collect();
    let table = format!(
        r#"<w:tbl><w:tblPr><w:tblpPr w:tblpY="200"/></w:tblPr>{rows}</w:tbl>{}"#,
        paragraph("")
    );
    for footer in [framed, table] {
        let extraction = read_parts(&body, &[Part("f", "footer", "footer1.xml", footer)]);
        for text in lines {
            assert!(extraction.source_text.contains(text), "{text} is missing");
        }
        assert_eq!(extraction.hidden_text_removed, 0);
    }
}

fn limited(extraction: &docx::Extraction, code: HiddenTextLimit) -> bool {
    codes(extraction).contains(&code)
}

#[test]
fn a_run_moved_out_from_under_a_shape_in_front_is_kept_with_a_limit() {
    for position in ["48", "-48"] {
        let moved = format!(r#"<w:position w:val="{position}"/>"#);
        let body = paragraph(&run(&moved, "Secret"))
            + &paragraph(&run("<w:vanish/>", "gone"))
            + &line("Seen")
            + &paragraph(&band(0, 260, &rectangle("101010", 100_000)));
        let extraction = read_parts(&body, &[]);
        assert_eq!(extraction.source_text, "Secret\nSeen", "{position}");
        assert_eq!(extraction.hidden_text, "gone", "{position}");
        assert!(limited(&extraction, HiddenTextLimit::UnreadConstruct));
    }
}

/// A shift hides nothing from a reader only while the cover still holds all the run can reach.
#[test]
fn a_cover_with_room_for_the_shift_still_hides_a_moved_run() {
    let cover = paragraph(&anchored(
        0,
        (-5000, -5000),
        (40_000, 40_000),
        &rectangle("FFFFFF", 100_000),
    ));
    for position in ["1", "-1", "96", "-96", "6pt", "unread"] {
        let moved = run(&format!(r#"<w:position w:val="{position}"/>"#), "Secret");
        // The control line lies on no page of the cover.
        let apart = paragraph(r#"<w:r><w:br w:type="page"/></w:r>"#) + &line("Seen");
        let body = paragraph(&moved) + &cover + &apart;
        let extraction = read_parts(&body, &[]);
        assert_eq!(extraction.source_text.trim(), "Seen", "{position}");
        assert_eq!(extraction.hidden_text, "Secret", "{position}");

        // The cover of each part leaves the middle of the page, where the body is, clear.
        for (kind, top) in [("header", -3000), ("footer", 12_000)] {
            let cover = paragraph(&anchored(
                0,
                (0, top),
                (12_240, 6000),
                &rectangle("FFFFFF", 100_000),
            ));
            let body = cover
                + &"<w:p/>".repeat(20)
                + &line("Body")
                + &section(&reference(kind, "default", "p"));
            let part = Part("p", kind, "part1.xml", paragraph(&moved));
            let extraction = read_parts(&body, &[part]);
            assert_eq!(extraction.source_text.trim(), "Body", "{kind} {position}");
            assert_eq!(extraction.hidden_text, "Secret", "{kind} {position}");
        }
    }
}

/// Nothing is drawn past the page, so a cover of the whole page holds all a run can reach.
#[test]
fn a_shift_past_the_page_edge_does_not_escape_a_cover_of_the_page() {
    // The exact page, and a shape that rounding left a little short of each edge.
    for (at, size) in [(0, (12_240, 15_840)), (10, (12_220, 15_820))] {
        let cover = paragraph(&anchored(0, (at, at), size, &rectangle("FFFFFF", 100_000)));
        // Past the top edge, and past the bottom one.
        for position in ["400", "-2000"] {
            let moved = run(&format!(r#"<w:position w:val="{position}"/>"#), "Secret");
            let apart = paragraph(r#"<w:r><w:br w:type="page"/></w:r>"#) + &line("Seen");
            let body = paragraph(&moved) + &cover + &apart;
            let extraction = read_parts(&body, &[]);
            assert_eq!(extraction.source_text.trim(), "Seen", "{at} {position}");
            assert_eq!(extraction.hidden_text, "Secret", "{at} {position}");
        }
    }
}

/// A cover that stops short of the edge by more than the rounding leaves room for the run.
#[test]
fn a_shift_past_the_edge_of_a_partial_cover_keeps_the_run() {
    let moved = run(r#"<w:position w:val="400"/>"#, "Secret");
    let cover = paragraph(&anchored(
        0,
        (0, 200),
        (12_240, 15_640),
        &rectangle("FFFFFF", 100_000),
    ));
    let extraction = read_parts(&(paragraph(&moved) + &cover), &[]);
    assert_eq!(extraction.source_text.trim(), "Secret");
    assert!(limited(&extraction, HiddenTextLimit::UnreadConstruct));
}

/// Words that switch a property off are no distance, so the shift is not known.
#[test]
fn a_shift_that_is_no_distance_is_a_limit() {
    for position in ["none", "nil", "off", "false", "high", ""] {
        let moved = format!(r#"<w:position w:val="{position}"/>"#);
        let extraction = read_with_scheme(None, "", &paragraph(&run(&moved, "Secret")));
        assert_unread(&extraction, position);
    }
    let still = paragraph(&run(r#"<w:position w:val="0"/>"#, "Secret"));
    assert_eq!(read_with_scheme(None, "", &still).unchecked, []);
}

/// A measure with a unit is a distance like a number of half-points.
#[test]
fn a_shift_given_with_a_unit_moves_a_run_out_from_under_a_shape() {
    for position in ["24pt", "-24pt", "0.34in", "-8.5mm"] {
        let moved = format!(r#"<w:position w:val="{position}"/>"#);
        let body = paragraph(&run(&moved, "Secret"))
            + &line("Seen")
            + &paragraph(&band(0, 260, &rectangle("101010", 100_000)));
        let extraction = read_parts(&body, &[]);
        assert_eq!(extraction.source_text, "Secret\nSeen", "{position}");
        assert!(limited(&extraction, HiddenTextLimit::UnreadConstruct));
    }
}

#[test]
fn a_shape_in_front_elsewhere_does_not_show_a_moved_white_run() {
    let raised = r#"<w:color w:val="FFFFFF"/><w:position w:val="24"/>"#;
    let elsewhere = paragraph(&anchored(
        0,
        (8000, 12_000),
        (500, 500),
        &rectangle("101010", 100_000),
    ));
    let text = paragraph(&run(raised, "Secret"));
    let body = text.clone() + &line("Seen") + &elsewhere;
    let extraction = read_parts(&body, &[]);
    assert_eq!(extraction.source_text, "Seen");
    assert_eq!(extraction.hidden_text, "Secret");

    // In a header or footer, with the shape in front in the body or in the part itself.
    for kind in ["header", "footer"] {
        for (of_part, of_body) in [
            (String::new(), elsewhere.clone()),
            (elsewhere.clone(), String::new()),
        ] {
            let body = of_body + &line("Body") + &section(&reference(kind, "default", "p"));
            let part = Part("p", kind, "part1.xml", text.clone() + &of_part);
            let extraction = read_parts(&body, &[part]);
            assert_eq!(extraction.source_text, "Body", "{kind}");
            assert_eq!(extraction.hidden_text, "Secret", "{kind}");
        }
    }
}

#[test]
fn a_moved_header_run_under_a_shape_of_the_body_is_kept_with_a_limit() {
    let header = paragraph(&run(r#"<w:position w:val="-96"/>"#, "Name"));
    let body = page_band(0, "FFFFFF", 1300)
        + &line("Body")
        + &section(&reference("header", "default", "h"));
    let extraction = read_parts(&body, &[Part("h", "header", "header1.xml", header)]);
    assert_eq!(extraction.source_text, "Name\nBody");
    assert!(limited(&extraction, HiddenTextLimit::UnreadConstruct));
}

/// How the header and the footer of a page lie over each other is not certain, so a moved run of
/// one may lie anywhere among the shapes of the other, also under one that is drawn in front. Its
/// contrast is then not judged: the white run that the white page would hide is kept.
#[test]
fn a_moved_run_beside_a_shape_of_the_other_part_is_kept_with_a_limit() {
    let raised = r#"<w:color w:val="FFFFFF"/><w:position w:val="24"/>"#;
    let moved = paragraph(&run(raised, "Name"));
    let apart = paragraph(&anchored(
        0,
        (8000, 8000),
        (500, 500),
        &rectangle("101010", 100_000),
    ));
    for (of_run, of_shape) in [("header", "footer"), ("footer", "header")] {
        let body = line("Body")
            + &section(&(reference(of_run, "default", "r") + &reference(of_shape, "default", "s")));
        let parts = [
            Part("r", of_run, "part1.xml", moved.clone()),
            Part("s", of_shape, "part2.xml", apart.clone()),
        ];
        let extraction = read_parts(&body, &parts);
        assert!(extraction.source_text.contains("Name"), "{of_run}");
        assert_eq!(extraction.hidden_text_removed, 0, "{of_run}");
        assert!(
            limited(&extraction, HiddenTextLimit::UnreadConstruct),
            "{of_run}"
        );
    }
}

/// A group holding one rectangle of `color`.
fn group(color: &str) -> String {
    format!(
        r#"<wpg:wgp xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup">{}</wpg:wgp>"#,
        rectangle(color, 100_000)
    )
}

#[test]
fn white_text_over_a_group_behind_it_is_kept_with_a_limit() {
    let body = paragraph(&white("Secret"))
        + &paragraph(&run("<w:vanish/>", "gone"))
        + &line("Seen").repeat(4)
        + &paragraph(&white("Below"))
        + &paragraph(&band(1, 260, &group("101010")));
    let extraction = read_parts(&body, &[]);
    assert_eq!(extraction.source_text, "Secret\nSeen\nSeen\nSeen\nSeen");
    assert_eq!(extraction.hidden_text, "gone Below");
    assert!(limited(&extraction, HiddenTextLimit::PictureBackground));
}

#[test]
fn white_text_over_a_group_of_the_header_is_kept_with_a_limit() {
    let header = paragraph(&anchored(1, (0, 0), (12_240, 4000), &group("101010")));
    let references = reference("header", "default", "h");
    let body = paragraph(&white("Ada Lovelace")) + &section(&references);
    let parts = [Part("h", "header", "header1.xml", header.clone())];
    assert_eq!(read_parts(&body, &parts).source_text, "Ada Lovelace");
    // A header of a later section has no place on a page.
    let body =
        line("One") + &section_end("") + &paragraph(&white("Ada Lovelace")) + &section(&references);
    let parts = [Part("h", "header", "header1.xml", header)];
    let extraction = read_parts(&body, &parts);
    assert!(extraction.source_text.contains("Ada Lovelace"));
}

/// A theme with these major and minor fonts.
fn font_theme(major: &str, minor: &str) -> String {
    format!(
        r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:themeElements><a:fontScheme name="f"><a:majorFont>{major}</a:majorFont><a:minorFont>{minor}</a:minorFont></a:fontScheme></a:themeElements></a:theme>"#
    )
}

fn typefaces(latin: &str, east_asian: &str, complex: &str) -> String {
    format!(
        r#"<a:latin typeface="{latin}"/><a:ea typeface="{east_asian}"/><a:cs typeface="{complex}"/>"#
    )
}

fn read_in_theme(theme: Option<&str>, properties: &str, text: &str) -> docx::Extraction {
    let body = document(&(paragraph(&run(properties, text)) + &line("Seen")));
    let mut parts = vec![("word/document.xml", body.as_str())];
    parts.extend(theme.map(|theme| ("word/theme/theme1.xml", theme)));
    docx::extract(&package(&parts)).unwrap()
}

fn theme_fonts(slot: &str) -> String {
    format!(
        r#"<w:rFonts w:asciiTheme="{slot}Ascii" w:hAnsiTheme="{slot}HAnsi" w:eastAsiaTheme="{slot}EastAsia" w:cstheme="{slot}Bidi"/>"#
    )
}

#[test]
fn a_theme_font_is_resolved_from_the_theme() {
    let theme = font_theme(
        &typefaces("Wingdings", "Webdings", "Symbol"),
        &typefaces("Calibri", "SimSun", "Arial"),
    );
    let chinese = "\u{4f60}\u{597d}";
    let hebrew = "\u{5e9}\u{5dc}";
    for (properties, text) in [
        (theme_fonts("major"), "Secret"),
        (theme_fonts("major"), chinese),
        (theme_fonts("major") + "<w:rtl/>", hebrew),
    ] {
        let symbols = read_in_theme(Some(&theme), &properties, text);
        assert_eq!(symbols.source_text, "Seen", "{text}");
        assert_eq!(symbols.hidden_text, text);
        let plain = read_in_theme(Some(&theme), &properties.replace("major", "minor"), text);
        assert_eq!(plain.hidden_text, "", "{text}");
        assert_eq!(codes(&plain), vec![], "{text}");
    }
}

#[test]
fn a_theme_font_that_cannot_be_resolved_keeps_its_text_with_a_limit() {
    let fonts = theme_fonts("minor");
    let no_scheme = theme();
    let empty = font_theme("", &typefaces("", "", ""));
    for theme in [None, Some(no_scheme.as_str()), Some(empty.as_str())] {
        let extraction = read_in_theme(theme, &fonts, "Secret");
        assert_eq!(extraction.source_text, "Secret\nSeen");
        assert_eq!(codes(&extraction), vec![HiddenTextLimit::UnreadConstruct]);
    }
}

#[test]
fn an_empty_theme_typeface_stands_for_the_fonts_of_its_scripts() {
    let chinese = "\u{4f60}\u{597d}";
    let theme = |scripts: &str| font_theme("", &(typefaces("Calibri", "", "") + scripts));
    let fonts = theme_fonts("minor");
    let readable = theme(r#"<a:font script="Hans" typeface="SimSun"/>"#);
    let extraction = read_in_theme(Some(&readable), &fonts, chinese);
    assert_eq!(codes(&extraction), vec![]);
    // Which script's font is taken is not known.
    let mixed = theme(r#"<a:font script="Hans" typeface="Wingdings"/>"#);
    let extraction = read_in_theme(Some(&mixed), &fonts, chinese);
    assert_eq!(extraction.hidden_text, "");
    assert_eq!(codes(&extraction), vec![HiddenTextLimit::UnreadConstruct]);
    // A slot that no character takes says nothing.
    let bare = theme("");
    assert_eq!(codes(&read_in_theme(Some(&bare), &fonts, "Secret")), vec![]);
}

#[test]
fn a_note_that_is_not_shown_adds_no_shape() {
    let body = paragraph(&(run("", "Body") + &refer("footnote", 1, "<w:vanish/>")))
        + &paragraph(&white("Secret"));
    let shape = page_band(1, "101010", 100);
    let note = note_of("footnote", 1, &shape);
    let extraction = read_parts(&body, &[Part("n", "footnotes", "footnotes.xml", note)]);
    assert_eq!(extraction.source_text, "Body");
    assert_eq!(extraction.hidden_text, "Secret");
}

/// A header and a footer, the footer also shown by a later section when `shared`.
fn read_header_and_footer(header: String, footer: String, shared: bool) -> docx::Extraction {
    let references = reference("header", "default", "h") + &reference("footer", "default", "f");
    let first = if shared {
        line("One") + &section_end(&references)
    } else {
        String::new()
    };
    let body = first + &line("Body") + &section(&references);
    let parts = [
        Part("h", "header", "header1.xml", header),
        Part("f", "footer", "footer1.xml", footer),
    ];
    read_parts(&body, &parts)
}

#[test]
fn a_line_hidden_with_and_without_the_other_parts_shapes_is_removed() {
    let text = paragraph(&white("Secret"));
    for (behind, shared) in [("1", true), ("0", false), ("0", true)] {
        let shape = page_band(behind.parse().unwrap(), "FFFFFF", 15_840);
        for extraction in [
            read_header_and_footer(shape.clone(), text.clone(), shared),
            read_header_and_footer(text.clone(), shape, shared),
        ] {
            assert_eq!(extraction.hidden_text, "Secret", "{behind} {shared}");
        }
    }
}

#[test]
fn a_line_that_the_other_parts_shape_may_show_is_kept() {
    let text = paragraph(&white("Secret"));
    for (behind, shared) in [(1, true), (0, false), (0, true)] {
        let dark = page_band(behind, "101010", 15_840);
        let extraction = read_header_and_footer(dark, text.clone(), shared);
        assert!(
            extraction.source_text.contains("Secret"),
            "{behind} {shared}"
        );
        assert_eq!(extraction.hidden_text, "", "{behind} {shared}");
    }
}

#[test]
fn a_note_referenced_only_inside_a_note_is_a_limit() {
    let read = |body_refs: &str, footnotes: String, endnotes: String| {
        let body = paragraph(&(run("", "Body") + body_refs));
        let parts = [
            Part("n", "footnotes", "footnotes.xml", footnotes),
            Part("e", "endnotes", "endnotes.xml", endnotes),
        ];
        read_parts(&body, &parts)
    };
    let noted = |kind: &str, id, refers: String| {
        note_of(kind, id, &paragraph(&(run("", "Note") + &refers)))
    };
    let second = note_of("footnote", 2, &line("Deeper"));
    for (body, footnotes, endnotes) in [
        (
            refer("footnote", 1, ""),
            noted("footnote", 1, refer("footnote", 2, "")) + &second,
            String::new(),
        ),
        (
            refer("endnote", 1, ""),
            second.clone(),
            noted("endnote", 1, refer("footnote", 2, "")),
        ),
    ] {
        let extraction = read(&body, footnotes, endnotes);
        assert!(limited(&extraction, HiddenTextLimit::UnreadConstruct));
    }
    // A note that is read anyway, and an endnote of a footnote, lose nothing.
    let footnotes = noted(
        "footnote",
        1,
        refer("footnote", 2, "") + &refer("endnote", 1, ""),
    ) + &second;
    let both = refer("footnote", 1, "") + &refer("footnote", 2, "");
    let extraction = read(&both, footnotes, noted("endnote", 1, String::new()));
    assert_eq!(extraction.source_text, "Body\nNote\nDeeper\nNote");
    assert!(!limited(&extraction, HiddenTextLimit::UnreadConstruct));
}
