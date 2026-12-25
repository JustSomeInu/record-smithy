//! Compact floating toolbar in the industrial dark design shared with ytdlp-gui and img-forge:
//! near-black surfaces, 1px borders, 4px radii (panels 6px), no gradients or shadows, uppercase
//! letter-spaced section labels with accent indices, and monospace tabular numerals.

use eframe::egui::{
    self, Align, Button, Color32, ComboBox, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect,
    RichText, Sense, Shadow, Stroke, Ui, Vec2,
};

use crate::advanced;
use crate::app::{
    CaptureMode, ClipForgeApp, EditTool, OverlayAction, Phase, RegionSelect, Review, StatusKind, fmt_clock, fmt_size,
};
use crate::app_audio::AudioApp;
use crate::capture::{MonitorInfo, Region};
use crate::encoder::{self, Crop, Edit, OutputFormat, Quality, SPEEDS, cover_filter};
use crate::draw::Mark;
use crate::i18n::{self, key, message, num, t, tf};
use crate::marks::View;
use crate::shot::shot_panel;
use crate::{recent, settings};

pub const BG: Color32 = Color32::from_rgb(0x0B, 0x0D, 0x10);
pub const PANEL: Color32 = Color32::from_rgb(0x12, 0x15, 0x1B);
pub const RAISED: Color32 = Color32::from_rgb(0x1A, 0x1F, 0x29);
pub const LINE: Color32 = Color32::from_rgb(0x1F, 0x24, 0x2E);
pub const LINE_STRONG: Color32 = Color32::from_rgb(0x30, 0x38, 0x46);
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xEA, 0xF0);
pub const MUTED: Color32 = Color32::from_rgb(0x98, 0xA2, 0xB1);
pub const DIM: Color32 = Color32::from_rgb(0x71, 0x7C, 0x8C);
/// The one accent colour, as in the icon.
const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x6A, 0xC8);
/// Recording indicator stays red whatever the accent.
const REC: Color32 = Color32::from_rgb(0xFF, 0x4D, 0x4D);

/// Accent colour (`--color-accent`).
pub fn accent() -> Color32 {
    ACCENT
}

/// Text on an accent fill.
fn accent_ink() -> Color32 {
    BG
}
pub const OK: Color32 = Color32::from_rgb(0x10, 0xB9, 0x81);
pub const WARN: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
pub const ERR: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);

const RADIUS: CornerRadius = CornerRadius::same(4);
const PANEL_RADIUS: CornerRadius = CornerRadius::same(6);
pub const CONTROL_H: f32 = 28.0;

pub fn apply_theme(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = BG;
        v.faint_bg_color = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE_STRONG);
        v.window_corner_radius = PANEL_RADIUS;
        v.menu_corner_radius = PANEL_RADIUS;
        v.disabled_alpha = 0.6;
        v.window_shadow = Shadow::NONE;
        v.popup_shadow = Shadow::NONE;
        v.selection.bg_fill = accent().gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.hyperlink_color = accent();

        let w = &mut v.widgets;
        for (state, fill, stroke) in [
            (&mut w.noninteractive, PANEL, LINE),
            (&mut w.inactive, RAISED, LINE_STRONG),
            (&mut w.hovered, LINE_STRONG, DIM),
            // Pressed, or reached with the keyboard.
            (&mut w.active, BG, accent()),
            (&mut w.open, RAISED, LINE_STRONG),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, stroke);
            state.corner_radius = RADIUS;
            state.expansion = 0.0;
        }
        w.noninteractive.fg_stroke = Stroke::new(1.0, MUTED);
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            s.fg_stroke = Stroke::new(1.0, TEXT);
        }

        let sp = &mut style.spacing;
        sp.item_spacing = Vec2::new(8.0, 8.0);
        sp.button_padding = Vec2::new(12.0, 5.0);
        sp.interact_size.y = CONTROL_H;
        sp.menu_margin = Margin::same(8);
        sp.combo_height = 320.0;
        sp.scroll = egui::style::ScrollStyle::thin();
    });
}

// ------------------------------------------------------------------ primitives

/// Uppercase, letter-spaced label (`.field-label` / `.panel-head h2`).
pub fn caps(text: &str, color: Color32) -> RichText {
    RichText::new(text.to_uppercase())
        .size(11.0)
        .extra_letter_spacing(1.0)
        .color(color)
}

pub fn mono(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).font(FontId::monospace(size)).color(color)
}

/// A button with its own colours that still answers to the pointer and the keyboard, which
/// `Button::fill` and `Button::stroke` would switch off.
pub struct Painted {
    button: Button<'static>,
    fill: Color32,
    hover: Color32,
    stroke: Color32,
    radius: CornerRadius,
}

impl Painted {
    fn new(text: RichText, fill: Color32, hover: Color32, stroke: Color32) -> Self {
        let button = Button::new(text).min_size(Vec2::new(0.0, CONTROL_H));
        Self { button, fill, hover, stroke, radius: RADIUS }
    }

    fn radius(mut self, radius: CornerRadius) -> Self {
        self.radius = radius;
        self
    }

    fn min_size(mut self, size: Vec2) -> Self {
        self.button = self.button.min_size(size);
        self
    }
}

impl egui::Widget for Painted {
    fn ui(self, ui: &mut Ui) -> egui::Response {
        let before = ui.visuals().widgets.clone();
        let w = &mut ui.visuals_mut().widgets;
        let focus = if self.fill == accent() { TEXT } else { accent() };
        let quiet = if self.stroke == LINE_STRONG { DIM } else { self.stroke };
        for (state, fill, stroke) in [
            (&mut w.noninteractive, self.fill, self.stroke),
            (&mut w.inactive, self.fill, self.stroke),
            (&mut w.hovered, self.hover, quiet),
            (&mut w.active, self.fill, focus),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, stroke);
            state.corner_radius = self.radius;
        }
        let response = ui.add(self.button);
        ui.visuals_mut().widgets = before;
        response
    }
}

fn strong(text: &str, color: Color32) -> RichText {
    RichText::new(text).size(12.5).strong().color(color)
}

pub fn btn(text: &str) -> Painted {
    Painted::new(strong(text, TEXT), RAISED, LINE_STRONG, LINE_STRONG)
}

/// The one thing to do next on a screen.
pub fn primary_btn(text: &str) -> Painted {
    let hover = accent().lerp_to_gamma(Color32::WHITE, 0.2);
    Painted::new(strong(text, accent_ink()), accent(), hover, accent())
}

/// A toggle that is outlined with the accent when on, so that Record stays the only filled button.
pub fn toggle_btn(on: bool, text: &str) -> Painted {
    if on {
        Painted::new(strong(text, TEXT), RAISED, LINE_STRONG, accent())
    } else {
        Painted::new(strong(text, MUTED), BG, RAISED, LINE_STRONG)
    }
}

/// Joined buttons with an inverted fill on the selected option (`.segmented`).
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)], enabled: bool) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, (opt, label)) in options.iter().enumerate() {
            let selected = *value == *opt;
            let (fill, ink) = if selected { (TEXT, BG) } else { (BG, MUTED) };
            let radius = match i {
                0 => CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 },
                i if i + 1 == options.len() => CornerRadius { nw: 0, sw: 0, ne: 4, se: 4 },
                _ => CornerRadius::ZERO,
            };
            let width = match label.len() {
                1 => 30.0,
                2 => i18n::pick(46.0, 38.0),
                _ => 46.0,
            };
            let hover = if selected { TEXT } else { RAISED };
            let b = Painted::new(mono(*label, 12.0, ink), fill, hover, LINE_STRONG)
                .radius(radius)
                .min_size(Vec2::new(width, CONTROL_H));
            if ui.add_enabled(enabled, b).clicked() {
                *value = *opt;
            }
        }
    });
}

/// Numbered section panel (`.panel` + `.panel-head` with `.idx`).
pub fn panel(ui: &mut Ui, idx: &str, title: &str, note: Option<String>, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(PANEL_RADIUS)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(mono(idx, 11.0, accent()));
                ui.label(caps(title, MUTED));
                if let Some(n) = note {
                    ui.add(egui::Label::new(mono(n, 11.0, DIM)).truncate());
                }
            });
            ui.add_space(2.0);
            let used = ui.scope(add).response.rect;
            if let Some(height) = even_height(ui, idx, used.height()) {
                ui.expand_to_include_y(used.top() + height);
            }
        });
}

/// Height for the panels that stand side by side, so that they end on one line: that of the tallest
/// one in the frame before.
fn even_height(ui: &Ui, idx: &str, used: f32) -> Option<f32> {
    let row = match idx {
        "01" | "02" | "03" => 0,
        "04" | "05" | "06" => 1,
        _ => return None,
    };
    let frame = ui.ctx().cumulative_frame_nr();
    let id = egui::Id::unique(("panel row", row));
    let row = note_height(ui.data(|d| d.get_temp(id)), frame, used);
    ui.data_mut(|d| d.insert_temp(id, row));
    let target = row.2;
    if used > target {
        ui.ctx().request_repaint();
    }
    (target > used).then_some(target)
}

