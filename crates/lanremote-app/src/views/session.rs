use crate::i18n::Strings;
use crate::keymap::{egui_key_to_canonical, egui_key_to_vk, normalize_egui_key};
use crate::state::{ActiveSessionState, HudMode, LanRemoteApp, ResolutionPreset};
use crate::theme::Palette;
use crate::views::clipboard_files;
use crate::widgets::{self, IconKind};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Shadow,
    Stroke, TextureOptions, Vec2,
};
use lanremote_core::{AbrState, AppLanguage};
use lanremote_platform::{DisconnectHotkey, FramePixelData};
use lanremote_protocol::{InputEvent, KeyEvent, Modifiers, MouseButton, ResolutionMode, VideoCodec};

fn matches_session_hotkey(ev: &egui::Event, target: egui::Key) -> bool {
    matches!(
        ev,
        egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } if (*key == target || *physical_key == Some(target))
            && modifiers.alt
            && (modifiers.ctrl || modifiers.command)
    )
}

fn matches_disconnect_hotkey(ev: &egui::Event, hk: &DisconnectHotkey) -> bool {
    if !hk.is_valid() {
        return false;
    }
    let egui::Event::Key {
        key,
        physical_key,
        pressed: true,
        repeat: false,
        modifiers,
        ..
    } = ev
    else {
        return false;
    };
    if modifiers.mac_cmd
        || modifiers.ctrl != hk.ctrl
        || modifiers.shift != hk.shift
        || modifiers.alt != hk.alt
    {
        return false;
    }
    let norm = normalize_egui_key(*key, *physical_key);
    egui_key_to_canonical(norm) == Some(hk.key.as_str())
        || physical_key.and_then(egui_key_to_canonical) == Some(hk.key.as_str())
}

pub fn render(app: &mut LanRemoteApp, ctx: &egui::Context) {
    let p = app.palette();
    let s = app.tr();
    let lang = app.language;
    let approval_open = app.pending_approval.is_some();
    let mut want_disconnect = false;
    let mut remote_cursor_changed: Option<bool> = None;
    let mut codec_changed: Option<VideoCodec> = None;
    let mut sync_host_res_changed: Option<bool> = None;
    let mut fps_changed: Option<u32> = None;
    let mut bitrate_changed: Option<u32> = None;
    let mut auto_bitrate_changed: Option<bool> = None;

    let is_reconnecting = app
        .session
        .as_ref()
        .and_then(|s| s.reconnecting.as_ref())
        .is_some();
    let focused = ctx.input(|i| i.focused);
    let wants_kb = ctx.wants_keyboard_input();
    let fps_locked_now = app
        .session
        .as_ref()
        .map(|s| s.fps_mouse_lock)
        .unwrap_or(false);
    let toggle_fps_hotkey = !approval_open
        && !is_reconnecting
        && (!wants_kb || fps_locked_now)
        && ctx.input(|i| {
            i.events
                .iter()
                .any(|ev| matches_session_hotkey(ev, egui::Key::G))
        });
    let toggle_fs_hotkey = !approval_open
        && (!wants_kb || fps_locked_now)
        && ctx.input(|i| {
            i.events
                .iter()
                .any(|ev| matches_session_hotkey(ev, egui::Key::F))
        });
    let disconnect_hk = app.config.disconnect_hotkey.clone();
    let disconnect_hotkey_pressed = !approval_open
        && (!wants_kb || fps_locked_now)
        && ctx.input(|i| {
            i.events
                .iter()
                .any(|ev| matches_disconnect_hotkey(ev, &disconnect_hk))
        });
    if disconnect_hotkey_pressed {
        want_disconnect = true;
    }
    let esc_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut consumed_escape = false;

    if let Some(sess) = app.session.as_mut() {
        sess.last_overlay_rects.clear();
        sess.controller_resolution = detect_controller_resolution(ctx, sess.controller_resolution);
        // Keep session flag in sync if user toggles native OS fullscreen (e.g. macOS green traffic light).
        if let Some(os_fs) = ctx.input(|i| i.viewport().fullscreen) {
            if os_fs != sess.fullscreen_applied {
                sess.fullscreen = os_fs;
                sess.fullscreen_applied = os_fs;
            }
        }
        if toggle_fps_hotkey {
            sess.fps_mouse_lock = !sess.fps_mouse_lock;
            if sess.fps_mouse_lock {
                sess.show_hud_menu = false;
                sess.show_drawer = false;
            }
        }
        if toggle_fs_hotkey {
            sess.fullscreen = !sess.fullscreen;
        }
        if sess.fps_mouse_lock && (!focused || approval_open || sess.reconnecting.is_some()) {
            sess.fps_mouse_lock = false;
        }
        if sess.reconnecting.is_some() {
            sess.show_hud_menu = false;
        }
        if esc_pressed && sess.show_hud_menu {
            sess.show_hud_menu = false;
            consumed_escape = true;
        }
    }

    // Handle drag-and-drop file upload anywhere on the remote viewport
    let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|f| f.path.clone())
            .collect()
    });
    if !dropped.is_empty() && !is_reconnecting {
        if let Some(sess) = app.session.as_mut() {
            sess.client.send_files(dropped);
            sess.show_drawer = true;
        }
    }

    // Docked top bar mode (never overlaps remote OS top menu bar)
    let hud_mode = app
        .session
        .as_ref()
        .map(|s| s.hud_mode)
        .unwrap_or(HudMode::Floating);
    if hud_mode == HudMode::Docked {
        let docked_resp = egui::TopBottomPanel::top("remote_hud_docked")
            .exact_height(42.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_sidebar)
                    .stroke(Stroke::NONE)
                    .inner_margin(Margin::symmetric(14, 0)),
            )
            .show(ctx, |ui| {
                let bottom = ui.max_rect().bottom();
                ui.painter().line_segment(
                    [
                        egui::pos2(ui.max_rect().left() - 14.0, bottom),
                        egui::pos2(ui.max_rect().right() + 14.0, bottom),
                    ],
                    Stroke::new(1.0_f32, p.border),
                );
                if let Some(sess) = app.session.as_mut() {
                    let fps_locked = sess.fps_mouse_lock;
                    ui.add_enabled_ui(!fps_locked, |ui| {
                        render_docked_bar(sess, &p, s, ui, &mut want_disconnect);
                    });
                }
            });
        if let Some(sess) = app.session.as_mut() {
            sess.last_overlay_rects.push(docked_resp.response.rect);
        }
    }

    // Right-side drawer for Clipboard & File Transfer
    let show_drawer = app
        .session
        .as_ref()
        .map(|s| s.show_drawer && !s.fps_mouse_lock)
        .unwrap_or(false);
    if show_drawer {
        let recv_dir = app.config.receive_dir.clone();
        let rt = app.rt.clone();
        let picked_files_tx = app.picked_files_tx.clone();
        let drawer_resp = egui::SidePanel::right("clipboard_files_drawer")
            .exact_width(320.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_sidebar)
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                if let Some(sess) = app.session.as_mut() {
                    clipboard_files::render_drawer(
                        sess,
                        &p,
                        s,
                        lang,
                        &recv_dir,
                        &rt,
                        &picked_files_tx,
                        ui,
                    );
                }
            });
        if let Some(sess) = app.session.as_mut() {
            sess.last_overlay_rects.push(drawer_resp.response.rect);
        }
    }

    // Main GPU-accelerated remote screen viewport
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(Color32::BLACK))
        .show(ctx, |ui| {
            if let Some(sess) = app.session.as_mut() {
                render_viewport(
                    sess,
                    &p,
                    s,
                    ui,
                    ctx,
                    approval_open,
                    consumed_escape,
                    &disconnect_hk,
                );
            }
        });

    // Minimalist Floating Capsule HUD + on-demand More Popover
    if let Some(sess) = app.session.as_mut() {
        if !sess.fps_mouse_lock {
            match sess.hud_mode {
                HudMode::Floating => {
                    let area_resp = egui::Area::new(egui::Id::new("remote_hud_floating"))
                        .order(egui::Order::Foreground)
                        .fade_in(false)
                        .anchor(Align2::CENTER_TOP, [0.0, 10.0])
                        .show(ctx, |ui| {
                            egui::Frame::new()
                                .fill(p.hud_bg)
                                .stroke(Stroke::new(1.0_f32, p.hud_border))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(10, 5))
                                .shadow(Shadow {
                                    offset: [0, 8],
                                    blur: 24,
                                    spread: 0,
                                    color: Color32::from_rgba_unmultiplied(0, 0, 0, 145),
                                })
                                .show(ui, |ui| {
                                    render_minimal_capsule(sess, &p, s, ui, &mut want_disconnect);
                                });
                        });
                    sess.last_overlay_rects.push(area_resp.response.rect);
                }
                HudMode::Collapsed => {
                    let tel = sess.client.telemetry();
                    let dot_color = rtt_color(&p, tel.rtt_ms);
                    let (fps_i, rtt_i) = clamp_metric_values(tel.fps, tel.rtt_ms);
                    let area_resp = egui::Area::new(egui::Id::new("remote_hud_collapsed"))
                        .order(egui::Order::Foreground)
                        .fade_in(false)
                        .anchor(Align2::CENTER_TOP, [0.0, 6.0])
                        .show(ctx, |ui| {
                            let resp = egui::Frame::new()
                                .fill(p.hud_bg)
                                .stroke(Stroke::new(1.0_f32, p.hud_border))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    widgets::row_center_h(ui, 20.0, |ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let text_col = Color32::from_rgb(226, 232, 240);
                                        let _ = paint_fixed_metric_pill(
                                            ui,
                                            20.0,
                                            11.0,
                                            0.0,
                                            6.0,
                                            dot_color,
                                            text_col,
                                            Color32::from_rgb(160, 174, 192),
                                            text_col,
                                            Color32::TRANSPARENT,
                                            fps_i,
                                            rtt_i,
                                            Sense::hover(),
                                        );
                                        widgets::draw_icon(
                                            ui,
                                            IconKind::Expand,
                                            12.0,
                                            Color32::from_rgb(203, 213, 225),
                                        );
                                    });
                                })
                                .response;
                            if resp
                                .interact(Sense::click())
                                .on_hover_text(s.tooltip_expand_hud)
                                .clicked()
                            {
                                sess.hud_mode = HudMode::Floating;
                            }
                        });
                    sess.last_overlay_rects.push(area_resp.response.rect);
                }
                HudMode::Docked => {}
            }
        }

        if sess.show_hud_menu && !sess.fps_mouse_lock && sess.hud_mode != HudMode::Collapsed {
            let anchor_y = if sess.hud_mode == HudMode::Docked {
                50.0
            } else {
                64.0
            };
            let mut out = MorePopoverOut {
                remote_cursor_changed: &mut remote_cursor_changed,
                codec_changed: &mut codec_changed,
                sync_host_res_changed: &mut sync_host_res_changed,
                fps_changed: &mut fps_changed,
                bitrate_changed: &mut bitrate_changed,
                auto_bitrate_changed: &mut auto_bitrate_changed,
            };
            render_more_popover(sess, &p, s, lang, ctx, anchor_y, &mut out);
        }

        if render_reconnect_overlay(sess, &p, lang, ctx) {
            want_disconnect = true;
        }

        if sess.fps_mouse_lock {
            egui::Area::new(egui::Id::new("fps_lock_hint"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .anchor(Align2::CENTER_BOTTOM, [0.0, -14.0])
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(p.hud_bg)
                        .stroke(Stroke::new(1.0_f32, p.accent))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            widgets::row_center(ui, |ui| {
                                widgets::draw_icon(ui, IconKind::Crosshair, 13.0, p.accent_hover);
                                ui.label(
                                    RichText::new(s.fps_lock_hint)
                                        .size(12.0)
                                        .color(Color32::WHITE),
                                );
                            });
                        });
                });
        }
    }

    if let Some(sess) = app.session.as_mut() {
        if sess.fps_mouse_lock {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if sess.fps_mouse_lock != sess.fps_lock_applied {
            sess.fps_lock_applied = sess.fps_mouse_lock;
            if sess.fps_mouse_lock {
                sess.show_hud_menu = false;
                sess.show_drawer = false;
                sess.pointer_dragging = false;
                sess.fps_last_pointer_pos = None;
                sess.fps_warp_skip_frames = 2;
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                let center = sess
                    .last_image_rect
                    .map(|r| r.center())
                    .unwrap_or_else(|| ctx.screen_rect().center());
                // CRITICAL ORDER (macOS): CursorPosition MUST precede CursorGrab::Locked,
                // because winit's macOS set_cursor_position re-associates mouse & cursor.
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(center));
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(
                    crate::state::fps_cursor_grab_mode(),
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
                ctx.set_cursor_icon(egui::CursorIcon::None);
                // Keep host cursor compositing enabled while local cursor is hidden so desktop/menus stay visible.
                sess.client
                    .set_show_remote_cursor(sess.effective_show_remote_cursor());
                ctx.request_repaint();
            } else {
                sess.release_fps_held_buttons();
                sess.fps_last_pointer_pos = None;
                sess.fps_warp_skip_frames = 0;
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
                ctx.set_cursor_icon(egui::CursorIcon::Default);
                sess.client
                    .set_show_remote_cursor(sess.effective_show_remote_cursor());
                ctx.request_repaint();
            }
        }
        if sess.fullscreen != sess.fullscreen_applied {
            sess.fullscreen_applied = sess.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(sess.fullscreen));
        }
    }

    if let Some(enabled) = remote_cursor_changed {
        app.config.remote_cursor_mode = enabled;
        app.save_config();
    }
    if let Some(codec) = codec_changed {
        app.config.video_codec = codec;
        app.save_config();
    }
    if let Some(enabled) = sync_host_res_changed {
        app.config.sync_host_resolution = enabled;
        app.save_config();
    }
    if let Some(fps) = fps_changed {
        app.config.default_fps = fps;
        app.save_config();
    }
    if let Some(br) = bitrate_changed {
        app.config.default_bitrate_kbps = br;
        app.save_config();
    }
    if let Some(auto_br) = auto_bitrate_changed {
        app.config.auto_bitrate = auto_br;
        app.save_config();
    }

    if want_disconnect {
        app.disconnect_session();
    }
}

