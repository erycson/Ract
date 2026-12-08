//! The rule store, its buckets by subject key, and the cascade that turns matching rules into a style.
//!
//! Each complex selector is its own rule, with its own specificity and source position. A rule is filed under the
//! key of its subject: its id, else its first class, else its type, else the universal bucket. An element only
//! tests the rules in the buckets its own id, classes, tag and the universal bucket select.
//!
//! Cascade order: unlayered rules beat layered ones, and later layers beat earlier ones. Within a layer, specificity
//! then source order decides. Important declarations run in a second pass, where the order of the layers reverses.

use std::borrow::Cow;
use std::collections::HashMap;

use aura_layout::{Color, PseudoBox, Style};
use serde::{Deserialize, Serialize};

use crate::resolve::{apply_declarations_with_vars, merge_rule, resolve_css_vars};
use crate::selector_match::{matches_complex, ElementState, MatchEnv, SelectorElement};
use crate::selector_parse::{Complex, PseudoKind, Simple};
use crate::{CssRule, CssStylesheet, BIT_COLOR_INHERIT};

/// The parts of an `::after` rule that restyle a box already made: `:checked::after` moves it or recolours it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct AfterPartial {
    pub translate_x: Option<f32>,
    pub left: Option<f32>,
    pub background: Option<Color>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Rule {
    pub selector: Complex,
    /// Source position across every sheet, so a later rule wins a tie.
    pub order: u32,
    /// 0 for unlayered rules, else the layer's rank by first appearance.
    pub layer: u32,
    /// The state pseudo-classes the selector names. A state variant can change this rule only if they match.
    pub deps: ElementState,
    /// Indices into the sheet's declaration blocks. Selectors in one list share a block.
    pub normal: Option<u32>,
    pub important: Option<u32>,
    /// A full `::after` box, which replaces the element's box. Boxed, because most rules have none.
    pub after_box: Option<Box<PseudoBox>>,
    pub after_partial: Option<Box<AfterPartial>>,
}

impl Rule {
    fn declarations<'a>(&self, decls: &'a [CssRule], important: bool) -> Option<&'a CssRule> {
        let id = if important { self.important } else { self.normal };
        id.map(|i| &decls[i as usize])
    }

    /// The custom properties this rule declares, normal ones first.
    pub(crate) fn locals<'a>(&self, decls: &'a [CssRule]) -> impl Iterator<Item = &'a (String, String)> {
        self.declarations(decls, false)
            .into_iter()
            .chain(self.declarations(decls, true))
            .flat_map(|block| block.local_vars.iter())
    }

    fn has_locals(&self, decls: &[CssRule]) -> bool {
        self.locals(decls).next().is_some()
    }
}

/// Rules filed by the key of their subject. Each rule sits in exactly one bucket.
#[derive(Debug, Default, Clone)]
pub(crate) struct Buckets {
    by_id: HashMap<String, Vec<u32>>,
    by_class: HashMap<String, Vec<u32>>,
    by_tag: HashMap<String, Vec<u32>>,
    universal: Vec<u32>,
}

impl Buckets {
    fn insert(&mut self, index: u32, complex: &Complex) {
        let simples = &complex.subject.simples;
        let find = |want: fn(&Simple) -> Option<&String>| simples.iter().find_map(want);
        if let Some(id) = find(|s| match s {
            Simple::Id(v) => Some(v),
            _ => None,
        }) {
            self.by_id.entry(id.clone()).or_default().push(index);
        } else if let Some(class) = find(|s| match s {
            Simple::Class(v) => Some(v),
            _ => None,
        }) {
            self.by_class.entry(class.clone()).or_default().push(index);
        } else if let Some(tag) = find(|s| match s {
            Simple::Type(v) => Some(v),
            _ => None,
        }) {
            self.by_tag.entry(tag.clone()).or_default().push(index);
        } else {
            self.universal.push(index);
        }
    }

    fn is_empty(&self) -> bool {
        self.by_id.is_empty() && self.by_class.is_empty() && self.by_tag.is_empty() && self.universal.is_empty()
    }

    /// The rules whose subject key this element can have.
    fn candidates<E: SelectorElement>(&self, el: &E, out: &mut Vec<u32>) {
        if let Some(id) = el.id() {
            if let Some(list) = self.by_id.get(id) {
                out.extend_from_slice(list);
            }
        }
        if !self.by_class.is_empty() {
            for class in el.class_names().split_ascii_whitespace() {
                if let Some(list) = self.by_class.get(class) {
                    out.extend_from_slice(list);
                }
            }
        }
        if !self.by_tag.is_empty() {
            let tag = el.tag();
            let key: Cow<'_, str> = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(tag.to_ascii_lowercase())
            } else {
                Cow::Borrowed(tag)
            };
            if let Some(list) = self.by_tag.get(key.as_ref()) {
                out.extend_from_slice(list);
            }
        }
        out.extend_from_slice(&self.universal);
    }
}

