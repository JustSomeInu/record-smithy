//! The Advanced panels: hotkeys, mouse clicks and camera, what happens after saving, and hiding
//! parts of the picture. Everything here is optional; the basic toolbar works without it.

use eframe::egui::{self, Align, ComboBox, Layout, RichText, Ui};

use crate::app::{ClipForgeApp, EditTool, Phase, Review};
use crate::camera::{CameraSize, Corner};
use crate::clicks;
use crate::encoder::{Cover, Crop};
use crate::hotkeys::{Action, Combo};
use crate::i18n::{self, Language, message, t, tf};
use crate::marks::Shape;
use crate::ui::{DIM, ERR, MUTED, btn, caps, fmt_precise, mono, panel, row_label, segmented, toggle_btn};

/// Row of panels below the basic ones, while nothing is being edited.
pub fn panels(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    ui.columns(3, |cols| {
        overlay_panel(app, &mut cols[0], ctx);
        hotkey_panel(app, &mut cols[1], ctx);
        panel(&mut cols[2], "06", t("When finished"), None, |ui| {
            finish_toggles(app, ui);
            ui.label(RichText::new(t("After a clip was saved")).size(11.0).color(DIM));
        });
        update_row(app, &mut cols[2], ctx);
    });
}

/// The menu in the header that chooses the language.
pub fn language_menu(app: &mut ClipForgeApp, ui: &mut Ui) {
    let before = app.options.language;
    // Languages are named in themselves, so that everyone finds their own.
    let name = |l: Language| match l {
        Language::System => t("Automatic"),
        Language::English => "English",
        Language::German => "Deutsch",
    };
    ComboBox::from_id_salt("language")
        .width(96.0)
        .selected_text(name(before))
        .show_ui(ui, |ui| {
            for l in Language::ALL {
                ui.selectable_value(&mut app.options.language, l, name(l));
            }
        })
        .response
        .on_hover_text(t("Language"));
    if app.options.language != before {
        i18n::set(app.options.language);
        app.save_options();
    }
}

fn update_row(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    let on = app.options.update_notice;
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        let toggle = toggle_btn(on, if on { t("New versions: On") } else { t("New versions: Off") });
        if ui.add(toggle).on_hover_text(t("Asks GitHub once at each start. Nothing is installed.")).clicked() {
            app.options.update_notice = !on;
            app.save_options();
            app.look_for_update(ctx);
        }
    });
}

fn overlay_panel(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    let idle = app.is_idle();
    panel(ui, "04", t("In the picture"), None, |ui| {
        let missing = clicks::unavailable();
        let on = app.options.clicks && missing.is_none();
        let toggle = toggle_btn(on, if on { t("Mouse clicks: On") } else { t("Mouse clicks: Off") });
        let resp = ui
            .horizontal(|ui| ui.add_enabled(idle && missing.is_none(), toggle))
            .inner
            .on_hover_text(t("Draw a ring around every click into the recording. It is not shown on the screen."))
            .on_disabled_hover_text(t(missing.unwrap_or(i18n::key("Can be changed before recording"))));
        if resp.clicked() {
            app.options.clicks = !on;
            app.save_options();
        }
        if let Some(why) = missing {
            ui.add(egui::Label::new(RichText::new(t(why)).size(11.0).color(DIM)).wrap());
        }
        ui.horizontal(|ui| {
            let on = app.camera_on;
            let toggle = ui
                .add_enabled(idle, toggle_btn(on, if on { t("Camera: On") } else { t("Camera: Off") }))
                .on_hover_text(t("Show the webcam in a corner. The camera is only on while recording."));
            if toggle.clicked() {
                app.set_camera(ctx, !on);
            }
            if on {
                ui.add_enabled_ui(idle, |ui| camera_choice(app, ui, ctx));
            }
        });
        if app.camera_on {
            ui.add_enabled_ui(idle, |ui| ui.horizontal(|ui| camera_place(app, ui)));
        }
    });
}

