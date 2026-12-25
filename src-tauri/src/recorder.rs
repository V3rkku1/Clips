//! Drives ffmpeg: GPU screen capture and encode into the replay ring, clips and screenshots out of it.
use crate::{App, Picture, audio, autoclip, config::Config, killfeed, library, sys};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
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
    hevc: bool,
    /// Sounds with a track of their own.
    tracks: Vec<String>,
    /// Also look at VALORANT's kill feed.
    feed: bool,
    /// The game has been in the background for a while: a few frames a second will do.
    away: bool,
}

impl Spec {
    /// What decides which encoder works: the GPU, the format, and whether the picture has to be scaled.
    fn kind(&self) -> (u32, bool, bool) {
        (self.src.vendor, self.hevc, (self.src.w, self.src.h) != (self.w, self.h))
    }
}

/// How long the game may be behind other windows before the capture slows down.
const AWAY: Duration = Duration::from_secs(30);

#[derive(Serialize, Clone, Default, PartialEq)]
pub struct Status {
    pub game: Option<String>,
    pub buffering: bool,
    pub encoder: String,
    /// Lines in the clips.
    pub height: u32,
    pub gpu: bool,
    pub recording: bool,
    pub error: Option<String>,
}

struct Encoder {
    name: &'static str,
    gpu: bool,
    qsv: bool,
    /// Gets its pictures through main memory. Slower, but works when the screen hangs on another GPU or the direct way fails.
    upload: bool,
    /// Takes the picture as the screen has it and converts the colors by a fixed rule.
    /// The scaler leaves matrix and range to the driver, which can wash colors out.
    rgb: bool,
    args: &'static [&'static str],
}

const NVENC: Encoder = Encoder { name: "h264_nvenc", gpu: true, qsv: false, upload: false, rgb: false, args: &["-preset", "p4", "-rc", "vbr", "-spatial-aq", "1", "-forced-idr", "1"] };
const AMF: Encoder = Encoder { name: "h264_amf", gpu: true, qsv: false, upload: false, rgb: false, args: &["-usage", "transcoding", "-quality", "quality", "-rc", "vbr_peak"] };
const QSV: Encoder = Encoder { name: "h264_qsv", gpu: true, qsv: true, upload: false, rgb: false, args: &["-preset", "faster"] };
const MF: Encoder = Encoder { name: "h264_mf", gpu: true, qsv: false, upload: false, rgb: false, args: &["-hw_encoding", "1"] };
const HEVC_NVENC: Encoder = Encoder { name: "hevc_nvenc", ..NVENC };
const HEVC_AMF: Encoder = Encoder { name: "hevc_amf", ..AMF };
const HEVC_QSV: Encoder = Encoder { name: "hevc_qsv", ..QSV };
const HEVC_MF: Encoder = Encoder { name: "hevc_mf", ..MF };
const X264: Encoder = Encoder { name: "libx264", gpu: false, qsv: false, upload: false, rgb: false, args: &["-preset", "superfast", "-threads:v", "4"] }; // each thread holds pictures: 20 MB at 1080p

/// Set when Direct3D capture does not work at all (no usable GPU): capture through plain Windows calls.
static NO_D3D: AtomicBool = AtomicBool::new(false);
/// Set when the GPU only works without reading the kill feed. Encoding on the CPU would cost the player frames.
static NO_FEED: AtomicBool = AtomicBool::new(false);

