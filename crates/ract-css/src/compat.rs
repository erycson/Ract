//! The string-keyed entry points that predate the selector engine. Each one builds a detached element from the names it
//! is given and resolves it with the engine, so no string-key matching remains here.
//!
//! The encodings are the ones the bridge used: an ancestor entry is `<tag>` for a new element, a plain name or `.name`
//! for a class of the current element, and `[k=v]` for an attribute of it. A `nth-child` attribute gives the element's
//! position among siblings, which are made up as detached previous siblings.

use std::rc::Rc;

use aura_layout::Style;

use crate::selector_match::{ElementState, SelectorElement};
use crate::CssStylesheet;

struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    parent: Option<Detached>,
    prev: Option<Detached>,
}

/// A node of a detached chain. Its children and next siblings are not modelled.
#[derive(Clone)]
pub(crate) struct Detached(Rc<Node>);

impl SelectorElement for Detached {
    fn tag(&self) -> &str {
        &self.0.tag
    }

    fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    fn class_names(&self) -> &str {
        self.attr("class").unwrap_or("")
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.0.attrs.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn parent(&self) -> Option<Self> {
        self.0.parent.clone()
    }

    fn prev_sibling(&self) -> Option<Self> {
        self.0.prev.clone()
    }

    fn next_sibling(&self) -> Option<Self> {
        None
    }

    fn first_child(&self) -> Option<Self> {
        None
    }

    fn state(&self) -> ElementState {
        ElementState::default()
    }

    fn is_root(&self) -> bool {
        self.0.parent.is_none()
    }

    fn has_text_or_element_children(&self) -> bool {
        false
    }

    fn is_same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// The element at the end of a chain of ancestor entries, with its attributes and previous sibling.
fn detached(
    tag: &str,
    class_name: Option<&str>,
    attrs: &[(&str, &str)],
    ancestors: &[String],
    previous: Option<(&str, &str, bool)>,
) -> Detached {
    let mut chain: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for entry in ancestors {
        if let Some(name) = entry.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            chain.push((name.to_string(), Vec::new()));
            continue;
        }
        if chain.is_empty() {
            chain.push((String::new(), Vec::new()));
        }
        let current = &mut chain.last_mut().expect("a chain entry was just ensured").1;
        if entry.starts_with('[') {
            if let Some((key, value)) = entry.trim_start_matches('[').trim_end_matches(']').split_once('=') {
                current.push((key.to_string(), value.to_string()));
            }
        } else if !entry.contains('[') {
            // A class name, bare or with the dot of the encoded form.
            push_class(current, entry.trim_start_matches('.'));
        }
    }
    let mut parent: Option<Detached> = None;
    for (name, node_attrs) in chain {
        let node = Detached(Rc::new(Node { tag: name, attrs: node_attrs, parent: parent.clone(), prev: None }));
        parent = Some(node);
    }
    let position = attrs.iter().find(|(k, _)| *k == "nth-child").and_then(|(_, v)| v.parse::<usize>().ok());
    // shortcut: the legacy string API builds the whole run of previous siblings, so nth-child walks O(n) per element on wide lists; upgrade by passing real sibling nodes (the bridge does not use this path after phase 2)
    let mut prev: Option<Detached> = None;
    for _ in 1..position.unwrap_or(1) {
        prev = Some(Detached(Rc::new(Node {
            tag: String::new(),
            attrs: Vec::new(),
            parent: parent.clone(),
            prev: prev.clone(),
        })));
    }
    if let Some((prev_tag, prev_class, prev_checked)) = previous {
        let mut prev_attrs = Vec::new();
        push_class(&mut prev_attrs, prev_class);
        if prev_checked {
            prev_attrs.push(("checked".to_string(), "true".to_string()));
        }
        prev = Some(Detached(Rc::new(Node {
            tag: prev_tag.to_string(),
            attrs: prev_attrs,
            parent: parent.clone(),
            prev,
        })));
    }
    let mut own: Vec<(String, String)> = attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    if let Some(classes) = class_name {
        push_class(&mut own, classes);
    }
    Detached(Rc::new(Node { tag: tag.to_string(), attrs: own, parent, prev }))
}

/// Adds class names to an element's `class` attribute, space separated.
fn push_class(attrs: &mut Vec<(String, String)>, names: &str) {
    let names: Vec<&str> = names.split_whitespace().collect();
    if names.is_empty() {
        return;
    }
    match attrs.iter_mut().find(|(key, _)| key == "class") {
        Some((_, value)) => {
            for name in names {
                value.push(' ');
                value.push_str(name);
            }
        }
        None => attrs.push(("class".to_string(), names.join(" "))),
    }
}

impl CssStylesheet {
    pub fn resolve(&self, tag: &str, class_name: Option<&str>, base: Option<Style>) -> Style {
        self.resolve_with_ancestors(tag, class_name, &[], base)
    }

    pub fn resolve_with_ancestors(
        &self,
        tag: &str,
        class_name: Option<&str>,
        ancestor_classes: &[String],
        base: Option<Style>,
    ) -> Style {
        self.resolve_with_attrs(tag, class_name, &[], ancestor_classes, base)
    }

    pub fn resolve_with_attrs(
        &self,
        tag: &str,
        class_name: Option<&str>,
        attrs: &[(&str, &str)],
        ancestor_classes: &[String],
        base: Option<Style>,
    ) -> Style {
        self.resolve_with_sibling(tag, class_name, attrs, ancestor_classes, None, base)
    }

    pub fn resolve_with_sibling(
        &self,
        tag: &str,
        class_name: Option<&str>,
        attrs: &[(&str, &str)],
        ancestor_classes: &[String],
        previous: Option<(&str, &str, bool)>,
        base: Option<Style>,
    ) -> Style {
        let el = detached(tag, class_name, attrs, ancestor_classes, previous);
        self.resolve_element(&el, base.unwrap_or_default())
    }

    pub fn resolve_placeholder(&self, tag: &str, ancestors: &[String], base: &Style) -> Style {
        let el = detached(tag, None, &[], ancestors, None);
        self.resolve_placeholder_style(&el, base)
    }

    pub fn resolve_focus(&self, tag: &str, classes: Option<&str>, base: &Style) -> Style {
        let el = detached(tag, classes, &[], &[], None);
        self.resolve_state(&el, base, ElementState::FOCUS).unwrap_or_else(|| base.clone())
    }
}