/// The buckets for each kind of rule, derived from the rule list. Not stored: rebuilt after a cache load.
#[derive(Debug, Default, Clone)]
pub(crate) struct Index {
    element: Buckets,
    before: Buckets,
    after: Buckets,
    placeholder: Buckets,
    /// Element rules that declare custom properties, which scope variables to their descendants.
    locals: Buckets,
    /// The state pseudo-classes any rule names. When none of them is in a variant, the variant is skipped.
    state_deps: ElementState,
}

impl Index {
    /// Files the rules from `start` on. Rules before `start` are already filed.
    pub(crate) fn add(&mut self, rules: &[Rule], decls: &[CssRule], start: usize) {
        for (offset, rule) in rules[start..].iter().enumerate() {
            let index = (start + offset) as u32;
            self.state_deps = self.state_deps | rule.deps;
            let bucket = match rule.selector.pseudo {
                None => &mut self.element,
                Some(PseudoKind::Before) => &mut self.before,
                Some(PseudoKind::After) => &mut self.after,
                Some(PseudoKind::Placeholder) => &mut self.placeholder,
                Some(PseudoKind::Other) => continue,
            };
            bucket.insert(index, &rule.selector);
            if rule.selector.pseudo.is_none() && rule.has_locals(decls) {
                self.locals.insert(index, &rule.selector);
            }
        }
    }

    pub(crate) fn build(rules: &[Rule], decls: &[CssRule]) -> Self {
        let mut index = Self::default();
        index.add(rules, decls, 0);
        index
    }
}

impl CssStylesheet {
    /// The style of `el`: `base`, with the matching rules applied in cascade order, then its `::before` and `::after`.
    pub fn resolve_element<E: SelectorElement>(&self, el: &E, base: Style) -> Style {
        let env = MatchEnv::plain();
        let mut out = self.cascade(el, &env, None, base);
        if !self.index.after.is_empty() {
            out.after_box = self.after_box(el, &env, out.after_box);
        }
        if !self.index.before.is_empty() {
            let base = Style {
                color: out.color,
                font_size: out.font_size,
                font_weight: out.font_weight,
                line_height: out.line_height,
                content_box: Some(true),
                ..Default::default()
            };
            let pseudo = self.cascade(el, &env, Some(PseudoKind::Before), base);
            if pseudo.generated_content.as_ref().is_some_and(Option::is_some) {
                out.before_style = Some(Box::new(pseudo));
            }
        }
        out
    }

    /// The placeholder style of a form control: `base` with the default placeholder colour, then `::placeholder` rules.
    pub fn resolve_placeholder_style<E: SelectorElement>(&self, el: &E, base: &Style) -> Style {
        let mut style = base.clone();
        style.color = Color::hex("#757575");
        self.cascade(el, &MatchEnv::plain(), Some(PseudoKind::Placeholder), style)
    }

    /// The style of `el` with `state` forced on, which is how hover and focus styles are made. `base` is the element's
    /// style before any rule applies. None when no rule that names `state` matches, so the normal style stands.
    pub fn resolve_state<E: SelectorElement>(&self, el: &E, base: &Style, state: ElementState) -> Option<Style> {
        if !self.index.state_deps.intersects(state) {
            return None;
        }
        // Only the element's own candidate rules can name the state for it, so a miss skips the full match.
        let mut candidates = Vec::new();
        self.index.element.candidates(el, &mut candidates);
        if !candidates.iter().any(|&i| self.rules[i as usize].deps.intersects(state)) {
            return None;
        }
        let env = MatchEnv { forced_on: Some(el), forced: state };
        let matched = self.matched(el, &env, None);
        if !matched.iter().any(|&i| self.rules[i as usize].deps.intersects(state)) {
            return None;
        }
        Some(self.apply(el, base.clone(), &matched))
    }

    fn cascade<E: SelectorElement>(
        &self,
        el: &E,
        env: &MatchEnv<'_, E>,
        pseudo: Option<PseudoKind>,
        base: Style,
    ) -> Style {
        let matched = self.matched(el, env, pseudo);
        self.apply(el, base, &matched)
    }

