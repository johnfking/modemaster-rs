//! The window. It only shows the station's state and passes on what the operator does.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, TextureOptions};

use crate::audio;
use crate::auto::CONTINENTS;
use crate::band::Proto;
use crate::config::Config;
use crate::log::{self, Entry};
use crate::slot::hhmmss;
use crate::station::{self, Command, Handle};
use crate::waterfall::MAX_HZ;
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
    /// The log window's contents, and the log version they were read at.
    log: Option<(u64, Vec<Entry>)>,
    search: String,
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
            log: None,
            search: String::new(),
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
        ui.horizontal(|ui| {
            for p in [Proto::Ft8, Proto::Ft4] {
                ui.selectable_value(&mut draft.proto, p, p.label());
            }
            ui.separator();
            ui.label(RichText::new(format!("{} UTC", hhmmss(now.as_secs()))).monospace().size(18.0));
            let into = (now.as_millis() as u64 % draft.proto.period_ms()) as f32 / draft.proto.period_ms() as f32;
            ui.add(egui::ProgressBar::new(into).desired_width(120.0));
            ui.separator();
            match view.radio.tx_slice() {
                Some(s) => ui.label(RichText::new(format!("{:.4} MHz {}", s.mhz, s.mode)).monospace()),
                None => ui.colored_label(Color32::LIGHT_RED, if view.radio.connected { "no TX slice" } else { "radio not connected" }),
            };
        });
        ui.horizontal(|ui| {
            ui.label("Band");
            let dial = view.radio.tx_slice().map(|s| s.mhz);
            let band = dial.and_then(log::band_for);
            ui.add_enabled_ui(dial.is_some(), |ui| {
                for &(name, mhz) in draft.proto.dials() {
                    let button = ui.selectable_label(band == Some(name), name);
                    if button.on_hover_text(format!("{mhz:.4} MHz")).clicked() {
                        self.station.send(Command::Band(name));
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            let mut field = |ui: &mut egui::Ui, label: &str, text: &mut String, width: f32| {
                ui.label(label);
                let r = ui.add(egui::TextEdit::singleline(text).desired_width(width));
                editing |= r.has_focus();
            };
            field(ui, "Call", &mut draft.my_call, 70.0);
            field(ui, "Grid", &mut draft.my_grid, 60.0);
            field(ui, "Radio", &mut draft.radio, 110.0);
            ui.label("Input");
            let list = egui::ComboBox::from_id_source("device").width(220.0).selected_text(&draft.input).show_ui(ui, |ui| {
                for name in &self.devices {
                    if ui.selectable_label(name.contains(&draft.input), name).clicked() {
                        draft.input = name.clone();
                    }
                }
            });
            if list.response.clicked() {
                self.devices = audio::input_devices();
            }
        });
        ui.horizontal(|ui| {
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
            ui.checkbox(&mut draft.auto_tx, "find clear spot");
            ui.label("Audio level");
            ui.add(egui::Slider::new(&mut draft.level, 0.05..=1.0).show_value(true));
            ui.label("Watchdog min");
            ui.add(egui::DragValue::new(&mut draft.watchdog_min).clamp_range(1..=15));
        });
        ui.horizontal(|ui| {
            ui.label("CQ to");
            let r = ui.add(egui::TextEdit::singleline(&mut draft.cq_to).char_limit(4).hint_text("any").desired_width(40.0));
            editing |= r.has_focus();
            ui.separator();
            let (mut cq, mut call) = (view.auto_cq, view.auto_call);
            let changed = ui.toggle_value(&mut cq, "Auto CQ").changed() | ui.toggle_value(&mut call, "Auto Call").changed();
            if changed {
                self.station.send(Command::Auto { cq, call });
            }
            ui.toggle_value(&mut self.show_filters, "Settings");
            ui.toggle_value(&mut self.show_log, "Log");
            let mut hopping = view.hop_in.is_some();
            if ui.toggle_value(&mut hopping, "Band hop").changed() {
                self.station.send(Command::Hop(hopping));
            }
            if view.hop_in.is_some() && draft.hop_bands.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, "tick the bands to hop between in Settings");
            } else if let Some(s) = view.hop_in {
                ui.weak(format!("next hop {}:{:02}", s / 60, s % 60));
            }
            if let Some(s) = view.watchdog_in {
                ui.weak(format!("| watchdog {}:{:02}", s / 60, s % 60));
            }
        });
        if !view.queue.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label("Waiting:");
                for (call, manual) in &view.queue {
                    let name = if *manual { RichText::new(call).strong() } else { RichText::new(call) };
                    if ui.button(name).on_hover_text("Click to remove").clicked() {
                        self.station.send(Command::Unqueue(call.clone()));
                    }
                }
            });
        }
        match (&view.next_tx, view.on_air) {
            (Some(m), on_air) => {
                let (fill, label) = if on_air { (Color32::from_rgb(160, 40, 30), "TRANSMITTING") } else { (Color32::from_rgb(120, 90, 20), "TX enabled") };
                egui::Frame::none().fill(fill).inner_margin(4.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("{label}:  {m}")).strong().color(Color32::WHITE));
                });
            }
            (None, true) => {
                ui.colored_label(Color32::LIGHT_RED, "Finishing transmission");
            }
            (None, false) => {
                ui.weak("Transmit off. Double-click a station to answer it, right-click for more.");
            }
        }
        if let Some(e) = view.error.as_ref().or(view.radio.error.as_ref()) {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        if view.silent {
            ui.colored_label(Color32::LIGHT_RED, "No audio arriving. Is SmartSDR DAX running?");
        }
        if let Some(warning) = clock::warning(view.ntp, view.median_dt) {
            egui::Frame::none().fill(Color32::from_rgb(140, 40, 30)).inner_margin(6.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(warning).strong().color(Color32::WHITE));
            });
        }
        let ntp = view.ntp.map_or("no NTP answer".into(), |o| format!("NTP {o:+.2} s"));
        let dt = view.median_dt.map_or("-".into(), |d| format!("{d:+.2} s"));
        ui.weak(format!("{}  |  clock: {ntp}, median DT {dt}  |  {} call/band pairs logged", view.status, view.log_count))
            .on_hover_text(view.log_path.display().to_string());
        drop(view);
        if !editing {
            self.draft.my_call = self.draft.my_call.trim().to_uppercase();
            self.draft.my_grid = self.draft.my_grid.trim().to_string();
            self.draft.cq_to = self.draft.cq_to.trim().to_uppercase();
            self.apply();
        }
    }

    fn filters_window(&mut self, ctx: &egui::Context) {
        let (has_cty, udp_error, psk_waiting) = {
            let view = self.station.view.lock().unwrap();
            (view.has_cty, view.udp_error.clone(), view.psk_waiting)
        };
        let draft = &mut self.draft;
        let mut editing = false;
        egui::Window::new("Settings").open(&mut self.show_filters).resizable(false).show(ctx, |ui| {
            let f = &mut draft.filter;
            ui.label(RichText::new("Auto Call answers a CQ only if").strong());
            ui.horizontal(|ui| {
                ui.label("it is at least");
                ui.add(egui::DragValue::new(&mut f.min_snr).clamp_range(-26..=20).suffix(" dB"));
                ui.label("and not worked on this band");
            });
            ui.checkbox(&mut f.only_new_call, "never worked on any band");
            ui.add_enabled(has_cty, egui::Checkbox::new(&mut f.only_new_entity, "from a new DXCC entity"));
            ui.checkbox(&mut f.only_new_grid, "in a new grid on this band");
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
                ui.colored_label(Color32::LIGHT_RED, "cty.dat not found: no DXCC or continent filtering");
            }
            ui.horizontal(|ui| {
                ui.label("Never work");
                let r = ui.add(egui::TextEdit::singleline(&mut f.ignore).hint_text("K1ABC, UA*").desired_width(220.0));
                editing |= r.has_focus();
            });
            ui.horizontal(|ui| {
                ui.label("Give up after");
                ui.add(egui::DragValue::new(&mut f.retries).clamp_range(2..=20));
                ui.label("tries with no reply");
            });
            ui.separator();
            ui.label(RichText::new("Band hopping (retunes the transmit slice)").strong());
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
                ui.label("Stay on each for");
                ui.add(egui::DragValue::new(&mut draft.hop_min).clamp_range(1..=60).suffix(" min"));
            });
            ui.weak("Tick only bands your antenna can take.");
            ui.separator();
            ui.label(RichText::new("GridTracker2 (WSJT-X UDP)").strong());
            ui.horizontal(|ui| {
                ui.checkbox(&mut draft.udp_on, "send to");
                let r = ui.add(egui::TextEdit::singleline(&mut draft.udp_server).desired_width(160.0));
                editing |= r.has_focus();
            });
            ui.add_enabled(draft.udp_on, egui::Checkbox::new(&mut draft.udp_accept, "a click there may start a reply (transmits)"));
            if let Some(e) = &udp_error {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            ui.separator();
            ui.label(RichText::new("PSK Reporter").strong());
            ui.checkbox(&mut draft.psk_on, "publish what I hear, under my call and grid");
            if draft.psk_on {
                ui.weak(format!("{psk_waiting} stations waiting; sent every 5 minutes"));
            }
        });
        if !editing {
            self.apply();
        }
    }

    fn waterfall_panel(&mut self, ui: &mut egui::Ui) {
        {
            let mut wf = self.station.waterfall.lock().unwrap();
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
        // Where the frequency changed.
        for (down, label) in self.station.waterfall.lock().unwrap().marks() {
            let y = picture.top() + down * picture.height();
            painter.line_segment([egui::pos2(picture.left(), y), egui::pos2(picture.right(), y)], Stroke::new(2.0_f32, Color32::from_rgb(250, 215, 80)));
            let text = painter.layout_no_wrap(label.to_string(), FontId::monospace(12.0), Color32::BLACK);
            let at = egui::pos2(picture.left() + 4.0, y.min(picture.bottom() - text.size().y));
            painter.rect_filled(Rect::from_min_size(at, text.size()).expand(2.0), 2.0, Color32::from_rgb(250, 215, 80));
            painter.galley(at, text, Color32::BLACK);
        }
        // Where we would transmit.
        let tx = x(if self.draft.auto_tx { self.station.view.lock().unwrap().tx_hz } else { self.draft.tx_hz });
        painter.line_segment([egui::pos2(tx, picture.top()), egui::pos2(tx, picture.bottom())], Stroke::new(1.0_f32, Color32::RED));
        // Ticks where the latest period's stations are.
        let view = self.station.view.lock().unwrap();
        let latest = view.lines.iter().rev().find(|l| !l.ours).map(|l| l.start_ms);
        for line in view.lines.iter().rev().take(100).filter(|l| !l.ours && Some(l.start_ms) == latest) {
            let at = x(line.freq);
            painter.line_segment([egui::pos2(at, picture.top()), egui::pos2(at, picture.top() + 10.0)], Stroke::new(2.0_f32, Color32::WHITE));
        }
    }

    /// Just the current exchange: what we sent, what was sent to us, and the partner.
    fn contact_panel(&mut self, ui: &mut egui::Ui) {
        let view = self.station.view.lock().unwrap();
        let me = &self.config.my_call;
        match &view.partner {
            Some(call) => ui.label(RichText::new(format!("Working {call}")).strong()),
            None => ui.label(RichText::new("This contact").strong()),
        };
        ui.separator();
        let mut rows: Vec<_> = view
            .lines
            .iter()
            .rev()
            .filter(|l| {
                let Some(p) = seq::parse(&l.text) else { return l.ours };
                l.ours || p.to.as_deref() == Some(me.as_str()) || view.partner.as_deref() == Some(p.from.as_str())
            })
            .take(30)
            .collect();
        rows.reverse();
        egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            for line in rows {
                let db = if line.ours { " TX".to_string() } else { format!("{:>3.0}", line.snr) };
                let text = RichText::new(format!("{}  {db}  {}", hhmmss(line.start_ms / 1000), line.text)).monospace();
                ui.label(if line.ours { text.color(Color32::from_rgb(250, 215, 80)) } else { text });
            }
        });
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
        if self.log.as_ref().is_none_or(|(v, _)| *v != version) {
            let mut entries = log::entries(&path);
            entries.reverse();
            self.log = Some((version, entries));
        }
        let Some((_, entries)) = &self.log else { return };
        let search = &mut self.search;
        egui::Window::new("Log").open(&mut self.show_log).default_size([520.0, 420.0]).show(ctx, |ui| {
            ui.add(egui::TextEdit::singleline(search).hint_text("search call, grid, band or date"));
            let wanted = search.trim().to_ascii_uppercase();
            let shown: Vec<&Entry> = entries
                .iter()
                .filter(|e| wanted.is_empty() || [&e.call, &e.grid, &e.band, &e.date].iter().any(|f| f.to_ascii_uppercase().contains(&wanted)))
                .collect();
            let row = |e: [&str; 8]| format!("{:<10} {:<5} {:<11} {:<4} {:<4} {:<6} {:>3} {:>3}", e[0], e[1], e[2], e[3], e[4], e[5], e[6], e[7]);
            ui.weak(format!("{} of {} contacts, newest first", shown.len(), entries.len()));
            ui.monospace(row(["Date", "UTC", "Call", "Band", "Mode", "Grid", "Snt", "Rcv"]));
            let height = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, height, shown.len(), |ui, rows| {
                for e in &shown[rows] {
                    ui.monospace(row([&e.date, &e.time, &e.call, &e.band, &e.mode, &e.grid, &e.sent, &e.received]));
                }
            });
        });
    }

    fn decode_list(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(format!("{:<8}  {:>3}  {:>4}  {:>4}  Message", "UTC", "dB", "DT", "Hz")).monospace().strong());
        ui.separator();
        let height = ui.text_style_height(&egui::TextStyle::Monospace);
        let view = self.station.view.lock().unwrap();
        let mut action: Option<Command> = None;
        let mut ignore: Option<String> = None;
        let me = &self.config.my_call;
        egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show_rows(ui, height, view.lines.len(), |ui, rows| {
            for line in view.lines.range(rows) {
                let head = if line.ours {
                    format!("{}   TX        {:>4.0}", hhmmss(line.start_ms / 1000), line.freq)
                } else {
                    format!("{}  {:>3.0}  {:>4.1}  {:>4.0}", hhmmss(line.start_ms / 1000), line.snr, line.dt, line.freq)
                };
                let b4 = match (line.tags.worked, line.tags.alert()) {
                    (true, _) => "   (worked)".to_string(),
                    (false, alert) if !line.ours => {
                        let entity = line.tags.entity.as_deref().unwrap_or("");
                        format!("   {entity}{}", alert.map_or(String::new(), |a| format!("  [{a}]")))
                    }
                    _ => String::new(),
                };
                let mut text = RichText::new(format!("{head}  {}{b4}", line.text)).monospace();
                if line.ours {
                    text = text.color(Color32::from_rgb(250, 215, 80));
                } else if !me.is_empty() && line.text.split(' ').next() == Some(me) {
                    text = text.color(Color32::from_rgb(255, 120, 100)).strong();
                } else if line.tags.worked {
                    text = text.weak();
                } else if line.tags.alert().is_some() {
                    text = text.color(Color32::from_rgb(120, 200, 255)).strong();
                } else if line.text.starts_with("CQ ") {
                    text = text.color(Color32::from_rgb(120, 225, 150));
                }
                // Alternate periods are shaded so they are easy to tell apart.
                if (line.start_ms / self.config.proto.period_ms()) % 2 == 1 {
                    text = text.background_color(ui.visuals().faint_bg_color);
                }
                let row = ui.add(egui::Label::new(text).sense(Sense::click()));
                if line.ours {
                    continue;
                }
                if row.double_clicked() {
                    action = Some(Command::Answer(line.clone()));
                }
                row.context_menu(|ui| {
                    if ui.button("Answer now").clicked() {
                        action = Some(Command::Answer(line.clone()));
                        ui.close_menu();
                    }
                    if ui.button("Work next").clicked() {
                        action = Some(Command::Queue(line.clone()));
                        ui.close_menu();
                    }
                    if let Some(p) = seq::parse(&line.text) {
                        if ui.button(format!("Never work {}", p.from)).clicked() {
                            ignore = Some(p.from);
                            ui.close_menu();
                        }
                    }
                });
            }
        });
        drop(view);
        if let Some(command) = action {
            self.station.send(command);
        }
        if let Some(call) = ignore {
            self.draft.filter.ignore = format!("{} {call}", self.draft.filter.ignore).trim().to_string();
            self.apply();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.station.send(Command::Halt);
        }
        // A click or a key press shows the operator is here; moving the mouse does not.
        let acted = ctx.input(|i| i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })));
        if acted {
            self.station.send(Command::Touch);
        }
        self.filters_window(ctx);
        self.log_window(ctx);
        egui::TopBottomPanel::top("top").show(ctx, |ui| self.top_bar(ui));
        egui::TopBottomPanel::top("waterfall")
            .resizable(true)
            .default_height(240.0)
            .min_height(100.0)
            .show(ctx, |ui| self.waterfall_panel(ui));
        egui::SidePanel::right("contact").default_width(330.0).min_width(220.0).show(ctx, |ui| self.contact_panel(ui));
        egui::CentralPanel::default().show(ctx, |ui| self.decode_list(ui));
        // Keep the UTC clock moving even without audio.
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.config.save(storage);
    }
}

pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 780.0])
            .with_min_inner_size([820.0, 560.0])
            .with_title("wsjtz-rs"),
        ..Default::default()
    };
    eframe::run_native("wsjtz-rs", options, Box::new(|cc| Box::new(App::new(cc))))
}
