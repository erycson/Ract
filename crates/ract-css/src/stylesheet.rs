//! CSS stylesheet parser: splits the sheet into blocks (layers, media, keyframes, font faces, rules), and builds the
//! rule store from them.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use aura_layout::PseudoBox;

use crate::cascade::{AfterPartial, Index, Rule};
use crate::properties::font_shorthand_families;
use crate::resolve::{apply_declarations_with_vars, extract_vars_and_var_decls, parse_pseudo_box, resolve_css_vars};
use crate::selector::{find_matching_brace, matches_media_query, strip_css_comments, unescape_css_selector};
use crate::selector_parse::{parse_selector_list, state_deps, Complex, Pseudo, PseudoKind, Simple};
use crate::values::{split_top_level, split_top_level_commas, split_ws, unescape};
use crate::{debug_log_missing, fnv1a64, CssRule, CssStylesheet, FontFaceRule, FontRel, RelLen, DEFAULT_VIEWPORT};

/// The user-agent sheet, which every author sheet is cascaded over.
pub(crate) const UA_CSS: &str = include_str!("ua.css");

/// Attribute names that pseudo-classes read, so the bridge supplies them with each element.
pub(crate) const STATE_ATTRS: [&str; 14] = [
    "id",
    "checked",
    "disabled",
    "readonly",
    "required",
    "placeholder",
    "value",
    "href",
    "lang",
    "dir",
    "contenteditable",
    "type",
    "selected",
    "indeterminate",
];

/// A top-level piece of a sheet, after `@layer`, `@media` and comments are resolved.
enum Item<'a> {
    /// A style rule. Its text is borrowed from the sheet, except for the rules a nested block was expanded into.
    Rule { selector: Cow<'a, str>, body: Cow<'a, str>, layer: u32 },
    Keyframes { name: &'a str, body: &'a str },
    FontFace(&'a str),
}

/// Layer names in order of first appearance, which is their cascade rank.
struct LayerNames(Vec<String>);

impl LayerNames {
    /// The 1-based rank of a named layer, registering it when it is new.
    fn rank(&mut self, name: &str) -> u32 {
        match self.0.iter().position(|known| known == name) {
            Some(i) => i as u32 + 1,
            None => {
                self.0.push(name.to_string());
                self.0.len() as u32
            }
        }
    }

    /// An anonymous `@layer { }` block: a layer of its own.
    fn anonymous(&mut self) -> u32 {
        let name = format!("#anonymous-{}", self.0.len());
        self.rank(&name)
    }
}

/// The argument of an at-rule keyword, when the prelude starts with that keyword.
fn at_rule_arg<'a>(prelude: &'a str, keyword: &str) -> Option<&'a str> {
    let head = prelude.get(..keyword.len())?;
    if !head.eq_ignore_ascii_case(keyword) {
        return None;
    }
    let rest = &prelude[keyword.len()..];
    match rest.chars().next() {
        None => Some(""),
        Some(c) if c.is_whitespace() || c == '(' => Some(rest.trim()),
        _ => None,
    }
}

/// The index of the `{` or `;` that ends the prelude starting at `start`, skipping quoted strings.
fn find_prelude_end(css: &str, start: usize) -> Option<usize> {
    let bytes = css.as_bytes();
    let mut quote = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                // A CSS string cannot span lines, so an unclosed quote ends at the newline.
                if b == q || b == b'\n' {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'\\' => {
                    i += 2;
                    continue;
                }
                b'{' | b';' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// Splits a sheet into items. `@layer` blocks and `@media` blocks that match the viewport are entered; the rest are
/// kept whole.
// shortcut: a layer nested in a layer is ranked by its own name, not as `outer.inner`; upgrade when a sheet orders nested layers
fn split_blocks<'a>(
    css: &'a str,
    layer: u32,
    names: &mut LayerNames,
    vp: (f32, f32),
    seen: &mut Vec<String>,
    out: &mut Vec<Item<'a>>,
) {
    let mut pos = 0usize;
    while pos < css.len() {
        let Some(end) = find_prelude_end(css, pos) else {
            break;
        };
        let prelude = css[pos..end].trim();
        if css.as_bytes()[end] == b';' {
            if let Some(list) = at_rule_arg(prelude, "@layer") {
                for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                    names.rank(name);
                }
            }
            pos = end + 1;
            continue;
        }
        let Some(close) = find_matching_brace(css, end) else {
            break;
        };
        let body = &css[end + 1..close];
        pos = close + 1;
        if let Some(name) = at_rule_arg(prelude, "@layer") {
            let rank = if name.is_empty() { names.anonymous() } else { names.rank(name) };
            split_blocks(body, rank, names, vp, seen, out);
        } else if let Some(query) = at_rule_arg(prelude, "@media") {
            if !seen.iter().any(|q| q == query) {
                seen.push(query.to_string());
            }
            if matches_media_query(query, vp) {
                split_blocks(body, layer, names, vp, seen, out);
            }
        } else if let Some(name) = at_rule_arg(prelude, "@keyframes") {
            out.push(Item::Keyframes { name, body });
        } else if prelude.eq_ignore_ascii_case("@font-face") {
            out.push(Item::FontFace(body));
        } else if prelude.starts_with('@') {
            debug_log_missing("SKIPPED_AT_RULE", prelude.split('{').next().unwrap_or(prelude).trim());
        } else if !prelude.is_empty() {
            push_style_rule(prelude, body, layer, names, vp, seen, out);
        }
    }
}

