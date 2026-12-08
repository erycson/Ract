//! Matching a parsed selector against an element. The matcher walks right to left, with backtracking for the
//! descendant and general-sibling combinators, and asks the element for its tree links through [`SelectorElement`].

use serde::{Deserialize, Serialize};

use std::collections::HashSet;

use crate::selector_parse::{parse_selector_list, AttrOp, AttrSel, Comb, Complex, Compound, Pseudo, Simple};
use crate::stylesheet::{collect_attr_keys, STATE_ATTRS};

/// Dynamic element state that selectors can test.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementState(u8);

impl ElementState {
    pub const HOVER: Self = Self(1);
    pub const ACTIVE: Self = Self(2);
    pub const FOCUS: Self = Self(4);
    pub const FOCUS_WITHIN: Self = Self(8);

    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for ElementState {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// What the matcher needs from a node. Siblings and children are element nodes only. Text counts only for `:empty`.
/// Implementations identify nodes with `is_same`, which compares identity, not content.
pub trait SelectorElement: Sized + Clone {
    fn tag(&self) -> &str;
    fn id(&self) -> Option<&str>;
    /// The class attribute, space separated. Class selectors and the class buckets read it.
    fn class_names(&self) -> &str;
    fn has_class(&self, class: &str) -> bool {
        self.class_names().split_ascii_whitespace().any(|c| c == class)
    }
    /// An attribute value by lowercase name. `class` and `id` are also available through it.
    fn attr(&self, name: &str) -> Option<&str>;
    fn parent(&self) -> Option<Self>;
    fn prev_sibling(&self) -> Option<Self>;
    fn next_sibling(&self) -> Option<Self>;
    fn first_child(&self) -> Option<Self>;
    fn state(&self) -> ElementState;
    /// The document root, which `:root` matches.
    fn is_root(&self) -> bool;
    /// Whether the node has any child, element or text. `:empty` is the negation.
    fn has_text_or_element_children(&self) -> bool;
    fn is_same(&self, other: &Self) -> bool;
}

/// The state a match runs under. A variant forces `forced` on the one element `forced_on`, as a hover or focus
/// style for it, and on the ancestors of `forced_above`, as a hovered ancestor does for its descendants.
pub(crate) struct MatchEnv<'a, E> {
    pub forced_on: Option<&'a E>,
    pub forced_above: Option<&'a E>,
    pub forced: ElementState,
}

impl<E: SelectorElement> MatchEnv<'_, E> {
    pub(crate) fn plain() -> Self {
        Self { forced_on: None, forced_above: None, forced: ElementState::default() }
    }

    fn state_of(&self, el: &E) -> ElementState {
        let mut state = el.state();
        let forced_here = self.forced_on.is_some_and(|target| target.is_same(el)) || self.is_above(el);
        if forced_here {
            state = state | self.forced;
        }
        state
    }

    /// Whether `el` is an ancestor of the `forced_above` element.
    fn is_above(&self, el: &E) -> bool {
        let Some(subject) = self.forced_above else {
            return false;
        };
        let mut cursor = subject.parent();
        while let Some(ancestor) = cursor {
            if ancestor.is_same(el) {
                return true;
            }
            cursor = ancestor.parent();
        }
        false
    }
}

/// A selector list parsed once, for matching the nodes of a host tree. Text that does not parse compiles to an empty
/// list, which matches nothing.
pub struct CompiledSelector(Vec<Complex>);

impl CompiledSelector {
    pub fn new(text: &str) -> Self {
        Self(parse_selector_list(text))
    }

    /// The attributes a match reads: the state set the stylesheet always keeps, `class`, and any a selector names.
    pub fn attr_names(&self) -> Vec<String> {
        let mut names: HashSet<String> = STATE_ATTRS.iter().map(|s| s.to_string()).collect();
        names.insert("class".to_string());
        for complex in &self.0 {
            collect_attr_keys(complex, &mut names);
        }
        names.into_iter().collect()
    }

    pub fn matches<E: SelectorElement>(&self, el: &E) -> bool {
        matches_list(&MatchEnv::plain(), el, &self.0)
    }
}

/// Nodes a `:has()` walk may visit for one relative selector.
// shortcut: 1024 nodes per `:has()` walk, so a match deep in a huge subtree can be missed; upgrade when a real page's `:has()` misses one, with a per-subtree index of descendant tags
const HAS_BUDGET: u32 = 1024;

