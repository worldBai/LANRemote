use crate::theme::Palette;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, Response, RichText,
    Sense, Shadow, Stroke, Ui, Vec2,
};

/// Uniform vector icons painted via `egui::Painter` inside a `0.15..0.85` optical box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Logo,
    Devices,
    Host,
    Settings,
    Copy,
    Refresh,
    Moon,
    Sun,
    Shield,
    Clipboard,
    Collapse,
    Expand,
    Trash,
    Monitor,
    Upload,
    Close,
    Bolt,
    VolumeOn,
    VolumeOff,
    Crosshair,
    Gamepad,
    More,
    EyeOff,
    Disconnect,
    Power,
    Key,
    Fullscreen,
    FullscreenExit,
}

/// Lay out widgets left-to-right on a single centered midline, wrapping tightly to content height.
/// Note: `ui.with_layout(left_to_right)` and `ui.horizontal_centered` both expand to full available height!
pub fn row_center<R>(
    ui: &mut Ui,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    ui.horizontal(add_contents)
}

/// Lay out widgets left-to-right centered on an explicit row height while wrapping tightly to content width.
pub fn row_center_h<R>(
    ui: &mut Ui,
    height: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = height;
        ui.horizontal(add_contents).inner
    })
}

/// Paint an icon and label on a shared geometric vertical center (no layout drift between font & icon).
pub fn icon_label(
    ui: &mut Ui,
    kind: IconKind,
    icon_size: f32,
    icon_color: Color32,
    text: &str,
    font_size: f32,
    text_color: Color32,
) {
    let gap = 8.0;
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(font_size), text_color);
    let h = icon_size.max(galley.size().y);
    let w = icon_size + gap + galley.size().x;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + icon_size * 0.5, rect.center().y),
        Vec2::splat(icon_size),
    );
    paint_icon(ui.painter(), icon_rect, kind, icon_color);
    let text_pos = Pos2::new(
        rect.left() + icon_size + gap,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, text_color);
}

/// Draw an icon and title strictly vertically centered together.
pub fn icon_title(
    ui: &mut Ui,
    kind: IconKind,
    size: f32,
    icon_color: Color32,
    text: &str,
    font_size: f32,
    text_color: Color32,
) {
    icon_label(ui, kind, size, icon_color, text, font_size, text_color);
}

