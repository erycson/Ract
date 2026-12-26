//! VDOM-to-Element conversion and CSS attribute/style resolution.

use std::rc::Rc;

use aura_core::{
    ClickHandler, Color, Edges, Element, InlineBox, InlineHover, InlineRun, LayoutHandler, OverflowMode, PointerHandler, PointerSpan, RunBox,
    PointerSpec, RunHover, ScrollViewProps, Style, TextChangeHandler, Val,
};
use rquickjs::{Ctx, Object, Value};
use ract_css::HoverStyles;

use crate::bridge_arena::NONE;

use crate::bridge::{layout_nums, propagate_text_style, Fieldset, RenderState};
use crate::qjs::{arr_get, arr_len, get_bool, get_num, get_str, val_to_bool, val_to_str};

/// Which closure of a node a handler is. It is part of the handler's key, as a node may have one of each.
#[derive(Clone, Copy)]
enum HandlerKind {
    Click,
    Change,
    KeyDown,
    Layout,
    Pointer,
    Hover,
}

/// The key of a node's handler (see `aura_core::Handler`): the same in every render for the same node. The runtime's slot
/// of the node holds its React keys, so a list that reorders keeps the key of each item. A node the app made with DOM calls
/// has no slot and takes its mount id. `node_path` is for a node with neither.
fn handler_key(node: &Object<'_>, node_path: &str, kind: HandlerKind) -> u64 {
    let place = match (get_str(node, "slot"), get_num(node, "__mountId")) {
        (Some(slot), _) => slot,
        (None, Some(mount)) => format!("#{mount}"),
        (None, None) => format!("/{node_path}"),
    };
    // 0 is the key of a handler that has none.
    crate::fnv1a64(format!("{place}\n{}", kind as u8).as_bytes()).max(1)
}

