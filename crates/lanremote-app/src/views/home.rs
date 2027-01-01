use crate::state::{AuthInputMode, EditMacDialogState, HomeTab, LanRemoteApp};
use crate::theme::{Palette, ThemeMode};
use crate::widgets::{self, IconKind};
use egui::{Align2, Color32, CornerRadius, FontId, Margin, Pos2, RichText, Sense, Stroke, Vec2};
use lanremote_core::AppLanguage;
use lanremote_platform::{DisconnectHotkey, GpuPreference, NvencPreset, PrivacyDisplayMode};
use lanremote_protocol::VideoCodec;

fn format_pin(pin: &str) -> String {
    if pin.len() == 6 {
        format!("{} {}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

pub fn render(app: &mut LanRemoteApp, ctx: &egui::Context) {
    let p = app.palette();

    egui::SidePanel::left("nav_sidebar")
        .resizable(false)
        .exact_width(232.0)
        .frame(
            egui::Frame::new()
                .fill(p.bg_sidebar)
                .stroke(Stroke::NONE)
                .inner_margin(Margin::symmetric(14, 16)),
        )
        .show(ctx, |ui| {
            render_sidebar(app, ctx, &p, ui);
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(p.bg_canvas)
                .inner_margin(Margin::symmetric(28, 24)),
        )
        .show(ctx, |ui| {
            let panel_left = ui.max_rect().left() - 28.0;
            ui.painter().line_segment(
                [
                    egui::pos2(panel_left, ui.max_rect().top() - 24.0),
                    egui::pos2(panel_left, ui.max_rect().bottom() + 24.0),
                ],
                Stroke::new(1.0_f32, p.border),
            );

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match app.active_tab {
                    HomeTab::Devices => render_devices_tab(app, &p, ui),
                    HomeTab::Host => render_host_tab(app, ctx, &p, ui),
                    HomeTab::Settings => render_settings_tab(app, &p, ui),
                });
        });

    render_connect_dialog(app, ctx, &p);
    render_edit_mac_dialog(app, ctx, &p);
}

fn render_sidebar(app: &mut LanRemoteApp, ctx: &egui::Context, p: &Palette, ui: &mut egui::Ui) {
    let s = app.tr();

    // Brand lockup aligned strictly on center midline
    widgets::row_center(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        widgets::draw_icon(ui, IconKind::Logo, 30.0, p.accent);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            widgets::row_center(ui, |ui| {
                ui.label(
                    RichText::new("LANRemote")
                        .size(16.0)
                        .strong()
                        .color(p.text_primary),
                );
            });
            ui.label(RichText::new(s.brand_subtitle).size(11.0).color(p.text_muted));
        });
    });

    ui.add_space(22.0);

    let total_devices = app.config.saved_peers.len() + app.discovered_devices.len();
    if nav_item(
        ui,
        p,
        IconKind::Devices,
        s.nav_devices,
        app.active_tab == HomeTab::Devices,
        (total_devices > 0).then(|| total_devices.to_string()),
        None,
    ) {
        app.active_tab = HomeTab::Devices;
        app.recording_disconnect_hotkey = false;
    }
    ui.add_space(4.0);
    let host_dot = Some(if app.host.is_some() { p.green } else { p.amber });
    if nav_item(
        ui,
        p,
        IconKind::Host,
        s.nav_host,
        app.active_tab == HomeTab::Host,
        None,
        host_dot,
    ) {
        app.active_tab = HomeTab::Host;
        app.recording_disconnect_hotkey = false;
    }
    ui.add_space(4.0);
    if nav_item(
        ui,
        p,
        IconKind::Settings,
        s.nav_settings,
        app.active_tab == HomeTab::Settings,
        None,
        None,
    ) {
        if app.active_tab != HomeTab::Settings {
            app.refresh_autostart_state();
        }
        app.active_tab = HomeTab::Settings;
    }

    // Bottom pinned footer: compact utility bar + mini host PIN card
    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
        ui.add_space(2.0);

        // Clean single row: 3-way language switcher + theme toggle icon
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 30.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let mut lang = app.language;
                if widgets::segmented_control(
                    ui,
                    p,
                    &mut lang,
                    &[
                        (AppLanguage::ZhHans, "简"),
                        (AppLanguage::En, "EN"),
                        (AppLanguage::ZhHant, "繁"),
                    ],
                ) {
                    app.set_language(lang);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (icon, tip) = if p.is_dark {
                        (IconKind::Sun, s.switch_to_light)
                    } else {
                        (IconKind::Moon, s.switch_to_dark)
                    };
                    if widgets::compact_icon_button(
                        ui,
                        30.0,
                        15.0,
                        Some(p.bg_elevated),
                        p.bg_hover,
                        icon,
                        p.text_secondary,
                        tip,
                    )
                    .clicked()
                    {
                        app.set_theme_mode(app.theme_mode.toggle());
                    }
                });
            },
        );

        ui.add_space(10.0);

        // Mini host status card
        egui::Frame::new()
            .fill(p.bg_surface)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::row_center(ui, |ui| {
                    let dot_color = if app.host.is_some() { p.green } else { p.amber };
                    let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 3.5, dot_color);
                    let status_text = if app.host.is_some() {
                        s.host_running_pill
                    } else {
                        s.host_stopped_short
                    };
                    ui.label(RichText::new(status_text).size(11.5).color(p.text_secondary));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut enabled = app.host.is_some();
                        if widgets::toggle_switch(ui, p, &mut enabled).changed() {
                            if enabled {
                                app.start_host();
                            } else {
                                app.stop_host();
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                ui.label(RichText::new(s.pin_copy_hint).size(10.5).color(p.text_muted));
                let formatted = format_pin(&app.host_pin);
                let pin_resp = ui.add(
                    egui::Label::new(
                        RichText::new(&formatted)
                            .size(19.0)
                            .monospace()
                            .strong()
                            .color(if app.host.is_some() { p.green } else { p.text_muted }),
                    )
                    .sense(Sense::click()),
                );
                if pin_resp.clicked() {
                    ctx.copy_text(app.host_pin.clone());
                    let msg = s.toast_pin_copied;
                    app.show_toast(msg);
                }
            });
    });
}