fn camera_choice(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    let mut choice = app.options.camera.clone();
    let name = match (&choice, app.cameras.first()) {
        (Some(id), _) => app.cameras.iter().find(|d| d.id == *id).map_or(t("Not connected"), |d| d.name.as_str()),
        (None, Some(first)) => first.name.as_str(),
        (None, None) => t("No camera found"),
    };
    let combo = ComboBox::from_id_salt(t("camera")).width(ui.available_width()).truncate().selected_text(name);
    let open = combo.show_ui(ui, |ui| {
        if app.cameras.is_empty() {
            ui.label(RichText::new(t("No camera found")).color(MUTED));
        }
        for d in &app.cameras {
            ui.selectable_value(&mut choice, Some(d.id.clone()), &d.name);
        }
    });
    if open.response.clicked() {
        app.refresh_cameras(ctx);
    }
    if choice != app.options.camera {
        app.options.camera = choice;
        app.save_options();
    }
}

fn camera_place(app: &mut ClipForgeApp, ui: &mut Ui) {
    let before = (app.options.corner, app.options.camera_size);
    let sizes = CameraSize::ALL.map(|s| match s {
        CameraSize::Small => (s, "S"),
        CameraSize::Medium => (s, "M"),
        CameraSize::Large => (s, "L"),
    });
    segmented(ui, &mut app.options.camera_size, &sizes, true);
    ComboBox::from_id_salt("corner")
        .width(ui.available_width())
        .truncate()
        .selected_text(t(app.options.corner.label()))
        .show_ui(ui, |ui| {
            for c in Corner::ALL {
                ui.selectable_value(&mut app.options.corner, c, t(c.label()));
            }
        });
    if before != (app.options.corner, app.options.camera_size) {
        app.save_options();
    }
}

fn hotkey_panel(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    panel(ui, "05", t("Hotkeys"), None, |ui| {
        let on = app.options.hotkeys;
        let toggle = ui
            .horizontal(|ui| ui.add(toggle_btn(on, if on { t("Hotkeys: On") } else { t("Hotkeys: Off") })))
            .inner
            .on_hover_text(t("Record and pause with the keyboard while another app is in front"));
        if toggle.clicked() {
            app.options.hotkeys = !on;
            app.picking_keys = None;
            app.save_options();
            app.apply_hotkeys(ctx);
        }
        if !app.options.hotkeys {
            return;
        }
        for (action, name) in [(Action::Record, t("Start / stop")), (Action::Pause, t("Pause")), (Action::Shot, t("Screenshot"))] {
            ui.horizontal(|ui| {
                if action == Action::Shot {
                    let on = app.options.shot_hotkey;
                    let tip = t("Take a screenshot with the keyboard");
                    if ui.add(toggle_btn(on, name)).on_hover_text(tip).clicked() {
                        app.options.shot_hotkey = !on;
                        app.picking_keys = None;
                        app.save_options();
                        app.apply_hotkeys(ctx);
                    }
                    if !app.options.shot_hotkey {
                        return;
                    }
                } else {
                    ui.label(caps(name, MUTED));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let picking = app.picking_keys == Some(action);
                    let combo = match action {
                        Action::Record => &app.options.record_keys,
                        Action::Pause => &app.options.pause_keys,
                        Action::Shot => &app.options.shot_keys,
                    };
                    let label = if picking { t("Press keys…").to_string() } else { combo.label() };
                    let pick = ui.add(btn(&label)).on_hover_text(t("Click, then press the new keys. Esc keeps the old ones."));
                    if pick.clicked() {
                        app.picking_keys = (!picking).then_some(action);
                        app.apply_hotkeys(ctx);
                        // Otherwise Space or Enter would press this button again.
                        pick.surrender_focus();
                    }
                });
            });
        }
        pick_keys(app, ctx);
        let (note, color) = match &app.hotkey_note {
            Some(Ok(keys)) => (tf("Set by the desktop: {}", &[keys]), MUTED),
            Some(Err(why)) => (message(why), ERR),
            None => return,
        };
        ui.add(egui::Label::new(RichText::new(note).size(11.0).color(color)).wrap());
    });
}