impl RenderState {
    /// `list_number` is the number of a list item among its siblings, which its marker shows, and None for any other node.
    pub(crate) fn js_to_element<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        val: &Value<'js>,
        inherited_style: &Style,
        node_path: &str,
        list_number: Option<u32>,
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
            // React makes no text node for an empty string, so it takes no line box, which would still be 17px tall.
            if text.is_empty() {
                return Element::Fragment(Vec::new());
            }
            let mut s = Style::default();
            s.color = inherited_style.color;
            s.font_size = inherited_style.font_size;
            s.line_height = inherited_style.line_height;
            s.font_weight = inherited_style.font_weight;
            s.letter_spacing = inherited_style.letter_spacing;
            s.text_align = inherited_style.text_align;
            // Marks a text node of a flex or grid box for `join_flex_texts`, which clears it. An element there is blockified,
            // so none has the flag.
            s.inline = is_flex_or_grid(inherited_style.display);
            return Element::span(s, text);
        }

        let idx = if tag == "__fragment__" {
            NONE
        } else {
            self.arena.node(node_path, &tag, props.as_ref(), &self.stylesheet.used_attr_keys)
        };
        let (mut style, hover) = self.resolve_node_style(ctx, &tag, props.as_ref(), inherited_style, idx);
        // The style the hover styles are compared with, for the runs of an inline element.
        let hover_base = (hover.hovered.is_some() || hover.within.is_some() || hover.anchor).then(|| style.clone());
        // shortcut: <sub> and <sup> keep a block box because Style has no baseline shift, and <mark>
        // has no default highlight. <u> and <s> decorate runs inside a paragraph only, since a standalone
        // box paints no text decoration. Upgrade when Style gains vertical-align and box decorations.
        match tag.as_str() {
            "u" => {
                style.inline = true;
                style.text_underline = true;
            }
            "s" => {
                style.inline = true;
                style.text_line_through = true;
            }
            "mark" => style.inline = true,
            _ => {}
        }
        // colspan and rowspan on a cell become its grid spans, which the table layout places by.
        if matches!(tag.as_str(), "td" | "th") {
            if let Some(p) = props.as_ref() {
                if let Some(span) = table_span(p, "colSpan", "colspan") {
                    style.grid_column = Some(aura_layout::GridLine::spanning(span));
                }
                if let Some(span) = table_span(p, "rowSpan", "rowspan") {
                    style.grid_row = Some(aura_layout::GridLine::spanning(span));
                }
            }
        }
        // A col or colgroup spans its columns. Its width attribute sets their width, unless CSS already did.
        if matches!(tag.as_str(), "col" | "colgroup") {
            if let Some(p) = props.as_ref() {
                if let Some(span) = table_span(p, "span", "span") {
                    style.grid_column = Some(aura_layout::GridLine::spanning(span));
                }
                if style.width == Val::Auto {
                    if let Some(width) = table_col_width(p) {
                        style.width = width;
                    }
                }
            }
        }
        // Children of a flex or grid box are blockified (css-display-3): inline, inline-block and
        // inline-flex become block-level items. The inline flag decides wrapping and paragraph
        // eligibility, so it is cleared before this node builds its own children and element.
        // shortcut: ract-css maps inline-block and other unknown display values to DisplayMode::Flex, so they blockify their children as flex boxes, upgrade when DisplayMode has those values.
        // Table rows and row groups blockify their children, but a cell keeps its inline content inline.
        let blockified = matches!(
            inherited_style.display,
            aura_layout::DisplayMode::Flex
                | aura_layout::DisplayMode::Grid
                | aura_layout::DisplayMode::Table
                | aura_layout::DisplayMode::TableRole(
                    aura_layout::TableRole::Row
                        | aura_layout::TableRole::RowGroup
                        | aura_layout::TableRole::HeaderGroup
                        | aura_layout::TableRole::FooterGroup
                )
        );
        if blockified {
            style.inline = false;
            if tag == "__fragment__" {
                // A fragment has no box, so its children are blockified by the box that holds it.
                style.display = aura_layout::DisplayMode::Flex;
            }
        }
        let grid_frs = style.grid_cols_fr.clone();
        if tag == "svg" {
            return self.render_svg_element(ctx, obj, props.as_ref(), style);
        }

        let own_disabled = props
            .as_ref()
            .and_then(|p| p.get::<_, Value<'js>>("disabled").ok())
            .is_some_and(|value| val_to_bool(&value));
        let around = self.fieldset;
        let is_control = matches!(tag.as_str(), "button" | "input" | "select" | "textarea" | "Pressable" | "TextInput");
        let disabled = is_control && (own_disabled || around.disabled);
        // A fragment has no element, so its children are the fieldset's own.
        if tag != "__fragment__" {
            self.fieldset = match around.legend {
                _ if tag == "fieldset" && own_disabled => Fieldset { disabled: true, legend: Some(around.disabled) },
                Some(outer) if tag == "legend" => Fieldset { disabled: outer, legend: None },
                _ => Fieldset { disabled: around.disabled, legend: None },
            };
        }

        let mut children = self.collect_children(
            ctx,
            obj,
            &style,
            &grid_frs,
            node_path,
        );
        if tag != "__fragment__" {
            self.fieldset = Fieldset { legend: around.legend.filter(|_| tag != "legend"), ..around };
            // A fragment has no box: its children are laid out as this box's own, and an empty one, such as an empty string,
            // is nothing between the texts around it. Their paths, and so their state and handlers, are given already.
            children = flatten_fragments(children);
            if is_flex_or_grid(style.display) {
                children = join_flex_texts(children);
            }
        }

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
        let is_ce = props
            .as_ref()
            .and_then(|p| p.get::<_, Value<'js>>("contentEditable").ok())
            .map(|v| {
                v.as_bool() == Some(true)
                    || val_to_str(&v).map(|s| s != "false").unwrap_or(false)
            })
            .unwrap_or(false);
        // The marker comes before any ::before content, as a browser's ::marker does. An inside marker is the item's
        // first run. An outside one is out of the flow, so the item's content becomes one text box beside it.
        if let Some((text, marker)) = list_marker(&tag, &style, list_number) {
            if style.list_inside {
                children.insert(0, Element::span(marker, text));
            } else {
                let body = item_text(&style, std::mem::take(&mut children), is_ce);
                children = vec![outside_marker(text, marker), body];
            }
        }
        let on_click = props.as_ref().and_then(|p| {
            if disabled {
                return Some(ClickHandler::inert());
            }
            let id = get_num(p, "__onClickId")?;
            let id_usize = id as usize;
            let eng = self.engine.clone();
            Some(ClickHandler::new(move || {
                let Some(eng) = eng.upgrade() else { return };
                let mut engine = eng.borrow_mut();
                let arg = aura_core::events::current_click_rect()
                    .map(|rect| vec![f64::from(rect.x), f64::from(rect.y), f64::from(rect.width), f64::from(rect.height)]);
                match arg {
                    Some(nums) => engine.invoke_callback_f64_slice(id_usize, &nums),
                    None => engine.invoke_callback_unit(id_usize),
                }
            }).with_key(handler_key(obj, node_path, HandlerKind::Click)))
        });
        // Block containers whose children are all text-only inline content lay out as one paragraph.
        let paragraph = if !children.is_empty()
            && is_block_container(style.display)
            && paragraph_allowed(&tag, &style, is_ce)
        {
            paragraph_runs(&style, &children)
        } else {
            None
        };
        // An `Element::Paragraph` has no `:hover` state, so a box with one stays a box around its paragraph.
        let wrapped = paragraph.is_some() && !style.inline && (hover.hovered.is_some() || hover.within.is_some() || hover.anchor);
        let paragraph = paragraph.filter(|_| !wrapped);
        // Inline children beside a block child form anonymous paragraphs, so the block ends the text before it.
        if paragraph.is_none()
            && is_block_container(style.display)
            && paragraph_allowed(&tag, &style, is_ce)
            && (wrapped || has_block_child(&children))
        {
            children = group_inline_children(&style, children, &on_click, false);
        }
        // Use a wrapping row for block containers whose children all
        // participate in inline layout. Explicit flex containers keep their direction.
        // shortcut: atom children (img, button, inputs, boxed or hovered inline elements) keep this atomic row, upgrade when paragraph runs can hold atoms.
        // A `display: none` child has no box, so it has no say in the direction of the others.
        if paragraph.is_none()
            && children.iter().filter(|child| !is_gone(child)).count() > 1
            && is_block_container(style.display)
            && children.iter().filter(|child| !is_gone(child)).all(is_inline_element)
        {
            // A table cell keeps its role, and its flex row comes from flex_direction alone.
            if matches!(style.display, aura_layout::DisplayMode::Unspecified | aura_layout::DisplayMode::Block) {
                style.display = aura_layout::DisplayMode::Flex;
                style.inline_row = style.inline;
            }
            style.flex_direction = aura_layout::FlexDir::Row;
            style.flex_wrap = !style.white_space_nowrap;
            style.justify_content = match style.text_align {
                aura_layout::Align::Center => aura_layout::Justify::Center,
                aura_layout::Align::End => aura_layout::Justify::End,
                _ => style.justify_content,
            };
        }

        let text_callback = |name: &str, kind| props.as_ref().filter(|_| !disabled).and_then(|p| {
            let id = get_num(p, name)?;
            let id_usize = id as usize;
            let eng = self.engine.clone();
            Some(TextChangeHandler::new(move |new_val| {
                if let Some(eng) = eng.upgrade() {
                    eng.borrow_mut().invoke_callback_str(id_usize, &new_val);
                }
            }).with_key(handler_key(obj, node_path, kind)))
        });
        let on_change = text_callback("__onChangeId", HandlerKind::Change);
        let on_key_down = text_callback("__onKeyDownId", HandlerKind::KeyDown);

        // The element's mount id, which the loader uses to retry a failed CSS background when the element remounts.
        let mount = get_num(obj, "__mountId").map_or(0, |id| id as u32);
        let background = style.background_image.as_deref()
            .and_then(|src| self.background_image(ctx, src, &style, mount));
        let mut element = match paragraph {
            Some(runs) => Element::Paragraph { style, runs, on_click },
            None => match tag.as_str() {
                // The arm's value, not an early return, so background and layout wrapping still apply.
                "img" | "Image" => {
                    let image = props.as_ref().and_then(|p| get_str(p, "src"))
                        .and_then(|src| self.image_element(ctx, &src, &style, on_click.clone(), mount));
                    image.unwrap_or_else(|| Element::div(style, on_click, Vec::new()))
                }
                "video" => {
                    let poster = props.as_ref().and_then(|p| get_str(p, "poster"))
                        .and_then(|src| self.image_element(ctx, &src, &style, on_click.clone(), mount));
                    poster.unwrap_or_else(|| Element::div(style, on_click, children))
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
                    let id = self.unique_scroll_id(id);
                    Element::ScrollView(ScrollViewProps { id, style, children })
                }
                "TextInput" | "input" => {
                    self.build_input_element(ctx, props.as_ref(), style, on_click, on_change, on_key_down, false, disabled, node_path, idx)
                }
                "textarea" => {
                    self.build_input_element(ctx, props.as_ref(), style, on_click, on_change, on_key_down, true, disabled, node_path, idx)
                }
                "select" => self.build_select_element(obj, props.as_ref(), style, on_change, disabled),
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
                        let id = self.unique_scroll_id(id);
                        Element::ScrollView(ScrollViewProps { id, style, children: kids })
                    } else {
                        Element::div(style, on_click, kids)
                    }
                }
            },
        };
        // The hover style is the cascade with the element's own hover state forced on, from the pre-cascade base so
        // inherit and currentColor resolve as they do normally. Only Div and Button carry it. The inline flag is read
        // here, after the adjustments above: an inline box that joins a paragraph takes none, because its runs carry the
        // hover styles instead, by way of the pointer wrapper below. A blockified flex child, and an inline element that
        // is a box of its own (a margin, an image inside), keep their hover style.
        // shortcut: the hover styles are cut from the cascade alone, so layout-only adjustments (grid fill, spans) are absent from them; paint reads only paint fields from them, upgrade when paint reads layout fields.
        let inline = match &element {
            Element::Span { style, .. } | Element::Div { style, .. } | Element::Button { style, .. } => {
                style.inline && style.display != aura_layout::DisplayMode::None
            }
            _ => false,
        };
        // Paint reads more of a hovered box than an inline box has, such as a transform, so one with that is no part of a text.
        let boxed = match &element {
            Element::Span { style, .. } | Element::Div { style, .. } | Element::Button { style, .. } => is_boxed(style),
            _ => false,
        };
        let fits = |variant: &Option<Style>| variant.as_ref().is_none_or(|variant| {
            is_plain_inline(&Style {
                display: aura_layout::DisplayMode::Unspecified,
                opacity: 1.0,
                box_shadow: None,
                additional_shadows: Vec::new(),
                ..variant.clone()
            })
        });
        let joins_runs = inline && in_paragraph(&element) && (!boxed || (fits(&hover.hovered) && fits(&hover.within)));
        let mut run_hover = hover_base.filter(|_| joins_runs).map(|base| {
            Rc::new(InlineHover { base, hovered: hover.hovered.clone(), within: hover.within.clone() })
        });
        // One with a box of its own keeps its hover style too, for when no paragraph takes it.
        let keeps_hover = !joins_runs || boxed;
        // A lone text with box styles is a bare Span, which has no hover state, so it gets a box that has.
        if keeps_hover && inline && (hover.hovered.is_some() || hover.within.is_some()) {
            if let Element::Span { style, text } = element {
                let text = Element::span(Style { text_underline: style.text_underline, text_line_through: style.text_line_through, text_uppercase: style.text_uppercase, ..text_box(&style) }, text);
                element = Element::div(style, None, vec![text]);
            }
        }
        match &mut element {
            Element::Div { style, children, .. } | Element::Button { style, children, .. } => paragraph_hovered(style, children),
            Element::ScrollView(view) => paragraph_hovered(&view.style, &mut view.children),
            _ => {}
        }
        if let Element::Div { hover_style: slot, ancestor_hover_style: within_slot, hover_anchor: anchor_slot, .. }
        | Element::Button { hover_style: slot, ancestor_hover_style: within_slot, hover_anchor: anchor_slot, .. } = &mut element
        {
            *slot = hover.hovered.filter(|_| keeps_hover);
            *within_slot = hover.within.filter(|_| keeps_hover);
            *anchor_slot = keeps_hover && hover.anchor;
        }
        if let Some(background) = background {
            element = Element::Background(Box::new(element), background);
        }
        let on_layout = props.as_ref().and_then(|props| get_num(props, "__onLayoutId"));
        let mut element = if let Some(id) = on_layout {
            let engine = self.engine.clone();
            let sink = Rc::clone(&self.bounds_sink);
            let handler = LayoutHandler::new(move |layout| {
                let nums = layout_nums(&layout);
                // During a synchronous layout the box is kept for the caller, which delivers it without a borrow.
                if let Some(batch) = sink.borrow_mut().as_mut() {
                    batch.push((id as usize, nums));
                    return;
                }
                if let Some(eng) = engine.upgrade() {
                    eng.borrow_mut().dispatch_callback_f64_slice(id as usize, &nums, false);
                }
            });
            Element::Measured(Box::new(element), handler.with_key(handler_key(obj, node_path, HandlerKind::Layout)))
        } else {
            element
        };
        // A host with a pointer callback hears the pointer. Its key is stable across frames; `kinds` is the mask of kinds the
        // render asked for. The callback runs without a redraw flag, so the handler reports only a state change it made.
        let pointer = props.as_ref().and_then(|props| {
            let id = get_num(props, "__onPointerId")?;
            let key = get_num(props, "__pointerKey")?;
            let kinds = get_num(props, "__pointerKinds")? as u8;
            Some((id, key, kinds))
        });
        if let Some((id, key, kinds)) = pointer.filter(|(_, _, kinds)| *kinds != 0) {
            let engine = self.engine.clone();
            let handler = PointerHandler::new(move |kind, x, y, target| {
                let Some(eng) = engine.upgrade() else { return false };
                let nums = [f64::from(kind as u8), f64::from(x), f64::from(y), target as f64];
                let mut eng = eng.borrow_mut();
                eng.dispatch_callback_f64_slice(id as usize, &nums, false);
                eng.is_dirty()
            });
            let handler = handler.with_key(handler_key(obj, node_path, HandlerKind::Pointer));
            element = Element::Pointer(Box::new(element), PointerSpec { key: key as u64, kinds, handler, hover: run_hover.take() });
        }
        // A wrapper that hears nothing: it only takes the hover styles to the paragraph the element joins.
        if let Some(hover) = run_hover {
            let handler = PointerHandler::new(|_, _, _, _| false);
            let key = handler_key(obj, node_path, HandlerKind::Hover);
            element = Element::Pointer(Box::new(element), PointerSpec { key, kinds: 0, handler, hover: Some(hover) });
        }
        if let Some(key) = props.as_ref().and_then(|props| get_num(props, "__scrollKey")) {
            element = Element::Anchor(Box::new(element), key as u64);
        }
        element
    }

    /// A scroll view's offset is kept by its id, so a second view with the same class gets an id of its own, by its
    /// place among them: scrolling one leaves the other where it is.
    fn unique_scroll_id(&mut self, id: String) -> String {
        let seen = self.scroll_ids.entry(id.clone()).or_insert(0);
        *seen += 1;
        if *seen == 1 { id } else { format!("{id}\u{1f}{seen}") }
    }

    fn resolve_node_style<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        tag: &str,
        props: Option<&Object<'js>>,
        inherited_style: &Style,
        idx: u32,
    ) -> (Style, HoverStyles) {
        let mut style = self.default_tag_style(tag, inherited_style.color, inherited_style.font_size);
        // font-weight is inherited, so a box starts at its parent's weight; a tag with its own weight (th) or a rule sets another.
        style.font_weight = inherited_style.font_weight;
        style.text_align = inherited_style.text_align;
        // letter-spacing is inherited too: body sets it once and every label under it spaces the same.
        style.letter_spacing = inherited_style.letter_spacing;
        // line-height is inherited too, so a box's text keeps its ancestor's leading. A form control sets its own font
        // in the browser's user-agent sheet, which resets the leading, so it keeps the default.
        // shortcut: line-height is stored as a ratio, so a px value passes on as its ratio, not as px, and a child with
        // another font size gets a different px leading. Upgrade when Style keeps line-height in px.
        if !matches!(tag, "button" | "input" | "select" | "textarea") {
            style.line_height = inherited_style.line_height;
        }
        // list-style-type is inherited, so a list item takes its list's marker unless its own rules set one.
        style.list_style = inherited_style.list_style;
        style.list_inside = inherited_style.list_inside;
        // The browser's display roles for table parts. Author CSS overrides them in the cascade below.
        let table_display = match tag {
            "table" => Some(aura_layout::DisplayMode::Table),
            "tr" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::Row)),
            "thead" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::HeaderGroup)),
            "tbody" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::RowGroup)),
            "tfoot" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::FooterGroup)),
            "td" | "th" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::Cell)),
            "caption" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::Caption)),
            "col" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::Column)),
            "colgroup" => Some(aura_layout::DisplayMode::TableRole(aura_layout::TableRole::ColumnGroup)),
            _ => None,
        };
        if let Some(display) = table_display {
            style.display = display;
        }
        // Row groups centre their rows' cells. A row and its cells inherit that unless they set their own vertical-align.
        if matches!(tag, "thead" | "tbody" | "tfoot") {
            style.vertical_align = Some(aura_layout::Align::Center);
        }
        // Header cells are bold and centred.
        if tag == "th" {
            style.font_weight = 700;
            style.text_align = aura_layout::Align::Center;
        }
        // A fragment has no node of its own, so only elements take part in the cascade.
        if idx == NONE {
            return (style, HoverStyles::default());
        }
        // The hover styles force the element's ancestors as a hovered ancestor does, so `.group:hover .x` restyles `.x`.
        // shortcut: a sibling hover (`.a:hover + .b`) is not forced, because paint carries hover down the tree only; upgrade by forcing previous siblings too.
        let base = style.clone();
        let mut hover = self.stylesheet.resolve_hover(&self.arena.element(idx), &base);
        let inline = props.and_then(|p| p.get::<_, Value<'js>>("style").ok());
        // An inline font-size is the element's final size, so the cascade resolves its em margins against it, as a
        // browser does (Actual's h1: 0.67em of 40px, not of the 26px the user-agent sheet gives it). The size is read
        // from a probe of the inline style over `base`, where an em size also resolves.
        // shortcut: an inline size equal to the inherited one is not told apart from no inline size, so the sheet's size
        // stands for the margins there; upgrade by reading whether the inline style sets font-size.
        let inline_font = inline.as_ref().and_then(|style_val| {
            let mut probe = base.clone();
            self.apply_js_style(ctx, &mut probe, style_val);
            (probe.font_size != base.font_size).then_some(probe.font_size)
        });
        // shortcut: the hover and ancestor-hover styles keep the sheet's size, so a px leading or font size in them resolves
        // against it. Layout reads the normal style's margins only, so the gap is in paint; upgrade by passing `inline_font` to resolve_hover.
        style = self.stylesheet.resolve_element_sized(&self.arena.element(idx), base, inline_font);
        if let Some(style_val) = inline.as_ref() {
            // An inline flex display with no direction is a row, as in the sheet, unless a rule names a direction.
            let row = self.implies_row(style_val);
            let named = row && self.stylesheet.sets_flex_direction(&self.arena.element(idx));
            let sheet_dir = style.flex_direction;
            let targets = [Some(&mut style), hover.hovered.as_mut(), hover.within.as_mut()];
            for target in targets.into_iter().flatten() {
                let prior = target.flex_direction;
                self.apply_js_style(ctx, target, style_val);
                // A state whose own direction differs from the normal one got it from a `:hover` rule.
                if row {
                    target.flex_direction = if named || prior != sheet_dir { prior } else { aura_layout::FlexDir::Row };
                }
            }
        }
        if props.is_some_and(|p| get_bool(p, "hidden") == Some(true)) {
            style.display = aura_layout::DisplayMode::None;
        }
        (style, hover)
    }

    fn collect_children<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        obj: &Object<'js>,
        inherited_style: &Style,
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
        // An ordered list numbers its items from its `start`, and a list item's `value` sets its own number.
        let mut next_number = props_of(obj).and_then(|p| get_num(&p, "start")).map_or(1, |n| n as u32);
        for i in 0..len {
            if let Ok(item) = arr_get(&arr, i) {
                let child_path = format!("{parent_path}.{i}");
                let number = (element_type(&item) == "li").then(|| {
                    let value = item.as_object().and_then(props_of).and_then(|p| get_num(&p, "value"));
                    let n = value.map_or(next_number, |v| v as u32);
                    next_number = n + 1;
                    n
                });
                let mut child_el = self.js_to_element(ctx, &item, inherited_style, &child_path, number);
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

/// The `props` object of a vdom node.
fn props_of<'js>(node: &Object<'js>) -> Option<Object<'js>> {
    node.get::<_, Value<'js>>("props").ok()?.into_object()
}

