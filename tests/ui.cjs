// The page in a real browser with a stand-in for the Rust side: node --test tests/ui.cjs
// CLIPS_SHOTS=folder also saves pictures of the screens.
const { test, before, after, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs'), http = require('node:http'), path = require('node:path');
const { chromium } = require('playwright');

const ui = path.join(__dirname, '../ui');
const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.webm': 'video/webm', '.svg': 'image/svg+xml' };
const strip = `<svg xmlns="http://www.w3.org/2000/svg" width="3072" height="72">${Array.from({ length: 24 }, (_, n) => `<rect x="${n * 128}" width="128" height="72" fill="hsl(${n * 15} 60% 45%)"/>`).join('')}</svg>`;
const picture = n => n === 99 ? strip : `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360"><rect width="640" height="360" fill="hsl(${n * 67} 60% 45%)"/><circle cx="420" cy="150" r="90" fill="hsl(${n * 67 + 40} 80% 65%)"/></svg>`;

/** Runs in the page before app.js. */
function mock() {
  const hour = 36e5, now = Date.now(), noon = new Date().setHours(12, 0, 0, 0);
  localStorage.visit ??= now - hour;
  const item = (name, game, kind, time, seconds, n) => ({ path: `C:\\V\\${game}\\${kind}\\${name}.mp4`, name, game, kind, size: 3e7 * n, time, seconds });
  const db = window.db = [
    item('Ace with M4A1-S on Mirage 2026-12-23 14-05-33', 'Counter-Strike 2', 'Clips', now - 1000, 24, 1),
    item('Triple Kill 2026-12-23 13-41-02', 'VALORANT', 'Clips', now - 2000, 16, 2),
    item('Clip #funny on Dust 2 2026-12-22 13-02-10', 'Counter-Strike 2', 'Clips', noon - 24 * hour, 15, 3),
    item('Double Kill 2026-12-22 21-10-00', 'VALORANT', 'Clips', noon - 25 * hour, 14, 4),
    item('Clip <img src=x onerror=alert(1)>', 'Hades', 'Clips', noon - 26 * hour, 30, 2),
    item('Recording 2026-12-10 20-00-00', 'Hades', 'Recordings', noon - 12 * 24 * hour, 1934, 9),
    { ...item('Screenshot 2026-12-10 20-00-00', 'Hades', 'Screenshots', noon - 12 * 24 * hour, null, 1), path: 'C:\\V\\Hades\\Screenshots\\s.png' },
  ];
  let bin = [];
  const config = { folder: 'C:\\V', enabled: true, desktop: false, seconds: 15, longSeconds: 60, fps: 60, height: 0, hevc: false, quality: 1, stretch: true, aspect: 'auto', cursor: false, allAudio: false, gameVolume: 1, apps: {}, mic: false, micDevice: '', micVolume: 1, before: 10, after: 4, arcade: false, cs2On: true, cs2: ['double'], valorantOn: true, valorant: ['double'], valorantModes: ['competitive', 'swiftplay'], lolOn: true, lol: ['triple'], hotkeys: { clip: 'F8', long: 'Shift+F8', screenshot: 'F9', record: 'F10', bookmark: 'Ctrl+F8' }, games: {}, lengths: {}, recordAll: false, autoCopy: false, sound: true, autoSound: true, soundName: '', popup: true, maxGb: 0, maxDays: 0, autostart: false, favorites: [] };
  const answers = {
    state: () => ({ version: '1.0.0', config: structuredClone(config), status: { game: 'Counter-Strike 2', buffering: true, encoder: 'h264_nvenc', gpu: true, height: 1440, recording: false, error: null } }),
    list_items: () => structuredClone(db),
    buffer: () => ({ seconds: 47, keep: 60, clip: 15, marks: [{ ago: 22, id: 'kill' }, { ago: 22, id: 'triple' }, { ago: 5, id: 'death' }] }),
    thumbnail: a => `pic-${db.findIndex(i => i.path === a.path)}`,
    filmstrip: () => 'pic-99',
    details: () => ({ tracks: ['Game', 'Discord'], moments: [[13, 'kill'], [11, 'kill'], [11, 'double'], [2, 'death']] }),
    set_config: a => { if (a.config.fps === 90) throw 'Not possible'; Object.assign(config, a.config); },
    delete_item: a => { bin.push(...db.filter(i => i.path === a.path)); db.splice(db.findIndex(i => i.path === a.path), 1); },
    restore_items: a => { db.push(...bin.filter(i => a.paths.includes(i.path))); db.sort((x, y) => y.time - x.time); },
    rename_item: a => { const i = db.find(i => i.path === a.path); i.path = i.path.replace(i.name, a.name); i.name = a.name; return i.path; },
    games: () => ({ icons: window.icons ?? {}, matches: window.matches ?? [] }),
    disk_free: () => window.free ?? 200e9,
    devices: () => ({ apps: [], mics: [], programs: [] }),
    check_update: () => window.update ?? null,
    split_tracks: () => ['pic-1', 'pic-2'],
  };
  window.calls = [];
  const heard = window.heard = {};
  window.__TAURI__ = {
    core: {
      convertFileSrc: p => p.startsWith('pic-') ? `/${p}.svg` : p.endsWith('.png') ? '/pic-6.svg' : '/clip.webm',
      invoke: async (name, a) => { calls.push([name, structuredClone(a ?? null)]); return answers[name]?.(a); },
    },
    event: { listen: async (name, f) => { heard[name] = f; } },
    window: { getCurrentWindow: () => ({ minimize: () => calls.push(['minimize']), close: () => calls.push(['close']), toggleMaximize() {} }) },
    dialog: { open: async () => 'C:\\Sounds\\x.mp3' },
  };
}

let server, browser, p, problems;
before(async () => {
  server = http.createServer((q, r) => {
    const name = q.url.split('?')[0], n = /pic-(-?\d+)/.exec(name);
    const file = name === '/clip.webm' ? path.join(__dirname, 'clip.webm') : path.join(ui, name === '/' ? 'index.html' : path.basename(name));
    if (!n && !fs.existsSync(file)) return r.writeHead(404).end();
    const data = n ? Buffer.from(picture(+n[1])) : fs.readFileSync(file), part = /bytes=(\d+)-(\d*)/.exec(q.headers.range ?? '');
    const head = { 'content-type': n ? TYPES['.svg'] : TYPES[path.extname(file)], 'accept-ranges': 'bytes' };
    if (!part) return r.writeHead(200, head).end(data);
    const from = +part[1], to = part[2] ? +part[2] : data.length - 1;
    r.writeHead(206, { ...head, 'content-range': `bytes ${from}-${to}/${data.length}` }).end(data.subarray(from, to + 1));
  });
  await new Promise(done => server.listen(0, done));
  browser = await chromium.launch();
});
after(async () => { await browser.close(); server.close(); });
beforeEach(() => open());
afterEach(async () => { await p.context().close(); assert.deepEqual(problems, []); });

async function open({ width = 1180, height = 760, storage = {}, home = false, ...more } = {}) {
  await p?.context().close();
  const context = await browser.newContext({ viewport: { width, height }, ...more });
  p = await context.newPage();
  p.setDefaultTimeout(5000);
  problems = [];
  p.on('pageerror', e => problems.push(String(e)));
  p.on('console', m => m.type() === 'error' && problems.push(m.text()));
  p.on('dialog', d => { problems.push('a file name ran as code'); d.dismiss(); });
  await p.addInitScript(s => Object.assign(localStorage, s), storage);
  await p.addInitScript(mock);
  await p.goto(`http://localhost:${server.address().port}/`);
  await p.locator('.cell').first().waitFor();
  if (!home) await p.locator('nav button', { hasText: 'Clips' }).click();
}
const cards = () => p.locator('.cell').count();
const last = name => p.evaluate(n => calls.findLast(c => c[0] === n)?.[1], name);
const until = async (get, want, what) => { let got; for (let n = 0; n < 60; n++) { got = await get(); if (got === want) return; await p.waitForTimeout(50); } assert.equal(got, want, what); };
const shot = async name => { if (process.env.CLIPS_SHOTS) { await p.waitForTimeout(700); await p.screenshot({ path: path.join(process.env.CLIPS_SHOTS, `${name}.png`) }); } };
const button = (name, exact = true) => p.getByRole('button', { name, exact });
const watch = async n => { await p.locator('.clip').nth(n).click(); await p.locator('#viewer[open]').waitFor(); await until(() => p.evaluate(() => document.getAnimations().length === 0 || !document.activeViewTransition), true); };

test('search understands plays, maps, days, games and tags', async () => {
  await shot('library');
  for (const [words, count] of [['3k', 1], ['ace mirage', 1], ['MIRAGE m4a1', 1], ['yesterday', 3], ['valorant yesterday', 1], ['#funny', 1], ['hades', 2], ['zzz', 0]]) {
    await p.fill('#search', words);
    assert.equal(await cards(), count, words);
  }
  await button('Show everything').click();
  assert.equal(await cards(), 6);
  await p.keyboard.press('Control+f');
  assert.equal(await p.evaluate(() => document.activeElement.id), 'search');
});

test('filters, time and order', async () => {
  for (const [name, count] of [[/^New/, 2], [/^ACE/, 1], [/^All/, 6]]) {
    await button(name, false).click();
    assert.equal(await cards(), count, String(name));
  }
  await p.getByLabel('Time').selectOption('1');
  assert.equal(await cards(), 2);
  await p.getByLabel('Time').selectOption('7');
  assert.equal(await cards(), 5);
  await p.getByLabel('Sort by').selectOption('best');
  assert.deepEqual(await p.locator('.cell .tag').allTextContents(), ['ACE', '3K', '2K']);
  await p.getByLabel('Sort by').selectOption('old');
  assert.match(await p.locator('.cell').first().textContent(), /onerror/);
});

test('sidebar shows kinds and games', async () => {
  await p.locator('#games button', { hasText: 'VALORANT' }).click();
  assert.equal(await cards(), 2);
  assert.match(await p.textContent('h1'), /^VALORANT/);
  await p.locator('nav button', { hasText: 'Screenshots' }).click();
  await p.locator('.clip').click();
  await p.locator('#stage img').waitFor();
  assert.equal(await p.locator('#hud .video-only:visible').count(), 0);
});

test('delete and undo', async () => {
  await p.locator('.cell').nth(1).click({ button: 'right' });
  await shot('menu');
  await p.getByRole('menuitem', { name: 'Delete' }).click();
  await until(cards, 5);
  await button('Undo').click();
  await until(cards, 6);
  assert.match((await last('restore_items')).paths[0], /Triple Kill/);
  await p.locator('.clip').first().focus();
  await p.keyboard.press('Delete');
  await until(cards, 5);
  assert.match((await last('delete_item')).path, /Ace/);
});

test('clips can be dragged out, one or all selected', async () => {
  await p.locator('.thumb').nth(2).hover();
  await p.mouse.down();
  await p.mouse.move(700, 600, { steps: 8 });
  await p.mouse.up();
  await until(async () => (await last('drag_items'))?.paths.length, 1);
  assert.match((await last('drag_items')).paths[0], /#funny/);
  await button('Select').click();
  await p.locator('.clip').nth(0).click();
  await p.locator('.clip').nth(1).click();
  await shot('selected');
  await p.locator('.clip').nth(1).dispatchEvent('dragstart');
  assert.equal((await last('drag_items')).paths.length, 2);
  await button('Copy files').click();
  assert.equal((await last('copy_items')).paths.length, 2);
  await p.click('#picked-delete');
  await until(cards, 4);
});

test('a card opens in the player and closes back', async () => {
  await watch(1);
  await p.waitForTimeout(400);
  await shot('player');
  assert.equal(await p.inputValue('#v-name'), 'Triple Kill');
  assert.deepEqual(await p.locator('#moments button').allTextContents(), ['Kill', '2K', 'Death']);
  assert.equal(await p.locator('.v-cards').isVisible(), false, 'editing is off at first');
  assert.equal(await p.locator('.next').count(), 5);
  assert.equal(await p.locator('.next[aria-current=true]').count(), 0, 'nothing else from that session');
  await p.keyboard.press('Escape');
  await until(() => p.locator('#viewer[open]').count(), 0);
  await until(() => p.locator('#stage video').count(), 0, 'the file is let go');
  await until(() => p.evaluate(() => [...document.querySelectorAll('.thumb')].filter(t => t.style.viewTransitionName).length), 0);
});

test('the timeline: pictures keep their shape, labels stay apart, dragging holds the video', async () => {
  for (const [width, height] of [[960, 600], [1180, 760], [1920, 1030]]) {
    await open({ width, height });
    await p.locator('.clip').first().click();
    await p.locator('#strip i').first().waitFor();
    const s = await p.evaluate(() => {
      const box = s => document.querySelector(s).getBoundingClientRect(), all = [...document.querySelectorAll('#strip i')].map(i => i.getBoundingClientRect());
      const labels = [...document.querySelectorAll('#moments button')].map(b => b.getBoundingClientRect());
      return { ratio: all[0].width / all[0].height, spare: all.at(-1).right - box('#track').right, one: all[0].width, apart: labels.every((l, n) => !n || l.left > labels[n - 1].right), labels: labels.length, inside: box('#v-full').right <= box('#controls').right + 1 };
    });
    assert.ok(Math.abs(s.ratio - 16 / 9) < .02, `${width}: ${s.ratio}`);
    assert.ok(s.spare > -1 && s.spare < s.one, `${width}: filled to the end`);
    assert.ok(s.apart && s.labels === 3, `${width}: labels`);
    assert.ok(s.inside, `${width}: every button fits`);
  }
  await p.waitForTimeout(600); // the opening animation lies over the page
  await p.evaluate(() => video.play());
  const t = await p.locator('#track').boundingBox();
  await p.mouse.move(t.x + 200, t.y + 26);
  await p.mouse.down();
  for (let x = 200; x < t.width; x += 40) await p.mouse.move(t.x + x, t.y + 26);
  await p.mouse.move(t.x + t.width - 1, t.y + 26);
  await p.waitForTimeout(300);
  assert.ok(await p.evaluate(() => video.paused && !video.seeking && position() === video.duration), 'waits at the end, also when the file is shorter than expected');
  await p.mouse.move(t.x + 300, t.y + 26);
  await p.mouse.up();
  await until(() => p.evaluate(() => video.paused), false, 'goes on');
});

test('4:3 clips fill the screen, unless turned off', async () => {
  const on = () => p.evaluate(() => $('stage').classList.contains('fill'));
  const load = (w, h) => p.evaluate(([w, h]) => {
    Object.defineProperties(video, { videoWidth: { value: w, configurable: true }, videoHeight: { value: h, configurable: true } });
    video.dispatchEvent(new Event('loadedmetadata'));
  }, [w, h]);
  await watch(0);
  await until(() => p.evaluate(() => video.readyState > 0), true);
  for (const [w, h, fills] of [[1920, 1080, false], [1920, 1440, true], [1280, 1024, true], [608, 1080, false], [3440, 1440, false]]) {
    await load(w, h);
    assert.equal(await on(), fills, `${w}x${h}`);
  }
  await load(1920, 1440);
  await button('Stretch to fill').click();
  await load(1920, 1440);
  assert.equal(await on(), false, 'remembered');
  await button('Stretch to fill').click();
  await load(1920, 1440);
  assert.equal(await on(), true);
});

test('works the same without animations', async () => {
  await open({ reducedMotion: 'reduce' });
  await watch(0);
  assert.equal(await p.inputValue('#v-name'), 'Ace with M4A1-S on Mirage');
  await p.click('#v-close');
  await until(() => p.locator('#viewer[open]').count(), 0);
});

test('keys in the player', async () => {
  await watch(1);
  await until(() => p.evaluate(() => video.readyState > 1), true);
  await p.keyboard.press(' ');
  await until(() => p.evaluate(() => video.paused), true);
  await p.evaluate(() => { video.currentTime = 0; });
  await p.keyboard.press('ArrowRight');
  await until(() => p.evaluate(() => Math.round(video.currentTime)), 5);
  await p.keyboard.press('n');
  await until(() => p.evaluate(() => video.currentTime < 5), true);
  await p.keyboard.press('+');
  assert.ok(await p.evaluate(() => view.z) > 1);
  await p.keyboard.press('0');
  assert.equal(await p.evaluate(() => view.z), 1);
  await p.keyboard.press('PageDown');
  assert.equal(await p.inputValue('#v-name'), 'Clip #funny on Dust 2');
  await p.keyboard.press('f');
  await until(() => p.evaluate(() => document.fullscreenElement?.id), 'player');
});

test('the end of a clip repeats it, or plays the next', async () => {
  await watch(0);
  await until(() => p.evaluate(() => video.readyState > 1), true);
  const end = () => p.evaluate(() => { video.currentTime = video.duration - .3; return video.play(); });
  await end();
  await until(() => p.evaluate(() => video.currentTime < 2 && !video.paused), true);
  assert.match(await p.inputValue('#v-name'), /^Ace/);
  await p.click('#v-auto');
  await end();
  await until(() => p.inputValue('#v-name'), 'Triple Kill');
});

test('pointing at a card plays it from before the first kill', async () => {
  await p.locator('.clip').nth(1).hover();
  await p.locator('.clip video').waitFor();
  assert.equal(await p.locator('.line u').count(), 3);
  await until(() => p.evaluate(() => document.querySelector('.clip video').currentTime >= 1), true); // 16 - 13 - 2
  await shot('preview');
  await p.mouse.move(700, 20);
  await until(() => p.locator('.clip video, .line').count(), 0);
});

test('rename keeps the date and adds a tag', async () => {
  await p.locator('.cell').nth(1).click({ button: 'right' });
  await p.getByRole('menuitem', { name: 'Rename' }).click();
  await p.keyboard.type(' #clutch');
  await p.keyboard.press('Enter');
  await until(async () => (await last('rename_item'))?.name, 'Triple Kill #clutch 2026-12-23 13-41-02');
  await p.click('#v-close');
  await p.locator('#games button', { hasText: 'clutch' }).waitFor();
});

test('albums: a new one, several clips at once, out again, from the player', async () => {
  const count = name => p.locator('#games button', { hasText: name }).locator('small').textContent();
  assert.equal(await count('funny'), '1');
  await button('Select').click();
  await p.locator('.clip').nth(0).click();
  await p.locator('.clip').nth(1).click();
  await button('Add to album').click();
  await p.getByLabel('New album').fill('  Best of: 2026! ');
  await p.keyboard.press('Enter');
  await until(async () => (await last('rename_item'))?.name, 'Triple Kill #best-of-2026 2026-12-23 13-41-02');
  await until(() => count('best of 2026'), '2');
  await p.locator('#games button', { hasText: 'best of 2026' }).click();
  assert.equal(await cards(), 2);
  assert.match(await p.textContent('h1'), /^best of 2026/);
  await p.locator('.cell').first().click({ button: 'right' });
  await p.getByRole('menuitem', { name: 'Add to album' }).click();
  await shot('album');
  await p.getByRole('menuitemcheckbox', { name: 'best of 2026', checked: true }).click();
  await until(cards, 1);
  assert.equal((await last('rename_item')).name, 'Ace with M4A1-S on Mirage 2026-12-23 14-05-33');
  await watch(0);
  await p.click('#v-album');
  await p.getByRole('menuitemcheckbox', { name: 'funny' }).click();
  await until(() => p.inputValue('#v-name'), 'Triple Kill #best-of-2026 #funny');
  await until(() => p.evaluate(() => video.readyState > 1), true);
});

test('home: one card for each time you played, with the results', async () => {
  await open({ home: true });
  await p.evaluate(() => {
    const cs = 'Counter-Strike 2', t = db[0].time;
    for (const [n, min] of [[1, 5], [2, 20], [3, 40], [4, 60], [5, 75], [6, 150]]) db.push({ ...db[0], name: `Double Kill ${n}`, path: `C:\\V\\h${n}.mp4`, time: t - min * 6e4 });
    db.sort((a, b) => b.time - a.time);
    icons = { [cs]: 'pic-7' };
    window.icons = icons;
    window.matches = [{ game: cs, time: t - 3e4, map: 'Mirage', score: [13, 9], won: true, kda: [21, 14, 5] }, { game: cs, time: t - 45 * 6e4, map: 'Dust 2', score: [7, 13], won: false, kda: [12, 16, 3] }, { game: 'League of Legends', time: t - 5 * 36e5, map: null, score: null, won: false, kda: [2, 9, 4] }];
    return refresh();
  });
  await shot('home');
  const first = p.locator('.session').first();
  assert.deepEqual(await first.locator('.result').allInnerTexts(), ['Defeat 7–13\nDust 2\n12 / 16 / 3', 'Victory 13–9\nMirage\n21 / 14 / 5']);
  assert.match(await first.locator('.cell .about b').first().textContent(), /^Ace/, 'the best play is the big one');
  assert.deepEqual(await first.locator('.cell .about b').evaluateAll(l => l.slice(1).map(b => b.textContent)), ['Double Kill 5', 'Double Kill 4', 'Double Kill 3', 'Double Kill 2']);
  assert.equal(await first.locator('.rest').textContent(), '+2', 'counts the one it lies on');
  assert.deepEqual(await p.locator('.who h2').evaluateAll(l => l.slice(0, 5).map(h => h.firstChild.textContent)), ['Counter-Strike 2', 'VALORANT', 'Counter-Strike 2', 'League of Legends', 'Counter-Strike 2']);
  assert.match(await p.locator('.who small').last().textContent(), /· 1 recording · 1 picture$/);
  // Plays through the session, oldest first, and stops there.
  await first.getByRole('button', { name: 'Play all' }).click();
  await until(() => p.inputValue('#v-name'), 'Double Kill 5');
  await shot('session');
  assert.equal(await p.locator('.next[aria-current=true] b').textContent(), 'Double Kill 5');
  assert.equal(await button('Previous clip').isDisabled(), true);
  await until(() => p.evaluate(() => video.readyState > 1), true);
  await p.evaluate(() => { video.currentTime = video.duration - .3; return video.play(); });
  await until(() => p.inputValue('#v-name'), 'Double Kill 4');
  await p.keyboard.press('Escape');
  await until(() => p.locator('#viewer[open]').count(), 0);
  // A game in the sidebar leads to its clips.
  await p.locator('#games button', { hasText: 'Counter-Strike 2' }).click();
  assert.equal(await cards(), 8);
});

test('review: keep or delete new clips one after the other', async () => {
  await open({ home: true });
  await p.evaluate(() => { db.unshift({ ...db[0], name: 'Quad Kill', path: 'C:\\V\\q.mp4', time: db[0].time + 500 }); return refresh(); });
  assert.match(await p.textContent('.fresh h2'), /^3 new clips/);
  await shot('fresh');
  await button('Review').click();
  const name = () => p.inputValue('#v-name');
  await until(name, 'Triple Kill', 'the oldest first');
  assert.equal(await p.textContent('.v-side .who'), 'New clips1 of 3');
  await shot('review');
  await p.keyboard.press('Enter');
  await until(name, 'Ace with M4A1-S on Mirage');
  await p.keyboard.press('Delete');
  await until(name, 'Quad Kill');
  assert.match((await last('delete_item')).path, /Ace/);
  assert.equal(await p.textContent('.v-side .who'), 'New clips2 of 2');
  await button('Keep').click();
  await until(() => p.locator('#viewer[open]').count(), 0);
  await until(() => p.locator('.fresh, .new').count(), 0, 'nothing is new any more');
  assert.equal(await p.evaluate(() => +localStorage.visit === db[0].time), true, 'also not after the window was closed');
});

test('new clips stay new until they are seen', async () => {
  await p.reload();
  await p.locator('.fresh').waitFor();
  await button('Mark all as seen').click();
  assert.equal(await p.locator('.fresh, .new').count(), 0);
});

test('delete in the player goes on with the next clip', async () => {
  await watch(1);
  await p.keyboard.press('Delete');
  await until(() => p.inputValue('#v-name'), 'Clip #funny on Dust 2');
  await until(() => p.evaluate(() => video?.readyState > 1), true);
  assert.equal(await button('Keep').isVisible(), false);
});

test('selects everything, or all in between', async () => {
  const picked = () => p.textContent('#picked-count');
  await p.locator('.clip').nth(1).click({ modifiers: ['Control'] });
  await p.locator('.clip').nth(3).click({ modifiers: ['Shift'] });
  assert.equal(await picked(), '3 selected');
  await button('Cancel').click();
  await p.keyboard.press('Control+a');
  assert.equal(await picked(), '6 selected');
});

test('theater and the small sidebar', async () => {
  const wide = () => p.evaluate(() => document.getElementById('stage').clientWidth);
  await watch(0);
  const before = await wide();
  await p.keyboard.press('t');
  assert.ok(await wide() > before + 200, 'more room');
  await shot('theater');
  await p.keyboard.press('Escape');
  await until(() => p.evaluate(() => document.querySelector('aside').offsetWidth), 224);
  await p.keyboard.press('Control+b');
  assert.equal(await p.evaluate(() => document.querySelector('aside').offsetWidth), 64);
  await p.locator('nav button').first().click();
  await shot('rail');
  await p.getByRole('button', { name: 'VALORANT' }).first().click();
  assert.match(await p.textContent('h1'), /^VALORANT/);
});

test('one game can have its own clip length', async () => {
  await p.click('#settings');
  await p.getByRole('tab', { name: 'Games' }).click();
  await p.getByLabel('Clip length in Hades').click();
  await shot('choice');
  await p.keyboard.press('Escape');
  await p.getByLabel('Clip length in Hades').selectOption('30');
  await until(async () => (await last('set_config'))?.config.lengths.Hades, 30);
  await p.getByLabel('Clip length in VALORANT').selectOption('0');
  await until(async () => JSON.stringify((await last('set_config')).config.lengths), '{"Hades":30,"VALORANT":0}');
  await p.getByLabel('Clip length in Hades').selectOption('');
  await until(async () => JSON.stringify((await last('set_config')).config.lengths), '{"VALORANT":0}');
});

test('editing tools: trim, formats, sound, replace', async () => {
  await open({ storage: { edit: '1' } });
  await watch(0);
  await p.locator('#t-start').fill('2');
  await p.locator('#t-end').fill('4');
  await shot('editing');
  await p.click('#v-export');
  await until(async () => (await last('export_item'))?.options.end, 4);
  assert.equal((await last('export_item')).replace, false);
  await until(() => p.textContent('#v-export'), 'Save copy');
  await p.selectOption('#v-format', 'gif');
  assert.equal(await p.locator('#v-replace').isVisible(), false);
  await p.click('#v-export');
  await until(async () => (await last('export_item')).options.gif, true);
  await p.selectOption('#v-format', 'same');
  await p.locator('#v-replace input').click();
  await p.click('#v-export');
  await until(async () => (await last('export_item')).replace, true);
  await p.locator('#v-close').click();
  await button('Make highlights').first().click();
  await p.click('#picked-montage');
  await until(async () => (await last('montage'))?.paths.length, 2);
});

test('settings are saved, refused ones go back', async () => {
  await p.click('#live-key');
  await button('Save clip hotkey').click();
  await p.keyboard.press('Alt+KeyX');
  await until(() => p.textContent('#live-key'), 'Alt+X');
  await p.getByRole('tab', { name: 'Capture' }).click();
  await p.locator('.seg label', { hasText: '120' }).click();
  await until(async () => (await last('set_config')).config.fps, 120);
  await p.locator('.seg label', { hasText: /^90$/ }).click();
  await until(() => p.evaluate(() => config.fps), 120);
  await p.getByRole('tab', { name: 'Auto clips' }).click();
  await p.locator('.chips label', { hasText: /^Team Deathmatch$/ }).click();
  await until(async () => (await last('set_config')).config.valorantModes.join(), 'competitive,swiftplay,hurm');
  for (const name of ['Hotkeys', 'Sound', 'Auto clips', 'Games', 'General']) {
    await p.getByRole('tab', { name }).click();
    assert.ok(await p.locator('.settings .row:visible').count() > 0, name);
    await shot(`settings-${name}`);
  }
  await p.getByRole('radio', { name: 'Violet' }).click();
  assert.equal(await p.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--tape')), '#a991ff');
  await button('Check for updates').click();
  await button('Up to date').waitFor();
});

test('the recorder strip and what it announces', async () => {
  const tape = await p.locator('#tape').boundingBox();
  await p.mouse.click(tape.x + tape.width / 2, tape.y + 10);
  await until(async () => Math.round((await last('clip_last'))?.seconds / 10), 3);
  await button('Bookmark this moment').click();
  assert.equal((await last('capture')).action, 'bookmark');
  await p.evaluate(() => {
    db.unshift({ ...db[0], name: 'Quad Kill 2026-12-24 10-00-00', path: 'C:\\V\\VALORANT\\Clips\\Quad Kill 2026-12-24 10-00-00.mp4', time: Date.now() });
    heard.saved({ payload: db[0].path });
  });
  await until(cards, 7);
  await button('Watch').click();
  assert.equal(await p.inputValue('#v-name'), 'Quad Kill');
});

test('the recorder says whether auto clips are on, and a wide Home has no holes', async () => {
  await open({ width: 1920, home: true });
  assert.equal(await p.textContent('#live-text'), 'Auto clips on');
  const says = change => p.evaluate(c => { Object.assign(status, c); renderStatus(); return $('live-text').textContent; }, change);
  const top = await p.locator('.session').evaluateAll(l => l.map(s => s.offsetTop));
  assert.equal(top.filter(y => y === top[0]).length, 5);
  await p.click('#settings');
  await p.getByRole('tab', { name: 'Auto clips' }).click();
  await p.getByLabel('Counter-Strike 2', { exact: true }).click();
  assert.equal(await p.textContent('#live-text'), 'Auto clips off');
  assert.equal(await says({ game: 'Hades' }), 'Clips with your key');
  assert.equal(await says({ gpu: false, encoder: 'libx264' }), 'CPU (no GPU encoder)');
});

test('stats count what the titles say, and lead to the clips', async () => {
  await p.evaluate(() => { db.push({ ...db[0], name: 'Triple Kill with AK-47 on Dust 2 #big 2026-12-22 10-00-00', path: 'C:\\V\\x.mp4', time: db[3].time }, { ...db[4], name: 'Fun with friends on Discord', path: 'C:\\V\\y.mp4' }); return refresh(); });
  const open = async () => { await p.locator('nav button', { hasText: 'Stats' }).click(); await p.locator('.tiles').waitFor(); };
  const counts = async name => Object.fromEntries((await p.locator('.lists section', { has: p.getByRole('heading', { name }) }).locator('.count').evaluateAll(l => l.map(b => [b.children[0].textContent, +b.children[2].textContent]))));
  await open();
  await shot('stats');
  assert.deepEqual(await p.locator('.tile b').allTextContents(), ['8', '4', 'ACE', '3']);
  assert.deepEqual(await counts('Maps'), { 'Dust 2': 2, Mirage: 1 });
  assert.deepEqual(await counts('Guns'), { 'M4A1-S': 1, 'AK-47': 1 });
  assert.deepEqual(await counts('Plays'), { ACE: 1, '3K': 2, '2K': 1 });
  await p.getByLabel('Time').selectOption('7');
  assert.equal(await p.locator('.tile b').first().textContent(), '7');
  await p.locator('.count', { hasText: 'Dust 2' }).click();
  assert.equal(await cards(), 2);
  await open();
  await p.locator('.columns button').last().click();
  assert.equal(await cards(), 2, 'the clips of today');
  await open();
  await p.locator('.count', { hasText: '3K' }).click();
  assert.equal(await cards(), 2);
  await open();
  await p.locator('#games button', { hasText: 'VALORANT' }).click();
  assert.equal(await p.locator('.tile b').first().textContent(), '2');
  await p.locator('button.tile').click();
  assert.equal(await p.inputValue('#v-name'), 'Triple Kill');
});

test('arrow keys walk over the cards', async () => {
  const at = () => p.evaluate(() => [...document.querySelectorAll('.clip')].indexOf(document.activeElement));
  for (const [key, want] of [['ArrowRight', 0], ['ArrowRight', 1], ['ArrowDown', 3], ['ArrowRight', 4], ['ArrowDown', 5], ['ArrowUp', 2], ['ArrowUp', 0]]) {
    await p.keyboard.press(key);
    assert.equal(await at(), want, `${key} to ${want}`);
  }
  await p.keyboard.press('Enter');
  await p.locator('#viewer[open]').waitFor();
  await p.keyboard.press('s');
  await until(async () => (await last('set_config'))?.config.favorites.length, 1);
});

test('clips of the same session come first in the player', async () => {
  await p.evaluate(() => { for (const [n, min] of [[1, 10], [2, 65], [3, 130]]) db.push({ ...db[1], name: `Double Kill ${n}`, path: `C:\\V\\m${n}.mp4`, time: db[1].time - min * 6e4 }); db.sort((a, b) => b.time - a.time); return refresh(); });
  await watch(1);
  assert.deepEqual(await p.locator('.v-side h2').evaluateAll(l => l.map(h => h.firstChild.textContent)), ['VALORANT', 'More clips']);
  assert.deepEqual(await p.locator('.next b').evaluateAll(l => l.slice(0, 3).map(b => b.textContent)), ['Double Kill 2', 'Double Kill 1', 'Triple Kill']);
  assert.equal(await p.locator('.next[aria-current=true] b').textContent(), 'Triple Kill');
});

test('disk space, and old clips are deleted only when asked', async () => {
  await until(() => p.textContent('#disk'), '660 MB used, 200 GB free');
  await p.evaluate(() => { free = 3e9; db.pop(); return refresh(); });
  await until(() => p.evaluate(() => document.getElementById('disk').className), 'low');
  await p.click('#settings');
  await p.getByRole('tab', { name: 'General' }).click();
  await p.getByLabel('Delete old clips').selectOption('7');
  await until(async () => (await last('set_config'))?.config.maxDays, 7);
  await p.getByText('1 clip is older than that').waitFor();
  // A clip can be watched from any page.
  await p.evaluate(() => heard.saved({ payload: db[1].path }));
  await button('Watch').click();
  await p.locator('#viewer[open]').waitFor();
});

test('nothing recorded yet', async () => {
  await p.evaluate(() => { db.length = 0; heard.status({ payload: { game: null, buffering: false, recording: false, error: null } }); return refresh(); });
  await p.getByText('Nothing on tape yet').waitFor();
  assert.equal(await p.locator('.start kbd').count(), 4);
  assert.equal(await button('Screenshot').isDisabled(), true);
  await shot('empty');
});

test('fits the smallest window', async () => {
  await open({ width: 960, height: 600, storage: { edit: '1' } });
  const wide = () => p.evaluate(() => ['view', 'deck'].concat(document.querySelector('.v-main').offsetWidth ? 'viewer' : []).filter(id => { const e = document.getElementById(id); return e.scrollWidth > e.clientWidth; }));
  assert.deepEqual(await wide(), []);
  await shot('small');
  await watch(0);
  assert.deepEqual(await wide(), []);
  await p.locator('nav button', { hasText: 'Home' }).click();
  assert.deepEqual(await wide(), []);
  await shot('small-home');
  await watch(0);
  const box = await p.locator('#v-export').boundingBox();
  assert.ok(box.x > 224 && box.x + box.width < 960);
});

test('3000 clips: fast search, more cards while scrolling', async () => {
  const ms = await p.evaluate(async () => {
    const base = [...db];
    items = Array.from({ length: 3000 }, (_, n) => ({ ...base[n % 5], path: `x${n}`, time: Date.now() - n * 36e5 }));
    renderLibrary();
    const s = document.getElementById('search'), from = performance.now();
    s.value = 'mirage';
    s.oninput();
    document.body.offsetHeight;
    return performance.now() - from;
  });
  assert.ok(ms < 250, `${ms} ms`);
  assert.equal(await cards(), 120);
  await p.evaluate(() => { const v = document.getElementById('view'); v.scrollTop = v.scrollHeight; });
  await until(async () => await cards() >= 240, true);
});

test('every button has a name', async () => {
  await watch(0);
  assert.deepEqual(await p.evaluate(() => [...document.querySelectorAll('button')].filter(b => !b.hidden && b.id !== 'tape' && !(b.ariaLabel || b.title || b.textContent.trim())).map(b => b.outerHTML)), []);
});
