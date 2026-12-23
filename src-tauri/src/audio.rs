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
/// More than this means the source clock runs fast or we stalled: skip ahead.
const MAX_QUEUE: usize = 2 * 48 * 200;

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
        if self.samples.len() > MAX_QUEUE {
            self.samples.drain(..self.samples.len() - CUSHION);
        }
    }

    fn mix_into(&mut self, out: &mut [f32], gain: f32) {
        if !self.primed && self.samples.len() < CUSHION {
            return;
        }
        let n = self.samples.len().min(out.len());
        self.primed = n == out.len();
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o += s * gain;
        }
    }
}

pub struct Source {
    input: Input,
    gain: f32,
    pub queue: Arc<Mutex<Queue>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn wanted(cfg: &Config, game_pid: Option<u32>, procs: &[(u32, u32, String)]) -> Vec<(Input, f32)> {
    let mut v = Vec::new();
    if cfg.all_audio {
        // Everything but ourselves, so the "clip saved" sound stays out of clips.
        v.push((Input::Process { pid: std::process::id(), include: false }, 1.0));
    } else {
        v.extend(game_pid.map(|pid| (Input::Process { pid, include: true }, cfg.game_volume)));
        for (exe, gain) in &cfg.apps {
            // Only top-level instances: child processes are captured with their parent.
            let roots = procs.iter().filter(|p| p.2 == *exe && !procs.iter().any(|q| q.0 == p.1 && q.2 == *exe));
            v.extend(roots.filter(|p| Some(p.0) != game_pid).map(|p| (Input::Process { pid: p.0, include: true }, *gain)));
        }
    }
    if cfg.mic {
        v.push((Input::Mic(cfg.mic_device.clone()), cfg.mic_volume));
    }
    v.retain(|x| x.1 > 0.0);
    v
}

fn reconcile(sources: &mut Vec<Source>, wanted: Vec<(Input, f32)>) {
    sources.retain(|s| wanted.iter().any(|w| w.0 == s.input));
    for (input, gain) in wanted {
        if let Some(s) = sources.iter_mut().find(|s| s.input == input) {
            s.gain = gain;
            continue;
        }
        let s = Source { input, gain, queue: Default::default(), stop: Default::default() };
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

/// Feeds ffmpeg until the pipe closes. Sample 0 is played at `t0`.
pub fn start(app: Arc<App>, mut pipe: ChildStdin, t0: Instant) {
    thread::spawn(move || {
        let mut sources = Vec::new();
        let mut written = 0;
        let mut next_check = t0;
        loop {
            if Instant::now() >= next_check {
                next_check = Instant::now() + Duration::from_secs(2);
                let cfg = app.cfg.read().unwrap().clone();
                let pid = app.game.lock().unwrap().as_ref().map(|g| g.pid);
                let procs = if cfg.apps.values().any(|v| *v > 0.0) { sys::processes() } else { vec![] };
                reconcile(&mut sources, wanted(&cfg, pid, &procs));
            }
            // The wall clock decides how much sound is due, silence included, so audio never drifts.
            let due = t0.elapsed().as_micros() as u64 * RATE / 1_000_000;
            let mut mix = vec![0f32; ((due - written) * 2) as usize];
            written = due;
            for s in &sources {
                s.queue.lock().unwrap().mix_into(&mut mix, s.gain);
            }
            let pcm: Vec<u8> = mix.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
            if pipe.write_all(&pcm).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_with_gain_and_survives_gaps() {
        let mut q = Queue::default();
        let mut out = vec![0.0; 100];
        q.push(std::iter::repeat_n(0.5, 100));
        q.mix_into(&mut out, 1.0);
        assert_eq!(out[0], 0.0, "waits for the cushion");
        q.push(std::iter::repeat_n(0.5, CUSHION));
        q.mix_into(&mut out, 0.5);
        q.mix_into(&mut out, 0.5);
        assert_eq!(out[99], 0.5);
        q.push(std::iter::repeat_n(0.5, MAX_QUEUE * 2));
        assert_eq!(q.samples.len(), CUSHION);
    }

    #[test]
    fn picks_root_process_of_chosen_apps() {
        let mut cfg = Config { mic: true, ..Default::default() };
        cfg.apps = [("discord.exe".into(), 0.8), ("spotify.exe".into(), 0.0)].into();
        let procs = [(10, 1, "discord.exe".into()), (11, 10, "discord.exe".into()), (20, 1, "spotify.exe".into())];
        let w = wanted(&cfg, Some(5), &procs);
        assert_eq!(
            w,
            vec![
                (Input::Process { pid: 5, include: true }, 1.0),
                (Input::Process { pid: 10, include: true }, 0.8),
                (Input::Mic(String::new()), 1.0)
            ]
        );
    }
}
