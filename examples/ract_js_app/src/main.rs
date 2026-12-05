use aura_core::{Backdrop, WindowConfig};
use ract_dom::run_react_tsx_app;

fn main() {
    let config = WindowConfig {
        title: "Ract — TSX/React Puro em Rust (Zero WebView)".to_string(),
        width: 960,
        height: 680,
        dark_titlebar: true,
        backdrop: Backdrop::Mica,
        ..Default::default()
    };

    let css = include_str!("app.css");
    let tsx = include_str!("app.tsx");

    if let Err(err) = run_react_tsx_app(config, css, tsx, "app.tsx") {
        eprintln!("Erro ao iniciar Ract TSX App: {err}");
    }
}
