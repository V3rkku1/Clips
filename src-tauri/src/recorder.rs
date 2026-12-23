//! Drives ffmpeg: GPU screen capture and encode into the replay ring, clips and screenshots out of it.
use crate::{App, audio, config::Config, library, sys};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Above this the buffer lives on disk instead of in memory.
const MAX_MEMORY: u64 = 1 << 30;

/// Part of a monitor to capture, in physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub adapter: u32,
    pub output: u32,
    pub vendor: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Where the monitor sits on the desktop.
    pub origin: (i32, i32),
}

#[derive(Clone, Debug, PartialEq)]
struct Spec {
    src: Source,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u64,
    cursor: bool,
}

impl Spec {
    /// What decides which encoder works: the GPU, and whether the picture has to be scaled.
    fn kind(&self) -> (u32, bool) {
        (self.src.vendor, (self.src.w, self.src.h) != (self.w, self.h))
    }
}

#[derive(Serialize, Clone, Default, PartialEq)]
pub struct Status {
    pub game: Option<String>,
    pub buffering: bool,
    pub encoder: String,
    pub gpu: bool,
    pub recording: bool,
    pub error: Option<String>,
}

struct Encoder {
    name: &'static str,
    gpu: bool,
    qsv: bool,
    /// Takes the picture as the screen has it and converts the colors by a fixed rule.
    /// The scaler leaves matrix and range to the driver, which can wash colors out.
    rgb: bool,
    args: &'static [&'static str],
}

const NVENC: Encoder = Encoder { name: "h264_nvenc", gpu: true, qsv: false, rgb: false, args: &["-preset", "p4", "-rc", "vbr", "-spatial-aq", "1", "-forced-idr", "1"] };
const AMF: Encoder = Encoder { name: "h264_amf", gpu: true, qsv: false, rgb: false, args: &["-usage", "transcoding", "-quality", "quality", "-rc", "vbr_peak"] };
const QSV: Encoder = Encoder { name: "h264_qsv", gpu: true, qsv: true, rgb: false, args: &["-preset", "faster"] };
const MF: Encoder = Encoder { name: "h264_mf", gpu: true, qsv: false, rgb: false, args: &["-hw_encoding", "1"] };
const X264: Encoder = Encoder { name: "libx264", gpu: false, qsv: false, rgb: false, args: &["-preset", "superfast"] };

/// Set when Direct3D capture does not work at all (no usable GPU): capture through plain Windows calls.
static NO_D3D: AtomicBool = AtomicBool::new(false);

/// Best first. The capture GPU has to do the encoding, so its vendor decides.
fn encoders(vendor: u32) -> Vec<Encoder> {
    match vendor {
        // The second X264 runs with NO_D3D.
        0x10de => vec![Encoder { rgb: true, ..NVENC }, NVENC, MF, X264, X264],
        0x1002 => vec![Encoder { rgb: true, ..AMF }, AMF, MF, X264, X264],
        0x8086 => vec![QSV, MF, X264, X264],
        _ => vec![MF, X264, X264],
    }
}

pub fn even(v: f64) -> u32 {
    ((v / 2.0).round() as u32 * 2).max(2)
}

/// Centered part of `src` with the ratio the game really draws at (cuts baked-in black bars).
fn cut_bars(mut src: Source, aspect: &str) -> Source {
    let ratio = aspect.split_once(':').and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?));
    if let Some(r) = ratio.filter(|r| *r > 0.1 && *r < src.w as f64 / src.h as f64) {
        let w = even(src.h as f64 * r).min(src.w);
        src.x += (src.w - w) / 2;
        src.w = w;
    }
    src
}

fn spec(cfg: &Config, src: Source) -> Spec {
    let src = cut_bars(src, &cfg.aspect);
    let ratio = if cfg.stretch { 16.0 / 9.0 } else { src.w as f64 / src.h as f64 };
    Spec { w: even(cfg.height as f64 * ratio), h: even(cfg.height as f64), src, fps: cfg.fps, bitrate: cfg.bitrate(), cursor: cfg.cursor }
}

