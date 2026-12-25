//! How your matches went, as far as the games tell: one line each in a file.
use crate::{App, sys};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf};
use tauri::{Emitter, Manager};

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Recap {
    pub game: String,
    /// When it ended, in milliseconds.
    pub time: i64,
    pub map: Option<String>,
    /// Rounds won and lost.
    pub score: Option<(u64, u64)>,
    /// None: a draw.
    pub won: Option<bool>,
    /// Kills, deaths and assists.
    pub kda: Option<[u64; 3]>,
}

impl Recap {
    pub fn rounds(game: &str, map: Option<String>, score: (u64, u64), kda: Option<[u64; 3]>) -> Recap {
        Recap { game: game.into(), map, score: Some(score), won: (score.0 != score.1).then_some(score.0 > score.1), kda, ..Default::default() }
    }

    /// "Victory 13–9 on Mirage", "21 kills, 14 deaths, 5 assists"
    fn text(&self) -> (String, String) {
        let mut title = self.won.map_or("Draw", |w| if w { "Victory" } else { "Defeat" }).to_string();
        if let Some((a, b)) = self.score {
            title += &format!(" {a}–{b}");
        }
        if let Some(map) = &self.map {
            title += &format!(" on {map}");
        }
        (title, self.kda.map_or(self.game.clone(), |[k, d, a]| format!("{k} kills, {d} deaths, {a} assists")))
    }
}

fn file(app: &App) -> PathBuf {
    app.handle.path().app_config_dir().unwrap_or_default().join("matches.jsonl")
}

/// A match has ended.
pub fn add(app: &App, recap: Recap) {
    let recap = Recap { time: chrono::Local::now().timestamp_millis(), ..recap };
    let write = || -> Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file(app))?;
        Ok(f.write_all(format!("{}\n", serde_json::to_string(&recap)?).as_bytes())?)
    };
    if let Err(e) = write() {
        eprintln!("match not written down: {e:#}");
    }
    if app.cfg.read().unwrap().popup {
        let (title, text) = recap.text();
        sys::popup(title, text);
    }
    let _ = app.handle.emit("match", ());
}

pub fn list(app: &App) -> Vec<Recap> {
    std::fs::read_to_string(file(app)).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_it_went() {
        let text = |r: Recap| r.text();
        assert_eq!(text(Recap::rounds("Counter-Strike 2", Some("Mirage".into()), (13, 9), Some([21, 14, 5]))), ("Victory 13–9 on Mirage".into(), "21 kills, 14 deaths, 5 assists".into()));
        assert_eq!(text(Recap::rounds("VALORANT", None, (12, 12), None)), ("Draw 12–12".into(), "VALORANT".into()));
        assert_eq!(text(Recap { won: Some(false), ..Default::default() }).0, "Defeat");
    }
}
