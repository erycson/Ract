//! CSS stylesheet parser and selector matcher.

use std::collections::{HashMap, HashSet};

use aura_layout::{PseudoBox, Style};

use crate::resolve::{
    apply_declarations_with_vars, extract_vars_and_var_decls, merge_rule, parse_pseudo_box,
    resolve_css_vars,
};
use crate::selector::{
    extract_attr_keys, find_matching_brace, id_selectors_as_attributes, split_adjacent_selector,
    strip_css_comments, unescape_css_selector, unwrap_css_blocks,
};
use crate::{debug_log_missing, CssRule, CssStylesheet};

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
        );
    }

    pub fn resolve_value(&self, value: &str) -> String {
        resolve_css_vars(value, &self.vars)
    }

    pub fn parse(css: &str) -> Self {
        Self::parse_with_runtime_state(css, HashMap::new(), None, Vec::new())
    }

    /// Adds one sheet after the current ones without reparsing them. Changes nothing and returns false when a full
    /// rebuild is needed instead: the sheet sets a variable to a value not already in effect, or it re-declares a
    /// rule key the sheets already have (merging that rule can drop an override to a default value).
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
        );
        if parsed.vars.iter().any(|(k, v)| self.vars.get(k) != Some(v)) || self.shares_rule_key(&parsed) {
            return false;
        }
        self.raw_css.push('\n');
        self.raw_css.push_str(css);
        self.merge_parsed(parsed);
        // The ::before sheet resolves variables against the same map a full parse would give it.
        if let Some(before) = self.before.as_mut() {
            before.vars = self.vars.clone();
        }
        true
    }

    fn shares_rule_key(&self, parsed: &CssStylesheet) -> bool {
        parsed.rules.keys().any(|key| self.rules.contains_key(key))
            || match (&self.before, &parsed.before) {
                (Some(mine), Some(theirs)) => mine.shares_rule_key(theirs),
                _ => false,
            }
    }

    /// Appends a parsed sheet's contents. Callers check there are no shared rule keys (see `append_layer`).
    fn merge_parsed(&mut self, parsed: CssStylesheet) {
        self.rules.extend(parsed.rules);
        self.descendant_rules.extend(parsed.descendant_rules);
        self.not_rules.extend(parsed.not_rules);
        self.keyframes.extend(parsed.keyframes);
        self.after_rules.extend(parsed.after_rules);
        self.after_checked_rules.extend(parsed.after_checked_rules);
        self.used_attr_keys.extend(parsed.used_attr_keys);
        self.font_faces.extend(parsed.font_faces);
        if parsed.primary_font_family.is_some() {
            self.primary_font_family = parsed.primary_font_family;
        }
        if let Some(theirs) = parsed.before {
            self.before.get_or_insert_with(Box::default).merge_parsed(*theirs);
        }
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
            *self = Self::parse_with_runtime_state(&raw, next_vars, next_theme, next_root_classes);
        }
    }

    fn parse_with_runtime_state(
        css: &str,
        runtime_vars: HashMap<String, String>,
        runtime_theme: Option<String>,
        runtime_root_classes: Vec<String>,
    ) -> Self {
        Self::parse_seeded(css, HashMap::new(), runtime_vars, runtime_theme, runtime_root_classes)
    }

    /// Parses `css` as if it followed sheets that already define `seed`: `var()` resolves against it, and a
    /// declaration of a seeded name follows the usual cascade rules for variables.
    fn parse_seeded(
        css: &str,
        seed: HashMap<String, String>,
        runtime_vars: HashMap<String, String>,
        runtime_theme: Option<String>,
        runtime_root_classes: Vec<String>,
    ) -> Self {
        let cleaned = unwrap_css_blocks(&strip_css_comments(css), 1280.0);
        let mut vars = seed;
        for (k, v) in &runtime_vars {
            vars.insert(k.clone(), v.clone());
        }
        let is_dark = runtime_theme.as_deref() == Some("dark");

        let mut root_blocks: Vec<&str> = Vec::new();
        let mut matched_root_cls_blocks: Vec<&str> = Vec::new();
        let mut fallback_blocks: Vec<&str> = Vec::new();

        let mut pos = 0usize;
        while let Some(rel_open) = cleaned[pos..].find('{') {
            let open = pos + rel_open;
            let raw_sel = &cleaned[pos..open];
            let after_brace = raw_sel.rfind('}').map(|i| &raw_sel[i + 1..]).unwrap_or(raw_sel);
            let selector = after_brace.trim();
            let Some(close) = find_matching_brace(&cleaned, open) else {
                break;
            };
            let body = &cleaned[open + 1..close];
            let is_dark_sel = selector.contains("data-theme=dark")
                || selector.contains("data-theme=\"dark\"")
                || selector == ".dark";
            if !is_dark_sel || is_dark {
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
                        !parts.is_empty()
                            && parts.iter().all(|p| runtime_root_classes.iter().any(|rc| rc == p))
                    });
                if is_root_sel {
                    root_blocks.push(body);
                } else if matches_root_cls {
                    matched_root_cls_blocks.push(body);
                } else {
                    fallback_blocks.push(body);
                }
            }
            pos = close + 1;
        }

        let collect_vars = |blocks: &[&str], vars: &mut HashMap<String, String>, overwrite: bool| {
            for body in blocks {
                for decl in body.split(';') {
                    if let Some((k, v)) = decl.trim().split_once(':') {
                        let key = k.trim();
                        if key.starts_with("--") {
                            if overwrite || !vars.contains_key(key) {
                                vars.insert(key.to_string(), v.trim().to_string());
                            }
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

        let mut rules: HashMap<String, CssRule> = HashMap::new();
        let mut descendant_rules: Vec<(Vec<String>, String, CssRule)> = Vec::new();
        let mut not_rules: Vec<(String, String, CssRule)> = Vec::new();
        let mut keyframes: HashMap<String, CssRule> = HashMap::new();
        let mut after_rules: HashMap<String, PseudoBox> = HashMap::new();
        let mut after_checked_rules: HashMap<String, PseudoBox> = HashMap::new();
        let mut used_attr_keys: HashSet<String> = HashSet::new();
        let mut before_css = String::new();
        let mut primary_font_family: Option<String> = None;
        let mut font_faces: Vec<crate::FontFaceRule> = Vec::new();
        let mut pos = 0usize;
        while let Some(rel_open) = cleaned[pos..].find('{') {
            let open = pos + rel_open;
            let raw_sel = &cleaned[pos..open];
            let after_brace = match raw_sel.rfind('}') {
                Some(idx) => &raw_sel[idx + 1..],
                None => raw_sel,
            };
            let selector = match after_brace.rfind("*/") {
                Some(idx) => after_brace[idx + 2..].trim(),
                None => after_brace.trim(),
            };
            let Some(close) = find_matching_brace(&cleaned, open) else {
                break;
            };
            if !selector.starts_with('@') {
                let body = &cleaned[open + 1..close];
                for sel in selector.split(',') {
                    let key = id_selectors_as_attributes(&unescape_css_selector(sel.trim()))
                        .replace("::-webkit-input-placeholder", "::placeholder")
                        .replace("::-moz-placeholder", "::placeholder");
                    if key.is_empty() {
                        continue;
                    }
                    if let Some(host) = key.strip_suffix("::before").or_else(|| key.strip_suffix(":before")) {
                        before_css.push_str(&format!("{host}{{{body}}}"));
                        continue;
                    }
                    if let Some((base_part, rest)) = key.split_once(":not(") {
                        if let Some(neg_end) = rest.find(')') {
                            let neg = rest[..neg_end].trim().to_string();
                            let base_sel = base_part.trim().to_string();
                            if !neg.is_empty() {
                                let mut rule = CssRule::default();
                                rule.mask = apply_declarations_with_vars(&mut rule.style, body, &vars);
                                let (lvars, vdecls) = extract_vars_and_var_decls(body);
                                rule.local_vars = lvars;
                                rule.var_decls = vdecls;
                                not_rules.push((base_sel, neg, rule));
                                continue;
                            }
                        }
                    }
                    let normalized_key = key.replace('>', " > ");
                    let parts: Vec<&str> = normalized_key.split_whitespace().collect();
                    extract_attr_keys(&key, &mut used_attr_keys);
                    if let Some((left, right)) = split_adjacent_selector(&key) {
                        let mut source = left.split_whitespace().filter(|p| *p != ">");
                        let Some(sibling) = source.next_back() else { continue };
                        let mut rule = CssRule::default();
                        rule.mask = apply_declarations_with_vars(&mut rule.style, body, &vars);
                        let (lvars, vdecls) = extract_vars_and_var_decls(body);
                        rule.local_vars = lvars;
                        rule.var_decls = vdecls;
                        descendant_rules.push((
                            source.map(str::to_owned).collect(),
                            format!("{sibling}+{}", right.trim()),
                            rule,
                        ));
                    } else if parts.len() == 1 {
                        if let Some(base_sel) = key.strip_suffix("::after") {
                            if let Some(pbox) = parse_pseudo_box(body, &vars) {
                                if let Some(chk_base) = base_sel.strip_suffix(":checked") {
                                    after_checked_rules.insert(chk_base.to_string(), pbox);
                                } else {
                                    after_rules.insert(base_sel.to_string(), pbox);
                                }
                            }
                        } else {
                            if key == "body" || key == ":root" {
                                for decl in body.split(';') {
                                    if let Some((p, v)) = decl.split_once(':') {
                                        if p.trim().eq_ignore_ascii_case("font-family") {
                                            let resolved = resolve_css_vars(v.trim(), &vars);
                                            let fams: Vec<String> = resolved
                                                .split(',')
                                                .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\''))
                                                .filter(|f| {
                                                    !f.is_empty()
                                                        && !f.eq_ignore_ascii_case("sans-serif")
                                                        && !f.eq_ignore_ascii_case("system-ui")
                                                        && !f.eq_ignore_ascii_case("-apple-system")
                                                        && !f.eq_ignore_ascii_case("BlinkMacSystemFont")
                                                })
                                                .map(str::to_string)
                                                .collect();
                                            if !fams.is_empty() {
                                                primary_font_family = Some(fams.join(", "));
                                            }
                                        }
                                    }
                                }
                            }
                            let mut rule = rules.get(&key).cloned().unwrap_or_default();
                            rule.mask |= apply_declarations_with_vars(&mut rule.style, body, &vars);
                            let (lvars, vdecls) = extract_vars_and_var_decls(body);
                            rule.local_vars.extend(lvars);
                            if let Some(vd) = vdecls {
                                match rule.var_decls {
                                    Some(ref mut existing) => {
                                        existing.push(';');
                                        existing.push_str(&vd);
                                    }
                                    None => rule.var_decls = Some(vd),
                                }
                            }
                            rules.insert(key, rule);
                        }
                    } else if !parts.is_empty()
                        && !parts.contains(&"+")
                        && !parts.contains(&"~")
                        && !key.contains('*')
                    {
                        let filtered: Vec<&str> = parts.into_iter().filter(|p| *p != ">").collect();
                        if filtered.len() >= 2 {
                            let ancs: Vec<String> = filtered[..filtered.len() - 1]
                                .iter()
                                .map(|s| s.to_string())
                                .collect();
                            let tgt = filtered[filtered.len() - 1].to_string();
                            let mut rule = CssRule::default();
                            rule.mask = apply_declarations_with_vars(&mut rule.style, body, &vars);
                            let (lvars, vdecls) = extract_vars_and_var_decls(body);
                            rule.local_vars = lvars;
                            rule.var_decls = vdecls;
                            descendant_rules.push((ancs, tgt, rule));
                        } else {
                            debug_log_missing("SKIPPED_SELECTOR", &key);
                        }
                    } else {
                        debug_log_missing("SKIPPED_SELECTOR", &key);
                    }
                }
            } else if selector.starts_with("@keyframes") {
                let name = selector.trim_start_matches("@keyframes").trim().to_string();
                let kf_body = &cleaned[open + 1..close];
                if !name.is_empty() {
                    let mut kf_pos = 0usize;
                    let mut target_rule = CssRule::default();
                    while let Some(rel_o) = kf_body[kf_pos..].find('{') {
                        let o = kf_pos + rel_o;
                        let step = kf_body[kf_pos..o].trim();
                        let Some(c) = find_matching_brace(kf_body, o) else { break };
                        if step.contains("to") || step.contains("100%") {
                            target_rule.mask |= apply_declarations_with_vars(
                                &mut target_rule.style,
                                &kf_body[o + 1..c],
                                &vars,
                            );
                        }
                        kf_pos = c + 1;
                    }
                    keyframes.insert(name, target_rule);
                }
            } else if selector.eq_ignore_ascii_case("@font-face") {
                let body = &cleaned[open + 1..close];
                let mut family = String::new();
                let mut src_urls: Vec<String> = Vec::new();
                for decl in body.split(';') {
                    if let Some((p, v)) = decl.split_once(':') {
                        let prop = p.trim();
                        let val = v.trim();
                        if prop.eq_ignore_ascii_case("font-family") {
                            family = val.trim_matches(|c| c == '"' || c == '\'').to_string();
                        } else if prop.eq_ignore_ascii_case("src") {
                            let mut rest = val;
                            while let Some(u_idx) = rest.find("url(") {
                                let after = &rest[u_idx + 4..];
                                if let Some(end) = after.find(')') {
                                    let raw_u = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                                    if !raw_u.is_empty() {
                                        src_urls.push(raw_u.to_string());
                                    }
                                    rest = &after[end + 1..];
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
                for src in src_urls {
                    font_faces.push(crate::FontFaceRule {
                        family: family.clone(),
                        src,
                    });
                }
            } else {
                debug_log_missing("SKIPPED_AT_RULE", selector.split('{').next().unwrap_or(selector).trim());
            }
            pos = close + 1;
        }
        let before = (!before_css.is_empty()).then(|| Box::new(Self::parse_with_runtime_state(
            &before_css, vars.clone(), runtime_theme.clone(), runtime_root_classes.clone(),
        )));
        if let Some(pseudo) = &before {
            used_attr_keys.extend(pseudo.used_attr_keys.iter().cloned());
        }
        let mut rules = rules;
        let mut descendant_rules = descendant_rules;
        let mut not_rules = not_rules;
        let mut keyframes = keyframes;
        let mut after_rules = after_rules;
        let mut after_checked_rules = after_checked_rules;
        let mut used_attr_keys = used_attr_keys;
        let mut vars = vars;
        let mut font_faces = font_faces;
        rules.shrink_to_fit();
        descendant_rules.shrink_to_fit();
        not_rules.shrink_to_fit();
        keyframes.shrink_to_fit();
        after_rules.shrink_to_fit();
        after_checked_rules.shrink_to_fit();
        used_attr_keys.shrink_to_fit();
        vars.shrink_to_fit();
        font_faces.shrink_to_fit();
        let mut raw_css = css.to_string();
        raw_css.shrink_to_fit();
        Self {
            before,
            rules,
            descendant_rules,
            not_rules,
            keyframes,
            after_rules,
            after_checked_rules,
            used_attr_keys,
            vars,
            primary_font_family,
            font_faces,
            raw_css,
            runtime_vars,
            runtime_theme,
            runtime_root_classes,
        }
    }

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

    pub fn resolve_placeholder(&self, tag: &str, ancestors: &[String], base: &Style) -> Style {
        let mut style = base.clone();
        style.color = aura_layout::Color::hex("#757575");
        if let Some(rule) = self.rules.get("::placeholder") {
            merge_rule(&mut style, rule);
        }
        self.resolve_with_attrs(&format!("{tag}::placeholder"), None, &[], ancestors, Some(style))
    }

    pub fn resolve_focus(&self, tag: &str, classes: Option<&str>, base: &Style) -> Style {
        let mut focused = base.clone();
        if let Some(rule) = self.rules.get(":focus") {
            merge_rule(&mut focused, rule);
        }
        if let Some(rule) = self.rules.get(&format!("{tag}:focus")) {
            merge_rule(&mut focused, rule);
        }
        for class in classes.unwrap_or_default().split_whitespace() {
            for selector in [format!(".{class}:focus"), format!("{tag}.{class}:focus")] {
                if let Some(rule) = self.rules.get(&selector) {
                    merge_rule(&mut focused, rule);
                }
            }
        }
        focused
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
        let mut out = base.unwrap_or_default();
        let inherited_color = out.color;
        let mut matched_rules: Vec<&CssRule> = Vec::new();
        if let Some(tag_rule) = self.rules.get(tag) {
            merge_rule(&mut out, tag_rule);
            matched_rules.push(tag_rule);
        }
        let class_list: Vec<&str> = class_name
            .map(|c| c.split_whitespace().collect())
            .unwrap_or_default();
        for cls in &class_list {
            let dot_cls = format!(".{cls}");
            if let Some(cls_rule) = self.rules.get(&dot_cls) {
                merge_rule(&mut out, cls_rule);
                matched_rules.push(cls_rule);
            }
            if let Some(&after_box) = self.after_rules.get(&dot_cls) {
                out.after_box = Some(after_box);
            }
        }
        if class_list.len() > 1 {
            for a in &class_list {
                for b in &class_list {
                    if a != b {
                        let compound = format!(".{a}.{b}");
                        if let Some(cmp_rule) = self.rules.get(&compound) {
                            merge_rule(&mut out, cmp_rule);
                            matched_rules.push(cmp_rule);
                        }
                    }
                }
            }
        }
        for cls in &class_list {
            if let Some(rule) = self.rules.get(&format!("{tag}.{cls}")) {
                merge_rule(&mut out, rule);
                matched_rules.push(rule);
            }
        }
        for &(ak, av) in attrs {
            for attr_part in [
                format!("[{ak}=\"{av}\"]"),
                format!("[{ak}={av}]"),
                format!("[{ak}]"),
            ] {
                if let Some(r) = self.rules.get(&attr_part) {
                    merge_rule(&mut out, r);
                    matched_rules.push(r);
                }
                let tag_attr = format!("{tag}{attr_part}");
                if let Some(r) = self.rules.get(&tag_attr) {
                    merge_rule(&mut out, r);
                    matched_rules.push(r);
                }
                for cls in &class_list {
                    let cls_attr = format!(".{cls}{attr_part}");
                    if let Some(r) = self.rules.get(&cls_attr) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
            }
            if ak == "checked" && av == "true" {
                for cls in &class_list {
                    let cls_chk = format!(".{cls}:checked");
                    if let Some(r) = self.rules.get(&cls_chk) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                    let dot_cls = format!(".{cls}");
                    if let Some(chk_after) = self.after_checked_rules.get(&dot_cls) {
                        if let Some(ref mut ab) = out.after_box {
                            if chk_after.translate_x != 0.0 {
                                ab.translate_x = chk_after.translate_x;
                            }
                            if chk_after.left.is_some() {
                                ab.left = chk_after.left;
                            }
                            if chk_after.background_color.a > 0.001 {
                                ab.background_color = chk_after.background_color;
                            }
                        }
                    }
                }
            }
            if ak == "disabled" && (av == "true" || av.is_empty()) {
                for key in [format!("{tag}:disabled"), ":disabled".to_string()] {
                    if let Some(r) = self.rules.get(&key) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
                for cls in &class_list {
                    if let Some(r) = self.rules.get(&format!(".{cls}:disabled")) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
            }
            if (ak == "nth-child" && av == "1") || (ak == "first-child" && av == "true") {
                for key in [format!("{tag}:first-child"), ":first-child".to_string()] {
                    if let Some(r) = self.rules.get(&key) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
                for cls in &class_list {
                    if let Some(r) = self.rules.get(&format!(".{cls}:first-child")) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
            }
            if ak == "last-child" && av == "true" {
                for key in [format!("{tag}:last-child"), ":last-child".to_string()] {
                    if let Some(r) = self.rules.get(&key) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
                for cls in &class_list {
                    if let Some(r) = self.rules.get(&format!(".{cls}:last-child")) {
                        merge_rule(&mut out, r);
                        matched_rules.push(r);
                    }
                }
            }
        }
        if !self.not_rules.is_empty() {
            let matches_simple = |sel: &str| -> bool {
                if sel.is_empty() || sel == "*" {
                    return true;
                }
                if sel == ":disabled" {
                    return attrs.iter().any(|&(k, v)| k == "disabled" && (v == "true" || v.is_empty()));
                }
                if sel == ":first-child" {
                    return attrs.iter().any(|&(k, v)| (k == "nth-child" && v == "1") || (k == "first-child" && v == "true"));
                }
                if sel == ":last-child" {
                    return attrs.iter().any(|&(k, v)| k == "last-child" && v == "true");
                }
                if let Some(cls) = sel.strip_prefix('.') {
                    return class_list.contains(&cls);
                }
                if let Some(attr) = sel.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    if let Some((ak, av)) = attr.split_once('=') {
                        let av = av.trim().trim_matches(|c| c == '"' || c == '\'');
                        return attrs.iter().any(|&(k, v)| k == ak.trim() && v == av);
                    }
                    return attrs.iter().any(|&(k, _)| k == attr.trim());
                }
                sel == tag
            };
            for (base_sel, neg_sel, rule) in &self.not_rules {
                if matches_simple(base_sel) && !matches_simple(neg_sel) {
                    merge_rule(&mut out, rule);
                    matched_rules.push(rule);
                }
            }
        }
        if !ancestor_classes.is_empty() || previous.is_some() {
            for (anc_sels, tgt_sel, rule) in &self.descendant_rules {
                let tgt_sel = if let Some((left, right)) = split_adjacent_selector(tgt_sel) {
                    let Some((previous_tag, previous_classes, checked)) = previous else { continue };
                    let selector = if let Some(base) = left.strip_suffix(":checked") {
                        if !checked { continue }
                        base
                    } else {
                        left
                    };
                    let mut parts = selector.split('.');
                    let required_tag = parts.next().unwrap_or_default();
                    if (!required_tag.is_empty() && required_tag != "*" && required_tag != previous_tag)
                        || !parts.all(|class| previous_classes.split_whitespace().any(|value| value == class))
                    {
                        continue;
                    }
                    right
                } else {
                    tgt_sel.as_str()
                };
                let anc_match = anc_sels.iter().all(|anc_sel| {
                    if anc_sel.contains('[') {
                        ancestor_classes.iter().any(|ac| ac == anc_sel)
                    } else if anc_sel.contains('.') {
                        let mut parts = anc_sel.split('.');
                        let tag = parts.next().unwrap_or_default();
                        (tag.is_empty() || ancestor_classes.contains(&format!("<{tag}>")))
                            && parts.all(|class| ancestor_classes.iter().any(|ac| ac == class))
                    } else {
                        ancestor_classes.contains(&format!("<{anc_sel}>"))
                    }
                });
                let (tgt_no_nth, nth_req) = if let Some((before, rest)) = tgt_sel.split_once(":nth-child(") {
                    (before, rest.split(')').next())
                } else {
                    (tgt_sel, None)
                };
                let nth_match = match nth_req {
                    Some(req) => attrs.iter().any(|&(k, v)| k == "nth-child" && v == req),
                    None => true,
                };
                let tgt_base = tgt_no_nth.split('[').next().unwrap_or(tgt_no_nth);
                let tgt_match = nth_match && if tgt_base == "*" {
                    true
                } else if tgt_base.contains('.') {
                    let mut parts = tgt_base.split('.');
                    let target_tag = parts.next().unwrap_or_default();
                    (target_tag.is_empty() || target_tag == tag)
                        && parts.all(|part| class_list.contains(&part))
                } else {
                    tgt_base == tag
                };
                if anc_match && tgt_match {
                    merge_rule(&mut out, rule);
                    matched_rules.push(rule);
                }
            }
        }
        let has_var_decls = matched_rules.iter().any(|r| r.var_decls.is_some());
        if has_var_decls {
            let has_local_vars = matched_rules.iter().any(|r| !r.local_vars.is_empty())
                || ancestor_classes.iter().any(|ac| {
                    let key = if let Some(t) = ac.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                        t.to_string()
                    } else if ac.starts_with('[') || ac.starts_with('.') {
                        ac.clone()
                    } else {
                        format!(".{ac}")
                    };
                    self.rules.get(&key).is_some_and(|r| !r.local_vars.is_empty())
                });
            if has_local_vars {
                let mut scoped = self.vars.clone();
                for ac in ancestor_classes {
                    let key = if let Some(t) = ac.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                        t.to_string()
                    } else if ac.starts_with('[') || ac.starts_with('.') {
                        ac.clone()
                    } else {
                        format!(".{ac}")
                    };
                    if let Some(ar) = self.rules.get(&key) {
                        for (k, v) in &ar.local_vars {
                            let res = resolve_css_vars(v, &scoped);
                            scoped.insert(k.clone(), res);
                        }
                    }
                }
                for r in &matched_rules {
                    for (k, v) in &r.local_vars {
                        let res = resolve_css_vars(v, &scoped);
                        scoped.insert(k.clone(), res);
                    }
                }
                for r in &matched_rules {
                    if (r.mask & crate::BIT_COLOR_INHERIT) != 0 {
                        out.color = inherited_color;
                    }
                    if let Some(ref vd) = r.var_decls {
                        let _ = apply_declarations_with_vars(&mut out, vd, &scoped);
                    }
                }
            }
        } else {
            for r in &matched_rules {
                if (r.mask & crate::BIT_COLOR_INHERIT) != 0 {
                    out.color = inherited_color;
                }
            }
        }
        if let Some(sheet) = &self.before {
            let base = Style {
                color: out.color, font_size: out.font_size, font_weight: out.font_weight,
                line_height: out.line_height, content_box: Some(true), ..Default::default()
            };
            let pseudo = sheet.resolve_with_sibling(tag, class_name, attrs, ancestor_classes, previous, Some(base));
            if pseudo.generated_content.as_ref().is_some_and(Option::is_some) {
                out.before_style = Some(Box::new(pseudo));
            }
        }
        out
    }
}
