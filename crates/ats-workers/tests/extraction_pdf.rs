//! Resume parsing spec §6.2: PDF text extraction and the hidden text rules on glyphs.

use ats_core::resumes::{HiddenTextLimit, PageSpan};
use ats_workers::extraction::{ExtractError, pdf};
use lopdf::{Document, Object, Stream, dictionary};

/// A document of one page per content stream, with Helvetica as `/F1`. `resources` adds to the
/// resources of every page.
fn document(
    contents: &[&str],
    resources: impl FnOnce(&mut Document) -> lopdf::Dictionary,
) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let mut shared = resources(&mut document);
    let mut fonts = shared
        .get(b"Font")
        .and_then(Object::as_dict)
        .cloned()
        .unwrap_or_default();
    fonts.set("F1", font);
    shared.set("Font", fonts);
    let kids: Vec<Object> = contents
        .iter()
        .map(|content| {
            let content =
                document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
            document
                .add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages_id, "Contents" => content,
                })
                .into()
        })
        .collect();
    let count = i64::try_from(kids.len()).unwrap();
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => count, "Resources" => shared,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        }
        .into(),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog);
    save(document)
}

fn save(mut document: Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

fn states(_: &mut Document) -> lopdf::Dictionary {
    let state = |key: &str, value: f32| dictionary! { key => value };
    dictionary! {
        "ExtGState" => dictionary! {
            "Clear" => state("ca", 0.0),
            "Faint" => state("ca", 0.12),
            "Veil" => state("ca", 0.86),
            "Half" => state("ca", 0.6),
            "Line" => state("CA", 0.05),
        },
    }
}

const SEEN: &str = "BT /F1 12 Tf 72 720 Td (Seen) Tj ET\n";

/// `Secret` at (72, 600) after `before` and ahead of `after`, under a visible line.
fn assert_hidden(before: &str, after: &str) {
    let content = format!("{SEEN}q {before} BT /F1 12 Tf 72 600 Td (Secret) Tj ET Q {after}");
    let extraction = pdf::extract(&document(&[&content], states)).unwrap();
    assert_eq!(extraction.source_text, "Seen", "{content}");
    assert_eq!(extraction.hidden_text, "Secret", "{content}");
    assert_eq!(extraction.hidden_text_removed, 6, "{content}");
}

fn assert_kept(before: &str, after: &str) {
    let content = format!("q {before} BT /F1 12 Tf 72 600 Td (Secret) Tj ET Q {after}");
    let extraction = pdf::extract(&document(&[&content], states)).unwrap();
    assert_eq!(extraction.source_text, "Secret", "{content}");
    assert_eq!(extraction.hidden_text_removed, 0, "{content}");
}

#[test]
fn text_is_read_by_line_and_page_with_a_utf16_page_map() {
    let first =
        "BT /F1 12 Tf 72 720 Td (Ada) Tj 40 0 Td (Lovelace) Tj 0 -20 Td [(Ana) -20 (lyst)] TJ ET";
    let second = "BT /F1 12 Tf 72 720 Td (Jos\\351) Tj ET";
    let extraction = pdf::extract(&document(&[first, second], states)).unwrap();
    assert_eq!(extraction.source_text, "Ada Lovelace\nAnalyst\nJosé");
    assert_eq!(
        extraction.page_map,
        [
            PageSpan {
                page: 1,
                start: 0,
                end: 20
            },
            PageSpan {
                page: 2,
                start: 21,
                end: 25
            },
        ]
    );
    assert!(
        extraction.unchecked.is_empty(),
        "{:?}",
        extraction.unchecked
    );
}

#[test]
fn glyphs_without_a_visible_paint_are_hidden() {
    assert_hidden("0.996 0.996 0.996 rg", "");
    assert_hidden("/Clear gs", "");
    assert_hidden("1 Tr /Line gs", "");
    assert_hidden("3 Tr", "");
    assert_hidden("7 Tr", "");
    assert_hidden("/Faint gs", "");
    assert_hidden("0 0 1 rg 60 590 100 30 re f", "");
    assert_hidden(
        "q /Half gs 0 g 60 590 100 30 re f Q /DeviceGray cs 0.4 sc",
        "",
    );
}

#[test]
fn a_glyph_with_one_visible_component_is_kept() {
    assert_kept("0.6 g", "");
    assert_kept("0.8 0.8 0.8 rg", "");
    assert_kept("1 g 2 Tr 0 G", "");
    assert_kept("0 g 60 590 100 30 re f 1 g", "");
    assert_kept("", "1 g 300 300 50 50 re f");
}

#[test]
fn glyphs_too_small_or_too_narrow_are_hidden() {
    let small = format!("{SEEN}BT /F1 12 Tf 0.1666 0 0 0.1666 72 600 Tm (Secret) Tj ET");
    let extraction = pdf::extract(&document(&[&small], states)).unwrap();
    assert_eq!(extraction.source_text, "Seen");
    assert_hidden("BT 1 Tz ET", "");
    assert_hidden("0.2 0 0 0.2 58 480 cm", "");
    assert_kept("BT 50 Tz ET", "");
}

#[test]
fn glyphs_covered_clipped_or_off_the_page_are_hidden() {
    assert_hidden("", "1 g 60 590 100 30 re f");
    assert_hidden("", "q /Veil gs 1 g 60 590 100 30 re f Q");
    assert_hidden("300 300 100 100 re W n", "");
    assert_hidden("1 0 0 1 900 0 cm", "");
    assert_kept("60 590 200 40 re W n", "");
}

/// Resources for the constructs the limits name: soft masks, alphas, blend modes, patterns,
/// shadings, images, forms and an optional content group that is off.
fn constructs(document: &mut Document) -> lopdf::Dictionary {
    let square = |resources: lopdf::Dictionary, group: bool| {
        let mut form = dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources,
        };
        if group {
            form.set("Group", dictionary! { "S" => "Transparency" });
        }
        form
    };
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let inside = square(dictionary! { "Font" => dictionary! { "F1" => font } }, true);
    let group = document.add_object(Stream::new(
        inside,
        b"BT /F1 12 Tf 72 600 Td (Secret) Tj ET".to_vec(),
    ));
    let boxed = dictionary! {
        "Type" => "XObject", "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    };
    let boxed = document.add_object(Stream::new(
        boxed,
        b"BT /F1 12 Tf 72 600 Td (Secret) Tj ET".to_vec(),
    ));
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![128],
    ));
    let layer = document
        .add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("off") });
    let root_properties = dictionary! { "L" => layer };
    let mut resources = states(document);
    let mut graphics = resources
        .get(b"ExtGState")
        .and_then(Object::as_dict)
        .cloned()
        .unwrap();
    graphics.set(
        "Masked",
        dictionary! { "SMask" => dictionary! { "S" => "Alpha" } },
    );
    graphics.set("Multiply", dictionary! { "BM" => "Multiply" });
    resources.set("ExtGState", graphics);
    resources.set(
        "XObject",
        dictionary! { "Group" => group, "Boxed" => boxed, "Photo" => image },
    );
    resources.set("Properties", root_properties);
    resources
}