/// A row of panels: the frame, its tallest panel so far, and the tallest one of the frame before.
fn note_height(row: Option<(u64, f32, f32)>, frame: u64, used: f32) -> (u64, f32, f32) {
    match row {
        Some((seen, tallest, target)) if seen == frame => (frame, tallest.max(used), target),
        Some((_, tallest, _)) => (frame, used, tallest),
        None => (frame, used, used),
    }
}

/// Segmented RMS meter: 16 cells, green → amber → red.
fn level_meter(ui: &mut Ui, level: f32, active: bool) {
    const CELLS: usize = 16;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(96.0, 12.0), Sense::hover());
    let p = ui.painter();
    let gap = 2.0;
    let w = (rect.width() - gap * (CELLS as f32 - 1.0)) / CELLS as f32;
    let lit = if active { (level.clamp(0.0, 1.0) * CELLS as f32).round() as usize } else { 0 };
    for i in 0..CELLS {
        let x = rect.left() + i as f32 * (w + gap);
        let cell = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(w, rect.height()));
        let on_color = match i {
            i if i >= CELLS - 2 => ERR,
            i if i >= CELLS - 5 => WARN,
            _ => OK,
        };
        p.rect_filled(cell, CornerRadius::ZERO, if i < lit { on_color } else { LINE_STRONG });
    }
}

/// Red pill (`.dep`) for something the app needs but cannot find.
fn missing_pill(ui: &mut Ui, name: &str, tooltip: &str) {
    Frame::new()
        .stroke(Stroke::new(1.0, ERR.gamma_multiply(0.5)))
        .corner_radius(RADIUS)
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| ui.label(mono(name, 11.0, ERR)))
        .response
        .on_hover_text(tooltip);
}

/// SIMPLE | ADVANCED (`.mode-toggle`).
fn mode_switch(ui: &mut Ui, advanced: &mut bool) {
    ui.spacing_mut().item_spacing.x = 0.0;
    ui.spacing_mut().button_padding.x = 8.0;
    for (value, label) in [(false, t("Simple")), (true, t("Advanced"))] {
        let on = *advanced == value;
        let (fill, ink) = if on { (accent(), accent_ink()) } else { (BG, MUTED) };
        let radius = if value {
            CornerRadius { nw: 0, sw: 0, ne: 4, se: 4 }
        } else {
            CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 }
        };
        let hover = if on { fill } else { RAISED };
        let button = Painted::new(caps(label, ink), fill, hover, LINE_STRONG).radius(radius);
        if ui.add(button).clicked() {
            *advanced = value;
        }
    }
}

// ------------------------------------------------------------------ toolbar

pub fn toolbar(app: &mut ClipForgeApp, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    egui::CentralPanel::no_frame().show(ui, |ui| {
        let content = Frame::new().fill(BG).show(ui, |ui| {
            ui.set_width(ui.available_width());
            header(app, ui);
            separator(ui);
            Frame::new().inner_margin(Margin::same(12)).show(ui, |ui| {
                if matches!(app.phase, Phase::Shot(_) | Phase::ShotSaving(..)) {
                    // Nothing of the recording panels matters now, and the picture needs the room.
                    shot_panel(app, ui, &ctx);
                    return;
                }
                let idle = app.is_idle() || matches!(app.phase, Phase::Review(_));
                ui.columns(3, |cols| {
                    source_panel(app, &mut cols[0], idle);
                    audio_panel(app, &mut cols[1]);
                    output_panel(app, &mut cols[2], idle);
                });
                if matches!(app.phase, Phase::Review(_) | Phase::Exporting(..)) {
                    ui.add_space(4.0);
                    trim_panel(app, ui, &ctx);
                    if app.options.advanced {
                        // Next to Save, where this is decided on.
                        ui.horizontal(|ui| {
                            ui.label(caps(t("When finished"), MUTED));
                            advanced::finish_toggles(app, ui);
                        });
                    }
                } else {
                    if app.options.advanced {
                        ui.add_space(4.0);
                        advanced::panels(app, ui, &ctx);
                    }
                    if app.is_idle()
                        && let Some(path) = app.saved.clone()
                    {
                        ui.add_space(4.0);
                        saved_panel(app, ui, &ctx, path);
                    }
                }
            });
            separator(ui);
            transport(app, ui, &ctx);
        });
        fit_height(&ctx, content.response.rect.height());
    });
    if let Some(left) = app.sleep_left() {
        sleep_notice(app, &ctx, left);
    }
}

/// Covers the app until the computer sleeps, so it cannot be missed.
fn sleep_notice(app: &mut ClipForgeApp, ctx: &egui::Context, left: u32) {
    let frame = Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE_STRONG))
        .corner_radius(PANEL_RADIUS)
        .inner_margin(Margin::same(20));
    let modal = egui::Modal::new(egui::Id::unique("sleep")).frame(frame).show(ctx, |ui| {
        ui.vertical_centered(|ui| {
            ui.set_width(320.0);
            ui.label(caps(t("Going to sleep in"), WARN));
            ui.label(mono(format!("{left}s"), 34.0, WARN));
            let cancel = primary_btn(t("Cancel"))
                .min_size(Vec2::new(320.0, 48.0));
            ui.add(cancel).clicked()
        })
        .inner
    });
    if modal.inner || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.cancel_sleep();
    }
}

/// What can be done with the clip that was just saved.
fn saved_panel(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context, path: std::path::PathBuf) {
    let idx = if app.options.advanced { "07" } else { "04" };
    let folder = path.parent().map(|p| p.display().to_string());
    panel(ui, idx, t("Saved"), folder, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(btn(t("Close"))).on_hover_text(t("The file is kept")).clicked() {
                    app.saved = None;
                }
                send_button(app, ui, ctx, &path);
                if ui.add(btn(copy_label(&path))).on_hover_text(t(COPY_TIP)).clicked() {
                    app.copy_clip(ctx, path.clone());
                }
                if ui.add(btn(t("Folder"))).on_hover_text(t("Show in the file manager")).clicked() {
                    app.open_clip(ctx, path.clone(), recent::reveal);
                }
                if ui.add(btn(t("Open"))).clicked() {
                    app.open_clip(ctx, path.clone(), recent::open);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| clip_name(ui, &path, TEXT));
            });
        });
    });
}

const COPY_TIP: &str = key("Copy the file, to paste it into a chat or a folder");

fn clip_name(ui: &mut Ui, path: &std::path::Path, color: Color32) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    ui.add(egui::Label::new(mono(name, 12.0, color)).truncate()).on_hover_text(path.display().to_string());
}

/// Screenshots are in the same list as clips.
fn copy_label(path: &std::path::Path) -> &'static str {
    let picture = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("jpg"));
    if picture { t("Copy file") } else { t("Copy clip") }
}

fn is_mp4(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

/// Hands an MP4 to another app of the suite; nothing is shown when none is installed.
fn send_button(app: &ClipForgeApp, ui: &mut Ui, ctx: &egui::Context, path: &std::path::Path) {
    if !is_mp4(path) {
        return;
    }
    match app.targets.as_slice() {
        [] => {}
        [one] => {
            if ui.add(btn(&tf("Send to {}", &[&one.name]))).clicked() {
                app.send_clip(ctx, path.to_path_buf(), one);
            }
        }
        several => {
            let button = ui.add(btn(t("Send to…")));
            egui::Popup::menu(&button).show(|ui| {
                for t in several {
                    if ui.button(&t.name).clicked() {
                        app.send_clip(ctx, path.to_path_buf(), t);
                    }
                }
            });
        }
    }
}

/// Size the window to its content: panels gain rows with settings and the trim bar appears after
/// a recording, so a fixed height would cut off the transport row.
///
/// The current size comes from `viewport_rect`, which every backend fills in; `inner_rect` stays
/// `None` on Wayland because windows there cannot read their own position.
fn fit_height(ctx: &egui::Context, height: f32) {
    let (size, pinned, now) = ctx.input(|i| {
        let v = i.viewport();
        (i.viewport_rect().size(), v.maximized == Some(true) || v.fullscreen == Some(true), i.time)
    });
    let id = egui::Id::unique("fit-height");
    let mut fit = ctx.data(|d| d.get_temp::<HeightFit>(id)).unwrap_or_default();
    let request = fit.step(size.y, height.ceil(), pinned, now);
    ctx.data_mut(|d| d.insert_temp(id, fit));
    if let Some(h) = request {
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(Vec2::new(820.0, h)));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(size.x, h)));
        // Look again after the retry interval even if nothing else repaints.
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(HeightFit::RETRY_SECS));
    }
}

/// When to ask the window manager for a new height.
///
/// A compositor can answer a resize with a late configure that restores the old size (KWin does
/// right after the window opens), so while the window does not fit the request is repeated every
/// [`Self::RETRY_SECS`], up to [`Self::MAX_TRIES`] times per height. A window manager that refuses
/// resizes (tiling) is therefore asked a few times and then left alone.
#[derive(Clone, Copy, Debug, Default)]
struct HeightFit {
    target: f32,
    tries: u8,
    last_request: Option<f64>,
}

impl HeightFit {
    const MAX_TRIES: u8 = 4;
    const RETRY_SECS: f64 = 0.4;

    fn step(&mut self, current: f32, target: f32, pinned: bool, now: f64) -> Option<f32> {
        if self.target != target {
            *self = HeightFit { target, ..Default::default() };
        }
        if pinned || (current - target).abs() <= 1.0 || self.tries >= Self::MAX_TRIES {
            return None;
        }
        if self.last_request.is_some_and(|t| now - t < Self::RETRY_SECS) {
            return None;
        }
        self.tries += 1;
        self.last_request = Some(now);
        Some(target)
    }
}

