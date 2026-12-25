use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use tauri::{AppHandle, Manager};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub folder: PathBuf,
    pub enabled: bool,
    /// Keep buffering the primary monitor when no game is open.
    pub desktop: bool,
    pub seconds: u32,
    /// Length of the second, longer clip key.
    pub long_seconds: u32,
    pub fps: u32,
    /// 0: whatever the game runs at.
    pub height: u32,
    /// Smaller files, which not every program can play.
    pub hevc: bool,
    /// Bits per pixel multiplier: 0 low, 1 standard, 2 high.
    pub quality: u8,
    /// Scale any game resolution to fill 16:9.
    pub stretch: bool,
    /// "auto", or the ratio the game draws at inside black bars, e.g. "4:3".
    pub aspect: String,
    pub cursor: bool,
    /// Volumes are 0..=2; 0 means not captured.
    pub all_audio: bool,
    pub game_volume: f32,
    pub apps: BTreeMap<String, f32>,
    pub mic: bool,
    pub mic_device: String,
    pub mic_volume: f32,
    pub before: u32,
    pub after: u32,
    /// Auto clips in deathmatch, arms race, warmup and the like. VALORANT has `valorant_modes`.
    pub arcade: bool,
    pub cs2_on: bool,
    pub cs2: BTreeSet<String>,
    pub valorant_on: bool,
    pub valorant: BTreeSet<String>,
    /// Modes with auto clips. None: from before there was a choice, `clamp` fills it in.
    pub valorant_modes: Option<BTreeSet<String>>,
    pub lol_on: bool,
    pub lol: BTreeSet<String>,
    pub hotkeys: Hotkeys,
    /// User-added games: lowercase exe name to display name.
    pub games: BTreeMap<String, String>,
    /// Clip length for single games, by folder name. 0: this game is not recorded.
    pub lengths: BTreeMap<String, u32>,
    /// Records every game from start to end, next to the clips.
    pub record_all: bool,
    /// Puts a clip on the clipboard when a key saved it.
    pub auto_copy: bool,
    pub sound: bool,
    /// Also when the app took the clip by itself.
    pub auto_sound: bool,
    /// File name of your own sound, empty for ours. The sound itself is `App::own_sound`.
    pub sound_name: String,
    /// Short message over the game when something was saved.
    pub popup: bool,
    /// Library limit in GB, 0 for none.
    pub max_gb: u32,
    /// Clips older than this many days are removed, 0 for never.
    pub max_days: u32,
    pub autostart: bool,
    pub favorites: BTreeSet<PathBuf>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)] // a key added in an update must not make an older file unreadable
pub struct Hotkeys {
    pub clip: String,
    pub long: String,
    pub screenshot: String,
    pub record: String,
    pub bookmark: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys { clip: "F8".into(), long: "Shift+F8".into(), screenshot: "F9".into(), record: "F10".into(), bookmark: "Ctrl+F8".into() }
    }
}

impl Default for Config {
    fn default() -> Self {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        Config {
            folder: PathBuf::new(),
            enabled: true,
            desktop: false,
            seconds: 15,
            long_seconds: 60,
            fps: 60,
            height: 0,
            hevc: false,
            quality: 1,
            stretch: true,
            aspect: "auto".into(),
            cursor: false,
            all_audio: false,
            game_volume: 1.0,
            apps: BTreeMap::new(),
            mic: false,
            mic_device: String::new(),
            mic_volume: 1.0,
            before: 10,
            after: 4,
            arcade: false,
            cs2_on: true,
            cs2: set(&["double", "triple", "quad", "ace"]),
            valorant_on: true,
            valorant: set(&["double", "triple", "quad", "ace"]),
            valorant_modes: None,
            lol_on: true,
            lol: set(&["triple", "quad", "penta"]),
            hotkeys: Hotkeys::default(),
            games: BTreeMap::new(),
            lengths: BTreeMap::new(),
            record_all: false,
            auto_copy: false,
            sound: true,
            auto_sound: true,
            sound_name: String::new(),
            popup: true,
            max_gb: 0,
            max_days: 0,
            autostart: false,
            favorites: BTreeSet::new(),
        }
    }
}