/// The `type` of a vdom node, or empty for a value that is not one.
fn element_type(value: &Value<'_>) -> String {
    value.as_object().and_then(|node| get_str(node, "type")).unwrap_or_default()
}

/// The marker of a list item: its text and the style it is drawn in, a bullet or a number. None for any element but a
/// list item, for an item whose list style is none, and for an item with its own display, which browsers draw without one.
fn list_marker(tag: &str, style: &Style, number: Option<u32>) -> Option<(String, Style)> {
    if tag != "li" || style.display != aura_layout::DisplayMode::Unspecified {
        return None;
    }
    let text = match style.list_style.unwrap_or(aura_layout::ListStyle::Disc) {
        aura_layout::ListStyle::None => return None,
        aura_layout::ListStyle::Disc => "• ".to_string(),
        aura_layout::ListStyle::Circle => "◦ ".to_string(),
        aura_layout::ListStyle::Square => "▪ ".to_string(),
        aura_layout::ListStyle::Decimal => format!("{}. ", number.unwrap_or(1)),
    };
    let marker = Style {
        color: style.color,
        font_size: style.font_size,
        line_height: style.line_height,
        ..Style::default()
    };
    Some((text, marker))
}

/// An outside marker: a box beside its item, out of the flow. It sits level with the item's top, and its right edge
/// meets the item's left edge, so the item's text starts at that edge on every line.
fn outside_marker(text: String, marker: Style) -> Element {
    let inset = aura_layout::Edges {
        top: aura_layout::Val::Px(0.0),
        right: aura_layout::Val::Percent(100.0),
        ..aura_layout::Edges::all(aura_layout::Val::Auto)
    };
    // The marker's trailing space is the gap a browser leaves before the text; text runs drop trailing spaces, so it
    // becomes padding of about one space's width.
    let padding = aura_layout::Edges { right: aura_layout::Val::Px(marker.font_size * 0.3), ..aura_layout::Edges::default() };
    let hanging = Style { position_absolute: true, inset, padding, ..marker.clone() };
    Element::div(hanging, None, vec![Element::span(marker, text.trim_end().to_string())])
}