fn separator(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::ZERO, LINE);
}

fn header(app: &mut ClipForgeApp, ui: &mut Ui) {
    Frame::new().inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(mono("▮", 18.0, accent()));
            ui.add_space(10.0);
            ui.label(mono("record", 15.0, TEXT).strong());
            ui.label(mono("/", 15.0, DIM).strong());
            ui.label(mono("smithy", 15.0, TEXT).strong());
            ui.add_space(20.0);
            ui.spacing_mut().item_spacing.x = 8.0;

            // Capture mode.
            let idle = app.is_idle() || matches!(app.phase, Phase::Review(_));
            for (mode, label) in [
                (CaptureMode::Monitor, t("Capture Monitor")),
                (CaptureMode::Window, t("Capture Window")),
                (CaptureMode::Region, t("Region")),
            ] {
                if ui.add_enabled(idle, toggle_btn(app.mode == mode, label)).clicked() {
                    if mode == CaptureMode::Region {
                        app.begin_region_select();
                    } else {
                        app.mode = mode;
                        app.options.window_mode = mode == CaptureMode::Window;
                        app.save_options();
                    }
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Err(e) = &app.ffmpeg {
                    missing_pill(ui, t("ffmpeg missing"), &message(e));
                }
                advanced::language_menu(app, ui);
                recent_clips(app, ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(12.0);
                    let mut advanced = app.options.advanced;
                    mode_switch(ui, &mut advanced);
                    if advanced != app.options.advanced {
                        app.options.advanced = advanced;
                        app.save_options();
                    }
                });
            });
        });
    });
}

/// Header button that opens the list of saved clips.
fn recent_clips(app: &mut ClipForgeApp, ui: &mut Ui) {
    let resp = ui
        .add_enabled(!app.recent.is_empty(), btn(t("Recent")))
        .on_hover_text(t("Recently saved"))
        .on_disabled_hover_text(t("Nothing saved yet"));
    if resp.clicked() {
        ui.data_mut(|d| d.remove::<usize>(egui::Id::unique("sending")));
        app.refresh_recent(ui.ctx());
    }
    egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(620.0);
            ui.horizontal(|ui| {
                ui.label(caps(t("Recently saved"), MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(btn(t("Clear list"))).on_hover_text(t("The files are kept")).clicked() {
                        app.clear_recent();
                        ui.close();
                    }
                });
            });
            let ctx = ui.ctx().clone();
            // The clip whose "Send to…" was pressed: only one popup can be open, so the choice of
            // apps takes the place of the buttons in its row.
            let sending = egui::Id::unique("sending");
            let row = ui.data(|d| d.get_temp::<usize>(sending));
            for (i, path) in app.recent.clone().iter().enumerate() {
                let size = app.recent_sizes.get(i).copied();
                let missing = size == Some(None);
                let back = ui.painter().add(egui::Shape::Noop);
                let line = ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if row == Some(i) {
                            if ui.add(btn(t("Back"))).clicked() {
                                ui.data_mut(|d| d.remove::<usize>(sending));
                            }
                            for t in app.targets.iter().rev() {
                                if ui.add(btn(&t.name)).clicked() {
                                    app.send_clip(&ctx, path.clone(), t);
                                    ui.data_mut(|d| d.remove::<usize>(sending));
                                    ui.close();
                                }
                            }
                            ui.label(caps(t("Send to"), MUTED));
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| clip_name(ui, path, TEXT));
                            return;
                        }
                        if ui.add(btn(t("Folder"))).on_hover_text(t("Show in the file manager")).clicked() {
                            app.open_clip(&ctx, path.clone(), recent::reveal);
                            ui.close();
                        }
                        if !missing {
                            if app.targets.len() < 2 {
                                send_button(app, ui, &ctx, path);
                            } else if is_mp4(path) && ui.add(btn(t("Send to…"))).clicked() {
                                ui.data_mut(|d| d.insert_temp(sending, i));
                            }
                            if ui.add(btn(copy_label(path))).on_hover_text(t(COPY_TIP)).clicked() {
                                app.copy_clip(&ctx, path.clone());
                                ui.close();
                            }
                            if ui.add(btn(t("Open"))).clicked() {
                                app.open_clip(&ctx, path.clone(), recent::open);
                                ui.close();
                            }
                        }
                        let note = match size {
                            Some(Some(bytes)) => fmt_size(bytes),
                            Some(None) => t("missing").to_string(),
                            None => String::new(),
                        };
                        ui.label(mono(note, 11.0, DIM));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            clip_name(ui, path, if missing { DIM } else { TEXT });
                        });
                    });
                });
                let rect = line.response.rect.expand(3.0);
                if ui.rect_contains_pointer(rect) {
                    ui.painter().set(back, egui::Shape::rect_filled(rect, RADIUS, LINE));
                }
            }
        });
}

fn source_panel(app: &mut ClipForgeApp, ui: &mut Ui, enabled: bool) {
    let title = match app.mode {
        CaptureMode::Monitor => t("Monitor"),
        CaptureMode::Window => t("Window"),
        CaptureMode::Region => t("Region"),
    };
    let note = match app.mode {
        CaptureMode::Window => Some(tf("{} open", &[&app.windows.len()])),
        CaptureMode::Monitor => Some(tf("{} connected", &[&app.monitors.len()])),
        CaptureMode::Region => None,
    };
    panel(ui, "01", title, note, |ui| {
        let width = ui.available_width();
        ui.add_enabled_ui(enabled, |ui| match app.mode {
            CaptureMode::Monitor => monitor_combo(app, ui, width, "monitor"),
            CaptureMode::Window => {
                let selected = app
                    .window_id
                    .and_then(|id| app.windows.iter().find(|w| w.id == id))
                    .map_or(t("Select a window…").to_string(), |w| w.label.clone());
                ComboBox::from_id_salt("window")
                    .width(width)
                    .truncate()
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        if app.windows.is_empty() {
                            ui.label(RichText::new(t("No capturable windows")).color(MUTED));
                        }
                        for w in &app.windows {
                            ui.selectable_value(&mut app.window_id, Some(w.id), &w.label);
                        }
                    });
            }
            CaptureMode::Region => {
                monitor_combo(app, ui, width, "region-monitor");
                ui.horizontal(|ui| {
                    match app.region {
                        Some(Region { width, height, x, y, .. }) => {
                            ui.label(mono(format!("{width}×{height}"), 12.0, TEXT));
                            ui.label(mono(format!("@ {x},{y}"), 11.0, DIM));
                        }
                        None => {
                            ui.label(RichText::new(t("No region")).color(MUTED));
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(btn(t("Select…"))).clicked() {
                            app.begin_region_select();
                        }
                    });
                });
            }
        });
        ui.horizontal(|ui| {
            ui.label(caps(t("Delay"), MUTED)).on_hover_text(t("Count down this many seconds after pressing Record or Screenshot."));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let before = app.countdown;
                    // One option per `settings::COUNTDOWNS` entry.
                    let options = [(0, t("Off")), (3, "3s"), (5, "5s"), (10, "10s")];
                    segmented(ui, &mut app.countdown, &options, enabled);
                    if app.countdown != before {
                        settings::save_countdown(app.countdown);
                    }
                });
            });
        });
    });
}

/// Monitor names are built in English, as part of the capture data.
fn monitor_label(m: &MonitorInfo) -> String {
    m.label.replace("(Primary)", t("(Primary)"))
}

fn monitor_combo(app: &mut ClipForgeApp, ui: &mut Ui, width: f32, id: &str) {
    let selected = app
        .monitor_id
        .and_then(|id| app.monitors.iter().find(|m| m.id == id))
        .map_or(t("No display").to_string(), monitor_label);
    let before = app.monitor_id;
    ComboBox::from_id_salt(id)
        .width(width)
        .truncate()
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for m in &app.monitors {
                ui.selectable_value(&mut app.monitor_id, Some(m.id), monitor_label(m));
            }
        });
    if app.monitor_id != before && app.region.is_some_and(|r| Some(r.monitor_id) != app.monitor_id) {
        app.region = None;
    }
}

fn audio_panel(app: &mut ClipForgeApp, ui: &mut Ui) {
    let idle = app.is_idle() || matches!(app.phase, Phase::Review(_));
    panel(ui, "02", t("Audio"), None, |ui| {
        ui.horizontal(|ui| {
            let label = if app.mic_on { t("Mic: On") } else { t("Mic: Off") };
            if ui.add_enabled(idle, toggle_btn(app.mic_on, label)).clicked() {
                app.set_mic(!app.mic_on);
            }
            level_meter(ui, app.meter.get(), app.mic_on && !app.mic_starting());
        });
        ui.horizontal(|ui| {
            ui.label(caps(t("Mic input"), MUTED));
            let selected = app
                .mic_device
                .as_ref()
                .and_then(|id| app.mic_devices.iter().find(|d| &d.id == id))
                .map_or(t("Default input").to_string(), |d| d.name.clone());
            let mut choice = app.mic_device.clone();
            ui.add_enabled_ui(idle, |ui| {
                ComboBox::from_id_salt("mic-device")
                    .width(ui.available_width())
                    .truncate()
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut choice, None, t("Default input"));
                        for d in &app.mic_devices {
                            let name = if d.is_default { tf("{} (default)", &[&d.name]) } else { d.name.clone() };
                            ui.selectable_value(&mut choice, Some(d.id.clone()), name);
                        }
                    });
            });
            if choice != app.mic_device {
                app.set_mic_device(choice);
            }
        });
        sys_audio_source(app, ui, idle);
    });
}

