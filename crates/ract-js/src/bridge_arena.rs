//! The per-frame node context the selector engine walks. Each element of the React tree has one entry, keyed by its
//! node path, with links to its parent, its element siblings and its first element child. Fragments have no entry:
//! their children are siblings of the elements around them, as they are in the DOM.

use std::collections::{HashMap, HashSet};

use aura_core::depth::MAX_DEPTH;
use ract_css::{CompiledSelector, ElementState, SelectorElement};
use rquickjs::{Object, Value};

use crate::qjs::{arr_get, arr_len, get_bool, get_num, get_str, val_to_f64, val_to_str};

/// No node: the link a node does not have.
pub(crate) const NONE: u32 = u32::MAX;

struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    parent: u32,
    prev: u32,
    next: u32,
    first_child: u32,
    has_text: bool,
}

/// One frame's nodes. It is rebuilt every render, and its vectors are kept between frames.
#[derive(Default)]
pub(crate) struct Arena {
    nodes: Vec<Node>,
    by_path: HashMap<String, u32>,
    /// The levels of the values it was built from. What is past `MAX_DEPTH` was left out, and counts as one level more.
    pub(crate) levels: usize,
}

impl Arena {
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.by_path.clear();
        self.levels = 0;
    }

    /// Adds an element under `parent`, after its sibling `prev` (or as its first child when `prev` is none).
    pub(crate) fn add(&mut self, path: &str, tag: &str, parent: u32, prev: u32) -> u32 {
        let idx = self.nodes.len() as u32;
        self.nodes.push(Node {
            tag: tag.to_string(),
            attrs: Vec::new(),
            parent,
            prev,
            next: NONE,
            first_child: NONE,
            has_text: false,
        });
        if prev != NONE {
            self.nodes[prev as usize].next = idx;
        } else if parent != NONE {
            self.nodes[parent as usize].first_child = idx;
        }
        self.by_path.insert(path.to_string(), idx);
        idx
    }

    /// The entry for the element at `path`. An element the build pass did not see gets an entry with no links, so it
    /// matches only rules that need no ancestors or siblings.
    // shortcut: an element the build pass did not visit matches with no ancestors or siblings, upgrade when every render path is built with the tree.
    pub(crate) fn node<'js>(&mut self, path: &str, tag: &str, props: Option<&Object<'js>>, keys: &HashSet<String>) -> u32 {
        if let Some(&idx) = self.by_path.get(path) {
            return idx;
        }
        let idx = self.add(path, tag, NONE, NONE);
        if let Some(props) = props {
            set_attrs(self, idx, props, keys);
        }
        idx
    }

    pub(crate) fn set_attr(&mut self, idx: u32, name: &str, value: String) {
        self.nodes[idx as usize].attrs.push((name.to_string(), value));
    }

    pub(crate) fn element(&self, idx: u32) -> ArenaRef<'_> {
        ArenaRef { arena: self, idx }
    }

    fn mark_text(&mut self, parent: u32) {
        if parent != NONE {
            self.nodes[parent as usize].has_text = true;
        }
    }
}

/// Adds the React value at `path` under `parent`, after the sibling `prev`. Text marks its parent, and a fragment
/// passes its children on to `parent`, so they follow the elements before it. Mirrors the render walk. `level` is the
/// value's own, 1 for the root's.
pub(crate) fn build_value<'js>(
    arena: &mut Arena,
    val: &Value<'js>,
    level: usize,
    parent: u32,
    path: &str,
    prev: &mut u32,
    keys: &HashSet<String>,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    arena.levels = arena.levels.max(level);
    if level > MAX_DEPTH {
        return;
    }
    let tag = get_str(obj, "type").unwrap_or_default();
    if tag == "__text__" {
        let text = obj
            .get::<_, Value<'js>>("props")
            .ok()
            .and_then(|v| v.into_object())
            .and_then(|p| get_str(&p, "value"))
            .unwrap_or_default();
        if !text.is_empty() {
            arena.mark_text(parent);
        }
        return;
    }
    if tag == "__fragment__" {
        build_children(arena, obj, level, parent, path, prev, keys);
        return;
    }
    let idx = arena.add(path, &tag, parent, *prev);
    *prev = idx;
    if let Some(props) = obj.get::<_, Value<'js>>("props").ok().and_then(|v| v.into_object()) {
        set_attrs(arena, idx, &props, keys);
    }
    let mut own_prev = NONE;
    build_children(arena, obj, level, idx, path, &mut own_prev, keys);
}

fn build_children<'js>(
    arena: &mut Arena,
    obj: &Object<'js>,
    level: usize,
    parent: u32,
    parent_path: &str,
    prev: &mut u32,
    keys: &HashSet<String>,
) {
    let Some(arr) = obj.get::<_, Value<'js>>("children").ok().and_then(|v| v.into_object()) else {
        return;
    };
    for i in 0..arr_len(&arr) {
        if let Ok(item) = arr_get(&arr, i) {
            build_value(arena, &item, level + 1, parent, &format!("{parent_path}.{i}"), prev, keys);
        }
    }
}

