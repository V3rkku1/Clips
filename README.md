# Clips

Instant replay for Windows games. Press **F8** and the last 15 seconds are saved. Local only: no account, no cloud.

- **Home**: every time you played is one card, with its clips side by side, the results of the matches and "Play all"
- **Review**: go through the new clips one by one, keep or delete each with one key
- **Replay buffer**: 5 s to 10 min, 420p to 4K, 15 to 120 fps, captured and encoded on the GPU (NVENC, AMF, Quick Sync)
- **Replay tape**: see the buffer with your kills on it, click any point to clip from there
- **Auto clips**: CS2, VALORANT and League of Legends, you choose what triggers (2K, 3K, ace, pentakill, ...) and how much is kept before and after
- **Sound per app**: game, Spotify, Discord, any other app, each with its own volume, plus microphone
- **Fit to screen**: 4:3 and other custom resolutions fill 16:9 without black bars
- **Match results**: when a match ends, CS2 tells score, map, kills, deaths and assists, LoL kills, deaths and assists, VALORANT score and map
- **Titles that say what happened**: CS2 clips are named after the play, gun and map, VALORANT clips after the play and map
- **Your own hotkeys** for clip, long clip (Shift+F8, last minute), screenshot and recording
- **Screenshots** (F9) and full **recordings** (F10, or every session by itself)
- **Clip length for each game**, or no recording at all
- **Copy new clips**: press F8, then Ctrl+V in a chat
- **Stats**: clips per day, plays, maps and guns, every bar leads to its clips
- **Library**: search like "3K Mirage yesterday", albums, favorites, drag clips into your editor
- **Sound afterwards**: game, microphone and every app are tracks of their own
- **Editing**, off until you want it: trim, montage of several clips, slow motion, GIF, vertical 9:16, under 10 MB, save a frame

## Install

Download the installer from **Releases** and run it. Windows 10 2004 or newer.
SmartScreen warns because the installer is not signed.

## Files

```
Videos/Clips/
  Counter-Strike 2/
    Clips/        Triple Kill with AK-47 on Mirage 2026-12-23 14-05-33.mp4
    Screenshots/  Screenshot on Mirage 2026-12-23 14-10-01.png
    Recordings/   Recording on Mirage 2026-12-23 15-00-00.mp4
    GIFs/
  VALORANT/
    ...
```

## Auto clips

- **CS2** reports events itself through Valve's Game State Integration. Clips writes `gamestate_integration_clips.cfg` into the CS2 `cfg` folder. Restart CS2 once after the first start.
- **VALORANT** has no such interface. Clips finds your own kills in the kill feed by the yellow frame the game draws around your portrait. No name needed, and it does not touch the game process. Keep the kill feed visible. Kills less than 35 s apart count as one streak.

- **League of Legends** reports events through Riot's official Live Client Data API on your PC. Nothing to set up.

- **Deathmatch, warmup and arcade modes** make no auto clips unless you turn them on in Settings. For VALORANT you pick each mode; the Riot Client on your PC is asked which one it is. If it does not answer, the play is clipped. In deathmatch modes of both games a streak ends when you die or make no kill for 10 s.

## Albums

An album is a word like `#funny` in the file name. It stays with the clip when you move or copy the file, and every other program can search for it.

## Limits

- The screen area of the game is captured. A window on top of a borderless game is in the clip.
- Per-app sound needs the app to be running; it is picked up within 2 seconds.

## Develop

Build ffmpeg once, on Ubuntu 24.04 or in WSL (5 minutes, the packages it needs are listed in the script):

```bash
bash scripts/build-ffmpeg.sh
```

Then on Windows:

```powershell
cd src-tauri
cargo test
npx @tauri-apps/cli@2 dev
```

`src-tauri/src`: `recorder` (ffmpeg, buffer to file), `ring` (replay buffer), `audio` (mixer), `autoclip` (game events), `library` (files), `sys` (all Windows calls, with stand-ins elsewhere so everything else also runs on Linux). `ui` is plain HTML, CSS and JS.

The installer bundles [ffmpeg](https://ffmpeg.org) 8.1 (GPL v2 or later) as a separate program. `scripts/build-ffmpeg.sh` builds it from the original sources with only the parts Clips uses.