pub fn draw_icon(ui: &mut Ui, kind: IconKind, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_icon(ui.painter(), rect, kind, color);
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, kind: IconKind, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let sw = (s * 0.105).clamp(1.25_f32, 1.85_f32);
    let st = Stroke::new(sw, color);
    let pt = |x: f32, y: f32| Pos2::new(rect.left() + x * rect.width(), rect.top() + y * rect.height());

    match kind {
        IconKind::Logo => {
            let r2 = Rect::from_min_max(pt(0.32, 0.14), pt(0.92, 0.62));
            painter.rect_stroke(
                r2,
                CornerRadius::same((s * 0.12) as u8),
                Stroke::new(sw * 1.05, Color32::from_rgb(56, 189, 248)),
                egui::StrokeKind::Inside,
            );
            let r1 = Rect::from_min_max(pt(0.08, 0.34), pt(0.72, 0.80));
            painter.rect_filled(r1, CornerRadius::same((s * 0.12) as u8), Color32::from_rgb(99, 102, 241));
            painter.rect_stroke(
                r1,
                CornerRadius::same((s * 0.12) as u8),
                Stroke::new(sw * 0.8, Color32::from_rgb(224, 231, 255)),
                egui::StrokeKind::Inside,
            );
            let dy = 0.57;
            painter.circle_filled(pt(0.28, dy), s * 0.045, Color32::WHITE);
            painter.circle_filled(pt(0.40, dy), s * 0.045, Color32::from_rgb(52, 211, 153));
            painter.circle_filled(pt(0.52, dy), s * 0.045, Color32::WHITE);
            painter.line_segment(
                [pt(0.28, 0.89), pt(0.52, 0.89)],
                Stroke::new(sw * 1.05, Color32::from_rgb(226, 232, 240)),
            );
        }
        IconKind::Devices | IconKind::Monitor => {
            let r = Rect::from_min_max(pt(0.14, 0.18), pt(0.86, 0.68));
            painter.rect_stroke(r, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.50, 0.68), pt(0.50, 0.83)], st);
            painter.line_segment([pt(0.32, 0.83), pt(0.68, 0.83)], st);
        }
        IconKind::Host => {
            let r = Rect::from_min_max(pt(0.18, 0.15), pt(0.82, 0.46));
            painter.rect_stroke(r, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            let r2 = Rect::from_min_max(pt(0.18, 0.54), pt(0.82, 0.85));
            painter.rect_stroke(r2, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            painter.circle_filled(pt(0.32, 0.305), s * 0.055, color);
            painter.circle_filled(pt(0.32, 0.695), s * 0.055, color);
        }
        IconKind::Settings => {
            painter.circle_stroke(c, s * 0.21, st);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let p0 = c + Vec2::new(a.cos(), a.sin()) * (s * 0.26);
                let p1 = c + Vec2::new(a.cos(), a.sin()) * (s * 0.36);
                painter.line_segment([p0, p1], st);
            }
        }
        IconKind::Copy => {
            let back = Rect::from_min_max(pt(0.32, 0.16), pt(0.84, 0.68));
            painter.rect_stroke(back, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            let front = Rect::from_min_max(pt(0.16, 0.32), pt(0.68, 0.84));
            painter.rect_filled(front, CornerRadius::same(2), color.linear_multiply(0.18));
            painter.rect_stroke(front, CornerRadius::same(2), st, egui::StrokeKind::Inside);
        }
        IconKind::Refresh => {
            let r = s * 0.30;
            let segs = 16;
            let start = -0.35_f32;
            let end = std::f32::consts::TAU - 1.25_f32;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = start + (end - start) * (i as f32 / segs as f32);
                pts.push(c + Vec2::new(a.cos(), a.sin()) * r);
            }
            painter.add(egui::Shape::line(pts, st));
            let tip = c + Vec2::new(start.cos(), start.sin()) * r;
            painter.line_segment([tip, tip + Vec2::new(-s * 0.15, -s * 0.04)], st);
            painter.line_segment([tip, tip + Vec2::new(-s * 0.02, -s * 0.16)], st);
        }
        IconKind::Moon => {
            let r = s * 0.30;
            let mut pts = Vec::new();
            for i in 0..=14 {
                let a = -1.1 + (i as f32 / 14.0) * 4.2;
                pts.push(c + Vec2::new(a.cos(), a.sin()) * r);
            }
            painter.add(egui::Shape::line(pts, st));
            let p_top = c + Vec2::new((-1.1_f32).cos(), (-1.1_f32).sin()) * r;
            let p_bot = c + Vec2::new((3.1_f32).cos(), (3.1_f32).sin()) * r;
            let mid = c + Vec2::new(s * 0.06, -s * 0.02);
            painter.line_segment([p_top, mid], st);
            painter.line_segment([mid, p_bot], st);
        }
        IconKind::Sun => {
            painter.circle_filled(c, s * 0.19, color);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let p0 = c + Vec2::new(a.cos(), a.sin()) * (s * 0.30);
                let p1 = c + Vec2::new(a.cos(), a.sin()) * (s * 0.42);
                painter.line_segment([p0, p1], st);
            }
        }
        IconKind::Shield => {
            let pts = vec![
                pt(0.50, 0.14),
                pt(0.82, 0.26),
                pt(0.79, 0.56),
                pt(0.50, 0.86),
                pt(0.21, 0.56),
                pt(0.18, 0.26),
                pt(0.50, 0.14),
            ];
            painter.add(egui::Shape::line(pts, st));
        }
        IconKind::Clipboard => {
            let body = Rect::from_min_max(pt(0.21, 0.23), pt(0.79, 0.85));
            painter.rect_stroke(body, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            let clip = Rect::from_min_max(pt(0.36, 0.15), pt(0.64, 0.27));
            painter.rect_filled(clip, CornerRadius::same(2), color);
            painter.line_segment([pt(0.34, 0.48), pt(0.66, 0.48)], st);
            painter.line_segment([pt(0.34, 0.66), pt(0.58, 0.66)], st);
        }
        IconKind::Collapse => {
            painter.line_segment([pt(0.24, 0.60), pt(0.50, 0.36)], st);
            painter.line_segment([pt(0.50, 0.36), pt(0.76, 0.60)], st);
        }
        IconKind::Expand => {
            painter.line_segment([pt(0.24, 0.38), pt(0.50, 0.62)], st);
            painter.line_segment([pt(0.50, 0.62), pt(0.76, 0.38)], st);
        }
        IconKind::Trash => {
            painter.line_segment([pt(0.20, 0.27), pt(0.80, 0.27)], st);
            painter.line_segment([pt(0.39, 0.17), pt(0.61, 0.17)], st);
            let bin = Rect::from_min_max(pt(0.26, 0.27), pt(0.74, 0.85));
            painter.rect_stroke(bin, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.42, 0.42), pt(0.42, 0.72)], st);
            painter.line_segment([pt(0.58, 0.42), pt(0.58, 0.72)], st);
        }
        IconKind::Upload => {
            painter.line_segment([pt(0.50, 0.68), pt(0.50, 0.20)], st);
            painter.line_segment([pt(0.33, 0.38), pt(0.50, 0.20)], st);
            painter.line_segment([pt(0.67, 0.38), pt(0.50, 0.20)], st);
            painter.line_segment([pt(0.20, 0.82), pt(0.80, 0.82)], st);
        }
        IconKind::Close => {
            painter.line_segment([pt(0.26, 0.26), pt(0.74, 0.74)], st);
            painter.line_segment([pt(0.74, 0.26), pt(0.26, 0.74)], st);
        }
        IconKind::Bolt => {
            let pts = vec![
                pt(0.56, 0.14),
                pt(0.25, 0.54),
                pt(0.50, 0.54),
                pt(0.44, 0.86),
                pt(0.75, 0.45),
                pt(0.50, 0.45),
                pt(0.56, 0.14),
            ];
            painter.add(egui::Shape::line(pts, st));
        }
        IconKind::VolumeOn => {
            let body = vec![
                pt(0.16, 0.39),
                pt(0.32, 0.39),
                pt(0.51, 0.22),
                pt(0.51, 0.78),
                pt(0.32, 0.61),
                pt(0.16, 0.61),
                pt(0.16, 0.39),
            ];
            painter.add(egui::Shape::line(body, st));
            painter.line_segment([pt(0.66, 0.37), pt(0.70, 0.50)], st);
            painter.line_segment([pt(0.70, 0.50), pt(0.66, 0.63)], st);
            painter.line_segment([pt(0.79, 0.28), pt(0.85, 0.50)], st);
            painter.line_segment([pt(0.85, 0.50), pt(0.79, 0.72)], st);
        }
        IconKind::VolumeOff => {
            let body = vec![
                pt(0.16, 0.39),
                pt(0.32, 0.39),
                pt(0.51, 0.22),
                pt(0.51, 0.78),
                pt(0.32, 0.61),
                pt(0.16, 0.61),
                pt(0.16, 0.39),
            ];
            painter.add(egui::Shape::line(body, st));
            painter.line_segment([pt(0.64, 0.38), pt(0.84, 0.62)], st);
            painter.line_segment([pt(0.84, 0.38), pt(0.64, 0.62)], st);
        }
        IconKind::Crosshair => {
            painter.circle_stroke(c, s * 0.26, st);
            painter.line_segment([pt(0.50, 0.14), pt(0.50, 0.30)], st);
            painter.line_segment([pt(0.50, 0.70), pt(0.50, 0.86)], st);
            painter.line_segment([pt(0.14, 0.50), pt(0.30, 0.50)], st);
            painter.line_segment([pt(0.70, 0.50), pt(0.86, 0.50)], st);
            painter.circle_filled(c, s * 0.055, color);
        }
        IconKind::Gamepad => {
            let body = Rect::from_min_max(pt(0.14, 0.29), pt(0.86, 0.73));
            painter.rect_stroke(body, CornerRadius::same((s * 0.20) as u8), st, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.26, 0.51), pt(0.41, 0.51)], st);
            painter.line_segment([pt(0.335, 0.435), pt(0.335, 0.585)], st);
            painter.circle_filled(pt(0.64, 0.56), s * 0.048, color);
            painter.circle_filled(pt(0.73, 0.46), s * 0.048, color);
        }
        IconKind::More => {
            let r = (s * 0.075).max(1.4);
            painter.circle_filled(pt(0.24, 0.50), r, color);
            painter.circle_filled(pt(0.50, 0.50), r, color);
            painter.circle_filled(pt(0.76, 0.50), r, color);
        }
        IconKind::EyeOff => {
            let top = vec![pt(0.14, 0.50), pt(0.34, 0.31), pt(0.66, 0.31), pt(0.86, 0.50)];
            let bot = vec![pt(0.14, 0.50), pt(0.34, 0.69), pt(0.66, 0.69), pt(0.86, 0.50)];
            painter.add(egui::Shape::line(top, st));
            painter.add(egui::Shape::line(bot, st));
            painter.circle_stroke(c, s * 0.10, st);
            painter.line_segment([pt(0.20, 0.80), pt(0.80, 0.20)], st);
        }
        IconKind::Disconnect => {
            painter.line_segment([pt(0.50, 0.17), pt(0.50, 0.47)], st);
            let r = s * 0.29;
            let segs = 16;
            let start = -0.95_f32;
            let end = std::f32::consts::TAU - 2.20_f32;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = start + (end - start) * (i as f32 / segs as f32);
                pts.push(c + Vec2::new(a.cos(), a.sin()) * r);
            }
            painter.add(egui::Shape::line(pts, st));
        }
        IconKind::Power => {
            painter.line_segment([pt(0.50, 0.15), pt(0.50, 0.48)], st);
            let arc_c = Pos2::new(c.x, c.y + s * 0.04);
            let r = s * 0.29;
            let segs = 18;
            let gap_half = 0.62_f32;
            let start = -std::f32::consts::FRAC_PI_2 + gap_half;
            let end = std::f32::consts::TAU - std::f32::consts::FRAC_PI_2 - gap_half;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = start + (end - start) * (i as f32 / segs as f32);
                pts.push(arc_c + Vec2::new(a.cos(), a.sin()) * r);
            }
            painter.add(egui::Shape::line(pts, st));
        }
        IconKind::Key => {
            painter.circle_stroke(pt(0.32, 0.50), s * 0.18, st);
            painter.line_segment([pt(0.50, 0.50), pt(0.86, 0.50)], st);
            painter.line_segment([pt(0.71, 0.50), pt(0.71, 0.68)], st);
            painter.line_segment([pt(0.83, 0.50), pt(0.83, 0.64)], st);
        }
        IconKind::Fullscreen => {
            // Four outward corner brackets
            painter.line_segment([pt(0.17, 0.37), pt(0.17, 0.17)], st);
            painter.line_segment([pt(0.17, 0.17), pt(0.37, 0.17)], st);
            painter.line_segment([pt(0.63, 0.17), pt(0.83, 0.17)], st);
            painter.line_segment([pt(0.83, 0.17), pt(0.83, 0.37)], st);
            painter.line_segment([pt(0.83, 0.63), pt(0.83, 0.83)], st);
            painter.line_segment([pt(0.83, 0.83), pt(0.63, 0.83)], st);
            painter.line_segment([pt(0.37, 0.83), pt(0.17, 0.83)], st);
            painter.line_segment([pt(0.17, 0.83), pt(0.17, 0.63)], st);
        }
        IconKind::FullscreenExit => {
            // Four inward corner brackets
            painter.line_segment([pt(0.17, 0.36), pt(0.36, 0.36)], st);
            painter.line_segment([pt(0.36, 0.36), pt(0.36, 0.17)], st);
            painter.line_segment([pt(0.64, 0.17), pt(0.64, 0.36)], st);
            painter.line_segment([pt(0.64, 0.36), pt(0.83, 0.36)], st);
            painter.line_segment([pt(0.83, 0.64), pt(0.64, 0.64)], st);
            painter.line_segment([pt(0.64, 0.64), pt(0.64, 0.83)], st);
            painter.line_segment([pt(0.36, 0.83), pt(0.36, 0.64)], st);
            painter.line_segment([pt(0.36, 0.64), pt(0.17, 0.64)], st);
        }
    }
}

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(18))
}

