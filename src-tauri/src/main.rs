#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod autoclip;
mod config;
mod killfeed;
mod library;
mod matches;
mod recorder;
mod ring;
mod sys;

use anyhow::Result;
use config::Config;
use library::{Export, Item};
use recorder::Status;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::PathBuf,
    process::Command,
    sync::{Arc, Condvar, Mutex, RwLock},
    thread,
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent,
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

/// The part of the screen with VALORANT's kill feed, RGB.
pub struct Picture {
    pub width: usize,
    pub rgb: Vec<u8>,
}

pub struct App {
    pub handle: AppHandle,
    pub cache: PathBuf,
    pub started: Instant,
    pub cfg: RwLock<Config>,
    pub ring: Mutex<ring::Ring>,
    pub status: Mutex<Status>,
    pub game: Mutex<Option<sys::Game>>,
    pub recording: Mutex<Option<PathBuf>>,
    /// The game that tells its map, and the map being played.
    pub map: Mutex<(&'static str, Option<String>)>,
    /// Kills and other events the games reported lately, shown on the replay strip.
    pub marks: Mutex<VecDeque<(Instant, String)>>,
    /// A hotkey that another program has.
    pub key_error: Mutex<Option<String>>,
    /// Newest picture of the kill feed, until someone has looked at it.
    pub feed: (Mutex<Option<Picture>>, Condvar),
}

impl App {
    pub fn set_status(&self, change: impl FnOnce(&mut Status)) {
        let mut s = self.status.lock().unwrap();
        let before = s.clone();
        change(&mut s);
        if *s != before {
            let _ = self.handle.emit("status", &*s);
        }
    }

    /// The game that told it may still be open behind another one.
    pub fn current_map(&self) -> Option<String> {
        let (game, map) = self.map.lock().unwrap().clone();
        map.filter(|_| self.game.lock().unwrap().as_ref().is_some_and(|g| g.name == game))
    }

    /// How far back the clip key goes right now.
    fn reach(&self) -> u32 {
        let game = self.game.lock().unwrap().as_ref().map(|g| g.name.clone());
        self.cfg.read().unwrap().reach(game.as_deref())
    }

    /// "Clip on Mirage", or "Hades Clip" where the map is unknown.
    pub fn title(&self, what: &str) -> String {
        let game = self.game.lock().unwrap().as_ref().map_or("Desktop".into(), |g| g.name.clone());
        match self.current_map() {
            Some(map) => format!("{what} on {map}"),
            None => format!("{game} {what}"),
        }
    }

    pub fn mark(&self, event: &str, at: Instant) {
        let mut m = self.marks.lock().unwrap();
        m.push_back((at, event.into()));
        // A whole evening in one recording. More would not fit in the command that writes them down.
        if m.len() > 1000 {
            m.pop_front();
        }
    }

    /// The marks of the last `seconds`, to be written into a clip that ends now.
    pub fn moments(&self, seconds: f32) -> String {
        let marks = self.marks.lock().unwrap();
        let ago = marks.iter().map(|(t, id)| (t.elapsed().as_secs_f32(), id)).filter(|m| m.0 < seconds);
        ago.map(|(t, id)| format!("{t:.2}={id}")).collect::<Vec<_>>().join(",")
    }

    fn own_sound(&self) -> PathBuf {
        self.handle.path().app_config_dir().unwrap_or_default().join("sound.wav")
    }

    fn beep(&self) {
        let own = !self.cfg.read().unwrap().sound_name.is_empty();
        sys::beep(Some(self.own_sound()).filter(|p| own && p.exists()));
    }

    pub fn error(&self, message: String) {
        eprintln!("{message}");
        let _ = self.handle.emit("problem", message);
    }