/// Sys Audio source: the whole desktop mix or a single application.
fn sys_audio_source(app: &mut ClipForgeApp, ui: &mut Ui, idle: bool) {
    ui.horizontal(|ui| {
        let label = if app.sys_audio_on { t("Sys Audio: On") } else { t("Sys Audio: Off") };
        let toggle = ui.add_enabled(idle, toggle_btn(app.sys_audio_on, label));
        if toggle.on_hover_text(t("Record what the computer plays")).clicked() {
            app.sys_audio_on = !app.sys_audio_on;
        }
        let selected = app.sys_audio_app.as_ref().map_or(t("All system audio").to_string(), |a| a.name.clone());
        let mut choice = app.sys_audio_app.clone();
        let listed = |a: &AudioApp| app.audio_apps.as_ref().is_ok_and(|l| l.iter().any(|x| x.key == a.key));
        let hint = match &app.audio_apps {
            Err(e) => tf("Single-app capture unavailable: {}", &[&message(e)]),
            Ok(_) => t("Record every sound on the desktop, or only one application. Apps appear \
                        here once they have played audio.")
            .to_string(),
        };
        ui.add_enabled_ui(idle && app.sys_audio_on, |ui| {
            ComboBox::from_id_salt("sys-audio-source")
                .width(ui.available_width())
                .truncate()
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut choice, None, t("All system audio"));
                    if let Some(sel) = app.sys_audio_app.as_ref().filter(|a| !listed(a)) {
                        ui.selectable_value(&mut choice, Some(sel.clone()), tf("{} (not playing)", &[&sel.name]));
                    }
                    if let Ok(apps) = &app.audio_apps {
                        for a in apps {
                            ui.selectable_value(&mut choice, Some(a.clone()), &a.name);
                        }
                    }
                })
                .response
                .on_hover_text(hint);
        });
        if choice != app.sys_audio_app {
            app.sys_audio_app = choice;
        }
    });
}

fn output_panel(app: &mut ClipForgeApp, ui: &mut Ui, enabled: bool) {
    panel(ui, "03", t("Output"), None, |ui| {
        ui.horizontal(|ui| {
            ui.label(caps(t("Format"), MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Right-to-left: list options in reverse so they read MP4 | GIF.
                let mut v = app.format;
                ui.scope(|ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        segmented(ui, &mut v, &[(OutputFormat::Mp4, "MP4"), (OutputFormat::Gif, "GIF")], true);
                    });
                });
                app.format = v;
            });
        });
        ui.horizontal(|ui| {
            ui.label(caps(t("Frame rate"), MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    segmented(ui, &mut app.fps, &[(30, "30"), (60, "60")], enabled);
                });
            });
        });
        ui.horizontal(|ui| {
            ui.label(caps(t("Quality"), MUTED)).on_hover_text(
                t("Variable bitrate (constant quality). Standard suits almost everything; \
                 High spends about twice the bitrate to keep fast game footage sharp."),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let before = app.quality;
                    segmented(
                        ui,
                        &mut app.quality,
                        &[(Quality::Standard, t("Standard")), (Quality::High, t("High"))],
                        enabled,
                    );
                    if app.quality != before {
                        settings::save_quality(app.quality);
                    }
                });
            });
        });
    });
}

/// Which end of the kept range, or of a piece that is cut out, a control moved.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TrimEnd {
    Start,
    End,
    CutStart(usize),
    CutEnd(usize),
}

fn trim_panel(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    let exporting = matches!(app.phase, Phase::Exporting(..));
    let advanced = app.options.advanced;
    let (Phase::Review(review) | Phase::Exporting(review, _)) = &mut app.phase else { return };
    if review.preview.poll(ctx) {
        // Played to the end: back to the first kept frame.
        review.preview.show(first_kept(&review.edit, review.clip.fps));
    }
    let fps = review.clip.fps;
    let duration = review.clip.duration;
    let frame = 1.0 / f64::from(review.clip.fps.max(1));
    let note = Some(tf("{}s kept", &[&num(format!("{:.1}", review.edit.duration(fps) * review.edit.speed))]));
    let mut save = false;
    let mut discard = false;
    let mut moved = None;
    if !advanced {
        review.tool = EditTool::Crop;
    }
    panel(ui, "04", t("Edit"), note, |ui| {
        ui.horizontal(|ui| {
            let picture = (review.clip.width, review.clip.height);
            picture_editor(ui, review, picture, !exporting);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.set_height(PREVIEW_SIZE.y);
                ui.add_enabled_ui(!exporting, |ui| {
                    if let EditTool::Mark(shape) = review.tool {
                        if let Some(secs) = advanced::mark_rows(review, ui, shape) {
                            review.preview.show(secs);
                        }
                    } else {
                        moved = edit_rows(ui, review);
                    }
                });
                ui.horizontal(|ui| {
                    row_label(ui, t("Size"));
                    let (mut w, mut h) = review.edit.size(&review.clip);
                    if app.format == OutputFormat::Gif {
                        (w, h) = encoder::gif_size(w, h);
                    } else {
                        let bytes = review.edit.estimate_bytes(&review.clip);
                        ui.label(mono(format!("~{}", fmt_size(bytes)), 15.0, TEXT))
                            .on_hover_text(t("Estimated size of the saved MP4"));
                    }
                    let secs = fmt_precise(review.edit.duration(fps));
                    ui.label(mono(format!("{w}×{h} · {secs}"), 12.0, MUTED))
                        .on_hover_text(t("Picture size and length of the saved clip"));
                });
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let playing = review.preview.is_playing();
                        let label = if playing { t("Stop preview") } else { t("Play") };
                        let play = ui
                            .add_enabled(!exporting, btn(label))
                            .on_hover_text(t("Play the kept part at the chosen speed, without sound"));
                        if play.clicked() {
                            if playing {
                                review.preview.show(first_kept(&review.edit, fps));
                            } else {
                                review.preview.play(review.edit.kept(fps), review.edit.speed);
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if exporting {
                                ui.spinner();
                            } else {
                                let label = tf("Save {}", &[&app.format.label()]);
                                save = ui.add(primary_btn(&label)).clicked();
                                discard = ui.add(btn(t("Discard"))).clicked();
                            }
                        });
                    });
                });
            });
        });
        ui.add_enabled_ui(!exporting, |ui| {
            let aspect = review.clip.width as f32 / review.clip.height.max(1) as f32;
            let playhead = review.preview.position;
            let thumbs = &review.preview.thumbs;
            let hit = trim_bar(ui, &mut review.edit, &mut review.cut, duration, thumbs, aspect, playhead);
            moved = moved.or(hit).or(cut_row(ui, review));
            if advanced {
                advanced::hide_row(review, ui);
            }
        });
        let cover = cover_filter(&review.edit.hidden, review.edit.cover, review.clip.height);
        if review.preview.set_cover(cover) && review.preview.is_playing() {
            review.preview.play(review.edit.kept(fps), review.edit.speed);
        }
        match moved {
            Some(TrimEnd::Start) => review.preview.show(review.edit.trim.start),
            // The end is exclusive: show the last frame that is kept.
            Some(TrimEnd::End) => review.preview.show((review.edit.trim.end - frame).max(review.edit.trim.start)),
            // The frames that meet where the piece was.
            Some(TrimEnd::CutStart(i)) => review.preview.show((review.edit.cuts[i].start - frame).max(0.0)),
            Some(TrimEnd::CutEnd(i)) => review.preview.show(review.edit.cuts[i].end.min(duration - frame)),
            None => {}
        }
        if undo_keys(ui) {
            undo_edit(review);
        }
        review.history.note(&review.edit, is_busy(ui));
    });
    if save {
        app.save(ctx);
    } else if discard {
        app.discard();
    }
}

/// The rows next to the preview: both ends, the exact crop and the speed. Returns the end that was
/// moved.
fn edit_rows(ui: &mut Ui, review: &mut Review) -> Option<TrimEnd> {
    let (duration, fps) = (review.clip.duration, review.clip.fps);
    let frame = 1.0 / f64::from(fps.max(1));
    let mut moved = None;
    let start = trim_row(ui, t("Start"), review.edit.trim.start);
    if start != 0 {
        review.edit.trim.set_start(review.edit.trim.start + f64::from(start) * frame, duration);
        moved = Some(TrimEnd::Start);
    }
    let end = trim_row(ui, t("End"), review.edit.trim.end);
    if end != 0 {
        review.edit.trim.set_end(review.edit.trim.end + f64::from(end) * frame, duration);
        moved = Some(TrimEnd::End);
    }
    crop_row(ui, &mut review.edit.crop, (review.clip.width, review.clip.height));
    if speed_row(ui, &mut review.edit.speed) && review.preview.is_playing() {
        review.preview.play(review.edit.kept(fps), review.edit.speed);
    }
    moved
}

