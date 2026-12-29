//! The launcher window, styled like the in-game FClient hub.

mod gallery;

use crate::config::{self, MC_VERSION, MEMORY_CHOICES, Settings};
use crate::crash_doctor::{self, Report};
use crate::targets::{self, Found, Target};
use crate::{install, system};
use eframe::egui::{
    self, Align, Align2, Color32, FontData, FontFamily, FontId, FontInsert, InsertFontFamily, Layout, Rect, RichText, Sense,
    Stroke, StrokeKind, epaint::RectShape, epaint::text::FontPriority, pos2, vec2,
};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
const LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");
const WORDMARK_PNG: &[u8] = include_bytes!("../assets/wordmark.png");
const BACKGROUND_PNG: &[u8] = include_bytes!("../assets/background.png");
const INTER: &[u8] = include_bytes!("../assets/Inter.ttf");

/// Window size; the background art is 16:9.
pub const WINDOW: [f32; 2] = [880.0, 495.0];

const PANEL: Color32 = Color32::from_rgba_unmultiplied_const(0x0B, 0x0C, 0x1C, 0xDB);
const BORDER: Color32 = Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 0x1E);
const BUTTON_LEFT: Color32 = Color32::from_rgb(0x7A, 0x45, 0xF0);
const BUTTON_RIGHT: Color32 = Color32::from_rgb(0x3A, 0x86, 0xF5);
const ACCENT: Color32 = Color32::from_rgb(0xC9, 0xD4, 0xFF);
const TEXT: Color32 = Color32::from_rgb(0xEE, 0xF2, 0xFA);
const MUTED: Color32 = Color32::from_rgb(0xB6, 0xBD, 0xD5);
const ERROR: Color32 = Color32::from_rgb(0xFF, 0x9A, 0x9A);

#[derive(Clone)]
enum Phase {
    Idle,
    Working(String),
    Ready { message: String, version: Option<String> },
    PickFailed(String),
    Failed(String),
}

type Inspection<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// Only one read-only report can be open at once.
#[derive(Clone)]
enum Check {
    Closed,
    Crash(Inspection<Report>),
    Setup(Inspection<install::setup::Setup>),
}

#[derive(Default)]
struct CrashReview {
    previewing: bool,
    detailed: bool,
    copied: bool,
}

impl CrashReview {
    fn show(&mut self, ui: &mut egui::Ui, report: &Report) {
        ui.label(RichText::new(&report.source).size(13.0).color(ACCENT));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.previewing, false, "Suggested steps");
            ui.selectable_value(&mut self.previewing, true, "Share preview");
        });
        ui.separator();
        if self.previewing {
            if report.has_details() && ui.checkbox(&mut self.detailed, "Include available setup details and redacted log excerpt").changed() {
                self.copied = false;
            }
            let text = report.preview(self.detailed);
            let description = if self.detailed { "Review the full text for private details before copying." }
                else { "Only the diagnosis is included. This is exactly what will be copied." };
            ui.label(RichText::new(description).size(13.0).color(if self.detailed { ERROR } else { MUTED }));
            ui.add_space(3.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().id_salt(("preview", self.detailed)).max_height(170.0).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(&text).size(13.5)).wrap().selectable(true));
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Copy shown text").clicked() {
                    ui.ctx().copy_text(text);
                    self.copied = true;
                }
                if self.copied { ui.label(RichText::new("Copied").color(ACCENT)); }
            });
        } else {
            egui::ScrollArea::vertical().id_salt("advice").max_height(220.0).show(ui, |ui| {
                ui.label(RichText::new(&report.issue).size(17.0));
                ui.label(RichText::new(&report.likely_cause).size(13.5).color(MUTED));
                ui.add_space(5.0);
                for (i, step) in report.advice().iter().enumerate() {
                    ui.label(RichText::new(format!("{}. {step}", i + 1)).size(13.5));
                }
                if !report.details.is_empty() {
                    ui.add_space(4.0);
                    for (key, value) in &report.details {
                        ui.add(egui::Label::new(RichText::new(format!("{}  ·  {value}", key.to_uppercase()))
                            .size(13.0).color(ACCENT)).wrap().selectable(true));
                    }
                }
                if let Some(flag) = report.safe_mode_flag.as_deref() {
                    ui.label(RichText::new("For one test, append this to the profile’s JVM arguments, then remove it.").size(13.0));
                    ui.add(egui::Label::new(RichText::new(flag).monospace().color(ACCENT)).wrap().selectable(true));
                }
                if !report.snippet.is_empty() {
                    ui.collapsing("Redacted log excerpt", |ui| {
                        ui.add(egui::Label::new(RichText::new(&report.snippet).monospace().size(12.0)).wrap().selectable(true));
                    });
                }
            });
        }
    }
}

/// The value is replaced whole, so it is still good after a crash in the thread that held it.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reveal_focus(ui: &egui::Ui) {
    if let Some(id) = ui.memory(|m| m.focused()) && let Some(hit) = ui.ctx().read_response(id)
        && hit.layer_id == ui.layer_id() && hit.gained_focus() {
        hit.scroll_to_me(None);
    }
}