fn nav_item(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: IconKind,
    label: &str,
    active: bool,
    badge: Option<String>,
    dot: Option<Color32>,
) -> bool {
    let desired = Vec2::new(ui.available_width(), 36.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if active {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.accent_soft);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.left() + 1.0, rect.center().y - 9.0),
                Vec2::new(3.0, 18.0),
            ),
            CornerRadius::same(2),
            p.accent,
        );
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.bg_hover);
    }

    let fg = if active { p.text_primary } else { p.text_secondary };
    let icon_color = if active { p.accent_hover } else { p.text_muted };
    let ir = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 20.0, rect.center().y),
        Vec2::splat(16.0),
    );
    widgets::paint_icon(ui.painter(), ir, icon, icon_color);

    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(13.5), fg);
    let label_pos = Pos2::new(rect.left() + 38.0, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley(label_pos, galley, fg);

    if let Some(d) = dot {
        ui.painter()
            .circle_filled(egui::pos2(rect.right() - 14.0, rect.center().y), 3.6, d);
    } else if let Some(b) = badge {
        if !b.is_empty() {
            let bg = egui::Rect::from_center_size(
                egui::pos2(rect.right() - 18.0, rect.center().y),
                Vec2::new(22.0, 18.0),
            );
            ui.painter()
                .rect_filled(bg, CornerRadius::same(9), p.bg_elevated);
            let bgal = ui
                .painter()
                .layout_no_wrap(b, FontId::proportional(10.5), p.text_muted);
            ui.painter().galley(
                Pos2::new(
                    bg.center().x - bgal.size().x * 0.5,
                    bg.center().y - bgal.size().y * 0.5,
                ),
                bgal,
                p.text_muted,
            );
        }
    }

    resp.clicked()
}

fn render_devices_tab(app: &mut LanRemoteApp, p: &Palette, ui: &mut egui::Ui) {
    let s = app.tr();
    let mut selected_target: Option<(String, String, Option<String>, bool)> = None;

    ui.label(RichText::new(s.devices_title).size(22.0).strong().color(p.text_primary));
    ui.add_space(2.0);
    ui.label(RichText::new(s.devices_subtitle).size(12.5).color(p.text_muted));
    ui.add_space(16.0);

    // Quick Direct Connect pill bar with centered icon + input + button
    egui::Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, p.border_strong))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            widgets::row_center_h(ui, 32.0, |ui| {
                widgets::draw_icon(ui, IconKind::Bolt, 16.0, p.accent_hover);
                let input_w = (ui.available_width() - 96.0).max(160.0);
                let resp = ui.add_sized(
                    [input_w, 32.0],
                    egui::TextEdit::singleline(&mut app.manual_endpoint)
                        .frame(false)
                        .vertical_align(egui::Align::Center)
                        .font(egui::TextStyle::Monospace)
                        .hint_text(s.direct_connect_hint),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if (widgets::primary_button(ui, p, s.btn_direct_connect).clicked() || enter)
                        && !app.manual_endpoint.trim().is_empty()
                    {
                        let ep = app.manual_endpoint.trim().to_string();
                        selected_target = Some((ep.clone(), ep, None, false));
                    }
                });
            });
        });

    ui.add_space(24.0);

    widgets::section_header(ui, p, s.saved_peers_title, Some(app.config.saved_peers.len()));
    ui.add_space(10.0);

    let cols = if ui.available_width() >= 960.0 {
        3
    } else if ui.available_width() >= 540.0 {
        2
    } else {
        1
    };

    if app.config.saved_peers.is_empty() {
        widgets::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::row_center(ui, |ui| {
                widgets::draw_icon(ui, IconKind::Monitor, 18.0, p.text_muted);
                ui.label(RichText::new(s.saved_peers_empty).color(p.text_muted).size(13.0));
            });
        });
    } else {
        let mut remove_idx: Option<usize> = None;
        let mut wake_target: Option<(String, String)> = None;
        let mut edit_mac_target: Option<EditMacDialogState> = None;
        let peers = app.config.saved_peers.clone();
        ui.columns(cols, |col_uis| {
            for (idx, peer) in peers.iter().enumerate() {
                let cui = &mut col_uis[idx % cols];
                widgets::card_frame(p).show(cui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::row_center_h(ui, 26.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        widgets::os_badge(ui, p, &peer.os);
                        if peer.saved_password_enc.is_some() {
                            widgets::pill_tag(
                                ui,
                                s.peer_pwd_saved_badge,
                                p.accent_hover,
                                p.accent_soft,
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::icon_button(
                                ui,
                                p,
                                IconKind::Trash,
                                p.text_muted,
                                14.0,
                                s.tooltip_remove_peer,
                            )
                            .clicked()
                            {
                                remove_idx = Some(idx);
                            }
                        });
                    });
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(&peer.name)
                            .size(16.0)
                            .strong()
                            .color(p.text_primary),
                    );
                    ui.label(
                        RichText::new(&peer.endpoint)
                            .size(12.0)
                            .monospace()
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::primary_button(ui, p, s.btn_connect).clicked() {
                                selected_target = Some((
                                    peer.name.clone(),
                                    peer.endpoint.clone(),
                                    peer.fingerprint.clone(),
                                    false,
                                ));
                            }
                            if let Some(mac) = peer.mac_addr.as_ref() {
                                if widgets::icon_button(
                                    ui,
                                    p,
                                    IconKind::Power,
                                    p.green,
                                    14.0,
                                    s.wake_host,
                                )
                                .clicked()
                                {
                                    wake_target = Some((mac.clone(), peer.endpoint.clone()));
                                }
                            }
                            if widgets::icon_button(
                                ui,
                                p,
                                IconKind::Settings,
                                p.text_secondary,
                                14.0,
                                s.edit_mac,
                            )
                            .clicked()
                            {
                                edit_mac_target = Some(EditMacDialogState {
                                    peer_name: peer.name.clone(),
                                    endpoint: peer.endpoint.clone(),
                                    fingerprint: peer.fingerprint.clone(),
                                    mac_input: peer.mac_addr.clone().unwrap_or_default(),
                                });
                            }
                            if peer.saved_password_enc.is_some()
                                && widgets::icon_button(
                                    ui,
                                    p,
                                    IconKind::Key,
                                    p.text_secondary,
                                    14.0,
                                    s.tooltip_peer_auth,
                                )
                                .clicked()
                            {
                                selected_target = Some((
                                    peer.name.clone(),
                                    peer.endpoint.clone(),
                                    peer.fingerprint.clone(),
                                    true,
                                ));
                            }
                        });
                    });
                });
                cui.add_space(12.0);
            }
        });
        if let Some(i) = remove_idx {
            app.config.saved_peers.remove(i);
            app.save_config();
            let msg = s.toast_peer_removed;
            app.show_toast(msg);
        }
        if let Some(dlg) = edit_mac_target {
            app.edit_mac_dialog = Some(dlg);
        }
        if let Some((mac, ep)) = wake_target {
            app.trigger_wol(mac, ep);
        }
    }

    ui.add_space(22.0);

    widgets::row_center_h(ui, 22.0, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        widgets::section_header(ui, p, s.mdns_title, Some(app.discovered_devices.len()));
        let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
        ui.painter().circle_filled(dr.center(), 3.2, p.cyan);
        ui.label(RichText::new(s.mdns_scanning).size(11.0).color(p.text_muted));
    });
    ui.add_space(10.0);

    if app.discovered_devices.is_empty() {
        widgets::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(s.mdns_empty_title)
                        .color(p.text_secondary)
                        .size(13.5)
                        .strong(),
                );
                ui.label(RichText::new(s.mdns_empty_sub).color(p.text_muted).size(12.0));
            });
        });
    } else {
        let devs = app.discovered_devices.clone();
        ui.columns(cols, |col_uis| {
            for (idx, dev) in devs.iter().enumerate() {
                let cui = &mut col_uis[idx % cols];
                widgets::card_frame(p).show(cui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::row_center(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        widgets::os_badge(ui, p, &dev.os);
                    });
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(&dev.name)
                            .size(16.0)
                            .strong()
                            .color(p.text_primary),
                    );
                    ui.label(
                        RichText::new(dev.endpoint())
                            .size(12.0)
                            .monospace()
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::primary_button(ui, p, s.btn_connect).clicked() {
                                let fp = if dev.fingerprint.is_empty() {
                                    None
                                } else {
                                    Some(dev.fingerprint.clone())
                                };
                                selected_target =
                                    Some((dev.name.clone(), dev.endpoint(), fp, false));
                            }
                        });
                    });
                });
                cui.add_space(12.0);
            }
        });
    }

    if let Some((name, ep, fp, edit_auth)) = selected_target {
        if edit_auth {
            app.open_connect_dialog(name, ep, fp);
        } else {
            app.connect_or_open_dialog(name, ep, fp);
        }
    }
}