/// In the middle of a drag or of typing.
pub fn is_busy(ui: &Ui) -> bool {
    ui.input(|i| i.pointer.any_down()) || ui.ctx().text_edit_focused()
}

/// Ctrl+Z, unless it belongs to a text field.
pub fn undo_keys(ui: &Ui) -> bool {
    !ui.ctx().text_edit_focused()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z))
}

fn undo_edit(review: &mut Review) {
    // Text may have been typed until just now.
    review.history.note(&review.edit, false);
    let Some(edit) = review.history.undo() else { return };
    review.edit = edit;
    (review.selected, review.cut, review.marker.selected) = (None, None, None);
    let fps = review.clip.fps;
    if review.preview.is_playing() {
        review.preview.play(review.edit.kept(fps), review.edit.speed);
    } else {
        review.preview.show(first_kept(&review.edit, fps));
    }
}

fn first_kept(edit: &Edit, fps: u32) -> f64 {
    edit.kept(fps).first().map_or(edit.trim.start, |k| k.start)
}

/// Pieces cut out of the middle: a new one, the ends of the selected one, and the way back. Returns
/// the end that was moved.
fn cut_row(ui: &mut Ui, review: &mut Review) -> Option<TrimEnd> {
    let (duration, fps) = (review.clip.duration, review.clip.fps);
    let mut moved = None;
    ui.horizontal(|ui| {
        let add = ui.add(btn(t("Cut out a piece"))).on_hover_text(t("Marks a piece in the middle. Its ends can be dragged on the bar."));
        if add.clicked()
            && let Some(i) = review.edit.add_cut(fps)
        {
            review.cut = Some(i);
            moved = Some(TrimEnd::CutStart(i));
        }
        if let Some((i, cut)) = review.cut.and_then(|i| Some((i, *review.edit.cuts.get(i)?))) {
            ui.add_space(4.0);
            for (name, secs, start) in [(t("From"), cut.start, true), (t("To"), cut.end, false)] {
                ui.label(caps(name, MUTED));
                for (label, tip, by) in [("‹", t("One frame earlier"), -1.0), ("›", t("One frame later"), 1.0)] {
                    if by > 0.0 {
                        ui.label(mono(fmt_precise(secs), 12.0, TEXT));
                    }
                    if ui.add(btn(label)).on_hover_text(tip).clicked() {
                        review.edit.move_cut(i, start, secs + by / f64::from(fps.max(1)), duration);
                        moved = Some(if start { TrimEnd::CutStart(i) } else { TrimEnd::CutEnd(i) });
                    }
                }
            }
            if ui.add(btn(t("Restore"))).on_hover_text(t("Keep this piece after all")).clicked() {
                review.edit.cuts.remove(i);
                review.cut = None;
                moved = None;
                review.preview.show(cut.start);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let undo = ui.add_enabled(review.history.can_undo(), btn(t("Undo")));
            if undo.on_hover_text(t("Take back the last change")).clicked() {
                undo_edit(review);
                moved = None;
            }
            let note = match review.edit.cuts.len() {
                // The room goes to the selected piece.
                _ if review.cut.is_some() => return,
                0 => return,
                1 => t("1 piece cut out").to_string(),
                n => tf("{} pieces cut out", &[&n]),
            };
            ui.add(egui::Label::new(mono(note, 11.0, DIM)).truncate());
        });
    });
    moved
}

const PREVIEW_SIZE: Vec2 = Vec2::new(384.0, 216.0);

/// Preview frame, letterboxed into a fixed box so the window height never depends on the clip.
/// Dragging on it crops or hides: a new area, or an existing one by its inside, edges and corners.
fn picture_editor(ui: &mut Ui, review: &mut Review, picture: (u32, u32), enabled: bool) {
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(PREVIEW_SIZE, sense);
    let whole = View::fit(rect, picture);
    if let EditTool::Mark(shape) = review.tool {
        if enabled {
            review.marker.edit(ui, &resp, &mut review.edit.marks, shape, whole);
        }
        paint_picture(ui, review, rect, whole, enabled);
        return;
    }
    let (crop, hidden) = (&mut review.edit.crop, &mut review.edit.hidden);
    Areas { crop, hidden, selected: &mut review.selected, tool: review.tool }.edit(ui, &resp, whole, enabled);
    paint_picture(ui, review, rect, whole, false);
}

/// The frame as it will be saved, and what is being changed on it.
fn paint_picture(ui: &Ui, review: &mut Review, rect: Rect, whole: View, marking: bool) {
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::ZERO, BG);
    if let Some(t) = &review.preview.frame {
        p.image(t.id(), whole.rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    }
    // Half a frame of tolerance, as the times are rounded.
    let now = review.preview.time() + 0.5 / f64::from(review.clip.fps.max(1));
    let seen = |m: &Mark| m.when.is_none_or(|(from, to)| (from..to).contains(&now));
    review.marker.paint(p, &review.edit.marks, whole, marking, seen);
    p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, LINE_STRONG), egui::StrokeKind::Inside);
    let (crop, hidden) = (&mut review.edit.crop, &mut review.edit.hidden);
    Areas { crop, hidden, selected: &mut review.selected, tool: review.tool }.paint(p, whole);
}

/// The parts of a picture that are kept or hidden, for clips and screenshots.
pub struct Areas<'a> {
    pub crop: &'a mut Option<Crop>,
    pub hidden: &'a mut Vec<Crop>,
    /// The hidden part last touched.
    pub selected: &'a mut Option<usize>,
    pub tool: EditTool,
}

impl Areas<'_> {
    /// Let the pointer draw, move and resize them.
    pub fn edit(&mut self, ui: &Ui, resp: &egui::Response, whole: View, enabled: bool) {
        let (view, scale, picture) = (whole.rect, whole.scale, whole.picture);
        let on_view = |c: Crop| whole.area(c);
        let to_picture = |p: Pos2| ((p - view.min) / scale).to_pos2();

        let hiding = self.tool == EditTool::Hide;
        // What a press at `pos` takes hold of, and which hidden area that is.
        let hold = |areas: &Self, pos: Pos2| -> (Option<usize>, CropPart) {
            if !hiding {
                return (None, grab_part(areas.crop.map(on_view), pos));
            }
            // The selected area first, then the ones on top.
            let all = (*areas.selected).into_iter().chain((0..areas.hidden.len()).rev());
            all.filter_map(|i| Some((Some(i), grab_part(Some(on_view(*areas.hidden.get(i)?)), pos))))
                .find(|(_, part)| *part != CropPart::New)
                .unwrap_or((None, CropPart::New))
        };

        let id = resp.id.with("grab");
        let pressed = ui.input(|i| i.pointer.press_origin());
        if (resp.drag_started() || resp.clicked())
            && let Some(from) = pressed.or(resp.interact_pointer_pos())
        {
            let (area, part) = hold(self, from);
            let before = if hiding { area.map(|i| self.hidden[i]) } else { *self.crop };
            if hiding {
                *self.selected = area;
            }
            if resp.drag_started() {
                ui.data_mut(|d| d.insert_temp(id, CropGrab { part, from, before }));
            }
        }
        if resp.dragged()
            && let (Some(pos), Some(grab)) = (resp.interact_pointer_pos(), ui.data(|d| d.get_temp::<CropGrab>(id)))
        {
            let area = grab.drag_to(to_picture(grab.from), to_picture(pos), picture);
            if hiding {
                let area = area.unwrap_or(Crop::full(picture));
                match *self.selected {
                    Some(i) => self.hidden[i] = area,
                    None => {
                        *self.selected = Some(self.hidden.len());
                        self.hidden.push(area);
                    }
                }
            } else {
                *self.crop = area;
            }
        }
        if enabled && let Some(pos) = resp.hover_pos() {
            let part = match ui.data(|d| d.get_temp::<CropGrab>(id)) {
                Some(grab) if resp.dragged() => grab.part,
                _ => hold(self, pos).1,
            };
            ui.ctx().set_cursor_icon(part.cursor());
        }
        if !resp.dragged() && if hiding { self.hidden.is_empty() } else { self.crop.is_none() } {
            resp.clone().on_hover_text(if hiding {
                t("Drag over what nobody should see")
            } else {
                t("Drag to crop the picture")
            });
        }
    }

    pub fn paint(&self, p: &egui::Painter, whole: View) {
        let view = whole.rect;
        let on_view = |c: Crop| whole.area(c);
        let hiding = self.tool == EditTool::Hide;
        if let Some(kept) = self.crop.map(on_view) {
            for cut in [
                view.with_max_y(kept.top()),
                view.with_min_y(kept.bottom()),
                Rect::from_x_y_ranges(view.left()..=kept.left(), kept.y_range()),
                Rect::from_x_y_ranges(kept.right()..=view.right(), kept.y_range()),
            ] {
                p.rect_filled(cut, CornerRadius::ZERO, Color32::from_black_alpha(170));
            }
            p.rect_stroke(kept, CornerRadius::ZERO, Stroke::new(1.5, accent()), egui::StrokeKind::Inside);
            if self.tool == EditTool::Crop {
                handles(p, kept);
            }
        }
        // The frame already shows the areas as they will be saved; mark where they can be grabbed.
        for (i, area) in self.hidden.iter().enumerate().filter(|_| hiding) {
            let area = on_view(*area);
            let selected = *self.selected == Some(i);
            let color = if selected { TEXT } else { MUTED };
            p.rect_stroke(area, CornerRadius::ZERO, Stroke::new(1.0, color), egui::StrokeKind::Inside);
            if selected {
                handles(p, area);
            }
        }
    }
}