#[allow(clippy::too_many_arguments)]
fn painted_button(
    ui: &mut Ui,
    text: &str,
    font_size: f32,
    fg: Color32,
    bg: Color32,
    bg_hover: Color32,
    stroke: Stroke,
    stroke_hover: Stroke,
    min_w: f32,
    fixed_w: Option<f32>,
) -> Response {
    let enabled = ui.is_enabled();
    let eff_fg = if enabled {
        fg
    } else {
        fg.linear_multiply(0.55)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(font_size), eff_fg);
    let h = 32.0;
    let w = fixed_w.unwrap_or_else(|| (galley.size().x + 28.0).max(min_w));
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let hovered = enabled && resp.hovered();
    let fill = if !enabled {
        bg.linear_multiply(0.6)
    } else if resp.is_pointer_button_down_on() {
        bg_hover.linear_multiply(0.92)
    } else if hovered {
        bg_hover
    } else {
        bg
    };
    let border = if hovered { stroke_hover } else { stroke };
    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    if border.width > 0.0 {
        ui.painter()
            .rect_stroke(rect, CornerRadius::same(8), border, egui::StrokeKind::Inside);
    }
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, eff_fg);
    resp
}

pub fn primary_button(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    painted_button(
        ui,
        text,
        13.0,
        Color32::WHITE,
        p.accent,
        p.accent_hover,
        Stroke::NONE,
        Stroke::new(1.0_f32, p.accent_hover),
        64.0,
        None,
    )
}