fn report_dialog(ctx: &egui::Context, id: &str, width: f32, draw: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(18).corner_radius(12);
    let room = ctx.content_rect().size() - vec2(52.0, 52.0);
    let modal = egui::Modal::new(egui::Id::unique(id)).frame(frame).show(ctx, |ui| {
        ui.set_width(width.min(room.x).max(64.0));
        // A centered modal starts with a short default height even when the window has room.
        ui.set_max_height(room.y.max(24.0));
        ui.spacing_mut().item_spacing.y = 5.0;
        egui::ScrollArea::both().max_height(room.y.max(24.0)).min_scrolled_height(0.0).show(ui, |ui| {
            ui.set_width(ui.available_width().max(270.0));
            let close = draw(ui);
            reveal_focus(ui);
            close
        }).inner
    });
    modal.inner || modal.should_close()
}

pub struct LauncherApp {
    logo: egui::TextureHandle,
    gallery: gallery::Gallery,
    wordmark: egui::TextureHandle,
    background: egui::TextureHandle,
    button: egui::TextureHandle,
    memory_gb: u32,
    recommended_gb: u32,
    target_unsaved: bool,
    memory_unsaved: bool,
    found: Found,
    target: Target,
    installed: Option<String>,
    /// Where the official profile lives; the memory choice is saved there.
    game: Option<PathBuf>,
    /// The answer of the folder window, which runs on its own thread.
    picked: Arc<Mutex<Picker>>,
    import: ImportCheck,
    phase: Arc<Mutex<Phase>>,
    check: Check,
    review: CrashReview,
}

/// Detect delayed imports for up to a minute. After that only an explicit check reads the disk.
#[derive(Default)]
struct ImportCheck {
    next: Option<std::time::Instant>,
    deadline: Option<std::time::Instant>,
    finished: bool,
}

impl ImportCheck {
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

    fn due(&mut self, now: std::time::Instant) -> bool {
        if self.finished || self.next.is_some_and(|t| t > now) { return false; }
        let deadline = *self.deadline.get_or_insert(now + std::time::Duration::from_secs(60));
        self.finished = now >= deadline;
        self.next = (!self.finished).then_some((now + Self::INTERVAL).min(deadline));
        true
    }
}

fn pending_import(target: &Target, phase: &Phase) -> bool {
    matches!(target, Target::ModrinthNew | Target::PrismNew) && matches!(phase, Phase::Ready { .. })
}

#[derive(Default)]
enum Picker {
    #[default]
    Closed,
    Open,
    Selected(PathBuf),
}

fn action_label(target: &Target, phase: &Phase, installed: bool) -> &'static str {
    if pending_import(target, phase) { return "Check for profile"; }
    if matches!(phase, Phase::Working(_)) { return "Working…"; }
    if matches!(phase, Phase::PickFailed(_)) { return "Choose another folder"; }
    if matches!(phase, Phase::Failed(_)) { return "Try again"; }
    match target {
        Target::Folder { .. } if installed => "Check for updates",
        Target::Folder { .. } => "Install to folder",
        Target::ModrinthNew => "Create Modrinth pack",
        Target::PrismNew => "Create Prism instance",
        _ if installed => "Update & open launcher",
        _ => "Install & open launcher",
    }
}

fn instructions(target: &Target) -> &'static str {
    match target {
        Target::Official if config::CHANNEL.beta => "Minecraft Launcher will close and reopen. Select FClient Beta and click Play.",
        Target::Official => "Minecraft Launcher will close and reopen. Select FClient 1.0 and click Play.",
        Target::ModrinthNew => "Import the new pack in the Modrinth App, then launch FClient there.",
        Target::PrismNew => "Creates a separate instance. Start FClient in Prism Launcher.",
        Target::Prism { .. } => "Updates the selected instance’s mods. Start the game in Prism Launcher.",
        Target::Modrinth { .. } => "Updates the selected profile’s mods. Start the game in the Modrinth App.",
        Target::Folder { .. } => "Only mod files change. Start this Fabric profile in your usual launcher.",
    }
}

