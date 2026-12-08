//! desktop/main.js: the settings file, the window placement, fonts, links, file pickers and the Linux capture permission.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::i18n::Language;

/// Electron's userData folder for "Albion Meter", so the language and placement chosen there carry over.
/// `ALBION_METER_CONFIG_DIR` replaces it (tests and screenshot runs never touch the real one).
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ALBION_METER_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    base.map(|base| base.join("Albion Meter"))
}

fn read_json(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn write_json(path: &Path, changes: serde_json::Map<String, serde_json::Value>) {
    let mut value = read_json(path);
    value.extend(changes);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(path, text);
    }
}

/// The renderer: `ALBION_METER_RENDERER`, else `renderer` in settings.json, else software. The software renderer is the
/// default: with OpenGL the driver alone maps ~75 MB, over the 60 MB idle budget, and it costs more CPU at 4 Hz.
pub fn renderer() -> String {
    std::env::var("ALBION_METER_RENDERER")
        .ok()
        .or_else(|| config_dir().and_then(|dir| read_json(&dir.join("settings.json")).get("renderer").and_then(|value| value.as_str().map(String::from))))
        .filter(|name| matches!(name.as_str(), "software" | "femtovg"))
        .unwrap_or_else(|| "software".into())
}

/// The chosen language, or the system's on the first run.
pub fn language() -> Language {
    let saved = config_dir().map(|dir| read_json(&dir.join("settings.json"))).and_then(|settings| settings.get("language").and_then(|value| value.as_str().map(String::from)));
    match saved.as_deref() {
        Some("pt") => Language::Pt,
        Some("en") => Language::En,
        _ => Language::system(),
    }
}

/// Whether the window stays above the others, as saved in settings.json.
pub fn pinned() -> bool {
    config_dir().map(|dir| read_json(&dir.join("settings.json"))).and_then(|settings| settings.get("pinned").and_then(|value| value.as_bool())).unwrap_or(false)
}

pub fn save_pinned(pinned: bool) {
    if let Some(dir) = config_dir() {
        write_json(&dir.join("settings.json"), serde_json::Map::from_iter([("pinned".into(), pinned.into())]));
    }
}

fn setting(key: &str) -> Option<serde_json::Value> {
    config_dir().and_then(|dir| read_json(&dir.join("settings.json")).remove(key))
}

fn save_settings(changes: &[(&str, serde_json::Value)]) {
    if let Some(dir) = config_dir() {
        write_json(&dir.join("settings.json"), changes.iter().map(|(key, value)| (key.to_string(), value.clone())).collect());
    }
}

/// Whether closing the window leaves the meter running in the tray (on unless turned off).
pub fn background() -> bool {
    setting("background").and_then(|value| value.as_bool()).unwrap_or(true)
}

pub fn save_background(background: bool) {
    save_settings(&[("background", background.into())]);
}

/// Whether the note that explains the tray was shown, the first time the window hid there.
pub fn background_hint_shown() -> bool {
    setting("backgroundHintShown").and_then(|value| value.as_bool()).unwrap_or(false)
}

pub fn save_background_hint_shown() {
    save_settings(&[("backgroundHintShown", true.into())]);
}

/// The floating overlay: whether it was open (kept for the settings file, never acted on: it starts closed), where and how big (physical pixels, unset until it was moved or resized)
/// and whether it is locked in place.
pub struct Overlay {
    pub visible: bool,
    pub position: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    pub pinned: bool,
}

pub fn overlay() -> Overlay {
    let saved = setting("overlay").and_then(|value| value.as_object().cloned()).unwrap_or_default();
    let flag = |key: &str| saved.get(key).and_then(|value| value.as_bool()).unwrap_or(false);
    let number = |key: &str| saved.get(key).and_then(|value| value.as_i64()).map(|value| value as i32);
    let size = number("width").zip(number("height")).filter(|(width, height)| *width > 0 && *height > 0).map(|(width, height)| (width as u32, height as u32));
    Overlay { visible: flag("visible"), position: number("x").zip(number("y")), size, pinned: flag("pinned") }
}

