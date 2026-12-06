//! HTML5 Canvas 2D context backed by `tiny-skia` (software rasterizer, works in both GDI and wgpu).

use std::cell::RefCell;
use std::collections::HashMap;

use ract_css::parse_color;
use rquickjs::function::{Func, Opt};
use rquickjs::{Ctx, Object, Result as QjsResult, TypedArray, Value};
use tiny_skia::{
    Color as SkColor, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use crate::qjs::{format_error, val_to_f64};

struct CanvasState {
    pixmap: Pixmap,
    transform: Transform,
    stack: Vec<(Transform, f32)>,
    alpha: f32,
    path: PathBuilder,
}

impl CanvasState {
    fn new(w: u32, h: u32) -> Option<Self> {
        let w = w.clamp(1, 2048);
        let h = h.clamp(1, 2048);
        Some(Self {
            pixmap: Pixmap::new(w, h)?,
            transform: Transform::identity(),
            stack: Vec::new(),
            alpha: 1.0,
            path: PathBuilder::new(),
        })
    }
}

#[derive(Default)]
struct CanvasRegistry {
    next_id: u32,
    canvases: HashMap<u32, CanvasState>,
}

thread_local! {
    static CANVASES: RefCell<CanvasRegistry> = RefCell::new(CanvasRegistry::default());
}

fn to_sk_color(css: &str, alpha: f32) -> SkColor {
    let c = parse_color(css).unwrap_or(aura_layout::Color::BLACK);
    SkColor::from_rgba(c.r, c.g, c.b, (c.a * alpha).clamp(0.0, 1.0))
        .unwrap_or(SkColor::BLACK)
}

fn canvas_create(w: i32, h: i32) -> u32 {
    let w = (w.max(1) as u32).min(2048);
    let h = (h.max(1) as u32).min(2048);
    CANVASES.with(|r| {
        let mut reg = r.borrow_mut();
        reg.next_id = reg.next_id.wrapping_add(1).max(1);
        let id = reg.next_id;
        if let Some(st) = CanvasState::new(w, h) {
            reg.canvases.insert(id, st);
        }
        id
    })
}

fn canvas_resize(id: u32, w: i32, h: i32) {
    let w = (w.max(1) as u32).min(2048);
    let h = (h.max(1) as u32).min(2048);
    CANVASES.with(|r| {
        if let Some(st) = r.borrow_mut().canvases.get_mut(&id) {
            if let Some(pm) = Pixmap::new(w, h) {
                st.pixmap = pm;
                st.transform = Transform::identity();
                st.stack.clear();
                st.path = PathBuilder::new();
            }
        }
    });
}

fn canvas_clear_rect(id: u32, x: f64, y: f64, w: f64, h: f64) {
    CANVASES.with(|r| {
        if let Some(st) = r.borrow_mut().canvases.get_mut(&id) {
            if let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) {
                let mut paint = Paint::default();
                paint.set_color(SkColor::TRANSPARENT);
                paint.blend_mode = tiny_skia::BlendMode::Source;
                st.pixmap.fill_rect(rect, &paint, st.transform, None);
            }
        }
    });
}

fn canvas_fill_rect(id: u32, x: f64, y: f64, w: f64, h: f64, color: String) {
    CANVASES.with(|r| {
        if let Some(st) = r.borrow_mut().canvases.get_mut(&id) {
            if let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) {
                let mut paint = Paint::default();
                paint.set_color(to_sk_color(&color, st.alpha));
                paint.anti_alias = true;
                st.pixmap.fill_rect(rect, &paint, st.transform, None);
            }
        }
    });
}

fn canvas_stroke_rect(id: u32, x: f64, y: f64, w: f64, h: f64, color: String, line_w: f64) {
    CANVASES.with(|r| {
        if let Some(st) = r.borrow_mut().canvases.get_mut(&id) {
            if let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) {
                let mut pb = PathBuilder::new();
                pb.push_rect(rect);
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(to_sk_color(&color, st.alpha));
                    paint.anti_alias = true;
                    let stroke = Stroke {
                        width: (line_w as f32).max(0.5),
                        ..Default::default()
                    };
                    st.pixmap.stroke_path(&path, &paint, &stroke, st.transform, None);
                }
            }
        }
    });
}