pub fn primary_button_sized(
    ui: &mut Ui,
    p: &Palette,
    text: &str,
    width: f32,
    font_size: f32,
) -> Response {
    painted_button(
        ui,
        text,
        font_size,
        Color32::WHITE,
        p.accent,
        p.accent_hover,
        Stroke::NONE,
        Stroke::new(1.0_f32, p.accent_hover),
        0.0,
        Some(width),
    )
}

pub fn secondary_button(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    painted_button(
        ui,
        text,
        13.0,
        p.text_primary,
        p.bg_elevated,
        p.bg_hover,
        Stroke::new(1.0_f32, p.border),
        Stroke::new(1.0_f32, p.border_strong),
        56.0,
        None,
    )
}

pub fn secondary_button_sized(
    ui: &mut Ui,
    p: &Palette,
    text: &str,
    width: f32,
    font_size: f32,
) -> Response {
    painted_button(
        ui,
        text,
        font_size,
        p.text_primary,
        p.bg_elevated,
        p.bg_hover,
        Stroke::new(1.0_f32, p.border),
        Stroke::new(1.0_f32, p.border_strong),
        0.0,
        Some(width),
    )
}

pub fn danger_button(ui: &mut Ui, _p: &Palette, text: &str) -> Response {
    let base = Color32::from_rgb(220, 38, 38);
    let hover = Color32::from_rgb(239, 68, 68);
    painted_button(
        ui,
        text,
        13.0,
        Color32::WHITE,
        base,
        hover,
        Stroke::NONE,
        Stroke::new(1.0_f32, hover),
        56.0,
        None,
    )
}