pub fn save_overlay(overlay: &Overlay) {
    let mut value = serde_json::Map::from_iter([("visible".into(), overlay.visible.into()), ("pinned".into(), overlay.pinned.into())]);
    if let Some((x, y)) = overlay.position {
        value.extend([("x".into(), x.into()), ("y".into(), y.into())]);
    }
    if let Some((width, height)) = overlay.size {
        value.extend([("width".into(), width.into()), ("height".into(), height.into())]);
    }
    save_settings(&[("overlay", value.into())]);
}

/// What a ranking counts: the whole session, the dungeon run the player is in (every floor, or one), or only the floor
/// they are on (the overlay's choice, which follows them from floor to floor).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    Session,
    #[default]
    Dungeon,
    Floor,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Session => "session",
            Scope::Dungeon => "dungeon",
            Scope::Floor => "floor",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "session" => Scope::Session,
            "floor" => Scope::Floor,
            _ => Scope::Dungeon,
        }
    }
}

/// The meter's choice between the session and the dungeon run (its floor is chosen per run and not kept).
pub fn meter_scope() -> Scope {
    setting("meterScope").and_then(|value| value.as_str().map(Scope::parse)).filter(|scope| *scope != Scope::Floor).unwrap_or_default()
}

pub fn save_meter_scope(scope: Scope) {
    save_settings(&[("meterScope", scope.as_str().into())]);
}

/// How the overlay looks, set from its gear: the metric it ranks (its own, apart from the meter's), the opacity of its
/// background, of the bars and of the texts on them (0–1), and the size of those texts (px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayLook {
    pub healing: bool,
    pub scope: Scope,
    pub background: f32,
    pub bars: f32,
    pub texts: f32,
    pub font: f32,
}

impl Default for OverlayLook {
    fn default() -> Self {
        Self { healing: false, scope: Scope::Dungeon, background: 0.88, bars: 0.16, texts: 1.0, font: 12.0 }
    }
}

impl OverlayLook {
    pub const FONT: (f32, f32) = (9.0, 18.0);

    /// Each value brought into its range (a settings.json edited by hand).
    pub fn clamped(self) -> Self {
        Self { background: self.background.clamp(0.0, 1.0), bars: self.bars.clamp(0.0, 1.0), texts: self.texts.clamp(0.2, 1.0), font: self.font.clamp(Self::FONT.0, Self::FONT.1), ..self }
    }
}

pub fn overlay_look() -> OverlayLook {
    let saved = setting("overlayLook").and_then(|value| value.as_object().cloned()).unwrap_or_default();
    let defaults = OverlayLook::default();
    let number = |key: &str, default: f32| saved.get(key).and_then(|value| value.as_f64()).map_or(default, |value| value as f32);
    OverlayLook {
        healing: saved.get("metric").and_then(|value| value.as_str()) == Some("healing"),
        scope: saved.get("scope").and_then(|value| value.as_str()).map_or_else(Scope::default, Scope::parse),
        background: number("background", defaults.background),
        bars: number("bars", defaults.bars),
        texts: number("texts", defaults.texts),
        font: number("font", defaults.font),
    }
    .clamped()
}

pub fn save_overlay_look(look: &OverlayLook) {
    let round = |value: f32| ((value as f64) * 100.0).round() / 100.0;
    let value = serde_json::json!({
        "metric": if look.healing { "healing" } else { "damage" },
        "scope": look.scope.as_str(),
        "background": round(look.background),
        "bars": round(look.bars),
        "texts": round(look.texts),
        "font": round(look.font),
    });
    save_settings(&[("overlayLook", value)]);
}

/// Wayland gives an app no way to keep its window above others (the compositor decides), so the option is not offered.
/// Windows: the whole meter keeps one scale, the main monitor's at start, on every monitor. Following each monitor's
/// scale made the windows change size whenever they crossed to another one (and the overlay, sized by Slint in logical
/// pixels, grew past what it drew). Must run before any window or thread exists; `SLINT_SCALE_FACTOR` set by hand wins.
pub fn fix_scale() {
    #[cfg(windows)]
    {
        if std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
            return;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetProcessDpiAwarenessContext(value: isize) -> i32;
            fn GetDpiForSystem() -> u32;
        }
        // Per monitor v2 (what winit asks for too), so the DPI read is the real one rather than 96.
        let dpi = unsafe {
            SetProcessDpiAwarenessContext(-4);
            GetDpiForSystem()
        };
        if dpi > 0 {
            // SAFETY: called first thing in main, before any other thread exists.
            unsafe { std::env::set_var("SLINT_SCALE_FACTOR", (dpi as f32 / 96.0).to_string()) };
        }
    }
}