fn clamp_metric_values(fps: f32, rtt_ms: f32) -> (u32, u32) {
    let fps_i = fps.max(0.0).round().min(999.0) as u32;
    let rtt_i = rtt_ms.max(0.0).round().min(999.0) as u32;
    (fps_i, rtt_i)
}

/// Paint a fixed-width metric readout sized for `"999 FPS · 999 ms"` so the HUD capsule never jitters.
#[allow(clippy::too_many_arguments)]
fn paint_fixed_metric_pill(
    ui: &mut egui::Ui,
    height: f32,
    font_size: f32,
    pad_x: f32,
    dot_d: f32,
    dot_color: Color32,
    fps_color: Color32,
    sep_color: Color32,
    rtt_color: Color32,
    bg_color: Color32,
    fps_i: u32,
    rtt_i: u32,
    sense: Sense,
) -> egui::Response {
    let mono = egui::FontId::monospace(font_size);
    let prop = egui::FontId::proportional(font_size);
    let fps_slot_w = ui
        .painter()
        .layout_no_wrap("999 FPS".to_string(), mono.clone(), fps_color)
        .size()
        .x;
    let sep_gal = ui.painter().layout_no_wrap("·".to_string(), prop, sep_color);
    let rtt_slot_w = ui
        .painter()
        .layout_no_wrap("999 ms".to_string(), mono.clone(), rtt_color)
        .size()
        .x;
    let fps_gal = ui
        .painter()
        .layout_no_wrap(format!("{fps_i} FPS"), mono.clone(), fps_color);
    let rtt_gal = ui
        .painter()
        .layout_no_wrap(format!("{rtt_i} ms"), mono, rtt_color);

    let gap = 6.0;
    let pill_w =
        (pad_x * 2.0 + dot_d + gap + fps_slot_w + gap + sep_gal.size().x + gap + rtt_slot_w).ceil();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(pill_w, height), sense);
    if bg_color.a() > 0 {
        ui.painter().rect_filled(rect, CornerRadius::same(10), bg_color);
    }

    let cy = rect.center().y;
    let mut x = rect.left() + pad_x;
    ui.painter()
        .circle_filled(Pos2::new(x + dot_d * 0.5, cy), dot_d * 0.5, dot_color);
    x += dot_d + gap;
    // Right-align values inside fixed slots so unit labels ("FPS", "ms") stay anchored.
    let fps_x = x + (fps_slot_w - fps_gal.size().x).max(0.0);
    ui.painter()
        .galley(Pos2::new(fps_x, cy - fps_gal.size().y * 0.5), fps_gal, fps_color);
    x += fps_slot_w + gap;
    let sep_w = sep_gal.size().x;
    ui.painter()
        .galley(Pos2::new(x, cy - sep_gal.size().y * 0.5), sep_gal, sep_color);
    x += sep_w + gap;
    let rtt_x = x + (rtt_slot_w - rtt_gal.size().x).max(0.0);
    ui.painter()
        .galley(Pos2::new(rtt_x, cy - rtt_gal.size().y * 0.5), rtt_gal, rtt_color);
    resp
}