fn render_host_tab(
    app: &mut LanRemoteApp,
    ctx: &egui::Context,
    p: &Palette,
    ui: &mut egui::Ui,
) {
    let s = app.tr();

    ui.label(RichText::new(s.host_title).size(22.0).strong().color(p.text_primary));
    ui.add_space(2.0);
    ui.label(RichText::new(s.host_subtitle).size(12.5).color(p.text_muted));
    ui.add_space(18.0);

    // Card 1: Credentials
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        widgets::row_center_h(ui, 24.0, |ui| {
            ui.label(
                RichText::new(s.host_creds_title)
                    .size(15.5)
                    .strong()
                    .color(p.text_primary),
            );
            if app.host.is_some() {
                widgets::status_pill(ui, p.green, p.green_soft, s.host_running_pill);
            } else {
                widgets::status_pill(ui, p.amber, p.amber_soft, s.host_stopped_pill);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut on = app.host.is_some();
                if widgets::toggle_switch(ui, p, &mut on).changed() {
                    if on {
                        app.start_host();
                    } else {
                        app.stop_host();
                    }
                }
            });
        });
        ui.add_space(14.0);

        let ip_text = if app.local_ips.is_empty() {
            "127.0.0.1".to_string()
        } else {
            app.local_ips.join(" / ")
        };
        let port = app.host_port_active.unwrap_or(app.config.listen_port);
        let addr_copy = format!(
            "{}:{}",
            app.local_ips.first().map(|v| v.as_str()).unwrap_or("127.0.0.1"),
            port
        );

        ui.columns(2, |cols| {
            egui::Frame::new()
                .fill(p.bg_elevated)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(&mut cols[0], |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(76.0);
                    ui.label(RichText::new(s.host_pin_label).size(12.0).color(p.text_muted));
                    ui.add_space(6.0);
                    widgets::row_center_h(ui, 32.0, |ui| {
                        ui.label(
                            RichText::new(format_pin(&app.host_pin))
                                .size(28.0)
                                .monospace()
                                .strong()
                                .color(p.green),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::icon_button(
                                ui,
                                p,
                                IconKind::Refresh,
                                p.text_secondary,
                                15.0,
                                s.tooltip_refresh_pin,
                            )
                            .clicked()
                            {
                                app.host_pin = app.auth.refresh_pin();
                                let msg = s.toast_pin_refreshed;
                                app.show_toast(msg);
                            }
                            if widgets::icon_button(
                                ui,
                                p,
                                IconKind::Copy,
                                p.text_secondary,
                                15.0,
                                s.tooltip_copy_pin,
                            )
                            .clicked()
                            {
                                ctx.copy_text(app.host_pin.clone());
                                let msg = s.toast_pin_copied;
                                app.show_toast(msg);
                            }
                        });
                    });
                });

            egui::Frame::new()
                .fill(p.bg_elevated)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(&mut cols[1], |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(76.0);
                    ui.label(RichText::new(s.host_addr_label).size(12.0).color(p.text_muted));
                    ui.add_space(6.0);
                    widgets::row_center_h(ui, 28.0, |ui| {
                        ui.label(
                            RichText::new(format!("{ip_text}:{port}"))
                                .monospace()
                                .strong()
                                .size(14.5)
                                .color(p.text_primary),
                        );
                        if widgets::icon_button(
                            ui,
                            p,
                            IconKind::Copy,
                            p.text_secondary,
                            14.0,
                            s.tooltip_copy_addr,
                        )
                        .clicked()
                        {
                            ctx.copy_text(addr_copy);
                            let msg = s.toast_addr_copied;
                            app.show_toast(msg);
                        }
                    });
                    ui.label(
                        RichText::new(&app.config.device_name)
                            .size(11.5)
                            .color(p.text_muted),
                    );
                });
        });

        if let Some(peer) = &app.host_connected_client {
            ui.add_space(12.0);
            egui::Frame::new()
                .fill(p.green_soft)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    widgets::row_center(ui, |ui| {
                        widgets::status_pill(
                            ui,
                            p.green,
                            Color32::TRANSPARENT,
                            &format!("{}: {peer}", s.host_current_client),
                        );
                        if app.host_privacy.active {
                            let hk_label = app.config.disconnect_hotkey.display_string();
                            let banner = s.host_privacy_banner(app.language, &hk_label);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if widgets::danger_button(ui, p, s.btn_unblank_now).clicked() {
                                    if let Some(host) = &app.host {
                                        host.disable_privacy();
                                    } else if let Ok(st) = app.platform.privacy().disable() {
                                        app.host_privacy = st;
                                    }
                                }
                                ui.label(RichText::new(banner).size(12.0).color(p.amber));
                            });
                        }
                    });
                });
        }
    });

    ui.add_space(14.0);

    // Card 2: Security & Privacy
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        widgets::row_center_h(ui, 24.0, |ui| {
            ui.label(
                RichText::new(s.host_security_title)
                    .size(15.5)
                    .strong()
                    .color(p.text_primary),
            );
            if app.auth.has_password() {
                widgets::status_pill(ui, p.green, p.green_soft, s.host_pwd_enabled);
            } else {
                widgets::status_pill(ui, p.text_muted, p.bg_elevated, s.host_pin_only);
            }
        });
        ui.add_space(10.0);
        ui.label(RichText::new(s.host_pwd_label).size(12.5).color(p.text_muted));
        ui.add_space(6.0);
        widgets::row_center_h(ui, 32.0, |ui| {
            let hint = if app.auth.has_password() {
                s.host_pwd_hint_saved
            } else {
                s.host_pwd_hint
            };
            let pwd_resp = ui.add_sized(
                [260.0, 32.0],
                egui::TextEdit::singleline(&mut app.password_draft)
                    .vertical_align(egui::Align::Center)
                    .password(true)
                    .hint_text(hint),
            );
            let enter = pwd_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (widgets::primary_button(ui, p, s.btn_save_pwd).clicked() || enter)
                && !app.password_draft.is_empty()
            {
                match app.auth.set_password(Some(&app.password_draft)) {
                    Ok(hash) => {
                        app.config.unattended_password_hash = hash;
                        app.save_config();
                        app.password_draft.clear();
                        let msg = s.toast_pwd_updated;
                        app.show_toast(msg);
                    }
                    Err(e) => {
                        let msg = format!("{}{e}", s.toast_pwd_set_failed);
                        app.show_toast(msg);
                    }
                }
            }
            if app.auth.has_password() && widgets::secondary_button(ui, p, s.btn_clear).clicked() {
                let _ = app.auth.set_password(None);
                app.config.unattended_password_hash = None;
                app.save_config();
                let msg = s.toast_pwd_cleared;
                app.show_toast(msg);
            }
        });

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(10.0);
        widgets::setting_row(
            ui,
            p,
            s.host_auto_privacy_title,
            Some(s.host_auto_privacy_sub),
            |ui| {
                if widgets::toggle_switch(ui, p, &mut app.config.auto_privacy_on_connect).changed() {
                    app.save_config();
                }
            },
        );
    });

    ui.add_space(14.0);

    // Card 3: System Permissions
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.host_perms_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);

        let sr_ok = app.permissions.screen_recording;
        widgets::row_center_h(ui, 32.0, |ui| {
            ui.label(RichText::new(s.perm_screen_rec).size(13.5).color(p.text_primary));
            if sr_ok {
                widgets::status_pill(ui, p.green, p.green_soft, s.perm_granted);
            } else {
                widgets::status_pill(ui, p.amber, p.amber_soft, s.perm_denied);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !sr_ok && widgets::secondary_button(ui, p, s.btn_open_settings).clicked() {
                    if app.platform.permissions().request_screen_recording() {
                        app.permissions = app.platform.permissions().status();
                    } else {
                        app.platform.permissions().open_screen_recording_settings();
                    }
                }
            });
        });
        ui.add_space(8.0);
        let ax_ok = app.permissions.accessibility;
        widgets::row_center_h(ui, 32.0, |ui| {
            ui.label(RichText::new(s.perm_accessibility).size(13.5).color(p.text_primary));
            if ax_ok {
                widgets::status_pill(ui, p.green, p.green_soft, s.perm_granted);
            } else {
                widgets::status_pill(ui, p.amber, p.amber_soft, s.perm_denied);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !ax_ok && widgets::secondary_button(ui, p, s.btn_open_settings).clicked() {
                    app.platform.permissions().open_accessibility_settings();
                }
            });
        });
    });

    if let Some(msg) = &app.host_status_msg {
        ui.add_space(10.0);
        ui.label(RichText::new(msg).size(12.0).color(p.red));
    }
}