fn canvas_path_op(id: u32, op: String, a: Opt<Value<'_>>, b: Opt<Value<'_>>, c: Opt<Value<'_>>, d: Opt<Value<'_>>, e: Opt<Value<'_>>) {
    let f = |opt: &Opt<Value<'_>>| opt.0.as_ref().and_then(val_to_f64).unwrap_or(0.0) as f32;
    CANVASES.with(|r| {
        let mut reg = r.borrow_mut();
        let Some(st) = reg.canvases.get_mut(&id) else { return };
        match op.as_str() {
            "begin" => st.path = PathBuilder::new(),
            "close" => st.path.close(),
            "moveTo" => st.path.move_to(f(&a), f(&b)),
            "lineTo" => st.path.line_to(f(&a), f(&b)),
            "rect" => {
                if let Some(rect) = Rect::from_xywh(f(&a), f(&b), f(&c), f(&d)) {
                    st.path.push_rect(rect);
                }
            }
            "arc" => {
                let (cx, cy, rad, start, end) = (f(&a), f(&b), f(&c), f(&d), f(&e));
                if rad > 0.0 {
                    let sweep = (end - start).clamp(-std::f32::consts::TAU, std::f32::consts::TAU);
                    let steps = ((sweep.abs() / 0.2).ceil() as usize).clamp(8, 72);
                    for i in 0..=steps {
                        let ang = start + sweep * (i as f32 / steps as f32);
                        let px = cx + rad * ang.cos();
                        let py = cy + rad * ang.sin();
                        if i == 0 {
                            st.path.move_to(px, py);
                        } else {
                            st.path.line_to(px, py);
                        }
                    }
                }
            }
            "save" => st.stack.push((st.transform, st.alpha)),
            "restore" => {
                if let Some((t, al)) = st.stack.pop() {
                    st.transform = t;
                    st.alpha = al;
                }
            }
            "translate" => st.transform = st.transform.pre_translate(f(&a), f(&b)),
            "scale" => st.transform = st.transform.pre_scale(f(&a), f(&b)),
            "rotate" => st.transform = st.transform.pre_rotate(f(&a).to_degrees()),
            "alpha" => st.alpha = f(&a).clamp(0.0, 1.0),
            _ => {}
        }
    });
}

fn canvas_paint_path(id: u32, is_stroke: bool, color: String, line_w: f64) {
    CANVASES.with(|r| {
        if let Some(st) = r.borrow_mut().canvases.get_mut(&id) {
            let pb = std::mem::replace(&mut st.path, PathBuilder::new());
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(to_sk_color(&color, st.alpha));
                paint.anti_alias = true;
                if is_stroke {
                    let stroke = Stroke {
                        width: (line_w as f32).max(0.5),
                        ..Default::default()
                    };
                    st.pixmap.stroke_path(&path, &paint, &stroke, st.transform, None);
                } else {
                    st.pixmap.fill_path(&path, &paint, FillRule::Winding, st.transform, None);
                }
            }
        }
    });
}

fn canvas_get_image_data<'js>(ctx: Ctx<'js>, id: u32, x: i32, y: i32, w: i32, h: i32) -> QjsResult<Value<'js>> {
    let w = w.max(0) as u32;
    let h = h.max(0) as u32;
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    CANVASES.with(|r| {
        if let Some(st) = r.borrow().canvases.get(&id) {
            let pw = st.pixmap.width() as i32;
            let ph = st.pixmap.height() as i32;
            let data = st.pixmap.data();
            for row in 0..h as i32 {
                let sy = y + row;
                if sy < 0 || sy >= ph { continue; }
                for col in 0..w as i32 {
                    let sx = x + col;
                    if sx < 0 || sx >= pw { continue; }
                    let si = ((sy * pw + sx) * 4) as usize;
                    let di = ((row as usize) * (w as usize) + (col as usize)) * 4;
                    let a = data[si + 3];
                    if a == 255 || a == 0 {
                        out[di..di + 4].copy_from_slice(&data[si..si + 4]);
                    } else {
                        let af = a as f32 / 255.0;
                        out[di] = ((data[si] as f32 / af).min(255.0)) as u8;
                        out[di + 1] = ((data[si + 1] as f32 / af).min(255.0)) as u8;
                        out[di + 2] = ((data[si + 2] as f32 / af).min(255.0)) as u8;
                        out[di + 3] = a;
                    }
                }
            }
        }
    });
    let obj = Object::new(ctx.clone())?;
    obj.set("width", w)?;
    obj.set("height", h)?;
    let ta = TypedArray::<u8>::new_copy(ctx, &out)?;
    obj.set("data", ta)?;
    Ok(obj.into_value())
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn canvas_to_data_url(id: u32) -> String {
    CANVASES.with(|r| {
        if let Some(st) = r.borrow().canvases.get(&id) {
            if let Ok(png) = st.pixmap.encode_png() {
                return format!("data:image/png;base64,{}", encode_base64(&png));
            }
        }
        "data:image/png;base64,".to_string()
    })
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let g = ctx.globals();
    g.set("__ract_canvas_create", Func::from(canvas_create))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_resize", Func::from(canvas_resize))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_clear_rect", Func::from(canvas_clear_rect))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_fill_rect", Func::from(canvas_fill_rect))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_stroke_rect", Func::from(canvas_stroke_rect))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_path", Func::from(canvas_path_op))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_paint", Func::from(canvas_paint_path))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_get_image_data", Func::from(canvas_get_image_data))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_canvas_to_data_url", Func::from(canvas_to_data_url))
        .map_err(|e| format_error(ctx, e))?;
    Ok(())
}
