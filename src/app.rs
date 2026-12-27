//! The window. It only shows the station's state and passes on what the operator does.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, TextureOptions};
use egui_extras::{Column, TableBuilder};

use crate::audio;
use crate::auto::{Show, CONTINENTS, WANTS, WANT_POTA};
use crate::band::Proto;
use crate::config::Config;
use crate::log::{self, Entry};
use crate::slot::hhmmss;
use crate::seq::Step;
use crate::station::{self, Command, Handle, Line};
use crate::style::{Kind, KINDS};
use crate::waterfall::{Look, MAX_HZ, PALETTES};
use crate::{clock, seq};

pub struct App {
    station: Handle,
    config: Config,
    /// Text fields are applied when editing ends, not on every keystroke.
    draft: Config,
    devices: Vec<String>,
    texture: Option<egui::TextureHandle>,
    show_filters: bool,
    show_log: bool,
    show_colors: bool,
    /// The decode the operator clicked on.
    selected: Option<Line>,
    /// A text field has the cursor, so changes are not applied yet.
    editing: bool,
    /// The frequency being typed in to add.
    new_mhz: String,
    /// The log window's contents, and the log version they were read at.
    log: Option<(u64, Vec<Entry>)>,
    search: String,
    /// The newest line and the filter when the activity list last scrolled.
    scrolled_to: Option<(u64, usize, Show)>,
    /// The logging last announced, and the announcement still showing.
    seen_log: u64,
    /// Where we are listening for the station of interest, and the decode that
    /// last moved it there.
    rx_hz: f32,
    /// The last one the station was told.
    rx_sent: f32,
    rx_from: Option<(String, u64)>,
    toast: Option<(Instant, bool, String)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let config = Config::load(cc.storage);
        Self {
            station: station::start(config.clone(), cc.egui_ctx.clone()),
            draft: config.clone(),
            config,
            devices: audio::input_devices(),
            texture: None,
            show_filters: false,
            show_log: false,
            show_colors: false,
            selected: None,
            editing: false,
            new_mhz: String::new(),
            log: None,
            search: String::new(),
            scrolled_to: None,
            seen_log: 0,
            rx_hz: 1500.0,
            rx_sent: 1500.0,
            rx_from: None,
            toast: None,
        }
    }

    fn apply(&mut self) {
        if self.draft != self.config {
            self.config = self.draft.clone();
            self.station.send(Command::Configure(self.config.clone()));
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let view = self.station.view.clone();
        let view = view.lock().unwrap();
        let mut editing = false;
        let draft = &mut self.draft;
        ui.horizontal_wrapped(|ui| {
            for p in [Proto::Ft8, Proto::Ft4] {
                ui.selectable_value(&mut draft.proto, p, p.label());
            }
            ui.separator();
            ui.label(RichText::new(format!("{} UTC", hhmmss(now.as_secs()))).monospace().size(18.0));
            let into = (now.as_millis() as u64 % draft.proto.period_ms()) as f32 / draft.proto.period_ms() as f32;
            ui.add(egui::ProgressBar::new(into).desired_width(120.0));
            ui.separator();
            match view.radio.tx_slice() {
                Some(s) => {
                    let shown = format!("{:.4} MHz {}", s.mhz, s.mode);
                    let choices = log::band_for(s.mhz).map(|b| draft.choices(b)).unwrap_or_default();
                    if choices.is_empty() {
                        ui.label(RichText::new(shown).monospace());
                    } else {
                        egui::ComboBox::from_id_source("dial").width(170.0).selected_text(RichText::new(shown).monospace()).show_ui(ui, |ui| {
                            for mhz in choices {
                                let on = (mhz - s.mhz).abs() < 0.0005;
                                if ui.selectable_label(on, RichText::new(format!("{mhz:.4} MHz")).monospace()).clicked() && !on {
                                    self.station.send(Command::Tune(mhz));
                                }
                            }
                        });
                    }
                }
                None => {
                    ui.colored_label(Color32::LIGHT_RED, if view.radio.connected { "No TX Slice" } else { "Radio Not Connected" });
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Band");
            let dial = view.radio.tx_slice().map(|s| s.mhz);
            let band = dial.and_then(log::band_for);
            ui.add_enabled_ui(dial.is_some(), |ui| {
                for &(name, ..) in Proto::Ft8.dials() {
                    let Some(&mhz) = draft.choices(name).first() else { continue };
                    let button = ui.selectable_label(band == Some(name), name);
                    if button.on_hover_text(format!("{mhz:.4} MHz")).clicked() {
                        self.station.send(Command::Band(name));
                    }
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Call CQ").clicked() {
                self.station.send(Command::CallCq);
            }
            let halt = egui::Button::new(RichText::new("Halt TX (Esc)").strong());
            if ui.add(halt).clicked() {
                self.station.send(Command::Halt);
            }
            ui.separator();
            ui.label("TX Hz");
            if draft.auto_tx {
                ui.monospace(format!("{:.0}", view.tx_hz));
            } else {
                ui.add(egui::DragValue::new(&mut draft.tx_hz).clamp_range(200.0..=3000.0).speed(5.0));
            }
            ui.checkbox(&mut draft.auto_tx, "Find Clear Spot");
            ui.label("Audio Level");
            ui.add(egui::Slider::new(&mut draft.level, 0.05..=1.0).show_value(true));
            ui.label("Watchdog");
            ui.add(egui::DragValue::new(&mut draft.watchdog_s).clamp_range(15..=300).suffix(" s"))
                .on_hover_text("Give up on a station that has not moved the contact on for this long.");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("CQ To");
            let r = ui.add(egui::TextEdit::singleline(&mut draft.cq_to).char_limit(4).hint_text("Any").desired_width(40.0));
            editing |= r.has_focus();
            ui.separator();
            let (mut cq, mut call) = (view.auto_cq, view.auto_call);
            let changed = ui.toggle_value(&mut cq, "Auto CQ").changed() | ui.toggle_value(&mut call, "Auto Call").changed();
            if changed {
                self.station.send(Command::Auto { cq, call });
            }
            ui.toggle_value(&mut self.show_filters, "Settings");
            ui.toggle_value(&mut self.show_log, "Log");
            ui.toggle_value(&mut self.show_colors, "Colors");
            let mut hopping = view.hop_in.is_some();
            if ui.toggle_value(&mut hopping, "Band Hop").changed() {
                self.station.send(Command::Hop(hopping));
            }
            if view.hop_in.is_some() && draft.hop_bands.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, "Tick The Bands To Hop Between In Settings");
            } else if let Some(s) = view.hop_in {
                ui.weak(format!("Next Hop {}:{:02}", s / 60, s % 60));
            }
            if let Some(s) = view.watchdog_in {
                ui.weak(format!("| Gives Up In {s} s"));
            }
        });
        ui.horizontal_wrapped(|ui| {
            let over = view.swr.is_some_and(|s| s > draft.swr_limit);
            ui.label(if view.on_air { "Power" } else { "Last Power" });
            let watts = view.power.unwrap_or(0.0);
            let text = view.power.map_or("-".to_string(), |w| format!("{w:.0} W"));
            ui.add(egui::ProgressBar::new(watts / 100.0).desired_width(140.0).text(text));
            ui.label(if view.on_air { "SWR" } else { "Last SWR" });
            let swr = RichText::new(view.swr.map_or("-".to_string(), |s| format!("{s:.1}"))).monospace().strong();
            ui.label(if over { swr.color(Color32::LIGHT_RED) } else { swr });
            ui.separator();
            ui.checkbox(&mut draft.swr_guard, "Stop Transmitting If SWR Is Over");
            ui.add_enabled(draft.swr_guard, egui::DragValue::new(&mut draft.swr_limit).clamp_range(1.2..=10.0).speed(0.05).fixed_decimals(1));
        });
        match (&view.next_tx, view.on_air) {
            (Some(m), on_air) => {
                let (fill, label) = if on_air { (Color32::from_rgb(160, 40, 30), "Transmitting:") } else { (Color32::from_rgb(30, 110, 50), "Receiving.  Awaiting Message.  TX Enabled:") };
                let label = match &view.partner {
                    Some(call) if view.holding && !on_air => format!("Waiting For {call} To Finish.  Then:"),
                    _ => label.to_string(),
                };
                egui::Frame::none().fill(fill).inner_margin(4.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("{label}  {m}")).strong().color(Color32::WHITE));
                });
            }
            (None, true) => {
                ui.colored_label(Color32::LIGHT_RED, "Finishing Transmission");
            }
            (None, false) => {
                ui.weak("Transmit Off").on_hover_text("Double-click a station to answer it, right-click for more.");
            }
        }
        if let Some(e) = view.error.as_ref().or(view.radio.error.as_ref()) {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        if view.silent {
            ui.colored_label(Color32::LIGHT_RED, "No Audio Arriving. Is SmartSDR DAX Running?");
        }
        if let Some(warning) = clock::warning(view.ntp, view.median_dt) {
            egui::Frame::none().fill(Color32::from_rgb(140, 40, 30)).inner_margin(6.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(warning).strong().color(Color32::WHITE));
            });
        }
        let ntp = view.ntp.map_or("No NTP Answer".into(), |o| format!("NTP {o:+.2} s"));
        let dt = view.median_dt.map_or("-".into(), |d| format!("{d:+.2} s"));
        ui.weak(format!("{}  |  Clock: {ntp}, Median DT {dt}  |  Call/Band Pairs Logged: {}", view.status, view.log_count))
            .on_hover_text(view.log_path.display().to_string());
        drop(view);
        self.editing |= editing;
    }

    fn filters_window(&mut self, ctx: &egui::Context) {
        let has_states = self.station.view.lock().unwrap().has_states;
        let (has_cty, udp_error, psk_waiting, spot_status) = {
            let view = self.station.view.lock().unwrap();
            (view.has_cty, view.udp_error.clone(), view.psk_waiting, view.spot_status.clone())
        };
        let draft = &mut self.draft;
        let mut editing = false;
        let devices = &mut self.devices;
        let new_mhz = &mut self.new_mhz;
        egui::Window::new("Settings").open(&mut self.show_filters).resizable(false).vscroll(true).default_height(760.0).show(ctx, |ui| {
            ui.label(RichText::new("Station").strong());
            egui::Grid::new("station").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                let mut field = |ui: &mut egui::Ui, label: &str, text: &mut String| {
                    ui.label(label);
                    editing |= ui.add(egui::TextEdit::singleline(text).desired_width(220.0)).has_focus();
                    ui.end_row();
                };
                field(ui, "Callsign", &mut draft.my_call);
                field(ui, "Grid", &mut draft.my_grid);
                field(ui, "Radio Address", &mut draft.radio);
                ui.label("Audio Input");
                let list = egui::ComboBox::from_id_source("device").width(220.0).selected_text(&draft.input).show_ui(ui, |ui| {
                    for name in devices.iter() {
                        if ui.selectable_label(name.contains(&draft.input), name).clicked() {
                            draft.input = name.clone();
                        }
                    }
                });
                if list.response.clicked() {
                    *devices = audio::input_devices();
                }
                ui.end_row();
            });
            ui.separator();
            ui.label(RichText::new("Waterfall").strong());
            let look = &mut draft.look;
            egui::Grid::new("look").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                ui.label("Colors");
                egui::ComboBox::from_id_source("palette").width(120.0).selected_text(PALETTES[look.palette].0).show_ui(ui, |ui| {
                    for (i, (name, _)) in PALETTES.iter().enumerate() {
                        ui.selectable_value(&mut look.palette, i, *name);
                    }
                });
                ui.end_row();
                ui.label("Brightness");
                ui.add(egui::Slider::new(&mut look.brightness, -20.0..=30.0).suffix(" dB").fixed_decimals(0));
                ui.end_row();
                ui.label("Range");
                ui.add(egui::Slider::new(&mut look.range, 10.0..=80.0).suffix(" dB").fixed_decimals(0)).on_hover_text("Less range gives more contrast.");
                ui.end_row();
            });
            if ui.button("Reset Waterfall").clicked() {
                *look = Look::default();
            }
            ui.separator();
            ui.label(RichText::new("Extra Frequencies").strong());
            let mut removed = None;
            for (i, (proto, mhz)) in draft.freqs.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.monospace(format!("{}  {mhz:.4} MHz  {}", proto.label(), log::band_for(*mhz).unwrap_or("")));
                    if ui.small_button("Remove").clicked() {
                        removed = Some(i);
                    }
                });
            }
            if let Some(i) = removed {
                draft.freqs.remove(i);
            }
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(new_mhz).hint_text("MHz").desired_width(90.0));
                editing |= r.has_focus();
                let typed = new_mhz.trim().parse::<f64>().ok().filter(|m| log::band_for(*m).is_some());
                // Added for the mode that is selected now.
                if ui.add_enabled(typed.is_some(), egui::Button::new(format!("Add For {}", draft.proto.label()))).clicked() {
                    if let Some(mhz) = typed {
                        draft.freqs.push((draft.proto, mhz));
                        new_mhz.clear();
                    }
                }
            });
            ui.separator();
            ui.label(RichText::new("Pop Up When I Hear").strong());
            egui::Grid::new("watch").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                let w = &mut draft.watch;
                for (label, hint, text) in [
                    ("Callsigns", "K1ABC, VP8*", &mut w.calls),
                    ("Grids", "FN42, EM", &mut w.grids),
                    ("Countries", "Japan, New Zealand", &mut w.countries),
                    ("US States", "WY, ND", &mut w.states),
                ] {
                    ui.label(label);
                    editing |= ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(220.0)).has_focus();
                    ui.end_row();
                }
            });
            if !has_states {
                ui.colored_label(Color32::LIGHT_RED, "USState.db Not Found: No State Matching");
            }
            ui.separator();
            ui.checkbox(&mut draft.wait_busy, "Wait While A Station I Call Works Someone Else")
                .on_hover_text("Nothing is sent until they are free. A function key sends anyway.");
            ui.separator();
            let f = &mut draft.filter;
            ui.label(RichText::new("Auto Call Answers A CQ Only If").strong());
            ui.horizontal(|ui| {
                ui.label("It Is At Least");
                ui.add(egui::DragValue::new(&mut f.min_snr).clamp_range(-26..=20).suffix(" dB"));
                ui.label("And Not Worked On This Band");
            });
            ui.checkbox(&mut f.only_new_call, "Never Worked On Any Band");
            ui.add_enabled(has_cty, egui::Checkbox::new(&mut f.only_new_entity, "From A New DXCC Entity"));
            ui.checkbox(&mut f.only_new_grid, "In A New Grid On This Band");
            ui.add_enabled_ui(has_cty, |ui| {
                ui.horizontal(|ui| {
                    for (i, name) in CONTINENTS.iter().enumerate() {
                        let mut on = f.continents & (1 << i) != 0;
                        if ui.checkbox(&mut on, *name).changed() {
                            f.continents ^= 1 << i;
                        }
                    }
                });
            });
            if !has_cty {
                ui.colored_label(Color32::LIGHT_RED, "cty.dat Not Found: No DXCC Or Continent Filtering");
            }
            ui.horizontal(|ui| {
                ui.label("Never Work");
                let r = ui.add(egui::TextEdit::singleline(&mut f.ignore).hint_text("K1ABC, UA*").desired_width(220.0));
                editing |= r.has_focus();
            });
            ui.checkbox(&mut f.prefer_heard, "Answer Stations That Hear Me First")
                .on_hover_text("Those tagged Hears Me: they called or reported you, or PSK Reporter says they heard you.");
            ui.separator();
            ui.label(RichText::new("Band Hopping (Retunes The Transmit Slice)").strong());
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(320.0);
                for (band, _) in draft.proto.dials() {
                    let mut chosen: Vec<&str> = draft.hop_bands.split_whitespace().collect();
                    let mut on = chosen.contains(band);
                    if ui.checkbox(&mut on, *band).changed() {
                        if on {
                            chosen.push(band);
                        } else {
                            chosen.retain(|b| b != band);
                        }
                        draft.hop_bands = chosen.join(" ");
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Stay On Each For");
                ui.add(egui::DragValue::new(&mut draft.hop_min).clamp_range(1..=60).suffix(" min"));
            });
            ui.weak("Tick Only Bands Your Antenna Can Take");
            ui.separator();
            ui.label(RichText::new("GridTracker2 (WSJT-X UDP)").strong());
            ui.horizontal(|ui| {
                ui.checkbox(&mut draft.udp_on, "Send To");
                let r = ui.add(egui::TextEdit::singleline(&mut draft.udp_server).desired_width(160.0));
                editing |= r.has_focus();
            });
            ui.add_enabled(draft.udp_on, egui::Checkbox::new(&mut draft.udp_accept, "A Click There May Start A Reply (Transmits)"));
            if let Some(e) = &udp_error {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            ui.separator();
            ui.label(RichText::new("PSK Reporter").strong());
            ui.checkbox(&mut draft.psk_on, "Publish What I Hear, Under My Call And Grid");
            ui.checkbox(&mut draft.psk_query, "Ask Who Hears Me, Every 5 Minutes (Sends My Call)");
            if !spot_status.is_empty() {
                ui.weak(&spot_status);
            }
            if draft.psk_on {
                ui.weak(format!("Stations Waiting: {psk_waiting} (Sent Every 5 Minutes)"));
            }
        });
        self.editing |= editing;
    }

    /// The logging announcement, upper right, and watched stations below it.
    fn popups(&mut self, ctx: &egui::Context) {
        let mut answer = None;
        {
            let mut view = self.station.view.lock().unwrap();
            if view.log_version != self.seen_log {
                self.seen_log = view.log_version;
                self.toast = view.notice.clone().map(|(ok, text)| (Instant::now(), ok, text));
            }
            self.toast.take_if(|t| t.0.elapsed() > Duration::from_secs(8));
            let mut top = 10.0;
            if let Some((_, ok, text)) = &self.toast {
                let fill = if *ok { Color32::from_rgb(25, 110, 60) } else { Color32::from_rgb(160, 40, 30) };
                let shown = egui::Area::new(egui::Id::new("toast")).order(egui::Order::Foreground).anchor(Align2::RIGHT_TOP, [-10.0, top]).show(ctx, |ui| {
                    egui::Frame::none().fill(fill).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(text).strong().color(Color32::WHITE)).wrap(false));
                    });
                });
                top += shown.response.rect.height() + 8.0;
            }
            if !view.alerts.is_empty() {
                let mut gone = None;
                egui::Window::new("Station Of Interest").anchor(Align2::RIGHT_TOP, [-10.0, top]).resizable(false).collapsible(false).show(ctx, |ui| {
                    for (i, alert) in view.alerts.iter().enumerate() {
                        ui.label(RichText::new(format!("{}  {}", alert.call, alert.reason)).strong());
                        ui.monospace(format!("{}  {}  {}", hhmmss(alert.line.start_ms / 1000), alert.line.band.unwrap_or(""), alert.line.text));
                        ui.horizontal(|ui| {
                            if ui.button("Start Contact").clicked() {
                                answer = Some(alert.line.clone());
                                gone = Some(i);
                            }
                            if ui.button("Dismiss").clicked() {
                                gone = Some(i);
                            }
                        });
                    }
                });
                if let Some(i) = gone {
                    view.alerts.remove(i);
                }
            }
        }
        if let Some(line) = answer {
            self.selected = Some(line.clone());
            self.station.send(Command::Answer(line));
        }
    }

    /// Callers in the order they will be worked. Drag to rearrange; a double
    /// click moves one to the front, or starts on it when nothing is going on.
    fn waiting_window(&mut self, ctx: &egui::Context) {
        let (queue, partner, running) = {
            let view = self.station.view.lock().unwrap();
            (view.queue.clone(), view.partner.clone(), view.running)
        };
        if queue.is_empty() {
            return;
        }
        let mut commands = Vec::new();
        egui::Window::new("Waiting Room").default_pos([720.0, 170.0]).resizable(false).show(ctx, |ui| {
            let busy = partner.is_some() || running;
            ui.weak(if busy { "Worked In This Order. Drag To Rearrange, Double-Click For Next." } else { "Double-Click To Work. Drag To Rearrange." });
            if let Some(call) = &partner {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Working {call}")).strong());
                    if ui.small_button("Skip").on_hover_text("Take the next, and keep this one for later.").clicked() {
                        commands.push(Command::Skip);
                    }
                    if ui.small_button("Remove").on_hover_text("Take the next, and drop this one.").clicked() {
                        commands.push(Command::Drop);
                    }
                });
            }
            ui.separator();
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for (place, w) in queue.iter().enumerate() {
                    let row = ui.horizontal(|ui| {
                        ui.monospace(format!("{:>2}.", place + 1));
                        let country = w.line.tags.entity.as_deref().unwrap_or("");
                        let text = format!("{:>3.0}  {:<22} {country}", w.line.snr, w.line.text);
                        let mut text = RichText::new(text).monospace();
                        if w.manual {
                            text = text.strong().color(Color32::from_rgb(90, 240, 255));
                        }
                        let label = ui.selectable_label(false, text).interact(Sense::click_and_drag());
                        label.dnd_set_drag_payload(w.call.clone());
                        if label.double_clicked() {
                            commands.push(if partner.is_some() { Command::Queue(w.line.clone()) } else { Command::Answer(w.line.clone()) });
                        }
                        if ui.small_button("Skip").on_hover_text("Send to the back of the line.").clicked() {
                            commands.push(Command::Later(w.call.clone()));
                        }
                        if ui.small_button("Remove").on_hover_text("Take out of the waiting room.").clicked() {
                            commands.push(Command::Unqueue(w.call.clone()));
                        }
                        if w.skipped {
                            ui.weak("Skipped");
                        }
                    });
                    // Dropping on a row takes its place.
                    // (The row's own response never counts the pointer as over it
                    // while something is being dragged, so ask about its area.)
                    if ui.rect_contains_pointer(row.response.rect) && egui::DragAndDrop::has_any_payload(ui.ctx()) {
                        let line = Stroke::new(2.0_f32, Color32::from_rgb(250, 215, 80));
                        ui.painter().hline(row.response.rect.x_range(), row.response.rect.top(), line);
                        if ui.input(|i| i.pointer.any_released())
                            && let Some(from) = egui::DragAndDrop::take_payload::<String>(ui.ctx())
                        {
                            commands.push(Command::Reorder(from.as_ref().clone(), w.call.clone()));
                        }
                    }
                }
            });
        });
        for command in commands {
            self.station.send(command);
        }
    }

    fn colors_window(&mut self, ctx: &egui::Context) {
        let styles = &mut self.draft.styles;
        egui::Window::new("Colors").open(&mut self.show_colors).resizable(false).show(ctx, |ui| {
            egui::Grid::new("styles").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                for heading in ["Kind", "Color", "Use Color", "Show Tag"] {
                    ui.strong(heading);
                }
                ui.end_row();
                for kind in KINDS {
                    let style = styles.get_mut(kind);
                    ui.label(kind.label());
                    ui.color_edit_button_srgb(&mut style.color);
                    ui.checkbox(&mut style.colored, "");
                    if kind.has_tag() {
                        ui.checkbox(&mut style.tagged, "");
                    } else {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
            if ui.button("Reset To Defaults").clicked() {
                *styles = Default::default();
            }
        });
    }

    fn waterfall_panel(&mut self, ui: &mut egui::Ui) {
        {
            let mut wf = self.station.waterfall.lock().unwrap();
            // The draft, so that a slider shows its effect as it moves.
            wf.set_look(self.draft.look);
            if wf.dirty || self.texture.is_none() {
                let image = wf.image();
                match &mut self.texture {
                    Some(t) => t.set(image, TextureOptions::LINEAR),
                    None => self.texture = Some(ui.ctx().load_texture("waterfall", image, TextureOptions::LINEAR)),
                }
                wf.dirty = false;
            }
        }
        let Some(texture) = &self.texture else { return };
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
        // RX goes to whoever is being worked, else whoever is selected, each
        // time they are heard. A right click moves it by hand.
        let passband = {
            let view = self.station.view.lock().unwrap();
            let selected = self.selected.as_ref().and_then(|l| Some(seq::parse(&l.text)?.from));
            if let Some(call) = view.partner.clone().or(selected) {
                let latest = view.lines.iter().rev().find(|l| !l.ours && seq::parse(&l.text).is_some_and(|p| p.from == call));
                if let Some(line) = latest {
                    let from = Some((call, line.start_ms));
                    if self.rx_from != from {
                        self.rx_from = from;
                        self.rx_hz = line.freq;
                    }
                }
            }
            view.radio.tx_slice().and_then(|s| s.passband())
        };
        if let Some(at) = response.interact_pointer_pos().filter(|_| response.secondary_clicked()) {
            self.rx_hz = ((at.x - area.left()) / area.width() * MAX_HZ).round().clamp(0.0, MAX_HZ);
        }
        if self.rx_sent != self.rx_hz {
            self.rx_sent = self.rx_hz;
            self.station.send(Command::Rx(self.rx_hz));
        }
        if let Some(at) = response.interact_pointer_pos().filter(|_| response.clicked()) {
            self.draft.tx_hz = ((at.x - area.left()) / area.width() * MAX_HZ).round().clamp(200.0, 3000.0);
            // A spot picked by hand stays put.
            self.draft.auto_tx = false;
        }
        let picture = Rect::from_min_max(area.min + egui::vec2(0.0, 16.0), area.max);
        let painter = ui.painter_at(area);
        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(texture.id(), picture, uv, Color32::WHITE);
        let x = |hz: f32| area.left() + hz / MAX_HZ * area.width();
        for hz in (500..MAX_HZ as u32).step_by(500) {
            let at = x(hz as f32);
            painter.text(egui::pos2(at, area.top()), Align2::CENTER_TOP, hz.to_string(), FontId::monospace(10.0), Color32::GRAY);
        }
        // Where each period starts. Its label sits above the line, in that period.
        for (down, label) in self.station.waterfall.lock().unwrap().periods() {
            let y = picture.top() + down * picture.height();
            painter.hline(picture.x_range(), y, Stroke::new(1.0_f32, Color32::from_gray(220)));
            let text = painter.layout_no_wrap(label.to_string(), FontId::monospace(11.0), Color32::WHITE);
            // The newest period has no room above its line yet.
            let top = (y - text.size().y - 1.0).max(picture.top());
            let at = egui::pos2(picture.right() - text.size().x - 4.0, top);
            painter.rect_filled(Rect::from_min_size(at, text.size()).expand(1.0), 2.0, Color32::from_black_alpha(200));
            painter.galley(at, text, Color32::WHITE);
        }
        // Where the frequency changed.
        for (down, label) in self.station.waterfall.lock().unwrap().marks() {
            let y = picture.top() + down * picture.height();
            painter.line_segment([egui::pos2(picture.left(), y), egui::pos2(picture.right(), y)], Stroke::new(2.0_f32, Color32::from_rgb(250, 215, 80)));
            let text = painter.layout_no_wrap(label.to_string(), FontId::monospace(12.0), Color32::BLACK);
            let at = egui::pos2(picture.left() + 4.0, y.min(picture.bottom() - text.size().y));
            painter.rect_filled(Rect::from_min_size(at, text.size()).expand(2.0), 2.0, Color32::from_rgb(250, 215, 80));
            painter.galley(at, text, Color32::BLACK);
        }
        // What the radio's filter lets through.
        if let Some((low, high)) = passband {
            let shade = Rect::from_min_max(egui::pos2(x(low), picture.top()), egui::pos2(x(high.min(MAX_HZ)), picture.bottom()));
            painter.rect_filled(shade, 0.0, Color32::from_rgba_unmultiplied(70, 160, 255, 14));
            for edge in [shade.left(), shade.right()] {
                painter.vline(edge, picture.y_range(), Stroke::new(1.0_f32, Color32::from_rgb(120, 190, 255)));
            }
        }
        // Where we would transmit (red) and are listening (green). RX is dashed
        // so that TX still shows when the two are together.
        let tx = x(if self.draft.auto_tx { self.station.view.lock().unwrap().tx_hz } else { self.draft.tx_hz });
        let rx = x(self.rx_hz);
        let (red, green) = (Color32::from_rgb(255, 50, 40), Color32::from_rgb(60, 255, 90));
        painter.vline(tx, picture.y_range(), Stroke::new(2.0_f32, red));
        painter.extend(egui::Shape::dashed_line(&[egui::pos2(rx, picture.top()), egui::pos2(rx, picture.bottom())], Stroke::new(2.0_f32, green), 8.0, 5.0));
        for (at, name, color, up) in [(tx, "TX", red, 2.0), (rx, "RX", green, 18.0)] {
            let text = painter.layout_no_wrap(name.to_string(), FontId::monospace(11.0), Color32::BLACK);
            let corner = egui::pos2(at + 3.0, picture.bottom() - text.size().y - up);
            painter.rect_filled(Rect::from_min_size(corner, text.size()).expand(1.0), 2.0, color);
            painter.galley(corner, text, Color32::BLACK);
        }
        // Ticks where the latest period's stations are.
        let view = self.station.view.lock().unwrap();
        let latest = view.lines.iter().rev().find(|l| !l.ours).map(|l| l.start_ms);
        for line in view.lines.iter().rev().take(100).filter(|l| !l.ours && Some(l.start_ms) == latest) {
            let at = x(line.freq);
            painter.line_segment([egui::pos2(at, picture.top()), egui::pos2(at, picture.top() + 10.0)], Stroke::new(2.0_f32, Color32::WHITE));
        }
    }

    /// Just the current exchange: what we sent, what was sent to us, and the partner.
    /// The station a function key or the start button acts on, and the buttons.
    fn keys_panel(&mut self, ui: &mut egui::Ui) {
        let (partner, can_log) = {
            let view = self.station.view.lock().unwrap();
            (view.partner.clone(), view.can_log)
        };
        let picked = self.selected.as_ref().and_then(|l| Some((l.clone(), seq::parse(&l.text)?.from)));
        match (&partner, &picked) {
            (Some(p), _) => ui.label(format!("Keys Go To {p}")),
            (None, Some((_, call))) => {
                ui.horizontal(|ui| {
                    ui.label("Selected:");
                    call_link(ui, call);
                })
                .response
            }
            (None, None) => ui.weak("Click A Station To Select It"),
        };
        // The keys keep their size; a wider pane fits more of them to a row.
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
        let key_button = |text: String| egui::Button::new(RichText::new(text).size(11.5)).min_size(egui::vec2(92.0, 18.0));
        if let Some((line, call)) = &picked {
            if partner.as_ref() != Some(call) && ui.button(RichText::new(format!("Start Contact With {call}")).strong()).clicked() {
                self.station.send(Command::Answer(line.clone()));
            }
        }
        let target = partner.is_some() || picked.is_some();
        let line = picked.map(|p| p.0);
        ui.horizontal_wrapped(|ui| {
            for (i, &(key, label, step)) in KEYS.iter().enumerate() {
                let enabled = target || step == Step::Cq;
                let pressed = ui.input(|i| i.key_pressed(key));
                if ui.add_enabled(enabled, key_button(format!("F{} {label}", i + 1))).clicked() || (enabled && pressed) {
                    self.station.send(Command::Send(step, line.clone()));
                }
            }
            let pressed = ui.input(|i| i.key_pressed(egui::Key::F7));
            if ui.add_enabled(can_log, key_button("F7 Log QSO".into())).clicked() || (can_log && pressed) {
                self.station.send(Command::LogNow);
            }
        });
    }

    fn contact_panel(&mut self, ui: &mut egui::Ui) {
        egui::TopBottomPanel::bottom("manual").show_inside(ui, |ui| self.keys_panel(ui));
        let view = self.station.view.lock().unwrap();
        let me = &self.config.my_call;
        match &view.partner {
            Some(call) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Working").strong());
                    call_link(ui, call);
                    if ui.small_button("Skip").on_hover_text("Take the next, and keep this one in the waiting room.").clicked() {
                        self.station.send(Command::Skip);
                    }
                    let hint = "Narrow the radio's receive filter to 300 Hz around the RX line, until this contact ends. Others will not be heard.";
                    if ui.selectable_label(view.focused, "Focus").on_hover_text(hint).clicked() {
                        self.station.send(Command::Focus(!view.focused));
                    }
                });
            }
            None => {
                ui.label(RichText::new("This Contact").strong());
            }
        };
        let tally = ui.label(format!("Worked This Session: {}", view.session.len()));
        if !view.session.is_empty() {
            tally.on_hover_text(view.session.iter().map(|(call, band)| format!("{call}  {band}")).collect::<Vec<_>>().join("\n"));
        }
        ui.separator();
        let mut rows: Vec<_> = view
            .lines
            .iter()
            .rev()
            .filter(|l| contact_color(l, me, view.partner.as_deref(), view.partner_since).is_some())
            .take(30)
            .collect();
        rows.reverse();
        let mut work = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            let mut station = None;
            for line in rows {
                let other = seq::parse(&line.text).and_then(|p| if line.ours { p.to } else { Some(p.from) });
                // A heading wherever the exchange turns to another station.
                if other.is_some() && station != other {
                    station = other;
                    ui.separator();
                    ui.horizontal(|ui| {
                        let time = format!("{} UTC", hhmmss(line.start_ms / 1000));
                        ui.label(RichText::new(time).monospace().strong().background_color(Color32::from_gray(205)).color(Color32::BLACK));
                        let call = station.as_deref().unwrap_or("");
                        call_link(ui, call);
                        if view.session.iter().any(|(c, band)| c == call && line.band == Some(band)) {
                            let logged = RichText::new("[Logged]").monospace().strong().color(Color32::from_rgb(90, 220, 120));
                            ui.label(logged).on_hover_text("This contact is in your log.");
                        }
                    });
                }
                let db = if line.ours { " TX".to_string() } else { format!("{:>3.0}", line.snr) };
                let text = RichText::new(format!("{}  {db}  {}", hhmmss(line.start_ms / 1000), line.text)).monospace();
                if let Some(color) = contact_color(line, me, view.partner.as_deref(), view.partner_since) {
                    let label = egui::Label::new(text.color(color)).selectable(false).sense(egui::Sense::click());
                    let response = ui.add(label);
                    // Answering takes something they sent, so a line of ours
                    // stands for their latest.
                    let call = station.as_deref().unwrap_or("");
                    let from_them = |l: &Line| !l.ours && seq::parse(&l.text).is_some_and(|p| p.from == call);
                    let Some(theirs) = Some(line).filter(|l| from_them(l)).or_else(|| view.lines.iter().rev().find(|l| from_them(l))) else { continue };
                    if view.partner.as_deref() == Some(call) {
                        continue;
                    }
                    let response = response.on_hover_text("Double click to work this station.");
                    if response.double_clicked() {
                        work = Some((Command::Answer(theirs.clone()), theirs.clone()));
                    }
                    response.context_menu(|ui| {
                        if ui.button(format!("Work {call} Now")).clicked() {
                            work = Some((Command::Answer(theirs.clone()), theirs.clone()));
                            ui.close_menu();
                        }
                        if ui.button("Work Next").clicked() {
                            work = Some((Command::Queue(theirs.clone()), theirs.clone()));
                            ui.close_menu();
                        }
                    });
                }
            }
        });
        drop(view);
        if let Some((command, line)) = work {
            self.selected = Some(line);
            self.station.send(command);
        }
    }

    fn log_window(&mut self, ctx: &egui::Context) {
        if !self.show_log {
            // Read the file afresh next time it is opened.
            self.log = None;
            return;
        }
        let (version, path) = {
            let view = self.station.view.lock().unwrap();
            (view.log_version, view.log_path.clone())
        };
        // The path is empty until the station has reported it.
        if !path.as_os_str().is_empty() && self.log.as_ref().is_none_or(|(v, _)| *v != version) {
            let mut entries = log::entries(&path);
            entries.reverse();
            self.log = Some((version, entries));
        }
        let Some((_, entries)) = &self.log else { return };
        let search = &mut self.search;
        egui::Window::new("Log").open(&mut self.show_log).default_size([520.0, 420.0]).show(ctx, |ui| {
            ui.add(egui::TextEdit::singleline(search).hint_text("Search Call, Grid, Band Or Date"));
            let wanted = search.trim().to_ascii_uppercase();
            let shown: Vec<&Entry> = entries
                .iter()
                .filter(|e| wanted.is_empty() || [&e.call, &e.grid, &e.band, &e.date].iter().any(|f| f.to_ascii_uppercase().contains(&wanted)))
                .collect();
            let row = |e: [&str; 8]| format!("{:<10} {:<5} {:<11} {:<4} {:<4} {:<6} {:>3} {:>3}", e[0], e[1], e[2], e[3], e[4], e[5], e[6], e[7]);
            ui.weak(format!("Showing {} Of {} Contacts, Newest First", shown.len(), entries.len()));
            ui.monospace(row(["Date", "UTC", "Call", "Band", "Mode", "Grid", "Snt", "Rcv"]));
            let height = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, height, shown.len(), |ui, rows| {
                for e in &shown[rows] {
                    let drawn = ui.monospace(row([&e.date, &e.time, &e.call, &e.band, &e.mode, &e.grid, &e.sent, &e.received]));
                    let under = drawn.rect.bottom() + ui.spacing().item_spacing.y / 2.0;
                    ui.painter().hline(ui.max_rect().x_range(), under, Stroke::new(1.0_f32, Color32::from_gray(80)));
                }
            });
        });
    }

    /// The boxes that narrow the activity list, folded away until wanted.
    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let show = &mut self.draft.show;
        let title = match show.ticked() {
            0 => "Filter".to_string(),
            n => format!("Filter ({n} On)"),
        };
        egui::CollapsingHeader::new(title).id_source("filter").show(ui, |ui| {
            // The list below wants no gaps; these boxes do.
            ui.spacing_mut().item_spacing.x = 8.0;
            let bit = |ui: &mut egui::Ui, bits: &mut u8, i: usize, name: &str| {
                let mut on = *bits & (1 << i) != 0;
                if ui.checkbox(&mut on, name).changed() {
                    *bits ^= 1 << i;
                }
            };
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut show.cq_only, "CQ Only");
                ui.checkbox(&mut show.for_us, "Hide CQs Not For Me").on_hover_text("Such as CQ DX from your own continent.");
                ui.separator();
                for (i, name) in WANTS.iter().enumerate() {
                    bit(ui, &mut show.wants, i, name);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Continents");
                for (i, name) in CONTINENTS.iter().enumerate() {
                    bit(ui, &mut show.continents, i, name);
                }
                if ui.add_enabled(*show != Show::default(), egui::Button::new("Show All")).clicked() {
                    *show = Show::default();
                }
            });
            if show.wants & WANT_POTA != 0 {
                let status = self.station.view.lock().unwrap().pota_status.clone();
                ui.weak(if status.is_empty() { "Fetching POTA Spots..." } else { &status });
            }
            ui.weak("Your transmissions, your QSO and anyone calling you always show.");
        });
    }

    fn decode_list(&mut self, ui: &mut egui::Ui) {
        self.filter_bar(ui);
        const HEADINGS: [&str; 7] = ["UTC", "dB", "DT", "Hz", "Message", "Country", "Info"];
        let view = self.station.view.lock().unwrap();
        let mut action: Option<Command> = None;
        let mut ignore: Option<String> = None;
        let me = self.config.my_call.as_str();
        let partner = view.partner.as_deref();
        let styles = &self.config.styles;
        let chosen = self.selected.as_ref().map(|l| (l.start_ms, l.text.as_str()));
        let mut select: Option<Line> = None;

        // A break is drawn wherever a new period starts.
        let mut rows: Vec<Row> = Vec::with_capacity(view.lines.len() + 200);
        let show = self.config.show;
        let listed: Vec<&Line> = view.lines.iter().filter(|l| listed_under(l, show, me, partner)).collect();
        for period in listed.chunk_by(|a, b| a.start_ms == b.start_ms) {
            rows.push(Row::Break(period[0].start_ms, period[0].band));
            // Callers and the present QSO go just under the divider, where a
            // long period cannot push them out of sight.
            let mut period = period.to_vec();
            period.sort_by_key(|l| !concerns_us(l, me, partner));
            rows.extend(period.into_iter().map(Row::Line));
        }

        let height = ui.text_style_height(&egui::TextStyle::Monospace) + 3.0;
        // A busy period is taller than the list, so whenever lines arrive it goes
        // to the newest period's divider. A short one still ends up at the end.
        // (The table's own stick-to-bottom would override this.)
        let newest = view.lines.back().map(|l| (l.start_ms, view.lines.len(), show));
        let jump = (newest != self.scrolled_to).then(|| rows.iter().rposition(|r| matches!(r, Row::Break(..)))).flatten();
        self.scrolled_to = newest;
        // No gaps, so that a row's color runs right across.
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut table = TableBuilder::new(ui);
        if let Some(row) = jump {
            table = table.scroll_to_row(row, Some(Align::TOP));
        }
        table
            .auto_shrink([false, false])
            .sense(Sense::click())
            .column(Column::exact(72.0))
            .column(Column::exact(36.0))
            .column(Column::exact(42.0))
            .column(Column::exact(46.0))
            .column(Column::initial(200.0).at_least(150.0).resizable(true).clip(true))
            .column(Column::initial(105.0).at_least(60.0).resizable(true).clip(true))
            .column(Column::remainder().clip(true))
            .header(height, |mut header| {
                for name in HEADINGS {
                    header.col(|ui| {
                        ui.add_space(4.0);
                        ui.strong(name);
                    });
                }
            })
            .body(|body| {
                body.rows(height, rows.len(), |mut row| {
                    let line = match rows[row.index()] {
                        Row::Break(start_ms, band) => {
                            let label = format!("{} UTC  {}", hhmmss(start_ms / 1000), band.unwrap_or(""));
                            for column in 0..HEADINGS.len() {
                                row.col(|ui| {
                                    let area = ui.max_rect();
                                    ui.painter().rect_filled(area, 0.0, Color32::from_gray(205));
                                    if column == 4 {
                                        ui.add(egui::Label::new(RichText::new(format!(" {label}")).monospace().strong().color(Color32::BLACK)).wrap(false));
                                    }
                                });
                            }
                            return;
                        }
                        Row::Line(line) => line,
                    };
                    let kinds = kinds_of(line, me, partner);
                    let (fill, mut tags) = styles.apply(&kinds);
                    if line.tags.not_for_us {
                        tags = format!("[Not For You] {tags}");
                    }
                    let fill = fill.map(|[r, g, b]| Color32::from_rgb(r, g, b));
                    let current = kinds.contains(&Kind::CurrentQso);
                    let ink = match () {
                        _ if kinds.contains(&Kind::Worked) && !current => Color32::from_gray(150),
                        _ if fill.is_some() => Color32::WHITE,
                        _ => Color32::from_gray(210),
                    };
                    let (db, dt) = if line.ours { ("TX".to_string(), String::new()) } else { (format!("{:.0}", line.snr), format!("{:.1}", line.dt)) };
                    let country = if line.ours { "" } else { line.tags.entity.as_deref().unwrap_or("") };
                    let cells = [
                        (hhmmss(line.start_ms / 1000), false),
                        (db, true),
                        (dt, true),
                        (format!("{:.0}", line.freq), true),
                        (line.text.clone(), false),
                        (country.to_string(), false),
                        (tags, false),
                    ];
                    for (column, (text, number)) in cells.into_iter().enumerate() {
                        row.col(|ui| {
                            let area = ui.max_rect();
                            if let Some(fill) = fill {
                                ui.painter().rect_filled(area, 0.0, fill);
                            }
                            if chosen == Some((line.start_ms, line.text.as_str())) {
                                let edge = Stroke::new(1.5_f32, Color32::WHITE);
                                ui.painter().hline(area.x_range(), area.top() + 1.0, edge);
                                ui.painter().hline(area.x_range(), area.bottom() - 1.0, edge);
                            }
                            // A bright edge groups the rows of the present QSO.
                            if current && column == 0 {
                                ui.painter().rect_filled(Rect::from_min_size(area.min, egui::vec2(4.0, area.height())), 0.0, Color32::from_rgb(90, 240, 255));
                            }
                            let mut text = RichText::new(text).color(ink);
                            if column != 5 && column != 6 {
                                text = text.monospace();
                            }
                            if current && column == 4 {
                                text = text.strong();
                            }
                            let layout = if number { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
                            ui.with_layout(layout, |ui| {
                                ui.add_space(6.0);
                                ui.add(egui::Label::new(text).selectable(false).wrap(false));
                            });
                        });
                    }
                    if line.ours {
                        return;
                    }
                    let response = row.response();
                    if response.clicked() {
                        select = Some(line.clone());
                    }
                    if response.double_clicked() {
                        action = Some(Command::Answer(line.clone()));
                    }
                    response.context_menu(|ui| {
                        if ui.button("Answer Now").clicked() {
                            action = Some(Command::Answer(line.clone()));
                            ui.close_menu();
                        }
                        if ui.button("Work Next").clicked() {
                            action = Some(Command::Queue(line.clone()));
                            ui.close_menu();
                        }
                        if let Some(p) = seq::parse(&line.text) {
                            if ui.button(format!("Never Work {}", p.from)).clicked() {
                                ignore = Some(p.from);
                                ui.close_menu();
                            }
                        }
                    });
                });
            });
        drop(view);
        if select.is_some() {
            self.selected = select;
        }
        if let Some(command) = action {
            self.station.send(command);
        }
        if let Some(call) = ignore {
            self.draft.filter.ignore = format!("{} {call}", self.draft.filter.ignore).trim().to_string();
            self.apply();
        }
    }
}