pub fn icon_button(
    ui: &mut Ui,
    p: &Palette,
    kind: IconKind,
    color: Color32,
    size: f32,
    tooltip: &str,
) -> Response {
    compact_icon_button(ui, size + 12.0, size, None, p.bg_hover, kind, color, tooltip)
}

/// Square icon button with pixel-centered icon geometry (ideal for HUD capsules & card headers).
#[allow(clippy::too_many_arguments)]
pub fn compact_icon_button(
    ui: &mut Ui,
    box_size: f32,
    icon_size: f32,
    active_bg: Option<Color32>,
    hover_bg: Color32,
    kind: IconKind,
    color: Color32,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(box_size), Sense::click());
    if let Some(bg) = active_bg {
        ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), hover_bg);
    }
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
    paint_icon(ui.painter(), icon_rect, kind, color);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Mathematically centered status pill with dot + text galley sharing the same `center().y`.
pub fn status_pill(ui: &mut Ui, color: Color32, bg: Color32, text: &str) {
    let font = FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let pad_x = 9.0;
    let dot_d = 6.0;
    let gap = 6.0;
    let h = 22.0;
    let w = pad_x * 2.0 + dot_d + gap + galley.size().x;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(11), bg);
    ui.painter()
        .circle_filled(Pos2::new(rect.left() + pad_x + dot_d * 0.5, rect.center().y), dot_d * 0.5, color);
    let text_pos = Pos2::new(
        rect.left() + pad_x + dot_d + gap,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, color);
}