pub fn handles(p: &egui::Painter, area: Rect) {
    for corner in [area.left_top(), area.right_top(), area.left_bottom(), area.right_bottom()] {
        p.rect_filled(Rect::from_center_size(corner, Vec2::splat(6.0)), CornerRadius::same(1), TEXT);
    }
}

/// What a drag on the preview changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CropPart {
    New,
    Move,
    /// Edges that follow the pointer: -1 is left or top, 1 is right or bottom, 0 stays.
    Edges(i8, i8),
}

impl CropPart {
    pub fn cursor(self) -> egui::CursorIcon {
        match self {
            CropPart::New => egui::CursorIcon::Crosshair,
            CropPart::Move => egui::CursorIcon::Move,
            CropPart::Edges(_, 0) => egui::CursorIcon::ResizeHorizontal,
            CropPart::Edges(0, _) => egui::CursorIcon::ResizeVertical,
            CropPart::Edges(x, y) if x == y => egui::CursorIcon::ResizeNwSe,
            CropPart::Edges(..) => egui::CursorIcon::ResizeNeSw,
        }
    }
}

pub fn grab_part(crop: Option<Rect>, pos: Pos2) -> CropPart {
    const REACH: f32 = 6.0;
    let Some(r) = crop.filter(|r| r.expand(REACH).contains(pos)) else { return CropPart::New };
    let edge = |p: f32, min: f32, max: f32| {
        // The nearer edge, and none in the middle third so that a small crop can still be moved.
        let reach = REACH.min((max - min) / 3.0);
        if p < min + reach {
            -1
        } else if p > max - reach {
            1
        } else {
            0
        }
    };
    match (edge(pos.x, r.left(), r.right()), edge(pos.y, r.top(), r.bottom())) {
        (0, 0) => CropPart::Move,
        (x, y) => CropPart::Edges(x, y),
    }
}

/// A drag in progress on the preview.
#[derive(Clone, Copy)]
struct CropGrab {
    part: CropPart,
    /// Where the button went down, on screen.
    from: Pos2,
    before: Option<Crop>,
}

impl CropGrab {
    /// Crop after dragging between two points of the picture. `None` once it is the whole picture.
    fn drag_to(&self, from: Pos2, to: Pos2, picture: (u32, u32)) -> Option<Crop> {
        let max = Pos2::new(picture.0 as f32, picture.1 as f32);
        let old = self.before.unwrap_or(Crop::full(picture));
        let min = Pos2::new(old.x as f32, old.y as f32);
        let old = Rect::from_min_size(min, Vec2::new(old.width as f32, old.height as f32));
        let by = to - from;
        let side = Crop::MIN_SIDE as f32;
        // One axis: edge -1 or 1 follows the pointer but stops short of the opposite one.
        let axis = |edge: i8, lo: f32, hi: f32, by: f32, max: f32| match edge {
            -1 => ((lo + by).clamp(0.0, (hi - side).max(0.0)), hi),
            1 => (lo, (hi + by).clamp((lo + side).min(max), max)),
            _ => (lo, hi),
        };
        let ((x0, x1), (y0, y1)) = match self.part {
            CropPart::New => {
                let clamp = |p: Pos2| p.clamp(Pos2::ZERO, max);
                let r = Rect::from_two_pos(clamp(from), clamp(to));
                ((r.left(), r.right()), (r.top(), r.bottom()))
            }
            CropPart::Move => {
                let by = by.clamp(Pos2::ZERO - old.min, max - old.max);
                let r = old.translate(by);
                ((r.left(), r.right()), (r.top(), r.bottom()))
            }
            CropPart::Edges(x, y) => (
                axis(x, old.left(), old.right(), by.x, max.x),
                axis(y, old.top(), old.bottom(), by.y, max.y),
            ),
        };
        // Whole pairs of pixels for every edge, so the ones that are not dragged never move.
        let pair = |v: f32| (v / 2.0).round() as u32 * 2;
        let crop = Crop { x: pair(x0), y: pair(y0), width: pair(x1) - pair(x0), height: pair(y1) - pair(y0) };
        let crop = crop.fit(picture);
        (crop != Crop::full(picture)).then_some(crop)
    }
}

/// Exact crop values, for when dragging is too coarse, and the way back to the whole picture.
pub fn crop_row(ui: &mut Ui, crop: &mut Option<Crop>, picture: (u32, u32)) {
    ui.horizontal(|ui| {
        row_label(ui, t("Crop"));
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().button_padding.x = 4.0;
        ui.spacing_mut().interact_size.x = 42.0;
        ui.style_mut().override_font_id = Some(FontId::monospace(12.0));
        let mut c = crop.unwrap_or(Crop::full(picture));
        let field = |ui: &mut Ui, v: &mut u32, max: u32, tip: &str| {
            // Applied when typing is finished: "1" on the way to "1280" is not a width.
            let drag = egui::DragValue::new(v).speed(2.0).range(0..=max).update_while_editing(false);
            ui.add(drag).on_hover_text(tip).changed()
        };
        let mut changed = field(ui, &mut c.width, picture.0, t("Width"));
        ui.label(mono("×", 12.0, DIM));
        changed |= field(ui, &mut c.height, picture.1, t("Height"));
        ui.label(mono("@", 12.0, DIM));
        changed |= field(ui, &mut c.x, picture.0, t("Distance from the left"));
        ui.label(mono(",", 12.0, DIM));
        changed |= field(ui, &mut c.y, picture.1, t("Distance from the top"));
        if changed {
            let fitted = c.fit(picture);
            *crop = (fitted != Crop::full(picture)).then_some(fitted);
        }
        ui.add_space(4.0);
        ui.style_mut().override_font_id = None;
        let reset = ui.add_enabled(crop.is_some(), btn(t("Reset"))).on_hover_text(t("Keep the whole picture"));
        if reset.clicked() {
            *crop = None;
        }
    });
}

/// Playback speed of the saved clip. True when it was changed.
fn speed_row(ui: &mut Ui, speed: &mut f64) -> bool {
    let before = *speed;
    ui.horizontal(|ui| {
        row_label(ui, t("Speed"));
        let labels = SPEEDS.map(|v| num(format!("{v}x")));
        let options: Vec<(f64, &str)> = SPEEDS.into_iter().zip(labels.iter().map(String::as_str)).collect();
        segmented(ui, speed, &options, true);
    });
    *speed != before
}

/// Label column of the rows next to the preview.
pub fn row_label(ui: &mut Ui, name: &str) {
    let width = i18n::pick(44.0, 78.0);
    ui.allocate_ui_with_layout(Vec2::new(width, CONTROL_H), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(width);
        ui.label(caps(name, MUTED));
    });
}

/// Time of one end of the kept range with single-frame steps. Returns the frames to move by.
fn trim_row(ui: &mut Ui, name: &str, secs: f64) -> i32 {
    let mut step = 0;
    ui.horizontal(|ui| {
        row_label(ui, name);
        ui.label(mono(fmt_precise(secs), 15.0, TEXT));
        ui.add_space(8.0);
        for (label, tip, by) in [(t("-1 frame"), t("One frame earlier"), -1), (t("+1 frame"), t("One frame later"), 1)] {
            if ui.add(btn(label)).on_hover_text(tip).clicked() {
                step = by;
            }
        }
    });
    step
}

