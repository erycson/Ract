//! JSX/TSX-style `jsx!` macro for Aura UI.
//!
//! Supports:
//! - `<div>`, `<span>`, `<button>`, `<>...</>`
//! - `<CustomComponent />`
//! - CSS-like inline `style={{ background_color: "#1e1e2e", padding: 24, border_radius: 12 }}`
//! - `onClick={move || ...}` / `on_click={move || ...}`
//! - `{expr}` interpolation and `"string"` children

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{braced, Expr, Ident, LitStr, Result, Token};

enum JsxNode {
    Element {
        tag: Option<Ident>, // None = Fragment <>...</>
        attrs: Vec<JsxAttr>,
        children: Vec<JsxNode>,
    },
    Text(LitStr),
    Expr(Expr),
}

struct JsxAttr {
    name: Ident,
    value: JsxAttrValue,
}

enum JsxAttrValue {
    StyleObject(Vec<(Ident, Expr)>),
    Expr(Expr),
    #[allow(dead_code)]
    Lit(LitStr),
}

impl Parse for JsxNode {
    fn parse(input: ParseStream) -> Result<Self> {
        if input.peek(Token![<]) {
            input.parse::<Token![<]>()?;

            // Fragment: <> ... </>
            if input.peek(Token![>]) {
                input.parse::<Token![>]>()?;
                let mut children = Vec::new();
                while !(input.peek(Token![<]) && input.peek2(Token![/])) {
                    children.push(input.parse::<JsxNode>()?);
                }
                input.parse::<Token![<]>()?;
                input.parse::<Token![/]>()?;
                input.parse::<Token![>]>()?;
                return Ok(JsxNode::Element {
                    tag: None,
                    attrs: Vec::new(),
                    children,
                });
            }

            let tag: Ident = input.parse()?;
            let mut attrs = Vec::new();

            while !input.peek(Token![>]) && !(input.peek(Token![/]) && input.peek2(Token![>])) {
                let name: Ident = input.parse()?;
                input.parse::<Token![=]>()?;

                let value = if input.peek(syn::token::Brace) {
                    let outer;
                    braced!(outer in input);
                    if outer.peek(syn::token::Brace) {
                        // style={{ key: val, ... }}
                        let inner;
                        braced!(inner in outer);
                        let mut props = Vec::new();
                        while !inner.is_empty() {
                            let k: Ident = inner.parse()?;
                            inner.parse::<Token![:]>()?;
                            let v: Expr = inner.parse()?;
                            props.push((k, v));
                            if inner.peek(Token![,]) {
                                inner.parse::<Token![,]>()?;
                            }
                        }
                        JsxAttrValue::StyleObject(props)
                    } else {
                        let expr: Expr = outer.parse()?;
                        JsxAttrValue::Expr(expr)
                    }
                } else {
                    let lit: LitStr = input.parse()?;
                    JsxAttrValue::Lit(lit)
                };

                attrs.push(JsxAttr { name, value });
            }

            // Self-closing: <Tag ... />
            if input.peek(Token![/]) {
                input.parse::<Token![/]>()?;
                input.parse::<Token![>]>()?;
                return Ok(JsxNode::Element {
                    tag: Some(tag),
                    attrs,
                    children: Vec::new(),
                });
            }

            input.parse::<Token![>]>()?;

            let mut children = Vec::new();
            while !(input.peek(Token![<]) && input.peek2(Token![/])) {
                children.push(input.parse::<JsxNode>()?);
            }

            input.parse::<Token![<]>()?;
            input.parse::<Token![/]>()?;
            let close_tag: Ident = input.parse()?;
            if close_tag != tag {
                return Err(syn::Error::new(
                    close_tag.span(),
                    format!("Expected closing tag </{tag}>, found </{close_tag}>"),
                ));
            }
            input.parse::<Token![>]>()?;

            Ok(JsxNode::Element {
                tag: Some(tag),
                attrs,
                children,
            })
        } else if input.peek(syn::token::Brace) {
            let content;
            braced!(content in input);
            let expr: Expr = content.parse()?;
            Ok(JsxNode::Expr(expr))
        } else if input.peek(LitStr) {
            let lit: LitStr = input.parse()?;
            Ok(JsxNode::Text(lit))
        } else {
            Err(input.error("Expected JSX element, {expr}, or \"text\""))
        }
    }
}