fn egui_key_to_canonical(key: egui::Key) -> Option<&'static str> {
    let name = match key {
        egui::Key::A => "A",
        egui::Key::B => "B",
        egui::Key::C => "C",
        egui::Key::D => "D",
        egui::Key::E => "E",
        egui::Key::F => "F",
        egui::Key::G => "G",
        egui::Key::H => "H",
        egui::Key::I => "I",
        egui::Key::J => "J",
        egui::Key::K => "K",
        egui::Key::L => "L",
        egui::Key::M => "M",
        egui::Key::N => "N",
        egui::Key::O => "O",
        egui::Key::P => "P",
        egui::Key::Q => "Q",
        egui::Key::R => "R",
        egui::Key::S => "S",
        egui::Key::T => "T",
        egui::Key::U => "U",
        egui::Key::V => "V",
        egui::Key::W => "W",
        egui::Key::X => "X",
        egui::Key::Y => "Y",
        egui::Key::Z => "Z",
        egui::Key::Num0 => "Num0",
        egui::Key::Num1 => "Num1",
        egui::Key::Num2 => "Num2",
        egui::Key::Num3 => "Num3",
        egui::Key::Num4 => "Num4",
        egui::Key::Num5 => "Num5",
        egui::Key::Num6 => "Num6",
        egui::Key::Num7 => "Num7",
        egui::Key::Num8 => "Num8",
        egui::Key::Num9 => "Num9",
        egui::Key::F1 => "F1",
        egui::Key::F2 => "F2",
        egui::Key::F3 => "F3",
        egui::Key::F4 => "F4",
        egui::Key::F5 => "F5",
        egui::Key::F6 => "F6",
        egui::Key::F7 => "F7",
        egui::Key::F8 => "F8",
        egui::Key::F9 => "F9",
        egui::Key::F10 => "F10",
        egui::Key::F11 => "F11",
        egui::Key::F12 => "F12",
        egui::Key::Escape => "Escape",
        egui::Key::Enter => "Enter",
        egui::Key::Tab => "Tab",
        egui::Key::Space => "Space",
        egui::Key::Backspace => "Backspace",
        egui::Key::Delete => "Delete",
        egui::Key::Home => "Home",
        egui::Key::End => "End",
        egui::Key::PageUp => "PageUp",
        egui::Key::PageDown => "PageDown",
        egui::Key::ArrowLeft => "ArrowLeft",
        egui::Key::ArrowRight => "ArrowRight",
        egui::Key::ArrowUp => "ArrowUp",
        egui::Key::ArrowDown => "ArrowDown",
        egui::Key::Minus => "Minus",
        egui::Key::Equals => "Equals",
        egui::Key::OpenBracket => "OpenBracket",
        egui::Key::CloseBracket => "CloseBracket",
        egui::Key::Backslash => "Backslash",
        egui::Key::Semicolon => "Semicolon",
        egui::Key::Quote => "Quote",
        egui::Key::Comma => "Comma",
        egui::Key::Period => "Period",
        egui::Key::Slash => "Slash",
        egui::Key::Backtick => "Backtick",
        _ => return None,
    };
    Some(name)
}