/// Take the next usable key press as the new hotkey.
fn pick_keys(app: &mut ClipForgeApp, ctx: &egui::Context) {
    let Some(action) = app.picking_keys else { return };
    let press = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } => {
                Some((*key, Combo::from_press(*key, *physical_key, *modifiers)))
            }
            _ => None,
        })
    });
    match press {
        Some((egui::Key::Escape, _)) => {}
        Some((_, Some(combo))) => {
            match action {
                Action::Record => app.options.record_keys = combo,
                Action::Pause => app.options.pause_keys = combo,
                Action::Shot => app.options.shot_keys = combo,
            }
            app.save_options();
        }
        Some(_) => {
            app.hotkey_note = Some(Err(i18n::key("Hold Ctrl or Alt with a letter or digit, or use F1 to F24").into()));
            return;
        }
        None => return,
    }
    app.picking_keys = None;
    app.apply_hotkeys(ctx);
}

/// "When finished" switches; also shown next to the Save button.
pub fn finish_toggles(app: &mut ClipForgeApp, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        let sound = toggle_btn(app.options.sound, t("Sound"));
        if ui.add(sound).on_hover_text(t("Play a short sound")).clicked() {
            app.options.sound = !app.options.sound;
            app.save_options();
        }
        let folder = toggle_btn(app.options.open_folder, t("Open folder"));
        if ui.add(folder).on_hover_text(t("Show the clip in the file manager")).clicked() {
            app.options.open_folder = !app.options.open_folder;
            app.save_options();
        }
        let sleep = toggle_btn(app.sleep_after, t("Sleep"));
        let tip = t("Put the computer to sleep, after 30 seconds to cancel. Off again when the app is closed.");
        if ui.add(sleep).on_hover_text(tip).clicked() {
            app.sleep_after = !app.sleep_after;
        }
    });
}

/// Choice between cropping and hiding, below the clip preview.
pub fn hide_row(review: &mut Review, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(caps(t("Drag to"), MUTED));
        let tools = [
            (EditTool::Crop, t("Crop")),
            (EditTool::Hide, t("Hide")),
            (EditTool::Mark(Shape::Arrow), t("Arrow")),
            (EditTool::Mark(Shape::Box), t("Box")),
            (EditTool::Mark(Shape::Text), t("Text")),
        ];
        segmented(ui, &mut review.tool, &tools, true);
        if matches!(review.tool, EditTool::Mark(_)) {
            let marks = review.edit.marks.iter().filter(|m| !m.is_empty()).count();
            let note = match marks {
                0 => return,
                1 => t("1 mark on the clip").to_string(),
                n => tf("{} marks on the clip", &[&n]),
            };
            ui.add(egui::Label::new(mono(note, 11.0, DIM)).truncate());
            return;
        }
        if review.tool == EditTool::Hide || !review.edit.hidden.is_empty() {
            cover_row(ui, &mut review.edit.hidden, &mut review.edit.cover, &mut review.selected, true);
        }
    });
}

/// How the hidden areas look, and the button that takes one away.
pub fn cover_row(ui: &mut Ui, hidden: &mut Vec<Crop>, cover: &mut Cover, selected: &mut Option<usize>, clip: bool) {
    ui.label(caps(t("With"), MUTED));
    segmented(ui, cover, &[(Cover::Blur, t("Blur")), (Cover::Solid, t("Black"))], true);
    let some = selected.filter(|i| *i < hidden.len());
    let remove = ui.add_enabled(some.is_some(), btn(t("Remove"))).on_hover_text(t("Show the selected area again"));
    if remove.clicked()
        && let Some(i) = some
    {
        hidden.remove(i);
        *selected = hidden.len().checked_sub(1);
    }
    let hint = match hidden.len() {
        0 => t("Drag over what nobody should see").to_string(),
        _ if !clip => String::new(),
        1 => t("1 area hidden in the whole clip").to_string(),
        n => tf("{} areas hidden in the whole clip", &[&n]),
    };
    ui.add(egui::Label::new(mono(hint, 11.0, DIM)).truncate());
}

