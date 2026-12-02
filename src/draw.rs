use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::imageops::FilterType;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tiny_skia::{
    Color, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};

static BOLD_FONT_BYTES: OnceLock<Option<Vec<u8>>> = OnceLock::new();
static REG_FONT_BYTES: OnceLock<Option<Vec<u8>>> = OnceLock::new();

fn load_font(bold: bool) -> Option<FontRef<'static>> {
    let lock = if bold { &BOLD_FONT_BYTES } else { &REG_FONT_BYTES };
    let bytes = lock.get_or_init(|| {
        let candidates: &[&str] = if bold {
            &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/dejavu/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
                "/usr/share/fonts/google-noto/NotoSans-Bold.ttf",
                "/usr/share/fonts/noto/NotoSans-Bold.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
                "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/truetype/adwaita/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
            ]
        } else {
            &[
                "/usr/share/fonts/truetype/adwaita/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
            ]
        };
        for c in candidates {
            if let Ok(data) = fs::read(c) {
                if FontRef::try_from_slice(&data).is_ok() {
                    return Some(data);
                }
            }
        }
        None
    });
    bytes.as_deref().and_then(|b| FontRef::try_from_slice(b).ok())
}

#[derive(Clone, Copy)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

pub fn rgba_color(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

pub fn parse_hex_rgba(hex: &str) -> Option<[u8; 4]> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() == 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
        let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
        let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
        Some([r, g, b, 255])
    } else {
        None
    }
}

#[allow(dead_code)]
pub fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t).round() as u8,
        (a[3] as f32 + (b[3] as f32 - a[3] as f32) * t).round() as u8,
    ]
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.1 || h <= 0.1 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    if r > 0.0 {
        pb.quad_to(x + w, y, x + w, y + r);
    }
    pb.line_to(x + w, y + h - r);
    if r > 0.0 {
        pb.quad_to(x + w, y + h, x + w - r, y + h);
    }
    pb.line_to(x + r, y + h);
    if r > 0.0 {
        pb.quad_to(x, y + h, x, y + h - r);
    }
    pb.line_to(x, y + r);
    if r > 0.0 {
        pb.quad_to(x, y, x + r, y);
    }
    pb.close();
    pb.finish()
}

pub fn fill_rounded_rect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, col: [u8; 4]) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    pm.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
}

pub fn stroke_rounded_rect(
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    col: [u8; 4],
    stroke_w: f32,
) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: stroke_w,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

#[allow(dead_code)]
pub fn fill_linear_gradient(
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    p0: (f32, f32),
    p1: (f32, f32),
    stops: &[(f32, [u8; 4])],
) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let gstops: Vec<GradientStop> = stops
        .iter()
        .map(|(pos, col)| GradientStop::new(*pos, rgba_color(*col)))
        .collect();
    let Some(shader) = LinearGradient::new(
        Point::from_xy(p0.0, p0.1),
        Point::from_xy(p1.0, p1.1),
        gstops,
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    pm.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
}

pub fn fill_circle(pm: &mut Pixmap, cx: f32, cy: f32, r: f32, col: [u8; 4]) {
    if r <= 0.1 {
        return;
    }
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    pm.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
}