fn rtt_color(p: &Palette, rtt_ms: f32) -> Color32 {
    if rtt_ms <= 8.0 {
        p.green
    } else if rtt_ms <= 25.0 {
        p.amber
    } else {
        p.red
    }
}

fn hud_divider(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 16.0), Sense::hover());
    ui.painter()
        .line_segment([rect.center_top(), rect.center_bottom()], Stroke::new(1.0_f32, color));
}

fn render_reconnect_overlay(
    sess: &mut ActiveSessionState,
    p: &Palette,
    lang: AppLanguage,
    ctx: &egui::Context,
) -> bool {
    let Some(recon) = sess.reconnecting.as_ref() else {
        return false;
    };
    let s = crate::i18n::strings(lang);
    let status_line =
        s.reconnecting_status(lang, recon.attempt.max(1), recon.live_remaining_secs());
    // Delegate to `localize_disconnect_reason` so known Simplified Chinese transport reasons are
    // translated in En/ZhHant while unmapped non-ASCII strings are still omitted.
    let reason_line = crate::i18n::localize_disconnect_reason(lang, &recon.last_disconnect_reason);
    let retry_notify = std::sync::Arc::clone(&recon.retry_notify);
    let mut want_disconnect = false;

    let overlay_resp = egui::Area::new(egui::Id::new("session_reconnect_overlay"))
        .order(egui::Order::Tooltip)
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            widgets::card_frame(p)
                .shadow(Shadow {
                    offset: [0, 12],
                    blur: 28,
                    spread: 0,
                    color: Color32::from_rgba_unmultiplied(0, 0, 0, 170),
                })
                .show(ui, |ui| {
                    ui.set_width(330.0);
                    widgets::row_center(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.add(egui::Spinner::new().size(16.0).color(p.amber));
                        ui.label(
                            RichText::new(s.reconnecting_title)
                                .size(15.0)
                                .strong()
                                .color(p.text_primary),
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new(status_line).size(12.5).color(p.text_secondary));
                    if let Some(reason) = reason_line {
                        ui.add_space(2.0);
                        ui.label(RichText::new(reason).size(11.5).color(p.text_muted));
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::danger_button(ui, p, s.btn_disconnect).clicked() {
                                want_disconnect = true;
                            }
                            if widgets::primary_button(ui, p, s.retry_now).clicked() {
                                retry_notify.notify_one();
                            }
                        });
                    });
                });
        });
    sess.last_overlay_rects.push(overlay_resp.response.rect);
    want_disconnect
}

fn render_minimal_capsule(
    sess: &mut ActiveSessionState,
    p: &Palette,
    s: &Strings,
    ui: &mut egui::Ui,
    want_disconnect: &mut bool,
) {
    let tel = sess.client.telemetry();
    let is_reconnecting = sess.reconnecting.is_some();
    let hud_text = Color32::from_rgb(241, 245, 249);
    let hud_muted = Color32::from_rgb(160, 174, 192);
    let hud_disabled = Color32::from_rgba_unmultiplied(160, 174, 192, 90);
    let mut_hover = if is_reconnecting {
        Color32::TRANSPARENT
    } else {
        p.hud_hover
    };
    let dot = rtt_color(p, tel.rtt_ms);

    let (fps_i, rtt_i) = clamp_metric_values(tel.fps, tel.rtt_ms);

    widgets::row_center_h(ui, 28.0, |ui| {
        ui.spacing_mut().item_spacing.x = 5.0;

        // Fixed-width metric pill sized for "999 FPS · 999 ms" aligned with the 28x28 icon buttons.
        let metric_resp = paint_fixed_metric_pill(
            ui,
            28.0,
            11.5,
            10.0,
            6.5,
            dot,
            hud_text,
            hud_muted,
            dot,
            Color32::from_rgba_unmultiplied(255, 255, 255, 12),
            fps_i,
            rtt_i,
            Sense::hover(),
        );
        if metric_resp.hovered() {
            let host_label = sess
                .host_info
                .as_ref()
                .map(|h| h.device_name.as_str())
                .unwrap_or("Remote");
            let hover_detail = if tel.width > 0 {
                format!("{host_label}\n{}×{} · {fps_i} FPS · {rtt_i} ms", tel.width, tel.height)
            } else {
                host_label.to_string()
            };
            metric_resp.on_hover_text(hover_detail);
        }

        ui.add_space(2.0);
        hud_divider(ui, p.hud_divider);
        ui.add_space(2.0);

        // Disable session-mutating actions while reconnecting so clicks cannot flash popovers or
        // send commands on the disconnected client; local window/drawer/disconnect controls stay active.
        let audio_icon = if sess.audio_enabled {
            IconKind::VolumeOn
        } else {
            IconKind::VolumeOff
        };
        if ui
            .add_enabled_ui(!is_reconnecting, |ui| {
                widgets::compact_icon_button(
                    ui,
                    28.0,
                    15.0,
                    None,
                    mut_hover,
                    audio_icon,
                    if is_reconnecting {
                        hud_disabled
                    } else if sess.audio_enabled {
                        p.green
                    } else {
                        hud_muted
                    },
                    if sess.audio_enabled {
                        s.tooltip_audio_on
                    } else {
                        s.tooltip_audio_off
                    },
                )
            })
            .inner
            .clicked()
            && !is_reconnecting
        {
            sess.audio_enabled = !sess.audio_enabled;
            sess.snapshot.audio_enabled = sess.audio_enabled;
            sess.client.set_audio_enabled(sess.audio_enabled);
        }

        if ui
            .add_enabled_ui(!is_reconnecting, |ui| {
                widgets::compact_icon_button(
                    ui,
                    28.0,
                    15.0,
                    (!is_reconnecting && sess.fps_mouse_lock).then_some(p.accent_soft),
                    mut_hover,
                    IconKind::Crosshair,
                    if is_reconnecting {
                        hud_disabled
                    } else if sess.fps_mouse_lock {
                        p.accent_hover
                    } else {
                        hud_text
                    },
                    s.tooltip_fps_lock,
                )
            })
            .inner
            .clicked()
            && !is_reconnecting
        {
            sess.fps_mouse_lock = !sess.fps_mouse_lock;
            if sess.fps_mouse_lock {
                sess.show_hud_menu = false;
                sess.show_drawer = false;
            }
        }

        if ui
            .add_enabled_ui(!is_reconnecting, |ui| {
                widgets::compact_icon_button(
                    ui,
                    28.0,
                    15.0,
                    (!is_reconnecting && sess.privacy_active)
                        .then_some(Color32::from_rgba_unmultiplied(220, 38, 38, 200)),
                    mut_hover,
                    IconKind::EyeOff,
                    if is_reconnecting {
                        hud_disabled
                    } else if sess.privacy_active {
                        Color32::WHITE
                    } else {
                        hud_text
                    },
                    if sess.privacy_active {
                        s.tooltip_privacy_on
                    } else {
                        s.tooltip_privacy_off
                    },
                )
            })
            .inner
            .clicked()
            && !is_reconnecting
        {
            let next_priv = !sess.privacy_active;
            sess.snapshot.privacy_blackout = Some((next_priv, sess.block_local_input));
            sess.client
                .set_privacy_blackout(next_priv, sess.block_local_input);
        }

        let has_badge = !sess.pending_offers.is_empty()
            || sess.transfers.values().any(|t| !t.finished);
        let clip_btn = widgets::compact_icon_button(
            ui,
            28.0,
            15.0,
            sess.show_drawer.then_some(p.accent_soft),
            p.hud_hover,
            IconKind::Clipboard,
            if sess.show_drawer {
                p.accent_hover
            } else {
                hud_text
            },
            s.tooltip_clipboard_drawer,
        );
        if has_badge {
            ui.painter().circle_filled(
                egui::pos2(clip_btn.rect.right() - 5.0, clip_btn.rect.top() + 5.0),
                3.2,
                p.cyan,
            );
        }
        if clip_btn.clicked() {
            sess.show_drawer = !sess.show_drawer;
        }

        let fs_icon = if sess.fullscreen {
            IconKind::FullscreenExit
        } else {
            IconKind::Fullscreen
        };
        if widgets::compact_icon_button(
            ui,
            28.0,
            15.0,
            sess.fullscreen.then_some(p.accent_soft),
            p.hud_hover,
            fs_icon,
            if sess.fullscreen {
                p.accent_hover
            } else {
                hud_text
            },
            if sess.fullscreen {
                s.tooltip_fullscreen_exit
            } else {
                s.tooltip_fullscreen_enter
            },
        )
        .clicked()
        {
            sess.fullscreen = !sess.fullscreen;
        }

        if ui
            .add_enabled_ui(!is_reconnecting, |ui| {
                widgets::compact_icon_button(
                    ui,
                    28.0,
                    15.0,
                    (!is_reconnecting && sess.show_hud_menu).then_some(p.accent_soft),
                    mut_hover,
                    IconKind::More,
                    if is_reconnecting {
                        hud_disabled
                    } else if sess.show_hud_menu {
                        p.accent_hover
                    } else {
                        hud_text
                    },
                    s.tooltip_more_menu,
                )
            })
            .inner
            .clicked()
            && !is_reconnecting
        {
            sess.show_hud_menu = !sess.show_hud_menu;
        }

        ui.add_space(2.0);
        hud_divider(ui, p.hud_divider);
        ui.add_space(2.0);

        if widgets::compact_icon_button(
            ui,
            28.0,
            14.0,
            None,
            p.hud_hover,
            IconKind::Collapse,
            hud_muted,
            s.tooltip_collapse_hud,
        )
        .clicked()
        {
            sess.show_hud_menu = false;
            sess.hud_mode = HudMode::Collapsed;
        }

        if widgets::compact_icon_button(
            ui,
            28.0,
            15.0,
            Some(Color32::from_rgba_unmultiplied(220, 38, 38, 48)),
            Color32::from_rgba_unmultiplied(220, 38, 38, 120),
            IconKind::Disconnect,
            p.red,
            s.tooltip_disconnect,
        )
        .clicked()
        {
            *want_disconnect = true;
        }
    });
}