/// Range bar over a filmstrip of the clip, with two handles for the kept range and two for every
/// piece that is cut out. Returns the end that was moved.
fn trim_bar(
    ui: &mut Ui,
    edit: &mut Edit,
    selected: &mut Option<usize>,
    duration: f64,
    thumbs: &[Option<egui::TextureHandle>],
    aspect: f32,
    playhead: Option<f64>,
) -> Option<TrimEnd> {
    let size = Vec2::new(ui.available_width(), 44.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let track = rect.shrink2(Vec2::new(6.0, 2.0));
    let to_x = |t: f64| track.left() + (t / duration.max(1e-6)) as f32 * track.width();
    let to_t = |x: f32| (((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64) * duration;

    let mut moved = None;
    let id = resp.id.with("handle");
    // Not yet while the button has only gone down: which handle is meant is decided below.
    if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
        let inside = edit.cuts.iter().position(|c| (to_x(c.start)..=to_x(c.end)).contains(&pos.x));
        if resp.drag_started() || resp.clicked() {
            // Where the button went down, not where the drag was noticed.
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            let nearest = nearest_end(edit, |t| (from.x - to_x(t)).abs());
            ui.data_mut(|d| d.insert_temp(id, nearest));
            *selected = match nearest {
                TrimEnd::CutStart(i) | TrimEnd::CutEnd(i) => Some(i),
                _ => inside,
            };
        }
        let handle = ui.data(|d| d.get_temp::<TrimEnd>(id)).unwrap_or(TrimEnd::Start);
        // A click on a piece only selects it.
        if inside.is_none() || !resp.clicked() {
            let before = edit.clone();
            let secs = to_t(pos.x);
            match handle {
                TrimEnd::Start => edit.trim.set_start(secs, duration),
                TrimEnd::End => edit.trim.set_end(secs, duration),
                TrimEnd::CutStart(i) => edit.move_cut(i, true, secs, duration),
                TrimEnd::CutEnd(i) => edit.move_cut(i, false, secs, duration),
            }
            moved = (*edit != before).then_some(handle);
        }
    }
    let trim = edit.trim;

    let p = ui.painter();
    p.rect_filled(track, CornerRadius::ZERO, LINE_STRONG);
    let cell = Vec2::new(track.width() / thumbs.len().max(1) as f32, track.height());
    for (i, t) in thumbs.iter().enumerate() {
        let Some(t) = t else { continue };
        let min = track.min + Vec2::new(i as f32 * cell.x, 0.0);
        p.image(t.id(), Rect::from_min_size(min, cell), cover_uv(aspect, cell.x / cell.y), Color32::WHITE);
    }
    let kept = Rect::from_x_y_ranges(to_x(trim.start)..=to_x(trim.end), track.y_range());
    for cut in [track.with_max_x(kept.left()), track.with_min_x(kept.right())] {
        p.rect_filled(cut, CornerRadius::ZERO, Color32::from_black_alpha(190));
    }
    p.rect_stroke(kept, CornerRadius::ZERO, Stroke::new(2.0, accent()), egui::StrokeKind::Inside);
    for (i, cut) in edit.cuts.iter().enumerate() {
        let gone = Rect::from_x_y_ranges(to_x(cut.start)..=to_x(cut.end), track.y_range());
        p.rect_filled(gone, CornerRadius::ZERO, Color32::from_black_alpha(190));
        let color = if *selected == Some(i) { WARN } else { MUTED };
        for x in [gone.left(), gone.right()] {
            let h = Rect::from_center_size(Pos2::new(x, rect.center().y), Vec2::new(4.0, rect.height()));
            p.rect_filled(h, CornerRadius::same(1), color);
        }
    }
    if let Some(t) = playhead {
        p.vline(to_x(t), track.y_range(), Stroke::new(2.0, TEXT));
    }
    for t in [trim.start, trim.end] {
        let h = Rect::from_center_size(Pos2::new(to_x(t), rect.center().y), Vec2::new(6.0, rect.height()));
        p.rect_filled(h, CornerRadius::same(1), TEXT);
    }
    moved
}

/// The handle with the smallest `distance`. Of handles in the same place, the kept range's come last,
/// so that a piece at the very start or end can still be made shorter.
fn nearest_end(edit: &Edit, distance: impl Fn(f64) -> f32) -> TrimEnd {
    let cuts = edit.cuts.iter().enumerate();
    cuts.flat_map(|(i, c)| [(TrimEnd::CutStart(i), c.start), (TrimEnd::CutEnd(i), c.end)])
        .chain([(TrimEnd::Start, edit.trim.start), (TrimEnd::End, edit.trim.end)])
        .min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
        .map_or(TrimEnd::Start, |(end, _)| end)
}

/// Texture area that fills a cell of aspect `cell` with a picture of aspect `image`, cropping the
/// sides that stick out.
fn cover_uv(image: f32, cell: f32) -> Rect {
    let size = if image > cell { Vec2::new(cell / image, 1.0) } else { Vec2::new(1.0, image / cell) };
    Rect::from_center_size(Pos2::new(0.5, 0.5), size)
}

pub fn fmt_precise(secs: f64) -> String {
    // Whole hundredths first, so 0.29 does not become 0.28 and single frames show up.
    let hundredths = (secs.max(0.0) * 100.0).round() as u64;
    num(format!("{}.{:02}", fmt_clock((hundredths / 100) as f64), hundredths % 100))
}

fn transport(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    Frame::new().inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let recording = app.recording().map(|r| (r.elapsed(), r.is_paused()));
            let blocker = app.record_blocker();
            let idle = recording.is_none() && app.countdown_left().is_none();

            let record = ui
                .add_enabled(blocker.is_none(), primary_btn(t("Record")))
                .on_disabled_hover_text(t(blocker.unwrap_or_default()));
            if record.clicked() {
                app.record();
            }
            let blocker = app.shot_blocker();
            let shot = ui
                .add_enabled(blocker.is_none(), btn(t("Screenshot")))
                .on_hover_text(t("Take a picture of the same source. This window moves out of the way."))
                .on_disabled_hover_text(t(blocker.unwrap_or_default()));
            if shot.clicked() {
                app.shoot(ctx);
            }
            let pause_label = if recording.is_some_and(|(_, p)| p) { t("Resume") } else { t("Pause") };
            if ui.add_enabled(recording.is_some(), btn(pause_label)).clicked() {
                app.toggle_pause();
            }
            let countdown = app.countdown_left();
            if countdown.is_some() {
                if ui.add(btn(t("Cancel"))).clicked() {
                    app.cancel_countdown();
                }
            } else if ui.add_enabled(recording.is_some(), btn(t("Stop"))).clicked() {
                app.stop_recording(ctx);
            }

            ui.add_space(10.0);
            let (secs, color, tag) = match recording {
                Some((d, true)) => (d.as_secs_f64(), WARN, Some((t("Paused"), WARN))),
                Some((d, false)) => {
                    let blink = (ui.input(|i| i.time) * 2.0) as i64 % 2 == 0;
                    (d.as_secs_f64(), TEXT, Some((t("Rec"), if blink { REC } else { DIM })))
                }
                None => match &app.phase {
                    Phase::Review(r) | Phase::Exporting(r, _) => (r.clip.duration, MUTED, None),
                    _ => (0.0, DIM, None),
                },
            };
            if let Some((tag, c)) = tag {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, c);
                ui.label(caps(tag, c));
            }
            match countdown {
                Some(left) => {
                    ui.label(caps(t("Starts in"), WARN));
                    ui.label(mono(format!("{left}s"), 22.0, WARN));
                }
                None => {
                    ui.label(mono(fmt_clock(secs), 22.0, color));
                    let size = app.recording().and_then(|r| r.estimated_bytes());
                    if let Some(bytes) = size.filter(|_| app.format == OutputFormat::Mp4) {
                        ui.label(mono(format!("~{}", fmt_size(bytes)), 11.0, MUTED))
                            .on_hover_text(t("Estimated size of the MP4 so far"));
                    }
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let quality = match app.quality {
                    Quality::Standard => String::new(),
                    q => format!(" · {}", t(q.label())),
                };
                let extras = advanced::active(app);
                let failed = app.status.as_ref().is_some_and(|s| s.kind == StatusKind::Error);
                // An error needs the room to be read, and a screenshot has nothing to do with it.
                if !failed && !matches!(app.phase, Phase::Shot(_) | Phase::ShotSaving(..)) {
                    ui.label(mono(format!("{extras}{} · {} fps{quality}", app.format.label(), app.fps), 11.0, DIM));
                }
                if let Some(version) = app.newer.as_ref().filter(|_| idle && app.status.is_none())
                    && ui.add(btn(&tf("Version {} is available", &[version]))).on_hover_text(t("Open the download page")).clicked()
                {
                    crate::update::open_page("record-smithy", settings::suite_dir());
                }
                if matches!(app.phase, Phase::Starting(_) | Phase::Finalizing(_)) {
                    ui.spinner();
                }
                if failed {
                    let copy = ui.add(btn(t("Copy error report")));
                    if copy.on_hover_text(t("Copies the details to pass on. Nothing is sent.")).clicked() {
                        app.copy_report(ctx);
                    }
                }
                if let Some(s) = &app.status {
                    let color = match s.kind {
                        StatusKind::Info => MUTED,
                        StatusKind::Ok => OK,
                        StatusKind::Error => ERR,
                    };
                    ui.add(egui::Label::new(mono(message(&s.text), 11.0, color)).truncate())
                        .on_hover_text(message(&s.text));
                }
            });
        });
    });
}

// ------------------------------------------------------------------ region overlay