/// The text of a list item whose marker hangs outside it: its children laid out the way the item lays them out with no
/// marker, as one box that starts at the item's edge.
fn item_text(item: &Style, children: Vec<Element>, is_ce: bool) -> Element {
    let text = text_box(item);
    if paragraph_allowed("li", item, is_ce) {
        if let Some(runs) = paragraph_runs(&text, &children) {
            return Element::Paragraph { style: text, runs, on_click: None };
        }
    }
    if paragraph_allowed("li", item, is_ce) && has_block_child(&children) {
        return Element::div(text.clone(), None, group_inline_children(&text, children, &None, true));
    }
    if children.len() > 1 && children.iter().all(is_inline_element) {
        // The wrapping row that a block of inline children lays out as.
        let justify_content = match item.text_align {
            aura_layout::Align::Center => aura_layout::Justify::Center,
            aura_layout::Align::End => aura_layout::Justify::End,
            _ => Style::default().justify_content,
        };
        let row = Style {
            display: aura_layout::DisplayMode::Flex,
            flex_direction: aura_layout::FlexDir::Row,
            flex_wrap: !item.white_space_nowrap,
            justify_content,
            ..text
        };
        return Element::div(row, None, children);
    }
    Element::div(text, None, children)
}

/// The box of a run of text laid out beside `item`: its text properties, and no box of its own.
fn text_box(item: &Style) -> Style {
    Style {
        color: item.color,
        font_size: item.font_size,
        font_weight: item.font_weight,
        font_italic: item.font_italic,
        line_height: item.line_height,
        letter_spacing: item.letter_spacing,
        text_align: item.text_align,
        white_space_nowrap: item.white_space_nowrap,
        ..Style::default()
    }
}

