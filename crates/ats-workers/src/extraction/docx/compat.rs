//! Markup compatibility (ECMA-376 Part 3): the elements of a tree as Word renders them.
//! Every walk over a package part goes through [`elements`].

use roxmltree::Node;

const MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

/// The namespaces Word 2019 understands (ADR 0016 A1). A newer one is not added without the
/// spec: content Word 2019 skips must not reach the extracted text.
const UNDERSTOOD: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://schemas.openxmlformats.org/officeDocument/2006/math",
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://schemas.openxmlformats.org/drawingml/2006/picture",
    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
    MC,
    "urn:schemas-microsoft-com:vml",
    "urn:schemas-microsoft-com:office:office",
    "urn:schemas-microsoft-com:office:word",
    "http://schemas.microsoft.com/office/word/2006/wordml",
    "http://schemas.microsoft.com/office/word/2010/wordml",
    "http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas",
    "http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing",
    "http://schemas.microsoft.com/office/word/2010/wordprocessingGroup",
    "http://schemas.microsoft.com/office/word/2010/wordprocessingInk",
    "http://schemas.microsoft.com/office/word/2010/wordprocessingShape",
    "http://schemas.microsoft.com/office/word/2012/wordml",
    "http://schemas.microsoft.com/office/word/2015/wordml/symex",
    "http://schemas.microsoft.com/office/word/2016/wordml/cid",
    "http://schemas.microsoft.com/office/drawing/2014/chartex",
    "http://schemas.microsoft.com/office/drawing/2015/9/8/chartex",
];

/// How many compatibility wrappers may sit inside one another.
const MAX_WRAPPERS: usize = 32;

/// The child elements of `node`, with alternate content and ignorable elements resolved.
pub(super) fn elements<'a, 'input>(node: Node<'a, 'input>) -> Vec<Node<'a, 'input>> {
    let mut found = Vec::new();
    collect(node, 0, &mut found);
    found
}

fn collect<'a, 'input>(node: Node<'a, 'input>, depth: usize, found: &mut Vec<Node<'a, 'input>>) {
    if depth > MAX_WRAPPERS {
        return;
    }
    for child in node.children().filter(Node::is_element) {
        let namespace = child.tag_name().namespace();
        if namespace == Some(MC) && child.tag_name().name() == "AlternateContent" {
            if let Some(branch) = branch(child) {
                collect(branch, depth + 1, found);
            }
        } else if namespace.is_some_and(|namespace| {
            !UNDERSTOOD.contains(&namespace) && is_ignorable(child, namespace)
        }) {
            if is_processed(child) {
                collect(child, depth + 1, found);
            }
        } else {
            found.push(child);
        }
    }
}

/// The first choice whose requirements are all understood, else the fallback.
fn branch<'a, 'input>(alternate: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let named = |name: &'static str| {
        alternate.children().filter(move |child| {
            child.tag_name().namespace() == Some(MC) && child.tag_name().name() == name
        })
    };
    named("Choice")
        .find(|choice| {
            choice.attribute("Requires").is_some_and(|requires| {
                requires.split_whitespace().all(|prefix| {
                    choice
                        .lookup_namespace_uri(Some(prefix))
                        .is_some_and(|uri| UNDERSTOOD.contains(&uri))
                })
            })
        })
        .or_else(|| named("Fallback").next())
}

/// Whether `mc:Ignorable` on `element` or an ancestor lists `namespace`.
fn is_ignorable(element: Node<'_, '_>, namespace: &str) -> bool {
    element.ancestors().any(|scope| {
        scope
            .attribute((MC, "Ignorable"))
            .is_some_and(|prefixes| {
                prefixes
                    .split_whitespace()
                    .any(|prefix| scope.lookup_namespace_uri(Some(prefix)) == Some(namespace))
            })
    })
}

/// Whether `mc:ProcessContent` names this ignorable element.
fn is_processed(element: Node<'_, '_>) -> bool {
    let tag = element.tag_name();
    element.ancestors().any(|scope| {
        scope
            .attribute((MC, "ProcessContent"))
            .is_some_and(|names| {
                names.split_whitespace().any(|name| {
                    name.split_once(':').is_some_and(|(prefix, local)| {
                        (local == "*" || local == tag.name())
                            && scope.lookup_namespace_uri(Some(prefix)) == tag.namespace()
                    })
                })
            })
    })
}
