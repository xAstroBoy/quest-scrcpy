//! The window layout: a header with the live status, a sidebar of cards
//! (device, mode, quality, audio, capture), the centre stage (video, the
//! audio relay screen or the idle screen) and the pop-out video window.

use super::*;
use egui::RichText;

const BG: Color32 = Color32::from_rgb(0x14, 0x13, 0x1a);
const BG_HEADER: Color32 = Color32::from_rgb(0x0f, 0x0e, 0x13);
const BG_SIDEBAR: Color32 = Color32::from_rgb(0x1a, 0x19, 0x22);
const CARD: Color32 = Color32::from_rgb(0x21, 0x20, 0x2c);
const BORDER: Color32 = Color32::from_rgb(0x31, 0x2f, 0x40);
const ACCENT: Color32 = Color32::from_rgb(0x8b, 0x5c, 0xf6);
const TEXT: Color32 = Color32::from_rgb(0xe2, 0xe8, 0xf0);
const MUTED: Color32 = Color32::from_rgb(0x8b, 0x8a, 0x96);
const GOOD: Color32 = Color32::from_rgb(0x22, 0xc5, 0x5e);
const BAD: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);
const WARN: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);

/// Width of the sidebar panel, borders excluded.
pub(super) const SIDEBAR_W: f32 = 320.0;

/// A rounded card with an optional small caps title.
fn card<R>(ui: &mut egui::Ui, icon_char: &str, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let r = egui::Frame::default()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0f32,BORDER))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            if !title.is_empty() {
                card_title(ui, icon_char, title);
            }
            add(ui)
        })
        .inner;
    ui.add_space(10.0);
    r
}

fn card_title(ui: &mut egui::Ui, icon_char: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        ui.label(RichText::new(icon_char).size(11.0).color(ACCENT));
        ui.label(RichText::new(text).size(11.0).strong().color(MUTED));
    });
}

/// A row of equal-width toggle buttons; returns true when the choice changed.
fn segmented<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str, &str)]) -> bool {
    let n = options.len() as f32;
    let gap = 4.0;
    let w = ((ui.available_width() - gap * (n - 1.0)) / n).floor();
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for &(v, icon_char, label) in options {
            let on = *value == v;
            if choice_button(ui, [w, 34.0], on, icon_char, label).clicked() && !on {
                *value = v;
                changed = true;
            }
        }
    });
    changed
}

fn choice_button(ui: &mut egui::Ui, size: [f32; 2], on: bool, icon_char: &str, label: &str) -> egui::Response {
    let text = RichText::new(format!("{icon_char}  {label}"))
        .size(12.5)
        .strong()
        .color(if on { Color32::WHITE } else { TEXT });
    let btn = egui::Button::new(text)
        .fill(if on { ACCENT } else { BG_SIDEBAR })
        .stroke(egui::Stroke::new(1.0f32,if on { ACCENT } else { BORDER }))
        .corner_radius(egui::CornerRadius::same(7))
        .truncate();
    ui.add_sized(size, btn)
}

/// A filled call-to-action button.
fn big_button(ui: &mut egui::Ui, size: [f32; 2], fill: Color32, icon_char: &str, label: &str) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(format!("{icon_char}  {label}")).strong().size(14.0).color(Color32::WHITE),
    )
    .fill(fill)
    .corner_radius(egui::CornerRadius::same(8));
    ui.add_sized(size, btn)
}

/// A flat secondary button.
fn soft_button(ui: &mut egui::Ui, size: [f32; 2], icon_char: &str, label: &str, color: Color32) -> egui::Response {
    let btn = egui::Button::new(RichText::new(format!("{icon_char}  {label}")).size(12.5).color(color))
        .fill(BG_SIDEBAR)
        .stroke(egui::Stroke::new(1.0f32,BORDER))
        .corner_radius(egui::CornerRadius::same(7))
        .truncate();
    ui.add_sized(size, btn)
}

fn icon_button(ui: &mut egui::Ui, icon_char: &str, color: Color32, hover: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(icon_char).size(15.0).color(color))
        .fill(Color32::TRANSPARENT)
        .stroke(egui::Stroke::NONE);
    ui.add_sized([32.0, 32.0], btn).on_hover_text(hover)
}

/// `label ........ [widget]` on one line.
fn knob_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui, f32)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            add(ui, 150.0);
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quality {
    LowLatency,
    Balanced,
    High,
    Custom,
}

