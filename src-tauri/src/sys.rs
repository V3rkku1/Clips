//! Everything that talks to Windows. Other systems get stand-ins so the rest can be developed there.
use serde::Serialize;

#[derive(Clone, Debug)]
pub struct Game {
    pub name: String,
    pub pid: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub hwnd: isize,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Program {
    pub exe: String,
    pub name: String,
}

/// Games outside a store folder, or whose folder name is not their name.
#[cfg_attr(not(windows), allow(dead_code))]
const KNOWN: &[(&str, &str)] = &[
    ("cs2.exe", "Counter-Strike 2"),
    ("valorant-win64-shipping.exe", "VALORANT"),
    ("league of legends.exe", "League of Legends"),
    ("fortniteclient-win64-shipping.exe", "Fortnite"),
    ("robloxplayerbeta.exe", "Roblox"),
    ("minecraft.windows.exe", "Minecraft"),
    ("javaw.exe", "Minecraft"),
    ("overwatch.exe", "Overwatch 2"),
    ("rocketleague.exe", "Rocket League"),
    ("r5apex.exe", "Apex Legends"),
    ("r5apex_dx12.exe", "Apex Legends"),
    ("cod.exe", "Call of Duty"),
    ("gta5.exe", "Grand Theft Auto V"),
    ("gta5_enhanced.exe", "Grand Theft Auto V"),
    ("fivem_gtaprocess.exe", "FiveM"),
    ("rainbowsix.exe", "Rainbow Six Siege"),
    ("rainbowsix_vulkan.exe", "Rainbow Six Siege"),
    ("escapefromtarkov.exe", "Escape from Tarkov"),
    ("genshinimpact.exe", "Genshin Impact"),
    ("osu!.exe", "osu!"),
    ("wow.exe", "World of Warcraft"),
];

/// Display name if this executable is a game.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn game_name(path: &str, custom: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let parts: Vec<&str> = path.split(['\\', '/']).collect();
    let exe = parts.last()?.to_lowercase();
    if let Some(n) = custom.get(&exe) {
        return Some(n.clone());
    }
    if let Some((_, n)) = KNOWN.iter().find(|k| k.0 == exe) {
        return Some(n.to_string());
    }
    // Store folders are named after the game: ...\steamapps\common\Hades\Hades.exe
    let at = parts.windows(2).position(|w| {
        w[0].eq_ignore_ascii_case("steamapps") && w[1].eq_ignore_ascii_case("common")
            || ["epic games", "xboxgames", "gog games"].contains(&w[1].to_lowercase().as_str())
    })?;
    let name = *parts.get(at + 2)?;
    let not_games = ["launcher", "directxredist", "epic online services", "wallpaper_engine", "steamvr", "steamworks shared"];
    (at + 3 < parts.len() && !not_games.contains(&name.to_lowercase().as_str())).then(|| name.to_string())
}

/// A recognized word: text, left, top, height.
#[cfg_attr(not(windows), allow(dead_code))]
pub type Word = (String, f32, f32, f32);

/// Joins words at the same height into rows, left to right. Recognition itself splits a row
/// wherever there is a wide gap, such as the weapon picture between two names.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn rows(mut words: Vec<Word>) -> Vec<String> {
    let middle = |w: &Word| w.2 + w.3 / 2.0;
    words.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
    let mut rows: Vec<Vec<Word>> = Vec::new();
    for w in words {
        match rows.last_mut() {
            Some(r) if middle(&w) - middle(&r[0]) < w.3.max(r[0].3) * 0.6 => r.push(w),
            _ => rows.push(vec![w]),
        }
    }
    rows.iter_mut().for_each(|r| r.sort_by(|a, b| a.1.total_cmp(&b.1)));
    rows.iter().map(|r| r.iter().map(|w| w.0.as_str()).collect::<Vec<_>>().join(" ")).collect()
}