fn expand_style_props(props: &[(Ident, Expr)]) -> TokenStream2 {
    let setters = props.iter().map(|(k, v)| {
        let key_str = k.to_string();
        match key_str.as_str() {
            "background_color" | "border_color" | "color" => {
                quote! { __s.#k = ::aura_core::Color::from(#v); }
            }
            "width" | "height" | "min_width" | "min_height" => {
                quote! { __s.#k = ::aura_core::Val::from(#v); }
            }
            "padding" | "margin" => {
                quote! { __s.#k = ::aura_core::Edges::from(#v); }
            }
            "gap" | "border_radius" | "border_width" | "flex_grow" | "flex_shrink" | "font_size" => {
                quote! { __s.#k = (#v) as f32; }
            }
            _ => {
                quote! { __s.#k = #v; }
            }
        }
    });

    quote! {
        {
            let mut __s = ::aura_core::Style::default();
            #(#setters)*
            __s
        }
    }
}

fn expand_node(node: &JsxNode) -> TokenStream2 {
    match node {
        JsxNode::Text(lit) => {
            quote! { ::aura_core::Element::span(::aura_core::Style::default(), #lit) }
        }
        JsxNode::Expr(expr) => {
            quote! { ::aura_core::Element::from(#expr) }
        }
        JsxNode::Element { tag: None, children, .. } => {
            let expanded = children.iter().map(expand_node);
            quote! { ::aura_core::Element::Fragment(vec![#(#expanded),*]) }
        }
        JsxNode::Element {
            tag: Some(tag),
            attrs,
            children,
        } => {
            let tag_name = tag.to_string();
            let mut style_expr = quote! { ::aura_core::Style::default() };
            let mut on_click_expr = quote! { None };

            for attr in attrs {
                let name = attr.name.to_string();
                match (name.as_str(), &attr.value) {
                    ("style", JsxAttrValue::StyleObject(props)) => {
                        style_expr = expand_style_props(props);
                    }
                    ("style", JsxAttrValue::Expr(expr)) => {
                        style_expr = quote! { #expr };
                    }
                    ("onClick" | "on_click" | "onPress" | "on_press", JsxAttrValue::Expr(expr)) => {
                        on_click_expr = quote! { Some(::aura_core::ClickHandler::new(#expr)) };
                    }
                    _ => {}
                }
            }

            match tag_name.as_str() {
                "div" | "View" => {
                    let expanded = children.iter().map(expand_node);
                    quote! {
                        ::aura_core::Element::div(#style_expr, #on_click_expr, vec![#(#expanded),*])
                    }
                }
                "button" | "Pressable" => {
                    let expanded = children.iter().map(expand_node);
                    quote! {
                        ::aura_core::Element::button(#style_expr, #on_click_expr, vec![#(#expanded),*])
                    }
                }
                "span" | "Text" => {
                    if children.len() == 1 {
                        match &children[0] {
                            JsxNode::Text(lit) => {
                                return quote! {
                                    ::aura_core::Element::span(#style_expr, #lit)
                                };
                            }
                            JsxNode::Expr(expr) => {
                                return quote! {
                                    ::aura_core::Element::span(#style_expr, (#expr).to_string())
                                };
                            }
                            _ => {}
                        }
                    }
                    let expanded = children.iter().map(expand_node);
                    quote! {
                        ::aura_core::Element::div(#style_expr, #on_click_expr, vec![#(#expanded),*])
                    }
                }
                _ => {
                    // Custom component function: <MyComp />
                    quote! { #tag() }
                }
            }
        }
    }
}

#[proc_macro]
pub fn jsx(input: TokenStream) -> TokenStream {
    let node = syn::parse_macro_input!(input as JsxNode);
    expand_node(&node).into()
}
