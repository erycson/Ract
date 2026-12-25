//! The rule store, its buckets by subject key, and the cascade that turns matching rules into a style.
//!
//! Each complex selector is its own rule, with its own specificity and source position. A rule is filed under the
//! key of its subject: its id, else its first class, else its type, else the universal bucket. An element only
//! tests the rules in the buckets its own id, classes, tag and the universal bucket select.
//!
//! Cascade order: user-agent rules (from `ua.css`) lose to every author rule. Among author rules, unlayered rules beat
//! layered ones, and later layers beat earlier ones. Within a layer, specificity then source order decides. Important
//! declarations run in a second pass, where the order of the layers reverses and user-agent important rules win.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aura_layout::{Color, PseudoBox, Style, Val};
use serde::{Deserialize, Serialize};

use crate::resolve::{apply_declarations_with_vars, merge_rule, resolve_css_vars};
use crate::selector_match::{compound_matches, matches_complex, ElementState, MatchEnv, SelectorElement};
use crate::selector_parse::{Complex, Compound, Pseudo, PseudoKind, Simple};
use crate::{
    CssRule, CssStylesheet, FontRel, BIT_COLOR_INHERIT, BIT_FLEX_DIR, BIT_FONT_SIZE, BIT_LINE_HEIGHT, BIT_MARGIN_BOTTOM,
    BIT_MARGIN_LEFT, BIT_MARGIN_RIGHT, BIT_MARGIN_TOP,
};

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
    /// A user-agent rule, which loses to every author rule in both passes of the cascade.
    pub ua: bool,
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
    /// Files `index` under the key of `simples`, the subject's simple selectors.
    fn insert(&mut self, index: u32, simples: &[Simple]) {
        let find =|want: fn(&Simple) -> Option<&String>| simples.iter().find_map(want);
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
    /// Element rules with a `:hover` on an ancestor, by subject key. An element takes its within-hover style from these.
    ancestor_rules: Buckets,
    /// The compounds that name `:hover` on an ancestor, the anchors. Empty when no rule reaches an element from above.
    anchors: Vec<Compound>,
    /// The anchors by key, so an element finds its candidate anchors without a scan.
    anchor_buckets: Buckets,
    /// The locals scopes built so far, by the locals rules that define each one. Reset whenever the rules are filed.
    scope_memo: ScopeMemo,
}

/// Locals scopes keyed by the ordered list of locals rules that define them. Clones of an index share it, and they hold
/// the same variables and rules.
type ScopeMemo = Arc<Mutex<HashMap<Vec<u32>, Arc<HashMap<String, String>>>>>;

/// The most scopes kept. A scope is a copy of the sheet's variables, so a full memo is cleared rather than grown.
const SCOPE_MEMO_LIMIT: usize = 256;

/// The hover styles of one element, for the paint pass.
#[derive(Debug, Clone, Default)]
pub struct HoverStyles {
    /// `base` with the element and its ancestors hovered, when a `:hover` rule names the element itself.
    pub hovered: Option<Style>,
    /// `base` with only an ancestor hovered, when a `:hover` rule names an ancestor and the element matches it.
    pub within: Option<Style>,
    /// Whether the element matches a `:hover` compound as an ancestor, so its descendants take `within` while it is hovered.
    pub anchor: bool,
}