#[cfg(windows)]
pub use win::*;
#[cfg(windows)]
mod win {
    use super::{Game, Program, game_name, rows};
    use crate::{
        audio::{Input, Queue},
        config::Config,
        recorder::Source,
    };
    use anyhow::{Context, Result};
    use std::{
        collections::{BTreeSet, VecDeque},
        os::windows::process::CommandExt,
        path::PathBuf,
        process::Command,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
    use windows::{
        Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Storage::Streams::DataWriter,
        Win32::{
            Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
            Graphics::{
                Dxgi::{CreateDXGIFactory1, IDXGIFactory1},
                Gdi::{ClientToScreen, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromWindow},
            },
            Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT},
            System::{
                Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
                Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
                Threading::{ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
            },
            UI::WindowsAndMessaging::{EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible},
        },
        core::{BOOL, PCWSTR, PWSTR, w},
    };

    pub fn hide_console(c: &mut Command) {
        c.creation_flags(CREATE_NO_WINDOW.0);
    }

    /// Editing and thumbnails must never take CPU time from the game.
    pub fn low_priority(c: &mut Command) {
        c.creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0);
    }

    /// Capture needs little CPU but needs it on time, also when a game uses every core.
    pub fn high_priority(c: &mut Command) {
        c.creation_flags(CREATE_NO_WINDOW.0 | ABOVE_NORMAL_PRIORITY_CLASS.0);
    }