/// Whether our call is anywhere in the message. Not every call to us has the
/// standard shape: contest exchanges and "R FN42" do not.
fn names_us(text: &str, me: &str) -> bool {
    !me.is_empty() && text.split_whitespace().any(|w| w.trim_matches(['<', '>', ';']) == me)
}

/// Our own transmissions, anyone calling us, and the station being worked.
fn concerns_us(line: &Line, me: &str, partner: Option<&str>) -> bool {
    line.ours || names_us(&line.text, me) || seq::parse(&line.text).is_some_and(|p| partner == Some(p.from.as_str()))
}

/// What the activity list keeps under the filter. Whoever calls us is never
/// hidden.
fn listed_under(line: &Line, show: Show, me: &str, partner: Option<&str>) -> bool {
    concerns_us(line, me, partner) || show.passes(line.text == "CQ" || line.text.starts_with("CQ "), &line.tags)
}

/// The station's page on QRZ.com. A portable call is looked up by its licensed
/// part; a call we only have a hash of has no page.
fn qrz_url(call: &str) -> Option<String> {
    let base = call.trim_matches(['<', '>']).split('/').max_by_key(|p| p.len())?;
    let real = base.len() >= 3 && base.chars().all(|c| c.is_ascii_alphanumeric()) && base.chars().any(|c| c.is_ascii_digit());
    real.then(|| format!("https://www.qrz.com/db/{base}"))
}