/// Adds the screen as a source and returns the start of the filter chain.
/// `input` is how many inputs the command already has.
#[cfg(windows)]
fn grab(c: &mut Command, input: u32, s: &Source, fps: u32, cursor: bool) -> String {
    let cursor = cursor as u8;
    if NO_D3D.load(Ordering::Relaxed) {
        let (x, y) = (s.origin.0 + s.x as i32, s.origin.1 + s.y as i32);
        c.args(["-f", "gdigrab", "-framerate", &fps.to_string(), "-draw_mouse", &cursor.to_string()]);
        c.args(["-offset_x", &x.to_string(), "-offset_y", &y.to_string(), "-video_size", &format!("{}x{}", s.w, s.h), "-i", "desktop"]);
        return format!("[{input}:v]null");
    }
    c.args(["-init_hw_device", &format!("d3d11va=d:{}", s.adapter), "-filter_hw_device", "d"]);
    format!(
        "ddagrab=output_idx={}:framerate={fps}:draw_mouse={cursor}:video_size={}x{}:offset_x={}:offset_y={}",
        s.output, s.w, s.h, s.x, s.y
    )
}

/// Test card, so everything after the capture step runs on a non-Windows dev machine.
#[cfg(not(windows))]
fn grab(_: &mut Command, _: u32, s: &Source, fps: u32, _cursor: bool) -> String {
    format!("testsrc2=size={}x{}:rate={fps},realtime,format=bgra", s.w, s.h)
}

/// Filter that brings frames from the GPU to the CPU, where needed.
fn download() -> &'static str {
    if cfg!(windows) && !NO_D3D.load(Ordering::Relaxed) { "hwdownload,format=bgra," } else { "" }
}

pub fn ffmpeg() -> Command {
    let bundled = std::env::current_exe().ok().map(|p| p.with_file_name("ffmpeg.exe")).filter(|p| p.exists());
    let mut c = Command::new(bundled.unwrap_or_else(|| "ffmpeg".into()));
    c.args(["-hide_banner", "-loglevel", "error", "-nostats", "-y"]);
    sys::hide_console(&mut c);
    c
}

fn capture_command(s: &Spec, enc: &Encoder, audio_start: f64, ts_offset: f64) -> Command {
    let scale = if enc.rgb && !s.kind().1 {
        "setsar=1,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709".into()
    } else if enc.gpu {
        format!(
            // D3D11's default YCbCr matrix is BT.601; untagged frames would claim to be RGB.
            "scale_d3d11=width={}:height={}:format=nv12,setsar=1,setparams=range=tv:colorspace=smpte170m:color_primaries=bt709:color_trc=bt709{}",
            s.w,
            s.h,
            if enc.qsv { ",hwmap=derive_device=qsv,format=qsv" } else { "" }
        )
    } else {
        format!(
            "{}scale={}:{}:out_color_matrix=bt709:out_range=tv,format=yuv420p,setsar=1,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709",
            download(), s.w, s.h
        )
    };
    let mut c = ffmpeg();
    c.args(["-f", "s16le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"]);
    let screen = grab(&mut c, 1, &s.src, s.fps, s.cursor);
    // Audio time 0 is `audio_start`; shift video by however long the capture took to come up,
    // plus the 40 ms every sound waits in the mixer.
    let audio_start = audio_start - 0.04;
    c.args([
        "-filter_complex",
        &format!("{},setpts='PTS+if(eq(N,0),st(0,(time(0)-{audio_start:.3})/TB),ld(0))',{scale}[v]", screen),
        "-map", "[v]", "-map", "0:a", "-c:v", enc.name,
    ]);
    c.args(enc.args);
    c.args([
        "-b:v", &s.bitrate.to_string(),
        "-maxrate", &(s.bitrate * 3 / 2).to_string(),
        "-bufsize", &(s.bitrate * 2).to_string(),
        "-g", &s.fps.to_string(), // one keyframe a second: clips start within 1 s of the request
        "-bf", "0",
        "-bsf:v", "dump_extra=freq=keyframe",
        "-c:a", "aac", "-b:a", "192k",
        "-output_ts_offset", &format!("{ts_offset:.3}"),
        "-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1",
        "-f", "mpegts", "pipe:1",
    ]);
    sys::high_priority(&mut c);
    c
}

struct Session {
    spec: Spec,
    child: Child,
    reader: JoinHandle<()>,
    got_data: Arc<AtomicBool>,
    stderr: Arc<Mutex<String>>,
}