fn render_docked_bar(
    sess: &mut ActiveSessionState,
    p: &Palette,
    s: &Strings,
    ui: &mut egui::Ui,
    want_disconnect: &mut bool,
) {
    let tel = sess.client.telemetry();
    let is_reconnecting = sess.reconnecting.is_some();
    let docked_disabled = Color32::from_rgba_unmultiplied(148, 163, 184, 95);
    let mut_hover = if is_reconnecting {
        Color32::TRANSPARENT
    } else {
        p.bg_hover
    };
    let dot = rtt_color(p, tel.rtt_ms);
    let host_label = sess
        .host_info
        .as_ref()
        .map(|h| h.device_name.clone())
        .unwrap_or_else(|| "Remote".to_string());

    widgets::row_center(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
        ui.painter().circle_filled(dr.center(), 3.4, dot);
        ui.label(RichText::new(host_label).strong().size(13.0).color(p.text_primary));
        let (fps_i, rtt_i) = clamp_metric_values(tel.fps, tel.rtt_ms);
        widgets::pill_tag(
            ui,
            &format!("{fps_i:>3} FPS · {rtt_i:>3} ms"),
            dot,
            p.bg_elevated,
        );
        if tel.width > 0 {
            ui.label(
                RichText::new(format!("{}×{}", tel.width, tel.height))
                    .size(11.5)
                    .monospace()
                    .color(p.text_muted),
            );
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            if widgets::danger_button(ui, p, s.btn_disconnect).clicked() {
                *want_disconnect = true;
            }
            if ui
                .add_enabled_ui(!is_reconnecting, |ui| {
                    widgets::compact_icon_button(
                        ui,
                        28.0,
                        15.0,
                        (!is_reconnecting && sess.show_hud_menu).then_some(p.accent_soft),
                        mut_hover,
                        IconKind::More,
                        if is_reconnecting {
                            docked_disabled
                        } else if sess.show_hud_menu {
                            p.accent_hover
                        } else {
                            p.text_secondary
                        },
                        s.tooltip_more_menu,
                    )
                })
                .inner
                .clicked()
                && !is_reconnecting
            {
                sess.show_hud_menu = !sess.show_hud_menu;
            }
            let fs_icon = if sess.fullscreen {
                IconKind::FullscreenExit
            } else {
                IconKind::Fullscreen
            };
            if widgets::compact_icon_button(
                ui,
                28.0,
                15.0,
                sess.fullscreen.then_some(p.accent_soft),
                p.bg_hover,
                fs_icon,
                if sess.fullscreen {
                    p.accent_hover
                } else {
                    p.text_secondary
                },
                if sess.fullscreen {
                    s.tooltip_fullscreen_exit
                } else {
                    s.tooltip_fullscreen_enter
                },
            )
            .clicked()
            {
                sess.fullscreen = !sess.fullscreen;
            }
            let has_badge = !sess.pending_offers.is_empty()
                || sess.transfers.values().any(|t| !t.finished);
            let clip_btn = widgets::compact_icon_button(
                ui,
                28.0,
                15.0,
                sess.show_drawer.then_some(p.accent_soft),
                p.bg_hover,
                IconKind::Clipboard,
                if sess.show_drawer {
                    p.accent_hover
                } else {
                    p.text_secondary
                },
                s.tooltip_clipboard_drawer,
            );
            if has_badge {
                ui.painter().circle_filled(
                    egui::pos2(clip_btn.rect.right() - 5.0, clip_btn.rect.top() + 5.0),
                    3.2,
                    p.cyan,
                );
            }
            if clip_btn.clicked() {
                sess.show_drawer = !sess.show_drawer;
            }
            if ui
                .add_enabled_ui(!is_reconnecting, |ui| {
                    widgets::compact_icon_button(
                        ui,
                        28.0,
                        15.0,
                        (!is_reconnecting && sess.privacy_active).then_some(p.red_soft),
                        mut_hover,
                        IconKind::EyeOff,
                        if is_reconnecting {
                            docked_disabled
                        } else if sess.privacy_active {
                            p.red
                        } else {
                            p.text_secondary
                        },
                        if sess.privacy_active {
                            s.tooltip_privacy_on
                        } else {
                            s.tooltip_privacy_off
                        },
                    )
                })
                .inner
                .clicked()
                && !is_reconnecting
            {
                let next_priv = !sess.privacy_active;
                sess.snapshot.privacy_blackout = Some((next_priv, sess.block_local_input));
                sess.client
                    .set_privacy_blackout(next_priv, sess.block_local_input);
            }
            if ui
                .add_enabled_ui(!is_reconnecting, |ui| {
                    widgets::compact_icon_button(
                        ui,
                        28.0,
                        15.0,
                        (!is_reconnecting && sess.fps_mouse_lock).then_some(p.accent_soft),
                        mut_hover,
                        IconKind::Crosshair,
                        if is_reconnecting {
                            docked_disabled
                        } else if sess.fps_mouse_lock {
                            p.accent_hover
                        } else {
                            p.text_secondary
                        },
                        s.tooltip_fps_lock,
                    )
                })
                .inner
                .clicked()
                && !is_reconnecting
            {
                sess.fps_mouse_lock = !sess.fps_mouse_lock;
                if sess.fps_mouse_lock {
                    sess.show_hud_menu = false;
                    sess.show_drawer = false;
                }
            }
            let audio_icon = if sess.audio_enabled {
                IconKind::VolumeOn
            } else {
                IconKind::VolumeOff
            };
            if ui
                .add_enabled_ui(!is_reconnecting, |ui| {
                    widgets::compact_icon_button(
                        ui,
                        28.0,
                        15.0,
                        None,
                        mut_hover,
                        audio_icon,
                        if is_reconnecting {
                            docked_disabled
                        } else if sess.audio_enabled {
                            p.green
                        } else {
                            p.text_muted
                        },
                        if sess.audio_enabled {
                            s.tooltip_audio_on
                        } else {
                            s.tooltip_audio_off
                        },
                    )
                })
                .inner
                .clicked()
                && !is_reconnecting
            {
                sess.audio_enabled = !sess.audio_enabled;
                sess.snapshot.audio_enabled = sess.audio_enabled;
                sess.client.set_audio_enabled(sess.audio_enabled);
            }
        });
    });
}