impl Index {
    /// Files the rules from `start` on. Rules before `start` are already filed.
    pub(crate) fn add(&mut self, rules: &[Rule], decls: &[CssRule], start: usize) {
        self.scope_memo = ScopeMemo::default();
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
            bucket.insert(index, &rule.selector.subject.simples);
            if rule.selector.pseudo.is_none() {
                if rule.has_locals(decls) {
                    self.locals.insert(index, &rule.selector.subject.simples);
                }
                self.file_ancestor_hover(index, &rule.selector);
            }
        }
    }

    /// Files the anchors of `complex` and, when it has any, the rule itself under its subject.
    fn file_ancestor_hover(&mut self, index: u32, complex: &Complex) {
        let before = self.anchors.len();
        collect_anchors(complex, &mut self.anchors);
        if self.anchors.len() == before {
            return;
        }
        self.ancestor_rules.insert(index, &complex.subject.simples);
        for i in before..self.anchors.len() {
            self.anchor_buckets.insert(i as u32, &self.anchors[i].simples);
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
        self.resolve_element_sized(el, base, None)
    }

    /// `resolve_element` where an inline style sets the final font size to `font`. It wins over the sheet's size, and the
    /// em margins and px line height resolve against it, as a browser resolves them against the element's own size.
    pub fn resolve_element_sized<E: SelectorElement>(&self, el: &E, base: Style, font: Option<f32>) -> Style {
        let env = MatchEnv::plain();
        let mut out = self.cascade(el, &env, None, base, font);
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
            let pseudo = self.cascade(el, &env, Some(PseudoKind::Before), base, None);
            if pseudo.generated_content.as_ref().is_some_and(Option::is_some) {
                out.before_style = Some(Box::new(pseudo));
            }
        }
        out
    }

    /// Whether a rule that matches `el` sets its flex direction.
    pub fn sets_flex_direction<E: SelectorElement>(&self, el: &E) -> bool {
        self.matched(el, &MatchEnv::plain(), None).iter().any(|&i| {
            let rule = &self.rules[i as usize];
            [false, true]
                .into_iter()
                .filter_map(|important| rule.declarations(&self.decls, important))
                .any(|block| block.mask & BIT_FLEX_DIR != 0)
        })
    }

    /// The placeholder style of a form control: `base` with the default placeholder colour, then `::placeholder` rules.
    pub fn resolve_placeholder_style<E: SelectorElement>(&self, el: &E, base: &Style) -> Style {
        let mut style = base.clone();
        style.color = Color::hex("#757575");
        self.cascade(el, &MatchEnv::plain(), Some(PseudoKind::Placeholder), style, None)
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
        let env = MatchEnv { forced_on: Some(el), forced_above: None, forced: state };
        let matched = self.matched(el, &env, None);
        if !matched.iter().any(|&i| self.rules[i as usize].deps.intersects(state)) {
            return None;
        }
        Some(self.apply(el, base.clone(), &matched, None))
    }

    /// The hover styles of `el` over `base`, the style before any rule applies. Each part is None or false when no
    /// `:hover` rule can reach it, and a sheet with no descendant hover rule matches nothing extra.
    pub fn resolve_hover<E: SelectorElement>(&self, el: &E, base: &Style) -> HoverStyles {
        HoverStyles {
            hovered: self.resolve_hovered(el, base),
            within: self.resolve_within(el, base),
            anchor: self.is_anchor(el),
        }
    }

    /// `base` with `el` and its ancestors hovered. None unless a `:hover` rule names `el` itself: the gate looks at
    /// `el` alone, so an element that only a hovered ancestor reaches keeps `hovered` None and takes `within`.
    fn resolve_hovered<E: SelectorElement>(&self, el: &E, base: &Style) -> Option<Style> {
        if !self.index.state_deps.intersects(ElementState::HOVER) {
            return None;
        }
        let mut candidates = Vec::new();
        self.index.element.candidates(el, &mut candidates);
        if !candidates.iter().any(|&i| self.rules[i as usize].deps.intersects(ElementState::HOVER)) {
            return None;
        }
        let own = MatchEnv { forced_on: Some(el), forced_above: None, forced: ElementState::HOVER };
        if !self.matched(el, &own, None).iter().any(|&i| self.rules[i as usize].deps.intersects(ElementState::HOVER)) {
            return None;
        }
        let env = MatchEnv { forced_on: Some(el), forced_above: Some(el), forced: ElementState::HOVER };
        Some(self.apply(el, base.clone(), &self.matched(el, &env, None), None))
    }

    /// `base` with the ancestors of `el` hovered and `el` not, so `.a:hover .b` reaches `.b` but `.b:hover` does not.
    /// None when no ancestor rule matches `el`. A sheet with no ancestor rule skips the match altogether.
    // shortcut: every ancestor is forced, not only the ones whose box holds the pointer, so a hovered anchor applies rules
    // that name a second anchor under it even when that one is not hovered; upgrade by forcing only the hovered ancestors.
    fn resolve_within<E: SelectorElement>(&self, el: &E, base: &Style) -> Option<Style> {
        if self.index.ancestor_rules.is_empty() {
            return None;
        }
        let mut candidates = Vec::new();
        self.index.ancestor_rules.candidates(el, &mut candidates);
        let env = MatchEnv { forced_on: None, forced_above: Some(el), forced: ElementState::HOVER };
        candidates.retain(|&i| matches_complex(&env, el, &self.rules[i as usize].selector));
        if candidates.is_empty() {
            return None;
        }
        Some(self.apply(el, base.clone(), &self.matched(el, &env, None), None))
    }

    /// Whether `el` matches an anchor compound with itself hovered. Only the anchors filed under its own key are tried.
    fn is_anchor<E: SelectorElement>(&self, el: &E) -> bool {
        if self.index.anchors.is_empty() {
            return false;
        }
        let mut candidates = Vec::new();
        self.index.anchor_buckets.candidates(el, &mut candidates);
        let env = MatchEnv { forced_on: Some(el), forced_above: None, forced: ElementState::HOVER };
        candidates.iter().any(|&i| compound_matches(&env, el, &self.index.anchors[i as usize]))
    }

    fn cascade<E: SelectorElement>(
        &self,
        el: &E,
        env: &MatchEnv<'_, E>,
        pseudo: Option<PseudoKind>,
        base: Style,
        font: Option<f32>,
    ) -> Style {
        let matched = self.matched(el, env, pseudo);
        self.apply(el, base, &matched, font)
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
    fn apply<E: SelectorElement>(&self, el: &E, base: Style, matched: &[u32], font: Option<f32>) -> Style {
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
        // The font-relative values that the last declaration of each property set. They resolve once the final font
        // size is known: an `em` size against the parent's, which is the base size, and an `em` margin against the
        // element's own.
        let parent_font = out.font_size;
        let mut font_em: Option<f32> = None;
        let mut line_px: Option<f32> = None;
        let mut margin_em: [Option<f32>; 4] = [None; 4];
        let mut explicit_dir = None;
        const MARGIN_BITS: [u32; 4] = [BIT_MARGIN_TOP, BIT_MARGIN_RIGHT, BIT_MARGIN_BOTTOM, BIT_MARGIN_LEFT];
        for (rules, is_important) in [(&normal, false), (&important, true)] {
            for &i in rules {
                let rule = &self.rules[i as usize];
                let Some(block) = rule.declarations(&self.decls, is_important) else {
                    continue;
                };
                merge_rule(&mut out, block);
                if block.mask & BIT_FLEX_DIR != 0 {
                    explicit_dir = Some(out.flex_direction);
                }
                if block.mask & BIT_COLOR_INHERIT != 0 {
                    out.color = inherited;
                }
                if block.mask & BIT_LINE_HEIGHT != 0 {
                    line_px = block.rel.as_ref().and_then(|rel| rel.line_px);
                }
                if block.mask & BIT_FONT_SIZE != 0 {
                    font_em = None;
                    match block.rel.as_ref().and_then(|rel| rel.font) {
                        Some(FontRel::Em(em)) => font_em = Some(em),
                        Some(FontRel::Inherit) => out.font_size = parent_font,
                        None => {}
                    }
                }
                for (side, bit) in MARGIN_BITS.iter().enumerate() {
                    if block.mask & bit != 0 {
                        margin_em[side] = block.rel.as_ref().and_then(|rel| rel.margin_em[side]);
                    }
                }
                if let (Some(scope), Some(var_decls)) = (&scope, &block.var_decls) {
                    apply_declarations_with_vars(&mut out, var_decls, scope);
                }
            }
        }
        // An explicit flex-direction beats the row a later `display: flex` implies.
        if let Some(dir) = explicit_dir {
            out.flex_direction = dir;
        }
        if let Some(em) = font_em {
            out.font_size = em * parent_font;
        }
        // An inline size is the final one: it wins over the sheet's, and the leading and margins below resolve against it.
        if let Some(px) = font {
            out.font_size = px;
        }
        // A px line height is divided by the size the element ends with, which an inherited size can set.
        if let Some(px) = line_px.filter(|_| out.font_size > 0.0) {
            out.line_height = (px / out.font_size).clamp(0.85, 3.0);
        }
        let [top, right, bottom, left] = margin_em;
        let margin = &mut out.margin;
        for (slot, em) in [(&mut margin.top, top), (&mut margin.right, right), (&mut margin.bottom, bottom), (&mut margin.left, left)] {
            if let Some(em) = em {
                *slot = Val::Px(em * out.font_size);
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
    ) -> Option<Arc<HashMap<String, String>>> {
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
        // The scope is the sheet's variables with each locals rule defined in order, so it depends only on those rules.
        // Elements that share a chain of them share one scope, built once. Rules without locals define nothing.
        let key: Vec<u32> = ancestor_rules
            .iter()
            .flatten()
            .copied()
            .chain(normal.iter().chain(important.iter()).copied())
            .filter(|&i| self.rules[i as usize].has_locals(&self.decls))
            .collect();
        let memo = &self.index.scope_memo;
        if let Some(hit) = memo.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some(Arc::clone(hit));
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
        let scope = Arc::new(scope);
        let mut cache = memo.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= SCOPE_MEMO_LIMIT {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&scope));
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

    /// Ascending, so the last one wins. Normal user-agent rules sit below every author layer.
    fn normal_key(&self, i: u32) -> (u32, u32, u32) {
        let rule = &self.rules[i as usize];
        let layer = if rule.ua {
            0
        } else if rule.layer == 0 {
            u32::MAX
        } else {
            rule.layer
        };
        (layer, rule.selector.specificity, rule.order)
    }

    /// Ascending, so the last one wins. Important user-agent rules beat every author important rule, as the origin
    /// order of CSS has them.
    fn important_key(&self, i: u32) -> (u32, u32, u32) {
        let rule = &self.rules[i as usize];
        let layer = if rule.ua {
            u32::MAX
        } else if rule.layer == 0 {
            0
        } else {
            u32::MAX - rule.layer
        };
        (layer, rule.selector.specificity, rule.order)
    }
}

/// Collects the compounds that name `:hover` to the left of the subject of `complex`. They sit on ancestors of the
/// element it matches. Nested `:is()`, `:where()` and `:not()` lists count too. `:has()` looks down, so it does not.
// shortcut: a sibling combinator (`.a:hover + .b`, `.a:hover ~ .b`) is not an ancestor, so its anchor and match never
// see the hover; upgrade by forcing the hover on previous siblings too.
fn collect_anchors(complex: &Complex, out: &mut Vec<Compound>) {
    for (_, compound) in &complex.rest {
        if compound.simples.iter().any(|simple| matches!(simple, Simple::Pseudo(Pseudo::Hover))) {
            out.push(compound.clone());
        }
    }
    let compounds = std::iter::once(&complex.subject).chain(complex.rest.iter().map(|(_, compound)| compound));
    for compound in compounds {
        for simple in &compound.simples {
            if let Simple::Pseudo(Pseudo::Is(list) | Pseudo::Where(list) | Pseudo::Not(list)) = simple {
                for nested in list {
                    collect_anchors(nested, out);
                }
            }
        }
    }
}