impl Session {
    fn start(app: &Arc<App>, spec: Spec, enc: &Encoder) -> Result<Session> {
        let t0 = Instant::now();
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let mut child = capture_command(&spec, enc, epoch, app.started.elapsed().as_secs_f64())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("ffmpeg did not start")?;
        sys::gpu_priority(&child);
        audio::start(app.clone(), child.stdin.take().unwrap(), t0);

        let stderr = Arc::new(Mutex::new(String::new()));
        let (log, err) = (stderr.clone(), child.stderr.take().unwrap());
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                eprintln!("ffmpeg: {line}");
                *log.lock().unwrap() = line;
            }
        });

        let got_data = Arc::new(AtomicBool::new(false));
        let (app, got, mut out) = (app.clone(), got_data.clone(), child.stdout.take().unwrap());
        let reader = thread::spawn(move || {
            let mut buf = vec![0; 1 << 16];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                app.ring.lock().unwrap().feed(&buf[..n], Instant::now());
                got.store(true, Ordering::Relaxed);
            }
            app.ring.lock().unwrap().end_session(Instant::now());
        });
        Ok(Session { spec, child, reader, got_data, stderr })
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.reader.join();
    }
}

/// Watches for games and keeps the right capture running. Never returns.
pub fn supervise(app: Arc<App>) {
    let spill = app.cache.join("buffer");
    let _ = std::fs::remove_dir_all(&spill); // our own leftovers from a crash
    let _ = std::fs::create_dir_all(&spill);
    let mut session: Option<Session> = None;
    let mut shape = None;
    let mut encoder = 0;
    let mut proven = None;
    let mut failures = 0;
    let mut retry_at = Instant::now();
    let mut error = None;

    loop {
        let cfg = app.cfg.read().unwrap().clone();
        let previous = app.game.lock().unwrap().clone();
        let game = sys::detect(&cfg, previous.as_ref());
        if game.as_ref().map(|g| g.pid) != previous.as_ref().map(|g| g.pid) {
            session.take().into_iter().for_each(Session::stop);
            finish_recording(&app);
            app.ring.lock().unwrap().clear();
            *app.game.lock().unwrap() = game.clone();
            (failures, retry_at, error) = (0, Instant::now(), None);
        }

        let wanted = (cfg.enabled && (game.is_some() || cfg.desktop)).then(|| sys::source(game.as_ref())).flatten().map(|s| spec(&cfg, s));

        // Capture died: resolution change, GPU driver reset, or an encoder this PC does not have.
        if let Some(s) = &mut session
            && let Ok(Some(_)) = s.child.try_wait()
        {
            let s = session.take().unwrap();
            if s.got_data.load(Ordering::Relaxed) {
                failures = 0;
            } else {
                failures += 1;
                let list = encoders(s.spec.src.vendor);
                let why = s.stderr.lock().unwrap().clone();
                if proven == Some(s.spec.kind()) {
                    // This encoder has worked before, so the screen is the problem (locked, asleep,
                    // switching modes). Falling back to the CPU would only make it permanent.
                    retry_at = Instant::now() + Duration::from_secs(3);
                    error = Some(format!("Waiting for the screen: {why}"));
                } else if failures >= 2 {
                    failures = 0;
                    encoder += 1;
                    if encoder >= list.len() {
                        encoder = 0;
                        retry_at = Instant::now() + Duration::from_secs(15);
                        error = Some(format!("Capture failed: {why}"));
                    }
                }
            }
            s.stop();
        }

        if session.as_ref().map(|s| &s.spec) != wanted.as_ref() {
            session.take().into_iter().for_each(Session::stop);
            if let Some(w) = &wanted
                && proven.is_some_and(|k| k != w.kind())
            {
                (proven, encoder) = (None, 0); // another GPU, or scaling started or stopped
            }
            if let Some(w) = wanted
                && Instant::now() >= retry_at
            {
                // Chunks of a different shape cannot share one mp4.
                let new_shape = (w.w, w.h, w.fps, w.bitrate);
                if shape.replace(new_shape).is_some_and(|s| s != new_shape) {
                    finish_recording(&app);
                    app.ring.lock().unwrap().clear();
                }
                let list = encoders(w.src.vendor);
                NO_D3D.store(encoder + 1 == list.len(), Ordering::Relaxed);
                match Session::start(&app, w.clone(), &list[encoder]) {
                    Ok(s) => session = Some(s),
                    Err(e) => {
                        error = Some(format!("{e:#}"));
                        retry_at = Instant::now() + Duration::from_secs(15);
                    }
                }
            }
        }

        let seconds = cfg.buffer_seconds();
        {
            let mut ring = app.ring.lock().unwrap();
            ring.keep = Duration::from_secs(seconds as u64);
            ring.spill = (cfg.bitrate() / 8 * seconds as u64 > MAX_MEMORY).then(|| spill.clone());
        }
        let live = session.as_ref().filter(|s| s.got_data.load(Ordering::Relaxed));
        if let Some(s) = live {
            error = None;
            proven = Some(s.spec.kind());
        }
        let enc = live.map(|s| encoders(s.spec.src.vendor).swap_remove(encoder)).map(|e| (e.name, e.gpu));
        app.set_status(|s| {
            s.game = game.as_ref().map(|g| g.name.clone());
            s.buffering = enc.is_some();
            s.encoder = enc.map_or("", |e| e.0).into();
            s.gpu = enc.is_some_and(|e| e.1);
            s.error = error.clone();
        });
        thread::sleep(Duration::from_secs(1));
    }
}