/// Mathematically centered OS badge.
pub fn os_badge(ui: &mut Ui, p: &Palette, os: &str) {
    let (label, color, bg) = match os.to_lowercase().as_str() {
        s if s.contains("mac") || s.contains("darwin") => {
            ("macOS", p.cyan, Color32::from_rgba_unmultiplied(56, 189, 248, 30))
        }
        s if s.contains("linux") => ("Linux", p.amber, p.amber_soft),
        s if s.contains("win") => ("Windows", p.accent_hover, p.accent_soft),
        _ => (os, p.text_secondary, p.bg_elevated),
    };
    pill_tag(ui, label, color, bg);
}

/// Compact pill tag with centered text (used for OS badges, GPU tags, counts).
pub fn pill_tag(ui: &mut Ui, text: &str, color: Color32, bg: Color32) {
    let font = FontId::proportional(11.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let pad_x = 7.0;
    let h = 20.0;
    let w = galley.size().x + pad_x * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    let text_pos = Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley(text_pos, galley, color);
}

pub fn toggle_switch(ui: &mut Ui, p: &Palette, on: &mut bool) -> Response {
    let desired = Vec2::new(38.0, 21.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let bg = if *on { p.accent } else { p.bg_hover };
    ui.painter().rect_filled(rect, CornerRadius::same(11), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(11),
        Stroke::new(1.0_f32, if *on { p.accent_hover } else { p.border_strong }),
        egui::StrokeKind::Inside,
    );
    let knob_x = egui::lerp((rect.left() + 10.5)..=(rect.right() - 10.5), t);
    ui.painter()
        .circle_filled(Pos2::new(knob_x, rect.center().y), 7.5, Color32::WHITE);
    resp
}

/// Unified segmented pill selector with exact tight width & height and guaranteed LTR order.
pub fn segmented_control<T: Copy + PartialEq>(
    ui: &mut Ui,
    p: &Palette,
    current: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let mut items = Vec::with_capacity(options.len());
    let mut total_w = 0.0_f32;
    let gap = 2.0_f32;
    let h = 24.0_f32;
    for &(val, label) in options {
        let active = *current == val;
        let text_color = if active { Color32::WHITE } else { p.text_secondary };
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), text_color);
        let w = (galley.size().x + 18.0).max(40.0);
        if !items.is_empty() {
            total_w += gap;
        }
        total_w += w;
        items.push((val, active, text_color, galley, w));
    }

    egui::Frame::new()
        .fill(p.bg_elevated)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            let (track_rect, track_resp) =
                ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
            let mut x = track_rect.left();
            for (idx, (val, active, text_color, galley, w)) in items.into_iter().enumerate() {
                let rect = Rect::from_min_size(Pos2::new(x, track_rect.top()), Vec2::new(w, h));
                let resp = ui.interact(
                    rect,
                    // Anchor each segment ID to track_resp.id so sibling controls never collide.
                    track_resp.id.with(idx),
                    Sense::click(),
                );
                if active {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), p.accent);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), p.bg_hover);
                }
                let pos = Pos2::new(
                    rect.center().x - galley.size().x * 0.5,
                    rect.center().y - galley.size().y * 0.5,
                );
                ui.painter().galley(pos, galley, text_color);
                if resp.clicked() && !active {
                    *current = val;
                    changed = true;
                }
                x += w + gap;
            }
        });
    changed
}

