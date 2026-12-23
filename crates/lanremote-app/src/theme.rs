use egui::{Color32, CornerRadius, Shadow, Stroke, Visuals};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub fn from_bool(dark: bool) -> Self {
        if dark {
            Self::Dark
        } else {
            Self::Light
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Complete layered design token palette supporting Dark (Linear/Parsec) and Light (macOS) modes.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub bg_canvas: Color32,
    pub bg_sidebar: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub bg_hover: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub cyan: Color32,
    pub green: Color32,
    pub green_soft: Color32,
    pub amber: Color32,
    pub amber_soft: Color32,
    pub red: Color32,
    pub red_soft: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub scrim: Color32,
    pub hud_bg: Color32,
    pub hud_border: Color32,
    pub hud_divider: Color32,
    pub hud_hover: Color32,
}

impl Palette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg_canvas: Color32::from_rgb(10, 13, 18),
            bg_sidebar: Color32::from_rgb(14, 18, 25),
            bg_surface: Color32::from_rgb(20, 25, 35),
            bg_elevated: Color32::from_rgb(28, 35, 49),
            bg_hover: Color32::from_rgb(36, 44, 62),
            border: Color32::from_rgba_unmultiplied(148, 163, 184, 34),
            border_strong: Color32::from_rgba_unmultiplied(148, 163, 184, 64),
            accent: Color32::from_rgb(99, 102, 241),
            accent_hover: Color32::from_rgb(129, 140, 248),
            accent_soft: Color32::from_rgba_unmultiplied(99, 102, 241, 42),
            cyan: Color32::from_rgb(56, 189, 248),
            green: Color32::from_rgb(52, 211, 153),
            green_soft: Color32::from_rgba_unmultiplied(52, 211, 153, 34),
            amber: Color32::from_rgb(251, 191, 36),
            amber_soft: Color32::from_rgba_unmultiplied(251, 191, 36, 36),
            red: Color32::from_rgb(248, 113, 113),
            red_soft: Color32::from_rgba_unmultiplied(239, 68, 68, 42),
            text_primary: Color32::from_rgb(241, 245, 249),
            text_secondary: Color32::from_rgb(203, 213, 225),
            text_muted: Color32::from_rgb(130, 142, 162),
            scrim: Color32::from_rgba_unmultiplied(4, 7, 12, 168),
            hud_bg: Color32::from_rgba_unmultiplied(15, 20, 28, 232),
            hud_border: Color32::from_rgba_unmultiplied(148, 163, 184, 56),
            hud_divider: Color32::from_rgba_unmultiplied(148, 163, 184, 52),
            hud_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg_canvas: Color32::from_rgb(244, 246, 250),
            bg_sidebar: Color32::from_rgb(236, 239, 245),
            bg_surface: Color32::from_rgb(255, 255, 255),
            bg_elevated: Color32::from_rgb(241, 245, 249),
            bg_hover: Color32::from_rgb(226, 232, 240),
            border: Color32::from_rgba_unmultiplied(15, 23, 42, 22),
            border_strong: Color32::from_rgba_unmultiplied(15, 23, 42, 46),
            accent: Color32::from_rgb(79, 70, 229),
            accent_hover: Color32::from_rgb(99, 102, 241),
            accent_soft: Color32::from_rgba_unmultiplied(79, 70, 229, 26),
            cyan: Color32::from_rgb(2, 132, 199),
            green: Color32::from_rgb(16, 185, 129),
            green_soft: Color32::from_rgba_unmultiplied(16, 185, 129, 28),
            amber: Color32::from_rgb(217, 119, 6),
            amber_soft: Color32::from_rgba_unmultiplied(217, 119, 6, 28),
            red: Color32::from_rgb(220, 38, 38),
            red_soft: Color32::from_rgba_unmultiplied(220, 38, 38, 24),
            text_primary: Color32::from_rgb(15, 23, 42),
            text_secondary: Color32::from_rgb(51, 65, 85),
            text_muted: Color32::from_rgb(100, 116, 139),
            scrim: Color32::from_rgba_unmultiplied(15, 23, 42, 92),
            hud_bg: Color32::from_rgba_unmultiplied(15, 20, 28, 232),
            hud_border: Color32::from_rgba_unmultiplied(148, 163, 184, 56),
            hud_divider: Color32::from_rgba_unmultiplied(148, 163, 184, 52),
            hud_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    let p = Palette::for_mode(mode);
    let mut visuals = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.window_fill = p.bg_surface;
    visuals.panel_fill = p.bg_canvas;
    visuals.faint_bg_color = p.bg_elevated;
    visuals.extreme_bg_color = if p.is_dark {
        Color32::from_rgb(12, 16, 23)
    } else {
        Color32::from_rgb(248, 250, 252)
    };
    visuals.override_text_color = Some(p.text_primary);
    visuals.window_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.window_shadow = Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, if p.is_dark { 110 } else { 32 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, if p.is_dark { 90 } else { 24 }),
    };

    visuals.widgets.noninteractive.bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_secondary);

    visuals.widgets.inactive.bg_fill = p.bg_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);

    visuals.widgets.hovered.bg_fill = p.bg_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent_hover);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    // `strong_text_color()` reads `widgets.active.fg_stroke.color` in egui 0.31;
    // keep it tied to `text_primary` so Light Mode `.strong()` titles stay visible.
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text_primary);

    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    visuals.menu_corner_radius = CornerRadius::same(10);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(16);
    style.spacing.interact_size = egui::vec2(36.0, 28.0);
    style.interaction.tooltip_delay = 0.25;
    ctx.set_style(style);
}