impl App {
    fn is_audio_only(&self) -> bool {
        self.flat.as_ref().is_some_and(|f| !f.config.video)
    }

    fn has_video_session(&self) -> bool {
        self.stream.is_some() || self.flat.as_ref().is_some_and(|f| f.config.video)
    }

    fn is_recording(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.is_recording())
            || self.flat.as_ref().is_some_and(|f| f.is_recording())
    }

    fn session_status(&self) -> Option<Status> {
        self.flat.as_ref().map(|f| f.status()).or_else(|| self.stream.as_ref().map(|s| s.status()))
    }

    fn selected_device_label(&self) -> Option<String> {
        let mask = self.streamer_active();
        self.selected_serial
            .as_ref()
            .and_then(|s| self.devices.iter().find(|d| &d.serial == s))
            .map(|d| d.label_masked(mask))
    }

    fn quality(&self) -> Quality {
        if self.custom_quality {
            return Quality::Custom;
        }
        let s = &self.settings;
        let now = (s.max_size, s.max_fps, s.bitrate_mbps);
        if now == PRESET_LOWLAT {
            Quality::LowLatency
        } else if now == PRESET_BALANCED {
            Quality::Balanced
        } else if now == PRESET_HIQUAL {
            Quality::High
        } else {
            Quality::Custom
        }
    }

    // ── Header ────────────────────────────────────────────────────────────

    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui) {
        let frame = egui::Frame::default()
            .fill(BG_HEADER)
            .inner_margin(egui::Margin::symmetric(18, 10))
            .stroke(egui::Stroke::new(1.0f32,BORDER));
        egui::Panel::top("header").frame(frame).exact_size(56.0).show_inside(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new("🥽").size(20.0).color(TEXT));
                ui.add_space(4.0);
                ui.label(RichText::new("Quest Streamer").strong().size(15.0).color(TEXT));
                ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).size(11.0).color(MUTED));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let gear = if self.settings_open { TEXT } else { MUTED };
                    if icon_button(ui, icon::GEAR, gear, "Settings").clicked() {
                        self.settings_open = !self.settings_open;
                    }
                    let fs = ui.ctx().input(|i| i.viewport().fullscreen).unwrap_or(false);
                    if icon_button(ui, icon::EXPAND, MUTED, "Fullscreen (F11)").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
                    }
                    if self.has_video_session() {
                        let (c, hover) = if self.popped_out {
                            (ACCENT, "Bring the video back into this window")
                        } else {
                            (MUTED, "Pop the video out into its own window")
                        };
                        if icon_button(ui, icon::POP_OUT, c, hover).clicked() {
                            self.popped_out = !self.popped_out;
                        }
                    }
                    ui.add_space(10.0);
                    self.status_pill(ui);
                });
            });
        });
    }

    fn status_pill(&self, ui: &mut egui::Ui) {
        let (color, text, spin) = match self.session_status() {
            None => (MUTED, "Not connected".to_string(), false),
            Some(Status::Connecting) => (ACCENT, "Connecting…".to_string(), true),
            Some(Status::Stopped) => (MUTED, "Stopped".to_string(), false),
            Some(Status::Error(e)) => (BAD, e, false),
            Some(Status::Streaming { width, height, fps, decode_ms }) => {
                let rec = if self.is_recording() { "  ·  REC" } else { "" };
                if self.is_audio_only() {
                    (GOOD, format!("Audio relay live{rec}"), false)
                } else if decode_ms > 0.1 {
                    (GOOD, format!("{width}×{height}  ·  {fps:.0} fps  ·  {decode_ms:.1} ms{rec}"), false)
                } else {
                    (GOOD, format!("{width}×{height}  ·  {fps:.0} fps{rec}"), false)
                }
            }
        };
        egui::Frame::default()
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0f32,BORDER))
            .corner_radius(egui::CornerRadius::same(14))
            .inner_margin(egui::Margin::symmetric(12, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    if spin {
                        ui.add(egui::Spinner::new().size(12.0).color(color));
                    } else {
                        status_dot(ui, color);
                    }
                    let text_color = if color == BAD { BAD } else { TEXT };
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(text_color)).truncate());
                });
            });
    }

    // ── Sidebar ───────────────────────────────────────────────────────────

    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui) {
        let frame = egui::Frame::default()
            .fill(BG_SIDEBAR)
            .inner_margin(egui::Margin::symmetric(14, 14))
            .stroke(egui::Stroke::new(1.0f32,BORDER));
        egui::Panel::left("sidebar")
            .frame(frame)
            .resizable(false)
            .exact_size(SIDEBAR_W)
            .show_inside(ui, |ui| {
                // A solid bar keeps its own lane instead of floating over the cards.
                ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    self.sidebar_content(ui);
                });
            });
    }

    fn sidebar_content(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.device_card(ui, &ctx);
        self.mode_card(ui, &ctx);
        // Quality doesn't apply to audio-only (live, or about to start).
        if self.active_mode().unwrap_or(self.effective_mode()) != Mode::Audio {
            self.quality_card(ui);
        }
        self.audio_card(ui);
        self.capture_card(ui);
        if let Some(msg) = &self.capture_msg {
            ui.add(egui::Label::new(RichText::new(msg).size(11.5).color(MUTED)).wrap());
        }
    }

    fn device_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        card(ui, icon::VR_HEADSET, "HEADSET", |ui| {
            let mask = self.streamer_active();
            let label = self.selected_device_label().unwrap_or_else(|| "No headset found".into());
            let mut changed = false;
            ui.horizontal(|ui| {
                let w = ui.available_width() - 32.0 - ui.spacing().item_spacing.x;
                // A truncating combo grows to the available width, so fence it in.
                ui.allocate_ui_with_layout(vec2(w, 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_max_width(w);
                custom_combobox("device")
                    .selected_text(RichText::new(&label).size(13.0))
                    .truncate()
                    .width(w)
                    .show_ui(ui, |ui| {
                        let online: Vec<_> = self.devices.iter().filter(|d| d.state == "device").cloned().collect();
                        if online.is_empty() {
                            ui.label(RichText::new("Nothing connected").color(MUTED));
                        }
                        for d in online {
                            let on = self.selected_serial.as_deref() == Some(&d.serial);
                            if ui.selectable_label(on, d.label_masked(mask)).clicked() && !on {
                                self.selected_serial = Some(d.serial.clone());
                                changed = true;
                            }
                        }
                    });
                });
                if ui
                    .add_sized([32.0, 28.0], egui::Button::new(icon::REFRESH))
                    .on_hover_text("Look for headsets again")
                    .clicked()
                {
                    self.refresh_devices();
                }
            });
            if changed {
                self.request_display_fetch();
            }

            // Wi-Fi: saved addresses as one-click chips, plus a field to add one.
            ui.add_space(2.0);
            ui.label(RichText::new(format!("{}  Wi-Fi", icon::WIFI)).size(11.5).color(MUTED));
            let mut connect_one = None;
            let mut forget = None;
            for r in &self.remotes {
                let online = self.devices.iter().any(|d| &d.serial == r && d.state == "device");
                let selected = self.selected_serial.as_ref() == Some(r);
                let shown = if mask { "•••.•••.•••.•••".to_string() } else { r.clone() };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let w = ui.available_width() - 28.0 - 4.0;
                    let dot = if online { GOOD } else { MUTED };
                    let text = RichText::new(shown).size(12.5).color(if selected { Color32::WHITE } else { TEXT });
                    let btn = egui::Button::new(text)
                        .fill(if selected { Color32::from_rgb(0x2e, 0x25, 0x4a) } else { BG_SIDEBAR })
                        .stroke(egui::Stroke::new(1.0f32,if selected { ACCENT } else { BORDER }))
                        .corner_radius(egui::CornerRadius::same(7))
                        .truncate();
                    let resp = ui.add_sized([w, 28.0], btn);
                    // Recolour the leading dot to show whether adb sees it.
                    let dot_pos = resp.rect.left_center() + vec2(14.0, 0.0);
                    ui.painter().circle_filled(dot_pos, 4.0, dot);
                    let hover = if online { "Online — click to use it" } else { "Offline — click to connect" };
                    if resp.on_hover_text(hover).clicked() {
                        connect_one = Some((r.clone(), online));
                    }
                    if ui
                        .add_sized([28.0, 28.0], egui::Button::new(RichText::new(icon::XMARK).size(11.0).color(MUTED)))
                        .on_hover_text("Forget this address")
                        .clicked()
                    {
                        forget = Some(r.clone());
                    }
                });
            }
            if let Some((r, online)) = connect_one {
                if online {
                    if self.selected_serial.as_ref() != Some(&r) {
                        self.selected_serial = Some(r);
                        self.request_display_fetch();
                    }
                } else {
                    self.start_remote_connect(r, ctx.clone());
                }
            }
            if let Some(r) = forget {
                adb::disconnect(&r);
                self.remotes.retain(|x| x != &r);
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                // TextEdit pads its desired width, so leave it some room.
                let w = ui.available_width() - 28.0 - 4.0 - 8.0;
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.remote_input)
                        .hint_text("Add address  192.168.1.x")
                        .desired_width(w)
                        .min_size(vec2(w, 28.0))
                        .vertical_align(egui::Align::Center),
                );
                let entered = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let add = ui.add_sized([28.0, 28.0], egui::Button::new(icon::LINK)).on_hover_text("Connect over Wi-Fi");
                if (add.clicked() || entered) && !self.remote_input.trim().is_empty() {
                    let addr = self.remote_input.trim().to_string();
                    self.remote_input.clear();
                    self.start_remote_connect(addr, ctx.clone());
                }
            });
            if self.connecting {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0).color(ACCENT));
                    ui.label(RichText::new("Connecting over Wi-Fi…").size(12.0).color(ACCENT));
                });
            }
        });
    }

    fn mode_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let quest = self.selected_is_quest();
        card(ui, icon::PLAY, "MODE", |ui| {
            if quest {
                let before = self.mode;
                segmented(
                    ui,
                    &mut self.mode,
                    &[
                        (Mode::Flat, icon::DISPLAY, "Flat"),
                        (Mode::Panel, icon::VR_HEADSET, "Panel"),
                        (Mode::Audio, icon::HEADPHONES, "Audio"),
                    ],
                );
                let blurb = match self.mode {
                    Mode::Flat => "The 2D view you'd see on a monitor. Best for streaming and recording.",
                    Mode::Panel => "Raw headset display with lens correction and crop.",
                    Mode::Audio => "Sound only: use this PC as the headset's speakers.",
                };
                ui.add(egui::Label::new(RichText::new(blurb).size(11.5).color(MUTED)).wrap());
                // Switching while live restarts in the new mode straight away.
                if self.mode != before && self.active_mode().is_some_and(|m| m != self.mode) {
                    self.start_session(ctx);
                }
            } else {
                ui.label(RichText::new("Screen mirror").size(13.0).color(TEXT));
            }

            ui.add_space(2.0);
            let w = ui.available_width();
            let live = self.flat.is_some() || self.stream.is_some();
            if !live {
                let enabled = self.selected_serial.is_some();
                let label = match self.effective_mode() {
                    Mode::Audio => "Start audio relay",
                    _ => "Connect",
                };
                let resp = ui.add_enabled_ui(enabled, |ui| big_button(ui, [w, 42.0], ACCENT, icon::PLAY, label)).inner;
                if resp.clicked() {
                    self.start_session(ctx);
                }
            } else {
                if big_button(ui, [w, 42.0], Color32::from_rgb(0xdc, 0x26, 0x26), icon::STOP, "Disconnect").clicked() {
                    self.disconnect();
                }
                if !self.active_config_matches() {
                    if big_button(ui, [w, 34.0], Color32::from_rgb(0x3b, 0x82, 0xf6), icon::REFRESH, "Apply changes").clicked() {
                        self.start_session(ctx);
                    }
                }
            }
        });
    }

    fn quality_card(&mut self, ui: &mut egui::Ui) {
        let panel = self.effective_mode() == Mode::Panel;
        card(ui, icon::BITRATE, "QUALITY", |ui| {
            let current = self.quality();
            let w = ((ui.available_width() - 4.0) / 2.0).floor();
            let mut pick = None;
            for row in [
                [(Quality::LowLatency, icon::BOLT, "Low latency"), (Quality::Balanced, icon::SLIDERS, "Balanced")],
                [(Quality::High, icon::GEM, "High quality"), (Quality::Custom, icon::GEAR, "Custom")],
            ] {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (q, ic, label) in row {
                        if choice_button(ui, [w, 32.0], current == q, ic, label).clicked() {
                            pick = Some(q);
                        }
                    }
                });
            }
            match pick {
                Some(Quality::LowLatency) => self.use_preset(PRESET_LOWLAT),
                Some(Quality::Balanced) => self.use_preset(PRESET_BALANCED),
                Some(Quality::High) => self.use_preset(PRESET_HIQUAL),
                Some(Quality::Custom) => self.custom_quality = true,
                None => {}
            }

            if self.quality() != Quality::Custom {
                let s = &self.settings;
                let size = match s.max_size {
                    0 if panel => "Full panel".to_string(),
                    v if !panel && v < 640 => "1920 px".to_string(),
                    v => format!("{v} px"),
                };
                let fps = match s.max_fps {
                    0 if panel => "max fps".to_string(),
                    0 => "72 fps".to_string(),
                    v => format!("{v} fps"),
                };
                let mbps = if s.bitrate_mbps == 0 { "auto bitrate".to_string() } else { format!("{} Mbps", s.bitrate_mbps) };
                ui.label(RichText::new(format!("{size}  ·  {fps}  ·  {mbps}")).size(11.5).color(MUTED));
                return;
            }

            // The flat view has no "full panel" or "max fps": it uses 1920 px / 72 fps.
            knob_row(ui, "Resolution", |ui, w| {
                let label = match self.settings.max_size {
                    0 if panel => "Full panel".to_string(),
                    v if !panel && v < 640 => "1920 px".to_string(),
                    v => format!("{v} px"),
                };
                custom_combobox("maxsize").selected_text(label).width(w).show_ui(ui, |ui| {
                    if panel {
                        ui.selectable_value(&mut self.settings.max_size, 0, "Full panel");
                    }
                    for v in [1280u32, 1440, 1600, 1920, 2560] {
                        ui.selectable_value(&mut self.settings.max_size, v, format!("{v} px"));
                    }
                });
            });
            knob_row(ui, "Frame rate", |ui, w| {
                let label = match self.settings.max_fps {
                    0 if panel => "Max".to_string(),
                    0 => "72 fps".to_string(),
                    v => format!("{v} fps"),
                };
                custom_combobox("fps").selected_text(label).width(w).show_ui(ui, |ui| {
                    if panel {
                        ui.selectable_value(&mut self.settings.max_fps, 0, "Max");
                    }
                    for v in [30u32, 60, 72, 90, 120] {
                        ui.selectable_value(&mut self.settings.max_fps, v, format!("{v} fps"));
                    }
                });
            });
            let auto_mbps = self.auto_bitrate_estimate() / 1_000_000;
            knob_row(ui, "Bitrate", |ui, w| {
                let label = if self.settings.bitrate_mbps == 0 {
                    format!("Auto (~{auto_mbps} Mbps)")
                } else {
                    format!("{} Mbps", self.settings.bitrate_mbps)
                };
                custom_combobox("bitrate").selected_text(label).width(w).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.settings.bitrate_mbps, 0, format!("Auto (~{auto_mbps} Mbps)"));
                    for v in [8u32, 12, 16, 20, 24, 30, 40, 50] {
                        ui.selectable_value(&mut self.settings.bitrate_mbps, v, format!("{v} Mbps"));
                    }
                });
            });
            if panel {
                knob_row(ui, "Display", |ui, w| {
                    let label = self
                        .displays
                        .iter()
                        .find(|d| d.id == self.settings.display_id)
                        .map(|d| format!("{} × {}", d.width, d.height))
                        .unwrap_or_else(|| format!("Display {}", self.settings.display_id));
                    custom_combobox("display").selected_text(label).width(w).show_ui(ui, |ui| {
                        if self.displays.is_empty() {
                            ui.label("(asking the headset…)");
                        }
                        for d in &self.displays {
                            ui.selectable_value(&mut self.settings.display_id, d.id, format!("{} × {}", d.width, d.height));
                        }
                    });
                });
            }
        });
    }

    fn use_preset(&mut self, (size, fps, mbps): (u32, u32, u32)) {
        self.custom_quality = false;
        self.apply_quality_preset(size, fps, mbps);
    }

    fn audio_card(&mut self, ui: &mut egui::Ui) {
        card(ui, "", "", |ui| {
            ui.horizontal(|ui| {
                card_title(ui, icon::AUDIO, "AUDIO");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    toggle_switch(ui, &mut self.settings.audio);
                    ui.label(RichText::new("Play on this PC").size(12.0).color(TEXT));
                });
            });
            let w = ui.available_width();
            let label = if self.settings.audio_output_device.is_empty() {
                "System default output".to_string()
            } else {
                self.settings.audio_output_device.clone()
            };
            custom_combobox("audio_output_device")
                .selected_text(RichText::new(label).size(12.5))
                .truncate()
                .width(w)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.settings.audio_output_device, String::new(), "System default output");
                    for name in crate::audioplay::output_device_names() {
                        ui.selectable_value(&mut self.settings.audio_output_device, name.clone(), name);
                    }
                })
                .response
                .on_hover_text(
                    "Where the headset's sound plays. Pick an output you aren't listening to \
                     (say, a monitor's HDMI audio) and Discord or OBS app capture still hear it \
                     while your headphones stay quiet. Takes effect on the next connect.",
                );
            if self.show_wave && (self.flat.is_some() || self.stream.is_some()) && !self.is_audio_only() {
                draw_waveform(ui, !self.settings.audio, vec2(w, 40.0));
            }
        });
    }

    fn capture_card(&mut self, ui: &mut egui::Ui) {
        let video = self.has_video_session();
        card(ui, icon::CAMERA, "CAPTURE & OUTPUT", |ui| {
            let w = ((ui.available_width() - 6.0) / 2.0).floor();
            if video {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let shot = ui.add_enabled_ui(self.last_frame.is_some(), |ui| {
                        soft_button(ui, [w, 32.0], icon::CAMERA, "Screenshot", TEXT)
                    });
                    if shot.inner.clicked() {
                        self.take_screenshot();
                    }
                    let (ic, label, color) = if self.is_recording() {
                        (icon::STOP, "Stop", Color32::from_rgb(0xff, 0x6b, 0x6b))
                    } else {
                        (icon::VIDEO, "Record", Color32::from_rgb(0xff, 0xc4, 0x4c))
                    };
                    if soft_button(ui, [w, 32.0], ic, label, color).clicked() {
                        self.toggle_recording();
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if choice_button(ui, [w, 32.0], self.spout_enabled, icon::STREAMER, "OBS Spout")
                        .on_hover_text("Send the video to OBS as a Spout2 source")
                        .clicked()
                    {
                        self.spout_enabled = !self.spout_enabled;
                        if !self.spout_enabled {
                            self.spout = None;
                        }
                        self.spout_error = None;
                    }
                    if choice_button(ui, [w, 32.0], self.vcam_enabled, icon::VIDEO, "Virtual cam")
                        .on_hover_text("Show the video as a webcam other apps can pick")
                        .clicked()
                    {
                        self.vcam_enabled = !self.vcam_enabled;
                        if !self.vcam_enabled {
                            self.vcam = None;
                        }
                        self.vcam_error = None;
                    }
                });
                for err in [&self.spout_error, &self.vcam_error].into_iter().flatten() {
                    ui.add(egui::Label::new(RichText::new(err).size(11.0).color(BAD)).wrap());
                }
            } else if self.is_audio_only() && self.is_recording() {
                if soft_button(ui, [ui.available_width(), 32.0], icon::STOP, "Stop recording", BAD).clicked() {
                    self.toggle_recording();
                }
            } else {
                ui.label(RichText::new("Screenshots, recording and OBS outputs appear once video is live.").size(11.5).color(MUTED));
            }
            if soft_button(ui, [ui.available_width(), 30.0], icon::FOLDER, "Open captures folder", TEXT).clicked() {
                if let Err(e) = open_capture_dir() {
                    self.capture_msg = Some(format!("Couldn't open the folder: {e}"));
                }
            }
        });
    }

    // ── Centre stage ──────────────────────────────────────────────────────

    pub(super) fn central(&mut self, ui: &mut egui::Ui) {
        let frame = egui::Frame::default().fill(BG).inner_margin(egui::Margin::ZERO);
        egui::CentralPanel::default().frame(frame).show_inside(ui, |ui| {
            if self.is_audio_only() {
                self.audio_stage(ui);
            } else if self.popped_out && self.has_video_session() {
                self.popped_placeholder(ui);
            } else {
                self.video_surface(ui);
            }
        });
    }

    /// The video with drag-to-pan / scroll-to-zoom, or a waiting or idle
    /// screen when there's no frame yet. Shared by the main window and the
    /// pop-out window.
    fn video_surface(&mut self, ui: &mut egui::Ui) {
        let Some(texture) = self.texture.clone() else {
            if self.flat.is_some() || self.stream.is_some() {
                self.waiting_screen(ui);
            } else {
                self.idle_screen(ui);
            }
            return;
        };

        let area = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(area, Sense::click_and_drag());
        let painter = ui.painter_at(area);

        let tex_w = self.tex_size[0] as f32;
        let tex_h = self.tex_size[1] as f32;
        let crop_aspect = (self.uv.width() * tex_w / (self.uv.height() * tex_h)).max(1e-3);
        let area_aspect = area.width() / area.height().max(1.0);
        let draw_size = if area_aspect > crop_aspect {
            vec2(area.height() * crop_aspect, area.height())
        } else {
            vec2(area.width(), area.width() / crop_aspect)
        };
        let draw_rect = Rect::from_center_size(area.center(), draw_size);

        painter.rect_filled(area, 0.0, Color32::BLACK);
        if self.lens_correct || self.rotation_deg.abs() > 0.01 {
            let (k1, k2) = if self.lens_correct { (self.lens_k1, self.lens_k2) } else { (0.0, 0.0) };
            draw_warped(&painter, texture.id(), draw_rect, self.uv, k1, k2, self.rotation_deg);
        } else {
            painter.image(texture.id(), draw_rect, self.uv, Color32::WHITE);
        }

        if response.double_clicked() {
            let fs = ui.ctx().input(|i| i.viewport().fullscreen).unwrap_or(false);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
        }
        if response.dragged() {
            let d = response.drag_delta();
            let uv_dx = -d.x / draw_size.x * self.uv.width();
            let uv_dy = -d.y / draw_size.y * self.uv.height();
            self.uv = clamp_uv(self.uv.translate(vec2(uv_dx, uv_dy)));
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                if let Some(pos) = response.hover_pos() {
                    let factor = (1.0 - scroll * 0.0015).clamp(0.5, 1.5);
                    let cursor_uv = screen_to_uv(pos, draw_rect, self.uv);
                    self.uv = clamp_uv(scale_about(self.uv, cursor_uv, factor));
                }
            }
        }
    }

    fn centered_block(ui: &mut egui::Ui, content_h: f32, add: impl FnOnce(&mut egui::Ui)) {
        ui.vertical_centered(|ui| {
            let avail = ui.available_height();
            if avail > content_h {
                ui.add_space((avail - content_h) * 0.45);
            }
            add(ui);
        });
    }

    fn idle_screen(&mut self, ui: &mut egui::Ui) {
        let device = self.selected_device_label();
        let mode = self.effective_mode();
        Self::centered_block(ui, 330.0, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(220.0, 120.0), Sense::hover());
            draw_headset_graphic(ui.painter(), rect.center());
            ui.add_space(22.0);
            match &device {
                None => {
                    ui.label(RichText::new("No headset found").size(22.0).strong().color(TEXT));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Plug it in over USB, or add its Wi-Fi address in the sidebar.")
                            .size(14.0)
                            .color(MUTED),
                    );
                }
                Some(name) => {
                    ui.label(RichText::new(format!("{name} is ready")).size(22.0).strong().color(TEXT));
                    ui.add_space(4.0);
                    let hint = match mode {
                        Mode::Flat => "Flat view: the 2D picture you'd see on a monitor.",
                        Mode::Panel => "Panel view: the raw headset display.",
                        Mode::Audio => "Audio relay: this PC plays the headset's sound.",
                    };
                    ui.label(RichText::new(hint).size(14.0).color(MUTED));
                    ui.add_space(20.0);
                    let label = if mode == Mode::Audio { "Start audio relay" } else { "Connect" };
                    if big_button(ui, [200.0, 44.0], ACCENT, icon::PLAY, label).clicked() {
                        let ctx = ui.ctx().clone();
                        self.start_session(&ctx);
                    }
                }
            }
        });
    }

    fn waiting_screen(&mut self, ui: &mut egui::Ui) {
        let status = self.session_status();
        Self::centered_block(ui, 120.0, |ui| match status {
            Some(Status::Error(e)) => {
                ui.label(RichText::new("⚠").size(36.0).color(BAD));
                ui.add_space(6.0);
                ui.label(RichText::new("The stream hit a problem").size(20.0).strong().color(TEXT));
                ui.add(egui::Label::new(RichText::new(e).size(13.0).color(BAD)).wrap());
                ui.label(RichText::new("It retries on its own; Disconnect to stop.").size(12.5).color(MUTED));
            }
            _ => {
                ui.add(egui::Spinner::new().size(36.0).color(ACCENT));
                ui.add_space(14.0);
                ui.label(RichText::new("Waiting for the first frame…").size(20.0).strong().color(TEXT));
                ui.label(RichText::new("Put the headset on or wake it up if this takes long.").size(13.0).color(MUTED));
            }
        });
    }

    fn popped_placeholder(&mut self, ui: &mut egui::Ui) {
        Self::centered_block(ui, 170.0, |ui| {
            ui.label(RichText::new(icon::POP_OUT).size(40.0).color(ACCENT));
            ui.add_space(12.0);
            ui.label(RichText::new("The video is in its own window").size(20.0).strong().color(TEXT));
            ui.label(RichText::new("Double-click it for fullscreen. Close it to bring the video back.").size(13.0).color(MUTED));
            ui.add_space(16.0);
            if big_button(ui, [190.0, 40.0], ACCENT, icon::COMPRESS, "Bring it back").clicked() {
                self.popped_out = false;
            }
        });
    }

    /// Audio-only sessions: a proper relay screen instead of an empty frame.
    fn audio_stage(&mut self, ui: &mut egui::Ui) {
        let device = self.selected_device_label().unwrap_or_else(|| "Headset".into());
        let output = if self.settings.audio_output_device.is_empty() {
            "the default output".to_string()
        } else {
            self.settings.audio_output_device.clone()
        };
        let muted = !self.settings.audio;
        let status = self.session_status();
        Self::centered_block(ui, 380.0, |ui| {
            ui.label(RichText::new(icon::HEADPHONES).size(52.0).color(if muted { MUTED } else { ACCENT }));
            ui.add_space(10.0);
            ui.label(RichText::new("Audio relay").size(24.0).strong().color(TEXT));
            ui.label(RichText::new(format!("{device}  →  {output}")).size(13.5).color(MUTED));
            ui.add_space(18.0);

            let w = (ui.available_width() - 80.0).clamp(240.0, 760.0);
            draw_waveform(ui, muted, vec2(w, 150.0));
            ui.add_space(10.0);

            match status {
                Some(Status::Streaming { .. }) => {
                    let (underruns, trims, queued) = crate::audioplay::health();
                    ui.label(
                        RichText::new(format!("{queued} ms buffered  ·  {underruns} dropouts  ·  {trims} catch-ups"))
                            .size(12.5)
                            .color(MUTED),
                    );
                }
                Some(Status::Error(e)) => {
                    ui.label(RichText::new(e).size(12.5).color(BAD));
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0).color(ACCENT));
                        ui.label(RichText::new("Starting…").size(12.5).color(ACCENT));
                    });
                }
            }
            if muted {
                ui.label(RichText::new("Muted on this PC. Recording still gets the sound.").size(12.5).color(WARN));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let bw = 150.0;
                ui.add_space(((ui.available_width() - bw * 2.0 - 8.0) / 2.0).max(0.0));
                let (ic, label) = if muted { (icon::AUDIO, "Unmute") } else { (icon::MUTE, "Mute") };
                if soft_button(ui, [bw, 36.0], ic, label, TEXT).clicked() {
                    self.settings.audio = !self.settings.audio;
                }
                if soft_button(ui, [bw, 36.0], icon::STOP, "Stop", Color32::from_rgb(0xff, 0x6b, 0x6b)).clicked() {
                    self.disconnect();
                }
            });
        });
    }

    // ── Pop-out window ────────────────────────────────────────────────────

    /// The video in a separate OS window while `popped_out` is set. Closing
    /// that window docks the video back into the main one.
    pub(super) fn popout_window(&mut self, ctx: &egui::Context) {
        if !self.popped_out || !self.has_video_session() {
            return;
        }
        let title = match self.selected_device_label() {
            Some(name) => format!("{name} — Quest Streamer"),
            None => "Quest Streamer video".to_string(),
        };
        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([320.0, 180.0]);
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("quest-video"), builder, |ui, _class| {
            let frame = egui::Frame::default().fill(Color32::BLACK).inner_margin(egui::Margin::ZERO);
            egui::CentralPanel::default().frame(frame).show_inside(ui, |ui| self.video_surface(ui));
            let (close, f11, esc, fs) = ui.ctx().input(|i| {
                (
                    i.viewport().close_requested(),
                    i.key_pressed(egui::Key::F11),
                    i.key_pressed(egui::Key::Escape),
                    i.viewport().fullscreen.unwrap_or(false),
                )
            });
            if close {
                self.popped_out = false;
            } else if f11 {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
            } else if fs && esc {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
        });
    }
}