/// Best first. The capture GPU does the encoding if it can, so its vendor decides.
fn encoders(vendor: u32, hevc: bool) -> Vec<Encoder> {
    let mut list = match vendor {
        _ if !hevc => vec![],
        0x10de => vec![Encoder { rgb: true, ..HEVC_NVENC }, HEVC_NVENC, HEVC_MF],
        0x1002 => vec![Encoder { rgb: true, ..HEVC_AMF }, HEVC_AMF, HEVC_MF],
        0x8086 => vec![HEVC_QSV, HEVC_MF],
        _ => vec![HEVC_MF],
    };
    // H.264 also stands in where the GPU cannot make HEVC.
    list.extend(match vendor {
        // The second X264 runs with NO_D3D.
        0x10de => vec![Encoder { rgb: true, ..NVENC }, NVENC, MF, X264, X264],
        0x1002 => vec![Encoder { rgb: true, ..AMF }, AMF, MF, X264, X264],
        0x8086 => vec![QSV, MF, X264, X264],
        _ => vec![MF, X264, X264],
    });
    // Any other GPU in the PC still beats the CPU.
    let cpu = list.len() - 2;
    list.splice(cpu..cpu, [NVENC, AMF, QSV, MF].map(|e| Encoder { upload: true, ..e }));
    list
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
    let mut h = if cfg.height == 0 { src.h.min(2160) } else { cfg.height } as f64;
    h = h.min(4096.0 / ratio); // as wide as H.264 encoders go
    let mut w = even(h * ratio);
    // 1366 x 768 is 16:9 in all but name. Untouched pixels look best and cost nothing.
    if even(h) == src.h && w.abs_diff(src.w) * 50 < src.w {
        w = src.w;
    }
    let h = even(h);
    Spec { w, h, src, fps: cfg.fps, bitrate: cfg.bitrate(h), cursor: cfg.cursor, hevc: cfg.hevc, tracks: audio::tracks(cfg), feed: false, away: false }
}