/// Moving to a monitor with another scale (Windows), a window keeps its size in pixels and the scale it had: growing with
/// the scale, the meter became taller than the new monitor and sat mostly on the old one, which sent the scale back and
/// forth while it was dragged, and both windows kept trying to change size. Elsewhere the scale is followed as usual.
pub fn hold_scale(window: &slint::Window, event: &slint::winit_030::winit::event::WindowEvent) -> Option<slint::winit_030::EventResult> {
    #[cfg(windows)]
    if let slint::winit_030::winit::event::WindowEvent::ScaleFactorChanged { inner_size_writer, .. } = event {
        let size = window.size();
        let _ = inner_size_writer.clone().request_inner_size(slint::winit_030::winit::dpi::PhysicalSize::new(size.width, size.height));
        return Some(slint::winit_030::EventResult::PreventDefault);
    }
    let _ = (window, event);
    None
}

/// A window or monitor rectangle in physical pixels: x, y, width, height.
pub type Rect = (i32, i32, u32, u32);

/// The height of the strip at the top of a window (its header: the drag area and the buttons) that has to be on a
/// monitor for the window to be reachable, and the least of its width that does.
const REACH: i64 = 48;

/// A window rectangle brought onto `monitors`: left where it is while its header can still be reached on one of
/// them, else moved inside the nearest monitor (the one it overlaps most, or the closest), no bigger than it. A
/// position saved on a monitor since unplugged, with a resolution since lowered, or while minimized (Windows parks a
/// minimized window at -32000, -32000) would otherwise leave the window where it cannot be seen or reached. Without
/// monitors to go by it is left alone.
pub fn fit_on_monitors(rect: Rect, monitors: &[Rect]) -> Rect {
    let (x, y, width, height) = (i64::from(rect.0), i64::from(rect.1), i64::from(rect.2), i64::from(rect.3));
    let edges = |&(mx, my, mw, mh): &Rect| (i64::from(mx), i64::from(my), i64::from(mx) + i64::from(mw), i64::from(my) + i64::from(mh));
    let reachable = |monitor: &Rect| {
        let (left, top, right, bottom) = edges(monitor);
        let strip = REACH.min(height);
        top <= y && y + strip <= bottom && (x + width).min(right) - x.max(left) >= REACH.min(width)
    };
    if monitors.is_empty() || monitors.iter().any(reachable) {
        return rect;
    }
    let overlap = |monitor: &Rect| {
        let (left, top, right, bottom) = edges(monitor);
        ((x + width).min(right) - x.max(left)).max(0) * ((y + height).min(bottom) - y.max(top)).max(0)
    };
    let distance = |monitor: &Rect| {
        let (left, top, right, bottom) = edges(monitor);
        let (cx, cy) = (x + width / 2, y + height / 2);
        let (dx, dy) = (cx.clamp(left, right) - cx, cy.clamp(top, bottom) - cy);
        dx * dx + dy * dy
    };
    let nearest = monitors.iter().min_by_key(|monitor| (std::cmp::Reverse(overlap(monitor)), distance(monitor))).expect("monitors is not empty");
    let (left, top, right, bottom) = edges(nearest);
    let (width, height) = (width.min(right - left), height.min(bottom - top));
    (x.clamp(left, right - width) as i32, y.clamp(top, bottom - height) as i32, width as u32, height as u32)
}

/// Puts a shown window where it can be seen and reached (`fit_on_monitors`), by its winit window's monitors. Nothing
/// happens before that window exists (it is made at the event loop's turn after `show`), where the position is not
/// known (Wayland), or while the window is minimized, maximized or full screen.
pub fn keep_on_screen(window: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    if window.is_maximized() || window.is_fullscreen() {
        return;
    }
    let placed = window.with_winit_window(|winit| {
        if winit.is_minimized() == Some(true) {
            return None;
        }
        let position = winit.outer_position().ok()?;
        let size = winit.outer_size();
        let monitors: Vec<Rect> = winit.available_monitors().map(|monitor| (monitor.position().x, monitor.position().y, monitor.size().width, monitor.size().height)).collect();
        Some(((position.x, position.y, size.width, size.height), monitors))
    });
    let Some(Some((rect, monitors))) = placed else { return };
    let fitted = fit_on_monitors(rect, &monitors);
    if (fitted.2, fitted.3) != (rect.2, rect.3) {
        window.set_size(slint::PhysicalSize::new(fitted.2, fitted.3));
    }
    if (fitted.0, fitted.1) != (rect.0, rect.1) {
        window.set_position(slint::PhysicalPosition::new(fitted.0, fitted.1));
    }
}