    /// The rules of the given kind that match `el`, sorted by index and without repeats.
    fn matched<E: SelectorElement>(&self, el: &E, env: &MatchEnv<'_, E>, pseudo: Option<PseudoKind>) -> Vec<u32> {
        let buckets = match pseudo {
            None => &self.index.element,
            Some(PseudoKind::Before) => &self.index.before,
            Some(PseudoKind::After) => &self.index.after,
            Some(PseudoKind::Placeholder) => &self.index.placeholder,
            Some(PseudoKind::Other) => return Vec::new(),
        };
        let mut found = Vec::new();
        buckets.candidates(el, &mut found);
        found.retain(|&i| matches_complex(env, el, &self.rules[i as usize].selector));
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Applies the matched rules: every normal declaration in order, then every important one in order.
    fn apply<E: SelectorElement>(&self, el: &E, base: Style, matched: &[u32]) -> Style {
        let mut out = base;
        let inherited = out.color;
        let mut normal: Vec<u32> = matched
            .iter()
            .copied()
            .filter(|&i| self.rules[i as usize].normal.is_some())
            .collect();
        normal.sort_by_key(|&i| self.normal_key(i));
        let mut important: Vec<u32> = matched
            .iter()
            .copied()
            .filter(|&i| self.rules[i as usize].important.is_some())
            .collect();
        important.sort_by_key(|&i| self.important_key(i));
        let scope = self.scoped_vars(el, &normal, &important);
        for (rules, is_important) in [(&normal, false), (&important, true)] {
            for &i in rules {
                let rule = &self.rules[i as usize];
                let Some(block) = rule.declarations(&self.decls, is_important) else {
                    continue;
                };
                merge_rule(&mut out, block);
                if block.mask & BIT_COLOR_INHERIT != 0 {
                    out.color = inherited;
                }
                if let (Some(scope), Some(var_decls)) = (&scope, &block.var_decls) {
                    apply_declarations_with_vars(&mut out, var_decls, scope);
                }
            }
        }
        out
    }

    /// Custom properties that the matched rules and their ancestors declare, when a matched declaration uses
    /// `var()`. None when no ancestor or matched rule declares one, so the sheet's own variables already hold.
    fn scoped_vars<E: SelectorElement>(
        &self,
        el: &E,
        normal: &[u32],
        important: &[u32],
    ) -> Option<HashMap<String, String>> {
        let uses_var = |list: &[u32], is_important: bool| {
            list.iter().any(|&i| {
                self.rules[i as usize]
                    .declarations(&self.decls, is_important)
                    .is_some_and(|d| d.var_decls.is_some())
            })
        };
        if !uses_var(normal, false) && !uses_var(important, true) {
            return None;
        }
        // Ancestors' declarations, root first, so the nearest ancestor wins.
        let plain = MatchEnv::plain();
        let mut ancestors = Vec::new();
        let mut cursor = el.parent();
        while let Some(ancestor) = cursor {
            cursor = ancestor.parent();
            ancestors.push(ancestor);
        }
        let ancestor_rules: Vec<Vec<u32>> = ancestors
            .iter()
            .rev()
            .map(|ancestor| {
                let mut found = Vec::new();
                self.index.locals.candidates(ancestor, &mut found);
                found.retain(|&i| matches_complex(&plain, ancestor, &self.rules[i as usize].selector));
                found.sort_unstable();
                found.dedup();
                found
            })
            .collect();
        let has_local = normal
            .iter()
            .chain(important.iter())
            .any(|&i| self.rules[i as usize].has_locals(&self.decls))
            || ancestor_rules.iter().any(|list| !list.is_empty());
        if !has_local {
            return None;
        }
        let mut scope = self.vars.clone();
        let decls = &self.decls;
        let define = |scope: &mut HashMap<String, String>, rule: &Rule| {
            for (name, value) in rule.locals(decls) {
                let resolved = resolve_css_vars(value, scope);
                scope.insert(name.clone(), resolved);
            }
        };
        for list in &ancestor_rules {
            for &i in list {
                define(&mut scope, &self.rules[i as usize]);
            }
        }
        for &i in normal.iter().chain(important.iter()) {
            define(&mut scope, &self.rules[i as usize]);
        }
        Some(scope)
    }

    /// The `::after` box after the matched after rules: a full box replaces the current one, and a partial
    /// `:checked` rule restyles it.
    fn after_box<E: SelectorElement>(
        &self,
        el: &E,
        env: &MatchEnv<'_, E>,
        current: Option<PseudoBox>,
    ) -> Option<PseudoBox> {
        let mut matched = self.matched(el, env, Some(PseudoKind::After));
        matched.sort_by_key(|&i| self.normal_key(i));
        let mut current = current;
        for i in matched {
            let rule = &self.rules[i as usize];
            if let Some(full) = &rule.after_box {
                current = Some(**full);
            } else if let (Some(partial), Some(boxed)) = (&rule.after_partial, current.as_mut()) {
                if let Some(translate_x) = partial.translate_x {
                    boxed.translate_x = translate_x;
                }
                if let Some(left) = partial.left {
                    boxed.left = Some(left);
                }
                if let Some(background) = partial.background {
                    boxed.background_color = background;
                }
            }
        }
        current
    }

    fn normal_key(&self, i: u32) -> (u32, u32, u32) {
        let rule = &self.rules[i as usize];
        let layer = if rule.layer == 0 { u32::MAX } else { rule.layer };
        (layer, rule.selector.specificity, rule.order)
    }

    fn important_key(&self, i: u32) -> (u32, u32, u32) {
        let rule = &self.rules[i as usize];
        let layer = if rule.layer == 0 { 0 } else { u32::MAX - rule.layer };
        (layer, rule.selector.specificity, rule.order)
    }
}