fn capture_disconnect_hotkey_input(app: &mut LanRemoteApp, ui: &egui::Ui) {
    if ui.ctx().wants_keyboard_input() {
        return;
    }
    let s = app.tr();
    let events = ui.input(|i| i.events.clone());
    for ev in events {
        if let egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } = ev
        {
            if modifiers.mac_cmd {
                app.show_toast(s.hotkey_no_mac_cmd);
                return;
            }
            let ctrl = modifiers.ctrl;
            let shift = modifiers.shift;
            let alt = modifiers.alt;
            let key = crate::keymap::normalize_egui_key(key, physical_key);
            if key == egui::Key::Escape && !ctrl && !shift && !alt {
                app.recording_disconnect_hotkey = false;
                return;
            }
            let Some(canonical) = egui_key_to_canonical(key) else {
                continue;
            };
            if !ctrl && !shift && !alt {
                app.show_toast(s.hotkey_need_modifier);
                return;
            }
            let new_hk = DisconnectHotkey {
                ctrl,
                shift,
                alt,
                key: canonical.to_string(),
            };
            let label = new_hk.display_string();
            app.config.disconnect_hotkey = new_hk;
            app.recording_disconnect_hotkey = false;
            app.save_config();
            app.show_toast(format!("{}{label}", s.toast_hotkey_updated));
            return;
        }
    }
}