/// Adds a style rule. A body with nested blocks is expanded into flat rules; any other body is kept as it is.
fn push_style_rule<'a>(
    selector: &'a str,
    body: &'a str,
    layer: u32,
    names: &mut LayerNames,
    vp: (f32, f32),
    seen: &mut Vec<String>,
    out: &mut Vec<Item<'a>>,
) {
    if body.contains('{') {
        flatten_nested(selector, body, layer, names, vp, seen, out);
    } else {
        out.push(Item::Rule { selector: Cow::Borrowed(selector), body: Cow::Borrowed(body), layer });
    }
}

/// Expands the body of a style rule into flat rules, in source order. Each run of declarations becomes a rule on
/// `selector`, and each nested rule becomes a rule on its own selector, resolved against `selector`.
fn flatten_nested<'a>(
    selector: &str,
    body: &str,
    layer: u32,
    names: &mut LayerNames,
    vp: (f32, f32),
    seen: &mut Vec<String>,
    out: &mut Vec<Item<'a>>,
) {
    let mut run_start = 0usize;
    let mut pos = 0usize;
    while let Some(end) = find_prelude_end(body, pos) {
        if body.as_bytes()[end] == b';' {
            pos = end + 1;
            continue;
        }
        let Some(close) = find_matching_brace(body, end) else {
            break;
        };
        push_declarations(selector, &body[run_start..pos], layer, out);
        let prelude = body[pos..end].trim();
        nested_block(selector, prelude, &body[end + 1..close], layer, names, vp, seen, out);
        pos = close + 1;
        run_start = pos;
    }
    push_declarations(selector, &body[run_start..], layer, out);
}

/// A declaration run of a rule, as a rule of its own. A run with no declarations adds nothing.
fn push_declarations<'a>(selector: &str, run: &str, layer: u32, out: &mut Vec<Item<'a>>) {
    if run.trim_matches(|c: char| c.is_whitespace() || c == ';').is_empty() {
        return;
    }
    out.push(Item::Rule { selector: Cow::Owned(selector.to_string()), body: Cow::Owned(run.to_string()), layer });
}

/// A block nested in a style rule: a rule on a resolved selector, or an at-rule whose contents apply to `selector`.
#[allow(clippy::too_many_arguments)]
fn nested_block<'a>(
    selector: &str,
    prelude: &str,
    inner: &str,
    layer: u32,
    names: &mut LayerNames,
    vp: (f32, f32),
    seen: &mut Vec<String>,
    out: &mut Vec<Item<'a>>,
) {
    if let Some(query) = at_rule_arg(prelude, "@media") {
        if !seen.iter().any(|q| q == query) {
            seen.push(query.to_string());
        }
        if matches_media_query(query, vp) {
            flatten_nested(selector, inner, layer, names, vp, seen, out);
        }
    } else if let Some(name) = at_rule_arg(prelude, "@layer") {
        let rank = if name.is_empty() { names.anonymous() } else { names.rank(name) };
        flatten_nested(selector, inner, rank, names, vp, seen, out);
    } else if prelude.starts_with('@') {
        // @supports and @container are not evaluated, so their contents do not apply, as at the top level.
        debug_log_missing("SKIPPED_AT_RULE", prelude);
    } else {
        let resolved = resolve_nested(selector, prelude);
        flatten_nested(&resolved, inner, layer, names, vp, seen, out);
    }
}