/// `keep_on_screen` once the window `show` asked for is on the screen: its winit window is made at the event loop's
/// next turn, so this looks a moment later.
pub fn keep_on_screen_soon<C: slint::ComponentHandle + 'static>(component: &C) {
    let weak = component.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
        if let Some(component) = weak.upgrade() {
            keep_on_screen(component.window());
        }
    });
}

/// How the frameless windows get a soft edge (`Shell.frame`): rounded corners and a border drawn by the app where it can
/// draw see-through pixels (Wayland), the system's own border, shadow and rounded corners on Windows, and a drawn
/// square border elsewhere (X11).
pub fn frame() -> &'static str {
    if wayland() {
        "rounded"
    } else if cfg!(windows) {
        "native"
    } else {
        "square"
    }
}

/// Windows: the system's thin border and shadow on a window without a frame, with rounded corners on Windows 11 (once
/// the window exists, at the event loop's next turn).
pub fn native_frame_soon<C: slint::ComponentHandle + 'static>(component: &C) {
    #[cfg(windows)]
    {
        let weak = component.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            use slint::winit_030::WinitWindowAccessor;
            use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
            if let Some(component) = weak.upgrade() {
                component.window().with_winit_window(|winit| {
                    winit.set_undecorated_shadow(true);
                    winit.set_corner_preference(CornerPreference::Round);
                });
            }
        });
    }
    let _ = component;
}

pub fn can_pin() -> bool {
    !wayland()
}

pub fn wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

/// The mobs (unique names) whose damage taken is not counted, as saved in settings.json.
/// The mobs whose damage is left out, by unique name: their own file, `ignored-mobs.json` (a JSON list), read once at
/// start and rewritten whole on each change; the list itself lives in memory. A list saved by an earlier build in
/// settings.json is read when the file does not exist yet.
pub fn ignored_mobs() -> Vec<String> {
    let Some(dir) = config_dir() else { return Vec::new() };
    let strings = |value: &serde_json::Value| value.as_array().map(|list| list.iter().filter_map(|id| id.as_str().map(String::from)).collect::<Vec<_>>());
    match std::fs::read(dir.join(IGNORED_MOBS)) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).ok().as_ref().and_then(strings).unwrap_or_default(),
        Err(_) => read_json(&dir.join("settings.json")).get("ignoredMobs").and_then(strings).unwrap_or_default(),
    }
}

const IGNORED_MOBS: &str = "ignored-mobs.json";

/// Written to a temporary file and renamed over the old one, so a crash mid-write never leaves a half list.
pub fn save_ignored_mobs(mobs: &[String]) {
    let Some(dir) = config_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(text) = serde_json::to_vec_pretty(mobs) else { return };
    let temporary = dir.join(format!("{IGNORED_MOBS}.tmp"));
    if std::fs::write(&temporary, text).is_ok() {
        let _ = std::fs::rename(&temporary, dir.join(IGNORED_MOBS));
    }
}

pub fn save_language(language: Language) {
    if let Some(dir) = config_dir() {
        write_json(&dir.join("settings.json"), serde_json::Map::from_iter([("language".into(), language.code().into())]));
    }
}

