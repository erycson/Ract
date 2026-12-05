use aura_core::{
    run_app, use_state, Align, Backdrop, BoxShadow, Color, Element, FlexDir, HookContext, Justify,
    Val, WindowConfig,
};
use aura_macros::jsx;

fn app(cx: &mut HookContext) -> Element {
    let (count, set_count) = use_state(cx, || 0i32);
    let set_count_inc = set_count.clone();

    let card_shadow = Some(BoxShadow {
        spread_radius: 0.0,
        offset_x: 0.0,
        offset_y: 8.0,
        blur_radius: 24.0,
        color: Color::rgba(0, 0, 0, 0.35),
    });

    jsx! {
        <div style={{
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            justify_content: Justify::Center,
            align_items: Align::Center,
            padding: 24,
        }}>
            <div style={{
                width: 420,
                padding: 32,
                gap: 20,
                border_radius: 16,
                background_color: "#1a1d2b",
                border_width: 1,
                border_color: "#2e344e",
                box_shadow: card_shadow,
                align_items: Align::Center,
            }}>
                <span style={{ font_size: 26, color: "#f8fafc" }}>
                    "Aura UI (Rust + wgpu)"
                </span>
                <span style={{ font_size: 16, color: "#94a3b8" }}>
                    {format!("Cliques acumulados: {}", count)}
                </span>
                <div style={{
                    flex_direction: FlexDir::Row,
                    gap: 12,
                }}>
                    <button
                        style={{
                            padding: 14,
                            border_radius: 10,
                            background_color: "#6366f1",
                            justify_content: Justify::Center,
                            align_items: Align::Center,
                        }}
                        onClick={move || set_count_inc.update(|c| *c += 1)}
                    >
                        <span style={{ font_size: 15, color: "#ffffff" }}>
                            "+1 Incrementar"
                        </span>
                    </button>
                    <button
                        style={{
                            padding: 14,
                            border_radius: 10,
                            background_color: "#272b3f",
                            border_width: 1,
                            border_color: "#3f4666",
                            justify_content: Justify::Center,
                            align_items: Align::Center,
                        }}
                        onClick={move || set_count.set(0)}
                    >
                        <span style={{ font_size: 15, color: "#cbd5e1" }}>
                            "Resetar"
                        </span>
                    </button>
                </div>
            </div>
        </div>
    }
}

fn main() {
    let config = WindowConfig {
        title: "Aura UI — React-style em Rust Puro".to_string(),
        width: 900,
        height: 620,
        dark_titlebar: true,
        backdrop: Backdrop::Mica,
        ..Default::default()
    };

    if let Err(err) = run_app(config, app) {
        eprintln!("Erro ao iniciar Aura UI: {err}");
    }
}