fn decode_png(bytes: &[u8]) -> (Vec<u8>, u32, u32) {
    // The pictures are built in and tested; if one still fails, an invisible pixel beats a launcher that won't open.
    let Ok(img) = image::load_from_memory_with_format(bytes, image::ImageFormat::Png) else { return (vec![0; 4], 1, 1) };
    let img = img.to_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

pub fn window_icon() -> egui::IconData {
    let (rgba, width, height) = decode_png(ICON_PNG);
    egui::IconData { rgba, width, height }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

fn texture(ctx: &egui::Context, name: &str, png: &[u8]) -> egui::TextureHandle {
    let (rgba, w, h) = decode_png(png);
    let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
}

/// A 256x1 purple-to-cyan strip, stretched over the Play button.
fn button_gradient(ctx: &egui::Context) -> egui::TextureHandle {
    let rgba: Vec<u8> = (0..256).flat_map(|i| mix(BUTTON_LEFT, BUTTON_RIGHT, i as f32 / 255.0).to_array()).collect();
    let image = egui::ColorImage::from_rgba_unmultiplied([256, 1], &rgba);
    ctx.load_texture("button", image, egui::TextureOptions::LINEAR)
}

impl LauncherApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = &cc.egui_ctx;
        ctx.add_font(FontInsert::new(
            "Inter",
            FontData::from_static(INTER),
            vec![InsertFontFamily { family: FontFamily::Proportional, priority: FontPriority::Highest }],
        ));
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(TEXT);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x1E, 0x1A, 0x36);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2B, 0x25, 0x4C);
        visuals.widgets.open.weak_bg_fill = Color32::from_rgb(0x2B, 0x25, 0x4C);
        visuals.selection.bg_fill = BUTTON_LEFT.gamma_multiply(0.7);
        visuals.window_fill = Color32::from_rgb(0x15, 0x12, 0x28);
        ctx.set_visuals(visuals);
        // Scroll bars stay visible, so it is clear when a list goes on.
        ctx.all_styles_mut(|style| style.spacing.scroll = egui::style::ScrollStyle::solid());

        let game = system::game_dir();
        let recommended_gb = config::default_memory_gb(system::total_ram_bytes());
        let memory_gb = game.as_ref().map_or(recommended_gb, |dir| Settings::load(dir, recommended_gb).memory_gb);
        let found = targets::detect();
        let saved = targets::state_dir().map(|dir| targets::load_choice(&dir)).unwrap_or_default();
        let target = found.settle(saved);
        LauncherApp {
            logo: texture(ctx, "logo", LOGO_PNG),
            gallery: gallery::Gallery::default(),
            wordmark: texture(ctx, "wordmark", WORDMARK_PNG),
            background: texture(ctx, "background", BACKGROUND_PNG),
            button: button_gradient(ctx),
            memory_gb,
            recommended_gb,
            target_unsaved: false,
            memory_unsaved: false,
            installed: found.mods(&target).and_then(|mods| install::describe_installed(&mods)),
            found,
            target,
            game,
            picked: Arc::new(Mutex::new(Picker::Closed)),
            import: ImportCheck::default(),
            phase: Arc::new(Mutex::new(Phase::Idle)),
            check: Check::Closed,
            review: CrashReview::default(),
        }
    }

    fn check_last_crash(&mut self, ctx: &egui::Context) {
        let result = Arc::new(Mutex::new(None));
        let ctx = ctx.clone();
        let game = self.found.game(&self.target);
        // Other launchers' folders only get the mods, so the checker stays with the launcher's own files.
        let own = if self.target == Target::Official { game.clone() } else { targets::state_dir() };
        self.review = CrashReview::default();
        self.check = Check::Crash(Arc::clone(&result));
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| match (&game, &own) {
                (Some(game), Some(own)) => crash_doctor::check(game, own, &system::java_runtimes()),
                _ => Err("Set up this profile and start the game once, then try again.".into()),
            }));
            *lock(&result) = Some(outcome.unwrap_or_else(|_| Err("Something went wrong. Please try again.".into())));
            ctx.request_repaint();
        });
    }

    fn check_setup(&mut self, ctx: &egui::Context) {
        let target = self.target.clone();
        let memory = self.memory_gb;
        let result = Arc::new(Mutex::new(None));
        self.check = Check::Setup(Arc::clone(&result));
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| install::setup::inspect(target, memory)));
            // Closing the window drops its receiver. A slow folder cannot overwrite a later report.
            *lock(&result) = Some(outcome.map_err(|_| "Could not read the setup. Check the folder and try again.".to_string()));
            ctx.request_repaint();
        });
    }

    fn check_window(&mut self, ctx: &egui::Context) {
        let check = self.check.clone();
        if matches!(check, Check::Closed) { return; }
        if let Check::Setup(result) = &check {
            let snapshot = lock(result).clone();
            let close = report_dialog(ctx, "check_setup", 466.0, |ui| {
                ui.label(RichText::new("Check setup").size(21.0).strong());
                ui.add_space(6.0);
                match &snapshot {
                    None => { ui.horizontal(|ui| { ui.spinner(); ui.label("Checking this profile…"); }); }
                    Some(Err(message)) => { ui.label(RichText::new(message).color(ERROR)); }
                    Some(Ok(info)) => {
                        ui.add(egui::Label::new(RichText::new(&info.destination).size(15.0).color(ACCENT))
                            .truncate()).on_hover_text(&info.destination);
                        ui.label(RichText::new(info.scope).size(13.5).color(MUTED));
                        ui.add_space(6.0);
                        ui.separator();
                        for (name, value) in install::setup::LABELS.iter().zip(&info.versions) {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(*name).size(13.5));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(value).size(13.5).color(ACCENT))
                                        .truncate()).on_hover_text(value);
                                });
                            });
                        }
                        ui.separator();
                        ui.add_space(4.0);
                        if info.problems.is_empty() && info.advice.is_empty() {
                            ui.label(RichText::new("No known blockers found in the local checks.").size(14.0).color(ACCENT));
                        } else {
                            egui::ScrollArea::vertical().id_salt("setup_findings").max_height(112.0).show(ui, |ui| {
                                for message in &info.problems {
                                    ui.label(RichText::new(message).size(13.5).color(ERROR));
                                }
                                if !info.advice.is_empty() {
                                    ui.label(RichText::new("Files to review").size(13.5).strong());
                                    for message in &info.advice {
                                        ui.add(egui::Label::new(RichText::new(message).size(13.5)).wrap().selectable(true));
                                    }
                                }
                            });
                        }
                        ui.label(RichText::new("This check reads local files only. Downloads start when you install.").size(12.5).color(MUTED));
                    }
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if let Some(Ok(info)) = &snapshot {
                        if let Some(mods) = &info.mods
                            && ui.link(RichText::new("Open mods folder").color(ACCENT)).clicked() { system::open_folder(mods); }
                        if let Some(backups) = &info.backups
                            && ui.link(RichText::new("Open mod backups").color(ACCENT)).clicked() { system::open_folder(backups); }
                    }
                    if snapshot.is_some() && ui.button("Check again").clicked() { self.check_setup(ctx); }
                    ui.button("Close").clicked()
                }).inner
            });
            if close { self.check = Check::Closed; }
            return;
        }
        let Check::Crash(result) = check else { return };
        let snapshot = lock(&result).clone();
        let close = report_dialog(ctx, "crash_review", 500.0, |ui| {
            ui.label(RichText::new("Last session").size(21.0).strong());
            match &snapshot {
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(ACCENT));
                        ui.label(RichText::new("Reading the last log…").size(13.5).color(MUTED));
                    });
                }
                Some(Err(message)) => {
                    ui.label(RichText::new(message).size(13.5).color(ERROR));
                }
                Some(Ok(report)) => self.review.show(ui, report),
            }
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Checked on this computer. Nothing is sent.").size(12.5).color(MUTED));
                ui.button("Close").clicked()
            }).inner
        });
        if close { self.check = Check::Closed; }
    }

    fn start(&self, ctx: &egui::Context) {
        let phase = Arc::clone(&self.phase);
        let ctx = ctx.clone();
        let memory_gb = self.memory_gb;
        let target = self.target.clone();
        *lock(&phase) = Phase::Working("Starting…".into());
        std::thread::spawn(move || {
            let report = |msg: String| {
                *lock(&phase) = Phase::Working(msg);
                ctx.request_repaint();
            };
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| install::run(&target, memory_gb, &report)));
            let next = match outcome {
                Ok(Ok(done)) => {
                    let mut message = done.next_step;
                    if done.handoff == install::Handoff::Failed {
                        if let Some(folder) = done.pack_folder {
                            system::open_folder(&folder);
                            message.insert_str(0, "Import the pack from the folder that opens. ");
                        } else {
                            message.insert_str(0, "Open the launcher manually. ");
                        }
                    }
                    if let Some(note) = done.note {
                        message.push('\n');
                        message.push_str(&note);
                    }
                    Phase::Ready { message, version: done.version }
                }
                Ok(Err(e)) => Phase::Failed(e),
                Err(_) => Phase::Failed("Something went wrong. Please try again.".into()),
            };
            *lock(&phase) = next;
            ctx.request_repaint();
        });
    }

    fn choose(&mut self, target: Target) {
        self.import = ImportCheck::default();
        self.target = target;
        self.installed = self.found.mods(&self.target).and_then(|mods| install::describe_installed(&mods));
        *lock(&self.phase) = Phase::Idle;
        self.remember_target();
    }

    fn remember_target(&mut self) {
        self.target_unsaved = targets::state_dir().is_none_or(|dir| targets::save_choice(&dir, &self.target).is_err());
    }

    fn remember_memory(&mut self) {
        // Don't create an incomplete Minecraft installation just to store a preference.
        let game = self.game.as_ref().filter(|dir| dir.parent().is_some_and(|mc| mc.is_dir()));
        self.memory_unsaved = game.is_none_or(|dir| Settings { memory_gb: self.memory_gb }.save(dir).is_err());
    }

    fn browse(&self, ctx: &egui::Context) {
        let picked = Arc::clone(&self.picked);
        *lock(&picked) = Picker::Open;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let folder = std::panic::catch_unwind(|| rfd::FileDialog::new()
                .set_title("Pick the mods folder of a Minecraft 26.3 Fabric profile").pick_folder());
            *lock(&picked) = folder.ok().flatten().map_or(Picker::Closed, Picker::Selected);
            ctx.request_repaint();
        });
    }

    fn target_picker(&mut self, ui: &mut egui::Ui) {
        let mut next = None;
        let mut browse = false;
        let heading = |ui: &mut egui::Ui, text: &str| {
            ui.add_space(4.0);
            ui.label(RichText::new(text).size(11.5).color(ACCENT));
        };
        let option = |ui: &mut egui::Ui, next: &mut Option<Target>, target: Target, label: String| {
            let button = egui::Button::selectable(self.target == target, RichText::new(&label).size(13.5)).truncate();
            let response = ui.add(button).on_hover_text(label);
            if response.gained_focus() { response.scroll_to_me(None); }
            if response.clicked() { *next = Some(target); }
        };
        let closed = |ui: &mut egui::Ui, name: &str, why: &str| {
            let text = format!("{name}  ·  {why}");
            ui.add_enabled(false, egui::Button::selectable(false, RichText::new(&text).size(13.0)).truncate())
                .on_disabled_hover_text(text);
        };
        let selected = self.found.label(&self.target);
        let response = egui::ComboBox::from_id_salt("target")
            .selected_text(RichText::new(&selected).size(14.0))
            .width(228.0)
            .height((ui.ctx().content_rect().height() - 48.0).clamp(64.0, 285.0))
            .truncate()
            .show_ui(ui, |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 48.0).clamp(100.0, 284.0));
                option(ui, &mut next, Target::Official, "Minecraft Launcher (recommended)".into());
                type Make = fn(String) -> Target;
                let apps: [(&str, &Option<targets::App>, Target, Make); 2] = [
                    ("Modrinth App", &self.found.modrinth, Target::ModrinthNew, |profile| Target::Modrinth { profile }),
                    ("Prism Launcher", &self.found.prism, Target::PrismNew, |instance| Target::Prism { instance }),
                ];
                for (name, app, new, make) in apps {
                    heading(ui, name);
                    let Some(app) = app else { closed(ui, name, "not found"); continue };
                    if !self.found.has_ours(app) {
                        option(ui, &mut next, new, format!("New profile \"{}\"", config::CHANNEL.new_profile));
                    }
                    for profile in &app.profiles {
                        match &profile.blocked {
                            None => option(ui, &mut next, make(profile.id.clone()), profile.name.clone()),
                            Some(why) => closed(ui, &profile.name, why),
                        }
                    }
                }
                if !config::CHANNEL.beta {
                    heading(ui, "Other");
                    if let Target::Folder { .. } = &self.target {
                        option(ui, &mut next, self.target.clone(), self.found.label(&self.target));
                    }
                    browse = ui.selectable_label(false, RichText::new("Browse for a mods folder…").size(13.5)).clicked();
                }
                heading(ui, "Not recommended");
                for (name, why) in targets::UNSUPPORTED {
                    closed(ui, name, why);
                }
            }).response.on_hover_text(selected);
        if response.clicked() {
            // The list may have changed since the window opened.
            self.refresh_target();
        }
        if browse { self.browse(ui.ctx()); }
        if let Some(target) = next { self.choose(target); }
    }
}

