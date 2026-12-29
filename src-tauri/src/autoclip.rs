//! Turns game events into clips. CS2 reports them itself (Game State Integration);
//! VALORANT has no such API, so its kill feed is read off the screen. Neither touches the game.
use crate::{
    App,
    config::Config,
    killfeed::{self, Row},
    library,
    matches::{self, Recap},
    recorder, sys,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// How far back a clip reaches for the first kill of a multi-kill. The buffer has to hold it.
pub const STREAK_SECONDS: u32 = 60;
const STREAK: Duration = Duration::from_secs(STREAK_SECONDS as u64);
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
                let _ = valorant_watch(&app, &tx); // only fails when Clips closes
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
    /// When it began: for a triple kill, the first of the three.
    first: Instant,
}

/// The last kills, to find where a multi-kill began, also when single kills are not clipped.
#[derive(Default)]
struct Kills(Vec<Instant>);

impl Kills {
    /// Says when something that just happened at `at` began. A clip reaches back `STREAK`, so a multi-kill is named
    /// after the kills it can show: two that are further apart are no double kill. An ace stays one.
    fn named(&mut self, id: &'static str, at: Instant) -> Option<(&'static str, Instant)> {
        if id == "kill" {
            self.0.push(at);
        }
        let n = if id == "penta" { 5 } else { MULTI.iter().position(|m| *m == id).map_or(1, |i| i + 2) };
        if n == 1 {
            return Some((id, at));
        }
        self.0.drain(..self.0.len().saturating_sub(5));
        let shown: Vec<_> = self.0[self.0.len().saturating_sub(n)..].iter().copied().filter(|k| at.saturating_duration_since(*k) <= STREAK).collect();
        let id = if n == 5 { id } else { MULTI.get(shown.len().checked_sub(2)?)? };
        Some((id, shown.first().copied().unwrap_or(at)))
    }
}

struct Pending {
    first: Instant,
    due: Instant,
    best: Event,
}