fn is_flex_or_grid(display: aura_layout::DisplayMode) -> bool {
    matches!(display, aura_layout::DisplayMode::Flex | aura_layout::DisplayMode::Grid)
}

/// The text nodes that follow one another in a flex or grid box are one anonymous item, as in a browser. An element
/// between them ends it, unless it is `display: none`.
fn join_flex_texts(children: Vec<Element>) -> Vec<Element> {
    let mut out: Vec<Element> = Vec::new();
    let mut open = None;
    for child in children {
        match child {
            Element::Span { mut style, text } if style.inline => match open.and_then(|i: usize| out.get_mut(i)) {
                Some(Element::Span { text: first, .. }) => first.push_str(&text),
                _ => {
                    style.inline = false;
                    open = Some(out.len());
                    out.push(Element::Span { style, text });
                }
            },
            other => {
                if !is_gone(&other) {
                    open = None;
                }
                out.push(other);
            }
        }
    }
    out
}

/// Boxes whose children are inline content: blocks, and table cells and captions.
fn is_block_container(display: aura_layout::DisplayMode) -> bool {
    matches!(
        display,
        aura_layout::DisplayMode::Unspecified
            | aura_layout::DisplayMode::Block
            | aura_layout::DisplayMode::TableRole(aura_layout::TableRole::Cell | aura_layout::TableRole::Caption)
    )
}

/// A colspan or rowspan attribute: React's camelCase prop, or the lowercase HTML name. Less than 1 is no span.
fn table_span(props: &Object<'_>, camel: &str, lower: &str) -> Option<u16> {
    let n = get_num(props, camel)
        .or_else(|| get_str(props, lower).and_then(|s| s.trim().parse::<f64>().ok()))?;
    (n >= 1.0).then(|| n.min(f64::from(u16::MAX)) as u16)
}

/// A col's width attribute: a number of pixels, or a percentage.
fn table_col_width(props: &Object<'_>) -> Option<Val> {
    if let Some(px) = get_num(props, "width") {
        return Some(Val::Px(px as f32));
    }
    let text = get_str(props, "width")?;
    let text = text.trim();
    match text.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f32>().ok().map(Val::Percent),
        None => text.parse::<f32>().ok().map(Val::Px),
    }
}

/// Whether an element can be part of the text of a paragraph.
fn in_paragraph(element: &Element) -> bool {
    collect_runs(element, &InlineCtx::default(), &mut Vec::new())
}

/// Whether an element, or one inside it, hands `:hover` styles to the runs of a paragraph.
fn has_run_hover(element: &Element) -> bool {
    match element {
        Element::Pointer(inner, spec) => spec.hover.is_some() || has_run_hover(inner),
        Element::Measured(inner, _) | Element::Anchor(inner, _) => has_run_hover(inner),
        Element::Div { children, .. } | Element::Button { children, .. } | Element::Fragment(children) => children.iter().any(has_run_hover),
        _ => false,
    }
}

/// Only a paragraph paints the `:hover` styles of an inline element. In a box that is not one, because an image or an
/// input is beside the text or the box cannot be a paragraph, each such element becomes a paragraph of its own.
fn paragraph_hovered(style: &Style, children: &mut [Element]) {
    // An inline box that is all text joins the paragraph above it, so it stays as it is. An ellipsis needs a Span.
    if style.text_overflow_ellipsis || (style.inline && children.iter().all(in_paragraph)) {
        return;
    }
    hover_children(style, children);
}

fn hover_children(style: &Style, children: &mut [Element]) {
    for child in children {
        if !has_run_hover(child) {
            continue;
        }
        // An element with a box keeps its hover style, and what is inside it is as in any box.
        if let Some((style, inside)) = own_box(child) {
            hover_children(style, inside);
            continue;
        }
        match inline_runs(style, std::slice::from_ref(child)) {
            Some(runs) => *child = Element::Paragraph { style: text_box(style), runs, on_click: None },
            None => {
                if let Element::Fragment(items) = child {
                    paragraph_hovered(style, items);
                }
            }
        }
    }
}

/// The style and the children of an inline element that has a box with the pointer on it or not.
fn own_box(element: &mut Element) -> Option<(&Style, &mut [Element])> {
    match element {
        Element::Pointer(inner, _) | Element::Measured(inner, _) | Element::Anchor(inner, _) => own_box(inner),
        Element::Div { style, children, .. } | Element::Button { style, children, .. } if style.inline && is_boxed(style) => {
            Some((style, children))
        }
        _ => None,
    }
}

/// Block containers that lay their text-only content out as one paragraph.
fn paragraph_allowed(tag: &str, style: &Style, is_ce: bool) -> bool {
    // shortcut: containers with transforms, clipping, opacity or an ::after box keep the atomic row, upgrade when Paragraph paints them.
    // shortcut: <a> stays a Button for its hover and click handling, <pre> keeps whitespace Style cannot carry, upgrade with both.
    !is_ce
        && !style.inline
        && !style.position_absolute
        && style.overflow == OverflowMode::Visible
        && style.opacity >= 1.0
        && style.z_index == 0
        && style.after_box.is_none()
        && !matches!(
            tag,
            "a" | "pre" | "img" | "Image" | "video" | "audio" | "iframe" | "ScrollView" | "TextInput"
                | "input" | "textarea" | "select" | "Pressable" | "button" | "svg"
        )
}

/// The runs of a block whose children are all text-only inline content. None when an atom is present,
/// or when the block holds a single text node, which keeps the existing single-text path.
fn paragraph_runs(style: &Style, children: &[Element]) -> Option<Vec<InlineRun>> {
    let runs = inline_runs(style, children)?;
    // Text around a link stays one paragraph even when the link has no handler and its runs merge, and the links
    // of an inline wrapper such as a span count as the block's own.
    let leaves = inline_leaves(children);
    let linked = leaves.len() > 1 && leaves.iter().any(|leaf| matches!(leaf, Element::Button { .. }));
    // A run with a `:hover` state or an inline box needs a paragraph to paint it.
    let painted = |run: &InlineRun| run.hover.is_some() || run.inline_boxes().next().is_some();
    (runs.len() > 1 || linked || runs.iter().any(painted)).then_some(runs)
}