pub fn stroke_circle(pm: &mut Pixmap, cx: f32, cy: f32, r: f32, col: [u8; 4], stroke_w: f32) {
    if r <= 0.1 {
        return;
    }
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: stroke_w,
        ..Stroke::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

pub fn stroke_line(
    pm: &mut Pixmap,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    col: [u8; 4],
    width: f32,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

pub fn stroke_arc(
    pm: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    start_deg: f32,
    sweep_deg: f32,
    col: [u8; 4],
    stroke_w: f32,
) {
    if sweep_deg.abs() < 0.5 || r <= 0.5 {
        return;
    }
    let steps = ((sweep_deg.abs() / 4.0).ceil() as usize).clamp(4, 128);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let deg = start_deg + sweep_deg * (i as f32 / steps as f32);
        let rad = deg.to_radians();
        let x = cx + r * rad.cos();
        let y = cy + r * rad.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(rgba_color(col));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: stroke_w,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

pub fn measure_text_width(text: &str, size: f32, bold: bool) -> f32 {
    let Some(font) = load_font(bold).or_else(|| load_font(!bold)) else {
        return text.chars().count() as f32 * size * 0.56;
    };
    let scaled = font.as_scaled(PxScale::from(size));
    let mut w = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let g = scaled.glyph_id(ch);
        if let Some(p) = prev {
            w += scaled.kern(p, g);
        }
        w += scaled.h_advance(g);
        prev = Some(g);
    }
    w
}

pub fn truncate_to_width(text: &str, size: f32, max_w: f32, bold: bool) -> String {
    if max_w <= 0.0 || measure_text_width(text, size, bold) <= max_w {
        return text.to_string();
    }
    let ell = "…";
    let ell_w = measure_text_width(ell, size, bold);
    let mut out = String::new();
    for ch in text.chars() {
        let mut next = out.clone();
        next.push(ch);
        if measure_text_width(&next, size, bold) + ell_w > max_w {
            break;
        }
        out = next;
    }
    out.push_str(ell);
    out
}

#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    pm: &mut Pixmap,
    text: &str,
    x: f32,
    baseline_y: f32,
    size: f32,
    max_w: f32,
    bold: bool,
    align: TextAlign,
    col: [u8; 4],
    shadow: bool,
) {
    if text.is_empty() || col[3] == 0 {
        return;
    }
    let Some(font) = load_font(bold).or_else(|| load_font(!bold)) else {
        return;
    };
    let fitted = if max_w > 0.0 {
        truncate_to_width(text, size, max_w, bold)
    } else {
        text.to_string()
    };
    let total_w = measure_text_width(&fitted, size, bold);
    let start_x = match align {
        TextAlign::Left => x,
        TextAlign::Center => x - total_w * 0.5,
        TextAlign::Right => x - total_w,
    };

    if shadow {
        let sh_a = ((col[3] as f32) * 0.55).round() as u8;
        draw_text_raw(pm, &font, &fitted, start_x + 0.8, baseline_y + 1.2, size, [0, 0, 0, sh_a]);
    }
    draw_text_raw(pm, &font, &fitted, start_x, baseline_y, size, col);
}

fn draw_text_raw(
    pm: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    start_x: f32,
    baseline_y: f32,
    size: f32,
    col: [u8; 4],
) {
    let scaled = font.as_scaled(PxScale::from(size));
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;
    let dst = pm.data_mut();
    let sr = col[0] as f32;
    let sg = col[1] as f32;
    let sb = col[2] as f32;
    let sa_mul = col[3] as f32 / 255.0;

    let mut pen_x = start_x;
    let mut prev = None;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(p) = prev {
            pen_x += scaled.kern(p, gid);
        }
        let glyph = gid.with_scale_and_position(PxScale::from(size), ab_glyph::point(pen_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let bx = bounds.min.x.floor() as i32;
            let by = bounds.min.y.floor() as i32;
            outlined.draw(|gx, gy, cov| {
                let alpha = cov.clamp(0.0, 1.0) * sa_mul;
                if alpha <= 0.004 {
                    return;
                }
                let dx = bx + gx as i32;
                let dy = by + gy as i32;
                if dx < 0 || dy < 0 || dx >= pw || dy >= ph {
                    return;
                }
                let inv = 1.0 - alpha;
                let idx = ((dy * pw + dx) as usize) * 4;
                let dr = dst[idx] as f32;
                let dg = dst[idx + 1] as f32;
                let db = dst[idx + 2] as f32;
                let da = dst[idx + 3] as f32;
                let new_a = (255.0 * alpha + da * inv).round().clamp(0.0, 255.0) as u8;
                dst[idx] = (sr * alpha + dr * inv).round().clamp(0.0, new_a as f32) as u8;
                dst[idx + 1] = (sg * alpha + dg * inv).round().clamp(0.0, new_a as f32) as u8;
                dst[idx + 2] = (sb * alpha + db * inv).round().clamp(0.0, new_a as f32) as u8;
                dst[idx + 3] = new_a;
            });
        }
        pen_x += scaled.h_advance(gid);
        prev = Some(gid);
    }
}

/// Loads any PNG/JPEG/WebP image from disk and resizes it cleanly to `(target_w, target_h)`
/// into a premultiplied tiny-skia Pixmap.
pub fn load_image_scaled(path: &Path, target_w: u32, target_h: u32) -> Option<Pixmap> {
    let bytes = fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img
        .resize_exact(target_w, target_h, FilterType::Lanczos3)
        .to_rgba8();
    rgba8_to_pixmap(&resized, target_w, target_h)
}

/// Loads an image preserving aspect ratio (contained within `max_w x max_h`) as a premultiplied Pixmap.
pub fn load_image_fitted(path: &Path, max_w: u32, max_h: u32) -> Option<Pixmap> {
    let bytes = fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img.resize(max_w, max_h, FilterType::Lanczos3).to_rgba8();
    let (w, h) = resized.dimensions();
    rgba8_to_pixmap(&resized, w, h)
}

pub fn rgba8_to_pixmap(rgba: &[u8], w: u32, h: u32) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w, h)?;
    let dst = pm.data_mut();
    for (s, d) in rgba.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let a = s[3];
        if a == 255 {
            d.copy_from_slice(s);
        } else if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            let a32 = a as u32;
            d[0] = ((s[0] as u32 * a32 + 127) / 255) as u8;
            d[1] = ((s[1] as u32 * a32 + 127) / 255) as u8;
            d[2] = ((s[2] as u32 * a32 + 127) / 255) as u8;
            d[3] = a;
        }
    }
    Some(pm)
}