fn render_settings_tab(app: &mut LanRemoteApp, p: &Palette, ui: &mut egui::Ui) {
    let s = app.tr();
    let lang = app.language;

    ui.label(RichText::new(s.settings_title).size(22.0).strong().color(p.text_primary));
    ui.add_space(2.0);
    ui.label(RichText::new(s.settings_subtitle).size(12.5).color(p.text_muted));
    ui.add_space(18.0);

    // Card 1: Video & Performance
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.settings_video_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);

        widgets::setting_row(ui, p, s.settings_fps, None, |ui| {
            let mut fps = app.config.default_fps;
            if widgets::segmented_control(
                ui,
                p,
                &mut fps,
                &[(30, "30"), (60, "60"), (120, "120 FPS")],
            ) {
                app.config.default_fps = fps;
                app.save_config();
                let msg = s.toast_fps_set(lang, fps);
                app.show_toast(msg);
            }
        });
        ui.add_space(10.0);
        widgets::setting_row(
            ui,
            p,
            s.auto_bitrate_label,
            Some(s.auto_bitrate_desc),
            |ui| {
                if widgets::toggle_switch(ui, p, &mut app.config.auto_bitrate).changed() {
                    app.save_config();
                }
            },
        );
        ui.add_space(10.0);
        let bitrate_title = if app.config.auto_bitrate {
            s.max_bitrate_label
        } else {
            s.settings_bitrate
        };
        widgets::setting_row(ui, p, bitrate_title, None, |ui| {
            let mut br = app.config.default_bitrate_kbps;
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
                app.config.default_bitrate_kbps = br;
                app.save_config();
                let label = format!("{} Mbps", br / 1000);
                let msg = s.toast_bitrate_set(lang, &label);
                app.show_toast(msg);
            }
        });
        ui.add_space(10.0);
        widgets::setting_row(ui, p, s.settings_codec, None, |ui| {
            let mut codec = app.config.video_codec;
            if widgets::segmented_control(
                ui,
                p,
                &mut codec,
                &[
                    (VideoCodec::H264AnnexB, "H.264"),
                    (VideoCodec::H265AnnexB, "H.265"),
                ],
            ) {
                app.config.video_codec = codec;
                app.save_config();
                let label = if codec == VideoCodec::H265AnnexB {
                    "H.265"
                } else {
                    "H.264"
                };
                let msg = s.toast_codec_set(lang, label);
                app.show_toast(msg);
            }
        });
        ui.add_space(10.0);
        widgets::setting_row(ui, p, s.settings_gpu_strategy, None, |ui| {
            let mut pref = app.config.gpu_preference;
            if widgets::segmented_control(
                ui,
                p,
                &mut pref,
                &[
                    (GpuPreference::PreferIntegrated, s.gpu_pref_igpu),
                    (GpuPreference::PreferDiscrete, s.gpu_pref_dgpu),
                    (GpuPreference::Auto, s.gpu_pref_auto),
                    (GpuPreference::SoftwareOnly, s.gpu_pref_cpu),
                ],
            ) {
                app.config.gpu_preference = pref;
                app.local_gpus = app.platform.list_gpus(pref);
                app.save_config();
                let msg = s.toast_gpu_set(lang, s.gpu_pref_label(pref));
                app.show_toast(msg);
            }
        });

        if !app.local_gpus.is_empty() {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);
            for gpu in &app.local_gpus {
                widgets::row_center(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if gpu.is_integrated {
                        widgets::status_pill(ui, p.green, p.green_soft, s.gpu_tag_igpu);
                    } else {
                        widgets::status_pill(ui, p.amber, p.amber_soft, s.gpu_tag_dgpu);
                    }
                    ui.label(RichText::new(&gpu.name).size(12.5).color(p.text_secondary));
                    if gpu.selected_for_codec {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            widgets::pill_tag(ui, s.gpu_tag_active, p.accent_hover, p.accent_soft);
                        });
                    }
                });
                ui.add_space(4.0);
            }
        }
    });

    ui.add_space(14.0);

    // Card 1b: Universal Hardware / Software Encoder Preset Settings
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let active_target = if app.config.gpu_preference == GpuPreference::SoftwareOnly {
            "CPU".to_string()
        } else if let Some(gpu) = app.local_gpus.iter().find(|g| g.selected_for_codec) {
            if !gpu.vendor.is_empty() {
                gpu.vendor.clone()
            } else {
                gpu.name.clone()
            }
        } else {
            "GPU".to_string()
        };
        widgets::row_center(ui, |ui| {
            ui.label(
                RichText::new(s.settings_nvenc_title)
                    .size(15.5)
                    .strong()
                    .color(p.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                widgets::pill_tag(ui, &active_target, p.accent_hover, p.accent_soft);
            });
        });
        ui.add_space(12.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_nvenc_preset_title,
            Some(s.settings_nvenc_preset_sub),
            |ui| {
                let mut preset = app.config.nvenc.preset;
                if widgets::segmented_control(
                    ui,
                    p,
                    &mut preset,
                    &[
                        (NvencPreset::UltraLowLatency, s.nvenc_preset_p1),
                        (NvencPreset::Performance, s.nvenc_preset_p2),
                        (NvencPreset::Balanced, s.nvenc_preset_p4),
                        (NvencPreset::Quality, s.nvenc_preset_p6),
                    ],
                ) {
                    app.config.nvenc.preset = preset;
                    app.platform.set_nvenc_config(app.config.nvenc);
                    app.save_config();
                    let msg = s.toast_nvenc_preset_set(lang, s.nvenc_preset_label(preset));
                    app.show_toast(msg);
                }
            },
        );
    });

    ui.add_space(14.0);

    // Card 2: Audio & Gaming
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.settings_gaming_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);
        widgets::setting_row(ui, p, s.settings_audio_title, Some(s.settings_audio_sub), |ui| {
            if widgets::toggle_switch(ui, p, &mut app.config.enable_audio).changed() {
                app.save_config();
            }
        });
        ui.add_space(12.0);
        widgets::setting_row(ui, p, s.settings_fps_sens, None, |ui| {
            if ui
                .add(egui::Slider::new(&mut app.config.fps_mouse_sensitivity, 0.2..=3.0).step_by(0.1))
                .changed()
            {
                app.save_config();
            }
        });
        ui.add_space(12.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_remote_cursor_title,
            Some(s.settings_remote_cursor_sub),
            |ui| {
                if widgets::toggle_switch(ui, p, &mut app.config.remote_cursor_mode).changed() {
                    app.save_config();
                }
            },
        );
        ui.add_space(12.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_gamepad_title,
            Some(s.settings_gamepad_sub),
            |ui| {
                if widgets::toggle_switch(ui, p, &mut app.config.enable_gamepad).changed() {
                    app.save_config();
                }
            },
        );
    });

    ui.add_space(14.0);

    // Card 3: Network & Clipboard
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.settings_network_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);
        widgets::setting_row(ui, p, s.settings_port, None, |ui| {
            if widgets::secondary_button(ui, p, s.btn_apply_restart).clicked() {
                if let Ok(port) = app.port_draft.trim().parse::<u16>() {
                    if port > 0 {
                        app.config.listen_port = port;
                        app.save_config();
                        app.stop_host();
                        app.start_host();
                        if app.host.is_some() {
                            let msg = s.toast_port_set(lang, port);
                            app.show_toast(msg);
                        }
                    }
                }
            }
            ui.add_sized(
                [96.0, 32.0],
                egui::TextEdit::singleline(&mut app.port_draft)
                    .vertical_align(egui::Align::Center)
                    .font(egui::TextStyle::Monospace),
            );
        });
        ui.add_space(10.0);
        widgets::setting_row(ui, p, s.settings_clip_threshold, None, |ui| {
            let mut mb = app.config.clipboard_auto_sync_mb;
            if widgets::segmented_control(
                ui,
                p,
                &mut mb,
                &[(20, "20 MB"), (50, "50 MB"), (200, "200 MB")],
            ) {
                app.config.clipboard_auto_sync_mb = mb;
                app.save_config();
            }
        });
        ui.add_space(10.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_recv_dir,
            Some(app.config.receive_dir.to_string_lossy().as_ref()),
            |ui| {
                if widgets::secondary_button(ui, p, s.btn_open_dir).clicked() {
                    let _ = std::fs::create_dir_all(&app.config.receive_dir);
                    let _ = open::that(&app.config.receive_dir);
                }
            },
        );
    });

    ui.add_space(14.0);

    // Card 4: Privacy & Shortcuts
    if app.recording_disconnect_hotkey {
        capture_disconnect_hotkey_input(app, ui);
    }
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.settings_shortcuts_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_privacy_mode,
            Some(s.settings_privacy_mode_sub),
            |ui| {
                let mut mode = app.config.privacy_display_mode;
                if widgets::segmented_control(
                    ui,
                    p,
                    &mut mode,
                    &[
                        (PrivacyDisplayMode::Hint, s.privacy_mode_hint),
                        (PrivacyDisplayMode::FullBlack, s.privacy_mode_full_black),
                    ],
                ) {
                    app.config.privacy_display_mode = mode;
                    app.save_config();
                    let label = match mode {
                        PrivacyDisplayMode::Hint => s.privacy_mode_hint,
                        PrivacyDisplayMode::FullBlack => s.privacy_mode_full_black,
                    };
                    app.show_toast(format!("{}{label}", s.toast_privacy_mode_set));
                }
            },
        );
        ui.add_space(12.0);
        widgets::setting_row(
            ui,
            p,
            s.settings_disconnect_hotkey,
            Some(s.settings_disconnect_hotkey_sub),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if app.recording_disconnect_hotkey {
                    if widgets::secondary_button(ui, p, s.btn_cancel).clicked() {
                        app.recording_disconnect_hotkey = false;
                    }
                    egui::Frame::new()
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(s.hotkey_recording_hint)
                                    .size(12.5)
                                    .color(p.accent_hover),
                            );
                        });
                } else {
                    if widgets::secondary_button(ui, p, s.btn_reset_hotkey).clicked() {
                        let default_hk = DisconnectHotkey::default();
                        let label = default_hk.display_string();
                        app.config.disconnect_hotkey = default_hk;
                        app.save_config();
                        app.show_toast(format!("{}{label}", s.toast_hotkey_reset));
                    }
                    if widgets::primary_button(ui, p, s.btn_edit_hotkey).clicked() {
                        app.recording_disconnect_hotkey = true;
                    }
                    egui::Frame::new()
                        .fill(p.bg_elevated)
                        .stroke(Stroke::new(1.0_f32, p.border_strong))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(app.config.disconnect_hotkey.display_string())
                                    .size(12.5)
                                    .monospace()
                                    .strong()
                                    .color(p.text_primary),
                            );
                        });
                }
            },
        );
    });

    ui.add_space(14.0);

    // Card 5: Language & Appearance
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(s.settings_appearance_title)
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(12.0);
        widgets::setting_row(ui, p, s.settings_language, None, |ui| {
            let mut cur_lang = app.language;
            if widgets::segmented_control(
                ui,
                p,
                &mut cur_lang,
                &[
                    (AppLanguage::ZhHans, "简体中文"),
                    (AppLanguage::En, "English"),
                    (AppLanguage::ZhHant, "繁體中文"),
                ],
            ) {
                app.set_language(cur_lang);
            }
        });
        ui.add_space(10.0);
        widgets::setting_row(ui, p, s.settings_theme, None, |ui| {
            let mut mode = app.theme_mode;
            if widgets::segmented_control(
                ui,
                p,
                &mut mode,
                &[
                    (ThemeMode::Dark, s.theme_dark),
                    (ThemeMode::Light, s.theme_light),
                ],
            ) {
                app.set_theme_mode(mode);
            }
        });
        if app.platform.autostart().is_supported() {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);
            let mut enabled = app.autostart_enabled;
            widgets::setting_row(
                ui,
                p,
                s.autostart_label,
                Some(s.autostart_desc),
                |ui| {
                    if widgets::toggle_switch(ui, p, &mut enabled).changed() {
                        let res = app.platform.autostart().set_enabled(enabled);
                        match res {
                            Ok(()) => {
                                app.autostart_enabled = enabled;
                            }
                            Err(e) => {
                                let actual =
                                    app.platform.autostart().is_enabled().unwrap_or(false);
                                app.autostart_enabled = actual;
                                app.show_toast(format!("{}: {e}", s.autostart_label));
                            }
                        }
                    }
                },
            );
        }
    });
}

