//! VDOM-to-Element conversion and CSS attribute/style resolution.

use std::cell::RefCell;
use std::rc::Rc;

use aura_core::{
    ClickHandler, Element, OverflowMode, ScrollViewProps, Style, TextChangeHandler,
};
use rquickjs::{Ctx, Object, Value};

use crate::bridge::{propagate_text_style, JsEngine};
use crate::qjs::{arr_get, arr_len, get_bool, get_num, get_str, val_to_bool, val_to_f64, val_to_str};

impl JsEngine {
    pub(crate) fn js_to_element<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        val: &Value<'js>,
        engine_rc: &Rc<RefCell<JsEngine>>,
        inherited_style: &Style,
        ancestor_classes: &[String],
        child_idx: usize,
        node_path: &str,
        previous: Option<(&str, &str, bool)>,
    ) -> Element {
        let Some(obj) = val.as_object() else {
            return Element::Fragment(Vec::new());
        };

        let tag = get_str(obj, "type").unwrap_or_default();
        let props = obj
            .get::<_, Value<'js>>("props")
            .ok()
            .and_then(|v| v.into_object());

        if tag == "__text__" {
            let text = props
                .as_ref()
                .and_then(|p| get_str(p, "value"))
                .unwrap_or_default();
            let mut s = Style::default();
            s.color = inherited_style.color;
            s.font_size = inherited_style.font_size;
            s.text_align = inherited_style.text_align;
            return Element::span(s, text);
        }

        let (mut style, next_ancestors) = self.resolve_node_style(
            ctx,
            &tag,
            props.as_ref(),
            inherited_style,
            ancestor_classes,
            child_idx,
            previous,
        );
        let grid_frs = style.grid_cols_fr.clone();
        if tag == "svg" {
            return self.render_svg_element(ctx, obj, props.as_ref(), style);
        }

        let mut children = self.collect_children(
            ctx,
            obj,
            engine_rc,
            &style,
            &next_ancestors,
            &grid_frs,
            node_path,
        );

        let has_before = style.before_style.is_some();
        if let Some(before) = style.before_style.take() {
            let mut pseudo = *before;
            let content = pseudo.generated_content.take().flatten().unwrap_or_default();
            let element = if content.is_empty() {
                Element::div(pseudo, None, Vec::new())
            } else {
                Element::span(pseudo, content)
            };
            children.insert(0, element);
        }
        if tag == "__fragment__" {
            return Element::Fragment(children);
        }
        // Use a wrapping row for block containers whose children all
        // participate in inline layout. Explicit flex containers keep their direction.
        if children.len() > 1
            && matches!(style.display, aura_layout::DisplayMode::Unspecified | aura_layout::DisplayMode::Block)
            && children.iter().all(is_inline_element)
        {
            style.display = aura_layout::DisplayMode::Flex;
            style.flex_direction = aura_layout::FlexDir::Row;
            style.flex_wrap = !style.white_space_nowrap;
            style.justify_content = match style.text_align {
                aura_layout::Align::Center => aura_layout::Justify::Center,
                aura_layout::Align::End => aura_layout::Justify::End,
                _ => style.justify_content,
            };
        }

        let on_click = props.as_ref().and_then(|p| {
            let id = get_num(p, "__onClickId")?;
            let id_usize = id as usize;
            let eng = Rc::clone(engine_rc);
            Some(Rc::new(move || {
                let mut engine = eng.borrow_mut();
                let arg = aura_core::events::current_click_rect()
                    .map(|rect| vec![f64::from(rect.x), f64::from(rect.y), f64::from(rect.width), f64::from(rect.height)]);
                match arg {
                    Some(nums) => engine.invoke_callback_f64_slice(id_usize, &nums),
                    None => engine.invoke_callback_unit(id_usize),
                }
            }) as ClickHandler)
        });

        let text_callback = |name: &str| props.as_ref().and_then(|p| {
            let id = get_num(p, name)?;
            let id_usize = id as usize;
            let eng = Rc::clone(engine_rc);
            Some(Rc::new(move |new_val: String| {
                eng.borrow_mut().invoke_callback_str(id_usize, &new_val);
            }) as TextChangeHandler)
        });
        let on_change = text_callback("__onChangeId");
        let on_key_down = text_callback("__onKeyDownId");

        let background = style.background_image.as_deref()
            .and_then(|src| self.background_image(src, &style));
        let mut element = match tag.as_str() {
            "img" | "Image" => {
                if let Some(src) = props.as_ref().and_then(|p| get_str(p, "src")) {
                    if let Some(el) = self.render_data_uri_image(&src, &style) {
                        return el;
                    }
                }
                Element::div(style, on_click, Vec::new())
            }
            "video" => {
                if let Some(poster) = props.as_ref().and_then(|p| get_str(p, "poster")) {
                    if let Some(el) = self.render_data_uri_image(&poster, &style) {
                        return el;
                    }
                }
                Element::div(style, on_click, children)
            }
            "audio" => {
                let has_controls = props
                    .as_ref()
                    .and_then(|p| get_bool(p, "controls"))
                    .unwrap_or(false);
                if has_controls {
                    Element::button(style.clone(), on_click, vec![Element::span(style, "▶ Audio".to_string())])
                } else {
                    Element::Fragment(Vec::new())
                }
            }
            "iframe" => {
                let srcdoc = props.as_ref().and_then(|p| get_str(p, "srcdoc"));
                let src = props.as_ref().and_then(|p| get_str(p, "src"));
                let mut frame_kids = children;
                if let Some(html) = srcdoc {
                    let text = html.split('<').filter_map(|s| s.split('>').nth(1)).collect::<Vec<_>>().join(" ");
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        frame_kids.push(Element::span(style.clone(), trimmed.to_string()));
                    }
                } else if let Some(url) = src {
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        let rel = url.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
                        if !rel.is_empty() && !rel.contains("..") {
                            if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
                                if let Ok(html) = std::fs::read_to_string(std::path::Path::new(&base).join(rel)) {
                                    let text = html.split('<').filter_map(|s| s.split('>').nth(1)).collect::<Vec<_>>().join(" ");
                                    let trimmed = text.trim();
                                    if !trimmed.is_empty() {
                                        frame_kids.push(Element::span(style.clone(), trimmed.to_string()));
                                    }
                                }
                            }
                        }
                    }
                }
                Element::ScrollView(ScrollViewProps {
                    id: "iframe".to_string(),
                    style,
                    children: frame_kids,
                })
            }
            "ScrollView" => {
                let id = props
                    .as_ref()
                    .and_then(|p| get_str(p, "id"))
                    .unwrap_or_else(|| "scroll-root".to_string());
                Element::ScrollView(ScrollViewProps { id, style, children })
            }
            "TextInput" | "input" => {
                self.build_input_element(ctx, props.as_ref(), style, on_click, on_change, on_key_down, false, node_path, ancestor_classes)
            }
            "textarea" => {
                self.build_input_element(ctx, props.as_ref(), style, on_click, on_change, on_key_down, true, node_path, ancestor_classes)
            }
            "select" => self.build_select_element(obj, props.as_ref(), style, on_change),
            "Pressable" | "button" | "a" => {
                let kids = propagate_text_style(&style, children);
                Element::button(style, on_click, kids)
            }
            "Text" | "span" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "label"
            | "strong" | "b" | "em" | "i" | "small" | "code" | "kbd" => {
                let is_box_span = children.is_empty()
                    && (style.background_color.a > 0.0
                        || style.border_width > 0.0
                        || !matches!(style.width, aura_core::Val::Auto)
                        || !matches!(style.height, aura_core::Val::Auto));
                if has_before || is_box_span {
                    Element::div(style, on_click, children)
                } else {
                    self.build_text_element(&tag, props.as_ref(), style, children, on_click)
                }
            }
            _ => {
                let is_ce = props
                    .as_ref()
                    .and_then(|p| p.get::<_, Value<'js>>("contentEditable").ok())
                    .map(|v| {
                        v.as_bool() == Some(true)
                            || val_to_str(&v).map(|s| s != "false").unwrap_or(false)
                    })
                    .unwrap_or(false);
                if is_ce {
                    return self.build_content_editable_element(
                        ctx,
                        props.as_ref(),
                        style,
                        on_change,
                        node_path,
                    );
                }
                let kids = propagate_text_style(&style, children);
                if style.overflow == OverflowMode::Scroll {
                    let id = props
                        .as_ref()
                        .and_then(|p| get_str(p, "className"))
                        .unwrap_or_else(|| tag.clone());
                    Element::ScrollView(ScrollViewProps { id, style, children: kids })
                } else {
                    Element::div(style, on_click, kids)
                }
            }
        };
        if let Some(background) = background {
            element = Element::Background(Box::new(element), background);
        }
        let on_layout = props.as_ref().and_then(|props| get_num(props, "__onLayoutId"));
        if let Some(id) = on_layout {
            let engine = Rc::clone(engine_rc);
            Element::Measured(Box::new(element), Rc::new(move |layout| {
                let mut engine = engine.borrow_mut();
                let rect = layout.rect;
                let nums: Vec<f64> = [rect.x, rect.y, rect.width, rect.height]
                    .into_iter()
                    .chain(layout.padding)
                    .chain(layout.border)
                    .map(f64::from)
                    .collect();
                engine.dispatch_callback_f64_slice(id as usize, &nums, false);
            }))
        } else {
            element
        }
    }

    fn resolve_node_style<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        tag: &str,
        props: Option<&Object<'js>>,
        inherited_style: &Style,
        ancestor_classes: &[String],
        child_idx: usize,
        previous: Option<(&str, &str, bool)>,
    ) -> (Style, Vec<String>) {
        let mut style = self.default_tag_style(tag, inherited_style.color, inherited_style.font_size);
        style.text_align = inherited_style.text_align;
        let mut next_ancestors = ancestor_classes.to_vec();
        if tag != "__fragment__" {
            next_ancestors.push(format!("<{tag}>"));
        }
        let nth_str = child_idx.to_string();
        if let Some(p) = props {
            let class_name = get_str(p, "className").or_else(|| get_str(p, "class"));
            let is_checked = get_bool(p, "checked").unwrap_or(false);
            let mut dyn_attrs: Vec<(String, String)> = Vec::new();
            if is_checked {
                dyn_attrs.push(("checked".to_string(), "true".to_string()));
            }
            if child_idx > 0 {
                dyn_attrs.push(("nth-child".to_string(), nth_str));
            }
            let attr_keys: Vec<String> = self.stylesheet.used_attr_keys.iter().cloned().collect();
            for ak in &attr_keys {
                if ak == "checked" {
                    continue;
                }
                if let Ok(av) = p.get::<_, Value<'js>>(ak.as_str()) {
                    if let Some(s) = val_to_str(&av) {
                        dyn_attrs.push((ak.clone(), s));
                    } else if av.as_bool() == Some(true) {
                        dyn_attrs.push((ak.clone(), "true".to_string()));
                    } else if let Some(n) = val_to_f64(&av) {
                        dyn_attrs.push((ak.clone(), n.to_string()));
                    }
                }
            }
            let attrs: Vec<(&str, &str)> =
                dyn_attrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            style = self.stylesheet.resolve_with_sibling(
                tag,
                class_name.as_deref(),
                &attrs,
                ancestor_classes,
                previous,
                Some(style),
            );
            if let Some(cn) = class_name {
                for c in cn.split_whitespace() {
                    next_ancestors.push(c.to_string());
                    for (ak, av) in &dyn_attrs {
                        if ak != "nth-child" && ak != "checked" {
                            next_ancestors.push(format!(".{c}[{ak}={av}]"));
                        }
                    }
                }
            }
            for (ak, av) in &dyn_attrs {
                if ak != "nth-child" && ak != "checked" {
                    next_ancestors.push(format!("[{ak}={av}]"));
                }
            }
            if let Ok(style_val) = p.get::<_, Value<'js>>("style") {
                self.apply_js_style(ctx, &mut style, &style_val);
            }
            if get_bool(p, "hidden") == Some(true) {
                style.display = aura_layout::DisplayMode::None;
            }
        }
        (style, next_ancestors)
    }

    fn collect_children<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        obj: &Object<'js>,
        engine_rc: &Rc<RefCell<JsEngine>>,
        inherited_style: &Style,
        next_ancestors: &[String],
        grid_frs: &[f32],
        parent_path: &str,
    ) -> Vec<Element> {
        let children_vals = obj
            .get::<_, Value<'js>>("children")
            .ok()
            .and_then(|v| v.into_object());
        let mut children = Vec::new();
        let Some(arr) = children_vals else {
            return children;
        };
        let len = arr_len(&arr);
        let mut previous: Option<(String, String, bool)> = None;
        for i in 0..len {
            if let Ok(item) = arr_get(&arr, i) {
                let child_path = format!("{parent_path}.{i}");
                let mut child_el = self.js_to_element(
                    ctx,
                    &item,
                    engine_rc,
                    inherited_style,
                    next_ancestors,
                    i + 1,
                    &child_path,
                    previous.as_ref().map(|(tag, classes, checked)| (tag.as_str(), classes.as_str(), *checked)),
                );
                if let Some(node) = item.as_object() {
                    if let Some(tag) = get_str(node, "type").filter(|tag| !tag.starts_with("__")) {
                        let props = node.get::<_, Value<'js>>("props").ok().and_then(|value| value.into_object());
                        let classes = props.as_ref().and_then(|p| get_str(p, "className")
                            .or_else(|| get_str(p, "class"))).unwrap_or_default();
                        let checked = props.and_then(|p| p.get::<_, Value<'js>>("checked").ok())
                            .is_some_and(|value| val_to_bool(&value));
                        previous = Some((tag, classes, checked));
                    }
                }
                if !grid_frs.is_empty() {
                    let fr = grid_frs.get(i % grid_frs.len()).copied().unwrap_or(1.0);
                    match child_el {
                        Element::Div { style: ref mut cs, .. }
                        | Element::Button { style: ref mut cs, .. } => {
                            if matches!(cs.width, aura_core::Val::Auto) && cs.flex_grow == 0.0 {
                                cs.flex_grow = fr;
                                cs.flex_basis = aura_core::Val::Px(0.0);
                                cs.min_width = aura_core::Val::Px(0.0);
                            }
                        }
                        _ => {}
                    }
                }
                children.push(child_el);
            }
        }
        children
    }
}

fn is_inline_element(element: &Element) -> bool {
    match element {
        Element::Div { style, .. } | Element::Button { style, .. } => {
            style.inline && !style.position_absolute
        }
        Element::Span { style, .. } => {
            !style.position_absolute
                && !matches!(
                    style.display,
                    aura_layout::DisplayMode::Block | aura_layout::DisplayMode::None
                )
        }
        Element::Measured(inner, _) | Element::Background(inner, _) => is_inline_element(inner),
        _ => false,
    }
}
