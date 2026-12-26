//! What a reader sees outside the body (spec §6.2): the headers and footers that the sections
//! show, and the footnotes and endnotes that the text refers to.

use std::collections::HashMap;

use roxmltree::Node;

use super::compat::elements;
use super::layout::{Flow, Rect, Section};
use super::package::{Package, Relationship, part_of, target};
use super::{ExtractError, HiddenTextLimit, Reader, child, is_on, is_w, note, parse, value};

/// The namespaces of `r:id`, transitional and strict.
const RELATIONSHIPS: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];

/// The types of header and footer, in the order they are read.
const TYPES: [&str; 3] = ["first", "default", "even"];
const FIRST: usize = 0;
const DEFAULT: usize = 1;
const EVEN: usize = 2;

/// The least height, in twips, a header may leave between it and the bottom margin.
const MIN_BODY_ROOM: f64 = 1440.0;

/// What a section says of its headers and footers.
#[derive(Default)]
pub(super) struct Sheet<'a> {
    title_page: bool,
    /// Whether the section starts on a new page.
    new_page: bool,
    /// The relationship id of each type, of headers and of footers.
    references: [[Option<&'a str>; 3]; 2],
}

impl<'a> Sheet<'a> {
    pub(super) fn read(properties: Node<'a, '_>) -> Self {
        let mut sheet = Self {
            title_page: is_on(properties, "titlePg"),
            new_page: child(properties, "type").and_then(|of| value(of, "val"))
                != Some("continuous"),
            ..Self::default()
        };
        for node in elements(properties) {
            let kind = if is_w(node, "headerReference") {
                0
            } else if is_w(node, "footerReference") {
                1
            } else {
                continue;
            };
            let of = value(node, "type").unwrap_or("default");
            if let Some(of) = TYPES.iter().position(|name| *name == of) {
                let id = RELATIONSHIPS
                    .iter()
                    .find_map(|namespace| node.attribute((*namespace, "id")));
                sheet.references[kind][of] = Some(id.unwrap_or_default());
            }
        }
        sheet
    }
}

/// The headers and footers each section shows, with the references it inherits.
pub(super) struct Shown<'a> {
    sections: Vec<Sheet<'a>>,
    even_and_odd: bool,
}

impl<'a> Shown<'a> {
    pub(super) fn read(sheets: &[Sheet<'a>], even_and_odd: bool) -> Self {
        let mut before = [[None; 3]; 2];
        let sections = sheets
            .iter()
            .map(|sheet| {
                for (kind, references) in before.iter_mut().enumerate() {
                    for (of, reference) in references.iter_mut().enumerate() {
                        *reference = sheet.references[kind][of].or(*reference);
                    }
                }
                Sheet {
                    title_page: sheet.title_page,
                    new_page: sheet.new_page,
                    references: before,
                }
            })
            .collect();
        Self {
            sections,
            even_and_odd,
        }
    }

    /// Whether page 1 shows the `first` header and footer.
    pub(super) fn has_title_page(&self) -> bool {
        self.sections
            .first()
            .is_some_and(|section| section.title_page)
    }

    fn displays(&self, section: &Sheet<'_>, of: usize) -> bool {
        match of {
            FIRST => section.title_page,
            EVEN => self.even_and_odd,
            _ => true,
        }
    }

    /// The pages of the estimate, up to `last`, that each part is on. `starts` is the page each
    /// section starts on. A part without a place counts on every page.
    pub(super) fn pages(&self, starts: &[usize], last: usize, parts: &[Part]) -> Vec<Pages> {
        let mut pages: Vec<Pages> = parts
            .iter()
            .map(|part| match part.placed {
                true => Pages::Some(vec![false; last + 1]),
                false => Pages::Every,
            })
            .collect();
        // The part each header and footer relationship id stands for.
        let by_id: HashMap<&str, usize> = parts
            .iter()
            .enumerate()
            .flat_map(|(number, part)| part.ids.iter().map(move |id| (id.as_str(), number)))
            .collect();
        for (number, section) in self.sections.iter().enumerate() {
            let Some(&start) = starts.get(number) else {
                break;
            };
            let end = starts.get(number + 1).copied().unwrap_or(last);
            for page in start..=end.min(last) {
                let of = if section.title_page && page == start {
                    FIRST
                } else if self.even_and_odd && page % 2 == 1 {
                    EVEN
                } else {
                    DEFAULT
                };
                for references in section.references {
                    let part = references[of].and_then(|id| by_id.get(id));
                    if let Some(Pages::Some(on)) = part.map(|&part| &mut pages[part]) {
                        on[page] = true;
                    }
                }
            }
        }
        pages
    }
}

/// The pages a part's shapes are on.
pub(super) enum Pages {
    Every,
    Some(Vec<bool>),
}

impl Pages {
    pub(super) fn has(&self, page: usize) -> bool {
        match self {
            Self::Every => true,
            Self::Some(on) => on.get(page) == Some(&true),
        }
    }