/// The saved size and maximized state of the meter window (window.json, shared with the Electron build).
pub struct Placement {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

pub fn placement() -> Option<Placement> {
    let saved = read_json(&config_dir()?.join("window.json"));
    let number = |key: &str| saved.get(key).and_then(|value| value.as_f64()).map(|value| value as f32);
    let (width, height) = (number("width")?, number("height")?);
    (width >= 820.0 && height >= 560.0).then(|| Placement { width, height, maximized: saved.get("maximized").and_then(|value| value.as_bool()).unwrap_or(false) })
}

pub fn save_placement(placement: &Placement) {
    if let Some(dir) = config_dir() {
        write_json(
            &dir.join("window.json"),
            serde_json::Map::from_iter([("width".into(), placement.width.into()), ("height".into(), placement.height.into()), ("maximized".into(), placement.maximized.into())]),
        );
    }
}

/// The first installed families of the CSS stacks: Inter / Segoe UI / the system sans, JetBrains Mono / Cascadia Mono /
/// Consolas / the system monospace. An empty name leaves Slint's default.
pub fn fonts() -> (String, String) {
    if cfg!(windows) {
        let fonts = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts");
        let has = |file: &str| fonts.join(file).exists();
        let sans = if has("Inter.ttf") || has("Inter-Regular.ttf") { "Inter" } else { "Segoe UI" };
        let mono = if has("JetBrainsMono-Regular.ttf") { "JetBrains Mono" } else if has("CascadiaMono.ttf") { "Cascadia Mono" } else { "Consolas" };
        return (sans.into(), mono.into());
    }
    let mut found = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    for dir in [PathBuf::from("/usr/share/fonts"), PathBuf::from("/usr/local/share/fonts"), home.join(".local/share/fonts"), home.join(".fonts"), PathBuf::from("/Library/Fonts"), home.join("Library/Fonts")] {
        collect_fonts(&dir, 3, &mut found);
    }
    let has = |prefix: &str| found.iter().any(|name| name.starts_with(prefix));
    let sans = if has("Inter") { "Inter" } else if cfg!(target_os = "macos") { "" } else if has("NotoSans-") { "Noto Sans" } else { "" };
    let mono = if has("JetBrainsMono") {
        "JetBrains Mono"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else if has("NotoSansMono-") {
        "Noto Sans Mono"
    } else if has("DejaVuSansMono") {
        "DejaVu Sans Mono"
    } else {
        "monospace"
    };
    (sans.into(), mono.into())
}

fn collect_fonts(dir: &Path, depth: u32, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                collect_fonts(&path, depth - 1, found);
            }
        } else if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            found.push(name.to_owned());
        }
    }
}

thread_local! {
    /// Replaces the browser (UI tests).
    pub static OPENER: std::cell::Cell<Option<fn(&str)>> = const { std::cell::Cell::new(None) };
}