pub(crate) fn matches_complex<E: SelectorElement>(env: &MatchEnv<'_, E>, el: &E, complex: &Complex) -> bool {
    compound_matches(env, el, &complex.subject) && match_rest(env, el, &complex.rest, 0, &|_| true)
}

pub(crate) fn matches_list<E: SelectorElement>(env: &MatchEnv<'_, E>, el: &E, list: &[Complex]) -> bool {
    list.iter().any(|complex| matches_complex(env, el, complex))
}

/// Matches the compounds left of `el` from `rest[idx]` on. `end` tests the element reached at the leftmost compound.
fn match_rest<E, F>(env: &MatchEnv<'_, E>, el: &E, rest: &[(Comb, Compound)], idx: usize, end: &F) -> bool
where
    E: SelectorElement,
    F: Fn(&E) -> bool,
{
    let Some((comb, compound)) = rest.get(idx) else {
        return end(el);
    };
    match comb {
        Comb::Child => el
            .parent()
            .is_some_and(|p| compound_matches(env, &p, compound) && match_rest(env, &p, rest, idx + 1, end)),
        Comb::Descendant => {
            let mut cursor = el.parent();
            while let Some(ancestor) = cursor {
                if compound_matches(env, &ancestor, compound) && match_rest(env, &ancestor, rest, idx + 1, end) {
                    return true;
                }
                cursor = ancestor.parent();
            }
            false
        }
        Comb::Adjacent => el
            .prev_sibling()
            .is_some_and(|p| compound_matches(env, &p, compound) && match_rest(env, &p, rest, idx + 1, end)),
        Comb::General => {
            let mut cursor = el.prev_sibling();
            while let Some(sibling) = cursor {
                if compound_matches(env, &sibling, compound) && match_rest(env, &sibling, rest, idx + 1, end) {
                    return true;
                }
                cursor = sibling.prev_sibling();
            }
            false
        }
    }
}

pub(crate) fn compound_matches<E: SelectorElement>(env: &MatchEnv<'_, E>, el: &E, compound: &Compound) -> bool {
    compound.simples.iter().all(|simple| simple_matches(env, el, simple))
}

fn simple_matches<E: SelectorElement>(env: &MatchEnv<'_, E>, el: &E, simple: &Simple) -> bool {
    match simple {
        Simple::Type(name) => el.tag().eq_ignore_ascii_case(name),
        Simple::Id(id) => el.id() == Some(id.as_str()),
        Simple::Class(class) => el.has_class(class),
        Simple::Attr(attr) => attr_matches(el, attr),
        Simple::Pseudo(pseudo) => pseudo_matches(env, el, pseudo),
    }
}

fn attr_matches<E: SelectorElement>(el: &E, attr: &AttrSel) -> bool {
    let Some(value) = el.attr(&attr.name) else {
        return false;
    };
    let expected = attr.value.as_str();
    let ci = attr.case_insensitive;
    let eq = |a: &str, b: &str| if ci { a.eq_ignore_ascii_case(b) } else { a == b };
    let contains = |haystack: &str, needle: &str| {
        if ci {
            haystack.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
        } else {
            haystack.contains(needle)
        }
    };
    match attr.op {
        AttrOp::Exists => true,
        AttrOp::Equals => eq(value, expected),
        // Matches a whitespace-separated word. An empty value or one with whitespace never matches.
        AttrOp::Includes => {
            !expected.is_empty()
                && !expected.contains(char::is_whitespace)
                && value.split_ascii_whitespace().any(|word| eq(word, expected))
        }
        AttrOp::DashMatch => {
            eq(value, expected)
                || (value.len() > expected.len()
                    && value.is_char_boundary(expected.len())
                    && eq(&value[..expected.len()], expected)
                    && value.as_bytes()[expected.len()] == b'-')
        }
        AttrOp::Prefix => {
            !expected.is_empty()
                && value.len() >= expected.len()
                && value.is_char_boundary(expected.len())
                && eq(&value[..expected.len()], expected)
        }
        AttrOp::Suffix => {
            !expected.is_empty()
                && value.len() >= expected.len()
                && value.is_char_boundary(value.len() - expected.len())
                && eq(&value[value.len() - expected.len()..], expected)
        }
        AttrOp::Substring => !expected.is_empty() && contains(value, expected),
    }
}

fn attr_true<E: SelectorElement>(el: &E, name: &str) -> bool {
    el.attr(name).is_some_and(|v| v != "false")
}

fn is_form_control(tag: &str) -> bool {
    matches!(tag, "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset")
}

fn is_editable<E: SelectorElement>(el: &E) -> bool {
    if el.attr("contenteditable").is_some_and(|v| v != "false") {
        return true;
    }
    let tag = el.tag();
    let text_like = match tag {
        "textarea" => true,
        "input" => !matches!(
            el.attr("type").unwrap_or("text").to_ascii_lowercase().as_str(),
            "checkbox" | "radio" | "button" | "submit" | "reset" | "image" | "file" | "range" | "color" | "hidden"
        ),
        _ => false,
    };
    text_like && !attr_true(el, "readonly") && !attr_true(el, "disabled")
}

/// The value of `name` on the element or its nearest ancestor that has it.
fn inherited_attr<'e, E: SelectorElement>(el: &E, name: &str) -> Option<String> {
    let mut cursor = Some(el.clone());
    while let Some(node) = cursor {
        if let Some(value) = node.attr(name) {
            return Some(value.to_string());
        }
        cursor = node.parent();
    }
    None
}