    /// Tells the player (sound) and the window (event) how a capture went.
    /// `auto`: nobody pressed a key for it.
    pub fn emit_saved(&self, result: &Result<PathBuf>, auto: bool) {
        let (sound, popup) = { let c = self.cfg.read().unwrap(); (c.sound && (c.auto_sound || !auto), c.popup) };
        let (title, text) = match result {
            Ok(path) => {
                if sound {
                    self.beep();
                }
                let kind = path.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
                // The date and time at the end say nothing right now.
                let name = path.file_stem().unwrap_or_default().to_string_lossy().rsplitn(3, ' ').last().unwrap_or("").to_string();
                (format!("{} saved", kind.trim_end_matches('s')), name)
            }
            Err(e) => {
                self.error(format!("{e:#}"));
                ("Not saved".into(), format!("{e:#}"))
            }
        };
        if popup {
            sys::popup(title, text);
        }
        if let Ok(path) = result {
            library::tidy(self, path);
            let _ = self.handle.emit("saved", path); // last, so the window shows what is left
        }
    }
}

type Shared<'a> = State<'a, Arc<App>>;
type Reply<T> = std::result::Result<T, String>;

fn text(e: impl Into<anyhow::Error>) -> String {
    format!("{:#}", e.into())
}

fn clip(app: &App, seconds: f32) {
    let saved = recorder::save_clip(app, seconds, &app.title("Clip"));
    app.emit_saved(&saved, false);
    let copies = app.cfg.read().unwrap().auto_copy;
    if let Ok(path) = saved
        && copies
        && let Err(e) = sys::copy_files(&[path])
    {
        app.error(text(e));
    }
}

fn act(app: &App, action: &str) {
    match action {
        "clip" => clip(app, app.reach() as f32),
        "long" => {
            let seconds = app.cfg.read().unwrap().long_seconds;
            clip(app, seconds as f32);
        }
        "screenshot" => app.emit_saved(&recorder::screenshot(app), false),
        "record" => match recorder::toggle_recording(app) {
            Ok(None) if app.cfg.read().unwrap().sound => app.beep(),
            Err(e) if app.status.lock().unwrap().recording || app.recording.lock().unwrap().is_none() => app.error(text(e)),
            _ => {}
        },
        "bookmark" if app.status.lock().unwrap().buffering => {
            app.mark("bookmark", Instant::now());
            if app.cfg.read().unwrap().popup {
                sys::popup("Bookmark added".into(), "You find it on the timeline".into());
            }
        }
        _ => {}
    }
}

#[tauri::command(async)]
fn capture(app: Shared, action: String) {
    act(&app, &action);
}

/// Clip from any point on the replay strip until now.
#[tauri::command(async)]
fn clip_last(app: Shared, seconds: f32) {
    clip(&app, seconds.clamp(1.0, 600.0));
}

/// What the replay strip shows.
#[tauri::command(async)]
fn buffer(app: Shared) -> Value {
    let reach = app.reach();
    let ring = app.ring.lock().unwrap();
    let marks = app.marks.lock().unwrap();
    let marks: Vec<_> = marks.iter().filter(|(t, _)| t.elapsed() < ring.keep).map(|(t, id)| json!({ "ago": t.elapsed().as_secs_f32(), "id": id })).collect();
    json!({ "seconds": ring.seconds(), "keep": ring.keep.as_secs(), "clip": reach, "marks": marks })
}

/// The page has painted its first frame.
#[tauri::command(async)]
fn ready(window: tauri::WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

#[tauri::command(async)]
fn state(app: Shared) -> Value {
    json!({ "version": env!("CARGO_PKG_VERSION"), "config": *app.cfg.read().unwrap(), "status": *app.status.lock().unwrap() })
}

#[tauri::command(async)]
fn set_config(app: Shared, config: Config) -> Reply<()> {
    let new = config.clamp();
    if !new.folder.is_absolute() {
        return Err("Choose a full folder path".into());
    }
    let old = app.cfg.read().unwrap().clone();
    if new.hotkeys != old.hotkeys
        && let Err(e) = bind_hotkeys(&app, &new)
    {
        let _ = bind_hotkeys(&app, &old);
        return Err(e);
    }
    if new.autostart != old.autostart {
        let a = app.handle.autolaunch();
        if new.autostart { a.enable() } else { a.disable() }.map_err(text)?;
    }
    if new.folder != old.folder {
        allow_folder(&app, &new);
    }
    config::save(&app.handle, &new).map_err(text)?;
    *app.cfg.write().unwrap() = new;
    Ok(())
}

/// Lets the window show videos from the library, and nothing else on the disk.
fn allow_folder(app: &App, cfg: &Config) {
    let scope = app.handle.asset_protocol_scope();
    let _ = std::fs::create_dir_all(&cfg.folder);
    let _ = scope.allow_directory(&cfg.folder, true);
    let _ = scope.allow_directory(app.cache.join("thumbs"), true);
    let _ = scope.allow_directory(app.cache.join("tracks"), true);
    let _ = scope.allow_directory(app.cache.join("icons"), true);
}

/// One key that is taken does not keep the others from working.
fn bind_hotkeys(app: &Arc<App>, cfg: &Config) -> Reply<()> {
    let keys = app.handle.global_shortcut();
    keys.unregister_all().map_err(text)?;
    let mut taken = None;
    for (key, action) in [(&cfg.hotkeys.clip, "clip"), (&cfg.hotkeys.long, "long"), (&cfg.hotkeys.screenshot, "screenshot"), (&cfg.hotkeys.record, "record"), (&cfg.hotkeys.bookmark, "bookmark")] {
        if key.is_empty() {
            continue;
        }
        let a = app.clone();
        let bound = keys.on_shortcut(key.as_str(), move |_, _, e| {
            if e.state == ShortcutState::Pressed {
                let a = a.clone();
                thread::spawn(move || act(&a, action));
            }
        });
        if let Err(e) = bound {
            taken.get_or_insert(format!("{key} cannot be used: {e}"));
        }
    }
    *app.key_error.lock().unwrap() = taken.clone();
    taken.map_or(Ok(()), Err)
}

#[tauri::command(async)]
fn list_items(app: Shared) -> Vec<Item> {
    let folder = app.cfg.read().unwrap().folder.clone();
    library::list(&folder)
}

/// What is known about the games besides their clips.
#[tauri::command(async)]
fn games(app: Shared) -> Value {
    json!({ "icons": library::icons(&app), "matches": matches::list(&app) })
}

#[tauri::command(async)]
fn disk_free(app: Shared) -> Option<u64> {
    sys::disk_free(&app.cfg.read().unwrap().folder)
}

#[tauri::command(async)]
fn thumbnail(app: Shared, path: PathBuf) -> Reply<PathBuf> {
    library::owned(&app, &path).and_then(|p| library::thumbnail(&app, &p, false)).map_err(text)
}

#[tauri::command(async)]
fn filmstrip(app: Shared, path: PathBuf) -> Reply<PathBuf> {
    library::owned(&app, &path).and_then(|p| library::thumbnail(&app, &p, true)).map_err(text)
}

#[tauri::command(async)]
fn rename_item(app: Shared, path: PathBuf, name: String) -> Reply<PathBuf> {
    let to = library::owned(&app, &path).and_then(|p| library::rename(&p, &name)).map_err(text)?;
    let mut cfg = app.cfg.write().unwrap();
    if cfg.favorites.remove(&path) {
        cfg.favorites.insert(to.clone());
        config::save(&app.handle, &cfg).map_err(text)?;
    }
    Ok(to)
}

/// To the recycle bin.
#[tauri::command(async)]
fn delete_item(app: Shared, path: PathBuf) -> Reply<()> {
    library::owned(&app, &path).map_err(text)?;
    trash::delete(&path).map_err(text)
}

/// Out of the recycle bin again.
#[tauri::command(async)]
fn restore_items(app: Shared, paths: Vec<PathBuf>) -> Reply<()> {
    library::restore(&app.cfg.read().unwrap().folder, &paths).map_err(text)
}

/// `replace`: the result takes the place of the original, which goes to the recycle bin.
#[tauri::command(async)]
fn export_item(app: Shared, path: PathBuf, options: Export, replace: bool) -> Reply<PathBuf> {
    let made = library::owned(&app, &path).and_then(|p| library::export(&p, &options)).map_err(text)?;
    if !replace {
        return Ok(made);
    }
    library::replace(&path, &made).map_err(|e| format!("Saved as a copy instead: {e:#}"))?;
    Ok(path)
}

#[tauri::command(async)]
fn save_frame(app: Shared, path: PathBuf, at: f64, crop: Option<[f64; 4]>) -> Reply<PathBuf> {
    library::owned(&app, &path).and_then(|p| library::frame(&p, at, crop)).map_err(text)
}

#[tauri::command(async)]
fn details(app: Shared, path: PathBuf) -> Reply<library::Details> {
    library::owned(&app, &path).and_then(|p| library::details(&p)).map_err(text)
}

#[tauri::command(async)]
fn split_tracks(app: Shared, path: PathBuf) -> Reply<Vec<PathBuf>> {
    library::owned(&app, &path).and_then(|p| library::split_tracks(&app, &p)).map_err(text)
}

#[tauri::command(async)]
fn montage(app: Shared, paths: Vec<PathBuf>, tight: bool, music: Option<PathBuf>) -> Reply<PathBuf> {
    library::montage(&app, &owned_all(&app, &paths)?, tight, music.as_deref()).map_err(text)
}

/// Takes a sound file of the player for saved clips.
#[tauri::command(async)]
fn set_sound(app: Shared, path: PathBuf) -> Reply<()> {
    library::convert_sound(&path, &app.own_sound()).map_err(text)
}

#[tauri::command(async)]
fn play_sound(app: Shared) {
    app.beep();
}

const RELEASES: &str = "https://github.com/V3rkku1/Clips/releases/latest";

/// "v0.10.0" is newer than "0.9.2".
fn newer(tag: &str, mine: &str) -> bool {
    let parts = |v: &str| v.trim_start_matches('v').split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    parts(tag) > parts(mine)
}

/// The number of a newer version, if there is one. The only thing that goes online, and only when the player asks.
#[tauri::command(async)]
fn check_update() -> Reply<Option<String>> {
    // GitHub sends this address on to the one of the newest version. Windows ships curl.
    let mut c = Command::new("curl");
    c.args(["-sf", "-m", "10", "-A", "Clips", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{redirect_url}", RELEASES]);
    sys::hide_console(&mut c);
    let out = c.output().map_err(text)?;
    let url = String::from_utf8_lossy(&out.stdout).into_owned();
    let tag = url.rsplit_once("/tag/").map(|t| t.1.trim()).filter(|_| out.status.success()).ok_or("GitHub cannot be reached")?;
    Ok(newer(tag, env!("CARGO_PKG_VERSION")).then(|| tag.trim_start_matches('v').to_string()))
}

#[tauri::command(async)]
fn open_releases() -> Reply<()> {
    Command::new("explorer").arg(RELEASES).spawn().map(drop).map_err(text)
}

fn owned_all(app: &App, paths: &[PathBuf]) -> Reply<Vec<PathBuf>> {
    paths.iter().map(|p| library::owned(app, p)).collect::<anyhow::Result<_>>().map_err(text)
}

/// Goes on with a drag that began in the page as one of real files, which any program takes. Always a copy.
#[tauri::command(async)]
fn drag_items(app: Shared, window: tauri::WebviewWindow, paths: Vec<PathBuf>) -> Reply<()> {
    let paths = owned_all(&app, &paths)?;
    if paths.is_empty() {
        return Ok(());
    }
    let w = window.clone();
    let start = move || {
        #[cfg(windows)]
        if let Err(e) = drag::start_drag(&w, drag::DragItem::Files(paths), drag::Image::Raw(include_bytes!("../icons/32x32.png").to_vec()), |_, _| {}, Default::default()) {
            eprintln!("could not drag: {e}");
        }
        #[cfg(not(windows))]
        let _ = (w, paths);
    };
    window.run_on_main_thread(start).map_err(text)
}

/// Puts the file itself on the clipboard, ready to paste into a chat.
#[tauri::command(async)]
fn copy_items(app: Shared, paths: Vec<PathBuf>) -> Reply<()> {
    sys::copy_files(&owned_all(&app, &paths)?).map_err(text)
}

#[tauri::command(async)]
fn reveal(app: Shared, path: Option<PathBuf>) -> Reply<()> {
    let mut c = Command::new("explorer");
    match path {
        Some(p) => c.arg("/select,").arg(library::owned(&app, &p).map_err(text)?),
        None => c.arg(&app.cfg.read().unwrap().folder),
    };
    c.spawn().map(drop).map_err(text)
}

#[tauri::command(async)]
fn devices() -> Value {
    json!({ "apps": sys::audio_apps().unwrap_or_default(), "mics": sys::mics().unwrap_or_default(), "programs": sys::open_programs() })
}

/// (Re)writes the CS2 config; Ok(true) means CS2 has to be restarted once.
#[tauri::command(async)]
fn setup_cs2() -> Reply<bool> {
    let steam = sys::steam_dir().ok_or("Steam is not installed")?;
    autoclip::install_cs2(&steam).map_err(text)
}

/// The window only exists while it is open; the recorder needs no web view.
fn show_window(app: &AppHandle) {
    let app = app.clone();
    // Building a window inside an event handler deadlocks on Windows.
    thread::spawn(move || {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
            return;
        }
        let built = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .title("Clips")
            .inner_size(1180.0, 760.0)
            .min_inner_size(960.0, 600.0)
            .decorations(false)
            // Hidden until `ready`: an empty web view is white.
            .visible(false)
            .background_color(tauri::window::Color(14, 16, 22, 255))
            .center()
            .build();
        match built {
            Ok(w) => {
                let page = w.clone();
                w.on_window_event(move |e| {
                    // A minimized window has no size. Its page would go on drawing if nobody told it.
                    if let WindowEvent::Resized(size) = e {
                        let page: &tauri::Webview = page.as_ref();
                        let _ = if size.width == 0 { page.hide().and_then(|()| page.with_webview(sys::suspend)) } else { page.show() };
                    }
                });
                // Never leave the window invisible, even if the page fails to load.
                thread::sleep(Duration::from_secs(4));
                if w.is_visible().is_ok_and(|v| !v) {
                    eprintln!("window: the page was not ready in 4 s");
                    let _ = w.show();
                }
            }
            Err(e) => eprintln!("window: {e}"),
        }
    });
}

fn setup(app: &mut tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let cfg = config::load(&handle);
    let shared = Arc::new(App {
        cache: handle.path().app_cache_dir()?,
        handle: handle.clone(),
        started: Instant::now(),
        cfg: RwLock::new(cfg.clone()),
        ring: Default::default(),
        status: Default::default(),
        game: Default::default(),
        recording: Default::default(),
        map: Default::default(),
        marks: Default::default(),
        key_error: Default::default(),
        feed: Default::default(),
    });
    app.manage(shared.clone());
    allow_folder(&shared, &cfg);
    let _ = bind_hotkeys(&shared, &cfg); // the window shows what went wrong
    if cfg.cs2_on {
        let _ = setup_cs2(); // no CS2 installed is fine
    }

    let menu = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id("open", "Open Clips").build(app)?)
        .item(&MenuItemBuilder::with_id("clip", "Save Clip").build(app)?)
        .separator()
        .item(&MenuItemBuilder::with_id("quit", "Quit").build(app)?)
        .build()?;
    TrayIconBuilder::new()
        .icon(app.default_window_icon().ok_or("no icon")?.clone())
        .tooltip("Clips")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id().as_ref() {
            "open" => show_window(app),
            "quit" => app.exit(0),
            action => {
                let (a, action) = (app.state::<Arc<App>>().inner().clone(), action.to_string());
                thread::spawn(move || act(&a, &action));
            }
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                show_window(tray.app_handle());
            }
        })
        .build(app)?;

    autoclip::start(shared.clone());
    thread::spawn(move || recorder::supervise(shared));
    if !std::env::args().any(|a| a == "--hidden") {
        show_window(&handle);
    }
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_window(app)))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(Default::default(), Some(vec!["--hidden"])))
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            capture, clip_last, buffer, ready, save_frame, details, split_tracks, montage, state, set_config, list_items, games, disk_free, thumbnail, filmstrip, rename_item, delete_item, restore_items, export_item, copy_items, drag_items, reveal, set_sound, play_sound, check_update, open_releases, devices, setup_cs2
        ])
        .build(tauri::generate_context!())
        .expect("could not start")
        .run(|app, e| match e {
            // Closing the window leaves the recorder running in the tray.
            RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
            RunEvent::Exit => {
                recorder::finish_recording(app.state::<Arc<App>>().inner());
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v0.10.0", "0.9.2") && super::newer("v1.0.0", "0.9.2"));
        assert!(!super::newer("v0.9.2", "0.9.2") && !super::newer("v0.9.1", "0.9.2") && !super::newer("", "0.9.2"));
    }
}