/// Opens a link in the default browser.
pub fn open_url(url: &str) {
    if let Some(opener) = OPENER.with(std::cell::Cell::get) {
        return opener(url);
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    let result = if cfg!(windows) {
        Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(error) = result {
        eprintln!("could not open {url}: {error}");
    }
}

pub type Picker = fn(bool, &str, &[&str]) -> Option<PathBuf>;

thread_local! {
    /// Replaces the native picker (UI tests).
    pub static PICKER: std::cell::Cell<Option<Picker>> = const { std::cell::Cell::new(None) };
}

/// A native file or folder picker: the system dialog on Windows and macOS, the desktop's own dialog tool (zenity or
/// kdialog) on Linux. `filters` are glob patterns (`*.zip`).
///
/// The Linux tool is a separate program the meter would otherwise wait on: it runs on its own thread, this returns None
/// at once and `then` gets the choice on the UI thread later, so the meter keeps drawing the fight while the dialog is
/// open. The Windows and macOS dialogs are the system's own modal loops and must run on the UI thread: their choice
/// (and a test picker's) is returned for the caller to pass to `then` itself.
pub fn pick(folder: bool, title: &str, filters: &[&str], then: fn(&mut crate::controller::Controller, PathBuf)) -> Option<PathBuf> {
    if let Some(picker) = PICKER.with(std::cell::Cell::get) {
        return picker(folder, title, filters);
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = then;
        native_pick(folder, title, filters)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let (title, filters) = (title.to_owned(), filters.iter().map(|filter| (*filter).to_owned()).collect::<Vec<_>>());
        let _ = std::thread::Builder::new().name("file-picker".into()).spawn(move || {
            let filters: Vec<&str> = filters.iter().map(String::as_str).collect();
            if let Some(path) = native_pick(folder, &title, &filters) {
                let _ = slint::invoke_from_event_loop(move || crate::controller::with_controller(|controller| then(controller, path)));
            }
        });
        None
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn native_pick(folder: bool, title: &str, filters: &[&str]) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title(title);
    if folder {
        return dialog.pick_folder();
    }
    let extensions: Vec<&str> = filters.iter().map(|filter| filter.trim_start_matches("*.")).collect();
    if extensions.is_empty() { dialog.pick_file() } else { dialog.add_filter(title, &extensions).pick_file() }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn native_pick(folder: bool, title: &str, filters: &[&str]) -> Option<PathBuf> {
    let attempts: Vec<(&str, Vec<String>)> = vec![
        (
            "zenity",
            [vec!["--file-selection".to_owned(), format!("--title={title}")], if folder { vec!["--directory".to_owned()] } else { vec![format!("--file-filter={}", filters.join(" "))] }].concat(),
        ),
        ("kdialog", if folder { vec!["--getexistingdirectory".into(), ".".into()] } else { vec!["--getopenfilename".into(), ".".into(), filters.join(" ")] }),
    ];
    for (program, args) in attempts {
        match Command::new(program).args(&args).output() {
            Ok(output) if output.status.success() => {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                return (!path.is_empty()).then(|| PathBuf::from(path));
            }
            Ok(_) => return None,
            Err(_) => continue,
        }
    }
    None
}

/// Whether this is an installed meter rather than a development build (Electron's `app.isPackaged`):
/// `ALBION_METER_PACKAGED=1/0` decides, else an executable outside a Cargo `target` folder.
pub fn packaged() -> bool {
    match std::env::var("ALBION_METER_PACKAGED").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => std::env::current_exe().is_ok_and(|exe| !exe.components().any(|part| part.as_os_str() == "target")),
    }
}

/// `getcap` reports CAP_NET_RAW on the file.
fn can_capture(executable: &Path) -> bool {
    Command::new("getcap").arg(executable).output().is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("cap_net_raw"))
}

/// The executable that gets the capability. An AppImage runs from a read-only mount, so, like desktop/main.js does with
/// the capture service, the meter (and its `assets`) is copied to `<settings>/server/<version>/usr/bin` once and runs
/// from there; any other install is granted in place. The copy keeps the AppImage's `usr/bin` layout with Velopack's
/// `UpdateNix` and `sq.version` beside it: Velopack only takes a meter for installed (and so updates it, replacing the
/// AppImage `$APPIMAGE` names) when it runs from a `usr/bin` folder that has them, and without them the copy never
/// updated.
fn permitted_executable() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    if std::env::var_os("APPIMAGE").is_none() {
        return Some(executable);
    }
    let root = config_dir()?.join("server");
    let version = env!("CARGO_PKG_VERSION");
    let folder = root.join(version).join("usr").join("bin");
    let copy = folder.join(executable.file_name()?);
    let source = executable.parent()?;
    if !copy.exists() || !folder.join("UpdateNix").exists() {
        let _ = std::fs::remove_dir_all(root.join(version));
        std::fs::create_dir_all(&folder).ok()?;
        std::fs::copy(&executable, &copy).ok()?;
        for name in ["UpdateNix", "sq.version"] {
            if source.join(name).is_file() {
                let _ = std::fs::copy(source.join(name), folder.join(name));
            }
        }
        if source.join("assets").is_dir() {
            copy_tree(&source.join("assets"), &folder.join("assets"));
        }
    }
    // Older versions' copies go.
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        if entry.file_name() != version {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    Some(copy)
}

fn copy_tree(from: &Path, to: &Path) {
    let _ = std::fs::create_dir_all(to);
    for entry in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            let _ = std::fs::copy(entry.path(), target);
        }
    }
}

/// Starts `executable` with this process's arguments and ends this one.
fn hand_over(executable: &Path) -> ! {
    let status = Command::new(executable).args(std::env::args_os().skip(1)).env("ALBION_METER_PERMISSION_ASKED", "1").status();
    std::process::exit(status.ok().and_then(|status| status.code()).unwrap_or(0));
}

/// At start on Linux (desktop/main.js `linuxServer`): an installed meter without CAP_NET_RAW asks for it once through
/// the system's password prompt (pkexec setcap), then runs the permitted executable. Refused, the meter opens anyway and
/// the Capture screen offers "Allow packet capture" again.
pub fn capture_permission_at_start() {
    if !cfg!(target_os = "linux") || !packaged() || std::env::var_os("ALBION_METER_PERMISSION_ASKED").is_some() {
        return;
    }
    let Some(executable) = permitted_executable() else { return };
    let current = std::env::current_exe().ok();
    if can_capture(&executable) {
        if current.as_deref() != Some(executable.as_path()) {
            hand_over(&executable);
        }
        return;
    }
    if Command::new("pkexec").arg("setcap").arg("cap_net_raw=ep").arg(&executable).status().is_ok_and(|status| status.success()) {
        // The capability applies from the next exec, also for this very file.
        hand_over(&executable);
    }
    eprintln!("packet capture permission was not granted; allow it later with: sudo setcap cap_net_raw=ep \"{}\"", executable.display());
}

