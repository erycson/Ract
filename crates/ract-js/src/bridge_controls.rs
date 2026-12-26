//! Specialized HTML/React control builders (`input`, `select`, `text` containers).


use aura_core::{ClickHandler, Element, SelectInfo, Style, TextChangeHandler, TextInputProps};
use rquickjs::{Ctx, Object, Value};
use ract_css::ElementState;

use crate::bridge::{propagate_text_style, RenderState};
use crate::bridge_elements::is_boxed;
use crate::qjs::{arr_get, arr_len, get_bool, get_str, val_to_bool};

impl RenderState {
    pub(crate) fn build_input_element<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        props: Option<&Object<'js>>,
        style: Style,
        on_click: Option<ClickHandler>,
        on_change: Option<TextChangeHandler>,
        on_key_down: Option<TextChangeHandler>,
        multiline: bool,
        disabled: bool,
        node_path: &str,
        idx: u32,
    ) -> Element {
        let input_type = props
            .and_then(|p| get_str(p, "type"))
            .unwrap_or_default();
        if input_type == "file" {
            return Element::Fragment(Vec::new());
        }
        if input_type == "checkbox" {
            let checked = props
                .and_then(|p| get_bool(p, "checked"))
                .unwrap_or(false);
            let next_str = if checked { "false".to_string() } else { "true".to_string() };
            let toggle_click: Option<ClickHandler> = on_change
                .map(|cb| {
                    let key = cb.key();
                    ClickHandler::new(move || cb(next_str.clone())).with_key(key)
                })
                .or(on_click);
            let sw_style = style;
            return Element::button(sw_style, toggle_click, Vec::new());
        }
        // An input without an id is a disabled one (see `TextInputProps`).
        let id = if disabled {
            String::new()
        } else {
            props
                .and_then(|p| get_str(p, "id"))
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| format!("input-{node_path}"))
        };
        let value = props
            .and_then(|p| get_str(p, "value"))
            .unwrap_or_default();
        let placeholder = props
            .and_then(|p| get_str(p, "placeholder"))
            .unwrap_or_default();
        let auto_focus = props
            .and_then(|p| p.get::<_, Value<'js>>("autoFocus").ok())
            .is_some_and(|value| !disabled && val_to_bool(&value));
        let el = self.arena.element(idx);
        let placeholder_style = self.stylesheet.resolve_placeholder_style(&el, &style);
        let mut focused_style = self.stylesheet.resolve_state(&el, &style, ElementState::FOCUS).unwrap_or_else(|| style.clone());
        if let Some(inline) = props.and_then(|p| p.get::<_, Value<'js>>("style").ok()) {
            self.apply_js_style(ctx, &mut focused_style, &inline);
        }
        Element::TextInput(TextInputProps {
            id,
            value,
            placeholder,
            multiline,
            auto_focus,
            focused_style,
            placeholder_style,
            style,
            on_change,
            on_key_down,
        })
    }

    pub(crate) fn build_content_editable_element<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        props: Option<&Object<'js>>,
        style: Style,
        on_change: Option<TextChangeHandler>,
        node_path: &str,
    ) -> Element {
        let id = props
            .and_then(|p| get_str(p, "id"))
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("ce-{node_path}"));
        let placeholder = props
            .and_then(|p| {
                get_str(p, "placeholder")
                    .or_else(|| get_str(p, "data-placeholder"))
            })
            .unwrap_or_default();
        let raw_html = props
            .and_then(|p| p.get::<_, Value<'js>>("__ceRef").ok())
            .and_then(|v| v.into_object())
            .and_then(|r| r.get::<_, Value<'js>>("current").ok())
            .and_then(|v| v.into_object())
            .and_then(|c| get_str(&c, "innerHTML"))
            .unwrap_or_default();
        let value = strip_simple_html(&raw_html);
        Element::TextInput(TextInputProps {
            id,
            auto_focus: false,
            focused_style: style.clone(),
            placeholder_style: style.clone(),
            value,
            placeholder,
            multiline: true,
            style,
            on_change,
            on_key_down: None,
        })
    }

    pub(crate) fn build_select_element<'js>(
        &mut self,
        obj: &Object<'js>,
        props: Option<&Object<'js>>,
        style: Style,
        on_change: Option<TextChangeHandler>,
        disabled: bool,
    ) -> Element {
        let cur_val = props
            .and_then(|p| get_str(p, "value"))
            .unwrap_or_default();
        let mut opts: Vec<(String, String)> = Vec::new();
        if let Ok(arr_val) = obj.get::<_, Value<'js>>("children") {
            if let Some(arr) = arr_val.as_object() {
                let len = arr_len(arr);
                for i in 0..len {
                    let Ok(opt_v) = arr_get(arr, i) else { continue };
                    let Some(opt_obj) = opt_v.as_object() else { continue };
                    let opt_props = opt_obj
                        .get::<_, Value<'js>>("props")
                        .ok()
                        .and_then(|v| v.into_object());
                    let oval = opt_props
                        .as_ref()
                        .and_then(|op| get_str(op, "value"))
                        .unwrap_or_default();
                    let mut olabel = String::new();
                    if let Ok(oc_v) = opt_obj.get::<_, Value<'js>>("children") {
                        if let Some(oc) = oc_v.as_object() {
                            let clen = arr_len(oc);
                            for j in 0..clen {
                                if let Ok(t_v) = arr_get(oc, j) {
                                    if let Some(t_obj) = t_v.as_object() {
                                        if let Some(tp) = t_obj
                                            .get::<_, Value<'js>>("props")
                                            .ok()
                                            .and_then(|v| v.into_object())
                                        {
                                            if let Some(s) = get_str(&tp, "value") {
                                                olabel.push_str(&s);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !olabel.is_empty() {
                        opts.push((oval, olabel));
                    }
                }
            }
        }
        let cur_idx = opts.iter().position(|(v, _)| v == &cur_val).unwrap_or(0);
        let label = opts
            .get(cur_idx)
            .map(|(_, l)| format!("{l}  v"))
            .unwrap_or_else(|| "v".to_string());
        let mut sel_style = style;
        sel_style.flex_direction = aura_layout::FlexDir::Row;
        sel_style.align_items = aura_layout::Align::Center;
        sel_style.white_space_nowrap = true;
        sel_style.gradients.clear();
        let mut txt_style = Style::default();
        txt_style.color = sel_style.color;
        txt_style.font_size = sel_style.font_size;
        txt_style.font_weight = sel_style.font_weight;
        txt_style.white_space_nowrap = true;
        // A click opens the select's popup (see `SelectInfo`), so the box itself takes no click handler. The popup's choice
        // runs `on_change`, if the select has one.
        let mut element = Element::button(sel_style, None, vec![Element::span(txt_style, label)]);
        if let Element::Button { select, on_click, .. } = &mut element {
            if disabled {
                *on_click = Some(ClickHandler::inert());
            } else if !opts.is_empty() {
                *select = Some(SelectInfo { options: opts, selected: cur_idx, on_choose: on_change });
            }
        }
        element
    }

    pub(crate) fn build_text_element<'js>(
        &mut self,
        tag: &str,
        props: Option<&Object<'js>>,
        style: Style,
        children: Vec<Element>,
        on_click: Option<ClickHandler>,
    ) -> Element {
        let class_str = props.and_then(|p| {
            get_str(p, "className").or_else(|| get_str(p, "class"))
        });
        // A clickable text element must keep its handler, so it never collapses into a bare Span.
        // A `display: none` run adds no text, and one whose visibility differs from the box's keeps its own element.
        let shown = |cs: &Style| cs.display != aura_layout::DisplayMode::None;
        if on_click.is_none()
            && !children.is_empty()
            && children.iter().all(|c| match c {
                // Plain text inherits the weight of its box, so a run in a bold box is plain too; a <strong> run is not.
                Element::Span { style: cs, .. } => {
                    !shown(cs)
                        || (!is_boxed(cs)
                            && cs.font_weight == style.font_weight
                            && (!(cs.visibility_hidden || cs.visibility_visible)
                                || (cs.visibility_hidden, cs.visibility_visible)
                                    == (style.visibility_hidden, style.visibility_visible)))
                }
                _ => false,
            })
        {
            let mut joined = String::new();
            for c in &children {
                if let Element::Span { style: cs, text } = c {
                    if !shown(cs) {
                        continue;
                    }
                    joined.push_str(text);
                }
            }
            return Element::span(style, joined);
        }
        let has_class = class_str.is_some();
        let child_has_block_hint = children.iter().map(without_hover).any(|c| match c {
            Element::Span { style: cs, .. } => {
                cs.margin.top != aura_core::Val::Px(0.0) || cs.max_width != aura_core::Val::Auto
            }
            _ => false,
        });
        let mut s = style;
        if children.len() > 1
            && children
                .iter()
                // A clickable text child arrives as an inline Div (propagate_text_style recurses into Div,
                // not into Button), so an inline Div must count as inline or the parent loses its row.
                .map(without_hover)
                .all(|c| matches!(c, Element::Span { .. } | Element::Image(_))
                    || matches!(c, Element::Button { style, .. } if style.inline)
                    || matches!(c, Element::Div { style, .. } if style.inline))
            && s.flex_direction == aura_layout::FlexDir::Column
            && (tag == "p"
                || (!has_class && !child_has_block_hint)
                || children.iter().any(|c| matches!(c, Element::Image(_))))
        {
            s.flex_direction = aura_layout::FlexDir::Row;
            if tag == "p" && s.display != aura_layout::DisplayMode::None {
                s.display = aura_layout::DisplayMode::Flex;
                s.justify_content = match s.text_align {
                    aura_layout::Align::Center => aura_layout::Justify::Center,
                    aura_layout::Align::End => aura_layout::Justify::End,
                    _ => s.justify_content,
                };
            }
            if children.iter().any(|c| matches!(c, Element::Image(_))) {
                s.align_items = aura_layout::Align::Center;
                s.white_space_nowrap = true;
                s.flex_shrink = 0.0;
            } else if matches!(tag, "kbd" | "code") {
                s.white_space_nowrap = true;
                s.flex_shrink = 0.0;
                s.flex_wrap = false;
            } else if !s.white_space_nowrap {
                s.flex_wrap = true;
            }
        }
        if children.len() == 1 {
            if let Element::Image(ref img) = children[0] {
                // A percentage side follows the box, so it says nothing about the box's own size.
                let side = |val: aura_core::Val, natural: u32| match val {
                    aura_core::Val::Px(v) => Some(v),
                    aura_core::Val::Auto => Some(natural as f32),
                    _ => None,
                };
                if let Some(iw) = side(img.style.width, img.width) {
                    s.min_width = aura_core::Val::Px(iw);
                    if matches!(s.width, aura_core::Val::Auto) {
                        s.width = aura_core::Val::Px(iw);
                    }
                }
                if let Some(ih) = side(img.style.height, img.height) {
                    if matches!(s.height, aura_core::Val::Auto) {
                        s.height = aura_core::Val::Px(ih);
                    }
                }
                s.flex_shrink = 0.0;
            }
        }
        let kids = propagate_text_style(&s, children);
        Element::div(s, on_click, kids)
    }
}

fn strip_simple_html(html: &str) -> String {
    let normalized = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n")
        .replace("</div>", "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut in_tag = false;
    for ch in normalized.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.trim_end_matches('\n')
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// An element as it is but for the wrapper that only carries its hover styles to a paragraph.
pub(crate) fn without_hover(element: &Element) -> &Element {
    match element {
        Element::Pointer(inner, spec) if spec.kinds == 0 => inner,
        other => other,
    }
}