/// The selector of a nested rule. `&` stands for the parent; a selector without `&` is a descendant of it, and a
/// leading combinator is relative to it. A parent list is wrapped in `:is()`, and so is a multi-part parent under a
/// `&` that does not lead its selector, so that the parent stays one unit there.
fn resolve_nested(parent: &str, prelude: &str) -> String {
    let parent_is_list = split_top_level_commas(parent).len() > 1;
    let parent_is_multi =
        split_ws(parent).len() > 1 || ['>', '+', '~'].iter().any(|&c| split_top_level(parent, c).len() > 1);
    let resolved: Vec<String> = split_top_level_commas(prelude)
        .into_iter()
        .map(|item| {
            let item = item.trim();
            let leading = item.starts_with('&') || !item.contains('&');
            let frag = if parent_is_list || (parent_is_multi && !leading) {
                format!(":is({parent})")
            } else {
                parent.to_string()
            };
            let (text, replaced) = replace_amp(item, &frag);
            if replaced {
                text
            } else {
                format!("{frag} {item}")
            }
        })
        .collect();
    resolved.join(", ")
}

/// Replaces each `&` outside quotes and attribute selectors with `with`. Returns the text and whether one was found.
fn replace_amp(item: &str, with: &str) -> (String, bool) {
    let mut out = String::with_capacity(item.len());
    let mut replaced = false;
    let mut quote = None;
    let mut brackets = 0usize;
    let mut escaped = false;
    for c in item.chars() {
        if std::mem::take(&mut escaped) {
            out.push(c);
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '[' => brackets += 1,
                ']' => brackets = brackets.saturating_sub(1),
                '&' if brackets == 0 => {
                    out.push_str(with);
                    replaced = true;
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    (out, replaced)
}

/// A declaration that ends in `!important`, without the suffix, or None.
fn important_text(decl: &str) -> Option<&str> {
    let lower = decl.to_ascii_lowercase();
    let at = lower.rfind('!')?;
    (lower[at + 1..].trim() == "important").then(|| decl[..at].trim())
}

/// Splits a rule body into its normal declarations and its important ones, each joined back with `;`.
fn split_importance(body: &str) -> (String, String) {
    let mut normal = Vec::new();
    let mut important = Vec::new();
    for decl in split_top_level(body, ';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        match important_text(decl) {
            Some(text) => important.push(text),
            None => normal.push(decl),
        }
    }
    (normal.join(";"), important.join(";"))
}

/// The declarations of a body as a rule part, or None for an empty body.
fn decl_rule(body: &str, vars: &HashMap<String, String>) -> Option<CssRule> {
    if body.trim().is_empty() {
        return None;
    }
    let mut rule = CssRule::default();
    rule.mask = apply_declarations_with_vars(&mut rule.style, body, vars);
    let (local_vars, var_decls) = extract_vars_and_var_decls(body);
    rule.local_vars = local_vars;
    rule.var_decls = var_decls;
    rule.rel = rel_of(body);
    Some(rule)
}

/// A length in `em`, as its number.
fn em_number(value: &str) -> Option<f32> {
    value.strip_suffix("em")?.parse::<f32>().ok()
}

/// Parses a `unicode-range` value such as `U+0000-00FF, U+0131, U+00??` into inclusive (first, last) code points. A
/// value that does not parse gives none, which reads as every code point.
fn parse_unicode_range(value: &str) -> Vec<(u32, u32)> {
    value
        .split(',')
        .map(|part| {
            let part = part.trim();
            let hex = part.strip_prefix("U+").or_else(|| part.strip_prefix("u+"))?;
            match hex.split_once('-') {
                Some((first, last)) => Some((u32::from_str_radix(first, 16).ok()?, u32::from_str_radix(last, 16).ok()?)),
                None if hex.contains('?') => {
                    Some((u32::from_str_radix(&hex.replace('?', "0"), 16).ok()?, u32::from_str_radix(&hex.replace('?', "F"), 16).ok()?))
                }
                None => {
                    let point = u32::from_str_radix(hex, 16).ok()?;
                    Some((point, point))
                }
            }
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// The font-relative declarations of a body: `em` margins by side, and a font size that is `em` or `inherit`. In a
/// later declaration of the same side, a value that is not `em` clears the earlier `em`.
fn rel_of(body: &str) -> Option<Box<RelLen>> {
    let mut rel = RelLen::default();
    for decl in split_top_level(body, ';') {
        let Some((prop, value)) = decl.trim().split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let value = value.trim();
        if prop == "font-size" {
            rel.font = if value == "inherit" { Some(FontRel::Inherit) } else { em_number(value).map(FontRel::Em) };
            continue;
        }
        if prop == "font" {
            if let Some(size) = crate::properties::font_shorthand_size(value) {
                rel.font = em_number(&size).map(FontRel::Em);
            }
            // The shorthand sets the line height too, to the ratio it parsed, so it replaces an earlier px one.
            rel.line_px = None;
            continue;
        }
        if prop == "line-height" {
            // An absolute line height is a length, not a ratio: a later one replaces it, and a unitless one clears it.
            let absolute = value.ends_with("px") || value.ends_with("rem");
            rel.line_px = if absolute { crate::values::parse_px(value) } else { None };
            continue;
        }
        let parts: Vec<Option<f32>> = split_ws(value).into_iter().map(em_number).collect();
        let at = |i: usize| parts.get(i).copied().flatten();
        // Each side the declaration names, as (named, em) in top, right, bottom, left order. A side it names with
        // a value that is not `em` gets None, which clears an earlier `em` on that side.
        let named: [(bool, Option<f32>); 4] = match prop.as_str() {
            "margin" => {
                let idx = match parts.len() {
                    0 => continue,
                    1 => [0, 0, 0, 0],
                    2 => [0, 1, 0, 1],
                    3 => [0, 1, 2, 1],
                    _ => [0, 1, 2, 3],
                };
                idx.map(|i| (true, at(i)))
            }
            "margin-block" => [(true, at(0)), (false, None), (true, at(1).or(at(0))), (false, None)],
            "margin-inline" => [(false, None), (true, at(0)), (false, None), (true, at(1).or(at(0)))],
            "margin-top" | "margin-block-start" => [(true, at(0)), (false, None), (false, None), (false, None)],
            "margin-right" | "margin-inline-end" => [(false, None), (true, at(0)), (false, None), (false, None)],
            "margin-bottom" | "margin-block-end" => [(false, None), (false, None), (true, at(0)), (false, None)],
            "margin-left" | "margin-inline-start" => [(false, None), (false, None), (false, None), (true, at(0))],
            _ => continue,
        };
        for (side, (is_named, em)) in rel.margin_em.iter_mut().zip(named) {
            if is_named {
                *side = em;
            }
        }
    }
    let any = rel.font.is_some() || rel.line_px.is_some() || rel.margin_em.iter().any(Option::is_some);
    any.then(|| Box::new(rel))
}

/// The index of a body's declaration block in `decls`, adding the block on first sight. A rule list's selectors all
/// point at the one block, and so do rules whose bodies are the same text.
fn decl_block(
    decls: &mut Vec<CssRule>,
    ids: &mut HashMap<String, u32>,
    body: String,
    vars: &HashMap<String, String>,
) -> Option<u32> {
    if let Some(&id) = ids.get(&body) {
        return Some(id);
    }
    let block = decl_rule(&body, vars)?;
    decls.push(block);
    let id = (decls.len() - 1) as u32;
    ids.insert(body, id);
    Some(id)
}

/// The `::after` restyle of a `:checked` rule, read from its box, when the box has one of the three fields.
fn after_partial_of(pbox: PseudoBox) -> AfterPartial {
    AfterPartial {
        translate_x: (pbox.translate_x != 0.0).then_some(pbox.translate_x),
        left: pbox.left,
        background: (pbox.background_color.a > 0.001).then_some(pbox.background_color),
    }
}

fn subject_is_checked(complex: &Complex) -> bool {
    complex
        .subject
        .simples
        .iter()
        .any(|simple| matches!(simple, Simple::Pseudo(Pseudo::Checked)))
}

/// Attribute names a complex selector reads, including those inside its functional pseudo-classes.
pub(crate) fn collect_attr_keys(complex: &Complex, out: &mut HashSet<String>) {
    let compounds = std::iter::once(&complex.subject).chain(complex.rest.iter().map(|(_, c)| c));
    for compound in compounds {
        for simple in &compound.simples {
            match simple {
                Simple::Attr(attr) => {
                    out.insert(attr.name.clone());
                }
                Simple::Id(_) => {
                    out.insert("id".to_string());
                }
                Simple::Pseudo(pseudo) => collect_pseudo_attr_keys(pseudo, out),
                _ => {}
            }
        }
    }
}

fn collect_pseudo_attr_keys(pseudo: &Pseudo, out: &mut HashSet<String>) {
    match pseudo {
        Pseudo::Not(list) | Pseudo::Is(list) | Pseudo::Where(list) => {
            list.iter().for_each(|c| collect_attr_keys(c, out));
        }
        Pseudo::NthChild(_, Some(list)) | Pseudo::NthLastChild(_, Some(list)) => {
            list.iter().for_each(|c| collect_attr_keys(c, out));
        }
        Pseudo::Has(list) => list.iter().for_each(|(_, c)| collect_attr_keys(c, out)),
        _ => {}
    }
}

impl CssStylesheet {
    pub fn raw_css_len(&self) -> usize {
        self.raw_css.len()
    }

    /// Rebuilds the sheet from its first `base_len` bytes followed by `layers`, in order.
    pub fn replace_layers(&mut self, base_len: usize, layers: &[&str]) {
        let mut raw = self.raw_css[..base_len].to_string();
        for layer in layers.iter().filter(|layer| !layer.trim().is_empty()) {
            raw.push('\n');
            raw.push_str(layer);
        }
        self.replace_css(&raw);
    }

    pub fn replace_css(&mut self, css: &str) {
        *self = Self::parse_with_runtime_state(
            css,
            self.runtime_vars.clone(),
            self.runtime_theme.clone(),
            self.runtime_root_classes.clone(),
            self.viewport,
        );
    }

    pub fn resolve_value(&self, value: &str) -> String {
        resolve_css_vars(value, &self.vars)
    }

    pub fn parse(css: &str) -> Self {
        Self::parse_at(css, DEFAULT_VIEWPORT)
    }

    /// Parses `css` with its `@media` queries evaluated at the viewport `vp`.
    pub(crate) fn parse_at(css: &str, vp: (f32, f32)) -> Self {
        Self::parse_with_runtime_state(css, HashMap::new(), None, Vec::new(), vp)
    }

    /// Moves the `@media` queries to the viewport `vp`. The sheet is parsed again only when a query it evaluated
    /// gives another answer, so most resizes cost a few comparisons.
    pub fn set_viewport(&mut self, vp: (f32, f32)) {
        if vp == self.viewport {
            return;
        }
        if self.media_stale(vp) {
            let raw = std::mem::take(&mut self.raw_css);
            *self = Self::parse_with_runtime_state(
                &raw,
                self.runtime_vars.clone(),
                self.runtime_theme.clone(),
                self.runtime_root_classes.clone(),
                vp,
            );
        } else {
            self.viewport = vp;
        }
    }

    /// Whether moving the sheet to `vp` would parse it again, because a query it evaluated gives another answer there.
    pub fn viewport_changes_rules(&self, vp: (f32, f32)) -> bool {
        vp != self.viewport && self.media_stale(vp)
    }

    /// Whether a query this sheet evaluated gives another answer at `vp` than at the viewport it was parsed at.
    pub(crate) fn media_stale(&self, vp: (f32, f32)) -> bool {
        self.media_seen.iter().any(|q| matches_media_query(q, self.viewport) != matches_media_query(q, vp))
    }

    /// Adds one sheet after the current ones without reparsing them. Changes nothing and returns false when a full
    /// rebuild is needed instead: the sheet sets a variable to a value not already in effect, or it re-declares a
    /// rule selector the sheets already have. The second case is a rebuild only by convention: the cascade would
    /// order the repeat correctly.
    pub fn append_layer(&mut self, css: &str) -> bool {
        if css.trim().is_empty() {
            return true;
        }
        let parsed = Self::parse_seeded(
            css,
            self.vars.clone(),
            self.runtime_vars.clone(),
            self.runtime_theme.clone(),
            self.runtime_root_classes.clone(),
            self.layer_names.clone(),
            self.next_order,
            self.viewport,
            false,
        );
        if parsed.vars.iter().any(|(k, v)| self.vars.get(k) != Some(v))
            || parsed.rule_keys.iter().any(|key| self.rule_keys.contains(key))
        {
            return false;
        }
        self.raw_css.push('\n');
        self.raw_css.push_str(css);
        self.merge_parsed(parsed);
        true
    }

    /// Appends a parsed sheet's contents. Its rules come after the current ones in the cascade.
    fn merge_parsed(&mut self, parsed: CssStylesheet) {
        let start = self.rules.len();
        let block_base = self.decls.len() as u32;
        self.rules.extend(parsed.rules.into_iter().map(|mut rule| {
            rule.normal = rule.normal.map(|id| id + block_base);
            rule.important = rule.important.map(|id| id + block_base);
            rule
        }));
        self.decls.extend(parsed.decls);
        self.index.add(&self.rules, &self.decls, start);
        self.keyframes.extend(parsed.keyframes);
        self.used_attr_keys.extend(parsed.used_attr_keys);
        self.font_faces.extend(parsed.font_faces);
        self.rule_keys.extend(parsed.rule_keys);
        if parsed.primary_font_family.is_some() {
            self.primary_font_family = parsed.primary_font_family;
        }
        for query in parsed.media_seen {
            if !self.media_seen.contains(&query) {
                self.media_seen.push(query);
            }
        }
        self.layer_names = parsed.layer_names;
        self.next_order = parsed.next_order;
    }

    pub fn update_runtime_state(
        &mut self,
        next_vars: HashMap<String, String>,
        next_theme: Option<String>,
        next_root_classes: Vec<String>,
    ) {
        if next_vars != self.runtime_vars
            || next_theme != self.runtime_theme
            || next_root_classes != self.runtime_root_classes
        {
            let raw = std::mem::take(&mut self.raw_css);
            *self = Self::parse_with_runtime_state(&raw, next_vars, next_theme, next_root_classes, self.viewport);
        }
    }

    fn parse_with_runtime_state(
        css: &str,
        runtime_vars: HashMap<String, String>,
        runtime_theme: Option<String>,
        runtime_root_classes: Vec<String>,
        vp: (f32, f32),
    ) -> Self {
        let author = Self::parse_seeded(
            css,
            HashMap::new(),
            runtime_vars,
            runtime_theme,
            runtime_root_classes,
            Vec::new(),
            0,
            vp,
            false,
        );
        Self::with_ua(author)
    }

    /// The user-agent sheet, parsed once. Its rules are the lowest origin in the cascade.
    fn ua_sheet() -> &'static CssStylesheet {
        static UA: std::sync::OnceLock<CssStylesheet> = std::sync::OnceLock::new();
        UA.get_or_init(|| {
            Self::parse_seeded(
                UA_CSS,
                HashMap::new(),
                HashMap::new(),
                None,
                Vec::new(),
                Vec::new(),
                0,
                DEFAULT_VIEWPORT,
                true,
            )
        })
    }

    /// Puts the user-agent rules ahead of an author sheet's rules. The cascade keeps them below every author
    /// declaration whatever their specificity, so only the user-agent ones are added here, not their selector keys.
    fn with_ua(mut author: Self) -> Self {
        let ua = Self::ua_sheet();
        let base = ua.decls.len() as u32;
        let mut rules = ua.rules.clone();
        rules.extend(author.rules.drain(..).map(|mut rule| {
            rule.normal = rule.normal.map(|id| id + base);
            rule.important = rule.important.map(|id| id + base);
            rule
        }));
        let mut decls = ua.decls.clone();
        decls.append(&mut author.decls);
        author.rules = rules;
        author.decls = decls;
        author.index = Index::build(&author.rules, &author.decls);
        author
    }

    /// Parses `css` as if it followed sheets that already define `seed`: `var()` resolves against it, and a
    /// declaration of a seeded name follows the usual cascade rules for variables. Rules take their source order
    /// from `order_base` on, and layers keep the ranks in `layer_names`. `ua` marks the rules as user-agent rules.
    #[allow(clippy::too_many_arguments)]
    fn parse_seeded(
        css: &str,
        seed: HashMap<String, String>,
        runtime_vars: HashMap<String, String>,
        runtime_theme: Option<String>,
        runtime_root_classes: Vec<String>,
        layer_names: Vec<String>,
        order_base: u32,
        vp: (f32, f32),
        ua: bool,
    ) -> Self {
        let cleaned = strip_css_comments(css);
        let mut layers = LayerNames(layer_names);
        let mut items = Vec::new();
        let mut media_seen = Vec::new();
        split_blocks(&cleaned, 0, &mut layers, vp, &mut media_seen, &mut items);
        let mut vars = seed;
        for (k, v) in &runtime_vars {
            vars.insert(k.clone(), v.clone());
        }
        let is_dark = runtime_theme.as_deref() == Some("dark");

        // Variables from `:root`, from rules that match the root classes, then from other rules, which only fill gaps.
        let mut root_blocks: Vec<&str> = Vec::new();
        let mut matched_root_cls_blocks: Vec<&str> = Vec::new();
        let mut fallback_blocks: Vec<&str> = Vec::new();
        for item in &items {
            let Item::Rule { selector, body, .. } = item else {
                continue;
            };
            let selector: &str = selector;
            let body: &str = body;
            let is_dark_sel = selector.contains("data-theme=dark")
                || selector.contains("data-theme=\"dark\"")
                || selector == ".dark";
            if is_dark_sel && !is_dark {
                continue;
            }
            let is_root_sel = selector.split(',').any(|s| {
                let t = s.trim();
                t == ":root" || t == "html" || t == "body" || t == "*"
            });
            let matches_root_cls = !runtime_root_classes.is_empty()
                && selector.split(',').any(|s| {
                    let t = unescape_css_selector(s.trim());
                    if !t.starts_with('.') || t.contains(' ') || t.contains('>') || t.contains(':') {
                        return false;
                    }
                    let parts: Vec<&str> = t.split('.').filter(|p| !p.is_empty()).collect();
                    !parts.is_empty() && parts.iter().all(|p| runtime_root_classes.iter().any(|rc| rc == p))
                });
            if is_root_sel {
                root_blocks.push(body);
            } else if matches_root_cls {
                matched_root_cls_blocks.push(body);
            } else {
                fallback_blocks.push(body);
            }
        }

        let collect_vars = |blocks: &[&str], vars: &mut HashMap<String, String>, overwrite: bool| {
            for body in blocks {
                for decl in body.split(';') {
                    if let Some((k, v)) = decl.trim().split_once(':') {
                        let key = k.trim();
                        if key.starts_with("--") && (overwrite || !vars.contains_key(key)) {
                            vars.insert(key.to_string(), v.trim().to_string());
                        }
                    }
                }
            }
        };
        collect_vars(&root_blocks, &mut vars, true);
        collect_vars(&matched_root_cls_blocks, &mut vars, true);
        collect_vars(&fallback_blocks, &mut vars, false);

        for (k, v) in &runtime_vars {
            vars.insert(k.clone(), v.clone());
        }
        let keys: Vec<String> = vars.keys().cloned().collect();
        for _ in 0..3 {
            for k in &keys {
                if let Some(v) = vars.get(k).cloned() {
                    let resolved = resolve_css_vars(&v, &vars);
                    vars.insert(k.clone(), resolved);
                }
            }
        }

        let mut rules: Vec<Rule> = Vec::new();
        let mut decls: Vec<CssRule> = Vec::new();
        let mut decl_ids: HashMap<String, u32> = HashMap::new();
        let mut rule_keys: HashSet<u64> = HashSet::new();
        let mut used_attr_keys: HashSet<String> = STATE_ATTRS.iter().map(|s| s.to_string()).collect();
        let mut keyframes: HashMap<String, CssRule> = HashMap::new();
        let mut primary_font_family: Option<String> = None;
        let mut font_faces: Vec<FontFaceRule> = Vec::new();
        let mut order = order_base;
        for item in items {
            match item {
                Item::Rule { selector, body, layer } => {
                    let selector: &str = &selector;
                    let body: &str = &body;
                    let is_dark_sel = selector.contains("data-theme=dark")
                        || selector.contains("data-theme=\"dark\"")
                        || selector == ".dark";
                    if is_dark_sel && !is_dark {
                        continue;
                    }
                    let complexes = parse_selector_list(selector);
                    if complexes.is_empty() {
                        debug_log_missing("SKIPPED_SELECTOR", selector);
                        continue;
                    }
                    rule_keys.insert(fnv1a64(selector.as_bytes()));
                    // The page font is the root's, which a list such as Actual's `html,body,button,input` names too.
                    if selector.split(',').any(|s| matches!(s.trim(), "body" | ":root" | "html")) {
                        for decl in body.split(';') {
                            if let Some((p, v)) = decl.split_once(':') {
                                // The `font` shorthand ends with its family list, so `font: 400 15px/1.5 Inter` names Inter.
                                let families = if p.trim().eq_ignore_ascii_case("font-family") {
                                    Some(resolve_css_vars(v.trim(), &vars))
                                } else if p.trim().eq_ignore_ascii_case("font") {
                                    font_shorthand_families(&resolve_css_vars(v.trim(), &vars))
                                } else {
                                    None
                                };
                                if let Some(resolved) = families {
                                    let fams: Vec<String> = resolved
                                        .split(',')
                                        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\''))
                                        .filter(|f| {
                                            !f.is_empty()
                                                && !f.starts_with("var(")
                                                && !f.eq_ignore_ascii_case("sans-serif")
                                                && !f.eq_ignore_ascii_case("system-ui")
                                                && !f.eq_ignore_ascii_case("-apple-system")
                                                && !f.eq_ignore_ascii_case("BlinkMacSystemFont")
                                        })
                                        .map(|f| unescape(f).into_owned())
                                        .collect();
                                    if !fams.is_empty() {
                                        primary_font_family = Some(fams.join(", "));
                                    }
                                }
                            }
                        }
                    }
                    let (normal_body, important_body) = split_importance(body);
                    let normal = decl_block(&mut decls, &mut decl_ids, normal_body, &vars);
                    let important = decl_block(&mut decls, &mut decl_ids, important_body, &vars);
                    for complex in complexes {
                        collect_attr_keys(&complex, &mut used_attr_keys);
                        let pseudo = complex.pseudo;
                        if pseudo == Some(PseudoKind::Other) {
                            continue;
                        }
                        let deps = state_deps(&complex);
                        let (after_box, after_partial) = if pseudo == Some(PseudoKind::After) {
                            match parse_pseudo_box(body, &vars) {
                                Some(pbox) if subject_is_checked(&complex) => {
                                    (None, Some(Box::new(after_partial_of(pbox))))
                                }
                                Some(pbox) => (Some(Box::new(pbox)), None),
                                None => (None, None),
                            }
                        } else {
                            (None, None)
                        };
                        let is_after = pseudo == Some(PseudoKind::After);
                        order += 1;
                        rules.push(Rule {
                            selector: complex,
                            order,
                            layer,
                            ua,
                            deps,
                            normal: if is_after { None } else { normal },
                            important: if is_after { None } else { important },
                            after_box,
                            after_partial,
                        });
                    }
                }
                Item::Keyframes { name, body } => {
                    if name.is_empty() {
                        continue;
                    }
                    let mut kf_pos = 0usize;
                    let mut target_rule = CssRule::default();
                    while let Some(rel_o) = body[kf_pos..].find('{') {
                        let o = kf_pos + rel_o;
                        let step = body[kf_pos..o].trim();
                        let Some(c) = find_matching_brace(body, o) else { break };
                        if step.contains("to") || step.contains("100%") {
                            target_rule.mask |= apply_declarations_with_vars(
                                &mut target_rule.style,
                                &body[o + 1..c],
                                &vars,
                            );
                        }
                        kf_pos = c + 1;
                    }
                    keyframes.insert(name.to_string(), target_rule);
                }
                Item::FontFace(body) => {
                    let mut family = String::new();
                    let mut src_urls: Vec<String> = Vec::new();
                    let mut unicode_range = Vec::new();
                    // A data: URL holds a ';' inside its parentheses, so only a top-level one ends a declaration.
                    for decl in split_top_level(body, ';') {
                        if let Some((p, v)) = decl.split_once(':') {
                            let prop = p.trim();
                            let val = v.trim();
                            if prop.eq_ignore_ascii_case("font-family") {
                                family = unescape(val.trim_matches(|c| c == '"' || c == '\'')).into_owned();
                            } else if prop.eq_ignore_ascii_case("unicode-range") {
                                unicode_range = parse_unicode_range(val);
                            } else if prop.eq_ignore_ascii_case("src") {
                                let mut rest = val;
                                while let Some(u_idx) = rest.find("url(") {
                                    let after = &rest[u_idx + 4..];
                                    let Some(end) = after.find(')') else { break };
                                    let raw_u = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                                    if !raw_u.is_empty() {
                                        src_urls.push(unescape(raw_u).into_owned());
                                    }
                                    rest = &after[end + 1..];
                                }
                            }
                        }
                    }
                    for src in src_urls {
                        font_faces.push(FontFaceRule { family: family.clone(), src, unicode_range: unicode_range.clone() });
                    }
                }
            }
        }

        // The sheet keeps these vectors for its lifetime, so give back the spare room that doubling growth left.
        rules.shrink_to_fit();
        decls.shrink_to_fit();
        let mut sheet = Self {
            index: Index::default(),
            rules,
            decls,
            keyframes,
            used_attr_keys,
            vars,
            primary_font_family,
            font_faces,
            raw_css: css.to_string(),
            runtime_vars,
            runtime_theme,
            runtime_root_classes,
            layer_names: layers.0,
            rule_keys,
            next_order: order,
            viewport: vp,
            media_seen,
        };
        sheet.index = Index::build(&sheet.rules, &sheet.decls);
        sheet
    }
}