pub fn run(mut c: Command) -> Result<()> {
    let out = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().context("ffmpeg did not start")?;
    if !out.status.success() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("failed"));
    }
    Ok(())
}

/// Lossless: the ring already holds H.264 and AAC, only the container changes.
pub fn remux(input: impl FnOnce(&mut dyn Write) -> std::io::Result<()>, out: &Path, moments: &str) -> Result<()> {
    let mut c = ffmpeg();
    sys::low_priority(&mut c); // a clip is saved in the middle of a fight
    let mut child = c
        .args(["-fflags", "+discardcorrupt", "-f", "mpegts", "-i", "pipe:0", "-map", "0", "-c", "copy", "-movflags", "+faststart"])
        .args(["-metadata", &format!("comment={}{moments}", library::MOMENTS), "-f", "mp4"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("ffmpeg did not start")?;
    let written = input(&mut child.stdin.take().unwrap());
    let done = child.wait_with_output()?;
    if !done.status.success() {
        let _ = std::fs::remove_file(out);
        bail!("Could not write the clip: {}", String::from_utf8_lossy(&done.stderr).trim());
    }
    written.context("Could not read the buffer")
}

pub fn save_clip(app: &App, seconds: f32, label: &str) -> Result<PathBuf> {
    let moments = app.moments(seconds);
    let chunks = app.ring.lock().unwrap().last(Duration::from_secs_f32(seconds), Instant::now());
    if chunks.is_empty() {
        bail!("Nothing to clip yet. Open a game, or turn on desktop capture in Settings.");
    }
    let path = library::new_file(app, "Clips", label, "mp4")?;
    remux(|w| chunks.iter().try_for_each(|c| c.write_to(w)), &path, &moments)?;
    Ok(path)
}

pub fn screenshot(app: &App) -> Result<PathBuf> {
    let cfg = app.cfg.read().unwrap().clone();
    let game = app.game.lock().unwrap().clone();
    let s = spec(&cfg, sys::source(game.as_ref()).context("No visible screen to capture")?);
    let path = library::new_file(app, "Screenshots", &app.title("Screenshot"), "png")?;
    let width = if cfg.stretch { even(s.src.h as f64 * 16.0 / 9.0) } else { s.src.w };
    let mut c = ffmpeg();
    let screen = grab(&mut c, 0, &s.src, 30, s.cursor);
    c.args(["-filter_complex", &format!("{screen},{}scale={width}:{},setsar=1,format=rgb24", download(), s.src.h), "-frames:v", "1"]).arg(&path);
    run(c)?;
    Ok(path)
}

/// Raw RGB frames of one screen area, four times a second.
pub fn watch_area(src: &Source, w: u32, h: u32) -> Result<Child> {
    let mut c = ffmpeg();
    sys::low_priority(&mut c);
    let screen = grab(&mut c, 0, src, 4, false);
    c.args(["-filter_complex", &format!("{screen},{}scale={w}:{h}:flags=lanczos,format=rgb24", download()), "-f", "rawvideo", "-flush_packets", "1", "pipe:1"]);
    Ok(c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?)
}

pub fn toggle_recording(app: &App) -> Result<Option<PathBuf>> {
    if app.recording.lock().unwrap().is_some() {
        return finish_recording(app).transpose();
    }
    if !app.status.lock().unwrap().buffering {
        bail!("Open a game first, or turn on desktop capture in Settings.");
    }
    let path = library::new_file(app, "Recordings", &app.title("Recording"), "ts")?;
    app.ring.lock().unwrap().start_recording(File::create(&path)?)?;
    *app.recording.lock().unwrap() = Some(path);
    app.set_status(|s| s.recording = true);
    Ok(None)
}

pub fn finish_recording(app: &App) -> Option<Result<PathBuf>> {
    let ts = app.recording.lock().unwrap().take()?;
    let written = app.ring.lock().unwrap().stop_recording();
    let moments = app.moments(f32::MAX);
    app.set_status(|s| s.recording = false);
    let mp4 = ts.with_extension("mp4");
    let result = remux(|w| std::io::copy(&mut File::open(&ts)?, w).map(drop), &mp4, &moments).and_then(|_| {
        std::fs::remove_file(&ts)?; // only once the mp4 is complete
        written.context("Recording stopped early, the disk refused a write")?;
        Ok(mp4)
    });
    app.emit_saved(&result);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::Ring;

    fn src(w: u32, h: u32) -> Source {
        Source { adapter: 0, output: 0, vendor: 0, x: 0, y: 0, w, h, origin: (0, 0) }
    }

    #[test]
    fn stretch_removes_black_bars() {
        let mut cfg = Config::default();
        // 4:3 desktop mode: filled to 16:9, or kept as it is.
        let s = spec(&cfg, src(1280, 960));
        assert_eq!((s.w, s.h), (1920, 1080));
        cfg.stretch = false;
        assert_eq!(spec(&cfg, src(1280, 960)).w, 1440);
        // Bars drawn by the game inside a 16:9 picture.
        cfg.aspect = "4:3".into();
        let s = spec(&cfg, src(1920, 1080));
        assert_eq!((s.src.x, s.src.w, s.w), (240, 1440, 1440));
        // Already 4:3: nothing to cut.
        assert_eq!(spec(&cfg, src(1024, 768)).src, src(1024, 768));
    }

    /// The real pipeline without the window: capture, encode, ring, clip, plus a screenshot-style grab.
    /// Uses the first encoder this machine has. Skips on a machine without a screen.
    #[test]
    fn capture_to_clip() {
        let Some(source) = sys::source(None) else { return println!("no screen, skipped") };
        println!("{source:?}");
        let cfg = Config { height: 720, fps: 30, ..Default::default() };
        let s = spec(&cfg, source.clone());
        let list = encoders(source.vendor);
        for (n, enc) in list.iter().enumerate() {
            NO_D3D.store(n + 1 == list.len(), Ordering::Relaxed);
            let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
            let mut child = capture_command(&s, enc, epoch, 100.0).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let (mut pipe, t0) = (child.stdin.take().unwrap(), Instant::now());
            thread::spawn(move || {
                let mut sent = 0;
                loop {
                    let due = t0.elapsed().as_millis() as usize * 192;
                    if pipe.write_all(&vec![0; due - sent]).is_err() {
                        return;
                    }
                    sent = due;
                    thread::sleep(Duration::from_millis(10));
                }
            });
            let mut out = child.stdout.take().unwrap();
            let ring = Arc::new(Mutex::new(Ring::default()));
            ring.lock().unwrap().keep = Duration::from_secs(5);
            let r = ring.clone();
            let reader = thread::spawn(move || {
                let mut buf = vec![0; 1 << 16];
                while let Ok(n @ 1..) = out.read(&mut buf) {
                    r.lock().unwrap().feed(&buf[..n], Instant::now());
                }
            });
            // An encoder this machine lacks gives up at once.
            let mut alive = true;
            for _ in 0..12 {
                thread::sleep(Duration::from_millis(500));
                alive = child.try_wait().unwrap().is_none();
                if !alive {
                    break;
                }
            }
            let chunks = ring.lock().unwrap().last(Duration::from_secs(3), Instant::now());
            let _ = child.kill();
            let _ = child.wait();
            reader.join().unwrap();
            println!("{}: alive={alive} chunks={}", enc.name, chunks.len());
            if !alive || chunks.is_empty() {
                continue;
            }
            let path = std::env::temp_dir().join(format!("clips-capture-{}.mp4", std::process::id()));
            remux(|w| chunks.iter().try_for_each(|c| c.write_to(w)), &path, "").unwrap();
            let info = ffmpeg().args(["-loglevel", "info", "-i"]).arg(&path).output().unwrap();
            let info = String::from_utf8_lossy(&info.stderr).into_owned();
            println!("{info}");
            assert!(info.contains("1280x720") && info.contains("Audio: aac"));
            assert!(!info.contains("DAR") || info.contains("DAR 16:9"), "players would add black bars");
            let seconds: f32 = info.split("Duration: 00:00:").nth(1).unwrap()[..5].parse().unwrap();
            assert!((2.5..5.0).contains(&seconds), "asked for 3 s, got {seconds}");
            std::fs::remove_file(path).unwrap();
            return;
        }
        panic!("no encoder worked");
    }
}