/// The runs of `children` in a block of `style`. None when an atom is present or there is no text.
fn inline_runs(style: &Style, children: &[Element]) -> Option<Vec<InlineRun>> {
    // A block's own background paints its box, so its runs start without one.
    let ctx = InlineCtx {
        style: Style { background_color: Color::TRANSPARENT, ..style.clone() },
        ..InlineCtx::default()
    };
    let mut runs = Vec::new();
    let text_only = children.iter().all(|child| collect_runs(child, &ctx, &mut runs));
    (text_only && !runs.is_empty()).then_some(runs)
}

/// Whether a block's children include a block box, looking through fragments and measured wrappers. Atoms such as
/// inputs and buttons are inline-level, as in a browser, so they do not count.
fn has_block_child(children: &[Element]) -> bool {
    children.iter().any(|child| match child {
        Element::Fragment(items) => has_block_child(items),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => has_block_child(std::slice::from_ref(&**inner)),
        Element::Div { style, .. } => !style.inline && style.display != aura_layout::DisplayMode::None,
        Element::Paragraph { .. } => true,
        Element::Span { style, .. } => matches!(style.display, aura_layout::DisplayMode::Block),
        _ => false,
    })
}

/// Groups a block's inline children into anonymous paragraphs, so a block child ends the text before it, as a browser
/// lays out text beside a block. Fragments have no box, so they are looked through. With `keep_boxes`, a group with an
/// element that `needs_box` finds is left as it is.
fn group_inline_children(style: &Style, children: Vec<Element>, on_click: &Option<ClickHandler>, keep_boxes: bool) -> Vec<Element> {
    let ctx = InlineCtx { style: style.clone(), ..InlineCtx::default() };
    let mut out = Vec::new();
    let mut group = Vec::new();
    for child in flatten_fragments(children) {
        if collect_runs(&child, &ctx, &mut Vec::new()) {
            group.push(child);
        } else {
            push_inline_group(style, on_click, keep_boxes, std::mem::take(&mut group), &mut out);
            out.push(child);
        }
    }
    push_inline_group(style, on_click, keep_boxes, group, &mut out);
    out
}

/// One group of inline children as a paragraph that takes the block's click handler, or as its children when they
/// need no paragraph to make a line.
fn push_inline_group(style: &Style, on_click: &Option<ClickHandler>, keep_boxes: bool, group: Vec<Element>, out: &mut Vec<Element>) {
    // Several texts are one line even when they merge into one run, as `a {x}` does, so as not to stack beside the block.
    let several = group.iter().filter(|child| inline_runs(style, std::slice::from_ref(*child)).is_some()).count() > 1;
    // shortcut: a measured element with no text has a box only outside a paragraph, so a group with one still stacks when its runs merge, and always in a list item, upgrade when a run can be of no text.
    let boxed = group.iter().any(needs_box);
    let runs = match (boxed, several) {
        (true, _) if keep_boxes => None,
        (false, true) => inline_runs(style, &group),
        _ => paragraph_runs(style, &group),
    };
    match runs {
        Some(runs) => out.push(Element::Paragraph { style: text_box(style), runs, on_click: on_click.clone() }),
        None => out.extend(group),
    }
}

/// Whether an element, or one inside it, is measured or scrolled to and has no text for a run to carry that.
fn needs_box(element: &Element) -> bool {
    match element {
        Element::Measured(inner, _) | Element::Anchor(inner, _) => {
            inline_runs(&Style::default(), std::slice::from_ref(&**inner)).is_none_or(|runs| runs.iter().all(|run| run.text.trim().is_empty()))
                || needs_box(inner)
        }
        Element::Pointer(inner, _) => needs_box(inner),
        Element::Div { children, .. } | Element::Button { children, .. } | Element::Fragment(children) => children.iter().any(needs_box),
        _ => false,
    }
}

fn flatten_fragments(children: Vec<Element>) -> Vec<Element> {
    children
        .into_iter()
        .flat_map(|child| match child {
            Element::Fragment(items) => flatten_fragments(items),
            other => vec![other],
        })
        .collect()
}

/// The inline leaves of a block's children, with fragments and inline wrappers expanded: neither has a
/// box of its own, so their children are the block's. A measured element is its inner leaf.
fn inline_leaves(children: &[Element]) -> Vec<&Element> {
    let mut out = Vec::new();
    for child in children {
        match child {
            Element::Fragment(items) => out.extend(inline_leaves(items)),
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => out.extend(inline_leaves(std::slice::from_ref(&**inner))),
            Element::Div { style, children: inner, .. } if style.inline => out.extend(inline_leaves(inner)),
            other => out.push(other),
        }
    }
    out
}

/// Text and click handler inherited from the nearest inline ancestor, and the pointer handlers of all of them.
#[derive(Clone, Default)]
struct InlineCtx {
    style: Style,
    on_click: Option<ClickHandler>,
    /// Outermost first.
    pointer: Vec<PointerSpec>,
    hover: Vec<HoverLink>,
    /// The ones around that are measured or scrolled to, or have a box, outermost first.
    boxes: Vec<RunBox>,
    /// The `:hover` styles of the wrapper right around, whose element is next.
    own_hover: Option<Rc<InlineHover>>,
    /// How many of `boxes` are of the element that is next.
    own_boxes: usize,
}

/// The `:hover` styles of an inline element around a run. In a list of them, the outermost is first.
#[derive(Clone)]
struct HoverLink {
    key: u64,
    hover: Rc<InlineHover>,
    /// Whether the element has a box, which paints its background.
    boxed: bool,
}

impl InlineCtx {
    /// The context inside an inline element, and whether the element has a box there. `at` is the number of runs before it.
    fn enter(&self, style: &Style, on_click: &Option<ClickHandler>, children: &[Element], at: usize) -> (InlineCtx, bool) {
        let mut inner = InlineCtx {
            style: inherit_text(style, &self.style),
            on_click: on_click.clone().or_else(|| self.on_click.clone()),
            own_hover: None,
            own_boxes: 0,
            ..self.clone()
        };
        let own = self.own_hover.as_deref();
        let mut looks = [Some(style), own.and_then(|own| own.hovered.as_ref()), own.and_then(|own| own.within.as_ref())].into_iter().flatten();
        // A background goes behind the boxes inside it, with their padding.
        let boxed = looks.clone().any(is_boxed) || (looks.any(|look| look.background_color.a > 0.01) && children.iter().any(holds_box));
        if boxed {
            if let Some(link) = inner.hover.last_mut().filter(|_| own.is_some()) {
                link.boxed = true;
            }
            // The element is alone in having a box from this run on, this deep: a box with no text is not of a paragraph.
            let key = (at as u64) << 32 | self.boxes.len() as u64;
            inner.boxes.push(RunBox::Box(Rc::new(InlineBox {
                key,
                style: box_style(&inner.style, style),
                hover: box_hover(&inner.style, style, own, &inner.hover),
                on_click: inner.on_click.clone(),
                pointer: inner.pointer.clone(),
                own: self.own_boxes,
            })));
            inner.style = Style {
                padding: Edges::default(),
                background_color: Color::TRANSPARENT,
                border_radius: 0.0,
                border_width: 0.0,
                border_widths: [0.0; 4],
                border_color: Color::TRANSPARENT,
                border_side_colors: [None; 4],
                inset_ring: 0.0,
                ..inner.style
            };
        }
        (inner, boxed)
    }
}