/// A callsign that opens QRZ.com in the browser.
fn call_link(ui: &mut egui::Ui, call: &str) {
    let text = RichText::new(call).monospace().strong();
    match qrz_url(call) {
        Some(url) => {
            ui.add(egui::Hyperlink::from_label_and_url(text.underline(), url).open_in_new_tab(true)).on_hover_text("Look Up On QRZ.com");
        }
        None => {
            ui.label(text);
        }
    }
}

/// How a line looks in the contact pane, if it belongs there: ours in yellow,
/// what is said to us in red, and whatever else the station we are calling
/// sends, CQ or a reply to another, in grey.
fn contact_color(line: &Line, me: &str, partner: Option<&str>, since: u64) -> Option<Color32> {
    if line.ours {
        return Some(Color32::from_rgb(250, 215, 80));
    }
    let p = seq::parse(&line.text)?;
    if p.to.as_deref() == Some(me) {
        Some(Color32::from_rgb(255, 90, 80))
    } else if partner == Some(p.from.as_str()) && line.start_ms >= since {
        Some(Color32::from_gray(140))
    } else {
        None
    }
}

/// The function keys, in order from F1.
const KEYS: [(egui::Key, &str, Step); 6] = [
    (egui::Key::F1, "Grid", Step::Tx1),
    (egui::Key::F2, "Report", Step::Tx2),
    (egui::Key::F3, "R+Report", Step::Tx3),
    (egui::Key::F4, "RR73", Step::Tx4),
    (egui::Key::F5, "73", Step::Tx5),
    (egui::Key::F6, "CQ", Step::Cq),
];

