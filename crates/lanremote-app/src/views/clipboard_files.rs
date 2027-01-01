use crate::i18n::Strings;
use crate::state::ActiveSessionState;
use crate::theme::Palette;
use crate::widgets::{self, IconKind};
use egui::{CornerRadius, Margin, RichText, Stroke};
use lanremote_core::{AppLanguage, TransferDirection};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

#[allow(clippy::too_many_arguments)]
pub fn render_drawer(
    sess: &mut ActiveSessionState,
    p: &Palette,
    s: &Strings,
    lang: AppLanguage,
    receive_dir: &Path,
    rt: &tokio::runtime::Handle,
    picked_files_tx: &mpsc::UnboundedSender<Vec<PathBuf>>,
    ui: &mut egui::Ui,
) {
    let is_reconnecting = sess.reconnecting.is_some();
    let left_x = ui.max_rect().left() - 16.0;
    ui.painter().line_segment(
        [
            egui::pos2(left_x, ui.max_rect().top() - 16.0),
            egui::pos2(left_x, ui.max_rect().bottom() + 16.0),
        ],
        Stroke::new(1.0_f32, p.border),
    );

    widgets::row_center_h(ui, 26.0, |ui| {
        widgets::icon_label(
            ui,
            IconKind::Clipboard,
            16.0,
            p.accent_hover,
            s.drawer_title,
            15.5,
            p.text_primary,
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, p, IconKind::Close, p.text_muted, 13.0, s.drawer_collapse)
                .clicked()
            {
                sess.show_drawer = false;
            }
        });
    });
    ui.add_space(12.0);

    // Upload / drop zone card
    egui::Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, p.border_strong))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                widgets::draw_icon(ui, IconKind::Upload, 22.0, p.accent_hover);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(s.drawer_drop_title)
                        .size(12.5)
                        .color(p.text_secondary),
                );
                ui.label(
                    RichText::new(s.drawer_drop_sub)
                        .size(11.0)
                        .color(p.text_muted),
                );
                ui.add_space(10.0);
                ui.columns(2, |cols| {
                    let w0 = cols[0].available_width();
                    // Disable remote file send actions while reconnecting; keep local download
                    // folder button active so users can still inspect received files.
                    let pick_clicked = cols[0]
                        .add_enabled_ui(!is_reconnecting, |ui| {
                            widgets::primary_button_sized(ui, p, s.btn_pick_files, w0, 12.5)
                        })
                        .inner
                        .clicked();
                    if pick_clicked && !is_reconnecting {
                        // Route picked paths back through `LanRemoteApp::drain_events()` rather
                        // than capturing `Arc<LanRemoteClient>`, which becomes stale if an
                        // auto-reconnect swaps `sess.client` while the modal OS dialog is open.
                        let tx = picked_files_tx.clone();
                        let wake_ctx = cols[0].ctx().clone();
                        rt.spawn(async move {
                            if let Some(handles) = rfd::AsyncFileDialog::new().pick_files().await {
                                let files: Vec<PathBuf> =
                                    handles.into_iter().map(|h| h.path().to_path_buf()).collect();
                                if !files.is_empty() && tx.send(files).is_ok() {
                                    wake_ctx.request_repaint();
                                }
                            }
                        });
                    }
                    let w1 = cols[1].available_width();
                    if widgets::secondary_button_sized(
                        &mut cols[1],
                        p,
                        s.btn_recv_dir,
                        w1,
                        12.5,
                    )
                    .clicked()
                    {
                        let _ = std::fs::create_dir_all(receive_dir);
                        let _ = open::that(receive_dir);
                    }
                });
            });
        });

    ui.add_space(16.0);

    // Pending large clipboard file offers
    if !sess.pending_offers.is_empty() {
        widgets::section_header(ui, p, s.section_pending_offers, Some(sess.pending_offers.len()));
        ui.add_space(8.0);
        let mut pull_ids = Vec::new();
        for offer in &sess.pending_offers {
            let mb = offer.total_bytes as f64 / (1024.0 * 1024.0);
            egui::Frame::new()
                .fill(p.bg_surface)
                .stroke(Stroke::new(1.0_f32, p.accent))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(s.offer_summary(lang, offer.entries.len(), mb))
                            .strong()
                            .size(13.0)
                            .color(p.text_primary),
                    );
                    ui.add_space(8.0);
                    let accept_clicked = ui
                        .add_enabled_ui(!is_reconnecting, |ui| {
                            widgets::primary_button(ui, p, s.btn_accept_to_clipboard)
                        })
                        .inner
                        .clicked();
                    if accept_clicked && !is_reconnecting {
                        pull_ids.push(offer.transfer_id.clone());
                    }
                });
            ui.add_space(6.0);
        }
        for tid in pull_ids {
            sess.client.pull_file_offer(tid.clone());
            sess.pending_offers.retain(|o| o.transfer_id != tid);
        }
        ui.add_space(10.0);
    }

    // Active / completed file transfers
    widgets::section_header(ui, p, s.section_transfers, Some(sess.transfers.len()));
    ui.add_space(8.0);
    if sess.transfers.is_empty() {
        ui.label(RichText::new(s.transfers_empty).color(p.text_muted).size(12.0));
    } else {
        egui::ScrollArea::vertical()
            .id_salt("transfers_scroll")
            .max_height(220.0)
            .show(ui, |ui| {
                for tr in sess.transfers.values() {
                    let (dir_label, dir_color, dir_bg) = match tr.direction {
                        TransferDirection::Send => (
                            s.dir_send,
                            p.cyan,
                            egui::Color32::from_rgba_unmultiplied(56, 189, 248, 30),
                        ),
                        TransferDirection::Receive => (s.dir_recv, p.green, p.green_soft),
                    };
                    let ratio = if tr.total_bytes > 0 {
                        (tr.bytes_done as f32 / tr.total_bytes as f32).clamp(0.0, 1.0)
                    } else if tr.finished {
                        1.0
                    } else {
                        0.0
                    };
                    egui::Frame::new()
                        .fill(p.bg_surface)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            widgets::row_center(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                widgets::pill_tag(ui, dir_label, dir_color, dir_bg);
                                ui.label(
                                    RichText::new(&tr.current_file)
                                        .size(12.0)
                                        .color(p.text_primary),
                                );
                            });
                            ui.add_space(6.0);
                            ui.add(
                                egui::ProgressBar::new(ratio)
                                    .fill(if tr.error.is_some() { p.red } else { p.accent })
                                    .desired_height(12.0)
                                    .show_percentage(),
                            );
                            if let Some(err) = &tr.error {
                                ui.add_space(3.0);
                                ui.label(RichText::new(err).color(p.red).size(11.0));
                            }
                        });
                    ui.add_space(6.0);
                }
            });
    }
}
