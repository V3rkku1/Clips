//! Clips on disk: <folder>/<Game>/<Clips|Screenshots|Recordings>/<what> <date>.<ext>
//! The folders are the database; nothing breaks when files are moved by hand.
use crate::{App, recorder, sys};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Serialize)]
pub struct Item {
    path: PathBuf,
    name: String,
    game: String,
    kind: String,
    size: u64,
    time: u64,
    seconds: Option<f64>,
}

/// Safe as a Windows file or folder name.
fn clean(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { ' ' } else { c }).collect();
    s.trim().trim_end_matches([' ', '.']).chars().take(120).collect()
}

fn unused(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") }))
        .find(|p| !p.exists())
        .unwrap()
}

pub fn new_file(app: &App, kind: &str, label: &str, ext: &str) -> Result<PathBuf> {
    let game = app.game.lock().unwrap().as_ref().map_or("Desktop".into(), |g| clean(&g.name));
    let dir = app.cfg.read().unwrap().folder.join(game).join(kind);
    fs::create_dir_all(&dir).with_context(|| format!("Cannot write to {}", dir.display()))?;
    Ok(unused(&dir, &format!("{} {}", clean(label), chrono::Local::now().format("%Y-%m-%d %H-%M-%S")), ext))
}

pub fn list(root: &Path) -> Vec<Item> {
    let dirs = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).collect::<Vec<_>>();
    let mut out = Vec::new();
    for game in dirs(root) {
        for kind in dirs(&game.path()) {
            for f in fs::read_dir(kind.path()).into_iter().flatten().flatten() {
                let path = f.path();
                let video = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
                let image = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
                let Ok(meta) = f.metadata() else { continue };
                if !(video || image) || meta.len() == 0 {
                    continue;
                }
                let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                let seconds = if video { duration(&path) } else { None };
                // An mp4 without a header is still being written.
                if video && seconds.is_none() {
                    continue;
                }
                out.push(Item {
                    name: path.file_stem().unwrap_or_default().to_string_lossy().into(),
                    game: game.file_name().to_string_lossy().into(),
                    kind: kind.file_name().to_string_lossy().into(),
                    size: meta.len(),
                    time: modified.map_or(0, |d| d.as_millis() as u64),
                    seconds,
                    path,
                });
            }
        }
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.time));
    out
}

/// Length from the mp4 header, which `+faststart` puts at the front of the file.
fn duration(path: &Path) -> Option<f64> {
    let mut head = Vec::new();
    fs::File::open(path).ok()?.take(4096).read_to_end(&mut head).ok()?;
    let at = head.windows(4).position(|w| w == b"mvhd")? + 4;
    let int = |o: usize, n: usize| Some(head.get(at + o..at + o + n)?.iter().fold(0u64, |a, b| a << 8 | *b as u64));
    let (scale, length) = if head.get(at)? == &1 { (int(20, 4)?, int(24, 8)?) } else { (int(12, 4)?, int(16, 4)?) };
    (scale > 0).then(|| length as f64 / scale as f64)
}

/// Refuses anything the UI should not be able to touch.
pub fn owned(app: &App, path: &Path) -> Result<PathBuf> {
    let root = app.cfg.read().unwrap().folder.canonicalize()?;
    let real = path.canonicalize().context("That file no longer exists")?;
    if !real.starts_with(root) || !real.is_file() {
        bail!("Not a file in your library");
    }
    Ok(path.to_path_buf())
}

/// Cached picture of a clip: one frame, or ten side by side for the timeline.
pub fn thumbnail(app: &App, path: &Path, strip: bool) -> Result<PathBuf> {
    let meta = path.metadata()?;
    let mut h = DefaultHasher::new();
    (path, meta.len(), meta.modified()?).hash(&mut h);
    let dir = app.cache.join("thumbs");
    let out = dir.join(format!("{:016x}{}.jpg", h.finish(), if strip { "-strip" } else { "" }));
    if !out.exists() {
        fs::create_dir_all(&dir)?;
        let mut c = recorder::ffmpeg();
        let length = duration(path);
        let filter = match length {
            // Keyframes only: ten times less to decode.
            Some(d) if strip => {
                c.args(["-skip_frame", "nokey"]);
                // The last keyframe is up to a second before the end.
                format!("fps=10/{:.3}:round=up,scale=128:72,tile=10x1", (d - 1.0).max(0.5))
            }
            _ => {
                c.args(["-ss", &format!("{:.2}", length.unwrap_or(0.0) / 2.0)]);
                "scale=640:-2".into()
            }
        };
        c.arg("-i").arg(path).args(["-frames:v", "1", "-vf", &filter, "-q:v", "4"]).arg(&out);
        sys::low_priority(&mut c);
        recorder::run(c)?;
    }
    Ok(out)
}