const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

fn play_button(ui: &mut egui::Ui, gradient: &egui::TextureHandle, label: &str, working: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), if working { Sense::hover() } else { Sense::click() });
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !working, label));
    let hover = ui.ctx().animate_bool(response.id, response.hovered() && !working);
    let tint = if working { Color32::from_gray(120) } else { Color32::WHITE };
    let painter = ui.painter();
    painter.add(RectShape::filled(rect, 10.0, tint).with_texture(gradient.id(), FULL_UV));
    painter.rect(rect, 10.0, Color32::from_white_alpha((34.0 * hover) as u8), Stroke::new(1.0, Color32::from_white_alpha(0x46)), StrokeKind::Inside);
    if response.has_focus() { painter.rect_stroke(rect.expand(3.0), 12.0, Stroke::new(1.5, TEXT), StrokeKind::Outside); }
    painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(17.5), Color32::WHITE);
    if working { response } else { response.on_hover_cursor(egui::CursorIcon::PointingHand) }
}

impl LauncherApp {
    /// Reconcile imported profiles without changing the selected destination if it disappeared.
    fn refresh_target(&mut self) {
        self.found = targets::detect();
        let settled = self.found.settle(self.target.clone());
        if matches!(self.target, Target::PrismNew | Target::ModrinthNew)
            && matches!(settled, Target::Prism { .. } | Target::Modrinth { .. }) {
            let version = self.found.mods(&settled).and_then(|mods| install::describe_installed(&mods));
            let mut phase = lock(&self.phase);
            if let Phase::Ready { message, .. } = &*phase {
                // Modrinth may create the directory long before the imported JAR arrives.
                if version.is_none() { return; }
                let app = if matches!(settled, Target::Prism { .. }) { "Prism Launcher" } else { "the Modrinth App" };
                let note = message.find('\n').map_or("", |start| &message[start..]);
                *phase = Phase::Ready {
                    message: format!("Ready! Start \"{}\" in {app}.{note}", config::CHANNEL.new_profile),
                    version: version.clone(),
                };
            }
            drop(phase);
            self.target = settled;
            self.import = ImportCheck::default();
            self.installed = version;
            self.remember_target();
            return;
        }
        self.installed = self.found.mods(&self.target).and_then(|mods| install::describe_installed(&mods));
    }