/// The executable to start once this meter has closed (after a granted permission), so the capability applies.
pub static RESTART: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// The Capture screen's "Allow packet capture": the same grant. Granted, the meter closes as usual (the record is
/// saved, the single-instance lock released) and `main` starts the permitted executable. Returns false when it was
/// refused or is not needed on this platform.
pub fn grant_capture_permission() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let Some(executable) = permitted_executable() else { return false };
    let granted = Command::new("pkexec").arg("setcap").arg("cap_net_raw=ep").arg(&executable).status().is_ok_and(|status| status.success());
    if granted {
        *RESTART.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(executable);
        let _ = slint::quit_event_loop();
    }
    granted
}

/// Starts the executable a granted permission asked for, once this meter is closed.
pub fn restart_if_asked() {
    if let Some(executable) = RESTART.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
        let _ = Command::new(executable).args(std::env::args_os().skip(1)).env("ALBION_METER_PERMISSION_ASKED", "1").spawn();
    }
}

/// On Windows the meter needs an elevated token for raw-socket capture (the Electron build asked for it in its
/// manifest; the C# server restarted itself elevated): an unelevated start goes through the UAC prompt once.
pub fn elevate_on_windows() {
    #[cfg(windows)]
    if packaged() && std::env::var_os("ALBION_METER_NO_ELEVATION").is_none() && !meter_capture::elevation::is_administrator() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if meter_capture::elevation::restart_elevated(&args) {
            std::process::exit(0);
        }
        eprintln!("running without administrator rights: packet capture will not start");
    }
}

#[cfg(test)]
mod fit_on_monitors_tests {
    use super::fit_on_monitors;

    // A 2560 × 1440 main monitor with a 1920 × 1080 one to its right.
    const TWO: [(i32, i32, u32, u32); 2] = [(0, 0, 2560, 1440), (2560, 0, 1920, 1080)];

    #[test]
    fn a_window_whose_header_is_on_a_monitor_stays_where_it_is() {
        assert_eq!(fit_on_monitors((100, 100, 300, 256), &TWO), (100, 100, 300, 256));
        // Half past the right edge, or past the bottom, is still reachable.
        assert_eq!(fit_on_monitors((4300, 500, 300, 256), &TWO), (4300, 500, 300, 256));
        assert_eq!(fit_on_monitors((100, 1300, 300, 256), &TWO), (100, 1300, 300, 256));
        // Across the two monitors too.
        assert_eq!(fit_on_monitors((2400, 200, 300, 256), &TWO), (2400, 200, 300, 256));
    }

    #[test]
    fn a_window_off_every_monitor_comes_inside_the_nearest_one() {
        // Saved while minimized (Windows), or on a monitor since unplugged: the right one is gone.
        assert_eq!(fit_on_monitors((-32000, -32000, 300, 256), &TWO[..1]), (0, 0, 300, 256));
        assert_eq!(fit_on_monitors((3000, 400, 300, 256), &TWO[..1]), (2260, 400, 300, 256));
        // Below the second monitor, which is shorter than the first: it goes to the one it is under.
        assert_eq!(fit_on_monitors((3000, 1200, 300, 256), &TWO), (3000, 824, 300, 256));
        // Only a sliver of the header left, or the header above the top: not reachable.
        assert_eq!(fit_on_monitors((4460, 200, 300, 256), &TWO), (4180, 200, 300, 256));
        assert_eq!(fit_on_monitors((500, -40, 300, 256), &TWO), (500, 0, 300, 256));
    }

    #[test]
    fn a_window_bigger_than_its_monitor_is_shrunk_to_it() {
        assert_eq!(fit_on_monitors((-100, -100, 3000, 2000), &TWO[..1]), (0, 0, 2560, 1440));
    }

    #[test]
    fn without_monitors_the_window_is_left_alone() {
        assert_eq!(fit_on_monitors((-32000, -32000, 300, 256), &[]), (-32000, -32000, 300, 256));
    }
}