/// Clamp resolution proportionally into the encoder-safe 3840x2160 ceiling before sanitizing.
fn clamp_aspect_preserving_resolution(width: u32, height: u32) -> (u32, u32) {
    const MAX_W: f64 = 3840.0;
    const MAX_H: f64 = 2160.0;
    let mut w = width.max(1) as f64;
    let mut h = height.max(1) as f64;
    if w > MAX_W || h > MAX_H {
        let scale = (MAX_W / w).min(MAX_H / h);
        w = (w * scale).round();
        h = (h * scale).round();
    }
    lanremote_protocol::sanitize_resolution(w as u32, h as u32)
}

fn detect_controller_resolution(ctx: &egui::Context, fallback: (u32, u32)) -> (u32, u32) {
    let raw = ctx
        .input(|i| {
            let vp = i.viewport();
            vp.monitor_size.map(|sz| {
                let scale = vp
                    .native_pixels_per_point
                    .unwrap_or(i.pixels_per_point)
                    .max(1.0);
                (
                    (sz.x * scale).round().max(0.0) as u32,
                    (sz.y * scale).round().max(0.0) as u32,
                )
            })
        })
        .filter(|&(w, h)| w >= 320 && h >= 240)
        .unwrap_or(fallback);
    clamp_aspect_preserving_resolution(raw.0, raw.1)
}

fn apply_current_resolution(sess: &mut ActiveSessionState) {
    let mode = match sess.resolution_preset {
        ResolutionPreset::Host => Some(ResolutionMode::Native),
        ResolutionPreset::Controller => {
            let (w, h) = clamp_aspect_preserving_resolution(
                sess.controller_resolution.0,
                sess.controller_resolution.1,
            );
            Some(ResolutionMode::Custom {
                width: w,
                height: h,
                apply_host_mode: sess.apply_host_mode,
            })
        }
        ResolutionPreset::P720 => Some(ResolutionMode::Custom {
            width: 1280,
            height: 720,
            apply_host_mode: sess.apply_host_mode,
        }),
        ResolutionPreset::P1080 => Some(ResolutionMode::Custom {
            width: 1920,
            height: 1080,
            apply_host_mode: sess.apply_host_mode,
        }),
        ResolutionPreset::P1440 => Some(ResolutionMode::Custom {
            width: 2560,
            height: 1440,
            apply_host_mode: sess.apply_host_mode,
        }),
        ResolutionPreset::P2160 => Some(ResolutionMode::Custom {
            width: 3840,
            height: 2160,
            apply_host_mode: sess.apply_host_mode,
        }),
        ResolutionPreset::Custom => match (
            sess.custom_width.trim().parse::<u32>(),
            sess.custom_height.trim().parse::<u32>(),
        ) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => {
                let (cw, ch) = clamp_aspect_preserving_resolution(w, h);
                Some(ResolutionMode::Custom {
                    width: cw,
                    height: ch,
                    apply_host_mode: sess.apply_host_mode,
                })
            }
            _ => None,
        },
    };
    if let Some(m) = mode {
        sess.snapshot.resolution_mode = m.clone();
        sess.client.set_resolution(m);
    }
}

struct MorePopoverOut<'a> {
    remote_cursor_changed: &'a mut Option<bool>,
    codec_changed: &'a mut Option<VideoCodec>,
    sync_host_res_changed: &'a mut Option<bool>,
    fps_changed: &'a mut Option<u32>,
    bitrate_changed: &'a mut Option<u32>,
    auto_bitrate_changed: &'a mut Option<bool>,
}