/// Look, text and time of the marks. Takes the place of the rows next to the preview meanwhile, so
/// that the window does not grow. Returns the moment the preview
/// should go to.
pub fn mark_rows(review: &mut Review, ui: &mut Ui, shape: Shape) -> Option<f64> {
    let duration = review.clip.duration;
    let marks = &mut review.edit.marks;
    ui.horizontal(|ui| review.marker.look(ui, marks));
    ui.horizontal(|ui| review.marker.content(ui, marks, shape));
    let now = review.preview.time();
    let mark = review.marker.selected.and_then(|i| marks.get_mut(i))?;
    let mut show = None;
    ui.horizontal(|ui| {
        row_label(ui, t("Shown"));
        let mut timed = mark.when.is_some();
        segmented(ui, &mut timed, &[(false, t("Whole clip")), (true, t("From–to"))], true);
        if timed != mark.when.is_some() {
            // Three seconds from the frame that is shown, or the last ones.
            let start = now.min((duration - 3.0).max(0.0));
            mark.when = timed.then_some((start, (start + 3.0).min(duration)));
        }
    });
    if let Some((mut start, mut end)) = mark.when {
        ui.horizontal(|ui| {
            row_label(ui, t("Time"));
            let frame = 1.0 / f64::from(review.clip.fps.max(1));
            if time_field(ui, &mut start, 0.0..=(end - frame).max(0.0)) {
                show = Some(start);
            }
            ui.label(mono("–", 12.0, DIM));
            if time_field(ui, &mut end, (start + frame).min(duration)..=duration) {
                show = Some((end - frame).max(start));
            }
            mark.when = Some((start, end));
        });
    }
    show
}

/// A moment of the clip, to drag or to type in seconds.
fn time_field(ui: &mut Ui, secs: &mut f64, range: std::ops::RangeInclusive<f64>) -> bool {
    let field = egui::DragValue::new(secs)
        .range(range)
        .speed(0.03)
        .update_while_editing(false)
        .custom_formatter(|v, _| fmt_precise(v))
        .custom_parser(parse_time);
    ui.add(field).on_hover_text(t("Drag to change, or click and type")).changed()
}

/// `1:02.5`, `62.5` or, as in German, with a comma.
fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let (minutes, secs) = text.split_once(':').unwrap_or(("0", &text));
    let secs: f64 = secs.trim().parse().ok().filter(|s| *s >= 0.0)?;
    let minutes: u32 = minutes.trim().parse().ok()?;
    Some(f64::from(minutes) * 60.0 + secs).filter(|v| v.is_finite())
}

/// Reminder of what is on while the Advanced panels are out of sight.
pub fn active(app: &ClipForgeApp) -> String {
    let editing = matches!(app.phase, Phase::Review(_) | Phase::Exporting(..));
    if app.options.advanced && !editing {
        return String::new();
    }
    let on = [
        (app.options.clicks && clicks::unavailable().is_none() && !editing, t("clicks")),
        (app.camera_on && !editing, t("camera")),
        (app.options.hotkeys, t("hotkeys")),
        (app.sleep_after, t("sleep after saving")),
    ];
    on.iter().filter(|(on, _)| *on).map(|(_, name)| format!("{name} · ")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_can_be_typed_in_the_usual_ways() {
        for (text, secs) in [("1:02.5", 62.5), ("62,5", 62.5), (" 3 ", 3.0), ("00:04,20", 4.2)] {
            assert_eq!(parse_time(text), Some(secs), "{text}");
        }
        for text in ["", "a", "-3", "1:-2", "inf"] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }
}
