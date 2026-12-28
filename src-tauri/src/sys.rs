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

#[cfg(windows)]
pub use win::*;
#[cfg(windows)]
mod win {
    use super::{Game, Program, game_name};
    use crate::{
        audio::{Input, Queue},
        config::Config,
        recorder::Source,
    };
    use anyhow::{Context, Result, bail};
    use std::{
        cell::RefCell,
        collections::{BTreeSet, VecDeque},
        ffi::c_void,
        os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},
        path::{Path, PathBuf},
        process::{Child, Command},
        sync::{
            Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
        },
    };
    use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
    use webview2_com::{Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler};
    use windows::{
        Wdk::Graphics::Direct3D::{D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL, D3DKMTSetProcessSchedulingPriorityClass},
        Win32::{
            Storage::FileSystem::GetDiskFreeSpaceExW,
            Foundation::{COLORREF, CloseHandle, GlobalFree, HANDLE, HWND, LPARAM, POINT, RECT},
            Graphics::{
                Dxgi::{CreateDXGIFactory1, IDXGIFactory1},
                Gdi::{
                    BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, DIB_RGB_COLORS, GetDIBits, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DeleteObject,
                    DrawTextW, FillRect, GetDC, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow, OUT_DEFAULT_PRECIS, ReleaseDC,
                    SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT, UpdateWindow,
                },
            },
            Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_MEMORY, SND_NODEFAULT},
            Networking::WinHttp::{
                SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID, SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA, WINHTTP_ACCESS_TYPE_NO_PROXY,
                WINHTTP_FLAG_SECURE, WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
                WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
            },
            System::{
                DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
                Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
                Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock, VirtualUnlock},
                Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
                Threading::{ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyIcon, DestroyWindow, GetIconInfo, HICON, ICONINFO, PrivateExtractIconsW, DispatchMessageW, EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, LWA_ALPHA, MSG,
                PM_REMOVE, PeekMessageW, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetWindowDisplayAffinity, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
        core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
    };

    pub fn disk_free(folder: &Path) -> Option<u64> {
        let mut free = 0;
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
        Some(free)
    }

    /// Takes memory that nobody will read for a while out of our working set. It stays in RAM while there is some to spare, and is the first to go when a game needs it.
    pub fn rest(data: &[u8]) {
        let _ = unsafe { VirtualUnlock(data.as_ptr().cast(), data.len()) }; // always "fails" with ERROR_NOT_LOCKED, that is the documented way
    }

    /// Puts a hidden page to sleep and gives its memory back. It wakes up by itself when it is shown.
    pub fn suspend(page: tauri::webview::PlatformWebview) {
        let done = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = unsafe { page.controller().CoreWebView2().and_then(|w| w.cast::<ICoreWebView2_3>()).and_then(|w| w.TrySuspend(&done)) }; // older WebView2: it stays awake
    }

    /// Asks a Riot program on this PC. Its certificate is self-signed, which is fine for an address that never leaves the PC.
    pub fn local_get(port: u16, path: &str, headers: &str) -> Result<Vec<u8>> {
        struct Handle(*mut c_void);
        impl Drop for Handle {
            fn drop(&mut self) {
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
        // Lives as long as the app, because it keeps the connections open: encryption has to be set up only once.
        static SESSION: OnceLock<usize> = OnceLock::new();
        unsafe {
            let session = *SESSION.get_or_init(|| {
                let s = WinHttpOpen(w!("Clips"), WINHTTP_ACCESS_TYPE_NO_PROXY, None, None, 0);
                let _ = WinHttpSetTimeouts(s, 2000, 2000, 2000, 2000);
                s as usize
            });
            let server = Handle(WinHttpConnect(session as _, w!("127.0.0.1"), port, 0));
            let request = Handle(WinHttpOpenRequest(server.0, w!("GET"), &HSTRING::from(path), None, None, std::ptr::null(), WINHTTP_FLAG_SECURE));
            let trust = SECURITY_FLAG_IGNORE_UNKNOWN_CA | SECURITY_FLAG_IGNORE_CERT_CN_INVALID | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
            WinHttpSetOption(Some(request.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(&trust.to_ne_bytes()))?;
            let headers: Vec<u16> = headers.encode_utf16().collect();
            WinHttpSendRequest(request.0, (!headers.is_empty()).then_some(&headers), None, 0, 0, 0)?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
            let (mut code, mut size) = (0u32, 4);
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, None, Some((&raw mut code).cast()), &mut size, std::ptr::null_mut())?;
            if code != 200 {
                bail!("{path}: {code}");
            }
            let (mut out, mut part, mut n) = (Vec::new(), [0u8; 8192], 0);
            loop {
                WinHttpReadData(request.0, part.as_mut_ptr().cast(), part.len() as u32, &mut n)?;
                if n == 0 {
                    return Ok(out);
                }
                out.extend(&part[..n as usize]);
            }
        }
    }

    /// Puts the files themselves on the clipboard, like Ctrl+C in Explorer.
    pub fn copy_files(paths: &[PathBuf]) -> Result<()> {
        // DROPFILES: where the names begin, nothing for 12 bytes, and that they are UTF-16.
        let mut data: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|n| n.to_le_bytes()).collect();
        let names = paths.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).chain([0]);
        data.extend(names.flat_map(u16::to_le_bytes));
        const CF_HDROP: u32 = 15;
        // Another program may be reading it right now.
        let open = (0..20).any(|_| unsafe { OpenClipboard(None) }.is_ok() || { std::thread::sleep(std::time::Duration::from_millis(25)); false });
        if !open {
            bail!("Another program is using the clipboard");
        }
        let put = || unsafe {
            EmptyClipboard()?;
            let mem = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
            let to = GlobalLock(mem);
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
                let _ = GlobalUnlock(mem);
            }
            // From here on the memory belongs to Windows.
            SetClipboardData(CF_HDROP, Some(HANDLE(mem.0))).map(drop).inspect_err(|_| drop(GlobalFree(Some(mem))))
        };
        let done = put();
        let _ = unsafe { CloseClipboard() };
        done.context("Could not copy")
    }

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

    /// The picture of a program as an .ico file, read from its exe on the disk like Explorer does.
    pub fn icon(pid: u32) -> Option<Vec<u8>> {
        const SIZE: i32 = 64;
        let mut path = [0u16; 260];
        let name: Vec<u16> = exe_path(pid)?.encode_utf16().collect();
        path[..259].get_mut(..name.len())?.copy_from_slice(&name);
        let (mut icon, mut parts) = ([HICON::default()], ICONINFO::default());
        // 40 bytes that the file format shares with Windows.
        let mut head = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: SIZE, biHeight: SIZE, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
        unsafe {
            if PrivateExtractIconsW(&path, 0, SIZE, SIZE, Some(&mut icon), None, 0) != 1 || icon[0].is_invalid() {
                return None;
            }
            let ok = GetIconInfo(icon[0], &mut parts).is_ok();
            let dc = GetDC(None);
            let lines = if ok { GetDIBits(dc, parts.hbmColor, 0, SIZE as u32, Some(pixels.as_mut_ptr().cast()), &mut head, DIB_RGB_COLORS) } else { 0 };
            ReleaseDC(None, dc);
            let _ = (DeleteObject(parts.hbmColor.into()), DeleteObject(parts.hbmMask.into()), DestroyIcon(icon[0]));
            if lines != SIZE {
                return None;
            }
        }
        // Old icons have no transparency of their own: show the square.
        if pixels.iter().skip(3).step_by(4).all(|a| *a == 0) {
            pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
        let mask = [0u8; (SIZE * SIZE / 8) as usize];
        let size = (40 + pixels.len() + mask.len()) as u32;
        let mut out = vec![0, 0, 1, 0, 1, 0, SIZE as u8, SIZE as u8, 0, 0, 1, 0, 32, 0];
        // Both pictures count for the height: the colors and the mask.
        for n in [size, 22, 40, SIZE as u32, SIZE as u32 * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            out.extend(n.to_le_bytes());
        }
        out.extend(pixels);
        out.extend(mask);
        Some(out)
    }

    /// A game that uses the whole GPU would starve the capture, and the clip stutters.
    pub fn gpu_priority(c: &Child) {
        let _ = unsafe { D3DKMTSetProcessSchedulingPriorityClass(HANDLE(c.as_raw_handle()), D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL) };
    }

    pub fn in_front(game: &Game) -> bool {
        window_pid(unsafe { GetForegroundWindow() }) == game.pid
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
        // Runs every second: the game that is already known needs no second look.
        if big && let Some(g) = current.filter(|g| g.pid == pid) {
            return Some(Game { hwnd: hwnd.0 as isize, ..g.clone() });
        }
        // Anti-cheat may refuse the path. The bare file name is public.
        let path = || exe_path(pid).or_else(|| processes().into_iter().find(|p| p.0 == pid).map(|p| p.2));
        if big && let Some(name) = path().and_then(|p| game_name(&p, &cfg.games)).filter(|n| cfg.reach(Some(n)) > 0) {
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

    /// Which GPU and which of its outputs a monitor hangs on.
    fn find_output(monitor: HMONITOR) -> Option<(u32, u32, u32, RECT)> {
        // Asked every second, and going through every GPU can wake up one that sleeps: the answer counts until something about the screens changes.
        thread_local!(static KNOWN: RefCell<Option<(IDXGIFactory1, HMONITOR, (u32, u32, u32, RECT))>> = const { RefCell::new(None) });
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
        KNOWN.with_borrow_mut(|known| {
            if let Some((factory, m, out)) = known
                && *m == monitor
                && out.3 == info.rcMonitor
                && unsafe { factory.IsCurrent() }.as_bool()
            {
                return Some(*out);
            }
            let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
            let out = search_output(&factory, monitor)?;
            *known = Some((factory, monitor, out));
            Some(out)
        })
    }

    fn search_output(factory: &IDXGIFactory1, monitor: HMONITOR) -> Option<(u32, u32, u32, RECT)> {
        unsafe {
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
        let name = crate::autoclip::capital(&path.file_stem()?.to_string_lossy());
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

    /// Plays a wav file, or our own sound.
    pub fn beep(own: Option<PathBuf>) {
        if let Some(path) = own {
            let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let _ = unsafe { PlaySoundW(PCWSTR(path.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT) };
            return;
        }
        static WAV: &[u8] = include_bytes!("../clip.wav");
        let _ = unsafe { PlaySoundW(PCWSTR(WAV.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
    }

    /// A small message over the game for two seconds. It takes no clicks and no focus, and no capture sees it.
    pub fn popup(title: String, text: String) {
        std::thread::spawn(move || unsafe {
            let front = GetForegroundWindow();
            if window_pid(front) == std::process::id() {
                return; // our own window has already said it
            }
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY), &mut m).as_bool() {
                return;
            }
            let screen = m.rcMonitor;
            let u = |v: i32| v * (screen.bottom - screen.top).max(800) / 1080;
            let (w, h) = (u(330), u(74));
            // Left edge, below the middle: free in CS2, VALORANT and LoL.
            let (x, y) = (screen.left + u(24), screen.top + (screen.bottom - screen.top) * 54 / 100);
            let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let Ok(window) = CreateWindowExW(style, w!("STATIC"), None, WS_POPUP, x, y, w, h, None, None, None, None) else { return };
            let _ = SetLayeredWindowAttributes(window, COLORREF(0), 242, LWA_ALPHA);
            // Windows before 2004 cannot hide it from clips: then rather no message.
            if SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE).is_ok() {
                SetWindowRgn(window, Some(CreateRoundRectRgn(0, 0, w + 1, h + 1, u(20), u(20))), false);
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                let _ = UpdateWindow(window);
                let dc = GetDC(Some(window));
                // Colors are blue, green, red.
                for (color, right) in [(0x221916, w), (0x1cb8ff, u(5))] {
                    let brush = CreateSolidBrush(COLORREF(color));
                    FillRect(dc, &RECT { left: 0, top: 0, right, bottom: h }, brush);
                    let _ = DeleteObject(brush.into());
                }
                SetBkMode(dc, TRANSPARENT);
                for (line, top, size, weight, color) in [(&title, 13, 20, 700, 0xf8f4f2), (&text, 39, 17, 400, 0xb5a49d)] {
                    let font = CreateFontW(-u(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
                    let old = SelectObject(dc, font.into());
                    SetTextColor(dc, COLORREF(color));
                    let mut area = RECT { left: u(22), top: u(top), right: w - u(14), bottom: h };
                    DrawTextW(dc, &mut line.encode_utf16().collect::<Vec<_>>(), &mut area, DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                    SelectObject(dc, old);
                    let _ = DeleteObject(font.into());
                }
                ReleaseDC(Some(window), dc);
                for _ in 0..40 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, Some(window), 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
            }
            let _ = DestroyWindow(window);
        });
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
        fn lists_processes() {
            assert!(processes().iter().any(|p| p.0 == std::process::id()));
            assert!(exe_path(std::process::id()).unwrap().ends_with(".exe"));
        }

        #[test]
        fn reads_icons() {
            let mut c = Command::new("cmd").stdin(std::process::Stdio::piped()).spawn().unwrap(); // waits for input
            let icon = icon(c.id());
            let _ = c.kill();
            let icon = icon.unwrap();
            if let Ok(to) = std::env::var("CLIPS_ICON") {
                std::fs::write(to, &icon).unwrap();
            }
            assert_eq!(icon.len(), 22 + 40 + 64 * 64 * 4 + 512);
            let shown = icon[62..].chunks(4).take(4096).filter(|p| p[3] > 200).count();
            assert!(shown > 400, "{shown} pixels");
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
    use anyhow::{Result, bail};
    use std::{
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    pub fn disk_free(_: &Path) -> Option<u64> {
        None
    }
    pub fn rest(_: &[u8]) {}
    pub fn suspend(_: tauri::webview::PlatformWebview) {}
    pub fn local_get(_: u16, _: &str, _: &str) -> Result<Vec<u8>> {
        bail!("only on Windows")
    }
    pub fn copy_files(_: &[PathBuf]) -> Result<()> {
        bail!("only on Windows")
    }
    pub fn hide_console(_: &mut Command) {}
    pub fn low_priority(_: &mut Command) {}
    pub fn high_priority(_: &mut Command) {}
    pub fn gpu_priority(_: &std::process::Child) {}
    pub fn in_front(_: &Game) -> bool {
        true
    }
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
    pub fn icon(_: u32) -> Option<Vec<u8>> {
        None
    }
    pub fn beep(_: Option<PathBuf>) {}
    pub fn popup(_: String, _: String) {}
    pub fn steam_dir() -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::game_name;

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