pub fn rename(path: &Path, name: &str) -> Result<PathBuf> {
    let name = clean(name);
    if name.is_empty() {
        bail!("Enter a name");
    }
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let to = path.with_file_name(format!("{name}.{ext}"));
    if to != path {
        // Renaming only the case is the same file on Windows.
        if to.exists() && !to.to_string_lossy().eq_ignore_ascii_case(&path.to_string_lossy()) {
            bail!("A file with that name already exists");
        }
        fs::rename(path, &to)?;
    }
    Ok(to)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Export {
    start: f64,
    end: f64,
    vertical: bool,
    mute: bool,
    /// Target size, for chat apps with an upload limit.
    max_mb: Option<f64>,
}

pub fn export(path: &Path, e: &Export) -> Result<PathBuf> {
    let length = e.end - e.start;
    if !(e.start >= 0.0 && length >= 0.1) {
        bail!("The selection is too short");
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let what = if e.vertical { "vertical" } else if e.max_mb.is_some() { "small" } else { "edit" };
    let out = unused(path.parent().context("no folder")?, &format!("{stem} {what}"), "mp4");
    let mut c = recorder::ffmpeg();
    c.args(["-ss", &format!("{:.3}", e.start), "-to", &format!("{:.3}", e.end), "-i"]).arg(path);
    if e.vertical || e.max_mb.is_some() {
        // Edits happen after the game, so quality per megabyte beats GPU speed here.
        c.args(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k"]);
        let mut filters = Vec::new();
        if e.vertical {
            filters.push("crop=trunc(ih*9/32)*2:ih".to_string());
        }
        if let Some(mb) = e.max_mb {
            let kbit = (mb * 8000.0 * 0.92 / length - 96.0).max(100.0);
            let height = if kbit > 4000.0 { 1080 } else if kbit > 1500.0 { 720 } else { 480 };
            filters.push(format!("scale=-2:'min({height},ih)',fps='min(60,source_fps)'"));
            c.args(["-b:v", &format!("{kbit:.0}k"), "-maxrate", &format!("{kbit:.0}k"), "-bufsize", &format!("{kbit:.0}k")]);
        } else {
            c.args(["-crf", "20"]);
        }
        c.args(["-vf", &filters.join(",")]);
    } else {
        // Copying keeps quality and takes no time; the mp4 edit list hides frames before the cut.
        c.args(["-c", "copy"]);
    }
    if e.mute {
        c.arg("-an");
    }
    c.args(["-movflags", "+faststart"]).arg(&out);
    sys::low_priority(&mut c);
    if let Err(e) = recorder::run(c) {
        let _ = fs::remove_file(&out);
        return Err(e);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe() {
        assert_eq!(clean("a/b: \"c\"?."), "a b   c");
        assert_eq!(clean("..\\..\\x"), ".. .. x");
        assert_eq!(clean(".."), "");
    }

    /// Runs the real ffmpeg: capture stream in, clip out, edits out of that.
    #[test]
    fn clip_and_edit_round_trip() {
        let dir = std::env::temp_dir().join(format!("clips-lib-{}", std::process::id()));
        let folder = dir.join("Game/Clips");
        fs::create_dir_all(&folder).unwrap();
        let ts = dir.join("in.ts");
        let mut c = recorder::ffmpeg();
        c.args(["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=6", "-f", "lavfi", "-i", "sine=d=6", "-c:v", "libx264", "-preset", "ultrafast", "-g", "30", "-c:a", "aac"]).arg(&ts);
        recorder::run(c).unwrap();
        let clip = folder.join("Clip.mp4");
        recorder::remux(|w| std::io::copy(&mut fs::File::open(&ts)?, w).map(drop), &clip).unwrap();
        assert!((duration(&clip).unwrap() - 6.0).abs() < 0.2);

        let cut = Export { start: 1.5, end: 3.5, vertical: false, mute: false, max_mb: None };
        let a = export(&clip, &cut).unwrap();
        assert!((duration(&a).unwrap() - 2.0).abs() < 0.15, "{:?}", duration(&a));
        let small = export(&clip, &Export { vertical: true, mute: true, max_mb: Some(0.2), ..cut }).unwrap();
        assert!(small.metadata().unwrap().len() < 200_000);

        let names: Vec<_> = list(&dir).into_iter().map(|i| (i.game, i.kind)).collect();
        assert_eq!(names, vec![("Game".to_string(), "Clips".to_string()); 3]);
        let moved = rename(&a, "Best: ever").unwrap();
        assert!(moved.ends_with("Best  ever.mp4") && moved.exists());
        assert!(rename(&moved, "Clip").is_err(), "must not overwrite");
        fs::remove_dir_all(dir).unwrap();
    }
}
