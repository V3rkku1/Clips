//! Mixes the chosen apps and the microphone into the PCM stream ffmpeg reads.
use crate::{App, config::Config, sys};
use std::{
    collections::VecDeque,
    io::Write,
    process::ChildStdin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const RATE: u64 = 48_000;
/// Devices deliver in ~10 ms bursts; this much is queued before a source is heard.
const CUSHION: usize = 2 * 48 * 40;
/// More than this left over after mixing means the source clock runs fast: skip ahead.
const MAX_QUEUE: usize = 2 * 48 * 200;
/// Nobody mixes for this long only when ffmpeg hangs. A shorter wait needs every sample afterwards.
const MAX_STALL: usize = 2 * 48 * 5000;

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// Sound of a process and its children, or everything except it.
    Process { pid: u32, include: bool },
    Mic(String),
}

#[derive(Default)]
pub struct Queue {
    samples: VecDeque<f32>,
    primed: bool,
}

impl Queue {
    pub fn push(&mut self, s: impl Iterator<Item = f32>) {
        self.samples.extend(s);
        self.trim(MAX_STALL);
    }

    fn trim(&mut self, max: usize) {
        if self.samples.len() > max {
            self.samples.drain(..self.samples.len() - CUSHION);
        }
    }

    /// `out` holds frames of `1 + tracks` stereo pairs: the mix, then `track` counted from 1.
    fn mix_into(&mut self, out: &mut [f32], gain: f32, tracks: usize, track: Option<usize>) {
        if !self.primed && self.samples.len() < CUSHION {
            return;
        }
        let pairs = 1 + tracks;
        let n = self.samples.len().min(out.len() / pairs);
        self.primed = n == out.len() / pairs;
        for (i, s) in self.samples.drain(..n).enumerate() {
            let frame = i / 2 * 2 * pairs;
            out[frame + i % 2] += s * gain;
            if let Some(t) = track {
                out[frame + t * 2 + i % 2] += s * gain;
            }
        }
        self.trim(MAX_QUEUE);
    }
}