impl Config {
    /// The UI is trusted to be ours, not to be right: bad numbers would reach ffmpeg.
    pub fn clamp(mut self) -> Self {
        self.seconds = self.seconds.clamp(5, 600);
        self.long_seconds = self.long_seconds.clamp(5, 600);
        self.before = self.before.clamp(3, 120);
        self.after = self.after.clamp(0, 30);
        self.fps = self.fps.clamp(15, 120);
        if self.height > 0 {
            self.height = self.height.clamp(420, 2160);
        }
        self.quality = self.quality.min(2);
        let arcade: &[&str] = if self.arcade { &["deathmatch", "hurm", "spikerush", "other"] } else { &[] };
        self.valorant_modes.get_or_insert_with(|| ["competitive", "unrated", "swiftplay"].iter().chain(arcade).map(|m| m.to_string()).collect());
        self.lengths.values_mut().filter(|s| **s > 0).for_each(|s| *s = (*s).clamp(5, 600));
        self
    }

    /// An unknown mode counts as wanted: better one clip too many.
    pub fn valorant_in(&self, mode: &str) -> bool {
        mode.is_empty() || self.valorant_modes.as_ref().is_some_and(|m| m.contains(mode))
    }

    /// How far back the clip key goes in this game. 0: the game is not recorded.
    pub fn reach(&self, game: Option<&str>) -> u32 {
        game.and_then(|g| self.lengths.get(&crate::library::clean(g))).copied().unwrap_or(self.seconds)
    }

    /// Longest clip anything can ask for, including a multi-kill still in progress.
    pub fn buffer_seconds(&self) -> u32 {
        let auto = self.before + self.after + crate::autoclip::STREAK_SECONDS;
        let long = if self.hotkeys.long.is_empty() { 0 } else { self.long_seconds };
        self.seconds.max(long).max(if self.cs2_on || self.valorant_on || self.lol_on { auto } else { 0 })
    }

    /// For H.264 at this height.
    pub fn bitrate(&self, height: u32) -> u64 {
        let pixels = (height * height * 16 / 9) as f64;
        // Motion between frames shrinks as fps rises, so bitrate grows slower than linearly.
        let fps = 60.0 * (self.fps as f64 / 60.0).powf(0.7);
        (pixels * fps * [0.08, 0.16, 0.25][self.quality as usize]) as u64
    }
}

fn file(app: &AppHandle) -> PathBuf {
    app.path().app_config_dir().expect("no config dir").join("config.json")
}

pub fn load(app: &AppHandle) -> Config {
    let path = file(app);
    let mut cfg: Config = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            // Keep the unreadable file: the next save would otherwise destroy it.
            eprintln!("config unreadable, using defaults: {e}");
            let _ = std::fs::rename(&path, path.with_extension("bad.json"));
            Config::default()
        }),
        Err(_) => Config::default(),
    };
    if cfg.folder.as_os_str().is_empty() {
        cfg.folder = app.path().video_dir().or_else(|_| app.path().home_dir()).unwrap_or_default().join("Clips");
    }
    cfg.clamp()
}

pub fn save(app: &AppHandle, cfg: &Config) -> anyhow::Result<()> {
    let path = file(app);
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(cfg)?)?;
    Ok(std::fs::rename(tmp, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_the_first_release_survive() {
        let old = r#"{"seconds":30,"valorantName":"Me","hotkeys":{"clip":"F6","screenshot":"","record":"F10"}}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert_eq!((c.seconds, c.hotkeys.clip.as_str()), (30, "F6"));
        assert_eq!(c.hotkeys.long, "Shift+F8");
        assert_eq!(c.buffer_seconds(), 74);
    }

    #[test]
    fn valorant_modes_follow_the_old_switch() {
        let modes = |json: &str| {
            let c = serde_json::from_str::<Config>(json).unwrap().clamp();
            ["", "swiftplay", "deathmatch", "hurm"].map(|m| c.valorant_in(m))
        };
        assert_eq!(modes("{}"), [true, true, false, false]);
        assert_eq!(modes(r#"{"arcade":true}"#), [true; 4]);
        assert_eq!(modes(r#"{"arcade":true,"valorantModes":["hurm"]}"#), [true, false, false, true]);
        assert_eq!(modes(r#"{"valorantModes":[]}"#), [true, false, false, false], "all off stays off");
    }

    #[test]
    fn single_games_have_their_own_length() {
        let c = Config { lengths: [("Hades".into(), 9999), ("NieR Automata".into(), 30), ("Wallpaper".into(), 0)].into(), ..Default::default() }.clamp();
        assert_eq!(["Hades", "NieR:Automata", "Wallpaper", "VALORANT"].map(|g| c.reach(Some(g))), [600, 30, 0, 15]);
        assert_eq!(c.reach(None), 15);
    }
}