/// `:lang(x)` matches the language or a subtag of it, so `en` matches `en-US`.
fn lang_matches(lang: &str, wanted: &str) -> bool {
    lang.eq_ignore_ascii_case(wanted)
        || (lang.len() > wanted.len()
            && lang.is_char_boundary(wanted.len())
            && lang[..wanted.len()].eq_ignore_ascii_case(wanted)
            && lang.as_bytes()[wanted.len()] == b'-')
}

fn pseudo_matches<E: SelectorElement>(env: &MatchEnv<'_, E>, el: &E, pseudo: &Pseudo) -> bool {
    match pseudo {
        Pseudo::NthChild(nth, of) => {
            sibling_position(env, el, false, false, of.as_deref()).is_some_and(|p| nth_matches(*nth, p))
        }
        Pseudo::NthLastChild(nth, of) => {
            sibling_position(env, el, true, false, of.as_deref()).is_some_and(|p| nth_matches(*nth, p))
        }
        Pseudo::NthOfType(nth) => sibling_position(env, el, false, true, None).is_some_and(|p| nth_matches(*nth, p)),
        Pseudo::NthLastOfType(nth) => {
            sibling_position(env, el, true, true, None).is_some_and(|p| nth_matches(*nth, p))
        }
        Pseudo::OnlyChild => {
            sibling_position(env, el, false, false, None) == Some(1)
                && sibling_position(env, el, true, false, None) == Some(1)
        }
        Pseudo::OnlyOfType => {
            sibling_position(env, el, false, true, None) == Some(1)
                && sibling_position(env, el, true, true, None) == Some(1)
        }
        Pseudo::Empty => !el.has_text_or_element_children(),
        Pseudo::Root => el.is_root(),
        Pseudo::Never => false,
        Pseudo::Not(list) => !matches_list(env, el, list),
        Pseudo::Is(list) | Pseudo::Where(list) => matches_list(env, el, list),
        Pseudo::Has(rel) => has_matches(env, el, rel),
        Pseudo::Hover => env.state_of(el).intersects(ElementState::HOVER),
        Pseudo::Active => env.state_of(el).intersects(ElementState::ACTIVE),
        Pseudo::Focus => env.state_of(el).intersects(ElementState::FOCUS),
        Pseudo::FocusWithin => {
            env.state_of(el).intersects(ElementState::FOCUS_WITHIN | ElementState::FOCUS)
        }
        Pseudo::Checked => {
            attr_true(el, "checked") || (el.tag() == "option" && attr_true(el, "selected"))
        }
        Pseudo::Disabled => is_form_control(el.tag()) && attr_true(el, "disabled"),
        Pseudo::Enabled => is_form_control(el.tag()) && !attr_true(el, "disabled"),
        Pseudo::PlaceholderShown => {
            matches!(el.tag(), "input" | "textarea")
                && el.attr("placeholder").is_some_and(|p| !p.is_empty())
                && el.attr("value").is_none_or(|v| v.is_empty())
        }
        Pseudo::AnyLink => matches!(el.tag(), "a" | "area") && el.attr("href").is_some(),
        Pseudo::ReadOnly => !is_editable(el),
        Pseudo::ReadWrite => is_editable(el),
        Pseudo::Required => matches!(el.tag(), "input" | "select" | "textarea") && attr_true(el, "required"),
        Pseudo::Optional => {
            matches!(el.tag(), "input" | "select" | "textarea") && !attr_true(el, "required")
        }
        Pseudo::Indeterminate => {
            (el.tag() == "input"
                && el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
                && attr_true(el, "indeterminate"))
                || (el.tag() == "progress" && el.attr("value").is_none())
        }
        Pseudo::Lang(wanted) => {
            inherited_attr(el, "lang").is_some_and(|lang| wanted.iter().any(|w| lang_matches(&lang, w)))
        }
        Pseudo::Dir(rtl) => {
            let is_rtl = inherited_attr(el, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl"));
            is_rtl == *rtl
        }
    }
}

fn nth_matches(nth: crate::selector_parse::Nth, index: i32) -> bool {
    if nth.a == 0 {
        index == nth.b
    } else {
        let d = index - nth.b;
        d % nth.a == 0 && d / nth.a >= 0
    }
}

/// The 1-based position of `el` among its element siblings, counted from the start or the end. With `of_type`
/// only same-tag siblings count. With `of` only siblings matching that list count, and `el` must match it.
fn sibling_position<E: SelectorElement>(
    env: &MatchEnv<'_, E>,
    el: &E,
    from_end: bool,
    of_type: bool,
    of: Option<&[Complex]>,
) -> Option<i32> {
    if let Some(list) = of {
        if !matches_list(env, el, list) {
            return None;
        }
    }
    let counts = |sibling: &E| {
        (!of_type || sibling.tag().eq_ignore_ascii_case(el.tag()))
            && of.is_none_or(|list| matches_list(env, sibling, list))
    };
    let mut position = 1;
    let mut cursor = if from_end { el.next_sibling() } else { el.prev_sibling() };
    while let Some(sibling) = cursor {
        if counts(&sibling) {
            position += 1;
        }
        cursor = if from_end { sibling.next_sibling() } else { sibling.prev_sibling() };
    }
    Some(position)
}

fn has_matches<E: SelectorElement>(env: &MatchEnv<'_, E>, scope: &E, rel: &[(Comb, Complex)]) -> bool {
    rel.iter().any(|(leading, complex)| {
        let mut budget = HAS_BUDGET;
        let hit = |candidate: &E| {
            compound_matches(env, candidate, &complex.subject)
                && match_rest(env, candidate, &complex.rest, 0, &|leftmost: &E| {
                    anchored(leftmost, scope, *leading)
                })
        };
        match leading {
            Comb::Child | Comb::Descendant => {
                let mut child = scope.first_child();
                while let Some(node) = child {
                    if subtree_any(&node, &hit, &mut budget) {
                        return true;
                    }
                    child = node.next_sibling();
                }
                false
            }
            Comb::Adjacent => scope.next_sibling().is_some_and(|next| subtree_any(&next, &hit, &mut budget)),
            Comb::General => {
                let mut sibling = scope.next_sibling();
                while let Some(node) = sibling {
                    if subtree_any(&node, &hit, &mut budget) {
                        return true;
                    }
                    sibling = node.next_sibling();
                }
                false
            }
        }
    })
}

/// Whether `leftmost` stands in the relation `leading` to the `:has()` scope.
fn anchored<E: SelectorElement>(leftmost: &E, scope: &E, leading: Comb) -> bool {
    match leading {
        Comb::Child => leftmost.parent().is_some_and(|p| p.is_same(scope)),
        Comb::Descendant => {
            let mut cursor = leftmost.parent();
            while let Some(ancestor) = cursor {
                if ancestor.is_same(scope) {
                    return true;
                }
                cursor = ancestor.parent();
            }
            false
        }
        Comb::Adjacent => leftmost.prev_sibling().is_some_and(|p| p.is_same(scope)),
        Comb::General => {
            let mut cursor = leftmost.prev_sibling();
            while let Some(sibling) = cursor {
                if sibling.is_same(scope) {
                    return true;
                }
                cursor = sibling.prev_sibling();
            }
            false
        }
    }
}

/// Whether `hit` holds for `node` or any node below it, within the budget.
fn subtree_any<E, F>(node: &E, hit: &F, budget: &mut u32) -> bool
where
    E: SelectorElement,
    F: Fn(&E) -> bool,
{
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if hit(node) {
        return true;
    }
    let mut child = node.first_child();
    while let Some(c) = child {
        if subtree_any(&c, hit, budget) {
            return true;
        }
        child = c.next_sibling();
    }
    false
}