/// Blits `src` premultiplied Pixmap onto `dst` at `(dx, dy)` using source-over alpha blending.
pub fn blit_pixmap(dst: &mut Pixmap, src: &Pixmap, dx: i32, dy: i32) {
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    let sdata = src.data();
    let ddata = dst.data_mut();

    for sy in 0..sh {
        let ty = dy + sy;
        if ty < 0 || ty >= dh {
            continue;
        }
        let srow = (sy * sw) as usize;
        let drow = (ty * dw) as usize;
        for sx in 0..sw {
            let tx = dx + sx;
            if tx < 0 || tx >= dw {
                continue;
            }
            let si = (srow + sx as usize) * 4;
            let sa = sdata[si + 3];
            if sa == 0 {
                continue;
            }
            let di = (drow + tx as usize) * 4;
            if sa == 255 {
                ddata[di..di + 4].copy_from_slice(&sdata[si..si + 4]);
            } else {
                let inv = (255 - sa) as u32;
                ddata[di] = (sdata[si] as u32 + (ddata[di] as u32 * inv + 127) / 255).min(255) as u8;
                ddata[di + 1] =
                    (sdata[si + 1] as u32 + (ddata[di + 1] as u32 * inv + 127) / 255).min(255) as u8;
                ddata[di + 2] =
                    (sdata[si + 2] as u32 + (ddata[di + 2] as u32 * inv + 127) / 255).min(255) as u8;
                ddata[di + 3] = (sa as u32 + (ddata[di + 3] as u32 * inv + 127) / 255).min(255) as u8;
            }
        }
    }
}