/// The attributes the sheet can read, from the element's props. `class` and `id` always; other names only when a
/// selector reads them. A false or null prop is absent, so `[disabled]` does not match `disabled={false}`.
fn set_attrs<'js>(arena: &mut Arena, idx: u32, props: &Object<'js>, keys: &HashSet<String>) {
    if let Some(class) = get_str(props, "className").or_else(|| get_str(props, "class")) {
        arena.set_attr(idx, "class", class);
    }
    if let Some(id) = get_str(props, "id") {
        arena.set_attr(idx, "id", id);
    }
    for key in keys {
        if key == "class" || key == "id" {
            continue;
        }
        let prop = match key.as_str() {
            "readonly" => "readOnly",
            "for" => "htmlFor",
            "tabindex" => "tabIndex",
            other => other,
        };
        let Ok(value) = props.get::<_, Value<'js>>(prop) else {
            continue;
        };
        if let Some(on) = value.as_bool() {
            if on {
                arena.set_attr(idx, key, "true".to_string());
            }
        } else if value.is_null() || value.is_undefined() {
            continue;
        } else if let Some(text) = val_to_str(&value) {
            arena.set_attr(idx, key, text);
        } else if let Some(n) = val_to_f64(&value) {
            arena.set_attr(idx, key, n.to_string());
        }
    }
}

/// `__ract_selector_attrs(selector)`: the attribute names a selector reads, which a host snapshot must copy.
pub(crate) fn selector_attrs(selector: String) -> Vec<String> {
    CompiledSelector::new(&selector).attr_names()
}

/// `__ract_select(selector, nodes)`: the indices of the nodes the selector matches, in order. `nodes` is a host
/// snapshot in document order, each `{tag, parent, prev, text, attrs}`: `parent` and `prev` are earlier indices, -1
/// for none, `text` says the node has a text child, and `attrs` is a flat `[name, value, ...]` list.
pub(crate) fn select_nodes<'js>(selector: String, nodes: Object<'js>) -> Vec<u32> {
    let compiled = CompiledSelector::new(&selector);
    let mut arena = Arena::default();
    for i in 0..arr_len(&nodes) {
        // Every entry takes a slot, even a malformed one, so indices stay aligned with the caller's list.
        let node = arr_get(&nodes, i).ok().and_then(|v| v.into_object());
        let field = |key: &str| node.as_ref().and_then(|n| get_num(n, key));
        let tag = node.as_ref().and_then(|n| get_str(n, "tag")).unwrap_or_default();
        let parent = link(field("parent"), i);
        let prev = link(field("prev"), i);
        let idx = arena.add(&i.to_string(), &tag, parent, prev);
        let Some(node) = node else { continue };
        arena.nodes[idx as usize].has_text = get_bool(&node, "text") == Some(true);
        let Some(attrs) = node.get::<_, Value<'js>>("attrs").ok().and_then(|v| v.into_object()) else { continue };
        for k in 0..arr_len(&attrs) / 2 {
            let name = arr_get(&attrs, 2 * k).ok().and_then(|v| val_to_str(&v));
            let value = arr_get(&attrs, 2 * k + 1).ok().and_then(|v| val_to_str(&v));
            if let (Some(name), Some(value)) = (name, value) {
                arena.set_attr(idx, &name, value);
            }
        }
    }
    (0..arena.nodes.len() as u32).filter(|&idx| compiled.matches(&arena.element(idx))).collect()
}

/// A link to an earlier entry, or NONE. A link at or past `before` would point forward, so it is dropped.
fn link(value: Option<f64>, before: usize) -> u32 {
    match value {
        Some(n) if n >= 0.0 && (n as usize) < before => n as u32,
        _ => NONE,
    }
}

/// An entry of the arena, as a selector element. Links are indices into the same arena.
#[derive(Clone, Copy)]
pub(crate) struct ArenaRef<'a> {
    arena: &'a Arena,
    idx: u32,
}

impl<'a> ArenaRef<'a> {
    fn node(&self) -> &'a Node {
        let arena: &'a Arena = self.arena;
        &arena.nodes[self.idx as usize]
    }

    fn link(&self, idx: u32) -> Option<Self> {
        (idx != NONE).then_some(ArenaRef { arena: self.arena, idx })
    }
}

impl SelectorElement for ArenaRef<'_> {
    fn tag(&self) -> &str {
        &self.node().tag
    }

    fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    fn class_names(&self) -> &str {
        self.attr("class").unwrap_or("")
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.node().attrs.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn parent(&self) -> Option<Self> {
        self.link(self.node().parent)
    }

    fn prev_sibling(&self) -> Option<Self> {
        self.link(self.node().prev)
    }

    fn next_sibling(&self) -> Option<Self> {
        self.link(self.node().next)
    }

    fn first_child(&self) -> Option<Self> {
        self.link(self.node().first_child)
    }

    fn state(&self) -> ElementState {
        ElementState::default()
    }

    fn is_root(&self) -> bool {
        self.node().parent == NONE
    }

    fn has_text_or_element_children(&self) -> bool {
        self.node().has_text || self.node().first_child != NONE
    }

    fn is_same(&self, other: &Self) -> bool {
        std::ptr::eq(self.arena, other.arena) && self.idx == other.idx
    }
}