    /// Whether a page is in both.
    pub(super) fn meets(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Some(on), Self::Some(other)) => on.iter().zip(other).any(|(a, b)| *a && *b),
            _ => true,
        }
    }

    /// Whether every page of `other` is one of these.
    pub(super) fn includes(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Every, _) => true,
            (Self::Some(_), Self::Every) => false,
            (Self::Some(on), Self::Some(other)) => on.iter().zip(other).all(|(a, b)| *a || !*b),
        }
    }

    /// How many pages show it; only asked of a part that has a place.
    pub(super) fn count(&self) -> usize {
        match self {
            Self::Every => 0,
            Self::Some(on) => on.iter().filter(|on| **on).count(),
        }
    }
}

/// A header, footer or note that is laid out.
#[derive(Default)]
pub(super) struct Part {
    /// Whether the estimate places it: the header and the footer of page 1.
    pub(super) placed: bool,
    /// Whether a later section that starts a new page shows it too. The estimate adds no page
    /// there, so it does not know every page the part is on.
    pub(super) more_pages: bool,
    /// The relationship ids that name it.
    ids: Vec<String>,
}

/// A header or footer part to read.
pub(super) struct Loaded {
    xml: String,
    number: usize,
    /// The section that shows it first.
    section: usize,
    pub(super) placed: bool,
    /// The sections whose pages after their first one, or first one, it heads.
    heads: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Note {
    Footnote,
    Endnote,
}

impl Note {
    /// The element of one note, and the kind of the relationship to their part.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Footnote => ("footnote", "footnotes"),
            Self::Endnote => ("endnote", "endnotes"),
        }
    }
}

/// A note the text refers to.
pub(super) struct Reference {
    kind: Note,
    id: String,
    /// Whether every reference to it is hidden.
    hidden: bool,
}

