const byId = (id) => document.getElementById(id);
const shell = byId('app-shell');
const scrim = byId('drawer-scrim');
const form = byId('search-form');
const queryInput = byId('query');
const clearQueryBtn = byId('clear-query');
const searchBtn = byId('search-button');
const gallery = byId('gallery');
const detailPane = byId('detail-pane');
const lightbox = byId('lightbox');
const activeChips = byId('active-chips');

const countFormat = new Intl.NumberFormat();
const dateFormat = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const updateTimeFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

const MOMENT_KIND = { seen: 'Seen', said: 'Said', on_screen: 'On screen' };
const VIEW_TITLE = {
  all: 'Library',
  image: 'Photos',
  video: 'Videos',
  transcripts: 'Speech & text',
};

const state = {
  view: 'all',
  person: '',
  place: '',
  dateFrom: '',
  dateTo: '',
  datePreset: '',
  similar: '',
  similarLabel: '',
  density: loadSetting('findstill-density', 'comfortable'),
  railCollapsed: loadSetting('findstill-rail', 'open') === 'collapsed',
  showAllPeople: false,
  showAllPlaces: false,
  people: [],
  places: [],
};

let searchController;
let searchRevision = 0;
let detailController;
let transcriptController;
let liveTimer = null;
let slowTimer = null;
let currentResults = [];
let selectedIndex = -1;
let selectedAsset = null;
let activeTile = null;
let lastIndexCount;
let hasLoadedOnce = false;

const GLIDE = { duration: 420, easing: 'cubic-bezier(.45,0,.55,1)' };
const SURFACE = { duration: 360, easing: 'cubic-bezier(.22,1,.36,1)', fill: 'backwards' };
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');

function loadSetting(key, fallback) {
  try { return localStorage.getItem(key) || fallback; } catch { return fallback; }
}
function saveSetting(key, value) {
  try { localStorage.setItem(key, value); } catch {}
}

function readableDate(value) {
  if (!value) return 'Date unknown';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? 'Date unknown' : dateFormat.format(date);
}

function readableUpdateTime(value) {
  if (!value) return '';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '' : `Updated ${updateTimeFormat.format(date)}`;
}

function formatDuration(seconds) {
  if (!Number.isFinite(seconds) || seconds <= 0) return '';
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h ? `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}` : `${m}:${String(s).padStart(2, '0')}`;
}