enum Row<'a> {
    Break(u64, Option<&'static str>),
    Line(&'a Line),
}

/// Everything a row of the activity list is, for its color and tags.
fn kinds_of(line: &Line, me: &str, partner: Option<&str>) -> Vec<Kind> {
    let mut kinds = Vec::new();
    if line.ours {
        kinds.push(Kind::MyTx);
        if partner.is_some_and(|p| line.text.split(' ').any(|w| w.trim_matches(['<', '>']) == p)) {
            kinds.push(Kind::CurrentQso);
        }
        return kinds;
    }
    let Some(p) = seq::parse(&line.text) else { return kinds };
    if partner == Some(p.from.as_str()) {
        kinds.push(Kind::CurrentQso);
    }
    if names_us(&line.text, me) {
        kinds.push(Kind::CallingMe);
    }
    if p.to.is_none() {
        kinds.push(Kind::Cq);
    }
    let tags = &line.tags;
    if tags.heard_me {
        kinds.push(Kind::HeardMe);
    }
    if tags.watched {
        kinds.push(Kind::Watched);
    }
    if tags.pota {
        kinds.push(Kind::Pota);
    }
    if tags.worked {
        kinds.push(Kind::Worked);
        return kinds;
    }
    for (is, kind) in [
        (tags.new_entity, Kind::NewDxcc),
        (tags.new_entity_band && !tags.new_entity, Kind::NewBandDxcc),
        (tags.new_grid, Kind::NewGrid),
        (tags.new_call, Kind::NewCall),
    ] {
        if is {
            kinds.push(kind);
        }
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto::Tags;

    #[test]
    fn filters_never_hide_a_caller() {
        let line = |text: &str, ours, tags| Line { start_ms: 0, snr: 0.0, dt: 0.0, freq: 0.0, text: text.into(), tags, ours, band: None };
        let cq = Show { cq_only: true, ..Show::default() };
        let shows = |text| listed_under(&line(text, false, Default::default()), cq, "K1ABC", Some("W9XYZ"));
        assert!(shows("CQ N0AAA DM79") && shows("CQ DX N0AAA DM79"));
        assert!(shows("K1ABC N0AAA -05") && shows("K1ABC N0AAA DM79") && shows("N0AAA W9XYZ 73"));
        assert!(!shows("N0AAA K2DEF -05"));
        // Calls that are not of the standard shape still count.
        assert!(shows("K1ABC N0AAA R FN42") && shows("<K1ABC> N0AAA 5NN") && shows("N0AAA RR73; K1ABC <KH1> -08"));
        assert!(listed_under(&line("W9XYZ K1ABC FN42", true, Default::default()), cq, "K1ABC", None));

        // Any ticked tag will do, but the continent must match as well.
        let europe = crate::auto::Tags { new_grid: true, continent: Some("EU".into()), ..Default::default() };
        let under = |wants, continents| Show { wants, continents, ..Show::default() }.passes(false, &europe);
        assert!(under(0, 0) && under(1 << 3, 0) && under(1 | 1 << 3, 1 << 2));
        assert!(!under(1, 0) && !under(1 << 3, 1));
    }

    #[test]
    fn contact_pane_greys_what_the_partner_says_to_others() {
        let line = |text: &str| Line { start_ms: 0, snr: 0.0, dt: 0.0, freq: 0.0, text: text.into(), tags: Default::default(), ours: false, band: None };
        let color = |text| contact_color(&line(text), "K1ABC", Some("W9XYZ"), 0);
        assert_eq!(color("CQ W9XYZ EM48"), Some(Color32::from_gray(140)));
        assert_eq!(color("K1ABC W9XYZ -05"), Some(Color32::from_rgb(255, 90, 80)));
        assert_eq!(color("N0AAA W9XYZ -05"), Some(Color32::from_gray(140)));
        assert_eq!(color("CQ N0AAA DM79"), None);
        // Nothing they said to others before we started on them.
        assert_eq!(contact_color(&line("N0AAA W9XYZ -05"), "K1ABC", Some("W9XYZ"), 15_000), None);
    }

    #[test]
    fn carries_old_files_over_once() {
        let root = std::env::temp_dir().join(format!("modemaster-rs-carry-{}", std::process::id()));
        std::fs::create_dir_all(root.join("wsjtz-rs")).unwrap();
        std::fs::write(root.join("wsjtz-rs/log.adi"), "old").unwrap();
        carry_over(&root, "log.adi");
        let new = root.join("modemaster-rs/log.adi");
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "old");
        std::fs::write(&new, "newer").unwrap();
        carry_over(&root, "log.adi");
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "newer");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn links_a_call_to_its_licensed_part() {
        assert_eq!(qrz_url("W9XYZ").as_deref(), Some("https://www.qrz.com/db/W9XYZ"));
        assert_eq!(qrz_url("VP8/K1ABC/P").as_deref(), Some("https://www.qrz.com/db/K1ABC"));
        assert_eq!(qrz_url("<...>"), None);
        assert_eq!(qrz_url(""), None);
    }

    #[test]
    fn marks_the_rows_of_the_present_qso() {
        let line = |text: &str, ours| Line { start_ms: 0, snr: 0.0, dt: 0.0, freq: 0.0, text: text.into(), tags: Tags::default(), ours, band: None };
        let of = |text, ours| kinds_of(&line(text, ours), "K1ABC", Some("W9XYZ"));
        assert_eq!(of("K1ABC W9XYZ -05", false), [Kind::CurrentQso, Kind::CallingMe]);
        assert_eq!(of("W9XYZ K1ABC R-07", true), [Kind::MyTx, Kind::CurrentQso]);
        assert_eq!(of("N0AAA W9XYZ 73", false), [Kind::CurrentQso]);
        assert_eq!(of("CQ N0AAA DM79", false), [Kind::Cq]);
        assert_eq!(of("CQ K1ABC FN42", true), [Kind::MyTx]);
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.station.send(Command::Halt);
        }
        self.editing = false;
        // Nothing can be sent without a callsign, so ask for it.
        if self.config.my_call.is_empty() && self.texture.is_none() {
            self.show_filters = true;
        }
        self.popups(ctx);
        self.waiting_window(ctx);
        self.filters_window(ctx);
        self.log_window(ctx);
        self.colors_window(ctx);
        egui::TopBottomPanel::top("top").show(ctx, |ui| self.top_bar(ui));
        egui::TopBottomPanel::top("waterfall")
            .resizable(true)
            .default_height(240.0)
            .min_height(100.0)
            .show(ctx, |ui| self.waterfall_panel(ui));
        egui::SidePanel::right("contact").default_width(310.0).min_width(220.0).show(ctx, |ui| self.contact_panel(ui));
        egui::CentralPanel::default().show(ctx, |ui| self.decode_list(ui));
        // Text is applied once the cursor leaves it, not on every keystroke.
        if !self.editing {
            self.draft.my_call = self.draft.my_call.trim().to_uppercase();
            self.draft.my_grid = self.draft.my_grid.trim().to_string();
            self.draft.cq_to = self.draft.cq_to.trim().to_uppercase();
            self.apply();
        }
        // Keep the UTC clock moving even without audio.
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.config.save(storage);
    }
}

/// Bring settings and the log across from the name the app used to have. The
/// old files stay where they are.
fn carry_over(root: &std::path::Path, file: &str) {
    let (old, new) = (root.join("wsjtz-rs").join(file), root.join("modemaster-rs").join(file));
    if new.exists() || !old.exists() {
        return;
    }
    let copied = new.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(&old, &new));
    if let Err(e) = copied {
        eprintln!("could not bring {} across: {e}", old.display());
    }
}

pub fn run() -> eframe::Result<()> {
    for (root, file) in [("APPDATA", "data/app.ron"), ("LOCALAPPDATA", "log.adi")] {
        if let Some(root) = std::env::var_os(root) {
            carry_over(std::path::Path::new(&root), file);
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([820.0, 560.0])
            .with_title("ModeMaster RS")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")).expect("the built-in logo is a PNG")),
        ..Default::default()
    };
    eframe::run_native("modemaster-rs", options, Box::new(|cc| Box::new(App::new(cc))))
}