/// The text of one page is kept and the page gets exactly `limit`.
fn assert_limit(content: &str, limit: HiddenTextLimit) {
    let extraction = pdf::extract(&document(&[content], constructs)).unwrap();
    assert_eq!(extraction.source_text, "Secret", "{content}");
    assert_eq!(extraction.unchecked, [(1, limit)], "{content}");
}

const SECRET: &str = "BT /F1 12 Tf 72 600 Td (Secret) Tj ET";

#[test]
fn each_construct_the_rules_do_not_judge_is_reported_on_its_page() {
    use HiddenTextLimit as L;
    let text = |before: &str, after: &str| format!("q {before} {SECRET} Q {after}");
    assert_limit(
        &text("", "1 g 60 590 100 13 re f 60 603 100 30 re f"),
        L::MultiShapeCover,
    );
    assert_limit(
        &text("60 590 100 30 re 300 300 5 5 re W n", ""),
        L::CompositeClip,
    );
    assert_limit(
        &text("q 100 0 0 30 60 590 cm /Photo Do Q", ""),
        L::NonUniformBackground,
    );
    assert_limit(&text("/Masked gs", ""), L::SoftMask);
    assert_limit("q /Half gs /Group Do Q", L::GroupAlpha);
    assert_limit(&text("/Multiply gs", ""), L::BlendMode);
}

#[test]
fn hidden_layers_and_form_boxes_hide_their_text() {
    for hidden in [format!("/OC /L BDC {SECRET} EMC"), "/Boxed Do".to_owned()] {
        let content = format!("{SEEN}{hidden}");
        let extraction = pdf::extract(&document_with_layers(&content)).unwrap();
        assert_eq!(extraction.source_text, "Seen", "{hidden}");
        assert_eq!(extraction.hidden_text, "Secret", "{hidden}");
    }
}

fn document_with_layers(content: &str) -> Vec<u8> {
    let mut document = Document::load_mem(&self::document(&[content], constructs)).unwrap();
    let layer = document
        .objects
        .iter()
        .find(|(_, object)| {
            object.as_dict().is_ok_and(|d| {
                d.get(b"Type")
                    .and_then(Object::as_name)
                    .is_ok_and(|n| n == b"OCG")
            })
        })
        .map(|(id, _)| Object::Reference(*id))
        .unwrap();
    let catalog = document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .unwrap();
    document.get_dictionary_mut(catalog).unwrap().set(
        "OCProperties",
        dictionary! { "OCGs" => vec![layer.clone()], "D" => dictionary! { "OFF" => vec![layer] } },
    );
    save(document)
}

#[test]
fn documents_past_the_limits_or_unreadable_give_their_codes() {
    let code = |bytes: &[u8]| pdf::extract(bytes).map(|_| ()).unwrap_err();
    assert_eq!(code(b"%PDF-1.7 not a document"), ExtractError::Unreadable);
    let pages = vec![SECRET; pdf::MAX_PAGES + 1];
    assert_eq!(code(&document(&pages, states)), ExtractError::TooLarge);
    assert_eq!(
        code(&document(&["0 0 10 10 re f"], states)),
        ExtractError::NoText
    );

    let mut bomb = Document::load_mem(&document(&[SECRET], states)).unwrap();
    for object in bomb.objects.values_mut() {
        if let Object::Stream(stream) = object {
            stream.set_plain_content(vec![b' '; pdf::MAX_EXPANDED_BYTES + 1]);
            stream.compress().unwrap();
        }
    }
    assert_eq!(code(&save(bomb)), ExtractError::TooLarge);
}

#[test]
fn an_encrypted_document_is_unreadable() {
    let mut plain = Document::load_mem(&document(&[SECRET], states)).unwrap();
    let id = Object::string_literal(*b"0123456789abcdef");
    plain.trailer.set("ID", vec![id.clone(), id]);
    for password in ["", "secret"] {
        let mut encrypted = plain.clone();
        let version = lopdf::EncryptionVersion::V2 {
            document: &encrypted,
            owner_password: "owner",
            user_password: password,
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        };
        let state = lopdf::EncryptionState::try_from(version).unwrap();
        encrypted.encrypt(&state).unwrap();
        let result = pdf::extract(&save(encrypted));
        assert!(
            matches!(result, Err(ExtractError::Unreadable)),
            "{password:?}"
        );
    }
}