pub struct Source {
    input: Input,
    gain: f32,
    name: String,
    pub queue: Arc<Mutex<Queue>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// More sounds than this share the last track.
const MAX_TRACKS: usize = 6;

fn app_name(exe: &str) -> String {
    let name = exe.trim_end_matches(".exe");
    let first = name.chars().next().map_or(String::new(), |c| c.to_uppercase().to_string());
    first + name.chars().skip(1).collect::<String>().replace(['|', ';'], " ").as_str()
}

/// Sounds that get a track of their own next to the mix. None when there is only one: that is the mix.
pub fn tracks(cfg: &Config) -> Vec<String> {
    let mut v = Vec::new();
    if cfg.all_audio {
        v.push("Everything".to_string());
    } else if cfg.game_volume > 0.0 {
        v.push("Game".into());
    }
    if cfg.mic && cfg.mic_volume > 0.0 {
        v.push("Microphone".into());
    }
    if !cfg.all_audio {
        v.extend(cfg.apps.iter().filter(|a| *a.1 > 0.0).map(|a| app_name(a.0)));
    }
    v.truncate(MAX_TRACKS);
    if v.len() < 2 { vec![] } else { v }
}

struct Wanted {
    input: Input,
    gain: f32,
    /// Name of its track.
    name: String,
}

fn wanted(cfg: &Config, game_pid: Option<u32>, procs: &[(u32, u32, String)]) -> Vec<Wanted> {
    let mut v = Vec::new();
    let mut add = |input, gain, name: &str| v.push(Wanted { input, gain, name: name.into() });
    if cfg.all_audio {
        // Everything but ourselves, so the "clip saved" sound stays out of clips.
        add(Input::Process { pid: std::process::id(), include: false }, 1.0, "Everything");
    } else {
        if let Some(pid) = game_pid {
            add(Input::Process { pid, include: true }, cfg.game_volume, "Game");
        }
        for (exe, gain) in &cfg.apps {
            // Only top-level instances: child processes are captured with their parent.
            let roots = procs.iter().filter(|p| p.2 == *exe && !procs.iter().any(|q| q.0 == p.1 && q.2 == *exe));
            roots.filter(|p| Some(p.0) != game_pid).for_each(|p| add(Input::Process { pid: p.0, include: true }, *gain, &app_name(exe)));
        }
    }
    if cfg.mic {
        add(Input::Mic(cfg.mic_device.clone()), cfg.mic_volume, "Microphone");
    }
    v.retain(|x| x.gain > 0.0);
    v
}

fn reconcile(sources: &mut Vec<Source>, wanted: Vec<Wanted>) {
    sources.retain(|s| wanted.iter().any(|w| w.input == s.input));
    for Wanted { input, gain, name } in wanted {
        if let Some(s) = sources.iter_mut().find(|s| s.input == input) {
            s.gain = gain;
            continue;
        }
        let s = Source { input, gain, name, queue: Default::default(), stop: Default::default() };
        let (input, queue, stop) = (s.input.clone(), s.queue.clone(), s.stop.clone());
        thread::spawn(move || {
            // A device can vanish and return (USB mic, app restart): keep trying.
            while !stop.load(Ordering::Relaxed) {
                if let Err(e) = sys::capture_audio(&input, &queue, &stop) {
                    eprintln!("audio {input:?}: {e:#}");
                    thread::sleep(Duration::from_secs(2));
                }
            }
        });
        sources.push(s);
    }
}

/// Feeds ffmpeg until the pipe closes: the mix, then each of `tracks`, interleaved. Sample 0 is played at `t0`.
pub fn start(app: Arc<App>, mut pipe: ChildStdin, t0: Instant, tracks: Vec<String>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut sources = Vec::new();
        let mut written = 0;
        let mut alive = t0;
        let mut next_check = t0;
        loop {
            // The PC was asleep. Hours of silence would be due at once, gigabytes of it: end, and the recorder starts over.
            if alive.elapsed() > Duration::from_secs(60) {
                return;
            }
            alive = Instant::now();
            if Instant::now() >= next_check {
                next_check = Instant::now() + Duration::from_secs(2);
                let cfg = app.cfg.read().unwrap().clone();
                let pid = app.game.lock().unwrap().as_ref().map(|g| g.pid);
                let procs = if cfg.apps.values().any(|v| *v > 0.0) { sys::processes() } else { vec![] };
                reconcile(&mut sources, wanted(&cfg, pid, &procs));
            }
            // The wall clock decides how much sound is due, silence included, so audio never drifts.
            let due = t0.elapsed().as_micros() as u64 * RATE / 1_000_000;
            let mut mix = vec![0f32; ((due - written) * 2) as usize * (1 + tracks.len())];
            written = due;
            for s in &sources {
                // Sounds beyond the last track share it.
                let track = (!tracks.is_empty()).then(|| tracks.iter().position(|t| *t == s.name).unwrap_or(tracks.len() - 1) + 1);
                s.queue.lock().unwrap().mix_into(&mut mix, s.gain, tracks.len(), track);
            }
            let pcm: Vec<u8> = mix.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
            if pipe.write_all(&pcm).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_with_gain_and_survives_gaps() {
        let mut q = Queue::default();
        let mut out = vec![0.0; 100];
        q.push(std::iter::repeat_n(0.5, 100));
        q.mix_into(&mut out, 1.0, 0, None);
        assert_eq!(out[0], 0.0, "waits for the cushion");
        q.push(std::iter::repeat_n(0.5, CUSHION));
        q.mix_into(&mut out, 0.5, 0, None);
        q.mix_into(&mut out, 0.5, 0, None);
        assert_eq!(out[99], 0.5);
        // The mix and the second of two tracks, not the first.
        let mut out = vec![0.0; 12];
        q.mix_into(&mut out, 1.0, 2, Some(2));
        assert_eq!(out, [0.5, 0.5, 0.0, 0.0, 0.5, 0.5].repeat(2));
        // ffmpeg took no sound for 400 ms: all of it is due at once, none may be missing.
        let mut q = Queue::default();
        q.push(std::iter::repeat_n(0.5, CUSHION + MAX_QUEUE * 2));
        let mut out = vec![0.0; MAX_QUEUE * 2];
        q.mix_into(&mut out, 1.0, 0, None);
        assert!(out.iter().all(|s| *s == 0.5));
        // A source that runs ahead is cut back.
        q.push(std::iter::repeat_n(0.5, MAX_QUEUE * 2));
        q.mix_into(&mut [0.0; 2], 1.0, 0, None);
        assert_eq!(q.samples.len(), CUSHION);
        q.push(std::iter::repeat_n(0.5, MAX_STALL));
        assert_eq!(q.samples.len(), CUSHION);
    }

    #[test]
    fn picks_root_process_of_chosen_apps() {
        let mut cfg = Config { mic: true, ..Default::default() };
        cfg.apps = [("discord.exe".into(), 0.8), ("spotify.exe".into(), 0.0)].into();
        let procs = [(10, 1, "discord.exe".into()), (11, 10, "discord.exe".into()), (20, 1, "spotify.exe".into())];
        assert_eq!(tracks(&cfg), ["Game", "Microphone", "Discord"]);
        assert!(tracks(&Config::default()).is_empty(), "only the game: the mix is enough");
        let w: Vec<_> = wanted(&cfg, Some(5), &procs).into_iter().map(|w| (w.input, w.gain, w.name)).collect();
        assert_eq!(
            w,
            vec![
                (Input::Process { pid: 5, include: true }, 1.0, "Game".into()),
                (Input::Process { pid: 10, include: true }, 0.8, "Discord".into()),
                (Input::Mic(String::new()), 1.0, "Microphone".into())
            ]
        );
    }
}
