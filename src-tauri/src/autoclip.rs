//! Turns game events into clips. CS2 reports them itself (Game State Integration);
//! VALORANT has no such API, so its kill feed is read off the screen. Neither touches the game.
use crate::{App, recorder, sys};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

/// How long a multi-kill may keep growing one clip.
pub const STREAK_SECONDS: u32 = 30;
const PORT: u16 = 38476;
/// Rarest last: the best event names the clip.
const EVENTS: [(&str, &str); 11] = [
    ("death", "Death"),
    ("kill", "Kill"),
    ("headshot", "Headshot"),
    ("knife", "Knife Kill"),
    ("mvp", "MVP"),
    ("win", "Match Win"),
    ("double", "Double Kill"),
    ("triple", "Triple Kill"),
    ("quad", "Quad Kill"),
    ("ace", "Ace"),
    ("penta", "Pentakill"),
];
const MULTI: [&str; 4] = ["double", "triple", "quad", "ace"];

fn rank(id: &str) -> usize {
    EVENTS.iter().position(|e| e.0 == id).unwrap_or(0)
}

/// Names for reaching each kill count between `old` (exclusive) and `new`.
fn multi(old: u64, new: u64) -> impl Iterator<Item = &'static str> {
    (old + 1..=new).filter_map(|n| MULTI.get((n as usize).checked_sub(2)?).copied())
}

pub fn start(app: Arc<App>) {
    let (tx, rx) = mpsc::channel();
    let lol_tx = tx.clone();
    {
        let (app, tx) = (app.clone(), tx.clone());
        thread::spawn(move || {
            if let Err(e) = cs2_listen(&app, tx) {
                app.error(format!("CS2 auto clips are off: {e:#}"));
            }
        });
    }
    {
        let app = app.clone();
        thread::spawn(move || {
            loop {
                if let Err(e) = valorant_watch(&app, &tx) {
                    eprintln!("valorant: {e:#}");
                }
                thread::sleep(Duration::from_secs(2));
            }
        });
    }
    {
        let app = app.clone();
        thread::spawn(move || {
            loop {
                // Fails until the match has loaded, which is normal.
                let _ = lol_watch(&app, &lol_tx);
                thread::sleep(Duration::from_secs(3));
            }
        });
    }
    thread::spawn(move || clipper(app, rx));
}

struct Event {
    id: &'static str,
    /// The gun behind every kill of the round, if it was only one.
    weapon: Option<String>,
}

struct Pending {
    first: Instant,
    due: Instant,
    best: Event,
}

/// "Triple Kill with AK-47 on Mirage"
fn title(e: &Event, map: Option<&str>) -> String {
    let weapon = e.weapon.as_ref().filter(|_| e.id == "kill" || e.id == "headshot" || MULTI.contains(&e.id));
    let weapon = weapon.map_or(String::new(), |w| format!(" with {w}"));
    let map = map.map_or(String::new(), |m| format!(" on {m}"));
    format!("{}{weapon}{map}", EVENTS[rank(e.id)].1)
}