/// Full-screen overlay showing a still of the monitor; drag to select, Enter/release to confirm,
/// Esc to cancel. Coordinates are mapped back into screenshot pixels, so DPI scaling never skews
/// the selection.
pub fn region_overlay(sel: &mut RegionSelect, ui: &mut Ui) -> OverlayAction {
    let mut action = OverlayAction::None;
    if ui.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested()) {
        return OverlayAction::Cancel;
    }
    egui::CentralPanel::no_frame().show(ui, |ui| {
        let rect = ui.max_rect();
        let resp = ui.allocate_rect(rect, Sense::drag());
        let painter = ui.painter_at(rect);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(sel.texture.id(), rect, uv, Color32::WHITE);
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(140));

        if resp.drag_started()
            && let Some(p) = resp.interact_pointer_pos()
        {
            sel.drag = Some((p, p));
        }
        if resp.dragged()
            && let (Some(p), Some((a, _))) = (resp.interact_pointer_pos(), sel.drag)
        {
            sel.drag = Some((a, p));
        }

        if let Some((a, b)) = sel.drag {
            let r = Rect::from_two_pos(a, b).intersect(rect);
            let sub_uv = Rect::from_min_max(
                ((r.min - rect.min) / rect.size()).to_pos2(),
                ((r.max - rect.min) / rect.size()).to_pos2(),
            );
            painter.image(sel.texture.id(), r, sub_uv, Color32::WHITE);
            painter.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.5, accent()), egui::StrokeKind::Outside);
            let region = to_region(r, rect, sel.image_size, sel.monitor.id);
            painter.text(
                r.left_bottom() + Vec2::new(0.0, 6.0),
                egui::Align2::LEFT_TOP,
                format!("{}×{}", region.width, region.height),
                FontId::monospace(12.0),
                TEXT,
            );
            let confirm = resp.drag_stopped() || ui.input(|i| i.key_pressed(egui::Key::Enter));
            if confirm {
                if region.width >= 16 && region.height >= 16 {
                    action = OverlayAction::Confirm(region);
                } else {
                    sel.drag = None;
                }
            }
        }

        let hint = t("Drag to select a region  ·  Esc to cancel");
        let pos = rect.center_top() + Vec2::new(0.0, 28.0);
        let galley = painter.layout_no_wrap(hint.to_string(), FontId::proportional(14.0), TEXT);
        let bg = Rect::from_center_size(pos + Vec2::new(0.0, galley.size().y / 2.0), galley.size() + Vec2::new(24.0, 14.0));
        painter.rect(bg, RADIUS, PANEL, Stroke::new(1.0, LINE_STRONG), egui::StrokeKind::Inside);
        painter.galley(bg.min + Vec2::new(12.0, 7.0), galley, TEXT);
    });
    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    action
}

/// Map an overlay rectangle to screenshot pixel coordinates.
pub fn to_region(sel: Rect, view: Rect, image_size: [u32; 2], monitor_id: u32) -> Region {
    let sx = image_size[0] as f32 / view.width();
    let sy = image_size[1] as f32 / view.height();
    let x0 = ((sel.min.x - view.min.x) * sx).round().clamp(0.0, image_size[0] as f32) as u32;
    let y0 = ((sel.min.y - view.min.y) * sy).round().clamp(0.0, image_size[1] as f32) as u32;
    let x1 = ((sel.max.x - view.min.x) * sx).round().clamp(0.0, image_size[0] as f32) as u32;
    let y1 = ((sel.max.y - view.min.y) * sy).round().clamp(0.0, image_size[1] as f32) as u32;
    Region { monitor_id, x: x0, y: y0, width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::Trim;

    #[test]
    fn panels_of_a_row_follow_the_tallest_and_shrink_again() {
        let frame = |row, n, heights: [f32; 3]| heights.iter().fold(row, |row, h| Some(note_height(row, n, *h)));
        let row = frame(None, 1, [60.0, 100.0, 80.0]);
        let row = frame(row, 2, [60.0, 40.0, 80.0]);
        assert_eq!(row.unwrap().2, 100.0);
        assert_eq!(frame(row, 3, [60.0, 40.0, 80.0]).unwrap().2, 80.0);
    }

    #[test]
    fn overlay_maps_to_physical_pixels() {
        // A 1440×900 point view of a 2880×1800 Retina screenshot.
        let view = Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0));
        let sel = Rect::from_min_max(Pos2::new(100.0, 50.0), Pos2::new(420.0, 290.0));
        let r = to_region(sel, view, [2880, 1800], 7);
        assert_eq!(r, Region { monitor_id: 7, x: 200, y: 100, width: 640, height: 480 });
    }

    #[test]
    fn height_fit_retries_after_a_compositor_restores_the_old_size() {
        let mut f = HeightFit::default();
        assert_eq!(f.step(300.0, 324.0, false, 0.0), Some(324.0));
        // KWin's late configure put it back to 300 before the next frame.
        assert_eq!(f.step(300.0, 324.0, false, 0.1), None, "too soon to ask again");
        assert_eq!(f.step(300.0, 324.0, false, 0.45), Some(324.0));
        assert_eq!(f.step(324.0, 324.0, false, 0.5), None, "fits");
    }

    #[test]
    fn height_fit_gives_up_on_a_window_manager_that_refuses() {
        let mut f = HeightFit::default();
        let asked = (0..200).filter(|i| f.step(300.0, 324.0, false, *i as f64 * 0.05).is_some()).count();
        assert_eq!(asked, usize::from(HeightFit::MAX_TRIES));
        // A new target (the trim panel appeared) is asked for again.
        assert_eq!(f.step(300.0, 428.0, false, 20.0), Some(428.0));
    }

    #[test]
    fn height_fit_skips_maximized_and_fullscreen_windows() {
        let mut f = HeightFit::default();
        assert_eq!(f.step(780.0, 324.0, true, 0.0), None);
        assert_eq!(f.step(780.0, 324.0, false, 0.1), Some(324.0), "un-maximized: fit again");
    }

    #[test]
    fn precise_time_shows_hundredths() {
        assert_eq!(fmt_precise(0.29), "00:00.29");
        assert_eq!(fmt_precise(59.999), "01:00.00");
        assert_eq!(fmt_precise(61.5), "01:01.50");
    }

    #[test]
    fn the_nearest_handle_is_taken_and_pieces_go_first() {
        let cuts = vec![Trim { start: 2.0, end: 4.0 }];
        let edit = Edit { cuts, ..Edit::new(10.0) };
        let at = |edit: &Edit, t: f64| nearest_end(edit, |h| (h - t).abs() as f32);
        assert_eq!(at(&edit, 0.4), TrimEnd::Start);
        assert_eq!(at(&edit, 1.6), TrimEnd::CutStart(0));
        assert_eq!(at(&edit, 4.5), TrimEnd::CutEnd(0));
        assert_eq!(at(&edit, 9.0), TrimEnd::End);
        let at_start = Edit { cuts: vec![Trim { start: 0.0, end: 4.0 }], ..edit };
        assert_eq!(at(&at_start, 0.0), TrimEnd::CutStart(0));
    }

    #[test]
    fn cover_crops_the_longer_side() {
        let wide = cover_uv(2.0, 1.0);
        assert_eq!((wide.min.x, wide.max.x, wide.height()), (0.25, 0.75, 1.0));
        let tall = cover_uv(0.5, 1.0);
        assert_eq!((tall.min.y, tall.max.y, tall.width()), (0.25, 0.75, 1.0));
    }

    #[test]
    fn preview_drags_draw_move_and_resize_the_crop() {
        let picture = (1920, 1080);
        let drag = |part, before, from: (f32, f32), to: (f32, f32)| {
            let grab = CropGrab { part, from: Pos2::ZERO, before };
            grab.drag_to(from.into(), to.into(), picture).map(|c| (c.x, c.y, c.width, c.height))
        };
        // Drawn from any corner, and past the picture's edge.
        assert_eq!(drag(CropPart::New, None, (900.0, 700.0), (101.0, 200.0)), Some((102, 200, 798, 500)));
        assert_eq!(drag(CropPart::New, None, (1000.0, 500.0), (5000.0, 5000.0)), Some((1000, 500, 920, 580)));
        assert_eq!(drag(CropPart::New, None, (-50.0, -50.0), (5000.0, 5000.0)), None, "the whole picture");

        let c = Some(Crop { x: 100, y: 200, width: 640, height: 360 });
        assert_eq!(drag(CropPart::Move, c, (0.0, 0.0), (50.0, -20.0)), Some((150, 180, 640, 360)));
        assert_eq!(drag(CropPart::Move, c, (0.0, 0.0), (9999.0, -999.0)), Some((1280, 0, 640, 360)));
        assert_eq!(drag(CropPart::Edges(-1, 0), c, (0.0, 0.0), (40.0, 77.0)), Some((140, 200, 600, 360)));
        assert_eq!(drag(CropPart::Edges(1, 1), c, (0.0, 0.0), (-9999.0, 60.0)), Some((100, 200, 16, 420)));
        assert_eq!(drag(CropPart::Edges(-1, -1), c, (0.0, 0.0), (9999.0, -999.0)), Some((724, 0, 16, 560)));
    }

    #[test]
    fn crop_is_grabbed_by_edges_corners_and_inside() {
        let r = Rect::from_min_max(Pos2::new(50.0, 50.0), Pos2::new(150.0, 100.0));
        let part = |x, y| grab_part(Some(r), Pos2::new(x, y));
        assert_eq!(part(100.0, 75.0), CropPart::Move);
        assert_eq!(part(52.0, 75.0), CropPart::Edges(-1, 0));
        assert_eq!(part(153.0, 103.0), CropPart::Edges(1, 1));
        assert_eq!(part(148.0, 48.0), CropPart::Edges(1, -1));
        assert_eq!(part(20.0, 75.0), CropPart::New);
        assert_eq!(grab_part(None, Pos2::new(100.0, 75.0)), CropPart::New);
        // Even a tiny crop can be moved.
        let tiny = Rect::from_center_size(Pos2::new(10.0, 10.0), Vec2::splat(6.0));
        assert_eq!(grab_part(Some(tiny), tiny.center()), CropPart::Move);
    }

    #[test]
    fn overlay_clamps_outside_selection() {
        let view = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 100.0));
        let sel = Rect::from_min_max(Pos2::new(-50.0, -50.0), Pos2::new(150.0, 150.0));
        let r = to_region(sel, view, [100, 100], 0);
        assert_eq!((r.x, r.y, r.width, r.height), (0, 0, 100, 100));
    }
}