    fn exe_path(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = CloseHandle(h);
            r.ok()?;
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    fn window_pid(hwnd: HWND) -> u32 {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid
    }

    fn client(hwnd: HWND) -> Option<(POINT, i32, i32)> {
        let (mut r, mut p) = (RECT::default(), POINT::default());
        unsafe {
            GetClientRect(hwnd, &mut r).ok()?;
            ClientToScreen(hwnd, &mut p).ok().ok()?;
        }
        Some((p, r.right, r.bottom))
    }

    /// The game in front, else the one already being captured while it still runs.
    pub fn detect(cfg: &Config, current: Option<&Game>) -> Option<Game> {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = window_pid(hwnd);
        // Splash screens and launchers are small; wait for a real game window.
        let big = client(hwnd).is_some_and(|(_, w, h)| w >= 640 && h >= 480);
        if big && let Some(name) = exe_path(pid).and_then(|p| game_name(&p, &cfg.games)) {
            return Some(Game { name, pid, hwnd: hwnd.0 as isize });
        }
        let g = current?;
        let hwnd = HWND(g.hwnd as _);
        (unsafe { IsWindow(Some(hwnd)) }.as_bool() && window_pid(hwnd) == g.pid).then(|| g.clone())
    }

    /// Where the game (or the primary monitor) is. None while minimized.
    pub fn source(game: Option<&Game>) -> Option<Source> {
        let hwnd = game.map(|g| HWND(g.hwnd as _));
        let monitor = match hwnd {
            Some(h) if unsafe { IsIconic(h) }.as_bool() => return None,
            Some(h) => unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) },
            None => unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) },
        };
        let (adapter, output, vendor, r) = find_output(monitor)?;
        let (mw, mh) = (r.right - r.left, r.bottom - r.top);
        let mut area = (0, 0, mw, mh);
        if let Some((p, w, h)) = hwnd.and_then(client) {
            let (x0, y0) = ((p.x - r.left).clamp(0, mw), (p.y - r.top).clamp(0, mh));
            let (x1, y1) = ((p.x - r.left + w).clamp(0, mw), (p.y - r.top + h).clamp(0, mh));
            area = (x0, y0, x1 - x0, y1 - y0);
        }
        let (x, y, w, h) = area;
        (w >= 64 && h >= 64).then_some(Source { adapter, output, vendor, x: x as u32, y: y as u32, w: w as u32 & !1, h: h as u32 & !1, origin: (r.left, r.top) })
    }

    fn find_output(monitor: HMONITOR) -> Option<(u32, u32, u32, RECT)> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            for a in 0.. {
                let adapter = factory.EnumAdapters(a).ok()?;
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else { break };
                    let d = output.GetDesc().ok()?;
                    if d.Monitor == monitor {
                        return Some((a, o, adapter.GetDesc().ok()?.VendorId, d.DesktopCoordinates));
                    }
                }
            }
            None
        }
    }

    /// (pid, parent pid, lowercase exe name)
    pub fn processes() -> Vec<(u32, u32, String)> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut e);
            while more.is_ok() {
                let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase()));
                more = Process32NextW(snap, &mut e);
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn program(pid: u32) -> Option<Program> {
        let path = PathBuf::from(exe_path(pid)?);
        let name = path.file_stem()?.to_string_lossy().into_owned();
        let name = name[..1.min(name.len())].to_uppercase() + name.get(1..).unwrap_or("");
        Some(Program { exe: path.file_name()?.to_string_lossy().to_lowercase(), name })
    }

    /// Apps that currently have a sound session.
    pub fn audio_apps() -> Result<Vec<Program>> {
        wasapi::initialize_mta().ok()?;
        let sessions = DeviceEnumerator::new()?.get_default_device(Direction::Render)?.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
        let mut out = BTreeSet::new();
        for i in 0..sessions.get_count()? {
            let pid = sessions.get_session(i).and_then(|s| s.get_process_id()).unwrap_or(0);
            if pid != 0 && pid != std::process::id() {
                out.extend(program(pid));
            }
        }
        Ok(out.into_iter().collect())
    }

    pub fn mics() -> Result<Vec<String>> {
        wasapi::initialize_mta().ok()?;
        let all = DeviceEnumerator::new()?.get_device_collection(Direction::Capture)?;
        Ok((0..all.get_nbr_devices()?).filter_map(|i| all.get_device_at_index(i).ok()?.get_friendlyname().ok()).collect())
    }

    /// Programs with a visible window, for adding a game by hand.
    pub fn open_programs() -> Vec<Program> {
        unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
            unsafe {
                if IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
                    (*(out.0 as *mut BTreeSet<u32>)).insert(window_pid(hwnd));
                }
            }
            true.into()
        }
        let mut pids = BTreeSet::<u32>::new();
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut pids as isize)) };
        pids.remove(&std::process::id());
        pids.into_iter().filter_map(program).collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// Blocks, queueing 48 kHz stereo until told to stop.
    pub fn capture_audio(input: &Input, queue: &Mutex<Queue>, stop: &AtomicBool) -> Result<()> {
        wasapi::initialize_mta().ok()?;
        let (mut client, direction) = match input {
            Input::Process { pid, include } => (AudioClient::new_application_loopback_client(*pid, *include)?, Direction::Capture),
            Input::Mic(name) => {
                let all = DeviceEnumerator::new()?;
                // A chosen mic that is unplugged falls back to the default one.
                let chosen = (!name.is_empty()).then(|| all.get_device_collection(Direction::Capture)?.get_device_with_name(name)).and_then(Result::ok);
                let device = match chosen {
                    Some(d) => d,
                    None => all.get_default_device(Direction::Capture)?,
                };
                (device.get_iaudioclient()?, Direction::Capture)
            }
        };
        let format = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
        client.initialize_client(&format, direction, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
        let event = client.set_get_eventhandle()?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        let mut bytes = VecDeque::new();
        while !stop.load(Ordering::Relaxed) {
            // Silent apps send nothing at all, so a timeout is normal.
            let _ = event.wait_for_event(200);
            while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                capture.read_from_device_to_deque(&mut bytes)?;
            }
            let samples = bytes.make_contiguous().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()));
            queue.lock().unwrap().push(samples);
            bytes.clear();
        }
        let _ = client.stop_stream();
        Ok(())
    }

    pub fn ocr(gray: &[u8], width: u32, height: u32) -> Result<Vec<String>> {
        thread_local!(static ENGINE: Option<OcrEngine> = {
            let _ = wasapi::initialize_mta();
            OcrEngine::TryCreateFromUserProfileLanguages().ok()
        });
        ENGINE.with(|e| {
            let engine = e.as_ref().context("Windows has no text recognition language installed")?;
            let writer = DataWriter::new()?;
            writer.WriteBytes(gray)?;
            let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Gray8, width as i32, height as i32)?;
            let result = engine.RecognizeAsync(&bitmap)?.join()?;
            let mut words = Vec::new();
            for line in result.Lines()? {
                for word in line.Words()? {
                    let r = word.BoundingRect()?;
                    words.push((word.Text()?.to_string(), r.X, r.Y, r.Height));
                }
            }
            Ok(rows(words))
        })
    }

    pub fn beep() {
        static WAV: &[u8] = include_bytes!("../clip.wav");
        let _ = unsafe { PlaySoundW(PCWSTR(WAV.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
    }

    pub fn steam_dir() -> Option<PathBuf> {
        let mut buf = [0u16; 512];
        let mut len = size_of_val(&buf) as u32;
        unsafe { RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Valve\\Steam"), w!("SteamPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) }.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]).into())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_text_from_pixels() {
            // Screenshot of the stand-in game in scripts/e2e.ps1, cropped the way valorant_watch does.
            let gray = include_bytes!("../tests/feed.gray");
            let lines = ocr(gray, 1400, 1020).unwrap();
            println!("{lines:?}");
            assert!(lines.contains(&"Player One Enemy Jett".to_string()), "{lines:?}");
            assert!(lines.contains(&"Player One Sova Main".to_string()), "{lines:?}");
        }

        #[test]
        fn lists_processes() {
            assert!(processes().iter().any(|p| p.0 == std::process::id()));
            assert!(exe_path(std::process::id()).unwrap().ends_with(".exe"));
        }

        #[test]
        fn captures_everything_but_us() {
            // Needs no audio device. A PC without the API must fail cleanly, not hang.
            let (q, stop) = (Mutex::new(Queue::default()), AtomicBool::new(false));
            std::thread::scope(|s| {
                let t = s.spawn(|| capture_audio(&Input::Process { pid: std::process::id(), include: false }, &q, &stop));
                std::thread::sleep(std::time::Duration::from_secs(1));
                stop.store(true, Ordering::Relaxed);
                println!("process loopback: {:?}", t.join().unwrap());
            });
        }
    }
}

