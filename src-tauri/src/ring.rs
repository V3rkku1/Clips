//! Replay buffer: encoded MPEG-TS cut into one chunk per keyframe.
use crate::sys;
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const PACKET: usize = 188;
const VIDEO_PID: u16 = 0x100; // ffmpeg's fixed PID for the first mapped stream
const PMT_PID: u16 = 0x1000;

pub enum Chunk {
    Mem(Vec<u8>),
    Disk(PathBuf),
}

impl Chunk {
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        match self {
            Chunk::Mem(b) => out.write_all(b),
            Chunk::Disk(p) => io::copy(&mut File::open(p)?, out).map(drop),
        }
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        if let Chunk::Disk(p) = self {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[derive(Default)]
pub struct Ring {
    chunks: VecDeque<(Duration, Arc<Chunk>)>,
    cur: Vec<u8>,
    cur_start: Option<Instant>,
    /// Offset in `cur` of the last video frame, which may still be incomplete.
    last_frame: usize,
    tables: Vec<u8>,
    partial: Vec<u8>,
    pub keep: Duration,
    /// Directory for chunks when the buffer is too big for memory.
    pub spill: Option<PathBuf>,
    serial: u64,
    /// Names of the sound tracks after the mix.
    pub tracks: Vec<String>,
    pub recording: Option<File>,
    pub recording_error: Option<io::Error>,
}

impl Ring {
    pub fn feed(&mut self, data: &[u8], now: Instant) {
        let mut buf = std::mem::take(&mut self.partial);
        buf.extend_from_slice(data);
        let whole = buf.len() / PACKET * PACKET;
        for p in buf[..whole].chunks_exact(PACKET) {
            self.packet(p, now);
        }
        self.partial = buf.split_off(whole);
    }

    fn packet(&mut self, p: &[u8], now: Instant) {
        let pid = u16::from_be_bytes([p[1], p[2]]) & 0x1fff;
        if (pid == 0 || pid == PMT_PID) && self.tables.len() < 2 * PACKET {
            self.tables.extend_from_slice(p);
        }
        if pid == VIDEO_PID && p[1] & 0x40 != 0 {
            let keyframe = p[3] & 0x20 != 0 && p[4] > 0 && p[5] & 0x40 != 0;
            if keyframe {
                self.cut(now);
                self.cur_start = Some(now);
            }
            self.last_frame = self.cur.len();
        }
        if self.cur_start.is_some() {
            self.cur.extend_from_slice(p);
        }
    }

    /// Close the current chunk and drop whatever is older than `keep`.
    fn cut(&mut self, now: Instant) {
        let Some(start) = self.cur_start.take() else { return };
        let data = self.cur.clone(); // exactly as big as needed, and `cur` keeps its space
        self.cur.clear();
        if let Some(f) = &mut self.recording
            && let Err(e) = f.write_all(&data)
        {
            self.recording_error = Some(e);
            self.recording = None;
        }
        self.serial += 1;
        let chunk = match &self.spill {
            Some(dir) => {
                let path = dir.join(format!("{}.ts", self.serial));
                match std::fs::write(&path, &data) {
                    Ok(()) => Chunk::Disk(path),
                    Err(_) => Chunk::Mem(data),
                }
            }
            None => {
                sys::rest(&data);
                Chunk::Mem(data)
            }
        };
        self.chunks.push_back((now - start, Arc::new(chunk)));
        let mut total: Duration = self.chunks.iter().map(|c| c.0).sum();
        while let Some(&(d, _)) = self.chunks.front() {
            if total - d < self.keep {
                break;
            }
            total -= d;
            self.chunks.pop_front();
        }
    }

    /// Encoder restarted: its half-written frame is useless, older chunks still play.
    pub fn end_session(&mut self, now: Instant) {
        self.cur.truncate(self.last_frame);
        if !self.cur.is_empty() {
            self.cut(now);
        }
        self.cur.clear();
        self.cur_start = None;
        self.last_frame = 0;
        self.partial.clear();
    }

    pub fn clear(&mut self) {
        self.end_session(Instant::now());
        self.chunks.clear();
        self.tables.clear();
    }

    /// The stream type of the video, first in ffmpeg's program table.
    pub fn hevc(&self) -> bool {
        self.tables.get(PACKET + 17) == Some(&0x24)
    }

    /// How far back a clip can reach right now.
    pub fn seconds(&self) -> f32 {
        let cur = self.cur_start.map_or(Duration::ZERO, |s| s.elapsed());
        (self.chunks.iter().map(|c| c.0).sum::<Duration>() + cur).min(self.keep).as_secs_f32()
    }

    /// The newest chunks covering `want`, oldest first, starting on a keyframe.
    pub fn last(&self, want: Duration, now: Instant) -> Vec<Arc<Chunk>> {
        let mut out = Vec::new();
        let mut have = Duration::ZERO;
        if let Some(start) = self.cur_start.filter(|_| self.last_frame > 0) {
            out.push(Arc::new(Chunk::Mem(self.cur[..self.last_frame].to_vec())));
            have += now - start;
        }
        for (d, c) in self.chunks.iter().rev() {
            if have >= want {
                break;
            }
            have += *d;
            out.push(c.clone());
        }
        if !out.is_empty() {
            out.push(Arc::new(Chunk::Mem(self.tables.clone())));
        }
        out.reverse();
        out
    }

    pub fn start_recording(&mut self, mut f: File) -> io::Result<()> {
        f.write_all(&self.tables)?;
        self.recording_error = None;
        self.recording = Some(f);
        Ok(())
    }

    /// An error means the file ends early; what was written is still usable.
    pub fn stop_recording(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.recording.take() {
            f.write_all(&self.cur[..self.last_frame])?;
        }
        self.recording_error.take().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, start: bool, key: bool, tag: u8) -> Vec<u8> {
        let mut p = vec![tag; PACKET];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8 | if start { 0x40 } else { 0 };
        p[2] = pid as u8;
        p[3] = if key { 0x30 } else { 0x10 };
        p[4] = 7;
        p[5] = if key { 0x40 } else { 0 };
        p
    }

    fn bytes(chunks: &[Arc<Chunk>]) -> Vec<u8> {
        let mut v = Vec::new();
        chunks.iter().for_each(|c| c.write_to(&mut v).unwrap());
        v
    }

    fn filled(spill: Option<PathBuf>) -> (Ring, Instant) {
        let t = Instant::now();
        let mut r = Ring { keep: Duration::from_secs(5), spill, ..Default::default() };
        let mut stream = [packet(0, true, false, 0), packet(PMT_PID, true, false, 0)].concat();
        for s in 0..20u8 {
            stream.extend(packet(VIDEO_PID, true, true, s));
            stream.extend(packet(VIDEO_PID, true, false, s));
            // Odd split sizes: pipes do not respect packet borders.
            for part in stream.chunks(101) {
                r.feed(part, t + Duration::from_secs(s as u64));
            }
            stream.clear();
        }
        (r, t + Duration::from_secs(20))
    }

    #[test]
    fn keeps_only_the_requested_past() {
        let (r, now) = filled(None);
        assert_eq!(r.chunks.len(), 5);
        assert!(r.chunks.iter().all(|c| matches!(&*c.1, Chunk::Mem(b) if b.capacity() == b.len())), "no unused memory");
        let b = bytes(&r.last(Duration::from_secs(3), now));
        // tables + 2 full chunks + the unfinished chunk without its last frame
        assert_eq!(b.len(), PACKET * (2 + 4 + 1));
        assert_eq!(b[2 * PACKET + 100], 17);
    }

    #[test]
    fn spills_to_disk_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("clips-ring-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut r, now) = filled(Some(dir.clone()));
        assert_eq!(bytes(&r.last(Duration::from_secs(3), now)).len(), PACKET * 7);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 5);
        r.clear();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn session_restart_keeps_history() {
        let (mut r, now) = filled(None);
        r.end_session(now);
        assert_eq!(bytes(&r.last(Duration::from_secs(99), now)).len(), PACKET * (2 + 4 * 2 + 1));
    }

    /// Measuring only, removed again.
    #[cfg(windows)]
    #[test]
    fn zz_disk() {
        use std::process::{Command, Stdio};
        let noise: Vec<u8> = (0..10_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for kind in ["idle", "memory", "resting", "idle again"] {
            let disk = Command::new("typeperf").args([r"\PhysicalDisk(_Total)\Disk Write Bytes/sec", r"\Memory\Available MBytes", r"\Memory\Modified Page List Bytes", r"\Memory\Pages Output/sec", "-sc", "16"]).stdout(Stdio::piped()).spawn().unwrap();
            let mut mem = vec![];
            for n in 0..18 {
                if kind == "memory" || kind == "resting" {
                    mem.push(noise.clone());
                }
                if kind == "resting" {
                    sys::rest(&mem[n]);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            let me = Command::new("powershell").args(["-NoProfile", "-Command", &format!("$p = Get-Process -Id {}; '{{0:n0}} MB private, {{1:n0}} MB working set' -f ($p.PrivateMemorySize64 / 1MB), ($p.WorkingSet64 / 1MB)", std::process::id())]).output().unwrap();
            let t = Instant::now();
            let sum: u64 = mem.iter().flatten().map(|b| *b as u64).sum();
            let read = t.elapsed();
            let out = String::from_utf8_lossy(&disk.wait_with_output().unwrap().stdout).into_owned();
            let row = |n: usize| out.lines().filter_map(|l| l.split('"').nth(1 + 2 * n)?.parse::<f64>().ok()).collect::<Vec<_>>();
            let short = |n: usize, by: f64| row(n).iter().map(|r| (r / by).round() / 10.0).collect::<Vec<_>>();
            println!("ZZ {kind}: {} | read again in {read:?} ({sum}) | disk MB/s {:?} | free MB {:?} | modified MB {:?} | paged out/s {:?}", String::from_utf8_lossy(&me.stdout).trim(), short(1, 1e5), short(2, 0.1), short(3, 1e5), short(4, 0.1));
        }
    }
}