    fn memory(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Memory").size(14.0).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !matches!(self.target, Target::Official | Target::PrismNew) {
                    ui.label(RichText::new("Set in your launcher").size(13.0).color(MUTED));
                    return;
                }
                let before = self.memory_gb;
                egui::ComboBox::from_id_salt("memory")
                    .selected_text(RichText::new(format!("{} GB", self.memory_gb)).size(14.0))
                    .width(78.0)
                    .show_ui(ui, |ui| {
                        for gb in MEMORY_CHOICES {
                            ui.selectable_value(&mut self.memory_gb, gb, format!("{gb} GB"));
                        }
                    });
                let auto = self.recommended_gb;
                if self.memory_gb != auto {
                    if ui.link(RichText::new(format!("Use {auto} GB")).color(ACCENT).size(12.5))
                        .on_hover_text("Recommended for this PC").clicked() { self.memory_gb = auto; }
                } else {
                    ui.label(RichText::new("Recommended").size(12.5).color(MUTED));
                }
                if before != self.memory_gb && self.target == Target::Official {
                    self.remember_memory();
                }
            });
        });
    }

    fn status(&self, ui: &mut egui::Ui, phase: &Phase) {
        let (msg, tint) = match phase {
            Phase::Idle => (instructions(&self.target), MUTED),
            Phase::Ready { .. } if pending_import(&self.target, phase) && self.import.finished =>
                ("Profile not found yet. Finish setup in the other launcher, then check again. To start over, reselect the destination.", MUTED),
            Phase::Ready { message, .. } if pending_import(&self.target, phase) => (message.as_str(), MUTED),
            Phase::Ready { message, .. } => (message.as_str(), Color32::from_rgb(146, 235, 206)),
            Phase::Working(msg) => (msg.as_str(), ACCENT),
            Phase::Failed(msg) | Phase::PickFailed(msg) => (msg.as_str(), ERROR),
        };
        let error = matches!(phase, Phase::Failed(_));
        // Even when the outer panel scrolls, reserve room for the status inside it.
        let height = if error { 51.0 } else { 84.0 };
        egui::ScrollArea::vertical().id_salt(("status", std::mem::discriminant(phase)))
            .min_scrolled_height(height).max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    if matches!(phase, Phase::Working(_)) {
                        ui.add(egui::Spinner::new().size(14.0).color(ACCENT));
                    }
                    ui.add(egui::Label::new(RichText::new(msg).size(13.5).color(tint)).wrap().selectable(true));
                });
            });
        if error && ui.link("Copy error").clicked() { ui.ctx().copy_text(msg.to_owned()); }
        if self.target_unsaved {
            ui.label(RichText::new("Couldn’t save this destination. Select it again next time.").size(13.0).color(ERROR));
        }
        if self.memory_unsaved && self.target == Target::Official {
            ui.label(RichText::new("Couldn’t save the memory setting. Check it next time.").size(13.0).color(ERROR));
        }
    }
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