#[cfg(not(windows))]
pub use stub::*;
#[cfg(not(windows))]
mod stub {
    use super::{Game, Program};
    use crate::{
        audio::{Input, Queue},
        config::Config,
        recorder::Source,
    };
    use anyhow::Result;
    use std::{
        path::PathBuf,
        process::Command,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    pub fn hide_console(_: &mut Command) {}
    pub fn low_priority(_: &mut Command) {}
    pub fn high_priority(_: &mut Command) {}
    pub fn detect(_: &Config, _: Option<&Game>) -> Option<Game> {
        Some(Game { name: "Counter-Strike 2".into(), pid: 1, hwnd: 0 })
    }
    pub fn source(_: Option<&Game>) -> Option<Source> {
        Some(Source { adapter: 0, output: 0, vendor: 0, x: 0, y: 0, w: 1280, h: 960, origin: (0, 0) })
    }
    pub fn processes() -> Vec<(u32, u32, String)> {
        vec![]
    }
    pub fn audio_apps() -> Result<Vec<Program>> {
        Ok(vec![])
    }
    pub fn mics() -> Result<Vec<String>> {
        Ok(vec![])
    }
    pub fn open_programs() -> Vec<Program> {
        vec![]
    }
    /// A 440 Hz tone.
    pub fn capture_audio(_: &Input, queue: &Mutex<Queue>, stop: &AtomicBool) -> Result<()> {
        let mut n = 0u32;
        while !stop.load(Ordering::Relaxed) {
            queue.lock().unwrap().push((n..n + 960).map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.2));
            n = (n + 960) % 96000;
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
    pub fn ocr(_: &[u8], _: u32, _: u32) -> Result<Vec<String>> {
        Ok(vec![])
    }
    pub fn beep() {}
    pub fn steam_dir() -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{game_name, rows};

    #[test]
    fn rows_join_across_gaps() {
        let w = |t: &str, x, y| (t.to_string(), x, y, 30.0);
        let words = vec![w("Jett", 700.0, 102.0), w("Mate", 90.0, 201.0), w("One", 90.0, 98.0), w("Player", 10.0, 100.0), w("Sova", 700.0, 199.0)];
        assert_eq!(rows(words), ["Player One Jett", "Mate Sova"]);
    }

    #[test]
    fn names_games() {
        let custom = [("mygame.exe".to_string(), "My Game".to_string())].into();
        let n = |p| game_name(p, &custom);
        assert_eq!(n(r"D:\Steam\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe").unwrap(), "Counter-Strike 2");
        assert_eq!(n(r"C:\Program Files (x86)\Steam\steamapps\common\Hades\x64\Hades.exe").unwrap(), "Hades");
        assert_eq!(n(r"C:\Program Files\Epic Games\Satisfactory\FactoryGame.exe").unwrap(), "Satisfactory");
        assert_eq!(n(r"C:\x\MyGame.exe").unwrap(), "My Game");
        assert_eq!(n(r"C:\Program Files (x86)\Epic Games\Launcher\Portal\EpicGamesLauncher.exe"), None);
        assert_eq!(n(r"C:\Program Files (x86)\Steam\steam.exe"), None);
        assert_eq!(n(r"C:\Windows\explorer.exe"), None);
    }
}