impl Pending {
    /// Another event joins the clip. It ends `after` the last one, but never outgrows the buffer.
    fn add(old: Option<Pending>, e: Event, now: Instant, after: Duration) -> Pending {
        let Some(p) = old else { return Pending { first: e.first, due: now + after, best: e } };
        let first = p.first.min(e.first);
        let due = if now.saturating_duration_since(first) > STREAK { p.due } else { now + after };
        Pending { first, due, best: if rank(p.best.id) >= rank(e.id) { p.best } else { e } }
    }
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
    let mut last: Option<(Instant, PathBuf)> = None;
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
            Ok(e) => pending = Some(Pending::add(pending.take(), e, Instant::now(), after)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let p = pending.take().unwrap();
                let seconds = p.first.elapsed().as_secs_f32() + before;
                let whole = app.ring.lock().unwrap().seconds() >= seconds;
                let saved = recorder::save_clip(&app, seconds, &title(&p.best, app.current_map().as_deref()));
                if let Ok(path) = &saved {
                    // The triple kill shows all of the double kill saved moments ago: keep one.
                    if let Some((_, old)) = last.take().filter(|(first, _)| whole && *first >= p.first) {
                        library::replaced(&app, &old);
                    }
                    last = Some((p.first, path.clone()));
                }
                app.emit_saved(&saved, true); // the window looks at the folder again now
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
    let mut kills = Kills::default();
    let mut end = Cs2End::default();
    for stream in listener.incoming().flatten() {
        let Ok(state) = read_post(stream) else { continue };
        let now = Instant::now();
        let events = cs2_events(&mut last, &state, now);
        *app.map.lock().unwrap() = (CS2, state["map"]["name"].as_str().map(map_name));
        let normal = app.cfg.read().unwrap().arcade || !cs2_arcade(&state["map"]);
        if let Some(recap) = end.see(&state).filter(|_| normal) {
            matches::add(app, recap);
        }
        let events: Vec<_> = events.into_iter().filter_map(|id| kills.named(id, now)).collect();
        events.iter().for_each(|e| app.mark(e.0, now));
        let weapon = last.as_ref().and_then(|s| s.weapon.clone());
        let cfg = app.cfg.read().unwrap();
        if cfg.enabled && cfg.cs2_on && normal && cfg.reach(Some(CS2)) > 0 {
            for (id, first) in events {
                if cfg.cs2.contains(id) {
                    tx.send(Event { id, weapon: weapon.clone(), first })?;
                }
            }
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

/// Modes without rounds, or not yet: you are back seconds after a death.
/// Training maps say they are a normal round, one that never ends: more kills than a team has players give it away.
fn cs2_respawns(map: &Value, round_kills: u64) -> bool {
    let is = |m: &str| map["mode"] == m;
    let workshop = map["name"].as_str().is_some_and(|n| n.starts_with("workshop/")) && !is("competitive") && !is("scrimcomp2v2");
    map["phase"] == "warmup" || is("deathmatch") || is("gungameprogressive") || workshop || round_kills > 5
}

const CS2: &str = "Counter-Strike 2";

/// Waits for the end of a match.
#[derive(Default)]
struct Cs2End {
    /// Your kills, deaths and assists, and if you are CT. While dead, CS2 tells those of whoever you watch.
    mine: Option<([u64; 3], bool)>,
    told: bool,
}

impl Cs2End {
    fn see(&mut self, v: &Value) -> Option<Recap> {
        let (me, map) = (&v["player"], &v["map"]);
        if map["phase"].is_null() {
            *self = Default::default(); // the menu
        }
        if !me["steamid"].is_null() && me["steamid"] == v["provider"]["steamid"] && me["match_stats"].is_object() {
            self.mine = Some((["kills", "deaths", "assists"].map(|k| me["match_stats"][k].as_u64().unwrap_or(0)), me["team"] == "CT"));
        }
        let over = map["phase"] == "gameover";
        if std::mem::replace(&mut self.told, over) || !over {
            return None;
        }
        let (kda, ct) = self.mine?;
        let score = |t: &str| map[t]["score"].as_u64().unwrap_or(0);
        let (ours, theirs) = if ct { ("team_ct", "team_t") } else { ("team_t", "team_ct") };
        Some(Recap::rounds(CS2, map["name"].as_str().map(map_name), (score(ours), score(theirs)), Some(kda)))
    }
}

#[derive(Clone, Default)]
pub struct Cs2 {
    /// What names the clip: of the round, or of the streak where you respawn.
    kills: u64,
    /// As CS2 counts them.
    round_kills: u64,
    /// Of the whole match.
    all_kills: u64,
    /// Streaks where you respawn.
    streak: Round,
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

pub fn capital(w: &str) -> String {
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

pub fn cs2_events(last: &mut Option<Cs2>, v: &Value, at: Instant) -> Vec<&'static str> {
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
    let mut now = Cs2 {
        kills: n("/state/round_kills"),
        round_kills: n("/state/round_kills"),
        all_kills: n("/match_stats/kills"),
        streak: last.as_ref().map_or_else(Default::default, |s| s.streak.clone()),
        headshots: n("/state/round_killhs"),
        deaths: n("/match_stats/deaths"),
        mvps: n("/match_stats/mvps"),
        over: v["map"]["phase"] == "gameover",
        weapon: me["weapons"].as_object().and_then(|w| w.values().find_map(weapon_name)),
    };
    let Some(old) = last.clone() else {
        *last = Some(now);
        return vec![];
    };
    // The counters start over every round.
    let (round_kills, headshots) = if now.round_kills < old.round_kills { (0, 0) } else { (old.round_kills, old.headshots) };
    let mut kills = round_kills;
    let mut out = Vec::new();
    if cs2_respawns(&v["map"], now.round_kills) {
        // No rounds: they would count up forever. The scoreboard may leave out bots and warmup, so either number will do.
        let new = now.all_kills.saturating_sub(old.all_kills).max(now.round_kills - round_kills);
        out.extend((0..new).flat_map(|_| now.streak.event(true, None, true, at)));
        now.kills = now.streak.kills;
        kills = now.kills.saturating_sub(new);
    } else {
        out.extend((kills..now.kills).map(|_| "kill"));
        out.extend(multi(kills, now.kills));
    }
    *last = Some(now.clone());
    // Name a gun only if it got every kill so far; switching guns between kills must not count.
    if let Some(s) = last
        && kills > 0
        && (now.kills == kills || old.weapon != now.weapon)
    {
        s.weapon = if now.kills == kills { old.weapon.clone() } else { None };
    }
    if now.kills > kills {
        if now.headshots > headshots {
            out.push("headshot");
        }
        let knife = |w: &Value| w["state"] == "active" && w["type"] == "Knife";
        if me["weapons"].as_object().is_some_and(|w| w.values().any(knife)) {
            out.push("knife");
        }
    }
    if now.deaths > old.deaths {
        if let Some(s) = last {
            s.streak.event(false, None, true, at);
        }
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

const VALORANT: &str = "VALORANT";

pub fn valorant_on(app: &App) -> bool {
    let cfg = app.cfg.read().unwrap();
    let playing = app.game.lock().unwrap().as_ref().is_some_and(|g| g.name == VALORANT);
    cfg.enabled && cfg.valorant_on && playing
}

fn valorant_watch(app: &Arc<App>, tx: &mpsc::Sender<Event>) -> Result<()> {
    if !valorant_on(app) {
        return Ok(());
    }
    let game = app.game.lock().unwrap().clone();
    let mut feed = Feed::default();
    let mut round = Round::default();
    let mut kills = Kills::default();
    let scores = Arc::new(Mutex::new(Scores::default()));
    // Ends with this function, which drops `_stop`.
    let (_stop, stopped) = mpsc::channel::<()>();
    let (seen, shared) = (scores.clone(), app.clone());
    thread::spawn(move || {
        let mut playing = None;
        while stopped.recv_timeout(Duration::from_secs(10)) == Err(mpsc::RecvTimeoutError::Timeout) {
            let now = valorant_match().ok();
            seen.lock().unwrap().see(now.as_ref().and_then(|m| m.score), Instant::now());
            let Some(now) = now else { continue };
            *shared.map.lock().unwrap() = (VALORANT, now.map.clone().filter(|_| !now.menus));
            if let Some(recap) = valorant_end(&mut playing, now, &shared.cfg.read().unwrap()) {
                matches::add(&shared, recap);
            }
        }
    });
    while valorant_on(app) {
        // The recorder sends four pictures a second.
        let (feed_lock, news) = &app.feed;
        let Some(frame) = news.wait_timeout_while(feed_lock.lock().unwrap(), Duration::from_secs(1), |f| f.is_none()).unwrap().0.take() else { continue };
        // Behind another window this would read a stream or a video, not the game.
        if !game.as_ref().is_some_and(sys::in_front) {
            continue;
        }
        round.look(killfeed::watching(&frame.rgb, frame.width));
        for (kill, at) in feed.update(&killfeed::own_rows(&frame.rgb, frame.width), Instant::now()) {
            // No answer means clip: better one too many.
            let live = valorant_match().unwrap_or_default();
            let cfg = app.cfg.read().unwrap().clone();
            if live.menus {
                continue;
            }
            if live.map.is_some() {
                *app.map.lock().unwrap() = (VALORANT, live.map);
            }
            let changed = scores.lock().unwrap().see(live.score, Instant::now());
            let events: Vec<_> = round.event(kill, changed, live.respawns, at).into_iter().filter_map(|id| kills.named(id, at)).collect();
            events.iter().for_each(|e| app.mark(e.0, at));
            if cfg.valorant_in(live.mode) {
                for (id, first) in events {
                    if cfg.valorant.contains(id) {
                        tx.send(Event { id, weapon: None, first })?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Asks a Riot program on this PC.
fn riot_get(port: u16, path: &str, password: Option<&str>) -> Result<Value> {
    let login = password.map_or(String::new(), |p| format!("Authorization: Basic {}\r\n", to_base64(&format!("riot:{p}"))));
    Ok(serde_json::from_slice(&sys::local_get(port, path, &login)?)?)
}

// ---------- League of Legends ----------

const LOL: &str = "League of Legends";

/// Follows a match through Riot's official Live Client Data API.
fn lol_watch(app: &App, tx: &mpsc::Sender<Event>) -> Result<()> {
    let active = || {
        let cfg = app.cfg.read().unwrap();
        cfg.enabled && cfg.lol_on && app.game.lock().unwrap().as_ref().is_some_and(|g| g.name == LOL)
    };
    if !active() {
        return Ok(());
    }
    let get = |path: &str| riot_get(2999, &format!("/liveclientdata/{path}"), None);
    let me = get("activeplayername")?.as_str().context("spectating")?.to_string();
    let arcade = lol_arcade(get("gamestats")?["gameMode"].as_str().unwrap_or(""));
    let mut last = None;
    let mut kills = Kills::default();
    while active() {
        let (state, before) = (get("eventdata")?, last);
        let events = lol_events(&mut last, &me, &state);
        if let Some(recap) = lol_end(before, &me, &state).filter(|_| !arcade || app.cfg.read().unwrap().arcade) {
            matches::add(app, recap);
        }
        let (now, cfg) = (Instant::now(), app.cfg.read().unwrap().clone());
        for (id, first) in events.into_iter().filter_map(|id| kills.named(id, now)) {
            app.mark(id, now);
            if cfg.lol.contains(id) && (cfg.arcade || !arcade) {
                tx.send(Event { id, weapon: None, first })?;
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

fn lol_arcade(mode: &str) -> bool {
    !["", "CLASSIC", "ARAM", "SWIFTPLAY"].contains(&mode)
}

/// "Name#TAG" in one place, "Name" in another
fn lol_same(me: &str, v: &Value) -> bool {
    let short = |s: &str| s.split('#').next().unwrap_or("").to_lowercase();
    v.as_str().is_some_and(|s| short(s) == short(me))
}

/// `last`: as below, from before this answer.
fn lol_end(last: Option<u64>, me: &str, v: &Value) -> Option<Recap> {
    let all = v["Events"].as_array()?;
    let end = all.iter().find(|e| e["EventName"] == "GameEnd" && e["EventID"].as_u64() > last && last.is_some())?;
    let count = |test: &dyn Fn(&Value) -> bool| all.iter().filter(|e| e["EventName"] == "ChampionKill" && test(e)).count() as u64;
    let kda = [
        count(&|e| lol_same(me, &e["KillerName"])),
        count(&|e| lol_same(me, &e["VictimName"])),
        count(&|e| e["Assisters"].as_array().is_some_and(|a| a.iter().any(|n| lol_same(me, n)))),
    ];
    Some(Recap { game: LOL.into(), won: Some(end["Result"] == "Win"), kda: Some(kda), ..Default::default() })
}

/// `last` is the newest event already handled; None makes everything so far old news.
fn lol_events(last: &mut Option<u64>, me: &str, v: &Value) -> Vec<&'static str> {
    let is_me = |v: &Value| lol_same(me, v);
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

/// What the Riot Client knows about the match.
#[derive(Default, Debug, PartialEq)]
struct Match {
    /// As in `Config::valorant_modes`, empty when unknown or a custom game.
    mode: &'static str,
    /// No rounds: you are back seconds after a death.
    respawns: bool,
    menus: bool,
    /// Rounds won by each team, so it changes exactly once a round.
    score: Option<(u64, u64)>,
    map: Option<String>,
}

/// Back in the menus after a match: how it went. `playing` is the match, as last seen.
fn valorant_end(playing: &mut Option<Match>, now: Match, cfg: &Config) -> Option<Recap> {
    if !now.menus {
        *playing = Some(now);
        return None;
    }
    let m = playing.take().filter(|m| cfg.valorant_in(m.mode))?;
    m.score.filter(|s| *s != (0, 0)).map(|s| Recap::rounds(VALORANT, m.map, s, None))
}

/// "/Game/Maps/Juliett/Juliett" is Sunset. New maps are left out until they are added here.
fn valorant_map(path: &str) -> Option<String> {
    const MAPS: [(&str, &str); 12] = [
        ("Ascent", "Ascent"),
        ("Bonsai", "Split"),
        ("Canyon", "Fracture"),
        ("Duality", "Bind"),
        ("Foxtrot", "Breeze"),
        ("Infinity", "Abyss"),
        ("Jam", "Lotus"),
        ("Juliett", "Sunset"),
        ("Pitt", "Pearl"),
        ("Port", "Icebox"),
        ("Rook", "Corrode"),
        ("Triad", "Haven"),
    ];
    let id = path.rsplit('/').next()?;
    MAPS.iter().find(|m| m.0 == id).map(|m| m.1.into())
}

/// From the Riot Client's local interface (on this PC, read only).
fn valorant_match() -> Result<Match> {
    let lock = std::env::var("LOCALAPPDATA")? + r"\Riot Games\Riot Client\Config\lockfile";
    let lock = std::fs::read_to_string(lock)?;
    let [_, _, port, password, ..] = lock.trim().split(':').collect::<Vec<_>>()[..] else { bail!("unknown lockfile") };
    let port: u16 = port.parse()?;
    let get = |path: &str| riot_get(port, path, Some(password));
    // Who is signed in stays the same for hours. Asked again when that account is in no match.
    static ME: Mutex<Option<(String, String)>> = Mutex::new(None);
    let known = ME.lock().unwrap().take().filter(|m| m.0 == lock);
    let me = match known {
        Some(m) => m.1,
        None => get("/chat/v1/session")?["puuid"].as_str().context("not signed in")?.to_string(),
    };
    let found = match_of(&get("/chat/v4/presences")?, &me).context("no match in presence")?;
    *ME.lock().unwrap() = Some((lock, me));
    Ok(found)
}

/// The list holds friends too; the details are base64 JSON whose layout moves between patches.
fn match_of(presences: &Value, me: &str) -> Option<Match> {
    fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        let o = v.as_object()?;
        o.get(key).or_else(|| o.values().find_map(|v| find(v, key)))
    }
    let mine = presences["presences"].as_array()?.iter().find(|p| p["puuid"] == me && p["product"] == "valorant")?;
    let private: Value = serde_json::from_slice(&base64(mine["private"].as_str()?)?).ok()?;
    let text = |key| find(&private, key).and_then(Value::as_str).unwrap_or("");
    let score = |key| find(&private, key).and_then(Value::as_u64);
    Some(Match {
        mode: if text("provisioningFlow") == "ShootingRange" { "other" } else { valorant_mode(text("queueId")) },
        respawns: ["deathmatch", "hurm", "ggteam", "snowball"].contains(&text("queueId")), // the last two: Escalation, Snowball Fight
        menus: text("sessionLoopState") == "MENUS",
        score: score("partyOwnerMatchScoreAllyTeam").zip(score("partyOwnerMatchScoreEnemyTeam")),
        map: valorant_map(text("matchMap")),
    })
}

const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn to_base64(s: &str) -> String {
    let four = |c: &[u8]| {
        let bits = (0..3).fold(0, |n, i| n << 8 | *c.get(i).unwrap_or(&0) as usize);
        let used = c.len();
        (0..4).map(move |i| if i <= used { ABC[bits >> (18 - 6 * i) & 63] as char } else { '=' })
    };
    s.as_bytes().chunks(3).flat_map(four).collect()
}

fn base64(s: &str) -> Option<Vec<u8>> {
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

/// Arcade modes come and go, so what is not listed is "other". Custom games have no queue.
fn valorant_mode(queue: &str) -> &'static str {
    match queue {
        "" | "custom" => "",
        "unrated" | "newmap" => "unrated",
        "swiftplay" => "swiftplay",
        "spikerush" => "spikerush",
        "deathmatch" => "deathmatch",
        "hurm" => "hurm", // Team Deathmatch
        q if q == "competitive" || q.starts_with("premier") => "competitive",
        _ => "other",
    }
}

/// Where you respawn, kills further apart than this are no streak.
const RESPAWN_GAP: Duration = Duration::from_secs(10);

/// Buying alone takes 30 s, so events closer together than this are from one round.
const SAME_ROUND: Duration = Duration::from_secs(35);
/// Without a score: rounds rarely have the next kill this late, new ones rarely this early.
const ROUND_GAP: Duration = Duration::from_secs(45);
/// Longest a round can last, with the spike planted at the last second.
const ROUND_MAX: Duration = Duration::from_secs(150);

/// When the score of the match last changed, which is when a round ended.
#[derive(Default)]
struct Scores {
    score: Option<(u64, u64)>,
    changed: Option<Instant>,
}

impl Scores {
    /// None until it changed once: the Riot Client may not be telling it at all.
    fn see(&mut self, score: Option<(u64, u64)>, now: Instant) -> Option<Instant> {
        if score.is_some() && self.score.replace(score.unwrap()).is_some_and(|old| Some(old) != score) {
            self.changed = Some(now);
        }
        self.changed
    }
}

/// Counts the kills of one round.
#[derive(Clone, Default)]
struct Round {
    kills: u64,
    dead: bool,
    /// The view of a teammate can be recognized here. Then its absence means something.
    known: bool,
    /// For how many pictures no such view was shown, counted from the death.
    gone: u32,
    /// Its first event and its last.
    began: Option<Instant>,
    last: Option<Instant>,
}

impl Round {
    fn look(&mut self, watching: bool) {
        self.known |= watching;
        self.gone = if watching { 0 } else { self.gone + 1 };
    }

    /// `changed`: when the score last did. `respawns`: there are no rounds, so a streak ends with a death, a pause or an ace.
    fn event(&mut self, kill: bool, changed: Option<Instant>, respawns: bool, now: Instant) -> Vec<&'static str> {
        let fresh = self.last.is_none_or(|last| {
            let gap = now - last;
            if respawns {
                return gap > RESPAWN_GAP || self.dead || self.kills >= 5;
            }
            // The kill that ends a round may be seen after its score, so scores themselves cannot be compared.
            let over = changed.map_or(gap > ROUND_GAP, |c| Some(c) >= self.began);
            gap > ROUND_MAX || gap > SAME_ROUND && over
        });
        if fresh {
            *self = Round { began: Some(now), known: self.known, gone: self.gone, ..Default::default() };
        }
        self.last = Some(now);
        if !kill {
            (self.dead, self.gone) = (true, if respawns { self.gone } else { 0 });
            return vec!["death"];
        }
        // The feed may belong to the teammate being watched, also when the death went unseen or was taken for last round's.
        // None shown for 3 s: revived, or never away (Clove).
        // shortcut: until the first teammate was ever shown it could also be unreadable, so those kills are left out.
        if if self.known { self.gone < if respawns { 1 } else { 12 } } else { self.dead } {
            return vec![];
        }
        self.kills += 1;
        ["kill"].into_iter().chain(multi(self.kills - 1, self.kills)).collect()
    }
}

struct Entry {
    row: Row,
    first: Instant,
    seen: Instant,
    times: u32,
    back: bool,
}

/// Turns rows that stay on screen for seconds into kills (true) and deaths (false) that happen once,
/// with the time they showed up.
#[derive(Default)]
struct Feed(Vec<Entry>);

impl Feed {
    fn update(&mut self, rows: &[Row], now: Instant) -> Vec<(bool, Instant)> {
        // A flash or an open menu can hide a row for most of its life.
        // But scenery that looked like a row now and then must not add up to one.
        self.0.retain(|e| now - e.seen < Duration::from_secs(1) || e.times >= 3 && (now - e.seen < Duration::from_secs(2) || now - e.first < Duration::from_secs(6)));
        let mut out = Vec::new();
        let mut rows = rows.to_vec();
        // Rows that are surely old ones first: a new row must not take the entry of one that is still there.
        for sure in [true, false] {
            rows.retain(|row| {
                // Scenery showing through can shift the measured split of a row that stays put.
                let stays = |e: &Entry| e.seen != now && e.row.kill == row.kill && e.row.top.abs_diff(row.top) <= 2 && now - e.seen < Duration::from_millis(600);
                // Rows stay longer than this. A new one comes in below them, so without one there this is still the old one,
                // moved up and measured differently at the same time.
                let moved = |e: &Entry| e.seen != now && e.row.kill == row.kill && row.top <= e.row.top + 4 && (now - e.first < Duration::from_secs(5) || row.top + 4 < e.row.top && now - e.seen < Duration::from_millis(600));
                let known = if sure {
                    // Each entry stands for one row: two victims with names of equal width are two kills. The older one leaves first.
                    // Rows only ever move up, but may be measured some pixels too low.
                    let same = |e: &Entry| e.seen != now && e.row.kill == row.kill && e.row.split.abs_diff(row.split) <= 3 && row.top <= e.row.top + 8;
                    let Some((i, _)) = self.0.iter().enumerate().filter(|(_, e)| same(e)).min_by_key(|(_, e)| (!stays(e), now - e.seen, e.row.top)) else {
                        return true;
                    };
                    Some(i)
                } else {
                    self.0.iter().position(stays).or_else(|| self.0.iter().position(moved))
                };
                let entry = match known {
                    Some(i) => &mut self.0[i],
                    None => {
                        self.0.push(Entry { row: *row, first: now, seen: now, times: 0, back: false });
                        self.0.last_mut().unwrap()
                    }
                };
                entry.row = *row;
                entry.seen = now;
                entry.times += 1;
                entry.back |= row.back;
                // Three sightings: not a row sliding in, not scenery passing by.
                if entry.times == 3 && !entry.back {
                    out.push((row.kill, entry.first));
                }
                false
            });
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
        assert!(cs2_events(&mut s, &state(2, 0, 0, "Rifle"), Instant::now()).is_empty(), "joining mid-round is not a double");
        assert_eq!(cs2_events(&mut s, &state(3, 1, 0, "Rifle"), Instant::now()), ["kill", "triple", "headshot"]);
        assert!(cs2_events(&mut s, &state(3, 1, 0, "Rifle"), Instant::now()).is_empty());
        let mut other = state(5, 0, 9, "Rifle");
        other["player"]["steamid"] = json!("2");
        assert!(cs2_events(&mut s, &other, Instant::now()).is_empty(), "spectated player");
        assert_eq!(cs2_events(&mut s, &state(5, 1, 1, "Knife"), Instant::now()), ["kill", "kill", "quad", "ace", "knife", "death"]);
        assert!(cs2_events(&mut s, &state(0, 0, 1, "Rifle"), Instant::now()).is_empty(), "new round");
        assert_eq!(cs2_events(&mut s, &state(1, 0, 1, "Rifle"), Instant::now()), ["kill"]);
        let mut over = state(1, 0, 1, "Rifle");
        over["map"]["phase"] = json!("gameover");
        assert_eq!(cs2_events(&mut s, &over, Instant::now()), ["win"]);
    }

    #[test]
    fn cs2_deathmatch() {
        let t = Instant::now();
        let mut s = None;
        let mut see = |all: u64, deaths, secs| {
            // One endless round: its counter never starts over.
            let mut v = state(all, 0, deaths, "Rifle");
            v["map"]["mode"] = json!("deathmatch");
            v["player"]["match_stats"]["kills"] = json!(all);
            v["player"]["weapons"]["weapon_0"]["name"] = json!("weapon_ak47");
            let events = cs2_events(&mut s, &v, t + Duration::from_secs(secs));
            (events, s.as_ref().unwrap().weapon.is_some())
        };
        assert!(see(7, 3, 0).0.is_empty(), "joined");
        assert_eq!(see(8, 3, 1).0, ["kill"]);
        assert_eq!(see(9, 3, 4), (vec!["kill", "double"], true));
        assert!(see(9, 3, 5).0.is_empty());
        assert_eq!(see(9, 4, 6).0, ["death"]);
        assert_eq!(see(10, 4, 9).0, ["kill"], "a death ends the streak");
        assert_eq!(see(12, 4, 12).0, ["kill", "double", "kill", "triple"]);
        assert_eq!(see(13, 4, 40), (vec!["kill"], true), "a pause");
        assert_eq!([(14, 43), (15, 46), (16, 49), (17, 52), (18, 55)].map(|(k, s)| *see(k, 4, s).0.last().unwrap()), ["double", "triple", "quad", "ace", "kill"]);
    }

    /// Shooting bots: only the counter of the round moves, and that round never ends.
    #[test]
    fn cs2_training_maps() {
        for (name, phase, first) in [("workshop/3070244931/aim_botz", "live", 0), ("aim_botz", "warmup", 0), ("aim_botz", "live", 20u64)] {
            let t = Instant::now();
            let mut s = None;
            let mut see = |kills: u64, secs| {
                let mut v = state(kills, 0, 0, "Rifle");
                (v["map"]["name"], v["map"]["mode"], v["map"]["phase"]) = (json!(name), json!("casual"), json!(phase));
                v["player"]["match_stats"]["kills"] = json!(0);
                cs2_events(&mut s, &v, t + Duration::from_secs(secs)).last().copied()
            };
            assert_eq!(see(first, 0), None);
            let seen = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6), (7, 7), (8, 30)].map(|(k, s)| see(first + k, s).unwrap());
            assert_eq!(seen, ["kill", "double", "triple", "quad", "ace", "kill", "double", "kill"], "{name} {phase}");
            assert_eq!(see(0, 31), None, "started over");
        }
        let map = json!({"name": "workshop/1/de_new", "mode": "competitive", "phase": "live"});
        assert!(!cs2_respawns(&map, 3), "a real match on a workshop map");
    }

    #[test]
    fn titles_say_what_happened() {
        let mut s = None;
        let mut play = |kills, gun: &str| {
            let mut v = state(kills, 0, 0, "Rifle");
            v["player"]["weapons"]["weapon_0"]["name"] = json!(gun);
            cs2_events(&mut s, &v, Instant::now());
            s.as_ref().unwrap().weapon.clone()
        };
        play(0, "weapon_glock");
        assert_eq!(play(1, "weapon_ak47").unwrap(), "AK-47");
        assert_eq!(play(1, "weapon_deagle").unwrap(), "AK-47", "only switched");
        assert_eq!(play(2, "weapon_ak47").unwrap(), "AK-47");
        assert_eq!(play(3, "weapon_deagle"), None, "two guns");
        assert_eq!(play(4, "weapon_deagle"), None);
        play(0, "weapon_awp");
        let e = Event { id: "kill", weapon: play(1, "weapon_awp"), first: Instant::now() };
        assert_eq!(title(&e, Some(&map_name("de_dust2"))), "Kill with AWP on Dust 2");
        assert_eq!(title(&Event { id: "win", ..e }, Some(&map_name("workshop/123/de_ancient_night"))), "Match Win on Ancient Night");
        assert_eq!(title(&Event { id: "ace", weapon: None, first: Instant::now() }, None), "Ace");
    }

    /// Only multi-kills are clipped, yet the clip has to show the first kill.
    #[test]
    fn clips_reach_the_first_kill() {
        let t = Instant::now() + Duration::from_secs(100);
        let at = |s| t + Duration::from_secs(s);
        let after = Duration::from_secs(4);
        let mut kills = Kills::default();
        kills.named("kill", t - Duration::from_secs(90)); // last round
        kills.named("kill", at(0));
        kills.named("kill", at(20));
        let double = Event { id: "double", weapon: None, first: kills.named("double", at(20)).unwrap().1 };
        assert_eq!(double.first, at(0));
        // The clip of the double is long saved when the third kill comes.
        kills.named("kill", at(45));
        let triple = Event { id: "triple", weapon: None, first: kills.named("triple", at(45)).unwrap().1 };
        let p = Pending::add(None, triple, at(45), after);
        assert_eq!((p.first, p.due), (at(0), at(49)));
        kills.named("kill", at(48));
        let quad = Event { id: "quad", weapon: None, first: kills.named("quad", at(48)).unwrap().1 };
        let p = Pending::add(Some(p), quad, at(48), after);
        assert_eq!((p.first, p.due, p.best.id), (at(0), at(52), "quad"));
        let late = Event { id: "death", weapon: None, first: at(61) };
        assert_eq!(Pending::add(Some(p), late, at(61), after).due, at(52), "more would push the first kill out of the buffer");
        // Two kills in one report, nothing known from before.
        let mut kills = Kills::default();
        assert_eq!(["kill", "kill", "double"].map(|id| kills.named(id, at(5)).unwrap().1), [at(5); 3]);
        // The first kill is out of reach: from the second on, and named after what is left.
        let mut kills = Kills::default();
        for s in [0, 30, 80] { kills.named("kill", at(s)); }
        assert_eq!(kills.named("triple", at(80)), Some(("double", at(30))));
        kills.named("kill", at(150));
        assert_eq!(kills.named("quad", at(150)), None, "one kill in reach");
        kills.named("kill", at(155));
        assert_eq!(kills.named("ace", at(155)), Some(("ace", at(150))));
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
        all.push(json!({"EventID": 1, "EventName": "ChampionKill", "KillerName": "Jinx", "VictimName": "Ahri", "Assisters": ["Lux", "Me"]}));
        let v = json!({"Events": all});
        assert_eq!(lol_end(Some(6), "me#EUW", &v), Some(Recap { game: LOL.into(), won: Some(true), kda: Some([2, 1, 1]), ..Default::default() }));
        assert_eq!((lol_end(None, "me#EUW", &v), lol_end(Some(7), "me#EUW", &v)), (None, None), "old news");
    }

    #[test]
    fn arcade_modes() {
        assert!(cs2_arcade(&json!({"mode": "deathmatch", "phase": "live"})));
        assert!(cs2_arcade(&json!({"mode": "competitive", "phase": "warmup"})));
        assert!(!cs2_arcade(&json!({"mode": "competitive", "phase": "live"})));
        assert!(!cs2_arcade(&json!({"mode": "scrimcomp2v2", "phase": "live"})), "wingman");
        let modes = ["deathmatch", "hurm", "ggteam", "spikerush", "swiftplay", "premier-seasonmatch", ""].map(valorant_mode);
        assert_eq!(modes, ["deathmatch", "hurm", "other", "spikerush", "swiftplay", "competitive", ""]);
        // {"matchPresenceData":{"queueId":"hurm"}} next to a friend in another queue
        let p = json!({"presences": [
            {"puuid": "friend", "product": "valorant", "private": "eyJxdWV1ZUlkIjoiY29tcGV0aXRpdmUifQ=="},
            {"puuid": "me", "product": "league_of_legends", "private": ""},
            {"puuid": "me", "product": "valorant", "private": "eyJtYXRjaFByZXNlbmNlRGF0YSI6eyJxdWV1ZUlkIjoiaHVybSJ9fQ=="}]});
        assert_eq!(match_of(&p, "me").unwrap(), Match { mode: "hurm", respawns: true, ..Default::default() });
        assert_eq!(match_of(&p, "friend").unwrap(), Match { mode: "competitive", ..Default::default() });
        assert_eq!(match_of(&p, "nobody"), None);
        // {"matchPresenceData":{"sessionLoopState":"INGAME","queueId":"competitive","matchMap":"/Game/Maps/Triad/Triad"},"partyPresenceData":{"partyOwnerMatchScoreAllyTeam":4,"partyOwnerMatchScoreEnemyTeam":7}}
        let private = "eyJtYXRjaFByZXNlbmNlRGF0YSI6eyJzZXNzaW9uTG9vcFN0YXRlIjoiSU5HQU1FIiwicXVldWVJZCI6ImNvbXBldGl0aXZlIiwibWF0Y2hNYXAiOiIvR2FtZS9NYXBzL1RyaWFkL1RyaWFkIn0sInBhcnR5UHJlc2VuY2VEYXRhIjp7InBhcnR5T3duZXJNYXRjaFNjb3JlQWxseVRlYW0iOjQsInBhcnR5T3duZXJNYXRjaFNjb3JlRW5lbXlUZWFtIjo3fX0=";
        let p = json!({"presences": [{"puuid": "me", "product": "valorant", "private": private}]});
        assert_eq!(match_of(&p, "me").unwrap(), Match { mode: "competitive", score: Some((4, 7)), map: Some("Haven".into()), ..Default::default() });
    }

    #[test]
    fn cs2_end_of_match() {
        let see = |e: &mut Cs2End, who: &str, kills: u64, phase: &str| {
            e.see(&json!({
                "provider": {"steamid": "1"},
                "map": {"name": "de_mirage", "phase": phase, "team_ct": {"score": 9}, "team_t": {"score": 13}},
                "player": {"steamid": who, "team": if who == "1" { "T" } else { "CT" }, "match_stats": {"kills": kills, "deaths": 14, "assists": 5}}
            }))
        };
        let mut e = Cs2End::default();
        assert_eq!(see(&mut e, "1", 21, "live"), None);
        // Dead in the last round: the numbers are those of the player being watched.
        let r = see(&mut e, "2", 3, "gameover").unwrap();
        assert_eq!(r, Recap::rounds(CS2, Some("Mirage".into()), (13, 9), Some([21, 14, 5])));
        assert_eq!(r.won, Some(true));
        assert_eq!(see(&mut e, "1", 21, "gameover"), None, "once");
        assert_eq!(see(&mut e, "1", 0, "warmup"), None);
        assert!(see(&mut e, "1", 1, "gameover").is_some(), "the next match");
        assert_eq!(e.see(&json!({})), None);
        assert_eq!(see(&mut e, "2", 9, "gameover"), None, "nothing known about you");
    }

    #[test]
    fn valorant_end_of_match() {
        let cfg = &Config::default().clamp();
        let m = |menus, dm, score| Match { menus, mode: if dm { "deathmatch" } else { "competitive" }, score, respawns: dm, map: valorant_map("/Game/Maps/Juliett/Juliett") };
        let mut playing = None;
        assert_eq!(valorant_end(&mut playing, m(true, false, Some((13, 9))), cfg), None, "an old score in the menus");
        assert_eq!(valorant_end(&mut playing, m(false, false, Some((12, 9))), cfg), None);
        assert_eq!(valorant_end(&mut playing, m(false, false, Some((13, 9))), cfg), None);
        assert_eq!(valorant_end(&mut playing, m(true, false, None), cfg), Some(Recap::rounds(VALORANT, Some("Sunset".into()), (13, 9), None)));
        assert_eq!(valorant_end(&mut playing, m(true, false, None), cfg), None, "once");
        assert_eq!(valorant_end(&mut playing, m(false, true, Some((40, 38))), cfg), None);
        assert_eq!(valorant_end(&mut playing, m(true, false, None), cfg), None, "deathmatch");
        assert_eq!(valorant_map("/Game/Maps/New/New"), None);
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
        let mut f = Feed::default();
        let t = Instant::now();
        let mut look = |ms, rows: &[(bool, usize, usize)]| {
            let rows: Vec<_> = rows.iter().map(|&(kill, split, top)| Row { kill, split, top, back: false }).collect();
            f.update(&rows, t + Duration::from_millis(ms)).into_iter().map(|k| k.0).collect::<Vec<_>>()
        };
        assert!(look(0, &[(true, 350, 28)]).is_empty());
        assert!(look(250, &[(true, 351, 28)]).is_empty(), "twice is not enough");
        assert_eq!(look(500, &[(true, 350, 28)]), [true]);
        for ms in [750, 1000, 1250] {
            assert!(look(ms, &[(true, 338, 28)]).is_empty(), "same row, split measured wrong");
        }
        assert!(look(4500, &[(true, 338, 28)]).is_empty(), "back after a long flash");
        // Second victim, name just as wide.
        assert!(look(4750, &[(true, 338, 28), (true, 338, 54)]).is_empty());
        assert!(look(5000, &[(true, 338, 28), (true, 338, 54)]).is_empty());
        assert_eq!(look(5250, &[(true, 338, 28), (true, 338, 54)]), [true]);
        assert!(look(5500, &[(true, 338, 28)]).is_empty(), "the first row left, the second moved up");
        // Moves up and is measured differently in the same moment: still one kill.
        look(10_000, &[(true, 350, 54)]);
        look(10_250, &[(true, 350, 54)]);
        assert_eq!(look(10_500, &[(true, 350, 54)]), [true]);
        for ms in [10_750, 11_000, 11_250, 11_500] {
            assert!(look(ms, &[(true, 338, 28)]).is_empty());
        }
        // A second kill below it, the first unreadable at first.
        assert!(look(11_750, &[(true, 361, 54)]).is_empty());
        assert!(look(12_000, &[(true, 338, 28), (true, 361, 54)]).is_empty());
        assert_eq!(look(12_250, &[(true, 338, 28), (true, 361, 54)]), [true]);
        // Late in its life it moves up and is measured differently.
        assert!(look(17_250, &[(true, 361, 54)]).is_empty());
        for ms in [17_500, 17_750, 18_000] {
            assert!(look(ms, &[(true, 361, 54)]).len() <= 1);
        }
        for ms in (18_250..23_000).step_by(250) {
            assert!(look(ms, &[(true, 361, 54)]).is_empty());
        }
        for ms in [23_000, 23_250, 23_500] {
            assert!(look(ms, &[(true, 340, 28)]).is_empty(), "still one kill");
        }
        // Phoenix in his ultimate, the ring seen only once.
        for (ms, back) in [(26_000, false), (26_250, true), (26_500, false), (26_750, false)] {
            assert!(f.update(&[Row { kill: true, split: 328, top: 80, back }], t + Duration::from_millis(ms)).is_empty());
        }
        let mut look = |ms, rows: &[(bool, usize, usize)]| {
            let rows: Vec<_> = rows.iter().map(|&(kill, split, top)| Row { kill, split, top, back: false }).collect();
            f.update(&rows, t + Duration::from_millis(ms)).into_iter().map(|k| k.0).collect::<Vec<_>>()
        };
        // Flickers of scenery, then a real kill.
        for ms in [30_000, 30_250, 33_000] {
            assert!(look(ms, &[(true, 366, 54)]).is_empty());
        }
        assert!(look(34_000, &[(true, 368, 28)]).is_empty() && look(34_250, &[(true, 368, 28)]).is_empty());
        assert_eq!(look(34_500, &[(true, 368, 28)]), [true]);
        // Two victims with names of equal width. The first row leaves, the second moves up, then a third kill comes in where it was.
        for ms in [36_000, 36_250, 36_500, 36_750] {
            look(ms, &[(true, 368, 54), (true, 368, 107)]);
        }
        look(37_250, &[(true, 368, 106)]);
        look(37_500, &[(true, 368, 54)]);
        assert!(look(37_750, &[(true, 368, 28), (true, 344, 107)]).is_empty() && look(38_000, &[(true, 368, 28), (true, 344, 106)]).is_empty());
        assert_eq!(look(38_250, &[(true, 368, 28), (true, 344, 107)]), [true]);
        look(40_000, &[(false, 300, 28)]);
        look(40_250, &[(false, 300, 28)]);
        assert_eq!(look(40_500, &[(false, 300, 28)]), [false]);
    }

    /// What the app makes of a match: CLIPS_FRAMES=<raw pictures, 30 a second> cargo test real_match -- --nocapture
    #[test]
    fn real_match() {
        let Ok(dir) = std::env::var("CLIPS_FRAMES") else { return };
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).collect();
        files.sort();
        let rows: Vec<_> = files.iter().map(|f| killfeed::own_rows(&std::fs::read(f).unwrap(), 462)).collect();
        let t = Instant::now();
        for start in 0..8 {
            let mut feed = Feed::default();
            for i in (start..).map(|n| start + (n - start) * 15 / 2).take_while(|i| *i < rows.len()) {
                let at = |i: usize| t + Duration::from_secs_f32(i as f32 / 30.0);
                for (kill, first) in feed.update(&rows[i], at(i)) {
                    println!("start {start}: {} at {:.1} s", if kill { "kill" } else { "death" }, (first - t).as_secs_f32());
                }
            }
        }
    }

    /// Kills and clips of somebody's stream, times in seconds. Reads raw pictures, four a second, cut out and scaled like
    /// `killfeed::area` says: ffmpeg ... | CLIPS_W=<width> cargo test real_vod -- --nocapture. CLIPS_RESPAWNS=1 for deathmatch.
    #[test]
    fn real_vod() {
        let Ok(w) = std::env::var("CLIPS_W") else { return };
        let w: usize = w.parse().unwrap();
        let respawns = std::env::var_os("CLIPS_RESPAWNS").is_some();
        let cfg = Config::default();
        let t = Instant::now();
        let (mut feed, mut round, mut kills, mut pending) = (Feed::default(), Round::default(), Kills::default(), None::<Pending>);
        let mut rgb = vec![0; w * killfeed::PICTURE * 3];
        let mut input = std::io::stdin().lock();
        let mut n = 0;
        let s = |i: Instant| (i - t).as_secs_f32();
        while input.read_exact(&mut rgb).is_ok() {
            let now = t + Duration::from_millis(250 * n);
            n += 1;
            if let Some(p) = pending.take_if(|p| p.due <= now) {
                println!("CLIP {:.2} {:.2} {}", s(p.first) - cfg.before as f32, s(now), title(&p.best, None));
            }
            let own = killfeed::own_rows(&rgb, w);
            round.look(killfeed::watching(&rgb, w));
            for (kill, at) in feed.update(&own, now) {
                let events: Vec<_> = round.event(kill, None, respawns, at).into_iter().filter_map(|id| kills.named(id, at)).collect();
                println!("{} {:.2} {:.2} {:?}", if kill { "KILL" } else { "DEATH" }, s(at), s(now), events.iter().map(|e| e.0).collect::<Vec<_>>());
                for (id, first) in events {
                    if cfg.valorant.contains(id) {
                        pending = Some(Pending::add(pending.take(), Event { id, weapon: None, first }, now, Duration::from_secs(cfg.after as u64)));
                    }
                }
            }
        }
    }

    #[test]
    fn valorant_rounds() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        struct Play(Round, Scores);
        impl Play {
            fn event(&mut self, kill: bool, score: Option<(u64, u64)>, at: Instant) -> Vec<&'static str> {
                let changed = self.1.see(score, at + Duration::from_secs(1));
                self.0.event(kill, changed, false, at)
            }
            fn look(&mut self, watching: bool) {
                self.0.look(watching);
            }
        }
        let new = || Play(Round::default(), Scores::default());
        let mut r = new();
        r.event(true, Some((1, 1)), t - Duration::from_secs(80));
        r.1.see(Some((2, 1)), t - Duration::from_secs(40));
        for (s, best) in [(0, "kill"), (3, "double"), (6, "triple")] {
            assert_eq!(*r.event(true, Some((2, 1)), at(s)).last().unwrap(), best);
        }
        assert_eq!(r.event(true, Some((2, 1)), at(90)), ["kill", "quad"], "last kill of a long round");
        assert_eq!(r.event(true, Some((3, 1)), at(92)), ["kill", "ace"], "the score may already count the win");
        assert_eq!(r.event(true, Some((3, 1)), at(135)), ["kill"], "next round");
        assert_eq!(r.event(false, Some((3, 1)), at(140)), ["death"]);
        assert!(r.event(true, Some((3, 1)), at(180)).is_empty(), "a teammate's kill, watched while dead");
        assert_eq!(r.event(true, Some((3, 2)), at(230)), ["kill"], "alive again");
        // Revived: dead, watching a teammate, then not any more.
        r.event(false, Some((3, 2)), at(235));
        (0..20).for_each(|_| r.look(false));
        assert!(r.event(true, Some((3, 2)), at(240)).is_empty(), "never saw a teammate's view: maybe it cannot be recognized here");
        r.look(true);
        (0..11).for_each(|_| r.look(false));
        assert!(r.event(true, Some((3, 2)), at(244)).is_empty(), "hidden for a moment");
        r.look(false);
        assert_eq!(r.event(true, Some((3, 2)), at(245)), ["kill", "double"]);
        // Clove is back before any teammate was shown, and that in a later round.
        assert_eq!(r.event(true, Some((3, 3)), at(300)), ["kill"]);
        r.event(false, Some((3, 3)), at(301));
        assert!(r.event(true, Some((3, 3)), at(302)).is_empty(), "too soon to tell");
        (0..12).for_each(|_| r.look(false));
        assert_eq!(r.event(true, Some((3, 3)), at(306)), ["kill", "double"]);
        r.look(true);
        assert!(r.event(true, Some((3, 3)), at(309)).is_empty(), "really dead this time");
        // One kill that ends the round, its score already counted, and one in the next: 40 s apart, never a double.
        let mut r = new();
        r.event(true, Some((5, 5)), at(0));
        r.1.see(Some((5, 6)), at(20));
        r.1.see(Some((5, 6)), at(90));
        assert_eq!(r.event(true, Some((6, 6)), at(100)), ["kill"]);
        assert_eq!(r.event(true, Some((6, 6)), at(140)), ["kill"], "next round");
        assert_eq!(r.event(true, Some((6, 6)), at(180)), ["kill", "double"], "late in that same round");
        r.1.see(Some((7, 6)), at(182));
        assert_eq!(r.event(true, Some((7, 6)), at(186)), ["kill", "triple"], "after the bell");
        assert_eq!(r.event(true, Some((7, 6)), at(225)), ["kill"], "and the next round");
        // First round, no score change yet: one kill, dead, then a teammate's two kills a minute later.
        let mut r = new();
        assert_eq!(r.event(true, Some((0, 0)), at(0)), ["kill"]);
        r.event(false, Some((0, 0)), at(5));
        r.look(true);
        assert!(r.event(true, Some((0, 0)), at(60)).is_empty());
        assert!(r.event(true, Some((0, 0)), at(63)).is_empty());
        // The same with the death unseen.
        let mut r = new();
        assert_eq!(r.event(true, Some((0, 0)), at(0)), ["kill"]);
        r.look(true);
        assert!(r.event(true, Some((0, 0)), at(10)).is_empty());
        (0..12).for_each(|_| r.look(false));
        assert_eq!(r.event(true, Some((1, 0)), at(70)), ["kill"], "alive in the next round");
        // The Riot Client sends a score that never moves.
        let mut r = new();
        r.event(true, Some((0, 0)), at(0));
        assert_eq!(r.event(true, Some((0, 0)), at(50)), ["kill"]);
        // Without the Riot Client only time can tell.
        let mut r = new();
        r.event(true, None, at(0));
        assert_eq!(r.event(true, None, at(40)), ["kill", "double"]);
        assert_eq!(r.event(true, None, at(90)), ["kill"]);
    }

    /// No rounds: a death must not silence the kills after it, and streaks start over.
    #[test]
    fn valorant_deathmatch() {
        let t = Instant::now();
        let mut r = Round::default();
        let mut play = |kill, s| r.event(kill, None, true, t + Duration::from_secs(s)).last().copied();
        assert_eq!([play(true, 0), play(true, 6)], [Some("kill"), Some("double")]);
        assert_eq!(play(false, 8), Some("death"));
        assert_eq!([play(true, 11), play(true, 14), play(true, 18)], [Some("kill"), Some("double"), Some("triple")]);
        assert_eq!(play(true, 30), Some("kill"), "a pause");
        assert_eq!([33, 36, 39, 42, 45].map(|s| play(true, s)), ["double", "triple", "quad", "ace", "kill"].map(Some));
        // A teammate is on screen in Team Deathmatch: his kills, until you are back.
        r.look(true);
        assert!(r.event(true, None, true, t + Duration::from_secs(48)).is_empty());
        r.look(false);
        assert_eq!(r.event(true, None, true, t + Duration::from_secs(50)).last(), Some(&"double"));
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