/// Adds the screen as a source and returns the start of the filter chain.
/// `input` is how many inputs the command already has.
#[cfg(windows)]
fn grab(c: &mut Command, input: u32, s: &Source, fps: u32, cursor: bool) -> String {
    let cursor = cursor as u8;
    if NO_D3D.load(Ordering::Relaxed) {
        let (x, y) = (s.origin.0 + s.x as i32, s.origin.1 + s.y as i32);
        // Its pictures turn from bgr0 to bgra when something on screen has alpha. New filters for that would shift the time.
        c.args(["-reinit_filter", "0"]);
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

/// `feed` is the port that wants raw pictures of the kill feed.
fn capture_command(s: &Spec, enc: &Encoder, audio_start: f64, ts_offset: f64, feed: Option<u16>) -> Command {
    let (fps, bitrate) = if s.away { (s.fps.min(10), s.bitrate / 4) } else { (s.fps, s.bitrate) };
    let bitrate = if enc.name.starts_with("hevc") { bitrate * 7 / 10 } else { bitrate };
    let scale = if enc.rgb && !s.kind().1 {
        "setsar=1,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709".into()
    } else if enc.gpu && !enc.upload {
        format!(
            // D3D11's default YCbCr matrix is BT.601; untagged frames would claim to be RGB.
            "scale_d3d11=width={}:height={}:format=nv12,setsar=1,setparams=range=tv:colorspace=smpte170m:color_primaries=bt709:color_trc=bt709{}",
            s.w,
            s.h,
            if enc.qsv { ",hwmap=derive_device=qsv,format=qsv" } else { "" }
        )
    } else {
        format!(
            "{}scale={}:{}:out_color_matrix=bt709:out_range=tv,format=nv12,setsar=1,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709",
            download(), s.w, s.h
        )
    };
    let mut c = ffmpeg();
    if enc.gpu && !enc.upload {
        c.args(["-filter_complex_threads", "1"]); // the GPU does the work, a thread for every core would only wait
    }
    c.args(["-f", "s16le", "-ar", "48000", "-ac", &(2 + 2 * s.tracks.len()).to_string(), "-i", "pipe:0"]);
    let mut screen = grab(&mut c, 1, &s.src, fps, s.cursor);
    let mut extra = String::new();
    if feed.is_some() {
        let ([x, y, w, h], width) = killfeed::area(s.src.w, s.src.h);
        let [sy, sh] = killfeed::strip(s.src.h);
        // Only these two parts leave the GPU, a seventh of the picture.
        let part = |x, y, w, h| if download().is_empty() { format!("crop={w}:{h}:{x}:{y}") } else { format!("hwdownload={x}:{y}:{w}:{h},format=bgra") };
        screen += ",split[feed0][main];[main]null";
        extra += &format!(
            ";[feed0]fps=4,split[a][b];[a]{},scale={width}:{}:flags=bilinear:threads=1[a];[b]{},scale={width}:{}:flags=bilinear:threads=1[b];[a][b]vstack,format=rgb24[feed]",
            part(x, y, w, h), killfeed::HEIGHT, part(0, sy, w, sh), killfeed::PICTURE - killfeed::HEIGHT
        );
    }
    // The mix is the first track, because that is the one players and web sites use.
    let sounds = 1 + s.tracks.len();
    if sounds > 1 {
        extra += &format!(";[0:a]asplit={sounds}{}", (0..sounds).map(|i| format!("[s{i}]")).collect::<String>());
        extra.extend((0..sounds).map(|i| format!(";[s{i}]pan=stereo|c0=c{}|c1=c{}[a{i}]", i * 2, i * 2 + 1)));
    }
    // Audio time 0 is `audio_start`; shift video by however long the capture took to come up,
    // plus the 40 ms every sound waits in the mixer.
    let audio_start = audio_start - 0.04;
    c.args([
        "-filter_complex",
        &format!("{},setpts='PTS+if(eq(N,0),st(0,(time(0)-{audio_start:.3})/TB),ld(0))',{scale}[v]{extra}", screen),
        "-map", "[v]",
    ]);
    for i in 0..sounds {
        c.args(["-map", &if sounds > 1 { format!("[a{i}]") } else { "0:a".into() }]);
    }
    c.args(["-c:v", enc.name]);
    c.args(enc.args);
    c.args([
        "-b:v", &bitrate.to_string(),
        "-maxrate", &(bitrate * 3 / 2).to_string(),
        "-bufsize", &(bitrate * 2).to_string(),
        "-g", &fps.to_string(), // one keyframe a second: clips start within 1 s of the request
        "-bf", "0",
        "-bsf:v", "dump_extra=freq=keyframe",
        "-c:a", "aac", "-aac_coder", "fast", "-b:a", "128k", "-b:a:0", "192k", // half the work of the default, as close to the original
        "-output_ts_offset", &format!("{ts_offset:.3}"),
        "-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1",
        "-f", "mpegts", "pipe:1",
    ]);
    if let Some(port) = feed {
        c.args(["-map", "[feed]", "-flush_packets", "1", "-f", "rawvideo", &format!("tcp://127.0.0.1:{port}")]);
    }
    sys::high_priority(&mut c);
    c
}

/// Receives the pictures of the kill feed from ffmpeg and keeps the newest for the auto clips.
fn receive_feed(app: Arc<App>, spec: &Spec) -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let width = killfeed::area(spec.src.w, spec.src.h).1 as usize;
    // shortcut: a capture that dies before it connects leaves this thread waiting, make it time out if that ever adds up.
    thread::spawn(move || {
        let Ok((mut from, _)) = listener.accept() else { return };
        let mut rgb = vec![0; width * killfeed::PICTURE * 3];
        while from.read_exact(&mut rgb).is_ok() {
            *app.feed.0.lock().unwrap() = Some(Picture { width, rgb: rgb.clone() });
            app.feed.1.notify_one();
        }
    });
    Ok(port)
}

struct Session {
    spec: Spec,
    child: Child,
    reader: JoinHandle<()>,
    /// Ends when ffmpeg does, or when the PC was asleep.
    sound: JoinHandle<()>,
    got_data: Arc<AtomicBool>,
    stderr: Arc<Mutex<String>>,
}

impl Session {
    fn start(app: &Arc<App>, spec: Spec, enc: &Encoder) -> Result<Session> {
        let feed = if spec.feed { Some(receive_feed(app.clone(), &spec)?) } else { None };
        let t0 = Instant::now();
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let mut child = capture_command(&spec, enc, epoch, app.started.elapsed().as_secs_f64(), feed)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("ffmpeg did not start")?;
        sys::gpu_priority(&child);
        let sound = audio::start(app.clone(), child.stdin.take().unwrap(), t0, spec.tracks.clone());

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
        Ok(Session { spec, child, reader, sound, got_data, stderr })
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
    let (mut on_cpu, mut gpu_again) = (false, true);
    let mut proven = None;
    let mut tried = None;
    let mut failures = 0;
    let mut retry_at = Instant::now();
    let mut error = None;
    let mut seen = Instant::now();
    let mut begun = None;
    recover(&app);

    loop {
        let mut cfg = app.cfg.read().unwrap().clone();
        let previous = app.game.lock().unwrap().clone();
        let game = sys::detect(&cfg, previous.as_ref().filter(|g| cfg.reach(Some(&g.name)) > 0));
        cfg.seconds = cfg.reach(game.as_ref().map(|g| g.name.as_str()));
        if game.as_ref().map(|g| g.pid) != previous.as_ref().map(|g| g.pid) {
            session.take().into_iter().for_each(Session::stop);
            finish_later(&app);
            app.ring.lock().unwrap().clear();
            *app.game.lock().unwrap() = game.clone();
            if let Some(g) = &game
                && let Err(e) = library::keep_icon(&app, g)
            {
                eprintln!("icon of {}: {e:#}", g.name);
            }
            (failures, retry_at, error) = (0, Instant::now(), None);
            NO_FEED.store(false, Ordering::Relaxed);
            // A busy driver at startup must not mean the CPU for good. Once is enough: it takes seconds of replay.
            if on_cpu && std::mem::take(&mut gpu_again) {
                tried = None;
            }
        }

        if game.as_ref().is_none_or(sys::in_front) || app.recording.lock().unwrap().is_some() {
            seen = Instant::now();
        }
        let mut wanted = (cfg.enabled && (game.is_some() || cfg.desktop)).then(|| sys::source(game.as_ref())).flatten().map(|s| spec(&cfg, s));
        if let Some(w) = &mut wanted {
            w.feed = autoclip::valorant_on(&app) && !NO_FEED.load(Ordering::Relaxed);
            w.away = seen.elapsed() > AWAY;
        }
        let bitrate = wanted.as_ref().map_or(0, |w| w.bitrate);

        // Capture died: resolution change, GPU driver reset, or an encoder this PC does not have.
        if let Some(s) = &mut session
            && let Ok(Some(_)) = s.child.try_wait()
        {
            let s = session.take().unwrap();
            if s.got_data.load(Ordering::Relaxed) {
                failures = 0;
            } else {
                failures += 1;
                let list = encoders(s.spec.src.vendor, s.spec.hevc);
                let why = s.stderr.lock().unwrap().clone();
                if proven == Some((s.spec.kind(), s.spec.feed)) {
                    // This encoder has worked before, so the screen is the problem (locked, asleep,
                    // switching modes). Falling back to the CPU would only make it permanent.
                    retry_at = Instant::now() + Duration::from_secs(3);
                    error = Some(format!("Waiting for the screen: {why}"));
                } else if failures >= 2 || list[encoder].upload {
                    failures = 0;
                    encoder += 1;
                    if list[encoder - 1].gpu && !list.get(encoder).is_some_and(|e| e.gpu) {
                        // Out of GPU encoders. The kill feed may be why, so once more without it.
                        // If that was not it, bring it back and go on to the CPU.
                        // No need when it already failed without the feed.
                        let again = s.spec.feed && !on_cpu;
                        NO_FEED.store(again, Ordering::Relaxed);
                        if again {
                            encoder = 0;
                        }
                    }
                    if encoder >= list.len() {
                        encoder = 0;
                        retry_at = Instant::now() + Duration::from_secs(15);
                        error = Some(format!("Capture failed: {why}"));
                    }
                }
            }
            s.stop();
        }

        // Back from sleep: start over.
        if session.as_ref().is_some_and(|s| s.sound.is_finished() && s.got_data.load(Ordering::Relaxed)) {
            session.take().into_iter().for_each(Session::stop);
        }

        if session.as_ref().map(|s| &s.spec) != wanted.as_ref() {
            session.take().into_iter().for_each(Session::stop);
            if let Some(w) = &wanted
                && tried.replace(w.kind()) != Some(w.kind())
            {
                (proven, encoder) = (None, 0); // another GPU or format, or scaling started or stopped
            }
            if let Some(w) = wanted
                && Instant::now() >= retry_at
            {
                // Chunks of a different shape cannot share one mp4.
                let list = encoders(w.src.vendor, w.hevc);
                let new_shape = (w.w, w.h, w.fps, w.bitrate, list[encoder].name.starts_with("hevc"), w.tracks.clone());
                if shape.replace(new_shape.clone()).is_some_and(|s| s != new_shape) {
                    if finish_later(&app) {
                        begun = None; // goes on in a new file
                    }
                    app.ring.lock().unwrap().clear();
                }
                app.ring.lock().unwrap().tracks = w.tracks.clone();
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

        let seconds = cfg.buffer_seconds() as u64;
        {
            let mut ring = app.ring.lock().unwrap();
            ring.keep = Duration::from_secs(seconds);
            ring.spill = (bitrate / 8 * seconds > MAX_MEMORY).then(|| spill.clone());
        }
        let live = session.as_ref().filter(|s| s.got_data.load(Ordering::Relaxed));
        if let Some(s) = live {
            error = NO_FEED.load(Ordering::Relaxed).then(|| "VALORANT auto clips are off: this GPU cannot read the kill feed. Restart Clips to try again.".to_string());
            proven = Some((s.spec.kind(), s.spec.feed));
        }
        let enc = live.map(|s| encoders(s.spec.src.vendor, s.spec.hevc).swap_remove(encoder)).map(|e| (e.name, e.gpu));
        on_cpu = enc.map_or(on_cpu, |e| !e.1);
        app.set_status(|s| {
            s.game = game.as_ref().map(|g| g.name.clone());
            s.buffering = enc.is_some();
            s.encoder = enc.map_or("", |e| e.0).into();
            s.height = live.map_or(0, |s| s.spec.h);
            s.gpu = enc.is_some_and(|e| e.1);
            s.error = error.clone().or_else(|| app.key_error.lock().unwrap().clone());
        });

        // Whole sessions start once for each game: stopped by hand they stay stopped.
        let pid = game.as_ref().map(|g| g.pid);
        if cfg.record_all && live.is_some() && pid.is_some() && begun != pid {
            begun = pid;
            let free = app.recording.lock().unwrap().is_none();
            if free && let Err(e) = toggle_recording(&app) {
                app.error(format!("{e:#}"));
            }
        }
        // The finished file is written next to the raw one, so both have to fit.
        let raw = app.recording.lock().unwrap().as_ref().and_then(|p| p.metadata().ok()).map(|m| m.len());
        if let Some(size) = raw
            && sys::disk_free(&cfg.folder).is_some_and(|free| free < size + 1_000_000_000)
            && finish_later(&app)
        {
            app.error("Recording stopped, the disk is almost full".into());
        }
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

/// What a file made from the buffer has to say about itself.
fn labels(app: &App, seconds: f32) -> Vec<String> {
    let moments = app.moments(seconds);
    let ring = app.ring.lock().unwrap();
    let mut v = library::labels(&ring.tracks, &moments);
    if ring.hevc() {
        v.extend(["-tag:v".into(), "hvc1".into()]); // Apple and others want this one
    }
    v
}

/// Lossless: the ring already holds the finished video and sound, only the container changes.
pub fn remux(input: impl FnOnce(&mut dyn Write) -> std::io::Result<()>, out: &Path, labels: &[String]) -> Result<()> {
    let mut c = ffmpeg();
    sys::low_priority(&mut c); // a clip is saved in the middle of a fight
    let mut child = c
        .args(["-fflags", "+discardcorrupt", "-f", "mpegts", "-i", "pipe:0", "-map", "0", "-c", "copy"])
        .args(labels)
        .args(["-f", "mp4"])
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
    let mut labels = labels(app, seconds);
    // Lets web sites play it before all of it has arrived. A long recording would be written twice for that.
    labels.extend(["-movflags".into(), "+faststart".into()]);
    let chunks = app.ring.lock().unwrap().last(Duration::from_secs_f32(seconds), Instant::now());
    if chunks.is_empty() {
        bail!("Nothing to clip yet. Open a game, or turn on desktop capture in Settings.");
    }
    // Two in the same second would get the same name, and write into one file.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let path = library::new_file(app, "Clips", label, "mp4")?;
    remux(|w| chunks.iter().try_for_each(|c| c.write_to(w)), &path, &labels)?;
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
    stop_recording(app).map(|raw| convert(app, raw))
}

/// The same without waiting: a long recording takes minutes, and the replay has to go on.
fn finish_later(app: &Arc<App>) -> bool {
    let (raw, app) = (stop_recording(app), app.clone());
    raw.map(|raw| thread::spawn(move || convert(&app, raw))).is_some()
}

/// The raw file, what the finished one has to say about itself, and whether everything was written.
type Raw = (PathBuf, Vec<String>, std::io::Result<()>);

fn stop_recording(app: &App) -> Option<Raw> {
    let ts = app.recording.lock().unwrap().take()?;
    let written = app.ring.lock().unwrap().stop_recording();
    let labels = labels(app, f32::MAX);
    app.set_status(|s| s.recording = false);
    Some((ts, labels, written))
}

/// Recordings that were not finished, because the PC was turned off for one.
fn recover(app: &Arc<App>) {
    let left = library::raw_recordings(&app.cfg.read().unwrap().folder);
    if !left.is_empty() {
        let app = app.clone();
        // shortcut: the kills on the timeline are lost, write them next to the raw file if that matters.
        thread::spawn(move || left.into_iter().for_each(|ts| drop(convert(&app, (ts, vec![], Ok(()))))));
    }
}

fn convert(app: &App, (ts, labels, written): Raw) -> Result<PathBuf> {
    let mp4 = ts.with_extension("mp4");
    let result = remux(|w| std::io::copy(&mut File::open(&ts)?, w).map(drop), &mp4, &labels).and_then(|_| {
        std::fs::remove_file(&ts)?; // only once the mp4 is complete
        written.context("Recording stopped early, the disk refused a write")?;
        Ok(mp4)
    });
    app.emit_saved(&result, false);
    result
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
        let mut cfg = Config { height: 1080, ..Default::default() };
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
        // As the game is. Only the shape may change, and only when it is not 16:9 already.
        let size = |cfg: &Config, w, h| { let s = spec(cfg, src(w, h)); (s.w, s.h, s.kind().2) };
        cfg = Config::default();
        assert_eq!(size(&cfg, 2560, 1440), (2560, 1440, false));
        assert_eq!(size(&cfg, 1360, 768), (1360, 768, false));
        assert_eq!(size(&cfg, 1280, 960), (1706, 960, true));
        cfg.stretch = false;
        assert_eq!(size(&cfg, 1280, 960), (1280, 960, false));
        assert_eq!(size(&cfg, 5120, 1440), (4096, 1152, true));
    }

    /// The real pipeline without the window: capture, encode, ring, clip, plus a screenshot-style grab.
    /// Uses the first encoder this machine has. Skips on a machine without a screen.
    #[test]
    fn capture_to_clip() {
        let Some(source) = sys::source(None) else { return println!("no screen, skipped") };
        println!("{source:?}");
        let mut cfg = Config { height: 720, fps: 30, mic: true, ..Default::default() };
        cfg.apps = [("discord.exe".into(), 1.0)].into();
        let s = Spec { feed: true, ..spec(&cfg, source.clone()) };
        let list = encoders(source.vendor, false);
        for (n, enc) in list.iter().enumerate() {
            NO_D3D.store(n + 1 == list.len(), Ordering::Relaxed);
            let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
            let feed = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = feed.local_addr().unwrap().port();
            let picture = thread::spawn(move || {
                let mut rgb = vec![0; killfeed::area(source.w, source.h).1 as usize * killfeed::PICTURE * 3];
                let mut from = feed.accept().unwrap().0;
                // Read to the end like the app does: ffmpeg stops when nobody listens.
                (0..).take_while(|_| from.read_exact(&mut rgb).is_ok()).count()
            });
            let mut child = capture_command(&s, enc, epoch, 100.0, Some(port)).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let (mut pipe, t0) = (child.stdin.take().unwrap(), Instant::now());
            thread::spawn(move || {
                let mut sent = 0;
                loop {
                    let due = t0.elapsed().as_millis() as usize * 192 * 4;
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
            remux(|w| chunks.iter().try_for_each(|c| c.write_to(w)), &path, &library::labels(&s.tracks, "")).unwrap();
            let pictures = picture.join().unwrap();
            assert!((8..40).contains(&pictures), "{pictures}: the kill feed has to come out of the same capture");
            assert_eq!(library::details(&path).unwrap().tracks, ["Game", "Microphone", "Discord"]);
            let info = ffmpeg().args(["-loglevel", "info", "-i"]).arg(&path).output().unwrap();
            let info = String::from_utf8_lossy(&info.stderr).into_owned();
            println!("{info}");
            assert!(info.contains("1280x720") && info.matches("Audio: aac").count() == 4);
            assert!(!info.contains("DAR") || info.contains("DAR 16:9"), "players would add black bars");
            let seconds: f32 = info.split("Duration: 00:00:").nth(1).unwrap()[..5].parse().unwrap();
            assert!((2.5..5.0).contains(&seconds), "asked for 3 s, got {seconds}");
            std::fs::remove_file(path).unwrap();
            return;
        }
        panic!("no encoder worked");
    }
}