fn render_connect_dialog(app: &mut LanRemoteApp, ctx: &egui::Context, p: &Palette) {
    if app.connect_dialog.is_none() {
        return;
    }
    let s = app.tr();

    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("connect_scrim"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(r, CornerRadius::ZERO, p.scrim);
        });

    let mut should_close = false;
    let mut should_submit = false;
    let mut should_forget: Option<(String, Option<String>)> = None;
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        should_close = true;
    }

    if let Some(dlg) = app.connect_dialog.as_mut() {
        egui::Area::new(egui::Id::new("connect_modal"))
            .order(egui::Order::Tooltip)
            .fade_in(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                widgets::card_frame(p).show(ui, |ui| {
                    ui.set_width(360.0);
                    widgets::row_center_h(ui, 26.0, |ui| {
                        widgets::icon_label(
                            ui,
                            IconKind::Devices,
                            17.0,
                            p.accent_hover,
                            &format!("{} {}", s.connect_to, dlg.target_name),
                            16.5,
                            p.text_primary,
                        );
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
                                should_close = true;
                            }
                        });
                    });
                    ui.label(
                        RichText::new(&dlg.endpoint)
                            .size(12.0)
                            .monospace()
                            .color(p.text_muted),
                    );
                    ui.add_space(12.0);

                    let mut mode = dlg.auth_mode;
                    widgets::segmented_control(
                        ui,
                        p,
                        &mut mode,
                        &[
                            (AuthInputMode::Pin, s.tab_pin),
                            (AuthInputMode::Password, s.tab_password),
                        ],
                    );
                    dlg.auth_mode = mode;

                    ui.add_space(12.0);
                    let enter = match dlg.auth_mode {
                        AuthInputMode::Pin => {
                            let r = ui.add_sized(
                                [ui.available_width(), 36.0],
                                egui::TextEdit::singleline(&mut dlg.pin_input)
                                    .vertical_align(egui::Align::Center)
                                    .font(egui::TextStyle::Monospace)
                                    .hint_text(s.input_pin_hint),
                            );
                            r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        }
                        AuthInputMode::Password => {
                            let r = ui.add_sized(
                                [ui.available_width(), 36.0],
                                egui::TextEdit::singleline(&mut dlg.password_input)
                                    .vertical_align(egui::Align::Center)
                                    .password(true)
                                    .hint_text(s.input_pwd_hint),
                            );
                            ui.add_space(8.0);
                            widgets::row_center_h(ui, 24.0, |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                widgets::toggle_switch(ui, p, &mut dlg.remember_password);
                                ui.label(
                                    RichText::new(s.remember_pwd_label)
                                        .size(12.0)
                                        .color(p.text_secondary),
                                );
                            });
                            r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        }
                    };

                    if dlg.auto_connecting && dlg.connecting {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(s.connecting_saved_pwd)
                                .size(12.0)
                                .color(p.text_muted),
                        );
                    }

                    if let Some(err) = &dlg.error {
                        ui.add_space(8.0);
                        egui::Frame::new()
                            .fill(p.red_soft)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.label(RichText::new(err).color(p.red).size(12.0));
                            });
                    }

                    ui.add_space(16.0);
                    widgets::row_center_h(ui, 32.0, |ui| {
                        if dlg.auth_mode == AuthInputMode::Password
                            && dlg.has_saved_password
                            && widgets::secondary_button(ui, p, s.btn_forget_pwd).clicked()
                        {
                            should_forget =
                                Some((dlg.endpoint.clone(), dlg.expected_fp.clone()));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = if dlg.connecting {
                                s.btn_connecting
                            } else {
                                s.btn_establish_connect
                            };
                            ui.add_enabled_ui(!dlg.connecting, |ui| {
                                if widgets::primary_button(ui, p, label).clicked()
                                    || (!dlg.connecting && enter)
                                {
                                    should_submit = true;
                                }
                            });
                            if widgets::secondary_button(ui, p, s.btn_cancel).clicked() {
                                should_close = true;
                            }
                        });
                    });
                });
            });
    }

    if let Some((ep, fp)) = should_forget {
        app.config.clear_saved_password(&ep, fp.as_deref());
        app.save_config();
        if let Some(dlg) = app.connect_dialog.as_mut() {
            dlg.password_input.clear();
            dlg.has_saved_password = false;
        }
        let msg = s.toast_peer_pwd_cleared;
        app.show_toast(msg);
    }

    if should_submit {
        app.submit_connect();
    } else if should_close {
        app.cancel_connect();
    }
}