/// Aligned two-column settings row with vertically centered right-hand control.
pub fn setting_row(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    subtitle: Option<&str>,
    right: impl FnOnce(&mut Ui),
) {
    match subtitle {
        None => {
            row_center_h(ui, 32.0, |ui| {
                ui.label(RichText::new(title).size(13.5).strong().color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), right);
            });
        }
        Some(sub) => {
            ui.horizontal(|ui| {
                let total_w = ui.available_width();
                let left_resp = ui.vertical(|ui| {
                    ui.set_max_width((total_w * 0.56).max(120.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).size(13.5).strong().color(p.text_primary));
                    ui.label(RichText::new(sub).size(12.0).color(p.text_muted));
                });
                let row_h = left_resp.response.rect.height().max(32.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), row_h),
                    Layout::right_to_left(Align::Center),
                    right,
                );
            });
        }
    }
}

pub fn section_header(ui: &mut Ui, p: &Palette, title: &str, count: Option<usize>) {
    row_center(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(title).size(13.5).strong().color(p.text_secondary));
        if let Some(n) = count {
            pill_tag(ui, &format!("{n}"), p.text_muted, p.bg_elevated);
        }
    });
}

pub fn toast_banner(ctx: &egui::Context, p: &Palette, text: &str) {
    egui::Area::new(egui::Id::new("lanremote_toast"))
        .order(egui::Order::Tooltip)
        .fade_in(false)
        .anchor(Align2::RIGHT_BOTTOM, [-20.0, -20.0])
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(p.bg_elevated)
                .stroke(Stroke::new(1.0_f32, p.border_strong))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 9))
                .shadow(Shadow {
                    offset: [0, 6],
                    blur: 18,
                    spread: 0,
                    color: Color32::from_rgba_unmultiplied(0, 0, 0, 90),
                })
                .show(ui, |ui| {
                    row_center(ui, |ui| {
                        let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                        ui.painter().circle_filled(dr.center(), 3.5, p.green);
                        ui.label(RichText::new(text).size(12.5).color(p.text_primary));
                    });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::{segmented_control, setting_row};
    use crate::theme::Palette;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, Vec2};

    fn render_and_click(
        ctx: &egui::Context,
        p: &Palette,
        first: &mut u32,
        second: &mut u32,
        click_pos: Option<Pos2>,
    ) -> (Rect, Rect) {
        let mut rect_first = Rect::NOTHING;
        let mut rect_second = Rect::NOTHING;

        let mut run_pass = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
                events,
                ..Default::default()
            };
            ctx.begin_pass(input);
            egui::CentralPanel::default().show(ctx, |ui| {
                setting_row(ui, p, "First", None, |ui| {
                    let r = ui.scope(|ui| {
                        segmented_control(ui, p, first, &[(1, "A"), (2, "B")]);
                    });
                    rect_first = r.response.rect;
                });
                setting_row(ui, p, "Second", None, |ui| {
                    let r = ui.scope(|ui| {
                        segmented_control(ui, p, second, &[(1, "X"), (2, "Y")]);
                    });
                    rect_second = r.response.rect;
                });
            });
            let _ = ctx.end_pass();
        };

        if let Some(pos) = click_pos {
            run_pass(vec![Event::PointerMoved(pos)]);
            run_pass(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            run_pass(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        } else {
            run_pass(vec![]);
        }
        (rect_first, rect_second)
    }

    #[test]
    fn segmented_control_siblings_have_distinct_ids_and_both_respond_to_clicks() {
        let ctx = egui::Context::default();
        let p = Palette::dark();
        let mut first = 1u32;
        let mut second = 1u32;

        // First layout pass captures bounding rects for both sibling controls.
        let (r1, r2) = render_and_click(&ctx, &p, &mut first, &mut second, None);
        assert!(r1.width() > 40.0 && r2.width() > 40.0);

        // Click the second option ("B") in the FIRST control.
        let click_first = Pos2::new(r1.right() - 16.0, r1.center().y);
        render_and_click(&ctx, &p, &mut first, &mut second, Some(click_first));
        assert_eq!(first, 2, "first segmented_control should respond to click");
        assert_eq!(second, 1, "second segmented_control must remain unaffected");

        // Click the second option ("Y") in the SECOND control.
        let click_second = Pos2::new(r2.right() - 16.0, r2.center().y);
        render_and_click(&ctx, &p, &mut first, &mut second, Some(click_second));
        assert_eq!(first, 2, "first segmented_control must remain unchanged");
        assert_eq!(second, 2, "second segmented_control should respond to click");
    }
}