fn render_more_popover(
    sess: &mut ActiveSessionState,
    p: &Palette,
    s: &Strings,
    lang: AppLanguage,
    ctx: &egui::Context,
    anchor_y: f32,
    out: &mut MorePopoverOut<'_>,
) {
    let tel = sess.client.telemetry();
    let host_label = sess
        .host_info
        .as_ref()
        .map(|h| h.device_name.clone())
        .unwrap_or_else(|| "Remote".to_string());

    egui::Area::new(egui::Id::new("remote_hud_popover"))
        .order(egui::Order::Tooltip)
        .fade_in(false)
        .anchor(Align2::CENTER_TOP, [0.0, anchor_y])
        .show(ctx, |ui| {
            widgets::card_frame(p)
                .shadow(Shadow {
                    offset: [0, 12],
                    blur: 28,
                    spread: 0,
                    color: Color32::from_rgba_unmultiplied(0, 0, 0, 140),
                })
                .show(ui, |ui| {
                ui.set_width(340.0);

                // Popover header
                widgets::row_center(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(host_label)
                                .size(14.5)
                                .strong()
                                .color(p.text_primary),
                        );
                        let sub = if tel.width > 0 {
                            let codec_tag = if sess.video_codec == VideoCodec::H265AnnexB {
                                "H.265"
                            } else {
                                "H.264"
                            };
                            format!("{}×{} · {:.0} FPS · {codec_tag}", tel.width, tel.height, tel.fps)
                        } else {
                            s.host_running_pill.to_string()
                        };
                        ui.label(RichText::new(sub).size(11.0).color(p.text_muted));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(
                            ui,
                            p,
                            IconKind::Close,
                            p.text_muted,
                            13.0,
                            s.tooltip_close,
                        )
                        .clicked()
                        {
                            sess.show_hud_menu = false;
                        }
                    });
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);

                // Resolution section
                let res_hint = match sess.resolution_preset {
                    ResolutionPreset::Host => sess
                        .displays
                        .iter()
                        .find(|d| d.id == sess.active_display_id)
                        .or_else(|| sess.displays.first())
                        .map(|d| (d.width, d.height))
                        .filter(|&(w, h)| w > 0 && h > 0),
                    ResolutionPreset::Controller => Some(sess.controller_resolution),
                    _ => None,
                };
                widgets::row_center(ui, |ui| {
                    ui.label(RichText::new(s.menu_resolution).size(12.0).color(p.text_muted));
                    if let Some((hw, hh)) = res_hint {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{hw}×{hh}"))
                                    .size(11.0)
                                    .monospace()
                                    .color(p.text_muted),
                            );
                        });
                    }
                });
                ui.add_space(6.0);
                let mut preset = sess.resolution_preset;
                if widgets::segmented_control(
                    ui,
                    p,
                    &mut preset,
                    &[
                        (ResolutionPreset::Host, s.menu_res_host),
                        (ResolutionPreset::Controller, s.menu_res_controller),
                    ],
                ) {
                    sess.resolution_preset = preset;
                    apply_current_resolution(sess);
                }
                ui.add_space(4.0);
                let mut preset2 = sess.resolution_preset;
                if widgets::segmented_control(
                    ui,
                    p,
                    &mut preset2,
                    &[
                        (ResolutionPreset::P720, "720P"),
                        (ResolutionPreset::P1080, "1080P"),
                        (ResolutionPreset::P1440, "1440P"),
                        (ResolutionPreset::P2160, "4K"),
                        (ResolutionPreset::Custom, s.menu_res_custom),
                    ],
                ) {
                    sess.resolution_preset = preset2;
                    if preset2 != ResolutionPreset::Custom {
                        apply_current_resolution(sess);
                    }
                }

                if sess.resolution_preset == ResolutionPreset::Custom {
                    ui.add_space(6.0);
                    widgets::row_center(ui, |ui| {
                        let w_resp = ui.add_sized(
                            [64.0, 28.0],
                            egui::TextEdit::singleline(&mut sess.custom_width)
                                .vertical_align(egui::Align::Center)
                                .font(egui::TextStyle::Monospace),
                        );
                        ui.label(RichText::new("×").color(p.text_muted));
                        let h_resp = ui.add_sized(
                            [64.0, 28.0],
                            egui::TextEdit::singleline(&mut sess.custom_height)
                                .vertical_align(egui::Align::Center)
                                .font(egui::TextStyle::Monospace),
                        );
                        let enter = (w_resp.lost_focus() || h_resp.lost_focus())
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if widgets::primary_button(ui, p, s.btn_apply).clicked() || enter {
                            apply_current_resolution(sess);
                        }
                    });
                }

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.menu_sync_host_mode, None, |ui| {
                    if widgets::toggle_switch(ui, p, &mut sess.apply_host_mode).changed() {
                        *out.sync_host_res_changed = Some(sess.apply_host_mode);
                        apply_current_resolution(sess);
                    }
                });

                // Multi-monitor selector
                if sess.displays.len() > 1 {
                    ui.add_space(8.0);
                    widgets::setting_row(ui, p, s.menu_display, None, |ui| {
                        egui::ComboBox::from_id_salt("popover_disp_selector")
                            .width(120.0)
                            .selected_text(s.display_label(lang, sess.active_display_id))
                            .show_ui(ui, |ui| {
                                for d in sess.displays.clone() {
                                    if ui
                                        .selectable_value(
                                            &mut sess.active_display_id,
                                            d.id,
                                            format!("{} ({}×{})", d.name, d.width, d.height),
                                        )
                                        .clicked()
                                    {
                                        sess.snapshot.active_display_id = d.id;
                                        sess.snapshot.display_explicitly_selected = true;
                                        sess.client.select_display(d.id);
                                    }
                                }
                            });
                    });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                // Audio volume slider (slider left, percentage right)
                widgets::setting_row(ui, p, s.menu_audio_vol, None, |ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", sess.audio_volume * 100.0))
                            .size(11.5)
                            .monospace()
                            .color(p.text_muted),
                    );
                    if ui
                        .add(
                            egui::Slider::new(&mut sess.audio_volume, 0.0..=1.5)
                                .show_value(false),
                        )
                        .changed()
                    {
                        sess.snapshot.audio_volume = sess.audio_volume;
                        sess.client.set_audio_volume(sess.audio_volume);
                    }
                });

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.settings_fps, None, |ui| {
                    let mut fps = sess.target_fps;
                    if widgets::segmented_control(
                        ui,
                        p,
                        &mut fps,
                        &[(30, "30"), (60, "60"), (120, "120")],
                    ) {
                        sess.target_fps = fps;
                        sess.snapshot.target_fps = fps;
                        sess.client.set_fps(fps);
                        *out.fps_changed = Some(fps);
                    }
                });

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.auto_bitrate_label, None, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if widgets::toggle_switch(ui, p, &mut sess.auto_bitrate).changed() {
                        sess.snapshot.auto_bitrate = sess.auto_bitrate;
                        sess.client.set_auto_bitrate(sess.auto_bitrate);
                        *out.auto_bitrate_changed = Some(sess.auto_bitrate);
                    }
                    if sess.auto_bitrate {
                        let eff_kbps = if tel.target_bitrate_kbps > 0 {
                            tel.target_bitrate_kbps
                        } else {
                            sess.target_bitrate_kbps
                        };
                        let ceil_m = sess.target_bitrate_kbps / 1000;
                        let abr_badge = if eff_kbps % 1000 == 0 {
                            format!("{} / {}M", eff_kbps / 1000, ceil_m)
                        } else {
                            format!("{:.1} / {}M", eff_kbps as f32 / 1000.0, ceil_m)
                        };
                        let (badge_fg, badge_bg) = match tel.abr_state {
                            AbrState::Healthy | AbrState::IdleHold => (p.green, p.green_soft),
                            AbrState::PreCongested => (p.amber, p.amber_soft),
                            AbrState::Congested => (p.red, p.red_soft),
                        };
                        widgets::pill_tag(ui, &abr_badge, badge_fg, badge_bg);
                    }
                });

                ui.add_space(8.0);
                let bitrate_label = if sess.auto_bitrate {
                    s.max_bitrate_label
                } else {
                    s.settings_bitrate
                };
                widgets::setting_row(ui, p, bitrate_label, None, |ui| {
                    let mut br = sess.target_bitrate_kbps;
                    if widgets::segmented_control(
                        ui,
                        p,
                        &mut br,
                        &[
                            (6_000, "6M"),
                            (12_000, "12M"),
                            (20_000, "20M"),
                            (30_000, "30M"),
                            (50_000, "50M"),
                            (80_000, "80M"),
                        ],
                    ) {
                        sess.target_bitrate_kbps = br;
                        sess.snapshot.target_bitrate_kbps = br;
                        sess.client.set_bitrate(br);
                        *out.bitrate_changed = Some(br);
                    }
                });

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.menu_codec, None, |ui| {
                    let mut codec = sess.video_codec;
                    if widgets::segmented_control(
                        ui,
                        p,
                        &mut codec,
                        &[
                            (VideoCodec::H264AnnexB, "H.264"),
                            (VideoCodec::H265AnnexB, "H.265"),
                        ],
                    ) {
                        sess.video_codec = codec;
                        sess.snapshot.video_codec = codec;
                        sess.client.set_video_codec(codec);
                        *out.codec_changed = Some(codec);
                    }
                });

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.menu_remote_cursor, None, |ui| {
                    if widgets::toggle_switch(ui, p, &mut sess.remote_cursor_mode).changed() {
                        sess.snapshot.remote_cursor_mode = sess.remote_cursor_mode;
                        sess.client
                            .set_show_remote_cursor(sess.effective_show_remote_cursor());
                        *out.remote_cursor_changed = Some(sess.remote_cursor_mode);
                    }
                });

                ui.add_space(8.0);
                widgets::setting_row(ui, p, s.menu_block_local_input, None, |ui| {
                    if widgets::toggle_switch(ui, p, &mut sess.block_local_input).changed() {
                        if let Some((en, _)) = sess.snapshot.privacy_blackout {
                            sess.snapshot.privacy_blackout = Some((en, sess.block_local_input));
                        }
                        if sess.privacy_active {
                            sess.snapshot.privacy_blackout = Some((true, sess.block_local_input));
                            sess.client
                                .set_privacy_blackout(true, sess.block_local_input);
                        }
                    }
                });

                ui.add_space(8.0);
                let (gp_text, gp_color, gp_bg) = if !sess.gamepad_host_supported {
                    (s.gp_unsupported, p.amber, p.amber_soft)
                } else if tel.gamepad_connected {
                    (s.gp_connected, p.green, p.green_soft)
                } else {
                    (s.gp_ready, p.text_muted, p.bg_elevated)
                };
                widgets::row_center_h(ui, 24.0, |ui| {
                    widgets::icon_label(
                        ui,
                        IconKind::Gamepad,
                        15.0,
                        gp_color,
                        s.menu_gamepad,
                        13.5,
                        p.text_primary,
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        widgets::status_pill(ui, gp_color, gp_bg, gp_text);
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                widgets::setting_row(ui, p, s.menu_hud_mode, None, |ui| {
                    let mut mode = sess.hud_mode;
                    if widgets::segmented_control(
                        ui,
                        p,
                        &mut mode,
                        &[
                            (HudMode::Floating, s.hud_floating),
                            (HudMode::Docked, s.hud_docked),
                            (HudMode::Collapsed, s.hud_collapsed),
                        ],
                    ) {
                        sess.hud_mode = mode;
                        if mode == HudMode::Collapsed {
                            sess.show_hud_menu = false;
                        }
                    }
                });
            });
        });
}