/// Whether an inline element of this style has a box around its text: padding, a border, or a background with round corners.
pub(crate) fn is_boxed(style: &Style) -> bool {
    let (padding, border) = aura_core::inline::inline_edges(style);
    padding.iter().chain(&border).any(|edge| *edge > 0.0) || (style.border_radius > 0.0 && style.background_color.a > 0.01)
}

/// Whether an inline element with a box is in `element`.
fn holds_box(element: &Element) -> bool {
    match element {
        Element::Span { style, .. } => is_boxed(style),
        Element::Div { style, children, .. } | Element::Button { style, children, .. } => is_boxed(style) || children.iter().any(holds_box),
        Element::Fragment(items) => items.iter().any(holds_box),
        Element::Measured(inner, _) | Element::Anchor(inner, _) => holds_box(inner),
        Element::Pointer(inner, spec) => {
            let hover = spec.hover.as_deref();
            hover.is_some_and(|hover| hover.hovered.iter().chain(&hover.within).any(is_boxed)) || holds_box(inner)
        }
        _ => false,
    }
}

/// The style of the box of an inline element whose text has the style `text`: what `look` paints around it.
fn box_style(text: &Style, look: &Style) -> Style {
    Style {
        font_size: text.font_size,
        font_weight: text.font_weight,
        line_height: text.line_height,
        letter_spacing: text.letter_spacing,
        white_space_nowrap: text.white_space_nowrap,
        opacity: text.opacity,
        visibility_hidden: text.visibility_hidden,
        visibility_visible: text.visibility_visible,
        padding: look.padding,
        background_color: look.background_color,
        border_radius: look.border_radius,
        border_width: look.border_width,
        border_widths: look.border_widths,
        border_color: look.border_color,
        border_side_colors: look.border_side_colors,
        inset_ring: look.inset_ring,
        box_shadow: look.box_shadow.clone(),
        additional_shadows: look.additional_shadows.clone(),
        ..Style::default()
    }
}

/// The styles of the box of an inline element under the pointer, as `run_hover` for its text. `chain` ends in the element
/// itself when it has the `:hover` styles `own`.
fn box_hover(text: &Style, look: &Style, own: Option<&InlineHover>, chain: &[HoverLink]) -> Option<Box<RunHover>> {
    let last = chain.len().checked_sub(1)?;
    let within = own.and_then(|own| own.within.as_ref()).unwrap_or(look);
    let with = |at: usize| {
        let hovered = own.and_then(|own| own.hovered.as_ref()).filter(|_| at == last);
        box_style(&hovered_text(text, chain, Some(at)), hovered.unwrap_or(within))
    };
    let base = box_style(text, look);
    Some(Box::new(RunHover {
        keys: chain.iter().map(|link| link.key).collect(),
        styles: (0..chain.len()).map(with).collect(),
        within: Some(box_style(&hovered_text(text, chain, None), within)).filter(|within| *within != base),
    }))
}

/// Appends the runs of one inline node. Returns false at the first atom: an image, input, a boxed
/// or hovered element, or any element that is not inline.
fn collect_runs(el: &Element, ctx: &InlineCtx, runs: &mut Vec<InlineRun>) -> bool {
    // A `display: none` element has no text to flow and ends no paragraph.
    if is_gone(el) {
        return true;
    }
    match el {
        Element::Span { style, text } => {
            if !is_plain_inline(style) {
                return false;
            }
            let (inner, boxed) = ctx.enter(style, &None, &[], runs.len());
            push_run(runs, inner.style.clone(), text, &inner);
            !boxed || !text.trim().is_empty()
        }
        Element::Div { style, hover_style, ancestor_hover_style, hover_anchor, on_click, children }
        | Element::Button { style, hover_style, ancestor_hover_style, hover_anchor, on_click, children, .. } => {
            // An element that joins a text has its hover styles in the wrapper around it, even if it keeps them.
            let hovers = hover_style.is_some() || ancestor_hover_style.is_some() || *hover_anchor;
            if !style.inline || !is_plain_inline(style) || (hovers && ctx.own_hover.is_none()) {
                return false;
            }
            let before = runs.len();
            let (inner, boxed) = ctx.enter(style, on_click, children, before);
            // shortcut: an element with a box and no text stays an atom, at the cost of splitting the paragraph around it; upgrade when a run can be of no text.
            children.iter().all(|child| collect_runs(child, &inner, runs))
                && (!boxed || runs[before..].iter().any(|run| !run.text.trim().is_empty()))
        }
        // A fragment has no box, so its children join the paragraph that holds it. A measured or scrolled-to inline
        // element keeps its runs, which carry its callback or key. A pointer handler hears the pointer over those runs.
        Element::Fragment(items) => items.iter().all(|item| collect_runs(item, ctx, runs)),
        // shortcut: a measured or pointer element that is `display: none` stays an element, so its callback still hears
        // the empty box, at the cost of splitting the paragraph around it; upgrade when a run can be of no text.
        Element::Measured(inner, handler) => !is_gone(inner) && collect_boxed(inner, RunBox::Measure(handler.clone()), ctx, runs),
        Element::Anchor(inner, key) => !is_gone(inner) && collect_boxed(inner, RunBox::Anchor(*key), ctx, runs),
        Element::Pointer(inner, spec) => {
            let mut inner_ctx = ctx.clone();
            if spec.kinds != 0 {
                inner_ctx.pointer.push(spec.clone());
            }
            if let Some(hover) = &spec.hover {
                inner_ctx.hover.push(HoverLink { key: spec.key, hover: Rc::clone(hover), boxed: false });
                inner_ctx.own_hover = Some(Rc::clone(hover));
            }
            !is_gone(inner) && collect_runs(inner, &inner_ctx, runs)
        }
        _ => false,
    }
}

/// The runs of an inline element inside `run_box`, a measured or scrolled-to one.
fn collect_boxed(inner: &Element, run_box: RunBox, ctx: &InlineCtx, runs: &mut Vec<InlineRun>) -> bool {
    let mut inner_ctx = ctx.clone();
    inner_ctx.boxes.push(run_box);
    inner_ctx.own_boxes += 1;
    collect_runs(inner, &inner_ctx, runs)
}

/// Whether an element is `display: none` and has no wrapper that waits for its box.
fn is_gone(element: &Element) -> bool {
    matches!(
        element,
        Element::Span { style, .. } | Element::Div { style, .. } | Element::Button { style, .. }
            if style.display == aura_layout::DisplayMode::None
    )
}

