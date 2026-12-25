//! Clips on disk: <folder>/<Game>/<Clips|Screenshots|Recordings>/<what> <date>.<ext>
//! The folders are the database; nothing breaks when files are moved by hand.
use crate::{App, recorder, sys};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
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
pub fn clean(name: &str) -> String {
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
    let game = app.game.lock().unwrap().as_ref().map_or("Desktop".into(), |g| g.name.clone());
    file_for(app, &game, kind, label, ext)
}

fn file_for(app: &App, game: &str, kind: &str, label: &str, ext: &str) -> Result<PathBuf> {
    let game = clean(game);
    let dir = app.cfg.read().unwrap().folder.join(game).join(kind);
    fs::create_dir_all(&dir).with_context(|| format!("Cannot write to {}", dir.display()))?;
    Ok(unused(&dir, &format!("{} {}", clean(label), chrono::Local::now().format("%Y-%m-%d %H-%M-%S")), ext))
}

/// Keeps the icon of a game for the window. Games are only running now and then, their clips are always there.
pub fn keep_icon(app: &App, game: &sys::Game) -> Result<()> {
    let out = app.cache.join("icons").join(clean(&game.name) + ".ico");
    if !out.exists() {
        fs::create_dir_all(out.parent().unwrap())?;
        fs::write(out, sys::icon(game.pid).context("no icon")?)?;
    }
    Ok(())
}

/// By folder name of the game.
pub fn icons(app: &App) -> BTreeMap<String, PathBuf> {
    let files = fs::read_dir(app.cache.join("icons")).into_iter().flatten().flatten().map(|f| f.path());
    files.filter_map(|p| Some((p.file_stem()?.to_str()?.to_string(), p))).collect()
}

/// Recordings that never became a mp4. A few hundred kilobytes hold no picture yet.
pub fn raw_recordings(root: &Path) -> Vec<PathBuf> {
    let files = |p: PathBuf| fs::read_dir(p).into_iter().flatten().flatten().map(|f| f.path());
    let raw = |p: &PathBuf| p.extension().is_some_and(|e| e == "ts") && p.metadata().is_ok_and(|m| m.len() > 1_000_000);
    files(root.into()).flat_map(|game| files(game.join("Recordings"))).filter(raw).collect()
}