/// Blits `src` cropped into an anti-aliased circle centered at `(cx, cy)` with diameter `diameter`.
pub fn blit_pixmap_circular(dst: &mut Pixmap, src: &Pixmap, cx: f32, cy: f32, diameter: f32) {
    if diameter <= 1.0 {
        return;
    }
    let r = diameter * 0.5;
    let sw = src.width() as f32;
    let sh = src.height() as f32;
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    let sdata = src.data();
    let ddata = dst.data_mut();

    let x0 = (cx - r - 1.0).floor() as i32;
    let x1 = (cx + r + 1.0).ceil() as i32;
    let y0 = (cy - r - 1.0).floor() as i32;
    let y1 = (cy + r + 1.0).ceil() as i32;

    for ty in y0.max(0)..y1.min(dh) {
        let fy = ty as f32 + 0.5 - cy;
        for tx in x0.max(0)..x1.min(dw) {
            let fx = tx as f32 + 0.5 - cx;
            let dist = (fx * fx + fy * fy).sqrt();
            if dist >= r + 0.6 {
                continue;
            }
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            let u = ((fx + r) / diameter).clamp(0.0, 0.9999) * sw;
            let v = ((fy + r) / diameter).clamp(0.0, 0.9999) * sh;
            let sx = (u as u32).min(src.width() - 1) as usize;
            let sy = (v as u32).min(src.height() - 1) as usize;
            let si = (sy * src.width() as usize + sx) * 4;
            let sa = (sdata[si + 3] as f32 / 255.0) * cov;
            if sa <= 0.004 {
                continue;
            }
            let di = ((ty * dw + tx) as usize) * 4;
            let inv = 1.0 - sa;
            let sr = sdata[si] as f32 * cov;
            let sg = sdata[si + 1] as f32 * cov;
            let sb = sdata[si + 2] as f32 * cov;
            let new_a = (255.0 * sa + ddata[di + 3] as f32 * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            ddata[di] = (sr + ddata[di] as f32 * inv)
                .round()
                .clamp(0.0, new_a as f32) as u8;
            ddata[di + 1] = (sg + ddata[di + 1] as f32 * inv)
                .round()
                .clamp(0.0, new_a as f32) as u8;
            ddata[di + 2] = (sb + ddata[di + 2] as f32 * inv)
                .round()
                .clamp(0.0, new_a as f32) as u8;
            ddata[di + 3] = new_a;
        }
    }
}

/// Draws `src` onto `dst` scaled uniformly around center `(dst.w/2, dst.h/2)` by `scale`
/// (used strictly for subtle one-shot toggle bounce animations).
pub fn blit_pixmap_scaled_centered(dst: &mut Pixmap, src: &Pixmap, scale: f32) {
    if (scale - 1.0).abs() < 0.002 && src.width() == dst.width() && src.height() == dst.height() {
        blit_pixmap(dst, src, 0, 0);
        return;
    }
    let dw = dst.width() as f32;
    let dh = dst.height() as f32;
    let sw = src.width() as f32;
    let sh = src.height() as f32;
    let sx = (dw / sw) * scale;
    let sy = (dh / sh) * scale;
    let tx = (dw - sw * sx) * 0.5;
    let ty = (dh - sh * sy) * 0.5;
    let tf = Transform::from_scale(sx, sy).post_translate(tx, ty);
    let paint = tiny_skia::PixmapPaint {
        quality: tiny_skia::FilterQuality::Bilinear,
        ..tiny_skia::PixmapPaint::default()
    };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, tf, None);
}

/// Atomically writes a premultiplied tiny-skia Pixmap to `<cache_dir>/<safe_key>.png`.
pub fn write_png_atomic(cache_dir: &Path, key: &str, pm: &Pixmap) -> Option<PathBuf> {
    let _ = fs::create_dir_all(cache_dir);
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_path = cache_dir.join(format!("{safe}.png"));
    let tmp_path = cache_dir.join(format!("{safe}.tmp.png"));
    let png = crate::protocol::pixmap_to_png(pm)?;
    fs::write(&tmp_path, png).ok()?;
    fs::rename(&tmp_path, &final_path).ok()?;
    Some(final_path)
}
