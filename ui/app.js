// No framework, no build step: native dialog, popover, range inputs and lazy images do the work.
const { core: { invoke, convertFileSrc }, event: { listen }, window: tauriWindow, dialog: tauriDialog } = window.__TAURI__;
const $ = id => document.getElementById(id);

/** Element builder. Text always goes through textContent, so file names cannot inject markup. */
function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props))
    k in e && k !== 'list' ? e[k] = v : e.setAttribute(k, v);
  e.append(...children.filter(c => c != null));
  return e;
}
const icon = name => {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const u = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  u.setAttribute('href', '#i-' + name);
  s.append(u);
  return s;
};
const setIcon = (button, name) => button.querySelector('use').setAttribute('href', '#i-' + name);

let config, status, items = [], shown = '', page = { id: 'all' }, current = null, filter = '', sort = 'time';

let toastTimer;
function toast(text) {
  $('toast').textContent = text;
  $('toast').hidePopover();
  $('toast').showPopover(); // re-showing keeps it above an open dialog
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $('toast').hidePopover(), 3500);
}
const call = async (...a) => {
  try { return await invoke(...a); } catch (e) { toast(String(e)); throw e; }
};

const time = s => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
const span = s => s < 60 ? `${s} s` : s % 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s / 60} min`;
const bytes = n => n < 1e9 ? `${(n / 1e6).toFixed(n < 1e7 ? 1 : 0)} MB` : `${(n / 1e9).toFixed(1)} GB`;

/** "Triple Kill 2026-12-23 14-05-33" is shown as "Triple Kill"; the date has its own place. */
const DATE = / \d{4}-\d\d-\d\d \d\d-\d\d-\d\d/;
const label = i => i.name.replace(DATE, '');
const TAGS = { 'Double Kill': '2K', 'Triple Kill': '3K', 'Quad Kill': '4K', Ace: 'ACE', 'Knife Kill': 'KNIFE', Headshot: 'HS', MVP: 'MVP', 'Match Win': 'WIN' };
const tag = i => TAGS[Object.keys(TAGS).find(t => i.name.startsWith(t))];
/** Rarest play highest. */
const score = i => ['HS', 'MVP', 'WIN', '2K', 'KNIFE', '3K', '4K', 'ACE'].indexOf(tag(i));
const relative = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' });
function ago(ms) {
  const m = (ms - Date.now()) / 6e4;
  return m > -60 ? relative.format(Math.round(m), 'minute') : m > -1440 ? relative.format(Math.round(m / 60), 'hour') : relative.format(Math.round(m / 1440), 'day');
}
/** Colored initials stand in for game artwork, which would need a server. */
function tile(game) {
  const hue = [...game].reduce((h, c) => (h * 31 + c.charCodeAt()) % 360, 7);
  const text = game.split(/[\s-]+/).map(w => w[0]).join('').slice(0, 2).toUpperCase();
  return el('i', { className: 'tile', style: `--hue:${hue}`, textContent: text, ariaHidden: 'true' });
}

// ---------- Library ----------

const PAGES = [
  { id: 'all', name: 'All Clips', icon: 'library', test: i => i.kind !== 'Screenshots' },
  { id: 'fav', name: 'Favorites', icon: 'star', test: i => config.favorites.includes(i.path) },
  { id: 'shots', name: 'Screenshots', icon: 'camera', test: i => i.kind === 'Screenshots' },
  { id: 'rec', name: 'Recordings', icon: 'record', test: i => i.kind === 'Recordings' },
];

async function refresh() {
  const list = await call('list_items');
  // Coming back to the window usually changes nothing: keep the page as it is.
  const same = JSON.stringify([list, config.favorites]);
  if (same === shown) return;
  shown = same;
  items = list;
  renderNav();
  if (page.id !== 'settings') renderLibrary();
}

function renderNav() {
  const games = [...new Set(items.map(i => i.game))].sort()
    .map(g => ({ id: 'game:' + g, name: g, icon: 'game', test: i => i.game === g }));
  const button = p => {
    const b = el('button', { onclick: () => go(p) }, p.icon === 'game' ? tile(p.name) : icon(p.icon), el('span', { textContent: p.name }),
      p.test && el('small', { textContent: items.filter(p.test).length }));
    if (p.id === page.id) b.setAttribute('aria-current', 'page');
    return b;
  };
  $('nav').replaceChildren(...PAGES.map(button),
    ...(games.length ? [el('h2', { textContent: 'Games' }), ...games.map(button)] : []));
  $('nav-end').replaceChildren(
    el('button', { onclick: () => call('reveal', { path: null }), title: 'Open the clips folder' }, icon('folder'),
      el('span', { textContent: 'Open folder' }), el('small', { textContent: bytes(items.reduce((a, i) => a + i.size, 0)) })),
    button({ id: 'settings', name: 'Settings', icon: 'gear' }));
}

function go(p) {
  page = p;
  $('search').value = '';
  filter = '';
  $('view').scrollTop = 0;
  renderNav();
  p.id === 'settings' ? renderSettings() : renderLibrary();
}

// Thumbnails are made by ffmpeg on first sight, two at a time so scrolling never floods the CPU.
const queue = [];
let busy = 0;
function pump() {
  while (busy < 2 && queue.length) {
    const img = queue.pop();
    if (!img.isConnected) continue;
    busy++;
    invoke('thumbnail', { path: img.dataset.path })
      .then(p => { img.onload = () => img.classList.add('ready'); img.src = convertFileSrc(p); }, () => {})
      .finally(() => { busy--; pump(); });
  }
}
const seen = new IntersectionObserver(entries => {
  for (const e of entries) if (e.isIntersecting) { seen.unobserve(e.target); queue.push(e.target); }
  pump();
}, { root: $('view'), rootMargin: '200px' });

function day(ms) {
  const d = new Date(ms), days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / 864e5);
  if (days < 1) return 'Today';
  if (days === 1) return 'Yesterday';
  return d.toLocaleDateString(undefined, { day: 'numeric', month: 'long', year: 'numeric' });
}

function picture(i) {
  const img = el('img', { alt: '' });
  img.dataset.path = i.path;
  seen.observe(img);
  return img;
}

/** Plays a muted preview while the pointer rests on a card. */
function preview(button, thumb, i) {
  if (!i.seconds) return;
  let wait;
  const stop = () => {
    clearTimeout(wait);
    const v = thumb.querySelector('video');
    if (v) { v.removeAttribute('src'); v.load(); v.remove(); } // frees the decoder and the file
  };
  button.onmouseenter = () => {
    wait = setTimeout(() => thumb.append(el('video', { src: convertFileSrc(i.path), muted: true, loop: true, autoplay: true })), 350);
  };
  button.onmouseleave = stop;
  button.addEventListener('click', stop);
}

/** The newest clip, large, above the grid. */
function hero(i) {
  const thumb = el('div', { className: 'thumb' }, picture(i));
  const b = el('button', { className: 'hero', onclick: () => openViewer(i) }, thumb,
    el('div', { className: 'hero-text' },
      el('small', { textContent: 'Latest clip' }),
      el('b', { textContent: label(i) }),
      el('div', { className: 'meta' }, tile(i.game), `${i.game} · ${ago(i.time)} · ${time(i.seconds)}`),
      el('span', { className: 'primary' }, icon('play'), 'Watch')));
  preview(b, thumb, i);
  b.oncontextmenu = e => openMenu(e, i);
  return b;
}

function card(i) {
  const t = tag(i);
  const thumb = el('div', { className: 'thumb' }, picture(i), t && el('span', { className: 'tag', textContent: t }), i.seconds && el('span', { className: 'badge', textContent: time(i.seconds) }));
  if (isFavorite(i)) {
    const s = icon('star');
    s.classList.add('fav');
    thumb.append(s);
  }
  const b = el('button', { className: 'clip', title: i.name, onclick: () => openViewer(i) }, thumb,
    el('div', { className: 'about' }, tile(i.game), el('div', {},
      el('b', { textContent: label(i) }), el('small', { textContent: `${i.game} · ${ago(i.time)}` }))));
  preview(b, thumb, i);
  const more = el('button', { className: 'icon more', ariaLabel: `Actions for ${label(i)}`, onclick: e => openMenu(e, i) }, icon('more'));
  return el('div', { className: 'cell', oncontextmenu: e => openMenu(e, i) }, b, more);
}

function visible() {
  const words = $('search').value.toLowerCase().split(/\s+/);
  const test = page.test ?? (() => true);
  const list = items.filter(i => test(i) && (!filter || tag(i) === filter) && words.every(w => `${i.name} ${i.game}`.toLowerCase().includes(w)));
  return sort === 'time' ? list : list.sort((a, b) => (b[sort] ?? 0) - (a[sort] ?? 0));
}

/** Title, one chip per kind of play on this page, and the sort order. */
function bar() {
  const here = items.filter(page.test);
  const tags = Object.values(TAGS).filter(t => here.some(i => tag(i) === t)).reverse();
  const chip = (value, text) => el('button', { className: 'chip', textContent: text, ariaPressed: String(filter === value), onclick: () => { filter = value; renderLibrary(); } });
  return el('div', { className: 'bar' },
    page.id.startsWith('game:') ? tile(page.name) : '',
    el('h1', { textContent: page.name }),
    tags.length ? el('div', { className: 'filters' }, chip('', 'All'), ...tags.map(t => chip(t, t))) : '',
    el('select', { ariaLabel: 'Sort by', onchange: e => { sort = e.target.value; renderLibrary(); } },
      ...[['time', 'Newest'], ['seconds', 'Longest'], ['size', 'Largest']].map(([value, text]) => el('option', { value, textContent: text, selected: sort === value }))));
}

function renderLibrary() {
  seen.disconnect();
  const list = visible();
  if (!list.length) {
    const searching = $('search').value;
    const box = el('div', { className: 'empty' }, el('b', { textContent: searching ? 'No results' : 'Nothing here yet' }));
    if (searching) box.append(el('p', { textContent: `Nothing matches “${searching}”.` }));
    else box.append(el('p', {}, 'Play a game and press ', el('kbd', { textContent: config.hotkeys.clip ? keyName(config.hotkeys.clip) : 'Clip' }), ` to keep the last ${span(config.seconds)}.`));
    return $('view').replaceChildren(bar(), box);
  }
  const top = page.id === 'all' && !$('search').value && !filter && sort === 'time' && list.find(i => i.seconds);
  // The rarest plays, best first, next to the newest clip.
  const best = !top ? [] : list.filter(i => i !== top && tag(i) && i.seconds)
    .sort((a, b) => score(b) - score(a) || b.time - a.time).slice(0, 4);
  const lead = top && el('div', { className: 'lead' }, hero(top), best.length ? el('section', { className: 'best' },
    el('h2', { textContent: 'Best plays' }), ...best.map(i => el('button', { onclick: () => openViewer(i), oncontextmenu: e => openMenu(e, i) },
      el('div', { className: 'thumb' }, picture(i), el('span', { className: 'badge', textContent: time(i.seconds) })),
      el('div', {}, el('b', { textContent: label(i) }), el('small', { textContent: `${i.game} · ${ago(i.time)}` }))))) : '');
  const groups = Map.groupBy(list.filter(i => i !== top), i => sort === 'time' ? day(i.time) : '');
  $('view').replaceChildren(bar(), ...(lead ? [lead] : []), ...[...groups].flatMap(([d, l]) =>
    [d && el('h2', { className: 'day', textContent: d }), el('div', { className: 'grid' }, ...l.map(card))]));
}
$('search').oninput = () => {
  if (page.id === 'settings') { const text = $('search').value; go(PAGES[0]); $('search').value = text; }
  renderLibrary();
};

// ---------- Things to do with a clip ----------

const isFavorite = i => config.favorites.includes(i.path);
async function favorite(i) {
  await save({ favorites: isFavorite(i) ? config.favorites.filter(p => p !== i.path) : [...config.favorites, i.path] });
  if (!$('viewer').open) refresh();
}
const reveal = i => call('reveal', { path: i.path });
const copy = async i => { await call('copy_item', { path: i.path }); toast('Copied. Paste it in any chat.'); };
const remove = async i => { await call('delete_item', { path: i.path }); toast('Moved to Recycle Bin'); };

function openMenu(e, i) {
  e.preventDefault();
  e.stopPropagation();
  const entry = (name, text, run) => el('button', { role: 'menuitem', onclick: () => { $('menu').hidePopover(); run(i); } }, icon(name), text);
  $('menu').replaceChildren(
    entry('star', isFavorite(i) ? 'Remove favorite' : 'Favorite', favorite),
    entry('copy', 'Copy file', copy),
    entry('folder', 'Show in folder', reveal),
    entry('trash', 'Delete', async x => { await remove(x); refresh(); }));
  $('menu').showPopover();
  // A keyboard click has no pointer position: hang the menu on the button instead.
  const at = e.target.getBoundingClientRect(), m = $('menu').getBoundingClientRect();
  $('menu').style.left = Math.min(e.clientX || at.left, innerWidth - m.width - 8) + 'px';
  $('menu').style.top = Math.min(e.clientY || at.bottom, innerHeight - m.height - 8) + 'px';
  $('menu').firstChild.focus();
}
$('menu').onkeydown = e => {
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key], all = [...$('menu').children];
  if (step) { e.preventDefault(); all.at((all.indexOf(document.activeElement) + step) % all.length).focus(); }
};

// ---------- Viewer ----------

let video = null;
const range = { start: 0, end: 0 };

function openViewer(i) {
  current = i;
  const isVideo = i.kind !== 'Screenshots';
  $('viewer').classList.toggle('image', !isVideo);
  $('v-name').value = label(i);
  $('v-date').textContent = new Date(i.time).toLocaleString(undefined, { dateStyle: 'long', timeStyle: 'short' });
  $('v-tile').replaceChildren(tile(i.game));
  $('v-info').replaceChildren(el('b', { textContent: i.game }), el('small', { textContent: `${ago(i.time)} · ${bytes(i.size)}` }));
  $('v-fav').classList.toggle('on', isFavorite(i));
  $('v-prev').disabled = !neighbor(-1);
  $('v-next').disabled = !neighbor(1);
  $('stage').classList.remove('fill');
  $('v-fit').classList.remove('on');
  const src = convertFileSrc(i.path);
  video = isVideo ? el('video', { src, autoplay: true, onclick: playPause }) : null;
  $('stage').replaceChildren(video ?? el('img', { src, alt: i.name }));
  if (video) {
    $('v-mute').classList.remove('on');
    range.start = 0;
    range.end = i.seconds;
    for (const id of ['t-seek', 't-start', 't-end']) $(id).max = i.seconds;
    video.onloadedmetadata = () => { if (Math.abs(range.end - i.seconds) < .01) drawTrim(); };
    video.onplay = () => { setIcon($('v-play'), 'pause'); tick(); };
    video.onpause = () => setIcon($('v-play'), 'play');
    video.onerror = () => toast('This video cannot be played');
    drawTrim();
    $('track').style.backgroundImage = '';
    // Pictures along the timeline. Long recordings would take too long to scan.
    if (i.seconds < 300) invoke('filmstrip', { path: i.path }).then(p => { if (current === i) $('track').style.backgroundImage = `url("${convertFileSrc(p)}")`; }, () => {});
  }
  if (!$('viewer').open) $('viewer').showModal();
  $('v-close').focus();
}

function tick() {
  if (!video) return;
  if (video.currentTime >= range.end) video.currentTime = range.start;
  drawHead();
  if (!video.paused) requestAnimationFrame(tick);
}
function drawHead() {
  // The browser insets range thumbs by half their width; match that.
  const at = video.currentTime / current.seconds;
  $('head').style.left = `calc(6px + ${at} * (100% - 12px))`;
  $('t-seek').value = video.currentTime;
  $('v-time').textContent = `${time(video.currentTime)} / ${time(current.seconds)}`;
}
function drawTrim() {
  $('t-start').value = range.start;
  $('t-end').value = range.end;
  const pc = t => `calc(${t / current.seconds} * (100% - 12px))`;
  $('range').style.left = pc(range.start);
  $('range').style.right = pc(current.seconds - range.end);
  drawHead();
}
function playPause() {
  if (!video.paused) return video.pause();
  if (video.currentTime < range.start || video.currentTime >= range.end - .05) video.currentTime = range.start;
  video.play();
}
$('v-play').onclick = playPause;
$('t-seek').oninput = e => { video.currentTime = +e.target.value; drawHead(); };
$('t-start').oninput = e => { video.pause(); range.start = Math.min(+e.target.value, range.end - .5); video.currentTime = range.start; drawTrim(); };
$('t-end').oninput = e => { video.pause(); range.end = Math.max(+e.target.value, range.start + .5); video.currentTime = range.end; drawTrim(); };
$('v-mute').onclick = e => { video.muted = !video.muted; e.currentTarget.classList.toggle('on', video.muted); };
$('v-fit').onclick = e => e.currentTarget.classList.toggle('on', $('stage').classList.toggle('fill'));
$('v-full').onclick = () => document.fullscreenElement ? document.exitFullscreen() : $('stage').requestFullscreen();
$('v-close').onclick = () => $('viewer').close();
$('v-reveal').onclick = () => reveal(current);
$('v-copy').onclick = () => copy(current);
$('v-fav').onclick = async () => { await favorite(current); $('v-fav').classList.toggle('on', isFavorite(current)); };
const neighbor = step => { const list = visible(); return list[list.findIndex(i => i.path === current.path) + step]; };
const move = step => { const next = neighbor(step); if (next) openViewer(next); };
$('v-prev').onclick = () => move(-1);
$('v-next').onclick = () => move(1);
// The video keeps the file open on Windows: let go of it before the file moves.
const release = () => { if (video) { video.pause(); video.removeAttribute('src'); video.load(); video = null; } };
$('v-delete').onclick = async () => {
  release();
  try { await remove(current); } finally { $('viewer').close(); }
};
$('v-name').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); e.target.blur(); } };
$('v-name').onchange = async () => {
  if ($('v-name').value.trim() === label(current)) return;
  const from = current;
  release();
  try {
    const path = await call('rename_item', { path: from.path, name: $('v-name').value.trim() && $('v-name').value.trim() + (from.name.match(DATE)?.[0] ?? '') });
    config = (await call('state')).config;
    await refresh();
    openViewer(items.find(i => i.path === path) ?? from);
  } catch { openViewer(from); }
};
$('v-export').onclick = async () => {
  const f = $('v-format').value, b = $('v-export');
  b.disabled = true;
  b.textContent = 'Saving…';
  try {
    await call('export_item', { path: current.path, options: { ...range, mute: video.muted, vertical: f === 'vertical', maxMb: +f || null } });
    await refresh();
    toast('Copy saved to your library');
  } finally { b.disabled = false; b.textContent = 'Save copy'; }
};
$('viewer').onclose = () => { release(); $('stage').replaceChildren(); refresh(); };
$('viewer').onclick = e => { if (e.target === $('viewer')) $('viewer').close(); };
document.onkeydown = e => {
  if (!$('viewer').open || e.target.matches('#v-name, select')) return;
  const step = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
  if (e.key === ' ' && video && !e.target.matches('button')) { e.preventDefault(); playPause(); }
  else if (step && !e.target.matches('input')) move(step);
  else if (e.key === 'Delete') $('v-delete').click();
};

// ---------- Settings ----------

let saving = Promise.resolve();
/** Writes one after the other: a slider sends many, and the last one has to win. */
function save(change) {
  const before = config;
  config = { ...config, ...change };
  const next = config;
  saving = saving.catch(() => {}).then(() => call('set_config', { config: next }))
    .catch(e => { config = { ...config, ...Object.fromEntries(Object.keys(change).map(k => [k, before[k]])) }; if (page.id === 'settings') renderSettings(); throw e; });
  return saving;
}
const set = change => { save(change).catch(() => {}); };

const row = (label, control, note) => el('div', { className: 'row' }, el('div', {}, label, note && el('small', { textContent: note })), control);
const toggle = (label, on, change) => el('input', { type: 'checkbox', className: 'switch', checked: on, ariaLabel: label, onchange: e => change(e.target.checked) });
const switchRow = (label, key, note, redraw) => row(label, toggle(label, config[key], v => { set({ [key]: v }); if (redraw) renderSettings(); }), note);
const segment = (label, key, options) => el('div', { className: 'seg', role: 'radiogroup', ariaLabel: label }, ...options.map(([v, text]) =>
  el('label', {}, el('input', { type: 'radio', name: key, checked: config[key] === v, onchange: () => { set({ [key]: v }); estimate(); } }), el('span', { textContent: text }))));
const slider = (label, value, [min, max, step], show, change) => {
  const out = el('output', { textContent: show(value) });
  // min/max first: a range input clamps value to the limits it has at that moment.
  const input = el('input', { type: 'range', min, max, step, value, ariaLabel: label, oninput: e => { out.textContent = show(+e.target.value); paint(e.target); }, onchange: e => change(+e.target.value) });
  paint(input);
  return el('div', { className: 'slide' }, input, out);
};
const paint = i => i.style.setProperty('--at', `${(i.value - i.min) / (i.max - i.min) * 100}%`);
const percent = v => `${Math.round(v * 100)}%`;
const volume = (label, v, change) => slider(label, v, [.05, 2, .05], percent, change);

const LENGTHS = [5, 10, 15, 20, 30, 45, 60, 90, 120, 180, 300, 600];
const EVENTS = { kill: 'Every kill', headshot: 'Headshot', knife: 'Knife kill', double: '2K', triple: '3K', quad: '4K', ace: 'Ace', mvp: 'MVP', win: 'Match win', death: 'Death' };

function estimate() {
  const out = $('estimate');
  if (!out) return;
  // Same formula as Config::bitrate.
  const rate = config.height ** 2 * 16 / 9 * 60 * (config.fps / 60) ** .7 * [.06, .12, .2][config.quality];
  const seconds = Math.max(config.seconds, config.cs2On || config.valorantOn ? config.before + config.after + 30 : 0);
  const size = rate / 8 * seconds;
  out.textContent = `A ${span(config.seconds)} clip is about ${bytes(rate / 8 * config.seconds)}. The buffer uses about ${bytes(size)} of ${size > 2 ** 30 ? 'disk space' : 'memory'}.`;
}

const chips = (key, names) => el('div', { className: 'chips' }, ...names.map(n => el('label', {},
  el('input', { type: 'checkbox', checked: config[key].includes(n), onchange: e => set({ [key]: e.target.checked ? [...config[key], n] : config[key].filter(x => x !== n) }) }),
  el('span', { textContent: EVENTS[n] }))));

const keyName = k => k.replace(/Key|Digit/, '') || 'None';
function hotkey(name, label) {
  const b = el('button', { className: 'soft key', textContent: keyName(config.hotkeys[name]), ariaLabel: `${label} hotkey` });
  b.onclick = () => {
    b.textContent = 'Press keys';
    b.classList.add('listening');
    const done = () => { b.onkeydown = b.onblur = null; b.classList.remove('listening'); b.textContent = keyName(config.hotkeys[name]); };
    b.onblur = done;
    b.onkeydown = e => {
      e.preventDefault();
      if (['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) return;
      if (e.key !== 'Escape') {
        const key = e.key === 'Backspace' ? '' : [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift', e.code].filter(Boolean).join('+');
        if (key && Object.entries(config.hotkeys).some(([n, k]) => n !== name && k === key)) toast(`${key} is already used`);
        else { set({ hotkeys: { ...config.hotkeys, [name]: key } }); renderStatus(); }
      }
      done();
    };
  };
  return row(label, b);
}

const TABS = { Capture: ['Clips', 'Picture'], Hotkeys: ['Hotkeys'], Sound: ['Sound'], 'Auto clips': ['Auto clips'], Games: ['Games'], General: ['General'] };
let tab = 'Capture';

async function renderSettings() {
  const v = $('view'), group = (...rows) => el('div', { className: 'group' }, ...rows), title = t => el('h2', { textContent: t });
  const top = v.scrollTop;
  const lengthIndex = LENGTHS.findLastIndex(s => s <= config.seconds);
  const audio = el('div', { className: 'group' }), games = el('div', { className: 'group' });

  const page = el('div', { className: 'settings' },
    el('h1', { textContent: 'Settings' }),
    el('div', { className: 'tabs', role: 'tablist' }, ...Object.keys(TABS).map(t => el('button', { role: 'tab', textContent: t, ariaSelected: String(t === tab), onclick: () => { tab = t; v.scrollTop = 0; renderSettings(); } }))),
    title('Clips'),
    group(
      switchRow('Instant replay', 'enabled', 'Keeps the last moments ready to save'),
      row('Clip length', slider('Clip length', Math.max(0, lengthIndex), [0, LENGTHS.length - 1, 1], i => span(LENGTHS[i]), i => { set({ seconds: LENGTHS[i] }); estimate(); }), 'How far back the hotkey reaches'),
      row('Resolution', segment('Resolution', 'height', [[420, '420p'], [720, '720p'], [1080, '1080p'], [1440, '1440p'], [2160, '4K']])),
      row('Frame rate', segment('Frame rate', 'fps', [[15, '15'], [30, '30'], [60, '60'], [90, '90'], [120, '120']])),
      row('Quality', segment('Quality', 'quality', [[0, 'Smaller'], [1, 'Standard'], [2, 'Best']])),
    ),
    el('p', { className: 'note', id: 'estimate' }),

    title('Picture'),
    group(
      switchRow('Fit to screen', 'stretch', 'Stretches 4:3 and other custom resolutions to 16:9, without black bars'),
      row('Black bars in the game itself', el('select', { ariaLabel: 'Black bars in the game itself', onchange: e => set({ aspect: e.target.value }) },
        ...[['auto', 'None'], ['4:3', 'Cut to 4:3'], ['5:4', 'Cut to 5:4'], ['16:10', 'Cut to 16:10']].map(([value, text]) => el('option', { value, textContent: text, selected: config.aspect === value }))),
        'Only needed if you see bars while playing'),
      switchRow('Show mouse pointer', 'cursor'),
      switchRow('Capture desktop', 'desktop', 'Also when no game is open'),
    ),

    title('Sound'), audio,

    title('Auto clips'),
    group(
      row('Before the play', slider('Seconds before', config.before, [3, 60, 1], span, x => { set({ before: x }); estimate(); })),
      row('After the play', slider('Seconds after', config.after, [0, 20, 1], span, x => { set({ after: x }); estimate(); }), 'A second kill in this time joins the same clip'),
      switchRow('Deathmatch and arcade modes', 'arcade', 'Also warmup, Arms Race, Team Deathmatch, Spike Rush. Your clip key always works.'),
    ),
    el('div', { className: 'group', style: 'margin-top:12px' },
      row('Counter-Strike 2', toggle('Counter-Strike 2', config.cs2On, async on => {
        set({ cs2On: on });
        if (on && await call('setup_cs2').catch(() => false)) toast('Restart CS2 once to finish setup');
      }), 'Uses the official Game State Integration'),
      chips('cs2', Object.keys(EVENTS))),
    el('div', { className: 'group', style: 'margin-top:12px' },
      row('VALORANT', toggle('VALORANT', config.valorantOn, x => set({ valorantOn: x })), 'Reads the kill feed on your screen'),
      row('Your in-game name', el('input', { type: 'text', value: config.valorantName, placeholder: 'Without #tag', spellcheck: false, onchange: e => set({ valorantName: e.target.value.split('#')[0].trim() }) }), 'Needed to tell your kills from others, 3 letters or more'),
      chips('valorant', ['kill', 'double', 'triple', 'quad', 'ace', 'death'])),

    title('Hotkeys'),
    group(hotkey('clip', 'Save clip'), hotkey('screenshot', 'Screenshot'), hotkey('record', 'Start or stop recording')),
    el('p', { className: 'note', textContent: 'Click a key, then press the new one, alone or with Ctrl, Alt or Shift. Backspace removes it, Esc cancels.' }),

    title('Games'), games,

    title('General'),
    group(
      row('Folder', el('button', { className: 'soft', textContent: 'Change…', onclick: async () => {
        const folder = await tauriDialog.open({ directory: true, defaultPath: config.folder });
        if (folder) { await save({ folder }); await refresh(); renderSettings(); }
      } }), config.folder),
      row('Library size', el('button', { className: 'soft', textContent: 'Open folder', onclick: () => call('reveal', { path: null }) }), `${items.length} files, ${bytes(items.reduce((a, i) => a + i.size, 0))}`),
      switchRow('Sound when a clip is saved', 'sound'),
      switchRow('Open at login', 'autostart', 'Starts hidden in the tray'),
    ));
  // Everything after a heading belongs to it; show only the headings of the open tab.
  let section;
  for (const e of page.children) {
    if (e.matches('h2')) section = e.textContent;
    if (section) e.hidden = !TABS[tab].includes(section);
  }
  v.replaceChildren(page);
  v.scrollTop = top;
  estimate();

  const drawDevices = d => {
    const all = config.allAudio;
    const names = new Map(d.apps.map(a => [a.exe, a.name]));
    for (const exe of Object.keys(config.apps)) if (!names.has(exe)) names.set(exe, exe.replace(/\.exe$/, ''));
    const sound = (name, v, change) => row(name, el('div', { className: 'slide' },
      v ? volume(`${name} volume`, v, change) : '',
      toggle(`${name} in clips`, v > 0, on => { change(+on); drawDevices(d); })));
    const app = ([exe, name]) => sound(name, config.apps[exe] ?? 0, x => set({ apps: { ...config.apps, [exe]: x } }));
    audio.replaceChildren(
      switchRow('Everything you hear', 'allAudio', 'Off: choose what goes into clips', true),
      ...(all ? [] : [
        sound('Game', config.gameVolume, x => set({ gameVolume: x })),
        ...[...names].map(app),
        row('Missing an app?', el('button', { className: 'soft', textContent: 'Refresh', onclick: loadDevices }), 'Apps show up here once they play a sound'),
      ]),
      switchRow('Microphone', 'mic', null, true),
      ...(config.mic ? [
        row('Input', el('select', { ariaLabel: 'Microphone input', onchange: e => set({ micDevice: e.target.value }) },
          el('option', { value: '', textContent: 'System default' }),
          ...[...new Set([...d.mics, config.micDevice])].filter(Boolean).map(m => el('option', { value: m, textContent: m, selected: m === config.micDevice })))),
        row('Microphone volume', volume('Microphone volume', config.micVolume, x => set({ micVolume: x }))),
      ] : []));
    const others = d.programs.filter(p => !config.games[p.exe]);
    games.replaceChildren(
      row('Steam, Epic and popular games', el('small', { textContent: 'Automatic' })),
      ...Object.entries(config.games).map(([exe, name]) => row(name, el('button', { className: 'soft', textContent: 'Remove', onclick: () => {
        const { [exe]: _, ...rest } = config.games;
        set({ games: rest });
        renderSettings();
      } }), exe)),
      row('Add a running game', el('select', { ariaLabel: 'Add a running game', onchange: e => {
        const p = others.find(o => o.exe === e.target.value);
        set({ games: { ...config.games, [p.exe]: p.name } });
        renderSettings();
      } }, el('option', { textContent: 'Choose…', disabled: true, selected: true }), ...others.map(p => el('option', { value: p.exe, textContent: p.name })))));
  };
  const loadDevices = async () => { devices = await call('devices'); drawDevices(devices); };
  drawDevices(devices);
  if (!devices.loaded) { devices.loaded = true; loadDevices(); }
}
let devices = { apps: [], mics: [], programs: [] };

// ---------- Status ----------

const ENCODERS = { h264_nvenc: 'NVIDIA GPU', h264_amf: 'AMD GPU', h264_qsv: 'Intel GPU', h264_mf: 'GPU', libx264: 'CPU (no GPU encoder)' };
function renderStatus() {
  const s = status;
  $('live').title = s.error ?? '';
  $('dot').className = s.recording ? 'rec' : s.error ? 'bad' : s.buffering ? 'on' : '';
  $('live-title').textContent = s.recording ? 'Recording' : s.game ?? (s.buffering ? 'Desktop' : config.enabled ? 'Waiting for a game' : 'Replay is off');
  $('live-text').textContent = s.error ?? (s.buffering ? `Ready · ${ENCODERS[s.encoder] ?? s.encoder}` : config.enabled ? 'Starts by itself' : 'Turn it on in Settings');
  $('live-key').textContent = config.hotkeys.clip ? keyName(config.hotkeys.clip) : 'Set key';
  document.querySelector('[data-capture=clip]').disabled = !s.buffering;
  $('rec').disabled = !s.buffering && !s.recording;
  $('rec').classList.toggle('on', s.recording);
}

for (const b of document.querySelectorAll('[data-capture]')) b.onclick = () => call('capture', { action: b.dataset.capture });
for (const b of document.querySelectorAll('[data-window]')) b.onclick = () => tauriWindow.getCurrentWindow()[b.dataset.window]();
$('live-key').onclick = () => { tab = 'Hotkeys'; go({ id: 'settings', name: 'Settings', icon: 'gear' }); };
document.oncontextmenu = e => { if (!e.target.matches('input')) e.preventDefault(); };

listen('status', e => { status = e.payload; renderStatus(); });
listen('saved', async e => {
  const name = e.payload.split(/[\\/]/).pop().replace(/\.\w+$/, '');
  toast(`Saved: ${label({ name })}`);
  if (!$('viewer').open) await refresh();
});
listen('problem', e => toast(e.payload));
addEventListener('focus', () => { if (config && !$('viewer').open) refresh(); });

(async () => {
  ({ config, status } = await call('state'));
  renderStatus();
  go(PAGES[0]);
  await refresh();
})();