/// Text properties a run takes from its inline ancestors. Text nodes carry only color, size and
/// alignment, so weight, decoration, line height and background come from the ancestor here.
fn inherit_text(own: &Style, parent: &Style) -> Style {
    let defaults = Style::default();
    let mut style = own.clone();
    // A run is text, not a box: the inline flag and the box sizing of the element it came from do not split it.
    style.inline = false;
    style.content_box = None;
    if style.color == defaults.color {
        style.color = parent.color;
    }
    if (style.font_size - defaults.font_size).abs() < 0.01 {
        style.font_size = parent.font_size;
    }
    if style.font_weight == defaults.font_weight {
        style.font_weight = parent.font_weight;
    }
    if style.line_height == defaults.line_height {
        style.line_height = parent.line_height;
    }
    if style.letter_spacing == defaults.letter_spacing {
        style.letter_spacing = parent.letter_spacing;
    }
    style.font_italic |= parent.font_italic;
    style.text_underline |= parent.text_underline;
    style.text_line_through |= parent.text_line_through;
    style.text_uppercase |= parent.text_uppercase;
    if !(style.visibility_hidden || style.visibility_visible) {
        style.visibility_hidden = parent.visibility_hidden;
        style.visibility_visible = parent.visibility_visible;
    }
    // The nearest background paints behind the run.
    if style.background_color.a <= 0.01 {
        style.background_color = parent.background_color;
    }
    style
}

/// An inline box with no margin, size, transform or effect, so its text can join a paragraph. Its padding is in px.
fn is_plain_inline(style: &Style) -> bool {
    fn unset(v: &Val) -> bool {
        matches!(v, Val::Auto) || matches!(v, Val::Px(px) if *px == 0.0)
    }
    fn no_edges(e: &Edges) -> bool {
        [e.top, e.right, e.bottom, e.left].iter().all(unset)
    }
    // An inline-block is Flex from CSS and stays atomic; only the row ract-js builds for an inline box is plain.
    (matches!(style.display, aura_layout::DisplayMode::Unspecified) || style.inline_row)
        && style.float.is_none()
        && !style.position_absolute
        && [style.padding.top, style.padding.right, style.padding.bottom, style.padding.left]
            .iter()
            .all(|v| matches!(v, Val::Auto | Val::Px(_)))
        && no_edges(&style.margin)
        && [style.width, style.height, style.min_width, style.max_width, style.min_height, style.max_height]
            .iter()
            .all(|v| matches!(v, Val::Auto))
        && style.background_image.is_none()
        && style.gradients.is_empty()
        && style.box_shadow.is_none()
        && style.additional_shadows.is_empty()
        && style.after_box.is_none()
        && style.opacity >= 1.0
        && style.z_index == 0
        && !style.text_overflow_ellipsis
        && style.rotate_deg == 0.0
        && style.translate_x == 0.0
        && style.translate_y == 0.0
        && style.scale_x == 1.0
        && style.scale_y == 1.0
}

/// Appends a run, merging it into the previous one when both have the same style and click handler. The pointer handlers
/// do not split runs, so they change nothing of how the text is drawn: they are kept as spans of the run's text.
fn push_run(runs: &mut Vec<InlineRun>, style: Style, text: &str, ctx: &InlineCtx) {
    if text.is_empty() {
        return;
    }
    let hover = run_hover(&style, &ctx.hover);
    // A run whose case a hover changes keeps the text as written, and the paragraph layout puts it in the case of the
    // style it has then.
    let changes_case = hover.as_deref().is_some_and(|hover| {
        hover.styles.iter().chain(&hover.within).any(|hovered| hovered.text_uppercase != style.text_uppercase)
    });
    let text = if style.text_uppercase && !changes_case { text.to_uppercase() } else { text.to_string() };
    if let Some(last) = runs.last_mut() {
        if last.style == style && same_handler(&last.on_click, &ctx.on_click) && last.hover == hover && same_boxes(&last.boxes, &ctx.boxes) {
            let start = last.text.len();
            last.text.push_str(&text);
            push_pointer_span(&mut last.pointer, start..last.text.len(), &ctx.pointer);
            return;
        }
    }
    let mut pointer = Box::default();
    push_pointer_span(&mut pointer, 0..text.len(), &ctx.pointer);
    runs.push(InlineRun { text, style, on_click: ctx.on_click.clone(), pointer, hover, boxes: ctx.boxes.clone().into() });
}

/// What a run of `style`, inside the elements of `chain`, looks like under the pointer. None when no `:hover` rule changes it.
fn run_hover(style: &Style, chain: &[HoverLink]) -> Option<Box<RunHover>> {
    if chain.is_empty() {
        return None;
    }
    let styles: Vec<Style> = (0..chain.len()).map(|at| hovered_text(style, chain, Some(at))).collect();
    let within = Some(hovered_text(style, chain, None)).filter(|within| within != style);
    if within.is_none() && styles.iter().all(|hovered| hovered == style) {
        return None;
    }
    Some(Box::new(RunHover { keys: chain.iter().map(|link| link.key).collect(), styles, within }))
}

/// The style of a text with the pointer on the element at `at` of `chain` and the ones around it, or with None only on a box
/// above them all. An element inside is applied first, so its own rules win over what it would inherit.
fn hovered_text(style: &Style, chain: &[HoverLink], at: Option<usize>) -> Style {
    let mut out = style.clone();
    for (index, HoverLink { hover, boxed, .. }) in chain.iter().enumerate().rev() {
        let own = hover.hovered.as_ref().filter(|_| at.is_some_and(|at| index <= at));
        if let Some(variant) = own.or(hover.within.as_ref()) {
            let behind = out.background_color;
            take_text(&mut out, &hover.base, variant, index + 1 == chain.len());
            if *boxed {
                out.background_color = behind;
            }
        }
    }
    out
}

/// Gives a run the text properties that `variant` changes from `base`, the style of one element around it, where the run
/// still has the element's own. The innermost element's background is over any the run has.
fn take_text(run: &mut Style, base: &Style, variant: &Style, innermost: bool) {
    macro_rules! take {
        ($($field:ident),*) => {$(
            if variant.$field != base.$field && run.$field == base.$field {
                run.$field = variant.$field;
            }
        )*};
    }
    take!(color, font_size, font_weight, line_height, letter_spacing, font_italic, text_underline, text_line_through);
    take!(visibility_hidden, visibility_visible, opacity, text_uppercase);
    let unset = run.background_color == base.background_color || run.background_color.a <= 0.01;
    if variant.background_color != base.background_color && (innermost || unset) {
        run.background_color = variant.background_color;
    }
}

/// Notes that the bytes `range` of a run hear the pointer through `specs`, if any.
fn push_pointer_span(spans: &mut Box<[PointerSpan]>, range: std::ops::Range<usize>, specs: &[PointerSpec]) {
    if specs.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.range.end == range.start && last.specs.iter().map(|s| s.key).eq(specs.iter().map(|s| s.key)) {
            last.range.end = range.end;
            return;
        }
    }
    let mut grown = std::mem::take(spans).into_vec();
    grown.push(PointerSpan { range, specs: specs.to_vec() });
    *spans = grown.into();
}

fn same_boxes(a: &[RunBox], b: &[RunBox]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b))
}

fn same_handler(a: &Option<ClickHandler>, b: &Option<ClickHandler>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.ptr_eq(b),
        _ => false,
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
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => is_inline_element(inner),
        _ => false,
    }
}