pub fn list(root: &Path) -> Vec<Item> {
    let dirs = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).collect::<Vec<_>>();
    // Opening thousands of files each time the window comes to the front is slow; most did not change.
    static KNOWN: Mutex<BTreeMap<(PathBuf, u64), (Option<SystemTime>, f64)>> = Mutex::new(BTreeMap::new());
    let mut known = KNOWN.lock().unwrap();
    let mut out = Vec::new();
    for game in dirs(root) {
        for kind in dirs(&game.path()) {
            for f in fs::read_dir(kind.path()).into_iter().flatten().flatten() {
                let path = f.path();
                let video = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
                let image = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("gif"));
                let Ok(meta) = f.metadata() else { continue };
                if !(video || image) || meta.len() == 0 {
                    continue;
                }
                let changed = meta.modified().ok();
                let modified = changed.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                let key = (path.clone(), meta.len());
                let seconds = match known.get(&key) {
                    Some((when, length)) if *when == changed => Some(*length),
                    _ if video => duration(&path).inspect(|d| {
                        known.insert(key, (changed, *d));
                    }),
                    _ => None,
                };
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

/// The files to remove: those from before `cutoff` (ms), then the oldest until the library fits `limit`.
/// Only clips and recordings: the folder may hold videos of someone else. Never favorites, never `newest`.
fn excess(items: &[Item], limit: u64, cutoff: u64, favorites: &BTreeSet<PathBuf>, newest: &Path) -> Vec<PathBuf> {
    let ours: Vec<_> = items.iter().filter(|i| ["Clips", "Recordings", "Screenshots", "GIFs"].contains(&i.kind.as_str())).collect();
    let mut over = ours.iter().map(|i| i.size).sum::<u64>().saturating_sub(limit);
    let removable = |i: &&&Item| ["Clips", "Recordings"].contains(&i.kind.as_str()) && !favorites.contains(&i.path) && i.path != newest;
    // The list has the newest first.
    let mut out = Vec::new();
    for i in ours.iter().rev().filter(removable) {
        if over == 0 && i.time >= cutoff {
            break;
        }
        over = over.saturating_sub(i.size);
        out.push(i.path.clone());
    }
    out
}

/// Removes an auto clip whose moments are all in a newer one, unless the player already marked it.
pub fn replaced(app: &App, old: &Path) {
    if !app.cfg.read().unwrap().favorites.contains(old) && old.exists() {
        if let Err(e) = trash::delete(old) {
            eprintln!("could not replace {}: {e}", old.display());
        }
    }
}

/// Keeps the library within the limits from Settings, by way of the recycle bin.
pub fn tidy(app: &App, newest: &Path) {
    let cfg = app.cfg.read().unwrap().clone();
    if cfg.max_gb > 0 || cfg.max_days > 0 {
        let limit = if cfg.max_gb > 0 { cfg.max_gb as u64 * 1_000_000_000 } else { u64::MAX };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let cutoff = if cfg.max_days > 0 { now.saturating_sub(cfg.max_days as u64 * 86_400_000) } else { 0 };
        for old in excess(&list(&cfg.folder), limit, cutoff, &cfg.favorites, newest) {
            if let Err(e) = trash::delete(&old) {
                eprintln!("{}: {e}", old.display());
            }
        }
    }
}

/// Puts `new` where `old` is, with the date of `old`, which goes to the recycle bin.
pub fn replace(old: &Path, new: &Path) -> Result<()> {
    let time = old.metadata()?.modified()?;
    trash::delete(old)?;
    fs::rename(new, old)?;
    // Only decides the place in the library.
    let _ = fs::File::options().write(true).open(old).and_then(|f| f.set_modified(time));
    Ok(())
}

/// Brings files of the library back from the recycle bin.
pub fn restore(root: &Path, paths: &[PathBuf]) -> Result<()> {
    let mut bin = trash::os_limited::list()?;
    bin.sort_by_key(|i| std::cmp::Reverse(i.time_deleted));
    let mut back = Vec::new();
    for path in paths {
        if !path.starts_with(root) || path.components().any(|c| c == std::path::Component::ParentDir) {
            bail!("Not a file in your library");
        }
        // One folder can be spelled in several ways, "RUNNER~1" for one.
        let folder = path.parent().and_then(|p| p.canonicalize().ok());
        let same = |i: &trash::TrashItem| Some(&*i.name) == path.file_name() && i.original_parent.canonicalize().ok() == folder;
        let at = bin.iter().position(|i| folder.is_some() && same(i)).context("It is no longer in the Recycle Bin")?;
        back.push(bin.remove(at));
    }
    Ok(trash::os_limited::restore_all(back)?)
}

/// The first `limit` bytes of the index of an mp4. Clips have it in front, long recordings at the end. None while the file is still being written.
fn index(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut f = fs::File::open(path).ok()?;
    let (mut at, mut head, mut out) = (0, [0; 16], Vec::new());
    loop {
        f.seek(SeekFrom::Start(at)).ok()?;
        f.read_exact(&mut head).ok()?;
        let size = match u32::from_be_bytes(head[..4].try_into().unwrap()) {
            1 => u64::from_be_bytes(head[8..].try_into().unwrap()),
            n => n as u64,
        };
        if &head[4..8] == b"moov" {
            f.seek(SeekFrom::Start(at)).ok()?;
            f.take(size.min(limit)).read_to_end(&mut out).ok()?;
            return Some(out);
        }
        at = at.checked_add(size).filter(|_| size >= 8)?;
    }
}

fn duration(path: &Path) -> Option<f64> {
    let head = index(path, 4096)?;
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

/// Where the picture of a clip is taken: just before the last kill. None without one.
fn best_moment(length: f64, moments: &[(f32, String)]) -> Option<f64> {
    let last = moments.iter().filter(|m| m.1 != "death" && m.1 != "bookmark").map(|m| m.0 as f64).filter(|ago| *ago <= length).reduce(f64::min)?;
    Some((length - last - 0.3).max(0.0))
}

/// Cached picture of a clip: one frame, or ten side by side for the timeline.
pub fn thumbnail(app: &App, path: &Path, strip: bool) -> Result<PathBuf> {
    let meta = path.metadata()?;
    let mut h = DefaultHasher::new();
    (path, meta.len(), meta.modified()?).hash(&mut h);
    let dir = app.cache.join("thumbs");
    let length = duration(path);
    let best = length.filter(|_| !strip).and_then(|l| best_moment(l, &details(path).ok()?.moments));
    let out = dir.join(format!("{:016x}{}.jpg", h.finish(), if strip { "-strip" } else if best.is_some() { "-best" } else { "" }));
    if !out.exists() {
        fs::create_dir_all(&dir)?;
        let mut c = recorder::ffmpeg();
        let filter = match length {
            // Keyframes only: ten times less to decode.
            Some(d) if strip => {
                c.args(["-skip_frame", "nokey"]);
                // The last keyframe is up to a second before the end.
                format!("fps=10/{:.3}:round=up,scale=128:72,tile=10x1", (d - 1.0).max(0.5))
            }
            _ => {
                c.args(["-ss", &format!("{:.2}", best.unwrap_or(length.unwrap_or(0.0) / 2.0))]);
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
    /// Half speed.
    #[serde(default)]
    slow: bool,
    #[serde(default)]
    gif: bool,
    /// Target size, for chat apps with an upload limit.
    max_mb: Option<f64>,
    /// A new mix: how loud each sound track is, from 0 to 1.
    #[serde(default)]
    volumes: Option<Vec<f32>>,
    /// The part of the picture that was zoomed in on: x, y, width, height from 0 to 1.
    #[serde(default)]
    crop: Option<[f64; 4]>,
    /// Written over the lower part of the picture.
    #[serde(default)]
    text: String,
}

/// Filter that keeps only `crop` and brings it back to the size of the video.
fn zoom([x, y, w, h]: [f64; 4]) -> Result<String> {
    if !(x >= 0.0 && y >= 0.0 && w >= 0.02 && h >= 0.02 && x + w <= 1.001 && y + h <= 1.001) {
        bail!("Nothing to zoom in on");
    }
    let by = w.max(h);
    Ok(format!("crop=trunc(iw*{w:.5}/2)*2:trunc(ih*{h:.5}/2)*2:iw*{x:.5}:ih*{y:.5},scale=trunc(iw/{by:.5}/2)*2:trunc(ih/{by:.5}/2)*2:flags=lanczos,setsar=1"))
}

/// What a clip knows about itself, written into its comment field when it was saved.
#[derive(Serialize, Default)]
pub struct Details {
    /// Seconds before the end, and the event.
    pub moments: Vec<(f32, String)>,
    /// Names of the sound tracks after the mix.
    pub tracks: Vec<String>,
}
const MOMENTS: &str = "clips-moments:";
const TRACKS: &str = "clips-tracks:";

/// ffmpeg options that write the details. The names also go where video editors look for them.
pub fn labels(tracks: &[String], moments: &str) -> Vec<String> {
    let mut v = vec!["-metadata".into(), format!("comment={MOMENTS}{moments};{TRACKS}{};", tracks.join("|"))];
    if !tracks.is_empty() {
        for (i, name) in std::iter::once("Mix").chain(tracks.iter().map(String::as_str)).enumerate() {
            v.extend([format!("-metadata:s:a:{i}"), format!("handler_name={name}")]);
        }
    }
    v
}

pub fn details(path: &Path) -> Result<Details> {
    let head = index(path, 64 << 20).unwrap_or_default();
    let field = |mark: &str| {
        let at = head.windows(mark.len()).position(|w| w == mark.as_bytes()).map_or(head.len(), |at| at + mark.len());
        let end = head[at..].iter().position(|b| *b < b' ' || *b == b';').unwrap_or(0);
        String::from_utf8_lossy(&head[at..at + end]).into_owned()
    };
    Ok(Details {
        moments: field(MOMENTS).split(',').filter_map(|m| m.split_once('=')).filter_map(|(t, id)| Some((t.parse().ok()?, id.into()))).collect(),
        tracks: field(TRACKS).split('|').filter(|t| !t.is_empty()).map(Into::into).collect(),
    })
}

/// Every sound track as a file of its own, because the window can only play the first one of a video.
pub fn split_tracks(app: &App, path: &Path) -> Result<Vec<PathBuf>> {
    let dir = app.cache.join("tracks");
    let _ = fs::remove_dir_all(&dir); // from the last clip
    fs::create_dir_all(&dir)?;
    let id = chrono::Local::now().timestamp_millis();
    let out: Vec<_> = (1..=details(path)?.tracks.len()).map(|n| dir.join(format!("{id}-{n}.m4a"))).collect();
    let mut c = recorder::ffmpeg();
    c.arg("-i").arg(path);
    for (n, file) in out.iter().enumerate() {
        c.args(["-map", &format!("0:a:{}", n + 1), "-c", "copy"]).arg(file);
    }
    recorder::run(c)?;
    Ok(out)
}

pub fn export(path: &Path, e: &Export) -> Result<PathBuf> {
    let length = e.end - e.start;
    if !(e.start >= 0.0 && length >= 0.1) {
        bail!("The selection is too short");
    }
    if e.gif && length > 20.0 {
        bail!("GIFs can be 20 seconds at most. Shorten the selection.");
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let what = if e.gif { "gif" } else if e.slow { "slow" } else if e.vertical { "vertical" } else if e.max_mb.is_some() { "small" } else if e.crop.is_some() { "zoom" } else if !e.text.is_empty() { "text" } else if e.volumes.is_some() { "mix" } else { "edit" };
    let folder = path.parent().context("no folder")?;
    let out = if e.gif {
        let gifs = folder.with_file_name("GIFs");
        fs::create_dir_all(&gifs)?;
        unused(&gifs, &stem, "gif")
    } else {
        unused(folder, &format!("{stem} {what}"), "mp4")
    };
    let zoomed = e.crop.map(zoom).transpose()?;
    let mut c = recorder::ffmpeg();
    // The text goes through a file, and its folder is where ffmpeg runs: nothing the player types can end up in the filter.
    let words = std::env::temp_dir().join(format!("clips-text-{}", chrono::Local::now().timestamp_micros()));
    let caption = (!e.text.is_empty()).then(|| {
        c.current_dir(std::env::temp_dir());
        let font = if cfg!(windows) { "fontfile='C\\:/Windows/Fonts/segoeuib.ttf':" } else { "" };
        let name = words.file_name().unwrap().to_string_lossy();
        format!("drawtext={font}textfile={name}:expansion=none:fontcolor=white:borderw=3:bordercolor=black@0.8:fontsize=min(h/12\\,w/16):x=(w-tw)/2:y=h*0.82-th/2")
    });
    if caption.is_some() {
        fs::write(&words, e.text.lines().next().unwrap_or("").chars().take(60).collect::<String>())?;
    }
    c.args(["-ss", &format!("{:.3}", e.start), "-to", &format!("{:.3}", e.end), "-i"]).arg(path);
    let was = details(path).unwrap_or_default();
    let speed = if e.slow { 2.0 } else { 1.0 };
    let from_end = duration(path).unwrap_or(e.end) - e.end;
    let moments = was.moments.iter().map(|(ago, id)| ((*ago as f64 - from_end) * speed, id)).filter(|(ago, _)| (0.0..=length * speed).contains(ago));
    let moments = moments.map(|(ago, id)| format!("{ago:.2}={id}")).collect::<Vec<_>>().join(",");
    let mut tracks = Vec::new();
    c.args(["-map_metadata", "-1"]);
    let sound = !e.mute && !e.gif;
    let slow_sound = e.slow && sound && has_sound(path);
    let remix = e.volumes.as_ref().filter(|v| sound && !v.is_empty());
    if let Some(volumes) = remix {
        let each: String = volumes.iter().enumerate().map(|(i, v)| format!("[0:a:{}]volume={:.2}[a{i}];", i + 1, v.clamp(0.0, 2.0))).collect();
        let all: String = (0..volumes.len()).map(|i| format!("[a{i}]")).collect();
        let slow = if slow_sound { ",atempo=0.5" } else { "" };
        c.args(["-filter_complex", &format!("{each}{all}amix=inputs={}:normalize=0{slow}[a]", volumes.len()), "-map", "0:v:0", "-map", "[a]"]);
    } else if slow_sound {
        c.args(["-af", "atempo=0.5"]);
    }
    if e.gif {
        // Its own color table is what keeps a GIF from looking like one.
        let speed = zoomed.into_iter().chain(caption).map(|f| f + ",").collect::<String>() + if e.slow { "setpts=2*PTS," } else { "" };
        c.args(["-vf", &format!("{speed}fps=15,scale=480:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=3")]);
    } else if e.vertical || e.slow || e.max_mb.is_some() || zoomed.is_some() || caption.is_some() {
        // Edits happen after the game, so quality per megabyte beats GPU speed here.
        c.args(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k"]);
        let mut filters: Vec<String> = zoomed.into_iter().collect();
        let length = if e.slow { length * 2.0 } else { length };
        if e.slow {
            filters.push("setpts=2*PTS".to_string());
        }
        if e.vertical {
            filters.push("crop=trunc(ih*9/32)*2:ih".to_string());
        }
        filters.extend(caption);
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
        c.args(["-c:v", "copy"]);
        if remix.is_some() {
            c.args(["-c:a", "aac", "-b:a", "192k"]);
        } else {
            c.args(["-map", "0:v:0", "-c:a", "copy"]);
            if sound {
                c.args(["-map", "0:a?"]);
                tracks = was.tracks;
            }
        }
    }
    if e.mute || e.gif {
        c.arg("-an");
    }
    if !e.gif {
        c.args(labels(&tracks, &moments)).args(["-movflags", "+faststart"]);
    }
    let done = render(c, out);
    let _ = fs::remove_file(words);
    done
}

/// Runs an edit out of the game's way and leaves nothing half-written behind.
fn render(mut c: Command, out: PathBuf) -> Result<PathBuf> {
    c.arg(&out);
    sys::low_priority(&mut c);
    if let Err(e) = recorder::run(c) {
        let _ = fs::remove_file(&out);
        return Err(e);
    }
    Ok(out)
}

fn has_sound(path: &Path) -> bool {
    index(path, 64 << 20).is_some_and(|i| i.windows(4).any(|w| w == b"soun"))
}

/// One frame of a clip as a screenshot of the same game.
pub fn frame(path: &Path, at: f64, crop: Option<[f64; 4]>) -> Result<PathBuf> {
    let shots = path.parent().context("no folder")?.with_file_name("Screenshots");
    fs::create_dir_all(&shots)?;
    let out = unused(&shots, &path.file_stem().unwrap_or_default().to_string_lossy(), "png");
    let mut c = recorder::ffmpeg();
    c.args(["-ss", &format!("{:.3}", at.max(0.0)), "-i"]).arg(path).args(["-frames:v", "1"]);
    if let Some(crop) = crop {
        c.args(["-vf", &zoom(crop)?]);
    }
    render(c, out)
}

/// Any sound file as the wav Windows can play, at most five seconds.
pub fn convert_sound(from: &Path, to: &Path) -> Result<()> {
    if !from.is_file() {
        bail!("That file no longer exists");
    }
    fs::create_dir_all(to.parent().context("no folder")?)?;
    let new = to.with_extension("new.wav");
    let mut c = recorder::ffmpeg();
    c.arg("-i").arg(from).args(["-map", "0:a:0", "-t", "5", "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2"]);
    render(c, new.clone()).context("This file has no sound that can be used")?;
    Ok(fs::rename(new, to)?)
}

/// Several clips, one after the other, as one 1080p video. `tight` keeps only the action of each.
pub fn montage(app: &App, paths: &[PathBuf], tight: bool, music: Option<&Path>) -> Result<PathBuf> {
    if !(2..=30).contains(&paths.len()) {
        bail!("Choose 2 to 30 clips");
    }
    let game_of = |p: &PathBuf| p.ancestors().nth(2).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    let game = game_of(&paths[0]).filter(|g| paths.iter().all(|p| game_of(p).as_ref() == Some(g)));
    let out = file_for(app, game.as_deref().unwrap_or("Mixed"), "Clips", "Montage", "mp4")?;
    render(montage_command(paths, tight, music)?, out)
}

/// The part of a clip from just before its first kill to just after its last.
fn action(length: f64, moments: &[(f32, String)]) -> (f64, f64) {
    let kills = || moments.iter().filter(|m| m.1 != "death").map(|m| length - m.0 as f64).filter(|at| (0.0..=length).contains(at));
    let (first, last) = (kills().fold(length, f64::min), kills().fold(0.0, f64::max));
    if first > last { (0.0, length) } else { ((first - 3.0).max(0.0), (last + 2.0).min(length)) }
}

fn montage_command(paths: &[PathBuf], tight: bool, music: Option<&Path>) -> Result<Command> {
    let mut c = recorder::ffmpeg();
    let (mut graph, mut pads) = (String::new(), String::new());
    for (i, p) in paths.iter().enumerate() {
        let length = duration(p).context("Only videos can go into a montage")?;
        let (start, end) = if tight { action(length, &details(p)?.moments) } else { (0.0, length) };
        let length = end - start;
        c.args(["-ss", &format!("{start:.3}"), "-t", &format!("{length:.3}"), "-i"]).arg(p);
        graph += &format!(
            "[{i}:v]scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:-1:-1,setsar=1,fps=60,format=yuv420p[v{i}];"
        );
        // Muted copies have no sound track, and joining needs one from every clip.
        graph += &if has_sound(p) {
            format!("[{i}:a]aresample=48000,aformat=channel_layouts=stereo[a{i}];")
        } else {
            format!("anullsrc=r=48000:cl=stereo:d={length:.3}[a{i}];")
        };
        pads += &format!("[v{i}][a{i}]");
    }
    let n = paths.len();
    graph += &format!("{pads}concat=n={n}:v=1:a=1[v][{}]", if music.is_some() { "game" } else { "a" });
    if let Some(music) = music {
        c.args(["-stream_loop", "-1", "-i"]).arg(music);
        graph += &format!(";[{n}:a:0]aresample=48000,aformat=channel_layouts=stereo,volume=0.4[music];[game][music]amix=duration=first:normalize=0,alimiter=level=0[a]");
    }
    c.args(["-filter_complex", &graph, "-map", "[v]", "-map", "[a]"]);
    c.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-c:a", "aac", "-b:a", "192k", "-map_metadata", "-1", "-movflags", "+faststart"]);
    Ok(c)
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

    #[test]
    fn action_is_from_first_to_last_kill() {
        let at = |m: &[(f32, &str)]| action(30.0, &m.iter().map(|(t, id)| (*t, id.to_string())).collect::<Vec<_>>());
        assert_eq!(at(&[(20.0, "kill"), (14.0, "kill"), (14.0, "double"), (5.0, "death")]), (7.0, 18.0));
        assert_eq!(at(&[(29.0, "kill"), (0.5, "kill")]), (0.0, 30.0));
        assert_eq!(at(&[]), (0.0, 30.0));
        assert_eq!(at(&[(5.0, "death")]), (0.0, 30.0));
        assert_eq!(at(&[(40.0, "kill")]), (0.0, 30.0), "from before the clip");
    }

    #[test]
    fn picture_shows_the_last_kill() {
        let at = |m: &[(f32, &str)]| best_moment(20.0, &m.iter().map(|(t, id)| (*t, id.to_string())).collect::<Vec<_>>());
        assert_eq!(at(&[(9.0, "kill"), (4.0, "kill"), (4.0, "double"), (1.0, "death"), (0.5, "bookmark")]), Some(15.7));
        assert_eq!(at(&[(20.0, "kill")]), Some(0.0));
        assert_eq!(at(&[(1.0, "death"), (30.0, "kill")]), None);
    }

    #[test]
    fn only_old_clips_make_room() {
        let item = |kind: &str, n: u64| Item { path: format!("{kind}{n}").into(), name: String::new(), game: String::new(), kind: kind.into(), size: 10, time: n, seconds: None };
        let items = [item("Clips", 9), item("Recordings", 8), item("Films", 7), item("Screenshots", 6), item("Clips", 5), item("Clips", 4), item("Clips", 3)];
        let gone = |limit| excess(&items, limit, 0, &[PathBuf::from("Clips4")].into(), Path::new("Clips9"));
        assert!(gone(60).is_empty());
        assert_eq!(gone(45), [PathBuf::from("Clips3"), "Clips5".into()]);
        assert_eq!(gone(0), [PathBuf::from("Clips3"), "Clips5".into(), "Recordings8".into()]);
        let old = |cutoff, newest: &str| excess(&items, u64::MAX, cutoff, &[PathBuf::from("Clips4")].into(), Path::new(newest));
        assert_eq!(old(8, "Clips9"), [PathBuf::from("Clips3"), "Clips5".into()], "not the favorite, the film or the screenshot");
        assert_eq!(old(99, "Clips9"), [PathBuf::from("Clips3"), "Clips5".into(), "Recordings8".into()]);
        assert!(old(0, "Clips9").is_empty());
    }

    /// Runs the real ffmpeg: capture stream in, clip out, edits out of that.
    #[test]
    fn clip_and_edit_round_trip() {
        let dir = std::env::temp_dir().join(format!("clips-lib-{}", std::process::id()));
        let folder = dir.join("Game/Clips");
        fs::create_dir_all(&folder).unwrap();
        let ts = dir.join("in.ts");
        let mut c = recorder::ffmpeg();
        c.args(["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=6", "-f", "lavfi", "-i", "sine=d=6", "-f", "lavfi", "-i", "sine=f=900:d=6"]);
        c.args(["-map", "0", "-map", "1", "-map", "1", "-map", "2", "-c:v", "libx264", "-preset", "ultrafast", "-g", "30", "-c:a", "aac"]).arg(&ts);
        recorder::run(c).unwrap();
        let clip = folder.join("Clip.mp4");
        let names = ["Game", "Müsic"].map(String::from);
        recorder::remux(|w| std::io::copy(&mut fs::File::open(&ts)?, w).map(drop), &clip, &labels(&names, "4.5=kill,2.25=double")).unwrap();
        assert_eq!(details(&clip).unwrap().tracks, names);
        assert_eq!(details(&clip).unwrap().moments, [(4.5, "kill".to_string()), (2.25, "double".to_string())]);
        assert!((duration(&clip).unwrap() - 6.0).abs() < 0.2);
        assert!(index(&clip, 8).is_some() && fs::read(&clip).unwrap()[..4096].windows(4).all(|w| w != b"moov"), "like a recording: the index at the end");

        let cut = || Export { start: 1.5, end: 3.5, vertical: false, mute: false, slow: false, gif: false, max_mb: None, volumes: None, crop: None, text: String::new() };
        let a = export(&clip, &cut()).unwrap();
        assert!((duration(&a).unwrap() - 2.0).abs() < 0.15, "{:?}", duration(&a));
        let kept = details(&a).unwrap();
        assert_eq!(kept.tracks, names);
        assert!(kept.moments.len() == 1 && kept.moments[0].1 == "kill" && (kept.moments[0].0 - 2.0).abs() < 0.1, "{:?}", kept.moments);
        // The second sound alone, at normal speed and slow. Loudness of the first one says if it is gone.
        for slow in [false, true] {
            let remix = export(&clip, &Export { volumes: Some(vec![0.0, 1.0]), slow, ..cut() }).unwrap();
            let mut c = recorder::ffmpeg();
            c.args(["-loglevel", "info", "-i"]).arg(&remix).args(["-af", "bandpass=f=900:w=20,volumedetect", "-f", "null", "-"]);
            let heard = String::from_utf8_lossy(&c.output().unwrap().stderr).into_owned();
            let mean: f32 = heard.split("mean_volume: ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
            assert!(slow || mean > -30.0, "{mean} dB");
            assert_eq!(heard.matches("Audio: aac").count(), 1);
            assert!((duration(&remix).unwrap() - if slow { 4.0 } else { 2.0 }).abs() < 0.2);
            fs::remove_file(remix).unwrap();
        }
        let zoomed = export(&clip, &Export { crop: Some([0.5, 0.25, 0.25, 0.25]), ..cut() }).unwrap();
        let info = recorder::ffmpeg().args(["-loglevel", "info", "-i"]).arg(&zoomed).output().unwrap();
        assert!(String::from_utf8_lossy(&info.stderr).contains("640x360"), "zoomed in, same size");
        fs::remove_file(zoomed).unwrap();
        assert!(export(&clip, &Export { crop: Some([0.9, 0.0, 0.5, 0.5]), ..cut() }).is_err());
        let small = export(&clip, &Export { vertical: true, mute: true, max_mb: Some(0.2), ..cut() }).unwrap();
        assert!(small.metadata().unwrap().len() < 200_000);

        let wav = dir.join("own/sound.wav");
        convert_sound(&clip, &wav).unwrap();
        assert_eq!(wav.metadata().unwrap().len() / 100_000, 9, "five seconds of 48 kHz stereo");
        assert!(convert_sound(&small, &wav).is_err() && wav.exists(), "a bad file must not remove the old sound");

        assert!(has_sound(&clip) && !has_sound(&small));
        for path in [&clip, &small] {
            let slow = export(path, &Export { slow: true, vertical: false, mute: false, max_mb: None, start: 0.0, end: 1.5, gif: false, volumes: None, crop: None, text: String::new() }).unwrap();
            assert!((duration(&slow).unwrap() - 3.0).abs() < 0.2, "{:?}", duration(&slow));
            fs::remove_file(slow).unwrap();
        }
        let gif = export(&clip, &Export { gif: true, vertical: false, mute: false, slow: false, max_mb: None, start: 0.0, end: 1.0, volumes: None, crop: None, text: String::new() }).unwrap();
        assert!(gif.ends_with("Game/GIFs/Clip.gif") && gif.metadata().unwrap().len() > 1000);
        let shot = frame(&clip, 5.95, Some([0.0, 0.0, 0.5, 0.5])).unwrap();
        assert!(shot.ends_with("Game/Screenshots/Clip.png"));
        // One clip with sound, one without, different shapes.
        let joined = render(montage_command(&[clip.clone(), small.clone()], false, None).unwrap(), dir.join("joined.mp4")).unwrap();
        assert!((duration(&joined).unwrap() - 8.0).abs() < 0.3, "{:?}", duration(&joined));
        // The music is only one second long and has to repeat.
        let mut c = recorder::ffmpeg();
        c.args(["-f", "lavfi", "-i", "sine=f=3000:d=1"]).arg(dir.join("music.wav"));
        recorder::run(c).unwrap();
        let joined = render(montage_command(&[clip.clone(), clip.clone(), small.clone()], true, Some(&dir.join("music.wav"))).unwrap(), dir.join("tight.mp4")).unwrap();
        assert!((duration(&joined).unwrap() - 13.5).abs() < 0.2, "{:?}", duration(&joined));
        let mut c = recorder::ffmpeg();
        c.args(["-loglevel", "info", "-ss", "8", "-i"]).arg(&joined).args(["-af", "bandpass=f=3000:w=20,volumedetect", "-f", "null", "-"]);
        let heard = String::from_utf8_lossy(&c.output().unwrap().stderr).into_owned();
        assert!(heard.split("mean_volume: ").nth(1).unwrap().split(' ').next().unwrap().parse::<f32>().unwrap() > -40.0, "{heard}");
        // Bright pixels where the text goes: some with it, none without. The words try to break out of the filter.
        let white = |text: &str| {
            let out = export(&clip, &Export { text: text.into(), crop: Some([0.0, 0.0, 1.0, 1.0]), ..cut() }).unwrap();
            let rgb = recorder::ffmpeg().arg("-i").arg(&out).args(["-frames:v", "1", "-vf", "crop=iw:ih/8:0:ih*0.76", "-f", "rawvideo", "-pix_fmt", "gray", "-"]).output().unwrap().stdout;
            fs::remove_file(out).unwrap();
            rgb.iter().filter(|p| **p > 250).count()
        };
        let (none, some) = (white(""), white("it's 100%, \\ [x]: ünd=1;"));
        assert!(some > none + 200, "{none} {some}");
        // Wine has no recycle bin.
        let spare = folder.join("spare.mp4");
        fs::copy(&small, &spare).unwrap();
        if trash::delete(&spare).is_ok() {
            assert!(restore(&dir.join("Other"), std::slice::from_ref(&spare)).is_err(), "only from the library");
            restore(&dir, std::slice::from_ref(&spare)).unwrap();
            assert!(spare.exists());
            let (time, new) = (spare.metadata().unwrap().modified().unwrap(), dir.join("new.mp4"));
            fs::copy(&a, &new).unwrap();
            replace(&spare, &new).unwrap();
            assert!(!new.exists() && spare.metadata().unwrap().modified().unwrap() == time);
            assert_eq!(spare.metadata().unwrap().len(), a.metadata().unwrap().len());
        }
        // Another video under the same name: its length must not come from the last look.
        let length = |dir: &Path| list(dir).into_iter().find(|i| i.path == spare).and_then(|i| i.seconds).unwrap();
        fs::copy(&small, &spare).unwrap();
        assert_eq!((length(&dir), length(&dir)), (duration(&small).unwrap(), duration(&small).unwrap()));
        fs::copy(&a, &spare).unwrap();
        assert_eq!(length(&dir), duration(&a).unwrap());
        assert_ne!(duration(&a), duration(&small));
        fs::remove_file(&spare).unwrap();
        fs::remove_dir_all(dir.join("Game/GIFs")).unwrap();
        fs::remove_dir_all(dir.join("Game/Screenshots")).unwrap();

        let names: Vec<_> = list(&dir).into_iter().map(|i| (i.game, i.kind)).collect();
        assert_eq!(names, vec![("Game".to_string(), "Clips".to_string()); 3]);
        let moved = rename(&a, "Best: ever").unwrap();
        assert!(moved.ends_with("Best  ever.mp4") && moved.exists());
        assert!(rename(&moved, "Clip").is_err(), "must not overwrite");
        fs::remove_dir_all(dir).unwrap();
    }
}