function formatElapsed(ms) {
  if (!Number.isFinite(ms)) return '';
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(2)} s`;
}

function localAssetUrl(value) {
  if (typeof value !== 'string') return '';
  try {
    const url = new URL(value, window.location.origin);
    return url.origin === window.location.origin && url.pathname.startsWith('/api/assets/') ? url.href : '';
  } catch {
    return '';
  }
}

async function request(url, options = {}) {
  const response = await fetch(url, { cache: 'no-store', ...options });
  let payload;
  try {
    payload = await response.json();
  } catch {
    throw new Error('The local service returned an unreadable response. Try again.');
  }
  if (!response.ok) {
    throw new Error(typeof payload?.detail === 'string' ? payload.detail : 'The local service could not finish this request.');
  }
  return payload;
}

// A still photo's matching text has no time, so every label treats the time as optional.
function momentLabel(moment) {
  return [moment.time_label, MOMENT_KIND[moment.kind] || moment.kind].filter(Boolean).join(' · ');
}

function stageLabel(asset) {
  if (asset.moment?.time_label) return `Frame at ${asset.moment.time_label}`;
  if (asset.moment?.kind === 'on_screen') return 'Text on photo';
  return asset.media_type === 'video' ? 'Video poster' : 'Local preview';
}

function errorText(error) {
  return error instanceof TypeError
    ? 'The local service is unreachable. Start Findstill and try again.'
    : error.message;
}

function momentIconSvg(kind) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.6');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  if (kind === 'said') {
    const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    p.setAttribute('d', 'M3 6.5v3M6 4v8M9 2.5v11M12 5v6M14.5 7v2');
    svg.append(p);
  } else if (kind === 'on_screen') {
    const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    p.setAttribute('d', 'M3 4.5h10M3 8h7M3 11.5h9');
    svg.append(p);
  } else {
    const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    p.setAttribute('d', 'M4.5 3.2 12.8 8 4.5 12.8Z');
    p.setAttribute('fill', 'currentColor');
    p.setAttribute('stroke', 'none');
    svg.append(p);
  }
  return svg;
}

function isoDate(d) {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

function applyDensity() {
  gallery.classList.toggle('is-compact', state.density === 'compact');
  document.querySelectorAll('[data-density]').forEach((btn) => {
    btn.setAttribute('aria-pressed', String(btn.dataset.density === state.density));
  });
}

function applyRailState() {
  shell.classList.toggle('rail-collapsed', state.railCollapsed);
}

let drawerReturnFocus = null;

function closeDrawer({ restoreFocus = false } = {}) {
  const wasOpen = shell.classList.contains('rail-open');
  shell.classList.remove('rail-open');
  syncScrim();
  if (wasOpen && restoreFocus && drawerReturnFocus?.isConnected) {
    drawerReturnFocus.focus();
  }
  drawerReturnFocus = null;
}

function openDrawer(trigger = null) {
  drawerReturnFocus = trigger || document.activeElement;
  shell.classList.add('rail-open');
  syncScrim();
  byId('collapse-rail')?.focus();
}

function syncScrim() {
  const narrow = window.innerWidth <= 900;
  const open = shell.classList.contains('rail-open') || (narrow && !detailPane.hidden);
  scrim.hidden = !open;
  byId('work').inert = open;
}

function syncViewControls() {
  document.querySelectorAll('.nav-button[data-view]').forEach((btn) => {
    if (btn.dataset.view === state.view) btn.setAttribute('aria-current', 'page');
    else btn.removeAttribute('aria-current');
  });
  document.querySelectorAll('.dock-btn[data-dock-view]').forEach((btn) => {
    if (btn.dataset.dockView === state.view) btn.setAttribute('aria-current', 'page');
    else btn.removeAttribute('aria-current');
  });
  document.querySelectorAll('.preset-chip').forEach((btn) => {
    btn.setAttribute('aria-pressed', String(btn.dataset.range === state.datePreset));
  });
  byId('clear-dates').hidden = !(state.dateFrom || state.dateTo);
  byId('clear-person').hidden = !state.person;
  byId('clear-place').hidden = !state.place;
  clearQueryBtn.hidden = queryInput.value.trim().length === 0;

  const filterCount = [state.person, state.place, state.dateFrom || state.dateTo].filter(Boolean).length;
  const badge = byId('dock-filter-badge');
  badge.textContent = String(filterCount);
  badge.hidden = filterCount === 0;

  renderActiveChips();
}

function renderActiveChips() {
  const chips = [];
  if (state.similar) chips.push({ label: `Similar to ${state.similarLabel}`, clear: () => { clearSimilar(); search({ animate: true }); } });
  if (state.person) chips.push({ label: state.person, clear: () => { state.person = ''; renderFacets(); search({ animate: true }); } });
  if (state.place) chips.push({ label: state.place, clear: () => { state.place = ''; renderFacets(); search({ animate: true }); } });
  if (state.dateFrom || state.dateTo) {
    const label = state.dateFrom && state.dateTo
      ? `${state.dateFrom} to ${state.dateTo}`
      : (state.dateFrom ? `From ${state.dateFrom}` : `Until ${state.dateTo}`);
    chips.push({ label, clear: () => { clearDates(); search({ animate: true }); } });
  }

  activeChips.replaceChildren();
  if (!chips.length) {
    activeChips.hidden = true;
    return;
  }
  for (const item of chips) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'filter-chip';
    const text = document.createElement('span');
    text.className = 'chip-label';
    text.textContent = item.label;
    const x = document.createElement('span');
    x.className = 'chip-x';
    x.setAttribute('aria-hidden', 'true');
    x.textContent = '×';
    btn.setAttribute('aria-label', `Remove filter ${item.label}`);
    btn.append(text, x);
    btn.addEventListener('click', item.clear);
    activeChips.append(btn);
  }
  if (chips.length > 1 || queryInput.value.trim()) {
    const reset = document.createElement('button');
    reset.type = 'button';
    reset.className = 'filter-chip reset-chip';
    reset.textContent = 'Reset all';
    reset.addEventListener('click', resetAll);
    activeChips.append(reset);
  }
  activeChips.hidden = false;
}

function visiblePersons(persons) {
  if (!Array.isArray(persons)) return [];
  return persons.filter((name) => typeof name === 'string' && name.trim() && name !== '_UNKNOWN_');
}

function normalizeFacetEntries(countsList, fallbackNames) {
  if (Array.isArray(countsList) && countsList.length) {
    return countsList
      .map((entry) => {
        if (Array.isArray(entry) && typeof entry[0] === 'string') {
          return { name: entry[0], count: Number.isFinite(entry[1]) ? entry[1] : null };
        }
        if (entry && typeof entry.name === 'string') {
          return { name: entry.name, count: Number.isFinite(entry.count) ? entry.count : null };
        }
        return null;
      })
      .filter((entry) => entry && entry.name.trim() && entry.name !== '_UNKNOWN_');
  }
  return (Array.isArray(fallbackNames) ? fallbackNames : [])
    .filter((name) => typeof name === 'string' && name.trim() && name !== '_UNKNOWN_')
    .map((name) => ({ name, count: null }));
}

function renderFacetList(kind) {
  const isPerson = kind === 'person';
  const items = isPerson ? state.people : state.places;
  const activeValue = isPerson ? state.person : state.place;
  const filterInput = byId(isPerson ? 'person-filter' : 'place-filter');
  const listEl = byId(isPerson ? 'person-list' : 'place-list');
  const moreBtn = byId(isPerson ? 'person-more' : 'place-more');
  const showAll = isPerson ? state.showAllPeople : state.showAllPlaces;

  filterInput.hidden = items.length <= 8;
  const needle = filterInput.value.trim().toLowerCase();
  const filtered = needle ? items.filter((item) => item.name.toLowerCase().includes(needle)) : items;
  const visible = needle || showAll ? filtered : filtered.slice(0, 7);

  listEl.replaceChildren();
  if (!filtered.length) {
    const empty = document.createElement('p');
    empty.className = 'rail-empty';
    empty.textContent = items.length ? 'No matches' : 'None yet';
    listEl.append(empty);
    moreBtn.hidden = true;
    return;
  }

  for (const item of visible) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'facet-btn';
    btn.setAttribute('aria-pressed', String(activeValue === item.name));
    const name = document.createElement('span');
    name.className = 'facet-name';
    name.textContent = item.name;
    btn.append(name);
    if (Number.isFinite(item.count)) {
      const count = document.createElement('span');
      count.className = 'facet-count';
      count.textContent = countFormat.format(item.count);
      btn.append(count);
    }
    btn.addEventListener('click', () => {
      if (isPerson) state.person = state.person === item.name ? '' : item.name;
      else state.place = state.place === item.name ? '' : item.name;
      renderFacetList(kind);
      closeDrawer();
      search({ animate: true });
    });
    listEl.append(btn);
  }

  if (!needle && filtered.length > 7) {
    moreBtn.hidden = false;
    moreBtn.textContent = showAll ? 'Show fewer' : `Show all ${countFormat.format(filtered.length)}`;
  } else {
    moreBtn.hidden = true;
  }
}

function renderFacets() {
  renderFacetList('person');
  renderFacetList('place');
}

function showSkeletons() {
  gallery.replaceChildren();
  for (let i = 0; i < 12; i++) {
    const tile = document.createElement('div');
    tile.className = 'skeleton';
    tile.setAttribute('aria-hidden', 'true');
    const frame = document.createElement('div');
    frame.className = 'photo-frame';
    const line1 = document.createElement('span');
    line1.className = 'skeleton-line';
    const line2 = document.createElement('span');
    line2.className = 'skeleton-line short';
    tile.append(frame, line1, line2);
    gallery.append(tile);
  }
}

function createTile(uuid) {
  const tile = document.createElement('button');
  tile.type = 'button';
  tile.className = 'photo-tile';
  tile.dataset.id = uuid;

  const frame = document.createElement('span');
  frame.className = 'photo-frame';
  const image = document.createElement('img');
  image.alt = '';
  image.decoding = 'async';
  const unavailable = document.createElement('span');
  unavailable.className = 'preview-unavailable';
  unavailable.textContent = 'Preview unavailable';
  unavailable.hidden = true;
  image.addEventListener('error', () => { image.hidden = true; unavailable.hidden = false; });
  const badge = document.createElement('span');
  badge.className = 'media-badge';
  badge.hidden = true;
  frame.append(image, unavailable, badge);

  const caption = document.createElement('span');
  caption.className = 'photo-caption';
  const primary = document.createElement('span');
  primary.className = 'photo-primary';
  const secondary = document.createElement('span');
  secondary.className = 'photo-secondary';
  caption.append(primary, secondary);

  tile.append(frame, caption);
  // The tile outlives a search, so its place in the results is looked up when it is pressed.
  tile.addEventListener('click', () => openDetailAt(currentResults.findIndex((item) => item.uuid === uuid), tile));
  return tile;
}

function updateTile(tile, asset, index) {
  const isVideo = asset.media_type === 'video';
  const dateLabel = readableDate(asset.date);
  tile.classList.toggle('is-selected', selectedAsset?.uuid === asset.uuid);
  tile.setAttribute('aria-label', `Inspect ${isVideo ? 'video' : 'photo'} from ${dateLabel}${asset.place ? `, ${asset.place}` : ''}`);

  const image = tile.querySelector('img');
  const thumb = localAssetUrl(asset.thumbnail_url);
  image.loading = index < 12 ? 'eager' : 'lazy';
  // An unchanged picture is left alone; one that failed before gets another try.
  if (!thumb || image.hidden || image.getAttribute('src') !== thumb) {
    image.hidden = !thumb;
    tile.querySelector('.preview-unavailable').hidden = Boolean(thumb);
    if (thumb) image.src = thumb;
    else image.removeAttribute('src');
  }

  const badge = tile.querySelector('.media-badge');
  badge.hidden = !isVideo && !asset.moment;
  badge.className = `media-badge${asset.moment?.kind ? ` kind-${asset.moment.kind}` : ''}`;
  if (!badge.hidden) {
    const label = document.createElement('span');
    label.textContent = asset.moment ? momentLabel(asset.moment) : (formatDuration(asset.duration) || 'Video');
    badge.replaceChildren(momentIconSvg(asset.moment?.kind || 'video'), label);
  }

  const primary = tile.querySelector('.photo-primary');
  const secondary = tile.querySelector('.photo-secondary');
  if (asset.moment?.snippet) {
    primary.textContent = `“${asset.moment.snippet}”`;
    secondary.textContent = [dateLabel, asset.place].filter(Boolean).join(' · ');
  } else {
    primary.textContent = asset.place || dateLabel;
    const people = visiblePersons(asset.persons).join(', ');
    secondary.textContent = asset.place ? [dateLabel, people].filter(Boolean).join(' · ') : (people || asset.filename || '');
  }
}

/** Puts the current results in the grid, keeping the tile of every asset that is still there. */
function renderTiles() {
  const existing = new Map([...gallery.querySelectorAll('.photo-tile')].map((tile) => [tile.dataset.id, tile]));
  const tiles = currentResults.map((asset, index) => {
    const tile = existing.get(asset.uuid) || createTile(asset.uuid);
    existing.delete(asset.uuid);
    updateTile(tile, asset, index);
    return tile;
  });
  const keep = new Set(tiles);
  for (const child of [...gallery.children]) if (!keep.has(child)) child.remove();
  tiles.forEach((tile, index) => {
    const occupant = gallery.children[index] || null;
    if (occupant === tile) return;
    // moveBefore, where the browser has it, also keeps focus and the decoded picture.
    if (tile.parentNode === gallery && gallery.moveBefore) gallery.moveBefore(tile, occupant);
    else gallery.insertBefore(tile, occupant);
  });
}

function scrollOffset() {
  return byId('work').scrollTop + window.scrollY;
}

/**
 * Runs `update`, then plays the change of order: a tile that was in sight glides from where it was to where it is now,
 * and one that was not rises on top. Nothing is written to a tile's own style, so a finished or cancelled motion leaves
 * nothing behind. A motion in progress whose destination still stands carries on; any other restarts from where it is seen.
 */
function reorderTiles(update) {
  const tilesInGrid = () => [...gallery.querySelectorAll('.photo-tile')];
  const stop = (tile) => tile.getAnimations().forEach((animation) => animation.cancel());
  if (reducedMotion.matches) {
    tilesInGrid().forEach(stop);
    update();
    return;
  }

  // Within one row of the window counts as in sight, so a tile can glide in over the edge.
  const inSight = (top, height) => top + height > -height && top < window.innerHeight + height;
  const origin = gallery.getBoundingClientRect();
  const scrolled = scrollOffset();
  const first = new Map();
  for (const tile of tilesInGrid()) {
    const seen = tile.getBoundingClientRect();
    const moving = tile.getAnimations().length > 0;
    first.set(tile, {
      left: tile.offsetLeft,
      top: tile.offsetTop,
      x: seen.left - origin.left + seen.width / 2,
      y: seen.top - origin.top + seen.height / 2,
      scale: moving ? seen.width / tile.offsetWidth : 1,
      opacity: moving ? Number(getComputedStyle(tile).opacity) : 1,
      inSight: inSight(seen.top, seen.height),
    });
  }

  update();

  // Offsets ignore transforms, so the destination reads true while a tile is still moving.
  const galleryTop = gallery.getBoundingClientRect().top;
  const scrollShift = scrollOffset() - scrolled;
  const last = tilesInGrid().map((tile) => ({
    tile, left: tile.offsetLeft, top: tile.offsetTop, width: tile.offsetWidth, height: tile.offsetHeight,
  }));
  const kept = new Set(last.map(({ tile }) => tile));
  for (const tile of first.keys()) if (!kept.has(tile)) stop(tile);

  let surfaced = 0;
  last.forEach(({ tile, left, top, width, height }, rank) => {
    const from = first.get(tile);
    if (from?.inSight) {
      if (from.left === left && from.top === top && scrollShift === 0) return;
      stop(tile);
      const dx = from.x - (left + width / 2);
      const dy = from.y - (top + height / 2) + scrollShift;
      if (Math.abs(dx) < 1 && Math.abs(dy) < 1 && from.opacity === 1) return;
      const layer = { zIndex: 1, backgroundColor: 'var(--paper)' };
      tile.animate([
        { ...layer, opacity: from.opacity, transform: `translate(${dx}px, ${dy}px) scale(${from.scale})` },
        { ...layer, opacity: 1, transform: 'none' },
      ], GLIDE);
      return;
    }
    stop(tile);
    if (!inSight(galleryTop + top, height)) return;
    // Higher ranks sit higher, and every surfacing tile sits above the gliding ones.
    const layer = { zIndex: 1 + last.length - rank, backgroundColor: 'var(--paper)' };
    tile.animate([
      { ...layer, opacity: 0, transform: 'translateY(18px) scale(0.965)' },
      { ...layer, opacity: 1, transform: 'none' },
    ], { ...SURFACE, delay: Math.min(surfaced * 16, 160) });
    surfaced += 1;
  });
}

function setView(view) {
  state.view = view;
  closeDrawer();
  search({ animate: true });
}

function clearSimilar() {
  state.similar = '';
  state.similarLabel = '';
}

function findSimilar() {
  if (!selectedAsset) return;
  clearTimeout(liveTimer);
  state.similar = selectedAsset.uuid;
  state.similarLabel = selectedAsset.place || selectedAsset.filename || 'selected item';
  queryInput.value = '';
  // On a narrow window the inspector covers the grid it is about to rearrange.
  if (window.innerWidth <= 900) {
    closeDetail();
    byId('results').focus({ preventScroll: true });
  }
  search({ animate: true, toTop: true });
}

function clearDates() {
  state.dateFrom = '';
  state.dateTo = '';
  state.datePreset = '';
  byId('date-from').value = '';
  byId('date-to').value = '';
}

function applyDatePreset(range) {
  if (state.datePreset === range) {
    clearDates();
    search({ animate: true });
    return;
  }
  const now = new Date();
  let from = '';
  let to = '';
  if (range === '30d') {
    const d = new Date(now);
    d.setDate(d.getDate() - 30);
    from = isoDate(d);
  } else if (range === 'year') {
    from = `${now.getFullYear()}-01-01`;
  } else if (range === 'prev-year') {
    const y = now.getFullYear() - 1;
    from = `${y}-01-01`;
    to = `${y}-12-31`;
  }
  state.datePreset = range;
  state.dateFrom = from;
  state.dateTo = to;
  byId('date-from').value = from;
  byId('date-to').value = to;
  closeDrawer();
  search({ animate: true });
}

async function search({ animate = false, toTop = false } = {}) {
  const q = queryInput.value.trim();
  // Words and a reference picture are two ways to ask; typing replaces the picture.
  if (q) clearSimilar();
  const similar = state.similar;
  syncViewControls();
  searchController?.abort();
  searchController = new AbortController();
  const revision = ++searchRevision;

  clearTimeout(slowTimer);
  byId('search-error').hidden = true;
  byId('empty-state').hidden = true;

  if (state.dateFrom && state.dateTo && state.dateFrom > state.dateTo) {
    byId('search-error-text').textContent = 'Start date must come before end date.';
    byId('search-error').hidden = false;
    byId('results-summary').textContent = '';
    currentResults = [];
    gallery.replaceChildren();
    gallery.setAttribute('aria-busy', 'false');
    searchBtn.classList.remove('is-busy');
    return;
  }

  const params = new URLSearchParams();
  if (q) params.set('q', q);
  if (similar) params.set('similar', similar);
  if (state.view === 'image' || state.view === 'video') params.set('media_type', state.view);
  if (state.view === 'transcripts') {
    params.set('media_type', 'video');
    params.set('has_text', '1');
  }
  if (state.person) params.set('person', state.person);
  if (state.place) params.set('place', state.place);
  if (state.dateFrom) params.set('date_from', state.dateFrom);
  if (state.dateTo) params.set('date_to', state.dateTo);
  params.set('limit', '60');

  byId('view-title').textContent = similar ? 'Similar' : q ? 'Matches' : (VIEW_TITLE[state.view] || 'Library');
  searchBtn.classList.add('is-busy');
  gallery.setAttribute('aria-busy', 'true');

  if (!hasLoadedOnce) {
    showSkeletons();
  } else {
    slowTimer = setTimeout(() => {
      if (revision === searchRevision) gallery.classList.add('is-updating');
    }, 160);
  }

  try {
    const payload = await request(`/api/search?${params}`, { signal: searchController.signal });
    if (revision !== searchRevision) return;
    hasLoadedOnce = true;
    currentResults = Array.isArray(payload.results) ? payload.results : [];
    const update = () => {
      renderTiles();
      if (toTop) {
        byId('work').scrollTop = 0;
        window.scrollTo(0, 0);
      }
    };
    if (animate) reorderTiles(update);
    else update();

    const total = Number.isFinite(payload.total) ? payload.total : currentResults.length;
    const elapsed = formatElapsed(payload.elapsed_ms);
    byId('results-summary').textContent = q || similar
      ? `${countFormat.format(currentResults.length)} of ${countFormat.format(total)} matches${elapsed ? ` · ${elapsed}` : ''}`
      : `${countFormat.format(currentResults.length)} of ${countFormat.format(total)} items${elapsed ? ` · ${elapsed}` : ''}`;

    byId('empty-state').hidden = currentResults.length > 0;
    byId('empty-title').textContent = lastIndexCount === 0 ? 'Index is getting started' : (similar ? 'Nothing similar found' : 'No matching moments');
    byId('empty-description').textContent = lastIndexCount === 0
      ? 'Photos appear as local previews finish indexing.'
      : (similar ? 'Clear a filter, or start from another photo or video.' : 'Try a broader description or clear a filter.');

    if (selectedAsset) {
      selectedIndex = currentResults.findIndex((item) => item.uuid === selectedAsset.uuid);
      syncSteppers();
    }
  } catch (error) {
    if (error.name === 'AbortError' || revision !== searchRevision) return;
    currentResults = [];
    gallery.replaceChildren();
    byId('results-summary').textContent = '';
    byId('search-error-text').textContent = errorText(error);
    byId('search-error').hidden = false;
  } finally {
    if (revision === searchRevision) {
      clearTimeout(slowTimer);
      gallery.classList.remove('is-updating');
      gallery.setAttribute('aria-busy', 'false');
      searchBtn.classList.remove('is-busy');
    }
  }
}

function updateSelectionRing() {
  gallery.querySelectorAll('.photo-tile.is-selected').forEach((el) => el.classList.remove('is-selected'));
  if (!selectedAsset) return;
  const match = gallery.querySelector(`.photo-tile[data-id="${CSS.escape(selectedAsset.uuid)}"]`);
  if (match) match.classList.add('is-selected');
}

function prefetchAdjacent(index) {
  for (const offset of [-1, 1]) {
    const neighbor = currentResults[index + offset];
    if (!neighbor) continue;
    const url = localAssetUrl(neighbor.moment?.frame_url || neighbor.preview_url || neighbor.thumbnail_url);
    if (url) {
      const img = new Image();
      img.decoding = 'async';
      img.src = url;
    }
  }
}

function metadataPair(label, content) {
  const pair = document.createElement('div');
  pair.className = 'metadata-pair';
  const term = document.createElement('dt');
  term.textContent = label;
  const def = document.createElement('dd');
  if (typeof content === 'string') def.textContent = content;
  else def.append(...content);
  pair.append(term, def);
  return pair;
}

function metaFilterLink(text, onClick) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'meta-link';
  btn.textContent = text;
  btn.addEventListener('click', onClick);
  return btn;
}

function setStagePreview(url, labelText, altText) {
  const image = byId('detail-image');
  image.alt = altText;
  const safe = localAssetUrl(url);
  image.hidden = !safe;
  byId('detail-preview-error').hidden = Boolean(safe);
  if (safe) image.src = safe;
  else image.removeAttribute('src');
  byId('detail-stage-chip').textContent = labelText;

  if (lightbox.open && safe) {
    byId('lb-image').src = safe;
    byId('lb-image').alt = altText;
    byId('lightbox-caption').textContent = `${selectedAsset?.filename || 'Preview'} · ${labelText}`;
  }
}

function renderDetail(asset) {
  const dateLabel = readableDate(asset.date);
  byId('detail-title').textContent = asset.place || dateLabel || asset.filename || 'Details';
  const isMoment = Boolean(asset.moment);
  const momentTime = asset.moment?.time_label || '';
  setStagePreview(
    asset.moment?.frame_url || asset.preview_url || asset.thumbnail_url,
    stageLabel(asset),
    `Preview of ${asset.place || asset.filename || 'selected item'}`
  );

  const callout = byId('moment-callout');
  if (isMoment) {
    callout.hidden = false;
    const kindEl = byId('moment-callout-kind');
    kindEl.textContent = MOMENT_KIND[asset.moment.kind] || asset.moment.kind;
    kindEl.className = `moment-pill kind-${asset.moment.kind || 'seen'}`;
    byId('moment-callout-time').textContent = momentTime ? `at ${momentTime}` : '';
    byId('moment-callout-time').hidden = !momentTime;
    const snip = byId('moment-callout-snippet');
    if (asset.moment.snippet) {
      snip.textContent = `“${asset.moment.snippet}”`;
      snip.hidden = false;
    } else {
      snip.hidden = true;
    }
  } else {
    callout.hidden = true;
  }

  const duration = formatDuration(asset.duration);
  const placeContent = asset.place
    ? [metaFilterLink(asset.place, () => { state.place = asset.place; renderFacets(); search({ animate: true }); })]
    : 'Not recorded';
  const cleanPeople = visiblePersons(asset.persons);
  const peopleContent = cleanPeople.length
    ? cleanPeople.map((name) => metaFilterLink(name, () => { state.person = name; renderFacets(); search({ animate: true }); }))
    : 'None tagged';

  const pairs = [
    metadataPair('Date', dateLabel),
    metadataPair('Place', placeContent),
    metadataPair('People', peopleContent),
    metadataPair('Media', asset.media_type === 'video' ? (duration ? `Video · ${duration}` : 'Video') : 'Photo'),
  ];
  if (asset.filename) {
    pairs.push(metadataPair('File', asset.filename));
  }
  if (Number.isFinite(asset.score)) {
    pairs.push(metadataPair('Rank', `${asset.score.toFixed(3)}`));
  }
  byId('detail-metadata').replaceChildren(...pairs);

  byId('detail-scope').textContent = momentTime
    ? `Photos opens videos at 0:00; scrub to ${momentTime}.`
    : 'Opens the exact original in Apple Photos.';

  syncSteppers();
}

// With the inspected item outside the results, "next" enters them at the first, as the arrow key does.
function syncSteppers() {
  const hasPrev = selectedIndex > 0;
  const hasNext = selectedIndex < currentResults.length - 1;
  byId('prev-asset').disabled = !hasPrev;
  byId('next-asset').disabled = !hasNext;
  byId('lb-prev').disabled = !hasPrev;
  byId('lb-next').disabled = !hasNext;
  if (lightbox.open) {
    if (!hasPrev && document.activeElement === byId('lb-prev')) byId('lb-next').focus();
    else if (!hasNext && document.activeElement === byId('lb-next')) byId('lb-prev').focus();
  }
  byId('detail-position').textContent = selectedIndex >= 0 ? `${selectedIndex + 1} / ${currentResults.length}` : '';
}

async function loadTranscript(asset) {
  transcriptController?.abort();
  const section = byId('transcript-section');
  const list = byId('transcript-list');
  const meta = byId('transcript-meta');
  if (asset.media_type !== 'video') {
    section.hidden = true;
    list.replaceChildren();
    return;
  }
  transcriptController = new AbortController();
  const controller = transcriptController;
  try {
    const data = await request(`/api/assets/${encodeURIComponent(asset.uuid)}/transcript`, { signal: controller.signal });
    if (controller !== transcriptController || detailPane.hidden) return;
    const segments = Array.isArray(data.segments) ? data.segments : [];
    if (!segments.length) {
      section.hidden = true;
      list.replaceChildren();
      return;
    }
    meta.textContent = [data.language, `${segments.length} ${segments.length === 1 ? 'moment' : 'moments'}`].filter(Boolean).join(' · ');
    list.replaceChildren();
    segments.forEach((seg) => {
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'transcript-row';
      if (asset.moment && Math.abs((seg.start ?? 0) - (asset.moment.time ?? -999)) < 1.5) {
        row.classList.add('is-active');
      }
      const time = document.createElement('span');
      time.className = 't-time';
      time.textContent = seg.time_label || formatDuration(seg.start) || '0:00';
      const body = document.createElement('span');
      body.className = 't-body';
      if (seg.kind === 'on_screen') {
        const tag = document.createElement('span');
        tag.className = 't-kind';
        tag.textContent = 'On screen';
        body.append(tag);
      }
      body.append(document.createTextNode(seg.text || ''));
      row.append(time, body);
      row.addEventListener('click', () => {
        list.querySelectorAll('.transcript-row.is-active').forEach((el) => el.classList.remove('is-active'));
        row.classList.add('is-active');
        if (seg.frame_url) {
          setStagePreview(seg.frame_url, `Frame at ${time.textContent}`, `Video frame at ${time.textContent}`);
        }
        selectedAsset = {
          ...selectedAsset,
          moment: { kind: seg.kind || 'said', time: seg.start ?? 0, time_label: time.textContent, snippet: seg.text, frame_url: seg.frame_url },
        };
        byId('detail-scope').textContent = `Photos opens videos at 0:00; scrub to ${time.textContent}.`;
      });
      list.append(row);
    });
    section.hidden = false;
  } catch (error) {
    if (error.name !== 'AbortError') section.hidden = true;
  }
}

async function openDetailAt(index, tile) {
  const asset = currentResults[index];
  if (!asset) return;
  detailController?.abort();
  detailController = new AbortController();
  const controller = detailController;
  selectedIndex = index;
  selectedAsset = asset;
  if (tile) activeTile = tile;

  byId('detail-error').hidden = true;
  byId('detail-loading').hidden = false;
  byId('open-photos').disabled = false;
  byId('open-photos').querySelector('span').textContent = 'Open in Photos';

  const wasClosed = detailPane.hidden;
  detailPane.hidden = false;
  shell.classList.add('has-detail');
  syncScrim();
  if (wasClosed && window.innerWidth <= 900) byId('close-detail')?.focus();
  updateSelectionRing();
  renderDetail(asset);
  prefetchAdjacent(index);
  loadTranscript(asset);

  try {
    const detail = await request(`/api/assets/${encodeURIComponent(asset.uuid)}`, { signal: controller.signal });
    if (controller !== detailController || detailPane.hidden) return;
    selectedAsset = {
      ...asset,
      ...detail,
      score: Number.isFinite(detail.score) ? detail.score : asset.score,
      moment: asset.moment,
      moments: asset.moments,
      thumbnail_url: asset.thumbnail_url,
    };
    renderDetail(selectedAsset);
  } catch (error) {
    if (error.name === 'AbortError' || controller !== detailController) return;
    byId('detail-error').textContent = `Could not refresh details. ${errorText(error)}`;
    byId('detail-error').hidden = false;
  } finally {
    if (controller === detailController) byId('detail-loading').hidden = true;
  }
}

function closeDetail() {
  if (lightbox.open) lightbox.close();
  detailController?.abort();
  transcriptController?.abort();
  const closedId = selectedAsset?.uuid || null;
  detailPane.hidden = true;
  shell.classList.remove('has-detail');
  selectedAsset = null;
  selectedIndex = -1;
  updateSelectionRing();
  syncScrim();
  const target = (closedId && gallery.querySelector(`.photo-tile[data-id="${CSS.escape(closedId)}"]`)) || (activeTile?.isConnected ? activeTile : null);
  target?.focus();
}

function openLightbox() {
  if (!selectedAsset) return;
  const img = byId('detail-image');
  if (img.hidden || !img.src) return;
  byId('lb-image').src = img.src;
  byId('lb-image').alt = img.alt;
  byId('lightbox-caption').textContent = `${selectedAsset.filename || 'Preview'} · ${byId('detail-stage-chip').textContent}`;
  if (!lightbox.open) lightbox.showModal();
}

async function openPhotos() {
  if (!selectedAsset) return;
  const button = byId('open-photos');
  const lbButton = byId('lb-open');
  const assetId = selectedAsset.uuid;
  button.disabled = true;
  lbButton.disabled = true;
  button.querySelector('span').textContent = 'Opening…';
  lbButton.textContent = 'Opening…';
  byId('detail-error').hidden = true;
  try {
    const time = Number.isFinite(selectedAsset.moment?.time) ? `?t=${encodeURIComponent(selectedAsset.moment.time)}` : '';
    const result = await request(`/api/assets/${encodeURIComponent(assetId)}/open${time}`, { method: 'POST' });
    if (result.ok !== true) throw new Error('Photos did not confirm the open request.');
    if (selectedAsset?.uuid === assetId && !detailPane.hidden) {
      const doneLabel = result.scrub_to ? `Opened · scrub to ${result.scrub_to}` : 'Opened in Photos';
      button.querySelector('span').textContent = doneLabel;
      lbButton.textContent = doneLabel;
    }
  } catch (error) {
    if (selectedAsset?.uuid === assetId && !detailPane.hidden) {
      byId('detail-error').textContent = `Could not open original. ${errorText(error)}`;
      byId('detail-error').hidden = false;
      button.querySelector('span').textContent = 'Open in Photos';
      lbButton.textContent = 'Open in Photos';
    }
  } finally {
    if (selectedAsset?.uuid === assetId) {
      button.disabled = false;
      lbButton.disabled = false;
    }
  }
}

async function refreshStatus() {
  try {
    const status = await request('/api/status');
    const indexed = Number.isFinite(status.indexed) ? status.indexed : 0;
    const total = Number.isFinite(status.library_total) ? status.library_total : 0;
    const vDone = status.video?.done || 0;
    const vTotal = status.video?.total || 0;
    const updateFailed = typeof status.error === 'string' && status.error.trim().length > 0;
    const isIndexing = Boolean(status.indexing || status.video?.indexing);

    const parts = [`${countFormat.format(indexed)} items`];
    if (vTotal > 0) parts.push(`${countFormat.format(vDone)} videos`);
    if (isIndexing) parts.push('Indexing…');
    else if (updateFailed) parts.push('Update failed');
    else if (total > 0 && indexed < total) parts.push(`of ${countFormat.format(total)}`);

    byId('index-status').textContent = parts.join(' · ');
    const dot = byId('status-dot');
    if (isIndexing) {
      dot.className = 'status-dot indexing';
      dot.hidden = false;
    } else if (updateFailed) {
      dot.className = 'status-dot error';
      dot.hidden = false;
    } else {
      dot.hidden = true;
    }
    byId('refresh-status').hidden = true;
    byId('index-detail').textContent = [
      typeof status.model === 'string' && status.model ? status.model.split('/').pop() : '',
      status.device,
      readableUpdateTime(status.indexed_at),
    ].filter(Boolean).join(' · ');

    if (!byId('count-all').textContent && indexed > 0) {
      byId('count-all').textContent = countFormat.format(indexed);
    }

    const firstAvailable = lastIndexCount === 0 && indexed > 0;
    lastIndexCount = indexed;
    if (firstAvailable && hasLoadedOnce && !queryInput.value && detailPane.hidden) search();
  } catch {
    byId('index-status').textContent = 'Service offline';
    const dot = byId('status-dot');
    dot.className = 'status-dot error';
    dot.hidden = false;
    byId('refresh-status').hidden = false;
  }
}

async function loadOptions() {
  try {
    const options = await request('/api/options');
    state.people = normalizeFacetEntries(options.person_counts, options.persons);
    state.places = normalizeFacetEntries(options.place_counts, options.places);
    renderFacets();

    const c = options.counts;
    if (c && typeof c === 'object') {
      const total = c.total;
      const images = Number.isFinite(c.image) ? c.image : c.images;
      const videos = Number.isFinite(c.video) ? c.video : c.videos;
      const withText = c.with_text;
      if (Number.isFinite(total)) byId('count-all').textContent = countFormat.format(total);
      if (Number.isFinite(images)) byId('count-image').textContent = countFormat.format(images);
      if (Number.isFinite(videos)) byId('count-video').textContent = countFormat.format(videos);
      if (Number.isFinite(withText)) byId('count-transcripts').textContent = countFormat.format(withText);
    }
    byId('options-error').hidden = true;
  } catch (error) {
    byId('options-error').textContent = `Could not load filters. ${errorText(error)}`;
    byId('options-error').hidden = false;
  }
}

function resetAll() {
  queryInput.value = '';
  state.view = 'all';
  state.person = '';
  state.place = '';
  clearSimilar();
  clearDates();
  renderFacets();
  search({ animate: true });
}

// Navigation & rail bindings
document.querySelectorAll('.nav-button[data-view]').forEach((btn) => {
  btn.addEventListener('click', () => setView(btn.dataset.view));
});
document.querySelectorAll('.dock-btn[data-dock-view]').forEach((btn) => {
  btn.addEventListener('click', () => setView(btn.dataset.dockView));
});
byId('dock-filters').addEventListener('click', (event) => {
  if (shell.classList.contains('rail-open')) closeDrawer({ restoreFocus: true });
  else openDrawer(event.currentTarget);
});

byId('brand-home').addEventListener('click', (event) => {
  event.preventDefault();
  resetAll();
  closeDrawer();
});
document.querySelector('.phone-brand').addEventListener('click', (event) => {
  event.preventDefault();
  resetAll();
});

byId('collapse-rail').addEventListener('click', () => {
  if (window.innerWidth <= 900) {
    closeDrawer({ restoreFocus: true });
    return;
  }
  state.railCollapsed = !state.railCollapsed;
  saveSetting('findstill-rail', state.railCollapsed ? 'collapsed' : 'open');
  applyRailState();
});
byId('show-rail').addEventListener('click', (event) => {
  if (window.innerWidth <= 900) {
    openDrawer(event.currentTarget);
    return;
  }
  state.railCollapsed = false;
  saveSetting('findstill-rail', 'open');
  applyRailState();
});
scrim.addEventListener('click', () => {
  if (shell.classList.contains('rail-open')) closeDrawer({ restoreFocus: true });
  else if (!detailPane.hidden && window.innerWidth <= 900) closeDetail();
});

document.querySelectorAll('[data-density]').forEach((btn) => {
  btn.addEventListener('click', () => {
    state.density = btn.dataset.density;
    saveSetting('findstill-density', state.density);
    applyDensity();
  });
});

document.querySelectorAll('.preset-chip').forEach((btn) => {
  btn.addEventListener('click', () => applyDatePreset(btn.dataset.range));
});
byId('date-from').addEventListener('change', (e) => {
  state.dateFrom = e.target.value;
  state.datePreset = '';
  search({ animate: true });
});
byId('date-to').addEventListener('change', (e) => {
  state.dateTo = e.target.value;
  state.datePreset = '';
  search({ animate: true });
});
byId('clear-dates').addEventListener('click', () => { clearDates(); search({ animate: true }); });
byId('clear-person').addEventListener('click', () => { state.person = ''; renderFacets(); search({ animate: true }); });
byId('clear-place').addEventListener('click', () => { state.place = ''; renderFacets(); search({ animate: true }); });

byId('person-filter').addEventListener('input', () => renderFacetList('person'));
byId('place-filter').addEventListener('input', () => renderFacetList('place'));
byId('person-more').addEventListener('click', () => { state.showAllPeople = !state.showAllPeople; renderFacetList('person'); });
byId('place-more').addEventListener('click', () => { state.showAllPlaces = !state.showAllPlaces; renderFacetList('place'); });

// Search composer with smooth live debounce
form.addEventListener('submit', (event) => {
  event.preventDefault();
  clearTimeout(liveTimer);
  search({ animate: true });
});
queryInput.addEventListener('input', () => {
  syncViewControls();
  clearTimeout(liveTimer);
  liveTimer = setTimeout(() => search({ animate: true }), 160);
});
clearQueryBtn.addEventListener('click', () => {
  queryInput.value = '';
  queryInput.focus();
  clearTimeout(liveTimer);
  search({ animate: true });
});

byId('empty-reset').addEventListener('click', resetAll);
byId('retry-search').addEventListener('click', () => search({ animate: false }));
byId('refresh-status').addEventListener('click', () => { refreshStatus(); loadOptions(); });

// Inspector & lightbox controls
byId('close-detail').addEventListener('click', closeDetail);
byId('prev-asset').addEventListener('click', () => { if (selectedIndex > 0) openDetailAt(selectedIndex - 1); });
byId('next-asset').addEventListener('click', () => { if (selectedIndex < currentResults.length - 1) openDetailAt(selectedIndex + 1); });
byId('detail-stage-btn').addEventListener('click', openLightbox);
byId('expand-lightbox').addEventListener('click', openLightbox);
byId('open-photos').addEventListener('click', openPhotos);
byId('lb-open').addEventListener('click', openPhotos);
byId('similar-btn').addEventListener('click', findSimilar);
byId('lb-close').addEventListener('click', () => lightbox.close());
byId('lb-prev').addEventListener('click', () => { if (selectedIndex > 0) openDetailAt(selectedIndex - 1); });
byId('lb-next').addEventListener('click', () => { if (selectedIndex < currentResults.length - 1) openDetailAt(selectedIndex + 1); });
lightbox.addEventListener('click', (event) => {
  if (event.target === lightbox || event.target.classList.contains('lightbox-stage')) lightbox.close();
});
byId('detail-image').addEventListener('error', () => {
  byId('detail-image').hidden = true;
  byId('detail-preview-error').hidden = false;
});

// Keyboard shortcuts
document.addEventListener('keydown', (event) => {
  const typing = /INPUT|SELECT|TEXTAREA/.test(document.activeElement?.tagName || '');
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
    event.preventDefault();
    queryInput.focus();
    queryInput.select();
    return;
  }
  if (event.key === 'Escape') {
    if (lightbox.open) { lightbox.close(); return; }
    if (shell.classList.contains('rail-open')) { closeDrawer({ restoreFocus: true }); return; }
    if (!detailPane.hidden) { closeDetail(); return; }
    return;
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return;
  if (typing) return;

  if (event.key === '/') {
    event.preventDefault();
    queryInput.focus();
    queryInput.select();
  } else if (event.key === '[') {
    event.preventDefault();
    byId(state.railCollapsed ? 'show-rail' : 'collapse-rail').click();
  } else if (!detailPane.hidden) {
    if ((event.key === 'ArrowLeft' || event.key === 'k') && selectedIndex > 0) {
      event.preventDefault();
      openDetailAt(selectedIndex - 1);
    } else if ((event.key === 'ArrowRight' || event.key === 'j') && selectedIndex < currentResults.length - 1) {
      event.preventDefault();
      openDetailAt(selectedIndex + 1);
    } else if (event.key.toLowerCase() === 'f') {
      event.preventDefault();
      if (lightbox.open) lightbox.close();
      else openLightbox();
    }
  }
});

window.addEventListener('resize', syncScrim);
document.addEventListener('visibilitychange', () => { if (!document.hidden) refreshStatus(); });
setInterval(() => { if (!document.hidden) refreshStatus(); }, 10000);

applyDensity();
applyRailState();
refreshStatus();
loadOptions();
search({ animate: false });