impl Reader<'_> {
    /// The header or footer parts the sections show, each once, in section order.
    pub(super) fn load(
        &mut self,
        package: &mut Package<'_>,
        related: &[Relationship],
        shown: &Shown<'_>,
        kind: &str,
    ) -> Result<Vec<Loaded>, ExtractError> {
        let slot = usize::from(kind == "footer");
        let mut loaded: Vec<Loaded> = Vec::new();
        let mut by_name: HashMap<&str, usize> = HashMap::new();
        for (section, sheet) in shown.sections.iter().enumerate() {
            for of in 0..TYPES.len() {
                let Some(id) = sheet.references[slot][of].filter(|_| shown.displays(sheet, of))
                else {
                    continue;
                };
                let Some(name) = part_of(related, id, kind) else {
                    self.unread();
                    continue;
                };
                let index = match by_name.get(name) {
                    Some(&index) => index,
                    None => {
                        let Some(xml) = package.part(name)? else {
                            self.unread();
                            continue;
                        };
                        by_name.insert(name, loaded.len());
                        loaded.push(Loaded {
                            xml,
                            number: self.parts.len(),
                            section,
                            placed: false,
                            heads: Vec::new(),
                        });
                        self.parts.push(Part::default());
                        loaded.len() - 1
                    }
                };
                let part = &mut loaded[index];
                let ids = &mut self.parts[part.number].ids;
                if !ids.iter().any(|known| known == id) {
                    ids.push(id.to_owned());
                }
                // Page 1 shows the first section's first or default one.
                let page_one = if sheet.title_page { FIRST } else { DEFAULT };
                if section == 0 && of == page_one {
                    part.placed = true;
                    self.parts[part.number].placed = true;
                }
                self.parts[part.number].more_pages |= section > part.section && sheet.new_page;
                if of != EVEN {
                    part.heads.push((section, of));
                }
            }
        }
        Ok(loaded)
    }

    /// Lays out the content of a header, footer or note in `flow`.
    fn lay_out(&mut self, content: Node<'_, '_>, flow: &mut Flow) -> Result<(), ExtractError> {
        self.frame = None;
        self.blocks(content, flow, None, 0)?;
        self.frame = None;
        Ok(())
    }

    /// Lays out a header and moves the body of its sections below it when it is taller than
    /// the top margin. Returns where the body of page 1 starts under it, when it heads page 1.
    pub(super) fn header(&mut self, part: &Loaded) -> Result<Option<f64>, ExtractError> {
        let document = parse(&part.xml)?;
        let section = self.sections[part.section];
        let mut flow = Flow::part(section, part.number, section.header);
        flow.unplaced = !part.placed;
        flow.floats_aside = true;
        self.lay_out(document.root_element(), &mut flow)?;
        let height = flow.y - section.header;
        // A header that leaves no room for the body does not move it: where Word puts the
        // body then is not known.
        let mut no_room = false;
        let mut start = |section: Section| {
            if section.overlapped {
                return section.top;
            }
            let below = section.top.max(section.header + height);
            if below > section.height - section.bottom - MIN_BODY_ROOM {
                no_room = true;
                return section.top;
            }
            below
        };
        for &(number, of) in &part.heads {
            let section = &mut self.sections[number];
            // The default one heads the pages after the first, and every page of a section
            // without a title page.
            if of == DEFAULT {
                section.start = start(*section);
            }
        }
        let first = part.placed.then(|| start(self.sections[0]));
        if no_room {
            note(&mut self.unchecked, HiddenTextLimit::UnplacedLine);
        }
        Ok(first)
    }

    /// Lays out a footer. A placed one ends at its distance above the bottom edge, so it is
    /// laid out once to measure it.
    pub(super) fn footer(&mut self, part: &Loaded) -> Result<(), ExtractError> {
        let document = parse(&part.xml)?;
        let section = self.sections[part.section];
        let bottom = section.height - section.footer;
        let mut y = bottom;
        if part.placed {
            let (items, shapes, characters) =
                (self.items.len(), self.shapes.len(), self.characters);
            let mut flow = Flow::part(section, part.number, 0.0);
            self.lay_out(document.root_element(), &mut flow)?;
            y = bottom - flow.y;
            self.items.truncate(items);
            self.shapes.truncate(shapes);
            self.characters = characters;
        }
        let mut flow = Flow::part(section, part.number, y);
        flow.unplaced = !part.placed;
        self.lay_out(document.root_element(), &mut flow)
    }

    /// Records the note that a reference in a run names.
    pub(super) fn refer(&mut self, reference: Node<'_, '_>, hidden: bool) {
        let kind = if is_w(reference, "footnoteReference") {
            Note::Footnote
        } else {
            Note::Endnote
        };
        let id = value(reference, "id").unwrap_or_default();
        let known = self
            .notes
            .iter()
            .position(|note| note.kind == kind && note.id == id);
        // Notes of a kind are laid out once: a reference met after that adds nothing.
        if !hidden && self.notes_read[kind as usize] && known.is_none_or(|at| self.notes[at].hidden)
        {
            self.unread();
        }
        match known.map(|at| &mut self.notes[at]) {
            Some(note) => note.hidden &= hidden,
            None => self.notes.push(Reference {
                kind,
                id: id.to_owned(),
                hidden,
            }),
        }
    }

    /// Lays out the notes of one kind that the text refers to, in that order.
    pub(super) fn read_notes(
        &mut self,
        package: &mut Package<'_>,
        related: &[Relationship],
        kind: Note,
    ) -> Result<(), ExtractError> {
        let references: Vec<(String, bool)> = self
            .notes
            .iter()
            .filter(|note| note.kind == kind)
            .map(|note| (note.id.clone(), note.hidden))
            .collect();
        self.notes_read[kind as usize] = true;
        if references.is_empty() {
            return Ok(());
        }
        let (element, relationship) = kind.names();
        let xml = match target(related, relationship) {
            Some(name) => package.part(name)?,
            None => None,
        };
        let Some(xml) = xml else {
            self.unread();
            return Ok(());
        };
        let document = parse(&xml)?;
        let notes: HashMap<&str, Node<'_, '_>> = elements(document.root_element())
            .into_iter()
            .filter(|node| is_w(*node, element))
            .filter_map(|node| Some((value(node, "id")?, node)))
            .collect();
        let number = self.parts.len();
        self.parts.push(Part::default());
        for (id, hidden) in references {
            let Some(&note) = notes.get(id.as_str()) else {
                self.unread();
                continue;
            };
            if matches!(
                value(note, "type"),
                Some("separator" | "continuationSeparator" | "continuationNotice")
            ) {
                continue;
            }
            let section = self.sections[0];
            let mut flow = Flow::part(section, number, section.top);
            flow.unplaced = true;
            flow.concealed = hidden;
            let (shapes, layered) = (self.shapes.len(), self.layered);
            self.lay_out(note, &mut flow)?;
            // A note that is not shown adds no shape.
            if hidden {
                self.shapes.truncate(shapes);
                self.layered = layered;
            }
        }
        Ok(())
    }

    /// The area of a shape of a part without a place: a header's or footer's as estimated, and
    /// a note's, which may be anywhere, the whole page.
    pub(super) fn unplaced_area(&self, flow: &Flow, area: Rect) -> Rect {
        let note = flow
            .part
            .is_some_and(|part| self.parts[part].ids.is_empty());
        if note {
            Rect {
                x0: 0.0,
                y0: 0.0,
                x1: flow.section.width,
                y1: flow.section.height,
            }
        } else {
            area
        }
    }

    /// The base text of a ruby, in place. The text above it is not read.
    pub(super) fn ruby<'n, 'input>(
        &mut self,
        ruby: Node<'n, 'input>,
        open: &mut super::Open<'n, 'input>,
        flow: &mut Flow,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if child(ruby, "rt").is_some_and(|annotation| {
            annotation.descendants().any(|node| {
                is_w(node, "t") && node.text().is_some_and(|text| !text.trim().is_empty())
            })
        }) {
            self.unread();
        }
        match child(ruby, "rubyBase") {
            Some(base) => self.inline(base, open, flow, depth),
            None => Ok(()),
        }
    }
}