impl LauncherApp {
    fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let phase = lock(&self.phase).clone();
        if let Phase::Ready { version, .. } = &phase {
            let new = matches!(self.target, Target::PrismNew | Target::ModrinthNew);
            if !new { self.installed.clone_from(version); }
            // The Modrinth app imports asynchronously. Never show a staged pack as installed.
            if new {
                if self.import.due(std::time::Instant::now()) { self.refresh_target(); }
                if let Some(next) = self.import.next {
                    ctx.request_repaint_after(next.saturating_duration_since(std::time::Instant::now()));
                }
            }
        }
        let picked = {
            let mut state = lock(&self.picked);
            if matches!(*state, Picker::Selected(_)) { std::mem::take(&mut *state) } else { Picker::Closed }
        };
        if let Picker::Selected(folder) = picked {
            match targets::picked_folder(&folder) {
                Ok(mods) => self.choose(Target::Folder { mods }),
                Err(message) => *lock(&self.phase) = Phase::PickFailed(message),
            }
        }

        ui.painter().image(self.background.id(), full, FULL_UV, Color32::WHITE);
        // Keyboard zoom shrinks the logical viewport even in a fixed-size native window.
        let stacked = full.width() < 720.0 || full.height() < 360.0;
        let mut panel = full;
        if !stacked {
            let split = full.left() + full.width() * 0.52;
            self.gallery.draw(ui, Rect::from_min_max(full.min, pos2(split, full.bottom())), &self.logo, &self.wordmark);
            panel.min.x = split;
            ui.painter().vline(split, full.y_range(), Stroke::new(1.0, BORDER));
        }
        ui.painter().rect_filled(panel, 0.0, PANEL);
        ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| {
            egui::ScrollArea::both().id_salt("launcher").content_margin(0).auto_shrink([false, false]).show(ui, |ui| {
                let margin = if panel.width() >= 400.0 { 32 } else { 12 };
                let padding = egui::Margin { left: margin, right: margin, top: if stacked { 12 } else { 27 }, bottom: 12 };
                egui::Frame::NONE.inner_margin(padding).show(ui, |ui| {
                    ui.set_width(ui.available_width().max(300.0));
                    self.profile_panel(ui);
                });
                if stacked {
                    let (preview, _) = ui.allocate_exact_size(vec2(ui.available_width().max(352.0), 300.0), Sense::hover());
                    self.gallery.draw(ui, preview, &self.logo, &self.wordmark);
                }
                reveal_focus(ui);
            });
        });
        self.check_window(&ctx);
    }

    fn busy(&self) -> bool {
        !matches!(self.check, Check::Closed) || !matches!(*lock(&self.picked), Picker::Closed)
            || matches!(*lock(&self.phase), Phase::Working(_))
    }

    fn profile_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let phase = lock(&self.phase).clone();
        let busy = self.busy();
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 28.0;
            ui.label(RichText::new(format!("Minecraft {MC_VERSION}   /   Fabric {}", config::LOADER_VERSION)).size(13.0).color(ACCENT));
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Game profile").size(26.0).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(!busy && !pending_import(&self.target, &phase),
                        egui::Link::new(RichText::new("Check setup").size(13.0).color(ACCENT)))
                        .on_disabled_hover_text(if busy { "Finish the current task first." } else { "Finish importing this profile first." })
                        .on_hover_text("Check this destination without changing files or closing a launcher.").clicked() {
                        self.check_setup(&ctx);
                    }
                });
            });
            let version = match &self.installed {
                _ if pending_import(&self.target, &phase) => "Waiting for the new profile".to_owned(),
                Some(v) => format!("FClient {v} installed"),
                None => "FClient is not installed here".to_owned(),
            };
            ui.add(egui::Label::new(RichText::new(&version).size(13.5).color(MUTED)).truncate()).on_hover_text(version);
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(9.0);
            ui.add_enabled_ui(!busy && !self.busy(), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Install to").size(14.0).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.target_picker(ui));
                });
                ui.add_space(7.0);
                self.memory(ui);
            });
            ui.add_space(13.0);
            ui.label(RichText::new("Checks Fabric API and Sodium. Replaced mods go to the fclient-backup folder.").size(12.5).color(MUTED));
            ui.add_space(10.0);
            let phase = lock(&self.phase).clone();
            let label = action_label(&self.target, &phase, self.installed.is_some());
            // A picker or report can open in the same frame.
            let blocked = busy || self.busy();
            if play_button(ui, &self.button, label, blocked).clicked() && !blocked {
                if matches!(phase, Phase::PickFailed(_)) { self.browse(&ctx); }
                else if pending_import(&self.target, &phase) { self.refresh_target(); }
                else { self.start(&ctx); }
            }
            ui.add_space(9.0);
            self.status(ui, &phase);
        });

        // Keep the footer near the bottom, but always below errors and preference warnings.
        ui.add_space((ui.available_height() - 57.0).max(10.0));
        ui.scope(|ui| {
            ui.separator();
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                let game = self.found.game(&self.target);
                let exists = game.as_ref().is_some_and(|path| path.is_dir());
                let folder = ui.add_enabled(exists, egui::Link::new(RichText::new("Game folder").size(13.0).color(ACCENT)))
                    .on_disabled_hover_text("Available once the profile exists");
                if let Some(game) = game && folder.on_hover_text(game.display().to_string()).clicked() {
                    system::open_folder(&game);
                }
                ui.add_space(7.0);
                if ui.add_enabled(exists && !busy && !self.busy(), egui::Link::new(RichText::new("Check last crash").size(13.0).color(ACCENT)))
                    .on_disabled_hover_text("Available for an existing profile when setup is idle").clicked() {
                    self.check_last_crash(&ctx);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).size(12.0).color(MUTED));
                });
            });
        });
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(ctx: &egui::Context) -> LauncherApp {
        let pixel = texture(ctx, "fixture", b"");
        LauncherApp {
            logo: pixel.clone(), gallery: gallery::Gallery::default(), wordmark: pixel.clone(),
            background: pixel.clone(), button: pixel, memory_gb: 6, recommended_gb: 6,
            target_unsaved: false, memory_unsaved: false, found: Found::default(),
            target: Target::PrismNew, installed: None, game: None,
            picked: Arc::new(Mutex::new(Picker::Closed)), import: ImportCheck::default(),
            phase: Arc::new(Mutex::new(Phase::Idle)), check: Check::Closed, review: CrashReview::default(),
        }
    }

    #[test]
    fn setup_report_uses_available_height_before_scrolling() {
        let ctx = egui::Context::default();
        let size = vec2(WINDOW[0], WINDOW[1]);
        let mut footer_visible = false;
        // Let the centered modal settle before checking that a normal report fits.
        for _ in 0..4 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0., 0.), size)), ..Default::default() };
            let output = ctx.run_ui(input, |_| {
                report_dialog(&ctx, "test_report", 466., |ui| {
                    ui.add_space(352.);
                    let footer = ui.button("Check again");
                    footer_visible = ui.clip_rect().contains_rect(footer.rect);
                    false
                });
            });
            output.drop_without_applying_deltas();
        }
        assert!(footer_visible, "a setup report that fits the window should expose its actions");
    }

    #[test]
    fn zoom_moves_the_profile_above_the_gallery() {
        let ctx = egui::Context::default();
        let mut app = fixture(&ctx);
        for (size, stacked) in [(vec2(WINDOW[0], WINDOW[1]), false), (vec2(440., 247.5), true)] {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0., 0.), size)), ..Default::default() };
            let output = ctx.run_ui(input, |ui| app.show(ui));
            let title = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Game profile" => Some(t.pos),
                _ => None,
            }).expect("profile title must remain visible");
            assert_eq!(title.x < size.x * 0.5, stacked);
            assert!(title.y < 90.0);
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn short_panel_keeps_the_error_and_copy_action_above_the_footer() {
        let ctx = egui::Context::default();
        let mut app = fixture(&ctx);
        *lock(&app.phase) = Phase::Failed("A very long error message. ".repeat(20));
        app.target_unsaved = true;
        // Leave the overflow visible in this test so we can inspect the layout inside the scroller.
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(330., 700.))), ..Default::default() };
        let output = ctx.run_ui(input, |ui| {
            ui.set_max_height(230.0);
            app.profile_panel(ui);
        });
        let row = |prefix: &str| output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text().starts_with(prefix) => Some(t.pos.y),
            _ => None,
        }).unwrap_or_else(|| panic!("missing {prefix}"));
        assert!(row("Try again") < row("A very long error"));
        assert!(row("A very long error") + 45.0 < row("Copy error"));
        assert!(row("Copy error") < row("Couldn’t save"));
        assert!(row("Couldn’t save") < row("Game folder"));
        output.drop_without_applying_deltas();
    }

    #[test]
    fn memory_save_failure_is_recoverable_without_resetting_the_selection() {
        let mut app = fixture(&egui::Context::default());
        let home = crate::testutil::temp_dir("ui-memory");
        app.game = Some(home.join("missing").join("fclient"));
        app.remember_memory();
        assert!(app.memory_unsaved);
        assert!(!home.join("missing").exists());
        app.game = Some(home.join("fclient"));
        app.remember_memory();
        assert!(!app.memory_unsaved);
        assert_eq!(Settings::load(&home.join("fclient"), 3).memory_gb, 6);
    }

    #[test]
    fn unfinished_folder_picks_reports_and_workers_block_setup() {
        let mut app = fixture(&egui::Context::default());
        assert!(!app.busy());
        *lock(&app.picked) = Picker::Open;
        assert!(app.busy());
        *lock(&app.picked) = Picker::Selected("pending".into());
        assert!(app.busy());
        *lock(&app.picked) = Picker::Closed;
        app.check = Check::Setup(Arc::new(Mutex::new(None)));
        assert!(app.busy());
        app.check = Check::Closed;
        *lock(&app.phase) = Phase::Working("Starting".into());
        assert!(app.busy());
        *lock(&app.phase) = Phase::Failed("Retry".into());
        assert!(!app.busy());
    }

    #[test]
    fn import_checks_stop_after_one_minute_and_do_not_create_duplicates() {
        let start = std::time::Instant::now();
        let mut check = ImportCheck::default();
        for i in 0..=20 {
            let now = start + ImportCheck::INTERVAL * i;
            assert!(check.due(now));
            assert!(!check.due(now));
            assert!(!check.due(now + std::time::Duration::from_secs(2)));
        }
        assert!(check.finished);
        assert!(check.next.is_none());
        assert!(!check.due(start + std::time::Duration::from_secs(3600)));
        let mut delayed = ImportCheck::default();
        assert!(delayed.due(start));
        assert!(delayed.due(start + std::time::Duration::from_secs(95)));
        assert!(delayed.finished && delayed.next.is_none());
        let pending = Phase::Ready { message: String::new(), version: Some("staged".into()) };
        for target in [Target::PrismNew, Target::ModrinthNew] {
            assert!(pending_import(&target, &pending));
            assert_eq!(action_label(&target, &pending, false), "Check for profile");
            assert!(!pending_import(&target, &Phase::Idle));
        }
        assert!(!pending_import(&Target::Modrinth { profile: "existing".into() }, &pending));
    }

    #[test]
    fn setup_actions_explain_the_handoff_and_recovery() {
        let folder = Target::Folder { mods: "mods".into() };
        assert_eq!(action_label(&folder, &Phase::Idle, false), "Install to folder");
        assert_eq!(action_label(&folder, &Phase::Idle, true), "Check for updates");
        assert_eq!(action_label(&Target::PrismNew, &Phase::Idle, false), "Create Prism instance");
        assert_eq!(action_label(&Target::ModrinthNew, &Phase::Idle, false), "Create Modrinth pack");
        for target in [Target::Official, Target::Prism { instance: "a".into() }, Target::Modrinth { profile: "b".into() }] {
            assert_eq!(action_label(&target, &Phase::Idle, false), "Install & open launcher");
            assert_eq!(action_label(&target, &Phase::Idle, true), "Update & open launcher");
            assert_eq!(action_label(&target, &Phase::Working(String::new()), false), "Working…");
            assert_eq!(action_label(&target, &Phase::Failed(String::new()), true), "Try again");
            assert_eq!(action_label(&target, &Phase::PickFailed(String::new()), true), "Choose another folder");
        }
        assert!(instructions(&Target::Official).contains("close and reopen"));
    }

    #[test]
    fn copy_requires_a_preview_and_matches_the_visible_text() {
        use egui::{Event, OutputCommand, PointerButton, RawInput, Shape};
        let report: Report = serde_json::from_value(serde_json::json!({
            "status":"diagnosed", "issue":"Broken installation", "likely_cause":"A mod is damaged.",
            "exact_player_fix_steps":["Use a new copy."], "snippet":"fixture marker"
        })).unwrap();
        let ctx = egui::Context::default();
        let mut review = CrashReview::default();
        let mut frame = |events| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(500., 450.))),
                events, ..Default::default() };
            let output = ctx.run_ui(input, |ui| review.show(ui, &report));
            let labels: std::collections::HashMap<_,_> = output.shapes.iter().filter_map(|s| {
                if let Shape::Text(t) = &s.shape {
                    Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
                } else { None }
            }).collect();
            let copied = output.platform_output.commands.iter().find_map(|cmd| match cmd {
                OutputCommand::CopyText(text) => Some(text.clone()), _ => None,
            });
            output.drop_without_applying_deltas();
            (labels, copied)
        };
        let click = |pos| vec![Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Default::default() },
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }];
        let (labels, copied) = frame(vec![]);
        assert!(copied.is_none() && !labels.contains_key("Copy shown text"));
        let (labels, copied) = frame(click(labels["Share preview"]));
        assert!(copied.is_none() && labels.contains_key(&report.preview(false)));
        let (labels, copied) = frame(click(labels["Copy shown text"]));
        assert_eq!(copied, Some(report.preview(false)));
        let (labels, copied) = frame(click(labels["Include available setup details and redacted log excerpt"]));
        assert!(copied.is_none() && labels.contains_key(&report.preview(true)) && !labels.contains_key("Copied"));
        let (_, copied) = frame(click(labels["Copy shown text"]));
        assert_eq!(copied, Some(report.preview(true)));
    }

    #[test]
    fn a_crashed_worker_cannot_take_the_window_down() {
        let phase = Arc::new(Mutex::new(Phase::Idle));
        let worker = Arc::clone(&phase);
        assert!(std::thread::spawn(move || {
            let _guard = worker.lock();
            panic!("expected by this test");
        }).join().is_err());
        assert!(phase.is_poisoned());
        *lock(&phase) = Phase::Failed("shown".into());
        assert!(matches!(&*lock(&phase), Phase::Failed(text) if text == "shown"));
    }

    #[test]
    fn bundled_pictures_decode() {
        for png in [ICON_PNG, LOGO_PNG, WORDMARK_PNG, BACKGROUND_PNG] {
            assert!(decode_png(png).1 > 1);
        }
        assert_eq!(decode_png(b"not a picture"), (vec![0; 4], 1, 1));
    }
}
