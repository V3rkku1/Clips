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

let version, config, status, items = [], shown = '', icons = {}, matches = [], page, game = '', current = null, filter = '', sort = 'time', days = 0, picked = null;

let toastTimer;
/** act: what the button in the message does. i: the clip it is about, shown next to it. */
function toast(text, act, name = 'Undo', i = null) {
  const [message, button] = $('toast').querySelectorAll('[role=status], button');
  $('toast').querySelector('.thumb')?.remove();
  if (i) $('toast').prepend(el('span', { className: 'thumb' }, picture(i)));
  message.textContent = text;
  button.textContent = name;
  button.hidden = !act;
  button.onclick = () => { $('toast').hidePopover(); act(); };
  $('toast').hidePopover();
  $('toast').showPopover(); // re-showing keeps it above an open dialog
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $('toast').hidePopover(), act ? 8000 : 3500);
}
const call = async (...a) => {
  try { return await invoke(...a); } catch (e) { toast(String(e)); throw e; }
};

const time = s => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
const span = s => s < 60 ? `${s} s` : s % 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s / 60} min`;
const bytes = n => n < 1e9 ? `${(n / 1e6).toFixed(n < 1e7 ? 1 : 0)} MB` : `${(n / 1e9).toFixed(n < 1e11 ? 1 : 0)} GB`;

/** "Triple Kill 2026-12-23 14-05-33" is shown as "Triple Kill"; the date has its own place. */
const DATE = / \d{4}-\d\d-\d\d \d\d-\d\d-\d\d/;
const label = i => i.name.replace(DATE, '');
const TAGS = { 'Double Kill': '2K', 'Triple Kill': '3K', 'Quad Kill': '4K', Pentakill: 'PENTA', Ace: 'ACE', 'Knife Kill': 'KNIFE', Headshot: 'HS', MVP: 'MVP', 'Match Win': 'WIN' };
const tag = i => TAGS[Object.keys(TAGS).find(t => i.name.startsWith(t))];
/** Rarest play highest. */
const RANK = ['PENTA', 'ACE', '4K', '3K', 'KNIFE', '2K', 'WIN', 'MVP', 'HS'];
const relative = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' });
function ago(ms) {
  const m = (ms - Date.now()) / 6e4, midnight = t => new Date(t).setHours(0, 0, 0, 0);
  if (m > -1) return relative.format(0, 'second');
  // Days as in the headings: what is 26 hours old may be from yesterday.
  return m > -60 ? relative.format(Math.round(m), 'minute') : m > -1440 ? relative.format(Math.round(m / 60), 'hour') : relative.format(Math.round((midnight(ms) - midnight(Date.now())) / 864e5), 'day');
}
// ---------- Library ----------

const isImage = i => i.seconds == null;
const HOME = { id: 'home', icon: 'home', name: 'Home' };
const PAGES = [
  { id: 'all', icon: 'library', name: 'Clips', test: i => !isImage(i) },
  { id: 'fav', icon: 'star', name: 'Favorites', test: i => isFavorite(i) },
  { id: 'shots', icon: 'camera', name: 'Screenshots', test: i => i.kind === 'Screenshots' },
  { id: 'gif', icon: 'film', name: 'GIFs', test: i => i.kind === 'GIFs' },
  { id: 'rec', icon: 'record', name: 'Recordings', test: i => i.kind === 'Recordings' },
];
const SETTINGS = { id: 'settings', name: 'Settings' }, STATS = { id: 'stats', icon: 'stats', name: 'Stats' };
/** Albums are words like #funny in the title, so they stay with the file wherever it goes. */
const albumName = tag => tag.slice(1).replaceAll('-', ' ');
const albums = new Map(); // one page object each, so that it stays the open page
const albumPages = () => [...new Set(items.flatMap(ownTags))].sort().map(t => {
  if (!albums.has(t)) albums.set(t, { id: t, icon: 'album', name: albumName(t), test: i => ownTags(i).includes(t) });
  return albums.get(t);
});
/** Home, settings and stats are no lists: what looks for clips from there looks in all of them. */
const inPage = i => (page.test ?? PAGES[0].test)(i);
page = HOME;

async function refresh() {
  const [list, known, free] = await Promise.all([call('list_items'), invoke('games').catch(() => null), invoke('disk_free').catch(() => null)]);
  // Coming back to the window usually changes nothing: keep the page as it is.
  const same = JSON.stringify([list, config.favorites, known, since, watched.size]);
  if (same === shown) return;
  shown = same;
  items = list;
  if (!items.some(isNew)) seeAll();
  ({ icons, matches } = known ?? { icons, matches });
  if (picked) picked = picked.filter(p => items.some(i => i.path === p));
  renderNav();
  if (page !== SETTINGS) draw();
  if (status) renderStatus(); // the icon
  const used = items.reduce((a, i) => a + i.size, 0), room = config.maxGb ? config.maxGb * 1e9 : used + free;
  $('disk').textContent = free == null ? '' : config.maxGb ? `${bytes(used)} of ${bytes(room)} used` : `${bytes(used)} used, ${bytes(free)} free`;
  $('disk').style.setProperty('--at', `${Math.min(used / room, 1) * 100}%`);
  $('disk').classList.toggle('low', free != null && free < 10e9);
}
const draw = () => page === SETTINGS ? renderSettings() : page === STATS ? renderStats() : page === HOME ? renderHome() : renderLibrary();

/** The icon out of the exe once the game has run with this version, until then a picture from a clip. */
function gameIcon(name) {
  const path = icons[name] ? null : items.find(i => i.game === name)?.path, src = path ? thumbs.get(path) : icons[name] && convertFileSrc(icons[name]);
  const img = el('img', { alt: '', className: `game ${src ? 'ready' : ''}`, ...(src && { src }) });
  if (path && !src) { img.dataset.path = path; queueMicrotask(() => { queue.push(img); pump(); }); } // once it is on the page
  return img;
}

function renderNav() {
  const entry = (on, props, ...inner) => {
    const b = el('button', { title: inner.find(x => typeof x === 'string') ?? '', ...props }, ...inner);
    if (on) b.setAttribute('aria-current', 'page');
    return b;
  };
  const count = n => el('small', { textContent: n || '' });
  $('nav').replaceChildren(entry(page === HOME, { onclick: () => go(HOME) }, icon('home'), 'Home'), ...PAGES.filter(p => p.id === 'all' || p === page || items.some(p.test)).map(p =>
    entry(p === page, { onclick: () => go(p) }, icon(p.icon), p.name, count(items.filter(p.test).length))),
    items.length ? entry(page === STATS, { onclick: () => go(STATS) }, icon('stats'), 'Stats') : '');
  const names = [...new Set(items.map(i => i.game))].sort(), own = albumPages(), title = (text, l) => l.length ? [el('h2', { textContent: text })] : [];
  $('games').replaceChildren(...title('Albums', own), ...own.map(a => entry(a === page, { title: a.name, onclick: () => go(a) }, icon(a.icon), el('span', { textContent: a.name }), count(items.filter(a.test).length))),
    ...title('Games', names), ...names.map(g => {
      const on = g === game && page !== SETTINGS;
      return entry(on, { title: g, onclick: () => go(page.test || page === STATS ? page : PAGES[0], on ? '' : g) },
        gameIcon(g), el('span', { textContent: g }), count(items.filter(i => i.game === g && inPage(i)).length));
    }));
  page === SETTINGS ? $('settings').setAttribute('aria-current', 'page') : $('settings').removeAttribute('aria-current');
}

function go(p, inGame = '', keep = null) {
  if ($('viewer').open) $('viewer').close();
  page = p;
  game = inGame;
  $('search').value = filter = '';
  days = 0;
  picked = keep;
  limit = PART;
  $('view').scrollTop = 0;
  renderNav();
  draw();
  if (!calm.matches) $('view').animate({ opacity: [0, 1], translate: ['0 8px', '0 0'] }, { duration: 220, easing: 'ease-out' });
  renderPicked();
}
$('settings').onclick = () => go(page === SETTINGS ? PAGES[0] : SETTINGS);

const calm = matchMedia('(prefers-reduced-motion: reduce)');
/** The window takes its light from the open clip, or else the first one on the page. */
let lit;
const glow = () => { const from = thumbs.get($('viewer').open ? current.path : lit); $('glow').style.backgroundImage = from ? `url("${from}")` : ''; };

/** The picture of a clip grows into the player, and shrinks back into its card. */
const pictureOf = path => document.querySelector(`.cell[data-path="${CSS.escape(path)}"] .thumb`);
function morph(path, change) {
  if (!document.startViewTransition || calm.matches) return change();
  const name = on => { const t = !$('viewer').open && pictureOf(path); if (t) t.style.viewTransitionName = on; };
  name('clip');
  const done = document.startViewTransition(() => { name(''); change(); name('clip'); });
  done.finished.finally(() => name(''));
}

// Thumbnails are made by ffmpeg on first sight, two at a time so scrolling never floods the CPU.
const queue = [], thumbs = new Map(), asked = new Map();
let busy = 0;
function pump() {
  while (busy < 2 && queue.length) {
    const img = queue.pop();
    if (!img.isConnected) continue;
    busy++;
    const path = img.dataset.path, job = asked.get(path) ?? invoke('thumbnail', { path }); // a session shows the same clip as icon and as card
    asked.set(path, job);
    job.then(p => { img.onload = () => img.classList.add('ready'); img.src = convertFileSrc(p); thumbs.set(path, img.src); glow(); }, () => {})
      .finally(() => { asked.delete(path); busy--; pump(); });
  }
}
const seen = new IntersectionObserver(entries => {
  for (const e of entries) if (e.isIntersecting) { seen.unobserve(e.target); queue.push(e.target); }
  pump();
}, { scrollMargin: '200px' });

const DAY = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long', year: 'numeric' }), THIS_YEAR = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long' });
function day(ms) {
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / 864e5);
  if (days < 1) return 'Today';
  if (days === 1) return 'Yesterday';
  return (new Date(ms).getFullYear() === new Date().getFullYear() ? THIS_YEAR : DAY).format(ms);
}

function picture(i) {
  const img = el('img', { alt: '', draggable: false }), known = thumbs.get(i.path);
  if (known) { img.src = known; img.className = 'ready'; return img; }
  img.dataset.path = i.path;
  seen.observe(img);
  return img;
}

/** Plays a muted preview while the pointer rests on a card. */
function preview(button, thumb, i) {
  if (isImage(i)) return;
  let wait;
  const stop = () => {
    clearTimeout(wait);
    wait = null;
    const v = thumb.querySelector('video');
    if (v) { v.removeAttribute('src'); v.load(); v.remove(); } // frees the decoder and the file
    thumb.querySelector('.line')?.remove();
  };
  button.onmouseenter = () => {
    wait = setTimeout(async () => {
      const mine = wait, d = await invoke('details', { path: i.path }).catch(() => null);
      if (wait !== mine) return; // the pointer has left
      // From just before the first kill: the seconds up to it are the dull ones.
      const first = Math.max(0, ...(d?.moments ?? []).filter(m => m[1] !== 'death').map(m => m[0]).filter(ago => ago <= i.seconds));
      const v = el('video', { src: convertFileSrc(i.path), muted: true, loop: true, autoplay: true });
      if (first) v.currentTime = Math.max(i.seconds - first - 2, 0);
      const at = s => `${Math.min(Math.max(s / i.seconds, 0), 1) * 100}%`, line = el('span', { className: 'line' }, el('i'));
      for (const [ago, id] of d?.moments ?? []) if (id !== 'death') line.append(el('u', { style: `left:${at(i.seconds - ago)}` }));
      v.ontimeupdate = () => { line.firstChild.style.width = at(v.currentTime); };
      thumb.append(v, line);
    }, 350);
  };
  button.onmouseleave = stop;
  button.addEventListener('click', stop);
}

/** list: what the player goes through from here, if not what is on the page. */
function card(i, list) {
  const t = tag(i), order = picked?.indexOf(i.path);
  const thumb = el('div', { className: 'thumb' }, picture(i), isImage(i) ? null : el('span', { className: 'long', textContent: time(i.seconds) }));
  const b = el('button', { className: 'clip', title: i.name, onclick: e => picked || e.ctrlKey || e.shiftKey ? pick(i, e.shiftKey) : morph(i.path, () => openViewer(i, list)) }, thumb,
    t && el('span', { className: 'tag', textContent: t }),
    isNew(i) ? el('span', { className: 'new', textContent: 'New' }) : null,
    el('span', { className: 'about' }, !game && page !== HOME && icons[i.game] ? gameIcon(i.game) : null, el('b', { textContent: plain(i) || label(i) }),
      el('small', { textContent: [game || page === HOME ? '' : i.game, page === HOME ? CLOCK.format(i.time) : ago(i.time)].filter(Boolean).join(' · ') })));
  if (picked) b.setAttribute('aria-pressed', String(order >= 0));
  if (order >= 0) b.append(el('span', { className: 'order', textContent: order + 1 }));
  else if (isFavorite(i)) b.append(icon('star'));
  preview(b, thumb, i);
  const actions = el('button', { className: 'icon more', ariaLabel: `Actions for ${label(i)}`, onclick: e => openMenu(e, i) }, icon('more'));
  const cell = el('div', { className: 'cell', draggable: true, oncontextmenu: e => openMenu(e, i),
    // Into any other program, as files. All selected ones when it is one of them.
    ondragstart: e => { e.preventDefault(); call('drag_items', { paths: picked?.includes(i.path) ? picked : [i.path] }); },
    onkeydown: async e => { if (e.key === 'Delete' && !picked) { await remove(i); refresh(); } } }, b, actions);
  cell.dataset.path = i.path;
  return cell;
}

function visible() {
  const words = $('search').value.toLowerCase().split(/\s+/), from = days && new Date().setHours(0, 0, 0, 0) - (days - 1) * 864e5;
  const list = items.filter(i => inPage(i) && (!game || i.game === game) && i.time >= from && (!filter || isKind(i, filter)) && words.every(w => about(i).includes(w)));
  return SORTS[sort][1] ? list.sort(SORTS[sort][1]) : list;
}
const rank = i => (RANK.indexOf(tag(i)) + 1) || 99;
const SORTS = {
  time: ['Newest'],
  old: ['Oldest', (a, b) => a.time - b.time],
  best: ['Best plays', (a, b) => rank(a) - rank(b) || b.time - a.time],
  seconds: ['Longest', (a, b) => (b.seconds ?? 0) - (a.seconds ?? 0)],
  size: ['Largest', (a, b) => b.size - a.size],
};
const ownTags = i => label(i).toLowerCase().match(/#[\p{L}\d_-]+/gu) ?? [];
const isKind = (i, kind) => kind === 'New' ? isNew(i) : tag(i) === kind;
/** What the search looks in: "3k mirage yesterday", "ak-47 december", "#funny". */
const ISO = new Intl.DateTimeFormat('sv'), isoDay = ms => ISO.format(ms);
const LONG = ['en', undefined].map(l => new Intl.DateTimeFormat(l, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' }));
const about = i => `${i.about ??= [i.name, i.game, i.kind, tag(i), isoDay(i.time), ...LONG.map(f => f.format(i.time))].join(' ').toLowerCase()} ${day(i.time).toLowerCase()}`;

/** Clips stay new until they are watched or marked as seen, also when the window closes. Known by their time, which a new name does not change. */
let since = +(localStorage.visit ??= Date.now());
const watched = new Set(JSON.parse(localStorage.watched ?? '[]'));
const isNew = i => i.kind === 'Clips' && i.time > since && !watched.has(i.time);
const see = i => { watched.add(i.time); localStorage.watched = JSON.stringify([...watched]); };
const seeAll = () => {
  localStorage.visit = since = Math.max(since, Math.min(items[0]?.time ?? 0, Date.now()));
  watched.clear();
  localStorage.watched = '[]';
};

const cardSize = px => $('view').style.setProperty('--card', `${px}px`);
cardSize(localStorage.card ?? 240);

/** Where you are, then one chip per kind of play, the sort order and picking. */
function bar(found) {
  const here = items.filter(i => page.test(i) && (!game || i.game === game));
  const tags = RANK.filter(t => here.some(i => tag(i) === t));
  const fresh = here.some(isNew) ? ['New'] : [];
  const chip = (value, text = value) => el('button', { className: 'chip', ariaPressed: String(filter === value), onclick: () => { filter = value; show(); } }, text, value && el('small', { textContent: here.filter(i => isKind(i, value)).length }));
  const choice = (name, options, now, change) => el('select', { ariaLabel: name, onchange: e => { change(e.target.value); show(); } }, ...options.map(([value, text]) => el('option', { value, textContent: text, selected: now === value })));
  return el('div', { className: 'bar' },
    el('div', { className: 'head' }, el('h1', {}, game || page.name, el('small', { textContent: `${game && page.id !== 'all' ? page.name + ', ' : ''}${found.length < here.length ? `${found.length} of ` : ''}${here.length} ${here.length === 1 ? 'file' : 'files'}, ${bytes(found.reduce((a, i) => a + i.size, 0))}` })),
      el('span', { className: 'gap' }),
      el('input', { type: 'range', className: 'size', min: 170, max: 420, value: localStorage.card ?? 240, title: 'Picture size', ariaLabel: 'Picture size', style: `--at:${((localStorage.card ?? 240) - 170) / 2.5}%`, oninput: e => { cardSize(localStorage.card = e.target.value); paint(e.target); } }),
      here.some(i => !isImage(i)) ? el('button', { className: 'soft', textContent: 'Select', ariaPressed: String(!!picked), onclick: () => { picked = picked ? null : []; renderLibrary(); renderPicked(); } }) : '',
      choice('Time', [[0, 'Any time'], [1, 'Today'], [7, 'Last 7 days'], [30, 'Last 30 days']], days, v => { days = +v; }),
      choice('Sort by', Object.entries(SORTS).map(([value, [text]]) => [value, text]), sort, v => { sort = v; })),
    tags.length + fresh.length ? el('div', { className: 'tools' }, chip('', 'All'), ...[...fresh, ...tags].map(t => chip(t))) : '');
}

/** Only this many cards exist at first, more follow while scrolling: thousands at once make typing in the search slow. */
const PART = 120;
let limit = PART;
const more = new IntersectionObserver(e => { if (e.some(x => x.isIntersecting)) { limit *= 2; draw(); } }, { scrollMargin: '1000px' });
function show() {
  limit = PART;
  $('view').scrollTop = 0;
  renderLibrary();
}

function renderLibrary() {
  seen.disconnect();
  more.disconnect();
  const list = visible();
  lit = list[0]?.path;
  glow();
  if (!list.length) {
    const searching = $('search').value || filter || days;
    return $('view').replaceChildren(...(items.length ? [bar(list)] : []), searching ? el('div', { className: 'empty' }, el('b', { textContent: 'No results' }),
      el('p', { textContent: `Nothing in ${game || page.name} matches.` }), el('button', { className: 'soft', textContent: 'Show everything', onclick: () => go(PAGES[0]) })) : nothing());
  }
  const groups = Map.groupBy(list, i => ['time', 'old'].includes(sort) ? day(i.time) : ''), out = [bar(list)];
  let left = limit;
  for (const [d, l] of groups) {
    if (left <= 0) break;
    out.push(...(d ? [dayBar(d, l)] : []), el('div', { className: 'grid' }, ...l.slice(0, left).map(i => card(i))));
    left -= l.length;
  }
  const end = el('div');
  $('view').replaceChildren(...out, end);
  if (list.length > limit) more.observe(end);
}

const nothing = () => el('div', { className: 'empty' }, el('b', { textContent: 'Nothing on tape yet' }),
  el('p', { textContent: 'Start a game. Clips always holds the last moments, ready to save.' }),
  el('div', { className: 'start' }, ...[['library', 'clip', `Save the last ${span(config.seconds)}`], ['camera', 'screenshot', 'Take a screenshot'], ['record', 'record', 'Record a whole match'], ['flag', 'bookmark', 'Bookmark a moment']].map(([i, key, text]) =>
    el('div', {}, icon(i), el('span', { textContent: text }), el('kbd', { textContent: keyName(config.hotkeys[key]) })))));

// ---------- Home: one card for each time you played ----------

/** Clips and matches of one game with never more than an hour in between. Newest session first, oldest clip first. */
function sessions() {
  const out = [];
  for (const [game, l] of Map.groupBy([...items, ...matches], x => x.game)) {
    let s;
    for (const x of l.sort((a, b) => a.time - b.time)) {
      if (!s || x.time - s.to > 36e5) out.push(s = { game, from: x.time, clips: [], matches: [] });
      s.to = x.time;
      (x.path ? s.clips : s.matches).push(x);
    }
  }
  return out.sort((a, b) => b.to - a.to);
}
const CLOCK = new Intl.DateTimeFormat(undefined, { timeStyle: 'short' });
const when = s => `${day(s.to)}, ${CLOCK.formatRange(s.from, s.to)}`;
const many = (n, one) => `${n} ${one}${n === 1 ? '' : 's'}`;

function result(m) {
  const text = m.won == null ? 'Draw' : m.won ? 'Victory' : 'Defeat';
  return el('div', { className: `result ${text.toLowerCase()}` }, el('b', { textContent: [text, m.score?.join('–')].filter(Boolean).join(' ') }),
    m.map ? el('span', { textContent: m.map }) : null,
    m.kda ? el('span', { textContent: m.kda.join(' / '), title: 'Kills, deaths and assists' }) : null);
}
function sessionCard(s) {
  // The best play is the big picture, the others follow in the order they happened.
  const best = s.clips.toSorted((a, b) => rank(a) - rank(b) || !!isImage(a) - !!isImage(b))[0], others = s.clips.filter(i => i !== best);
  const room = others.length > 3 ? 4 : others.length > 1 ? 2 : 1, videos = s.clips.filter(i => i.kind === 'Clips'), pictures = s.clips.filter(isImage).length, records = s.clips.length - videos.length - pictures, left = others.length - room;
  const cards = best ? [best, ...others.slice(0, room)].map(i => card(i, s.clips)) : [];
  if (left > 0) cards.at(-1).querySelector('.thumb').append(el('span', { className: 'rest', textContent: `+${left + 1}` }));
  return el('section', { className: `session n${cards.length || (s.matches.length > 1 ? '' : 0)}` },
    el('div', { className: 'who' }, gameIcon(s.game), el('h2', {}, s.game, el('small', { textContent: [when(s), videos.length && many(videos.length, 'clip'), records && many(records, 'recording'), pictures && many(pictures, 'picture')].filter(Boolean).join(' · ') })),
      videos.length > 1 ? el('button', { className: 'soft', onclick: () => { openViewer(videos[0], videos); running = true; } }, icon('play'), 'Play all') : null),
    s.matches.length ? el('div', { className: 'results' }, ...s.matches.map(result)) : null,
    cards.length ? el('div', { className: 'strip' }, ...cards) : null);
}
/** What came since you last looked, to be sorted out one by one. */
function freshCard() {
  const list = items.filter(isNew).reverse();
  return list.length < 2 ? null : el('section', { className: 'fresh' },
    el('div', { className: 'stack' }, ...list.slice(-3).map(i => el('span', { className: 'thumb' }, picture(i)))),
    el('h2', {}, many(list.length, 'new clip'), el('small', { textContent: 'Watch them in a row, keep the good ones, delete the rest' })),
    el('button', { className: 'primary', textContent: 'Review', onclick: () => { reviewing = true; openViewer(list[0], list); } }),
    el('button', { className: 'icon', title: 'Mark all as seen', ariaLabel: 'Mark all as seen', onclick: () => { seeAll(); renderHome(); } }, icon('x')));
}
function renderHome() {
  seen.disconnect();
  more.disconnect();
  const all = sessions(), out = [], end = el('div');
  lit = all.find(s => s.clips.length)?.clips.at(-1).path;
  glow();
  if (!all.length) return $('view').replaceChildren(nothing());
  let left = limit;
  for (const s of all) {
    if (left <= 0) break;
    out.push(sessionCard(s));
    left -= 5;
  }
  $('view').replaceChildren(freshCard() ?? '', el('div', { className: 'home' }, ...out), end);
  if (out.length < all.length) more.observe(end);
}

// ---------- Stats: what the titles say, counted. Every bar leads to its clips. ----------

const TITLE = new RegExp(`^(?:${[...Object.keys(TAGS), 'Kill', 'Clip', 'Recording', 'Screenshot'].join('|')})\\b`);
/** "Triple Kill with AK-47 on Dust 2": the gun and the map. Titles of your own may mean anything. */
const gun = i => TITLE.test(i.name) ? / with (.+?)(?= on |$)/.exec(plain(i))?.[1] : null;
const map = i => TITLE.test(i.name) ? / on (.+)$/.exec(plain(i))?.[1] : null;
const plain = i => label(i).replace(/ ?#[\p{L}\d_-]+/gu, '').trim();

const find = (words, inGame = game) => { go(PAGES[0], inGame); $('search').value = words; show(); };
function renderStats() {
  const from = days && new Date().setHours(0, 0, 0, 0) - (days - 1) * 864e5;
  const list = items.filter(i => !isImage(i) && (!game || i.game === game) && i.time >= from), plays = list.filter(tag);
  const best = plays.toSorted(SORTS.best[1])[0], won = matches.filter(m => (!game || m.game === game) && m.time >= from);
  const tile = (name, value, note, run) => el(run ? 'button' : 'div', { className: 'tile', ...(run && { onclick: run }) }, el('small', { textContent: name }), el('b', { textContent: value }), el('small', { textContent: note }));

  const span = days || 30, today = new Date(), dates = Array.from({ length: span }, (_, n) => new Date(today.getFullYear(), today.getMonth(), today.getDate() - span + 1 + n, 12).getTime());
  const perDay = Map.groupBy(list, i => isoDay(i.time)), of = d => perDay.get(isoDay(d))?.length ?? 0, top = Math.max(1, ...dates.map(of));
  const says = (d, n = of(d)) => `${DAY.format(d)}: ${n} ${n === 1 ? 'clip' : 'clips'}`, read = el('output', { textContent: '' });
  const column = d => el('button', { ariaLabel: says(d), disabled: !of(d), onclick: () => find(isoDay(d)), onmouseenter: () => { read.textContent = says(d); }, onfocus: () => { read.textContent = says(d); } }, el('i', { style: `height:${of(d) / top * 100}%` }));

  const bars = (name, key, run, order) => {
    const counts = [...Map.groupBy(list.filter(key), key)].map(([k, l]) => [k, l.length]).sort(order ?? ((a, b) => b[1] - a[1])).slice(0, 8), most = Math.max(...counts.map(c => c[1]));
    return counts.length ? el('section', {}, el('h2', { textContent: name }), ...counts.map(([k, n]) =>
      el('button', { className: 'count', title: `Show ${k}`, onclick: () => run(k) }, el('span', { textContent: k }), el('i', {}, el('u', { style: `width:${n / most * 100}%` })), el('b', { textContent: n })))) : null;
  };
  $('view').replaceChildren(
    el('div', { className: 'head' }, el('h1', { textContent: game ? `${game} stats` : 'Stats' }), el('span', { className: 'gap' }),
      el('select', { ariaLabel: 'Time', onchange: e => { days = +e.target.value; renderStats(); } }, ...[[0, 'Any time'], [7, 'Last 7 days'], [30, 'Last 30 days']].map(([value, text]) => el('option', { value, textContent: text, selected: days === value })))),
    el('div', { className: 'tiles' },
      tile('Clips', list.length, bytes(list.reduce((a, i) => a + i.size, 0))),
      tile('Plays', plays.length, `${list.filter(i => ['PENTA', 'ACE', '4K'].includes(tag(i))).length} of them 4K or better`),
      matches.length ? tile('Wins', won.filter(m => m.won).length, `of ${won.length} ${won.length === 1 ? 'match' : 'matches'}`) : null,
      best ? tile('Best play', tag(best), `${label(best)}, ${ago(best.time)}`, () => { go(PAGES[0], game); openViewer(best); }) : tile('Best play', '–', 'No multi-kills yet'),
      tile('Days with clips', perDay.size, perDay.size ? `${(list.length / perDay.size).toFixed(1)} clips a day` : 'Nothing in this time')),
    el('section', { className: 'days' }, el('h2', {}, `Clips per day, last ${span} days`, read),
      el('div', { className: 'columns', onmouseleave: () => { read.textContent = ''; } }, el('small', { className: 'top', textContent: top }), ...dates.map(column)),
      el('div', { className: 'axis' }, ...[dates[0], dates[span >> 1], dates.at(-1)].map(d => el('small', { textContent: day(d) })))),
    el('div', { className: 'lists' },
      bars('Plays', tag, k => { go(PAGES[0], game); filter = k; show(); }, (a, b) => RANK.indexOf(a[0]) - RANK.indexOf(b[0])),
      game ? null : bars('Games', i => i.game, k => go(PAGES[0], k)),
      bars('Maps', map, k => find(k)), bars('Guns', gun, k => find(k))));
}

// ---------- Picking several clips ----------

const pickable = () => visible().filter(i => !isImage(i)).map(i => i.path);
/** upTo: also everything between the last one picked and this one. */
function pick(i, upTo) {
  if (isImage(i)) return;
  picked ??= [];
  const all = upTo ? pickable() : [], from = all.indexOf(picked.at(-1)), to = all.indexOf(i.path);
  if (from >= 0 && to >= 0) picked = [...new Set([...picked, ...(from < to ? all.slice(from, to + 1) : all.slice(to, from + 1).reverse())])];
  else picked = picked.includes(i.path) ? picked.filter(p => p !== i.path) : [...picked, i.path];
  if (page.test) renderLibrary(); else go(PAGES[0], '', picked); // from Home: more to choose from there
  renderPicked();
}
/** A day of the library: its plays, best first, and a button that picks them for a montage. */
function dayBar(name, list) {
  const plays = list.filter(i => !isImage(i) && tag(i)), of = t => plays.filter(i => tag(i) === t).length;
  return el('div', { className: 'day' }, el('h2', { textContent: name }),
    ...RANK.filter(of).map(t => el('span', { textContent: of(t) > 1 ? `${of(t)} × ${t}` : t })),
    plays.length > 1 && !picked ? el('button', { textContent: 'Make highlights', title: 'Picks the best plays of this day', onclick: () => highlights(plays) }) : null);
}
/** The ten best plays in the order they happened. */
function highlights(plays) {
  picked = plays.sort((a, b) => RANK.indexOf(tag(a)) - RANK.indexOf(tag(b))).slice(0, 10).sort((a, b) => a.time - b.time).map(i => i.path);
  renderLibrary();
  renderPicked();
}
let music = null;
$('picked-music').onclick = async () => {
  music = music ? null : await tauriDialog.open({ filters: [{ name: 'Music', extensions: ['mp3', 'wav', 'ogg', 'm4a', 'aac', 'flac', 'opus'] }] });
  renderPicked();
};
function renderPicked() {
  $('picked-music').textContent = music ? `Remove ${music.split(/[\\/]/).pop()}` : 'Add music…';
  $('picked').hidden = !picked;
  $('picked-count').textContent = picked?.length ? `${picked.length} selected` : localStorage.edit ? 'Click clips in the order you want them' : 'Click the clips you want';
  $('picked-montage').disabled = !(picked?.length > 1);
  $('picked-delete').disabled = $('picked-copy').disabled = $('picked-album').disabled = !picked?.length;
}
const unpick = () => { picked = null; renderLibrary(); renderPicked(); };
$('picked-cancel').onclick = unpick;
$('picked-all').onclick = () => { picked = pickable(); renderLibrary(); renderPicked(); };
$('picked-album').onclick = e => albumMenu(e, items.filter(i => picked.includes(i.path)));
$('picked-copy').onclick = () => copyAll(picked);
$('picked-delete').onclick = async () => {
  const paths = picked;
  try { for (const path of paths) await call('delete_item', { path }); deleted(paths); } finally { unpick(); refresh(); }
};
$('picked-montage').onclick = async e => {
  const b = e.currentTarget;
  b.disabled = true;
  b.textContent = 'Joining…';
  try {
    const path = await call('montage', { paths: picked, tight: $('picked-tight').checked, music });
    unpick();
    await refresh();
    toast('Montage saved to your library');
    const made = items.find(i => i.path === path);
    if (made && !$('viewer').open && page !== SETTINGS) openViewer(made);
  } finally { b.textContent = 'Make montage'; renderPicked(); }
};
$('search').oninput = () => {
  if ($('viewer').open) $('viewer').close();
  if (!page.test) { const text = $('search').value; go(PAGES[0]); $('search').value = text; }
  show();
};

// ---------- Things to do with a clip ----------

const isFavorite = i => config.favorites.includes(i.path);
async function favorite(i) {
  await save({ favorites: isFavorite(i) ? config.favorites.filter(p => p !== i.path) : [...config.favorites, i.path] });
  if (!$('viewer').open) refresh();
}
const reveal = i => call('reveal', { path: i.path });
const copyAll = async paths => { await call('copy_items', { paths }); toast(`${paths.length > 1 ? `${paths.length} files copied` : 'Copied'}. Paste in a folder, a chat or your editor.`); };
const copy = i => copyAll([i.path]);
const name = i => { openViewer(i); $('v-name').focus(); $('v-name').setSelectionRange(999, 999); };
const remove = async i => { await call('delete_item', { path: i.path }); deleted([i.path]); };
const deleted = paths => toast(paths.length > 1 ? `${paths.length} moved to the Recycle Bin` : 'Moved to the Recycle Bin', async () => { await call('restore_items', { paths }); refresh(); });

/** A new title, the date stays. Gives the new path. */
async function retitle(i, title) {
  const path = await call('rename_item', { path: i.path, name: title && title + (i.name.match(DATE)?.[0] ?? '') });
  if (isFavorite(i)) config = (await call('state')).config;
  return path;
}
async function putIn(list, tag, on) {
  const open = $('viewer').open && current;
  let path = open?.path;
  if (open) release();
  try {
    for (const i of list) if (ownTags(i).includes(tag) !== on) path = await retitle(i, on ? `${label(i)} ${tag}` : label(i).split(/\s+/).filter(w => w.toLowerCase() !== tag).join(' '));
    toast(`${on ? 'Added to' : 'Removed from'} ${albumName(tag)}`);
  } finally {
    if (picked) unpick();
    await refresh();
    if (open) openViewer(items.find(i => i.path === path) ?? open);
  }
}
/** The albums there are, with a check at those that hold all of these clips, and a line for a new one. */
function albumMenu(e, list) {
  const own = albumPages().map(a => { const on = list.every(a.test); return el('button', { role: 'menuitemcheckbox', ariaChecked: String(on), onclick: () => { $('menu').hidePopover(); putIn(list, a.id, !on); } }, icon(on ? 'check' : a.icon), a.name); });
  const name = el('input', { type: 'text', maxLength: 30, placeholder: 'New album', ariaLabel: 'New album' });
  name.onkeydown = k => {
    const tag = '#' + name.value.trim().toLowerCase().replace(/[^\p{L}\d_]+/gu, '-').replace(/^-|-$/g, '');
    if (k.key !== 'Enter' || tag === '#') return;
    $('menu').hidePopover();
    putIn(list, tag, true);
  };
  showMenu(e, ...own, name);
  if (!own.length) name.focus();
}

function openMenu(e, i) {
  e.preventDefault();
  e.stopPropagation();
  const entry = (name, text, run) => el('button', { role: 'menuitem', onclick: () => { $('menu').hidePopover(); run(i); } }, icon(name), text);
  showMenu(e,
    ...(isImage(i) ? [] : [entry('check', picked?.includes(i.path) ? 'Unselect' : 'Select', pick)]),
    entry('star', isFavorite(i) ? 'Remove favorite' : 'Favorite', favorite),
    entry('album', 'Add to album…', () => albumMenu(e, [i])),
    entry('text', 'Rename', name),
    entry('copy', 'Copy file', copy),
    entry('folder', 'Show in folder', reveal),
    entry('trash', 'Delete', async x => { await remove(x); refresh(); }));
}
function showMenu(e, ...entries) {
  const at = e.target.getBoundingClientRect(); // first: afterwards the button may be gone
  $('menu').replaceChildren(...entries);
  $('menu').showPopover();
  // A keyboard click has no pointer position: hang the menu on the button instead.
  const m = $('menu').getBoundingClientRect();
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

/** What "next" goes through when it is not the page behind the player. running: plays on by itself. */
let playlist = null, running = false, reviewing = false;

function openViewer(i, through = playlist) {
  playlist = through?.some(x => x.path === i.path) ? through : null;
  running &&= !!playlist;
  reviewing &&= !!playlist;
  current = i;
  see(i);
  const isVideo = !isImage(i);
  $('viewer').classList.toggle('image', !isVideo);
  $('viewer').classList.toggle('review', reviewing);
  $('v-name').value = label(i);
  $('v-info').textContent = [i.game, new Date(i.time).toLocaleString(undefined, { dateStyle: 'long', timeStyle: 'short' }), bytes(i.size)].join(' · ');
  $('v-close').lastElementChild.textContent = game || page.name;
  // What comes after this one, then what came before.
  const list = visible(), at = list.findIndex(x => x.path === i.path);
  const s = reviewing ? { clips: playlist, matches: [] } : sessions().find(s => s.clips.some(x => x.path === i.path)) ?? { clips: [], matches: [] }, played = reviewing || s.clips.length > 1 ? s.clips : [];
  const rest = [...list.slice(at + 1), ...list.slice(0, Math.max(at, 0))].filter(x => !played.includes(x)).slice(0, 40);
  const next = x => el('button', { className: 'next', title: x.name, ariaCurrent: String(x.path === i.path), onclick: () => openViewer(x) },
      el('span', { className: 'thumb' }, picture(x), isImage(x) ? null : el('span', { className: 'long', textContent: time(x.seconds) }), tag(x) ? el('span', { className: 'tag', textContent: tag(x) }) : null),
      el('span', {}, el('b', { textContent: plain(x) || label(x) }), played.includes(x) && !reviewing ? null : el('small', { textContent: x.game }), el('small', { textContent: ago(x.time) })));
  $('v-more').replaceChildren(
    ...(played.length + s.matches.length ? [el('div', { className: 'who' }, reviewing ? null : gameIcon(s.game), el('h2', {}, reviewing ? 'New clips' : s.game, el('small', { textContent: reviewing ? `${played.findIndex(x => x.path === i.path) + 1} of ${played.length}` : when(s) }))), ...s.matches.map(result), ...played.map(next)] : []),
    ...(rest.length ? [el('h2', { textContent: 'More clips' }), ...rest.map(next)] : []));
  document.querySelector('.v-side').scrollTop = 0;
  $('v-more').querySelector('[aria-current=true]')?.scrollIntoView({ block: 'nearest' });
  $('v-fav').classList.toggle('on', isFavorite(i));
  $('v-prev').disabled = !neighbor(-1);
  $('v-next').disabled = !neighbor(1);
  fill(false);
  Object.assign(view, { z: 1, x: 0, y: 0 });
  const src = `${convertFileSrc(i.path)}?${i.size}`; // a replaced file must not come from the cache
  video = isVideo ? el('video', { src, autoplay: true, poster: thumbs.get(i.path) ?? '', volume: localStorage.volume ?? 1 }) : null;
  const shown = video ?? el('img', { src, alt: i.name, draggable: false });
  shown.addEventListener(video ? 'loadedmetadata' : 'load', () => { if (current === i) fill(squeezed(shown) && localStorage.fill !== ''); });
  $('stage').replaceChildren(shown);
  drawZoom();
  strip = target = going = null;
  drawStrip();
  drawMoments([]);
  $('v-tracks').replaceChildren();
  quiet = false;
  $('v-text').value = '';
  $('v-replace').firstElementChild.checked = false;
  exportKind();
  if (video) {
    for (const e of ['play', 'pause', 'seeked', 'ratechange', 'volumechange', 'timeupdate']) video.addEventListener(e, follow);
    $('v-mute').classList.remove('on');
    $('v-speed').value = 1;
    range.start = 0;
    range.end = i.seconds;
    for (const id of ['t-seek', 't-start', 't-end']) $(id).max = i.seconds;
    video.onloadedmetadata = () => { if (Math.abs(range.end - i.seconds) < .01) drawTrim(); };
    video.onplay = () => { setIcon($('v-play'), 'pause'); tick(); };
    video.onpause = () => setIcon($('v-play'), 'play');
    video.onerror = () => toast(playsHevc ? 'This video cannot be played' : 'This may be a HEVC clip. To play it here, install HEVC Video Extensions from the Microsoft Store.');
    drawTrim();
    video.onseeked = () => { if (target !== going) video.currentTime = going = target; else { target = going = null; drawHead(); } };
    // Pictures along the timeline. Long recordings would take too long to scan.
    invoke('details', { path: i.path }).then(d => { if (current === i) { drawMoments(d.moments); drawTracks(d.tracks); } }, () => {});
    if (i.seconds < 300) invoke('filmstrip', { path: i.path }).then(p => {
      const img = new Image();
      img.onload = () => { if (current === i) { strip = img; drawStrip(); } };
      img.src = convertFileSrc(p);
    }, () => {});
  }
  // Not modal: the sidebar and the title bar stay in use.
  if (!$('viewer').open) $('viewer').show();
  paintRail();
  glow();
  $('player').focus();
  document.querySelector('.v-main').scrollTop = 0;
}

// ---------- Sounds: how loud each one is, also after recording ----------

let quiet = false;
/** volumes: one per track. players: the tracks as files, playing along with the silent video. Null: the clip as it is. */
let mix = null;
function drawTracks(names) {
  $('v-tracks').replaceChildren(...names.length ? [el('b', { textContent: 'Sounds' })] : [], ...names.map((name, n) =>
    el('label', {}, el('span', { textContent: name, title: name }), slider(name, 1, [0, 1, .05], percent, v => remix(names.length, n, v)))));
}
async function remix(count, n, v) {
  if (mix) { mix.volumes[n] = v; return follow(); }
  const mine = mix = { volumes: Array(count).fill(1), players: [] };
  mine.volumes[n] = v;
  try {
    const paths = await call('split_tracks', { path: current.path });
    if (mix !== mine) return;
    mine.players = paths.map(p => new Audio(convertFileSrc(p)));
    follow();
  } catch { if (mix === mine) { mix = null; drawTracks([]); } }
}
function follow() {
  if (!video) return;
  const { volumes, players } = mix ?? { players: [] };
  video.muted = quiet || players.length > 0;
  players.forEach((a, n) => {
    a.volume = volumes[n] * video.volume;
    a.muted = quiet;
    a.playbackRate = video.playbackRate;
    if (Math.abs(a.currentTime - video.currentTime) > .15) a.currentTime = video.currentTime;
    if (video.paused) a.pause(); else if (a.paused) a.play().catch(() => {});
  });
}

// ---------- Zoom: wheel or keys, drag to move ----------

/** z is the zoom, x and y the shift as a part of the stage, so a new window size changes nothing. */
const view = { z: 1, x: 0, y: 0 };
const bound = v => Math.min(Math.max(v, 1 - view.z), 0);
function zoom(z, x = .5, y = .5) {
  const by = Math.min(Math.max(z, 1), 8) / view.z;
  view.z *= by;
  if (view.z < 1.01) view.z = 1;
  view.x = bound(x - (x - view.x) * by); // what is under the pointer stays there
  view.y = bound(y - (y - view.y) * by);
  drawZoom();
}
function drawZoom() {
  const s = $('stage'), on = view.z > 1;
  s.firstChild.style.transform = on ? `translate(${view.x * 100}%, ${view.y * 100}%) scale(${view.z})` : '';
  s.classList.toggle('zoomed', on);
  $('z-reset').textContent = `${Math.round(view.z * 100)}%`;
  $('z-out').disabled = !on;
  $('v-crop').hidden = !on;
}
/** The visible part of the picture itself, without the black around it: x, y, width, height from 0 to 1. */
function crop() {
  const s = $('stage'), v = s.firstChild;
  if (view.z === 1 || !$('v-crop').firstChild.checked) return null;
  const wide = s.classList.contains('fill') ? 1 : (v.videoWidth / v.videoHeight) / (s.clientWidth / s.clientHeight);
  const axis = (size, shift) => {
    const from = (1 - size) / 2, a = Math.max((-shift / view.z - from) / size, 0), b = Math.min(((1 - shift) / view.z - from) / size, 1);
    return [a, b - a];
  };
  const [x, w] = axis(Math.min(wide, 1), view.x), [y, h] = axis(Math.min(1 / wide, 1), view.y);
  return [x, y, w, h];
}
$('stage').onwheel = e => {
  const r = $('stage').getBoundingClientRect();
  zoom(view.z * 1.0015 ** -e.deltaY, (e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height);
};
let dragged = false;
$('stage').onpointerdown = e => { dragged = false; if (e.button === 0) $('stage').setPointerCapture(e.pointerId); };
$('stage').onpointermove = e => {
  if (!(e.buttons & 1) || view.z === 1 || !(e.movementX || e.movementY)) return;
  dragged = true;
  view.x = bound(view.x + e.movementX / $('stage').clientWidth);
  view.y = bound(view.y + e.movementY / $('stage').clientHeight);
  drawZoom();
};
$('stage').onclick = () => { if (video && !dragged) playPause(); };
$('stage').ondblclick = () => { if (!dragged) fullScreen(); };
$('z-in').onclick = () => zoom(view.z * 1.4);
$('z-out').onclick = () => zoom(view.z / 1.4);
$('z-reset').onclick = () => zoom(1);

// ---------- Full screen: the controls lie over the picture and leave when nothing moves ----------

const fullScreen = () => document.fullscreenElement ? document.exitFullscreen() : $('player').requestFullscreen();
let idle;
function awake() {
  $('player').classList.remove('idle');
  clearTimeout(idle);
  idle = setTimeout(() => $('player').classList.toggle('idle', !!video && !video.paused && !$('hud').matches(':hover')), 2000);
}
$('player').onpointermove = awake;
document.onfullscreenchange = () => { $('v-full').classList.toggle('on', !!document.fullscreenElement); awake(); };

// ---------- Pictures and kills on the timeline ----------

const PICTURES = 24; // so many lie side by side in the file, see `thumbnail` in library.rs
let strip = null;
/** Pictures keep their shape, so how many fit depends on the width. The last one is cut off. */
function drawStrip() {
  const { clientWidth: width, clientHeight: height } = $('track');
  if (!strip || !width) return $('strip').replaceChildren();
  const ratio = $('stage').classList.contains('fill') ? 16 / 9 : strip.naturalWidth / PICTURES / strip.naturalHeight, w = height * ratio;
  $('strip').replaceChildren(...Array.from({ length: Math.ceil(width / w) }, (_, n) => {
    const nth = Math.min(Math.floor((n + .5) * w / width * PICTURES), PICTURES - 1);
    return el('i', { style: `width:${w}px;background-image:url("${strip.src}");background-position-x:${nth / (PICTURES - 1) * 100}%` });
  }));
}
/** Every label above its moment, moved aside where two would cover each other. */
function placeMoments() {
  const all = [...$('moments').children], width = $('moments').clientWidth, gap = 3, sizes = all.map(b => b.offsetWidth);
  const wish = all.map((b, n) => Math.min(Math.max(6 + b.dataset.at * (width - 12) - sizes[n] / 2, 0), width - sizes[n])), left = [...wish];
  for (let n = 1; n < all.length; n++) left[n] = Math.max(left[n], left[n - 1] + sizes[n - 1] + gap);
  for (let n = all.length - 1, end = width; n >= 0; n--) end = (left[n] = Math.min(left[n], end - sizes[n])) - gap;
  // shortcut: more labels than fit lie over each other, group them if long recordings need it.
  all.forEach((b, n) => { b.style.left = `${(left[0] < 0 ? wish : left)[n]}px`; });
}
new ResizeObserver(() => { drawStrip(); placeMoments(); }).observe($('track'));

let stops = [];
function drawMoments(list) {
  const order = Object.keys(EVENTS), best = [];
  for (const [ago, id] of list) {
    const at = current.seconds - ago, last = best.at(-1);
    if (at < 0 || !EVENTS[id]) continue;
    // One kill reports several events at once. The rarest names it.
    if (last && at - last.at < .3) { if (id !== 'death' && order.indexOf(id) > order.indexOf(last.id)) last.id = id; }
    else best.push({ at, id });
  }
  stops = best.map(b => Math.max(b.at - 2.5, 0));
  $('moments').replaceChildren(...best.map((b, n) => el('button', { className: b.id, title: `Jump to ${time(b.at)}`, 'data-at': b.at / current.seconds, onclick: () => jump(stops[n]) },
    b.id === 'kill' ? 'Kill' : EVENTS[b.id])));
  $('hits').replaceChildren(...best.map(b => el('i', { style: `left:calc(6px + ${b.at / current.seconds} * (100% - 12px))` })));
  placeMoments();
}
/** Where the video goes next. One jump at a time: a new one every time the mouse moves would show no picture until it stops. */
let target = null, going = null;
const position = () => target ?? video.currentTime;
const jump = to => {
  target = Math.min(Math.max(to, 0), current.seconds);
  if (!video.seeking) video.currentTime = going = target;
  drawHead();
};
const nextMoment = () => { if (stops.length) { jump(stops.find(s => s > position() + .1) ?? stops[0]); video.play(); } };

// Stands still while the timeline is dragged: reaching the end would start it over under the mouse.
let held = false;
function tick() {
  if (!video || held) return;
  const { ended } = video;
  if (ended || video.currentTime >= range.end) {
    // A trimmed clip repeats, so that the cut can be judged.
    if ((localStorage.next || running) && !range.start && range.end === current.seconds && neighbor(1) && !isImage(neighbor(1))) return move(1);
    video.currentTime = range.start;
    if (ended) video.play();
  }
  drawHead();
  if (!video.paused) requestAnimationFrame(tick);
}
function drawHead() {
  // The browser insets range thumbs by half their width; match that.
  const at = position() / current.seconds;
  $('head').style.left = `calc(6px + ${at} * (100% - 12px))`;
  $('t-seek').value = position();
  $('v-time').textContent = `${time(position())} / ${time(current.seconds)}`;
}
function drawTrim() {
  $('t-start').value = range.start;
  $('t-end').value = range.end;
  $('v-length').textContent = `${(range.end - range.start).toFixed(1)} s`;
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
const step = frames => { video.pause(); jump(position() + frames / config.fps); };
$('v-back').onclick = () => step(-1);
$('v-forward').onclick = () => step(1);
$('v-speed').onchange = e => { video.playbackRate = +e.target.value; };
$('v-frame').onclick = async () => { await call('save_frame', { path: current.path, at: video.currentTime, crop: crop() }); toast('Frame saved to Screenshots'); };
$('v-play').onclick = playPause;
$('t-seek').oninput = e => jump(+e.target.value);
$('t-seek').onpointerdown = () => { held = !video.paused; video.pause(); };
$('t-seek').onpointerup = $('t-seek').onpointercancel = () => { if (held) video?.play(); held = false; };
$('t-start').oninput = e => { video.pause(); range.start = Math.min(+e.target.value, range.end - .5); jump(range.start); drawTrim(); };
$('t-end').oninput = e => { video.pause(); range.end = Math.max(+e.target.value, range.start + .5); jump(range.end); drawTrim(); };
$('v-mute').onclick = () => { quiet = !quiet; $('v-mute').classList.toggle('on', quiet); follow(); };
$('v-volume').value = localStorage.volume ?? 1;
$('v-volume').oninput = e => { video.volume = localStorage.volume = e.target.value; if (quiet) $('v-mute').click(); paint(e.target); };
/** 5:4 to 16:10, which players stretch over a wide screen. Upright and very wide videos are meant to be that way. */
const squeezed = v => { const r = (v.videoWidth || v.naturalWidth) / (v.videoHeight || v.naturalHeight); return r > 1.2 && r < 1.7; };
const fill = on => { $('stage').classList.toggle('fill', on); drawStrip(); $('v-fit').classList.toggle('on', on); };
$('v-fit').onclick = () => {
  const on = !$('stage').classList.contains('fill');
  fill(on);
  if (squeezed($('stage').firstChild)) localStorage.fill = on ? 1 : ''; // the next ones too
};
$('v-full').onclick = fullScreen;
/** Theater: the clip gets the room of the list, and the sidebar only shows its icons. */
function paintRail() {
  document.body.classList.toggle('rail', !!(localStorage.rail || localStorage.wide && $('viewer').open));
  $('viewer').classList.toggle('wide', !!localStorage.wide);
  $('v-wide').classList.toggle('on', !!localStorage.wide);
}
$('v-wide').onclick = () => { localStorage.wide = localStorage.wide ? '' : 1; paintRail(); };
$('rail').onclick = () => { localStorage.rail = localStorage.rail ? '' : 1; paintRail(); };
paintRail();
const drawAuto = () => { $('v-auto').classList.toggle('on', !!localStorage.next); $('v-auto').ariaPressed = String(!!localStorage.next); };
$('v-auto').onclick = () => { localStorage.next = localStorage.next ? '' : 1; drawAuto(); };
drawAuto();
const leave = () => morph(current.path, () => $('viewer').close());
$('v-close').onclick = leave;
$('v-reveal').onclick = () => reveal(current);
$('v-album').onclick = e => albumMenu(e, [current]);
$('v-copy').onclick = () => copy(current);
$('v-fav').onclick = async () => { await favorite(current); $('v-fav').classList.toggle('on', isFavorite(current)); };
const neighbor = step => { const list = playlist ?? visible(); return list[list.findIndex(i => i.path === current.path) + step]; };
const move = step => { const next = neighbor(step); if (next) openViewer(next); };
$('v-prev').onclick = () => move(-1);
$('v-next').onclick = () => move(1);
$('v-keep').onclick = () => { if (neighbor(1)) move(1); else { leave(); toast('That was the last new clip'); } };
// The video keeps the file open on Windows: let go of it before the file moves.
const release = () => { for (const a of mix?.players ?? []) { a.pause(); a.removeAttribute('src'); } mix = null; if (video) { video.pause(); video.removeAttribute('src'); video.load(); video = null; } };
$('v-delete').onclick = async () => {
  const gone = current, next = neighbor(1) ?? (reviewing ? null : neighbor(-1));
  $('v-delete').disabled = true; // a second press would hit the same file
  release();
  try {
    await remove(gone);
    playlist = playlist?.filter(i => i.path !== gone.path) ?? null;
    await refresh();
    if (next) openViewer(next); else $('viewer').close();
  } catch { openViewer(gone); } finally { $('v-delete').disabled = false; }
};
$('v-name').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); e.target.blur(); } };
$('v-name').onchange = async () => {
  if ($('v-name').value.trim() === label(current)) return;
  const from = current;
  release();
  try {
    const path = await retitle(from, $('v-name').value.trim());
    await refresh();
    openViewer(items.find(i => i.path === path) ?? from);
  } catch { openViewer(from); }
};
/** A GIF cannot stand in for a video. */
const exportKind = () => { $('v-replace').hidden = $('v-format').value === 'gif'; $('v-export').textContent = replaces() ? 'Replace original' : 'Save copy'; };
const replaces = () => !$('v-replace').hidden && $('v-replace').firstElementChild.checked;
$('v-format').onchange = $('v-replace').onchange = exportKind;
$('v-export').onclick = async () => {
  const f = $('v-format').value, b = $('v-export'), from = current, replace = replaces();
  const options = { ...range, mute: quiet, volumes: mix?.volumes ?? null, vertical: f === 'vertical', slow: f === 'slow', gif: f === 'gif', maxMb: +f || null, crop: crop(), text: $('v-text').value.trim() };
  b.disabled = true;
  b.textContent = 'Saving…';
  if (replace) release();
  try {
    await call('export_item', { path: from.path, options, replace });
    toast(replace ? 'Replaced. The original is in the Recycle Bin.' : 'Copy saved to your library');
  } finally {
    b.disabled = false;
    if (replace) thumbs.delete(from.path);
    await refresh();
    if (replace && $('viewer').open && current === from) openViewer(items.find(i => i.path === from.path) ?? from);
    exportKind();
  }
};
$('viewer').onclose = () => { release(); if (document.fullscreenElement) document.exitFullscreen(); playlist = null; running = reviewing = false; paintRail(); glow(); $('stage').replaceChildren(); refresh(); };
/** Arrow keys walk over the cards. */
function browse(e) {
  const way = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -2, ArrowDown: 2 }[e.key];
  if (!way || !page.test && page !== HOME || e.target.matches('input, select, textarea') && !(e.key === 'ArrowDown' && e.target === $('search'))) return;
  const all = [...document.querySelectorAll('.clip')], at = all.indexOf(document.activeElement);
  let to = all[at + way];
  if (at < 0) to = all[0];
  else if (Math.abs(way) === 2) {
    // The nearest one in the next row, also when that row belongs to another day.
    const here = all[at].getBoundingClientRect(), below = r => (r.top - here.top) * way > 9;
    const rows = (way > 0 ? all.slice(at + 1, at + 40) : all.slice(Math.max(at - 40, 0), at).reverse()).map(c => [c, c.getBoundingClientRect()]).filter(([, r]) => below(r));
    to = rows.filter(([, r]) => Math.abs(r.top - rows[0][1].top) < 9).sort((a, b) => Math.abs(a[1].left - here.left) - Math.abs(b[1].left - here.left))[0]?.[0];
  }
  if (to) { e.preventDefault(); to.focus(); to.scrollIntoView({ block: 'nearest' }); }
}
document.onkeydown = e => {
  if (e.key === 'f' && e.ctrlKey || e.key === '/' && !e.target.matches('input, textarea')) { e.preventDefault(); $('search').select(); return; }
  if (e.key === 'b' && e.ctrlKey) { e.preventDefault(); return $('rail').click(); }
  if (e.key === 'a' && e.ctrlKey && !$('viewer').open && page.test && !e.target.matches('input')) { e.preventDefault(); return $('picked-all').click(); }
  if (!$('viewer').open && !$('menu').matches(':popover-open')) return browse(e);
  if (!$('viewer').open || $('menu').matches(':popover-open') || e.target.matches('#v-name, #v-text, #search, select')) return;
  if (e.key === 'Escape') return document.fullscreenElement ? document.exitFullscreen() : leave();
  const seek = { ArrowLeft: -5, ArrowRight: 5 }[e.key], frame = { ',': -1, '.': 1 }[e.key], way = { PageUp: -1, PageDown: 1 }[e.key];
  const size = { '+': 1.4, '=': 1.4, '-': 1 / 1.4, 0: 0 }[e.key];
  awake();
  if (e.ctrlKey || e.altKey) return;
  if (way) { e.preventDefault(); move(way); }
  else if (size != null) zoom(view.z * size);
  else if (e.key === 'f') fullScreen();
  else if (e.key === 't') $('v-wide').click();
  else if (e.key === 's') $('v-fav').click();
  else if (e.key === 'Enter' && reviewing && !e.target.matches('button')) $('v-keep').click();
  else if (e.key === 'Delete') $('v-delete').click();
  else if (!video) return;
  else if (e.key === ' ' && !e.target.matches('button')) { e.preventDefault(); playPause(); }
  else if (seek && !e.target.matches('#t-start, #t-end, #v-volume, #v-tracks input')) { e.preventDefault(); jump(position() + seek); }
  else if (frame) step(frame);
  else if (e.key === 'm') $('v-mute').click();
  else if (e.key === 'n') nextMoment();
};

// ---------- Settings ----------

const playsHevc = !!document.createElement('video').canPlayType('video/mp4; codecs="hvc1.1.6.L120.B0"');

let saving = Promise.resolve();
/** Writes one after the other: a slider sends many, and the last one has to win. */
function save(change) {
  const before = config;
  config = { ...config, ...change };
  const next = config;
  renderStatus();
  saving = saving.catch(() => {}).then(() => call('set_config', { config: next }))
    .catch(e => { config = { ...config, ...Object.fromEntries(Object.keys(change).map(k => [k, before[k]])) }; renderStatus(); if (page === SETTINGS) renderSettings(); throw e; });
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
const EVENTS = { kill: 'Every kill', headshot: 'Headshot', knife: 'Knife kill', double: '2K', triple: '3K', quad: '4K', ace: 'Ace', penta: 'Pentakill', mvp: 'MVP', win: 'Match win', death: 'Death', bookmark: 'Bookmark' };
// Names from the Riot Client: hurm is Team Deathmatch.
const MODES = { competitive: 'Competitive', unrated: 'Unrated', swiftplay: 'Swiftplay', spikerush: 'Spike Rush', deathmatch: 'Deathmatch', hurm: 'Team Deathmatch', other: 'Other modes' };

function estimate() {
  const out = $('estimate');
  if (!out) return;
  // Same formula as Config::bitrate.
  const rate = (config.hevc ? .7 : 1) * (config.height || status.height || 1080) ** 2 * 16 / 9 * 60 * (config.fps / 60) ** .7 * [.08, .16, .25][config.quality];
  const seconds = Math.max(config.seconds, config.hotkeys.long ? config.longSeconds : 0, config.cs2On || config.valorantOn || config.lolOn ? config.before + config.after + 60 : 0);
  const size = rate / 8 * seconds;
  out.textContent = `A ${span(config.seconds)} clip is about ${bytes(rate / 8 * config.seconds)}, an hour of recording ${bytes(rate / 8 * 3600)}. The buffer uses about ${bytes(size)} of ${size > 2 ** 30 ? 'disk space' : 'memory'}.`;
}

const chips = (key, names) => el('div', { className: 'chips' }, ...names.map(n => el('label', {},
  el('input', { type: 'checkbox', checked: config[key].includes(n), onchange: e => set({ [key]: e.target.checked ? [...config[key], n] : config[key].filter(x => x !== n) }) }),
  el('span', { textContent: EVENTS[n] ?? MODES[n] }))));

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
        else { set({ hotkeys: { ...config.hotkeys, [name]: key } }); }
      }
      done();
    };
  };
  return row(label, b);
}

const ACCENTS = { Amber: '#ffb81c', Red: '#ff6b5e', Pink: '#ff7ab6', Violet: '#a991ff', Blue: '#5fb0ff', Mint: '#3ddca0' };
const accent = () => localStorage.accent ?? ACCENTS.Amber;
const paintAccent = () => document.documentElement.style.setProperty('--tape', accent());
paintAccent();
const paintTools = () => document.body.classList.toggle('simple', !localStorage.edit);
paintTools();

const TABS = { Capture: ['library', 'Clips', 'Picture'], Hotkeys: ['text', 'Hotkeys', 'In the app'], Sound: ['sound', 'Sound'], 'Auto clips': ['flag', 'Auto clips'], Games: ['game', 'Games', 'Clip length in each game'], General: ['gear', 'General'] };
let tab = 'Capture';

async function renderSettings() {
  const v = $('view'), group = (...rows) => el('div', { className: 'group' }, ...rows), title = t => el('h2', { textContent: t });
  const top = v.scrollTop;
  const length = (label, key) => slider(label, Math.max(0, LENGTHS.findLastIndex(s => s <= config[key])), [0, LENGTHS.length - 1, 1], i => span(LENGTHS[i]), i => { set({ [key]: LENGTHS[i] }); estimate(); });
  const audio = el('div', { className: 'group' }), games = el('div', { className: 'group' }), lengths = el('div', { className: 'group' });

  const page = el('div', { className: 'settings' },
    title('Clips'),
    group(
      switchRow('Instant replay', 'enabled', 'Keeps the last moments ready to save'),
      row('Clip length', length('Clip length', 'seconds'), 'How far back the clip key reaches'),
      row('Long clip length', length('Long clip length', 'longSeconds'), 'For the second key, when the whole round was good'),
      switchRow('Record whole sessions', 'recordAll', 'From the start of a game until it closes, next to your clips. Takes a lot of disk space.'),
      row('Resolution', segment('Resolution', 'height', [[0, 'Match game'], [420, '420p'], [720, '720p'], [1080, '1080p'], [1440, '1440p'], [2160, '4K']])),
      row('Frame rate', segment('Frame rate', 'fps', [[15, '15'], [30, '30'], [60, '60'], [90, '90'], [120, '120']])),
      row('Quality', segment('Quality', 'quality', [[0, 'Smaller'], [1, 'Standard'], [2, 'Best']])),
      row('Format', segment('Format', 'hevc', [[false, 'H.264'], [true, 'HEVC']]), playsHevc ? 'HEVC files are about 30% smaller, but not every app and web site can play them' : 'HEVC files are about 30% smaller. To play them here, install HEVC Video Extensions from the Microsoft Store.'),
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
      row('Before the play', slider('Seconds before', config.before, [3, 60, 1], span, x => { set({ before: x }); estimate(); }), 'Counted from the first kill of a 2K, 3K, 4K or ace'),
      row('After the play', slider('Seconds after', config.after, [0, 20, 1], span, x => { set({ after: x }); estimate(); }), 'If the streak goes on later, the longer clip replaces the shorter one'),
      switchRow('Arcade modes in CS2 and League', 'arcade', 'Deathmatch, warmup, Arms Race, URF. Your clip key always works.'),
    ),
    el('div', { className: 'group' },
      row('Counter-Strike 2', toggle('Counter-Strike 2', config.cs2On, async on => {
        set({ cs2On: on });
        if (on && await call('setup_cs2').catch(() => false)) toast('Restart CS2 once to finish setup');
      }), 'Uses the official Game State Integration'),
      chips('cs2', Object.keys(EVENTS).filter(e => !['penta', 'bookmark'].includes(e)))),
    el('div', { className: 'group' },
      row('VALORANT', toggle('VALORANT', config.valorantOn, x => set({ valorantOn: x })), 'Sees your kills in the kill feed, which has to be visible. No name needed.'),
      chips('valorant', ['kill', 'double', 'triple', 'quad', 'ace', 'death']),
      row('Game modes', '', 'Auto clips only in these. Your clip key always works.'),
      chips('valorantModes', Object.keys(MODES))),
    el('div', { className: 'group' },
      row('League of Legends', toggle('League of Legends', config.lolOn, x => set({ lolOn: x })), 'Uses the official Live Client Data API'),
      chips('lol', ['kill', 'double', 'triple', 'quad', 'penta', 'win', 'death'])),

    title('Hotkeys'),
    group(hotkey('clip', 'Save clip'), hotkey('long', 'Save long clip'), hotkey('screenshot', 'Screenshot'), hotkey('record', 'Start or stop recording'), hotkey('bookmark', 'Bookmark a moment')),
    el('p', { className: 'note', textContent: 'Click a key, then press the new one, alone or with Ctrl, Alt or Shift. Backspace removes it, Esc cancels.' }),
    title('In the app'),
    group(...[['Search', 'Ctrl F'], ['Walk over the clips', '← → ↑ ↓'], ['Favorite', 'S'], ['Play or pause', 'Space'], ['5 seconds back or forward', '← →'], ['One frame back or forward', ', .'], ['Next kill or bookmark', 'N'], ['Full screen', 'F'], ['Zoom', '+ − 0'], ['Mute', 'M'], ['Theater', 'T'], ['Previous or next clip', 'PgUp PgDn'], ['Keep a new clip and go on', 'Enter'], ['Delete', 'Del'], ['Select all', 'Ctrl A'], ['Small sidebar', 'Ctrl B']]
      .map(([text, keys]) => row(text, el('span', { className: 'keys' }, ...keys.split(' ').map(k => el('kbd', { textContent: k }))), null))),

    title('Games'), games,
    title('Clip length in each game'), lengths,

    title('General'),
    group(
      row('Color', el('div', { className: 'colors', role: 'radiogroup', ariaLabel: 'Color' }, ...Object.entries(ACCENTS).map(([name, value]) =>
        el('input', { type: 'radio', name: 'accent', title: name, ariaLabel: name, checked: accent() === value, style: `--c:${value}`, onchange: () => { localStorage.accent = value; paintAccent(); } })))),
      row('Editing tools', toggle('Editing tools', !!localStorage.edit, v => { localStorage.edit = v ? 1 : ''; paintTools(); }), 'Trim, export, montage and sound mix in the app'),
      row('Folder', el('button', { className: 'soft', textContent: 'Change…', onclick: async () => {
        const folder = await tauriDialog.open({ directory: true, defaultPath: config.folder });
        if (folder) { await save({ folder }); await refresh(); renderSettings(); }
      } }), config.folder),
      row('Library size', el('button', { className: 'soft', textContent: 'Open folder', onclick: () => call('reveal', { path: null }) }), `${items.length} files, ${bytes(items.reduce((a, i) => a + i.size, 0))}`),
      row('Library limit', el('select', { ariaLabel: 'Library limit', onchange: e => {
        set({ maxGb: +e.target.value });
        if (+e.target.value && items.reduce((a, i) => a + i.size, 0) > e.target.value * 1e9) toast('Your library is bigger than that. The oldest files move to the Recycle Bin after your next clip.');
      } }, ...[0, 10, 25, 50, 100, 250, 500, 1000].map(n => el('option', { value: n, textContent: n ? `${n} GB` : 'No limit', selected: config.maxGb === n }))), 'Then the oldest clips and recordings move to the Recycle Bin. Never favorites or screenshots.'),
      row('Delete old clips', el('select', { ariaLabel: 'Delete old clips', onchange: e => {
        const n = +e.target.value, old = n ? items.filter(i => ['Clips', 'Recordings'].includes(i.kind) && !isFavorite(i) && i.time < Date.now() - n * 864e5).length : 0;
        set({ maxDays: n });
        if (old) toast(`${old} ${old === 1 ? 'clip is' : 'clips are'} older than that and will move to the Recycle Bin after your next clip.`);
      } }, ...[[0, 'Never'], [7, 'After 7 days'], [30, 'After 30 days'], [90, 'After 90 days'], [365, 'After a year']].map(([value, text]) => el('option', { value, textContent: text, selected: config.maxDays === value }))), 'Clips and recordings, to the Recycle Bin. Never favorites or screenshots.'),
      switchRow('Copy new clips', 'autoCopy', 'After your clip key, Ctrl+V puts the clip into a chat or your editor. Replaces what you copied before.'),
      switchRow('Sound when a clip is saved', 'sound', null, true),
      ...(config.sound ? [
        switchRow('Sound for auto clips', 'autoSound', 'Off: only when you press a key'),
        row('Sound effect', el('div', { className: 'slide' },
          el('button', { className: 'soft', textContent: 'Play', onclick: () => call('play_sound') }),
          config.soundName ? el('button', { className: 'soft', textContent: 'Reset', onclick: () => save({ soundName: '' }).then(renderSettings, () => {}) }) : '',
          el('button', { className: 'soft', textContent: 'Change…', onclick: async () => {
            const path = await tauriDialog.open({ filters: [{ name: 'Sound', extensions: ['mp3', 'wav', 'ogg', 'm4a', 'aac', 'flac', 'opus'] }] });
            if (!path) return;
            await call('set_sound', { path });
            await save({ soundName: path.split(/[\\/]/).pop() });
            renderSettings();
            call('play_sound');
          } })), config.soundName || 'Standard. Yours can be up to 5 seconds long.'),
      ] : []),
      switchRow('Message over the game', 'popup', 'Shows for two seconds what was saved. It is not visible in clips.'),
      switchRow('Open at login', 'autostart', 'Starts hidden in the tray'),
      row(`Version ${version}`, el('button', { className: 'soft', textContent: 'Check for updates', onclick: async e => {
        const b = e.currentTarget;
        b.disabled = true;
        try {
          const found = await call('check_update');
          b.textContent = found ? `Get ${found}` : 'Up to date';
          if (found) b.onclick = () => call('open_releases');
        } finally { b.disabled = false; }
      } }), 'Asks GitHub, and only when you press this'),
    ));
  // Everything after a heading belongs to it; show only the headings of the open tab.
  let section;
  for (const e of page.children) {
    if (e.matches('h2')) section = e.textContent;
    if (section) e.hidden = !TABS[tab].includes(section);
  }
  v.replaceChildren(el('div', { className: 'settings-page' }, el('div', { className: 'tabs', role: 'tablist' }, ...Object.keys(TABS).map(t => el('button', { role: 'tab', ariaSelected: String(t === tab), onclick: () => { tab = t; v.scrollTop = 0; renderSettings(); } }, icon(TABS[t][0]), t))), page));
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
      switchRow('Everything you hear', 'allAudio', 'Off: choose what goes into clips. Each one can still be turned down or off afterwards.', true),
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
    const known = [...new Set([...items.map(i => i.game), ...Object.keys(icons), ...Object.values(config.games), ...Object.keys(config.lengths)])].filter(g => g !== 'Desktop').sort();
    lengths.replaceChildren(...known.length ? known.map(g => row(el('span', { className: 'named' }, gameIcon(g), g), el('select', { ariaLabel: `Clip length in ${g}`, onchange: e => {
      const { [g]: _, ...rest } = config.lengths;
      set({ lengths: e.target.value ? { ...rest, [g]: +e.target.value } : rest });
    } }, ...[['', `Standard, ${span(config.seconds)}`], ...LENGTHS.map(s => [s, span(s)]), [0, 'Do not record']].map(([value, text]) => el('option', { value, textContent: text, selected: String(config.lengths[g] ?? '') === String(value) })))))
      : [row('Your games show up here after the first clip', '')]);
  };
  const loadDevices = async () => { devices = await call('devices'); drawDevices(devices); };
  drawDevices(devices);
  if (!devices.loaded) { devices.loaded = true; loadDevices(); }
}
let devices = { apps: [], mics: [], programs: [] };

// ---------- Status ----------

const AUTO = { 'Counter-Strike 2': 'cs2On', VALORANT: 'valorantOn', 'League of Legends': 'lolOn' };
const ENCODERS = { h264_nvenc: 'NVIDIA GPU', h264_amf: 'AMD GPU', h264_qsv: 'Intel GPU', h264_mf: 'GPU', libx264: 'CPU (no GPU encoder)' };
function renderStatus() {
  const s = status;
  const encoder = ENCODERS[s.encoder] ?? s.encoder, auto = AUTO[s.game];
  $('live').title = s.error ?? (s.buffering ? `Recorded by: ${encoder}` : '');
  $('live-icon').replaceChildren(...(s.game && icons[s.game] ? [gameIcon(s.game)] : []));
  $('deck').className = [s.buffering && 'on', s.recording && 'rec', s.error && 'bad'].filter(Boolean).join(' ');
  $('live-title').textContent = s.recording ? 'Recording' : s.game ?? (s.buffering ? 'Desktop' : config.enabled ? 'Waiting for a game' : 'Replay is off');
  $('live-text').textContent = s.error ?? (s.buffering ? !s.gpu ? encoder : auto ? `Auto clips ${config[auto] ? 'on' : 'off'}` : 'Clips with your key' : config.enabled ? 'Starts by itself' : 'Turn it on in Settings');
  $('live-key').textContent = config.hotkeys.clip ? keyName(config.hotkeys.clip) : 'Set key';
  $('tape').disabled = !s.buffering;
  for (const what of ['screenshot', 'bookmark']) document.querySelector(`[data-capture=${what}]`).disabled = !s.buffering;
  $('rec').disabled = !s.buffering && !s.recording;
  renderTape();
}

// ---------- Replay tape: the buffer, oldest on the left, now on the right ----------

let tape = { seconds: 0, keep: 60 };
async function renderTape() {
  if (!status.buffering || document.hidden) return;
  tape = await invoke('buffer');
  const { seconds, keep, clip, marks } = tape, at = s => `${s / keep * 100}%`;
  $('fill').style.width = at(Math.min(seconds, keep));
  $('reach').style.width = at(Math.min(seconds, clip)); // what the clip key would save
  $('tape').ariaLabel = `Clip the last ${span(clip)}`;
  const every = [5, 10, 15, 30, 60, 120].find(s => keep / s <= 6) ?? 300;
  $('ticks').replaceChildren(...Array.from({ length: Math.ceil(keep / every) - 1 }, (_, n) => (n + 1) * every)
    .filter(s => s < seconds).map(s => el('i', { style: `right:${at(s)}` })));
  $('marks').replaceChildren(...marks.filter(m => m.ago < seconds).map(m =>
    el('i', { className: `${m.id} ${m.ago / keep * $('tape').clientWidth < 64 ? 'flip' : ''}`, style: `right:${at(m.ago)}`, textContent: ['kill', 'headshot'].includes(m.id) ? '' : EVENTS[m.id] })));
  $('marks').getAnimations().forEach(a => a.cancel());
  // Drifts until the next look at the buffer. Not next to a game: that would draw all the time on the game's GPU.
  if (document.hasFocus()) $('marks').animate([{ translate: '0' }, { translate: `-${at(1)}` }], { duration: 1000, fill: 'forwards' });
}
setInterval(() => { if (status) renderTape(); }, 1000);
/** Seconds back under the pointer. */
const aimed = e => {
  const r = $('tape').getBoundingClientRect();
  return Math.min(Math.max((r.right - e.clientX) / r.width * tape.keep, 1), Math.max(tape.seconds, 1));
};
$('tape').onpointermove = e => {
  const s = aimed(e);
  $('aim').style.width = `${s / tape.keep * 100}%`;
  $('aim-text').textContent = `Clip last ${span(Math.round(s))}`;
};
// A keyboard click has no position: it does what the clip key does.
$('tape').onclick = e => e.detail ? call('clip_last', { seconds: aimed(e) }) : call('capture', { action: 'clip' });

for (const b of document.querySelectorAll('[data-capture]')) b.onclick = () => call('capture', { action: b.dataset.capture });
for (const b of document.querySelectorAll('[data-window]')) b.onclick = () => tauriWindow.getCurrentWindow()[b.dataset.window]();
$('live-key').onclick = () => { tab = 'Hotkeys'; go(SETTINGS); };
document.oncontextmenu = e => { if (!e.target.matches('input')) e.preventDefault(); };

listen('status', e => { status = e.payload; renderStatus(); });
listen('saved', async e => {
  const name = e.payload.split(/[\\/]/).pop().replace(/\.\w+$/, '');
  if (!$('viewer').open) await refresh();
  toast(`Saved: ${label({ name })}`, async () => { await refresh(); const i = items.find(i => i.path === e.payload); if (i) openViewer(i); }, 'Watch', items.find(i => i.path === e.payload));
});
listen('match', () => { if (!$('viewer').open) refresh(); });
listen('problem', e => toast(e.payload));
addEventListener('focus', () => { if (config && !$('viewer').open) refresh(); });

(async () => {
  ({ version, config, status } = await call('state'));
  renderStatus();
  go(HOME);
  // The window stays hidden until now. Nothing is on screen yet, so no animation frame would come.
  paint($('v-volume'));
  invoke('ready');
  await refresh();
})();