fn render_edit_mac_dialog(app: &mut LanRemoteApp, ctx: &egui::Context, p: &Palette) {
    if app.edit_mac_dialog.is_none() {
        return;
    }
    let s = app.tr();

    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("edit_mac_scrim"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(r, CornerRadius::ZERO, p.scrim);
        });

    let mut should_close = false;
    let mut submit_mac: Option<(String, Option<String>, Option<String>)> = None;
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        should_close = true;
    }

    if let Some(dlg) = app.edit_mac_dialog.as_mut() {
        egui::Area::new(egui::Id::new("edit_mac_modal"))
            .order(egui::Order::Tooltip)
            .fade_in(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                widgets::card_frame(p).show(ui, |ui| {
                    ui.set_width(360.0);
                    widgets::row_center_h(ui, 26.0, |ui| {
                        widgets::icon_label(
                            ui,
                            IconKind::Power,
                            17.0,
                            p.green,
                            s.mac_dialog_title,
                            16.5,
                            p.text_primary,
                        );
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
                                should_close = true;
                            }
                        });
                    });
                    ui.label(
                        RichText::new(format!("{} ({})", dlg.peer_name, dlg.endpoint))
                            .size(12.0)
                            .monospace()
                            .color(p.text_muted),
                    );
                    ui.add_space(12.0);
                    let resp = ui.add_sized(
                        [ui.available_width(), 36.0],
                        egui::TextEdit::singleline(&mut dlg.mac_input)
                            .vertical_align(egui::Align::Center)
                            .font(egui::TextStyle::Monospace)
                            .hint_text(s.mac_input_hint),
                    );
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    ui.add_space(16.0);
                    widgets::row_center_h(ui, 32.0, |ui| {
                        if !dlg.mac_input.trim().is_empty()
                            && widgets::secondary_button(ui, p, s.btn_clear).clicked()
                        {
                            dlg.mac_input.clear();
                            submit_mac =
                                Some((dlg.endpoint.clone(), dlg.fingerprint.clone(), None));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::primary_button(ui, p, s.btn_apply).clicked() || enter {
                                submit_mac = Some((
                                    dlg.endpoint.clone(),
                                    dlg.fingerprint.clone(),
                                    Some(dlg.mac_input.clone()),
                                ));
                            }
                            if widgets::secondary_button(ui, p, s.btn_cancel).clicked() {
                                should_close = true;
                            }
                        });
                    });
                });
            });
    }

    if let Some((ep, fp, mac_opt)) = submit_mac {
        let res = app
            .config
            .set_saved_peer_mac(&ep, fp.as_deref(), mac_opt.as_deref());
        match res {
            Ok(_) => {
                app.save_config();
                app.edit_mac_dialog = None;
                app.show_toast(s.mac_saved_toast);
            }
            Err(_) => {
                app.show_toast(s.invalid_mac_toast);
            }
        }
    } else if should_close {
        app.edit_mac_dialog = None;
    }
}