fn render_viewport(
    sess: &mut ActiveSessionState,
    p: &Palette,
    s: &Strings,
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    approval_open: bool,
    consumed_escape: bool,
    disconnect_hotkey: &DisconnectHotkey,
) {
    sess.frame_wake_pending
        .store(false, std::sync::atomic::Ordering::Release);
    let latest_seq = sess.client.latest_frame_seq();
    if latest_seq > sess.last_uploaded_seq {
        if let Some(frame) = sess.client.take_latest_frame() {
            match frame.data {
                FramePixelData::CpuRgba(rgba) => {
                    let color_img = ColorImage::from_rgba_unmultiplied(
                        [frame.width as usize, frame.height as usize],
                        &rgba,
                    );
                    match sess.texture.as_mut() {
                        Some(tex) => tex.set(color_img, TextureOptions::LINEAR),
                        None => {
                            sess.texture = Some(ctx.load_texture(
                                "remote_screen",
                                color_img,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }
                    sess.latest_cpu_nv12 = None;
                    #[cfg(target_os = "macos")]
                    {
                        sess.latest_nv12 = None;
                    }
                }
                FramePixelData::CpuNv12(nv12) => {
                    let upload_seq = sess.upload_seq_offset.saturating_add(latest_seq);
                    sess.latest_cpu_nv12 = Some((nv12, frame.width, frame.height, upload_seq));
                    #[cfg(target_os = "macos")]
                    {
                        sess.latest_nv12 = None;
                    }
                }
                #[cfg(target_os = "macos")]
                FramePixelData::MacosNv12(surface) => {
                    sess.latest_nv12 = Some((surface, frame.width, frame.height));
                    sess.latest_cpu_nv12 = None;
                }
            }
            sess.last_uploaded_seq = latest_seq;
        }
    }

    let avail = ui.available_size();
    let ppp = ctx.pixels_per_point();

    #[cfg(target_os = "macos")]
    let frame_size: Option<Vec2> = sess
        .latest_nv12
        .as_ref()
        .map(|(_, w, h)| Vec2::new(*w as f32, *h as f32))
        .or_else(|| {
            sess.latest_cpu_nv12
                .as_ref()
                .map(|(_, w, h, _)| Vec2::new(*w as f32, *h as f32))
        })
        .or_else(|| sess.texture.as_ref().map(|t| t.size_vec2()));
    #[cfg(not(target_os = "macos"))]
    let frame_size: Option<Vec2> = sess
        .latest_cpu_nv12
        .as_ref()
        .map(|(_, w, h, _)| Vec2::new(*w as f32, *h as f32))
        .or_else(|| sess.texture.as_ref().map(|t| t.size_vec2()));

    let Some(tex_size) = frame_size else {
        if sess.reconnecting.is_some() {
            let (rect, _) = ui.allocate_exact_size(avail, Sense::hover());
            ui.painter().rect_filled(
                rect,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(0, 0, 0, 115),
            );
            return;
        }
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                widgets::draw_icon(ui, IconKind::Monitor, 32.0, p.text_muted);
                ui.add_space(10.0);
                ui.label(
                    RichText::new(s.waiting_first_frame)
                        .size(14.5)
                        .color(p.text_muted),
                );
            });
        });
        return;
    };

    let safe_ppp = ppp.max(1.0);
    let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).max(0.01);
    let mut draw_w_px = tex_size.x * scale * safe_ppp;
    let mut draw_h_px = tex_size.y * scale * safe_ppp;
    // Snap near-1:1 frames to exact texel dimensions to eliminate resampling blur on text.
    if (draw_w_px - tex_size.x).abs() <= 1.5 && (draw_h_px - tex_size.y).abs() <= 1.5 {
        draw_w_px = tex_size.x;
        draw_h_px = tex_size.y;
    } else {
        draw_w_px = draw_w_px.round().max(1.0);
        draw_h_px = draw_h_px.round().max(1.0);
    }
    let draw_size = Vec2::new(draw_w_px / safe_ppp, draw_h_px / safe_ppp);
    let (rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
    let raw_rect = Rect::from_center_size(rect.center(), draw_size);
    let snapped_min = Pos2::new(
        (raw_rect.left() * safe_ppp).round() / safe_ppp,
        (raw_rect.top() * safe_ppp).round() / safe_ppp,
    );
    let image_rect = Rect::from_min_size(snapped_min, draw_size);
    sess.last_image_rect = Some(image_rect);

    #[cfg(target_os = "macos")]
    if let Some((surf, w, h)) = sess.latest_nv12.as_ref() {
        ui.painter().add(eframe::egui_wgpu::Callback::new_paint_callback(
            image_rect,
            crate::nv12_renderer::Nv12PaintCallback {
                surface: surf.clone(),
                width: *w,
                height: *h,
            },
        ));
    } else if let Some((nv12, w, h, seq)) = sess.latest_cpu_nv12.as_ref() {
        ui.painter().add(eframe::egui_wgpu::Callback::new_paint_callback(
            image_rect,
            crate::nv12_renderer::CpuNv12PaintCallback {
                frame: nv12.clone(),
                width: *w,
                height: *h,
                seq: *seq,
            },
        ));
    } else if let Some(tex) = sess.texture.as_ref() {
        ui.painter().image(
            tex.id(),
            image_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    #[cfg(not(target_os = "macos"))]
    if let Some((nv12, w, h, seq)) = sess.latest_cpu_nv12.as_ref() {
        ui.painter().add(eframe::egui_wgpu::Callback::new_paint_callback(
            image_rect,
            crate::nv12_renderer::CpuNv12PaintCallback {
                frame: nv12.clone(),
                width: *w,
                height: *h,
                seq: *seq,
            },
        ));
    } else if let Some(tex) = sess.texture.as_ref() {
        ui.painter().image(
            tex.id(),
            image_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    if sess.reconnecting.is_some() {
        // 45% dark translucent backdrop over frozen last frame while silent auto-reconnect runs.
        ui.painter().rect_filled(
            image_rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(0, 0, 0, 115),
        );
        sess.rel_sent_this_frame = false;
        return;
    }

    let focused = ctx.input(|i| i.focused);
    // Do not leak input to host while the More popover or approval modal is open.
    if sess.fps_mouse_lock {
        ctx.set_cursor_icon(egui::CursorIcon::None);
        if sess.fps_lock_applied && focused && !approval_open && !sess.rel_sent_this_frame {
            let sens = sess.fps_sensitivity;
            ctx.input(|i| {
                let mut rel = Vec2::ZERO;
                for ev in &i.events {
                    if let egui::Event::MouseMoved(delta) = ev {
                        rel += *delta;
                    }
                }
                if rel == Vec2::ZERO && sess.fps_warp_skip_frames == 0 {
                    rel = i.pointer.delta();
                }
                sess.fps_warp_skip_frames = sess.fps_warp_skip_frames.saturating_sub(1);
                if rel != Vec2::ZERO {
                    sess.client.send_input(InputEvent::MouseMoveRelative {
                        dx: rel.x * sens * ppp,
                        dy: rel.y * sens * ppp,
                    });
                }
                for egui_btn in [
                    egui::PointerButton::Primary,
                    egui::PointerButton::Secondary,
                    egui::PointerButton::Middle,
                    egui::PointerButton::Extra1,
                    egui::PointerButton::Extra2,
                ] {
                    let wire_btn = crate::state::egui_pointer_btn_to_wire(egui_btn);
                    let bit = crate::state::mouse_btn_bit(wire_btn);
                    if i.pointer.button_pressed(egui_btn) {
                        sess.fps_held_buttons |= bit;
                        sess.client.send_input(InputEvent::MouseButtonRelative {
                            button: wire_btn,
                            pressed: true,
                        });
                    }
                    if i.pointer.button_released(egui_btn) {
                        sess.fps_held_buttons &= !bit;
                        sess.client.send_input(InputEvent::MouseButtonRelative {
                            button: wire_btn,
                            pressed: false,
                        });
                    }
                }
                let scroll = i.raw_scroll_delta;
                if scroll != Vec2::ZERO {
                    sess.client.send_input(InputEvent::MouseWheel {
                        dx: scroll.x,
                        dy: scroll.y,
                    });
                }
            });
        }
    } else if !sess.fps_mouse_lock && !sess.show_hud_menu && !approval_open {
        let (any_down, any_pressed, latest_pos) = ctx.input(|i| {
            (
                i.pointer.any_down(),
                i.pointer.any_pressed(),
                i.pointer.latest_pos(),
            )
        });
        let was_dragging = sess.pointer_dragging;
        if !focused || !any_down {
            sess.pointer_dragging = false;
        } else if any_pressed && response.hovered() {
            if let Some(p) = latest_pos {
                if image_rect.contains(p) {
                    sess.pointer_dragging = true;
                }
            }
        }
        let pointer_pos = response
            .hover_pos()
            .or_else(|| (response.dragged() || sess.pointer_dragging || was_dragging).then_some(latest_pos).flatten());
        if let Some(pos) = pointer_pos {
            if sess.remote_cursor_mode && (image_rect.contains(pos) || response.dragged() || sess.pointer_dragging) {
                ctx.set_cursor_icon(egui::CursorIcon::None);
            }
            let norm_x = ((pos.x - image_rect.left()) / image_rect.width()).clamp(0.0, 1.0);
            let norm_y = ((pos.y - image_rect.top()) / image_rect.height()).clamp(0.0, 1.0);

            let moved = sess
                .last_mouse_norm
                .map(|(lx, ly)| (norm_x - lx).abs() > 1e-4 || (norm_y - ly).abs() > 1e-4)
                .unwrap_or(true);
            if moved {
                let elapsed = sess.last_mouse_send_at.map(|t| t.elapsed());
                let window = std::time::Duration::from_millis(2);
                if elapsed.map(|e| e >= window).unwrap_or(true) {
                    sess.last_mouse_send_at = Some(std::time::Instant::now());
                    sess.last_mouse_norm = Some((norm_x, norm_y));
                    sess.perf_mouse_tx += 1;
                    sess.client
                        .send_input(InputEvent::MouseMove { norm_x, norm_y });
                } else {
                    ctx.request_repaint_after(
                        window.saturating_sub(elapsed.unwrap_or_default()),
                    );
                }
            }

            let inside_image = image_rect.contains(pos);
            let allow_press_or_wheel = inside_image;
            for (egui_btn, wire_btn) in [
                (egui::PointerButton::Primary, MouseButton::Left),
                (egui::PointerButton::Secondary, MouseButton::Right),
                (egui::PointerButton::Middle, MouseButton::Middle),
            ] {
                if allow_press_or_wheel && ctx.input(|i| i.pointer.button_pressed(egui_btn)) {
                    sess.client.send_input(InputEvent::MouseButton {
                        norm_x,
                        norm_y,
                        button: wire_btn,
                        pressed: true,
                    });
                }
                if (inside_image || sess.pointer_dragging || was_dragging)
                    && ctx.input(|i| i.pointer.button_released(egui_btn))
                {
                    sess.client.send_input(InputEvent::MouseButton {
                        norm_x,
                        norm_y,
                        button: wire_btn,
                        pressed: false,
                    });
                }
            }

            if allow_press_or_wheel {
                let scroll = ctx.input(|i| i.raw_scroll_delta);
                if scroll != Vec2::ZERO {
                    sess.client.send_input(InputEvent::MouseWheel {
                        dx: scroll.x,
                        dy: scroll.y,
                    });
                }
            }
        }
    }
    sess.rel_sent_this_frame = false;

    let forward_kb = focused
        && !approval_open
        && !sess.show_hud_menu
        && (sess.fps_mouse_lock || !ctx.wants_keyboard_input());
    if forward_kb {
        ctx.input(|i| {
            let cmd_mods = Modifiers {
                shift: false,
                ctrl: !cfg!(target_os = "macos"),
                alt: false,
                meta: cfg!(target_os = "macos"),
            };
            for ev in &i.events {
                match ev {
                    egui::Event::Key {
                        key,
                        physical_key,
                        pressed,
                        modifiers,
                        ..
                    } => {
                        let norm_key = normalize_egui_key(*key, *physical_key);
                        if consumed_escape && norm_key == egui::Key::Escape {
                            continue;
                        }
                        if (matches!(norm_key, egui::Key::G | egui::Key::F)
                            || matches!(*physical_key, Some(egui::Key::G | egui::Key::F)))
                            && modifiers.alt
                            && (modifiers.ctrl || modifiers.command)
                        {
                            continue;
                        }
                        if disconnect_hotkey.is_valid()
                            && !modifiers.mac_cmd
                            && modifiers.ctrl == disconnect_hotkey.ctrl
                            && modifiers.shift == disconnect_hotkey.shift
                            && modifiers.alt == disconnect_hotkey.alt
                            && (egui_key_to_canonical(norm_key)
                                == Some(disconnect_hotkey.key.as_str())
                                || physical_key.and_then(egui_key_to_canonical)
                                    == Some(disconnect_hotkey.key.as_str()))
                        {
                            continue;
                        }
                        let Some(vk) = egui_key_to_vk(norm_key) else {
                            continue;
                        };
                        let logical_key = format!("{norm_key:?}");
                        if *pressed {
                            sess.pressed_keys.insert(logical_key.clone(), vk);
                        } else {
                            sess.pressed_keys.remove(&logical_key);
                        }
                        sess.client.send_input(InputEvent::Key(KeyEvent {
                            logical_key,
                            vk_code: vk,
                            pressed: *pressed,
                            modifiers: Modifiers {
                                shift: modifiers.shift,
                                ctrl: modifiers.ctrl,
                                alt: modifiers.alt,
                                meta: modifiers.mac_cmd,
                            },
                        }));
                    }
                    // egui-winit intercepts Ctrl/Cmd+C/X/V into semantic clipboard events.
                    egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => {
                        let egui_k = match ev {
                            egui::Event::Copy => egui::Key::C,
                            egui::Event::Cut => egui::Key::X,
                            egui::Event::Paste(_) => egui::Key::V,
                            _ => unreachable!(),
                        };
                        if let Some(vk) = egui_key_to_vk(egui_k) {
                            let logical_key = format!("{egui_k:?}");
                            sess.client.send_input(InputEvent::Key(KeyEvent {
                                logical_key: logical_key.clone(),
                                vk_code: vk,
                                pressed: true,
                                modifiers: cmd_mods,
                            }));
                            sess.client.send_input(InputEvent::Key(KeyEvent {
                                logical_key,
                                vk_code: vk,
                                pressed: false,
                                modifiers: cmd_mods,
                            }));
                        }
                    }
                    _ => {}
                }
            }
        });
    } else if !sess.pressed_keys.is_empty() {
        let held = std::mem::take(&mut sess.pressed_keys);
        for (logical_key, vk_code) in held {
            sess.client.send_input(InputEvent::Key(KeyEvent {
                logical_key,
                vk_code,
                pressed: false,
                modifiers: Modifiers::default(),
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_aspect_preserving_resolution, matches_disconnect_hotkey, matches_session_hotkey,
    };
    use lanremote_platform::DisconnectHotkey;

    #[test]
    fn clamp_aspect_preserving_resolution_scales_over_4k_and_evens() {
        assert_eq!(clamp_aspect_preserving_resolution(1920, 1080), (1920, 1080));
        assert_eq!(clamp_aspect_preserving_resolution(3456, 2234), (3342, 2160));
        assert_eq!(clamp_aspect_preserving_resolution(5120, 2880), (3840, 2160));
        assert_eq!(clamp_aspect_preserving_resolution(1921, 1081), (1920, 1080));
        assert_eq!(clamp_aspect_preserving_resolution(100, 100), (320, 240));
    }

    #[test]
    fn matches_session_hotkey_supports_physical_key_and_rejects_others() {
        let ctrl_alt = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let cmd_alt = egui::Modifiers {
            command: true,
            alt: true,
            ..Default::default()
        };
        let ctrl_only = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let ev_logical = egui::Event::Key {
            key: egui::Key::G,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: ctrl_alt,
        };
        assert!(matches_session_hotkey(&ev_logical, egui::Key::G));
        assert!(!matches_session_hotkey(&ev_logical, egui::Key::F));

        // macOS Option+G may report a non-G logical key while keeping physical_key = Some(Key::G).
        let ev_physical = egui::Event::Key {
            key: egui::Key::C,
            physical_key: Some(egui::Key::G),
            pressed: true,
            repeat: false,
            modifiers: cmd_alt,
        };
        assert!(matches_session_hotkey(&ev_physical, egui::Key::G));

        let ev_repeat = egui::Event::Key {
            key: egui::Key::G,
            physical_key: Some(egui::Key::G),
            pressed: true,
            repeat: true,
            modifiers: ctrl_alt,
        };
        assert!(!matches_session_hotkey(&ev_repeat, egui::Key::G));

        let ev_missing_alt = egui::Event::Key {
            key: egui::Key::G,
            physical_key: Some(egui::Key::G),
            pressed: true,
            repeat: false,
            modifiers: ctrl_only,
        };
        assert!(!matches_session_hotkey(&ev_missing_alt, egui::Key::G));
    }

    #[test]
    fn matches_disconnect_hotkey_handles_default_physical_key_and_modifiers() {
        let default_hk = DisconnectHotkey::default();
        let all_mods = egui::Modifiers {
            ctrl: true,
            shift: true,
            alt: true,
            ..Default::default()
        };
        let ev_default = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: all_mods,
        };
        assert!(matches_disconnect_hotkey(&ev_default, &default_hk));

        // Extra mac_cmd must not match.
        let ev_with_cmd = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                mac_cmd: true,
                ..all_mods
            },
        };
        assert!(!matches_disconnect_hotkey(&ev_with_cmd, &default_hk));

        // Missing shift must not match.
        let ev_missing_shift = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                shift: false,
                ..all_mods
            },
        };
        assert!(!matches_disconnect_hotkey(&ev_missing_shift, &default_hk));

        // Custom hotkey supports physical_key fallback when macOS Option remaps logical key.
        let custom_hk = DisconnectHotkey {
            ctrl: true,
            shift: false,
            alt: true,
            key: "Q".into(),
        };
        let ev_opt_q = egui::Event::Key {
            key: egui::Key::C,
            physical_key: Some(egui::Key::Q),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
        };
        assert!(matches_disconnect_hotkey(&ev_opt_q, &custom_hk));
        assert!(!matches_disconnect_hotkey(&ev_opt_q, &default_hk));
    }
}