/// Waits for the action to end so a triple kill is one clip, not three.
fn clipper(app: Arc<App>, rx: mpsc::Receiver<Event>) {
    let mut pending: Option<Pending> = None;
    loop {
        let event = match &pending {
            Some(p) => rx.recv_timeout(p.due.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        let (before, after) = {
            let c = app.cfg.read().unwrap();
            (c.before as f32, Duration::from_secs(c.after as u64))
        };
        match event {
            Ok(e) => {
                let now = Instant::now();
                let first = pending.as_ref().map_or(now, |p| p.first);
                let due = (now + after).min(first + after + Duration::from_secs(STREAK_SECONDS as u64));
                let best = match pending.take() {
                    Some(p) if rank(p.best.id) >= rank(e.id) => p.best,
                    _ => e,
                };
                pending = Some(Pending { first, due, best });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let p = pending.take().unwrap();
                let seconds = p.first.elapsed().as_secs_f32() + before;
                app.emit_saved(&recorder::save_clip(&app, seconds, &title(&p.best, app.current_map().as_deref())));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

// ---------- Counter-Strike 2 ----------

/// CS2 reads this at launch and then posts its state to us.
pub fn install_cs2(steam: &Path) -> Result<bool> {
    let vdf = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let libraries = vdf.lines().filter_map(|l| l.trim().strip_prefix("\"path\"")).map(|p| p.trim().trim_matches('"').replace("\\\\", "\\"));
    for lib in libraries.chain([steam.to_string_lossy().into_owned()]) {
        let dir = Path::new(&lib).join("steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg");
        if dir.is_dir() {
            let file = dir.join("gamestate_integration_clips.cfg");
            let text = format!(
                "\"Clips\"\n{{\n  \"uri\" \"http://127.0.0.1:{PORT}\"\n  \"timeout\" \"1.0\"\n  \"buffer\" \"0.0\"\n  \"throttle\" \"0.1\"\n  \"heartbeat\" \"10.0\"\n  \"data\"\n  {{\n    \"provider\" \"1\"\n    \"map\" \"1\"\n    \"player_id\" \"1\"\n    \"player_state\" \"1\"\n    \"player_match_stats\" \"1\"\n    \"player_weapons\" \"1\"\n  }}\n}}\n"
            );
            if std::fs::read_to_string(&file).is_ok_and(|t| t == text) {
                return Ok(false);
            }
            std::fs::write(&file, text).with_context(|| file.display().to_string())?;
            return Ok(true);
        }
    }
    bail!("CS2 is not installed")
}

fn cs2_listen(app: &App, tx: mpsc::Sender<Event>) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).with_context(|| format!("port {PORT} is taken"))?;
    let mut last = None;
    for stream in listener.incoming().flatten() {
        let Ok(state) = read_post(stream) else { continue };
        let events = cs2_events(&mut last, &state);
        *app.map.lock().unwrap() = state["map"]["name"].as_str().map(map_name);
        events.iter().for_each(|e| app.mark(e));
        let weapon = last.as_ref().and_then(|s| s.weapon.clone());
        let cfg = app.cfg.read().unwrap();
        if cfg.enabled && cfg.cs2_on && (cfg.arcade || !cs2_arcade(&state["map"])) {
            events.into_iter().filter(|e| cfg.cs2.contains(*e)).try_for_each(|id| tx.send(Event { id, weapon: weapon.clone() }))?;
        }
    }
    Ok(())
}

fn read_post(mut stream: TcpStream) -> Result<Value> {
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut r = BufReader::new(stream.try_clone()?).take(1 << 20);
    let mut len = 0;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            bail!("closed early");
        }
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("content-length:") {
            len = v.trim().parse()?;
        }
    }
    let mut body = Vec::new();
    r.take(len).read_to_end(&mut body)?;
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    Ok(serde_json::from_slice(&body)?)
}

/// Modes with endless respawns or no real rounds. Unlisted ones count as normal play.
fn cs2_arcade(map: &Value) -> bool {
    map["phase"] == "warmup"
        || ["deathmatch", "gungameprogressive", "gungametrbomb", "skirmish", "survival", "training", "cooperative", "coopmission"]
            .iter()
            .any(|m| map["mode"] == *m)
}

#[derive(Clone, Default)]
pub struct Cs2 {
    kills: u64,
    headshots: u64,
    deaths: u64,
    mvps: u64,
    over: bool,
    weapon: Option<String>,
}

/// "de_dust2" to "Dust 2"
fn map_name(id: &str) -> String {
    let id = id.rsplit('/').next().unwrap_or(id); // workshop maps carry a path
    let name = id.split_once('_').map_or(id, |x| x.1).replace('_', " ");
    match name.as_str() {
        "dust2" => "Dust 2".into(),
        _ => name.split(' ').map(capital).collect::<Vec<_>>().join(" "),
    }
}

fn capital(w: &str) -> String {
    let mut c = w.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Name of the gun in hand. Grenades are skipped: the kill may come from the gun before.
fn weapon_name(w: &Value) -> Option<String> {
    if w["state"] != "active" || matches!(w["type"].as_str(), None | Some("Knife" | "Grenade" | "C4")) {
        return None;
    }
    let id = w["name"].as_str()?.trim_start_matches("weapon_");
    Some(match id {
        "ak47" => "AK-47".into(),
        "m4a1" => "M4A4".into(),
        "m4a1_silencer" => "M4A1-S".into(),
        "awp" => "AWP".into(),
        "aug" => "AUG".into(),
        "sg556" => "SG 553".into(),
        "galilar" => "Galil AR".into(),
        "ssg08" => "SSG 08".into(),
        "scar20" => "SCAR-20".into(),
        "g3sg1" => "G3SG1".into(),
        "deagle" => "Desert Eagle".into(),
        "revolver" => "R8 Revolver".into(),
        "usp_silencer" => "USP-S".into(),
        "hkp2000" => "P2000".into(),
        "fiveseven" => "Five-SeveN".into(),
        "tec9" => "Tec-9".into(),
        "cz75a" => "CZ75".into(),
        "elite" => "Dual Berettas".into(),
        "taser" => "Zeus".into(),
        "mac10" => "MAC-10".into(),
        "ump45" => "UMP-45".into(),
        "bizon" => "PP-Bizon".into(),
        "xm1014" => "XM1014".into(),
        "mag7" => "MAG-7".into(),
        "sawedoff" => "Sawed-Off".into(),
        "p250" | "mp5sd" | "mp7" | "mp9" | "p90" | "m249" => id.to_uppercase(),
        _ => capital(id),
    })
}

pub fn cs2_events(last: &mut Option<Cs2>, v: &Value) -> Vec<&'static str> {
    let me = &v["player"];
    // While dead, `player` is whoever is being spectated.
    if me["steamid"].is_null() || me["steamid"] != v["provider"]["steamid"] {
        return vec![];
    }
    // Menus send a player without state: forget it, a new match starts from its own baseline.
    if me["state"].is_null() || me["match_stats"].is_null() {
        *last = None;
        return vec![];
    }
    let n = |p: &str| me.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    let now = Cs2 {
        kills: n("/state/round_kills"),
        headshots: n("/state/round_killhs"),
        deaths: n("/match_stats/deaths"),
        mvps: n("/match_stats/mvps"),
        over: v["map"]["phase"] == "gameover",
        weapon: me["weapons"].as_object().and_then(|w| w.values().find_map(weapon_name)),
    };
    let Some(old) = last.replace(now.clone()) else { return vec![] };
    // The counters start over every round.
    let (kills, headshots) = if now.kills < old.kills { (0, 0) } else { (old.kills, old.headshots) };
    // Name a gun only if it got every kill so far; switching guns between kills must not count.
    if let Some(s) = last
        && kills > 0
        && (now.kills == kills || old.weapon != now.weapon)
    {
        s.weapon = if now.kills == kills { old.weapon.clone() } else { None };
    }
    let mut out = Vec::new();
    if now.kills > kills {
        out.push("kill");
        out.extend(multi(kills, now.kills));
        if now.headshots > headshots {
            out.push("headshot");
        }
        let knife = |w: &Value| w["state"] == "active" && w["type"] == "Knife";
        if me["weapons"].as_object().is_some_and(|w| w.values().any(knife)) {
            out.push("knife");
        }
    }
    if now.deaths > old.deaths {
        out.push("death");
    }
    if now.mvps > old.mvps {
        out.push("mvp");
    }
    if now.over && !old.over {
        let score = |t: &str| v["map"][t]["score"].as_u64().unwrap_or(0);
        let (ct, t) = (score("team_ct"), score("team_t"));
        if (me["team"] == "CT" && ct > t) || (me["team"] == "T" && t > ct) {
            out.push("win");
        }
    }
    out
}

// ---------- VALORANT ----------

fn valorant_watch(app: &App, tx: &mpsc::Sender<Event>) -> Result<()> {
    let active = || {
        let cfg = app.cfg.read().unwrap();
        let playing = app.game.lock().unwrap().as_ref().is_some_and(|g| g.name == "VALORANT");
        let name = normalize(&cfg.valorant_name);
        (cfg.enabled && cfg.valorant_on && playing && name.chars().count() >= 3).then_some(name)
    };
    if active().is_none() {
        return Ok(());
    }
    let game = app.game.lock().unwrap().clone();
    let Some(screen) = sys::source(game.as_ref()) else { return Ok(()) };
    // The kill feed sits in the upper right corner.
    let mut area = screen.clone();
    area.w = recorder::even(screen.w as f64 * 0.36);
    area.x += screen.w - area.w;
    area.y += screen.h / 20;
    area.h = recorder::even(screen.h as f64 * 0.35);
    // Text recognition wants letters of roughly 30 px whatever the resolution.
    let (w, h) = (1400, recorder::even(1400.0 * area.h as f64 / area.w as f64));
    let mut child = recorder::watch_area(&area, w, h)?;
    let mut out = child.stdout.take().unwrap();
    let mut frame = vec![0; (w * h) as usize];
    let mut feed = Feed::default();
    let mut frames = 0u32;
    let result = loop {
        if let Err(e) = out.read_exact(&mut frame) {
            break Err(e.into());
        }
        let Some(name) = active() else { break Ok(()) };
        frames += 1;
        // Moved to another monitor or changed resolution: start over with the new area.
        if frames % 10 == 0 && sys::source(game.as_ref()).is_some_and(|s| s != screen) {
            break Ok(());
        }
        let lines = match sys::ocr(&frame, w, h) {
            Ok(l) => l,
            Err(e) => break Err(e),
        };
        let mut events = feed.update(&lines, &name, Instant::now());
        events.iter().for_each(|e| app.mark(e));
        let cfg = app.cfg.read().unwrap().clone();
        events.retain(|e| cfg.valorant.contains(*e));
        // Asked only when there is something to clip. No answer means clip: better one too many.
        if !events.is_empty() && !cfg.arcade && valorant_queue().is_ok_and(|q| valorant_arcade(&q)) {
            continue;
        }
        events.into_iter().try_for_each(|id| tx.send(Event { id, weapon: None }))?;
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Asks a Riot program on this PC.
fn riot_get(port: u16, path: &str, password: Option<&str>) -> Result<Value> {
    // Windows ships curl. The password goes through stdin, where other programs cannot see it.
    // The certificate is self-signed, which is fine for an address that never leaves the PC.
    let mut c = Command::new("curl");
    c.args(["-sfk", "--noproxy", "*", "-m", "2", "-K", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    sys::low_priority(&mut c);
    let mut child = c.spawn()?;
    let user = password.map_or(String::new(), |p| format!("user = \"riot:{p}\"\n"));
    write!(child.stdin.take().unwrap(), "{user}url = \"https://127.0.0.1:{port}{path}\"\n")?;
    Ok(serde_json::from_slice(&child.wait_with_output()?.stdout)?)
}

// ---------- League of Legends ----------

/// Follows a match through Riot's official Live Client Data API.
fn lol_watch(app: &App, tx: &mpsc::Sender<Event>) -> Result<()> {
    let active = || {
        let cfg = app.cfg.read().unwrap();
        cfg.enabled && cfg.lol_on && app.game.lock().unwrap().as_ref().is_some_and(|g| g.name == "League of Legends")
    };
    if !active() {
        return Ok(());
    }
    let get = |path: &str| riot_get(2999, &format!("/liveclientdata/{path}"), None);
    let me = get("activeplayername")?.as_str().context("spectating")?.to_string();
    let arcade = lol_arcade(get("gamestats")?["gameMode"].as_str().unwrap_or(""));
    let mut last = None;
    while active() {
        let events = lol_events(&mut last, &me, &get("eventdata")?);
        events.iter().for_each(|e| app.mark(e));
        let cfg = app.cfg.read().unwrap().clone();
        let wanted = events.into_iter().filter(|e| cfg.lol.contains(*e) && (cfg.arcade || !arcade));
        wanted.into_iter().try_for_each(|id| tx.send(Event { id, weapon: None }))?;
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

fn lol_arcade(mode: &str) -> bool {
    !["", "CLASSIC", "ARAM", "SWIFTPLAY"].contains(&mode)
}

/// `last` is the newest event already handled; None makes everything so far old news.
fn lol_events(last: &mut Option<u64>, me: &str, v: &Value) -> Vec<&'static str> {
    // "Name#TAG" in one place, "Name" in another
    let short = |s: &str| s.split('#').next().unwrap_or("").to_lowercase();
    let is_me = |v: &Value| v.as_str().is_some_and(|s| short(s) == short(me));
    let empty = vec![];
    let all = v["Events"].as_array().unwrap_or(&empty);
    let newest = all.iter().filter_map(|e| e["EventID"].as_u64()).max();
    let mut out = Vec::new();
    if let Some(seen) = *last {
        for e in all.iter().filter(|e| e["EventID"].as_u64().is_some_and(|id| id > seen)) {
            match e["EventName"].as_str() {
                Some("ChampionKill") if is_me(&e["KillerName"]) => out.push("kill"),
                Some("ChampionKill") if is_me(&e["VictimName"]) => out.push("death"),
                Some("Multikill") if is_me(&e["KillerName"]) => {
                    let n = e["KillStreak"].as_u64().unwrap_or(0) as usize;
                    out.extend(["double", "triple", "quad", "penta"].get(n.wrapping_sub(2)));
                }
                Some("GameEnd") if e["Result"] == "Win" => out.push("win"),
                _ => {}
            }
        }
    }
    *last = newest.or(*last).or(Some(0));
    out
}

// ---------- VALORANT modes ----------

/// The queue being played, from the Riot Client's local interface (on this PC, read only).
fn valorant_queue() -> Result<String> {
    let lock = std::env::var("LOCALAPPDATA")? + r"\Riot Games\Riot Client\Config\lockfile";
    let lock = std::fs::read_to_string(lock)?;
    let [_, _, port, password, ..] = lock.trim().split(':').collect::<Vec<_>>()[..] else { bail!("unknown lockfile") };
    let port: u16 = port.parse()?;
    let get = |path: &str| riot_get(port, path, Some(password));
    let me = get("/chat/v1/session")?["puuid"].as_str().context("not signed in")?.to_string();
    queue_of(&get("/chat/v4/presences")?, &me).context("no queue in presence")
}

/// The list holds friends too; the details are base64 JSON whose layout moves between patches.
fn queue_of(presences: &Value, me: &str) -> Option<String> {
    fn find(v: &Value) -> Option<&str> {
        match v {
            Value::Object(o) => o.get("queueId").and_then(Value::as_str).or_else(|| o.values().find_map(find)),
            _ => None,
        }
    }
    let mine = presences["presences"].as_array()?.iter().find(|p| p["puuid"] == me && p["product"] == "valorant")?;
    let private: Value = serde_json::from_slice(&base64(mine["private"].as_str()?)?).ok()?;
    find(&private).map(str::to_string)
}

fn base64(s: &str) -> Option<Vec<u8>> {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut out, mut bits, mut n) = (Vec::new(), 0u32, 0);
    for b in s.trim_end_matches('=').bytes() {
        bits = bits << 6 | ABC.iter().position(|a| *a == b)? as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// Arcade modes come and go, so the normal ones are listed. Custom games have no queue.
fn valorant_arcade(queue: &str) -> bool {
    !(["", "competitive", "unrated", "swiftplay", "newmap", "custom"].contains(&queue) || queue.starts_with("premier"))
}

/// Letters and digits only, with characters text recognition mixes up made equal.
fn normalize(s: &str) -> String {
    let fold = |c| match c {
        '1' | 'i' | '|' => 'l',
        '0' => 'o',
        '5' => 's',
        c => c,
    };
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == '|').map(fold).collect()
}

fn similar(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let cost = diagonal + (x != y) as usize;
            diagonal = row[j + 1];
            row[j + 1] = cost.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()] <= (a.len().max(b.len()) / 3).max(1)
}

struct Entry {
    other: String,
    kill: bool,
    seen: Instant,
    times: u32,
}

#[derive(Default)]
struct Feed {
    entries: Vec<Entry>,
    streak: u64,
    last_kill: Option<Instant>,
}

impl Feed {
    /// `me` must be normalized. Feed lines read "killer weapon victim".
    fn update(&mut self, lines: &[String], me: &str, now: Instant) -> Vec<&'static str> {
        self.entries.retain(|e| now - e.seen < Duration::from_secs(3));
        let mut out = Vec::new();
        for line in lines.iter().map(|l| normalize(l)) {
            let Some(at) = line.find(me) else { continue };
            let (left, right) = (&line[..at], &line[at + me.len()..]);
            let kill = right.len() > left.len();
            let other = if kill { right } else { left };
            if other.chars().count() < 2 {
                continue;
            }
            let entry = match self.entries.iter_mut().find(|e| e.kill == kill && similar(&e.other, other)) {
                Some(e) => e,
                None => {
                    self.entries.push(Entry { other: other.into(), kill, seen: now, times: 0 });
                    self.entries.last_mut().unwrap()
                }
            };
            entry.seen = now;
            entry.times += 1;
            // Two sightings, because a line sliding in can be misread once.
            if entry.times != 2 {
                continue;
            }
            if !kill {
                out.push("death");
                self.streak = 0;
                continue;
            }
            // shortcut: rounds are not visible here, so kills under 25 s apart count as one streak;
            // upgrade by reading the round timer.
            if self.last_kill.is_none_or(|t| now - t > Duration::from_secs(25)) {
                self.streak = 0;
            }
            self.last_kill = Some(now);
            self.streak += 1;
            out.push("kill");
            out.extend(multi(self.streak - 1, self.streak));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state(kills: u64, hs: u64, deaths: u64, weapon: &str) -> Value {
        json!({
            "provider": {"steamid": "1"},
            "map": {"phase": "live", "team_ct": {"score": 13}, "team_t": {"score": 4}},
            "player": {"steamid": "1", "team": "CT",
                "state": {"round_kills": kills, "round_killhs": hs},
                "match_stats": {"deaths": deaths, "mvps": 0},
                "weapons": {"weapon_0": {"type": weapon, "state": "active"}}}
        })
    }

    #[test]
    fn cs2_round() {
        let mut s = None;
        assert!(cs2_events(&mut s, &state(2, 0, 0, "Rifle")).is_empty(), "joining mid-round is not a double");
        assert_eq!(cs2_events(&mut s, &state(3, 1, 0, "Rifle")), ["kill", "triple", "headshot"]);
        assert!(cs2_events(&mut s, &state(3, 1, 0, "Rifle")).is_empty());
        let mut other = state(5, 0, 9, "Rifle");
        other["player"]["steamid"] = json!("2");
        assert!(cs2_events(&mut s, &other).is_empty(), "spectated player");
        assert_eq!(cs2_events(&mut s, &state(5, 1, 1, "Knife")), ["kill", "quad", "ace", "knife", "death"]);
        assert!(cs2_events(&mut s, &state(0, 0, 1, "Rifle")).is_empty(), "new round");
        assert_eq!(cs2_events(&mut s, &state(1, 0, 1, "Rifle")), ["kill"]);
        let mut over = state(1, 0, 1, "Rifle");
        over["map"]["phase"] = json!("gameover");
        assert_eq!(cs2_events(&mut s, &over), ["win"]);
    }

    #[test]
    fn titles_say_what_happened() {
        let mut s = None;
        let mut play = |kills, gun: &str| {
            let mut v = state(kills, 0, 0, "Rifle");
            v["player"]["weapons"]["weapon_0"]["name"] = json!(gun);
            cs2_events(&mut s, &v);
            s.as_ref().unwrap().weapon.clone()
        };
        play(0, "weapon_glock");
        assert_eq!(play(1, "weapon_ak47").unwrap(), "AK-47");
        assert_eq!(play(1, "weapon_deagle").unwrap(), "AK-47", "only switched");
        assert_eq!(play(2, "weapon_ak47").unwrap(), "AK-47");
        assert_eq!(play(3, "weapon_deagle"), None, "two guns");
        assert_eq!(play(4, "weapon_deagle"), None);
        play(0, "weapon_awp");
        let e = Event { id: "kill", weapon: play(1, "weapon_awp") };
        assert_eq!(title(&e, Some(&map_name("de_dust2"))), "Kill with AWP on Dust 2");
        assert_eq!(title(&Event { id: "win", ..e }, Some(&map_name("workshop/123/de_ancient_night"))), "Match Win on Ancient Night");
        assert_eq!(title(&Event { id: "ace", weapon: None }, None), "Ace");
    }

    #[test]
    fn lol_match() {
        let kill = |id, killer: &str, victim: &str| json!({"EventID": id, "EventName": "ChampionKill", "KillerName": killer, "VictimName": victim});
        let multi = |id, n| json!({"EventID": id, "EventName": "Multikill", "KillerName": "Me", "KillStreak": n});
        let mut last = None;
        let mut all = vec![json!({"EventID": 0, "EventName": "GameStart"}), kill(1, "Me", "Ahri")];
        let mut poll = |all: &Vec<Value>| lol_events(&mut last, "me#EUW", &json!({"Events": all}));
        assert!(poll(&all).is_empty(), "joined late");
        all.extend([kill(2, "Me", "Jinx"), multi(3, 2), kill(4, "Jinx", "Ahri")]);
        assert_eq!(poll(&all), ["kill", "double"]);
        assert!(poll(&all).is_empty());
        all.extend([multi(5, 5), kill(6, "Ahri", "Me"), json!({"EventID": 7, "EventName": "GameEnd", "Result": "Win"})]);
        assert_eq!(poll(&all), ["penta", "death", "win"]);
        assert!(lol_arcade("URF") && !lol_arcade("CLASSIC"));
    }

    #[test]
    fn arcade_modes() {
        assert!(cs2_arcade(&json!({"mode": "deathmatch", "phase": "live"})));
        assert!(cs2_arcade(&json!({"mode": "competitive", "phase": "warmup"})));
        assert!(!cs2_arcade(&json!({"mode": "competitive", "phase": "live"})));
        assert!(!cs2_arcade(&json!({"mode": "scrimcomp2v2", "phase": "live"})), "wingman");
        for q in ["deathmatch", "hurm", "ggteam", "spikerush"] {
            assert!(valorant_arcade(q));
        }
        for q in ["competitive", "unrated", "swiftplay", "premier-seasonmatch", ""] {
            assert!(!valorant_arcade(q));
        }
        // {"matchPresenceData":{"queueId":"hurm"}} next to a friend in another queue
        let p = json!({"presences": [
            {"puuid": "friend", "product": "valorant", "private": "eyJxdWV1ZUlkIjoiY29tcGV0aXRpdmUifQ=="},
            {"puuid": "me", "product": "league_of_legends", "private": ""},
            {"puuid": "me", "product": "valorant", "private": "eyJtYXRjaFByZXNlbmNlRGF0YSI6eyJxdWV1ZUlkIjoiaHVybSJ9fQ=="}]});
        assert_eq!(queue_of(&p, "me").unwrap(), "hurm");
        assert_eq!(queue_of(&p, "friend").unwrap(), "competitive");
        assert_eq!(queue_of(&p, "nobody"), None);
    }

    #[test]
    fn cs2_config_install() {
        let steam = std::env::temp_dir().join(format!("clips-steam-{}", std::process::id()));
        let cfg = steam.join("steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        assert!(install_cs2(&steam).unwrap());
        assert!(!install_cs2(&steam).unwrap(), "second run changes nothing");
        assert!(cfg.join("gamestate_integration_clips.cfg").exists());
        std::fs::remove_dir_all(steam).unwrap();
    }

    #[test]
    fn valorant_feed() {
        let me = normalize("Pro I0");
        let mut f = Feed::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(f.update(&lines(&["Pro lO Enemy One"]), &me, at(0)).is_empty());
        assert_eq!(f.update(&lines(&["Pro I0 — Enemy 0ne"]), &me, at(500)), ["kill"]);
        assert!(f.update(&lines(&["Pro I0 Enemv One", "Mate Jett"]), &me, at(1000)).is_empty());
        let two = lines(&["Pro I0 Enemy One", "Pro I0 Sova Main"]);
        assert!(f.update(&two, &me, at(1500)).is_empty());
        assert_eq!(f.update(&two, &me, at(2000)), ["kill", "double"]);
        let dead = lines(&["Sova Main Pro I0"]);
        f.update(&dead, &me, at(2500));
        assert_eq!(f.update(&dead, &me, at(3000)), ["death"]);
        let late = lines(&["Pro I0 Reyna"]);
        f.update(&late, &me, at(60_000));
        assert_eq!(f.update(&late, &me, at(60_500)), ["kill"], "streak is over");
    }

    #[test]
    fn reads_a_real_post() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 7\r\n\r\n{\"a\":1}").unwrap();
            let mut r = String::new();
            s.read_to_string(&mut r).unwrap();
            r
        });
        assert_eq!(read_post(l.accept().unwrap().0).unwrap()["a"], 1);
        assert!(t.join().unwrap().starts_with("HTTP/1.1 200"));
    }
}
