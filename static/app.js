const byId = (id) => document.getElementById(id);
const form = byId('search-form');
const queryInput = byId('query');
const clearQueryBtn = byId('clear-query');
const mediaInput = byId('media-type');
const filtersToggle = byId('filters-toggle');
const filtersPanel = byId('filters-panel');
const filterCountBadge = byId('filter-count');
const clearFiltersBtn = byId('clear-filters');
const gallery = byId('gallery');
const dialog = byId('detail-dialog');

const countFormat = new Intl.NumberFormat();
const dateFormat = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const updateTimeFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

let searchController;
let searchRevision = 0;
let detailController;
let transcriptController;
let currentResults = [];
let selectedIndex = -1;
let selectedAsset = null;
let activeTile = null;
let lastIndexCount;
let hasSearched = false;

const MOMENT_KIND = { seen: 'Seen', said: 'Said', on_screen: 'On screen' };

function readableDate(value) {
  if (!value) return 'Date unknown';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? 'Date unknown' : dateFormat.format(date);
}

function readableUpdateTime(value) {
  if (!value) return 'Not updated yet';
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
    throw new Error(typeof payload.detail === 'string' ? payload.detail : 'The local service could not finish this request.');
  }
  return payload;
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

function updateControlsState() {
  const hasQuery = queryInput.value.trim().length > 0;
  clearQueryBtn.hidden = !hasQuery;
  const activeFilters = ['person', 'place', 'date-from', 'date-to'].filter((id) => byId(id).value.trim() !== '').length;
  filterCountBadge.textContent = String(activeFilters);
  filterCountBadge.hidden = activeFilters === 0;
  const hasAny = hasQuery || activeFilters > 0 || mediaInput.value !== '';
  clearFiltersBtn.hidden = !hasAny;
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

function assetTile(asset, index) {
  const tile = document.createElement('button');
  tile.type = 'button';
  tile.className = 'photo-tile';
  tile.dataset.id = asset.uuid;
  const dateLabel = readableDate(asset.date);
  tile.setAttribute('aria-label', `Inspect ${asset.media_type === 'video' ? 'video' : 'photo'} from ${dateLabel}${asset.place ? `, ${asset.place}` : ''}`);

  const frame = document.createElement('span');
  frame.className = 'photo-frame';

  const image = document.createElement('img');
  image.alt = '';
  image.loading = index < 12 ? 'eager' : 'lazy';
  image.decoding = 'async';

  const unavailable = document.createElement('span');
  unavailable.className = 'preview-unavailable';
  unavailable.textContent = 'Preview unavailable';
  unavailable.hidden = true;

  image.addEventListener('error', () => { image.hidden = true; unavailable.hidden = false; });
  const thumb = localAssetUrl(asset.thumbnail_url);
  if (thumb) image.src = thumb;
  else { image.hidden = true; unavailable.hidden = false; }
  frame.append(image, unavailable);

  if (asset.media_type === 'video') {
    const badge = document.createElement('span');
    badge.className = `media-badge${asset.moment?.kind ? ` kind-${asset.moment.kind}` : ''}`;
    badge.append(momentIconSvg(asset.moment?.kind || 'video'));
    const label = document.createElement('span');
    if (asset.moment) {
      label.textContent = `${asset.moment.time_label} · ${MOMENT_KIND[asset.moment.kind] || asset.moment.kind}`;
    } else {
      label.textContent = formatDuration(asset.duration) || 'Video';
    }
    badge.append(label);
    frame.append(badge);
  }

  const caption = document.createElement('span');
  caption.className = 'photo-caption';

  const primary = document.createElement('span');
  primary.className = 'photo-primary';
  const secondary = document.createElement('span');
  secondary.className = 'photo-secondary';

  if (asset.moment?.snippet) {
    primary.textContent = `“${asset.moment.snippet}”`;
    secondary.textContent = [dateLabel, asset.place].filter(Boolean).join(' · ');
  } else {
    primary.textContent = asset.place || dateLabel;
    const people = Array.isArray(asset.persons) && asset.persons.length ? asset.persons.join(', ') : '';
    secondary.textContent = asset.place ? [dateLabel, people].filter(Boolean).join(' · ') : (people || asset.filename || '');
  }

  caption.append(primary, secondary);
  tile.append(frame, caption);
  tile.addEventListener('click', () => openDetailAt(index, tile));
  return tile;
}

async function search() {
  updateControlsState();
  searchController?.abort();
  searchController = new AbortController();
  const revision = ++searchRevision;

  const data = new FormData(form);
  const from = String(data.get('date_from') || '');
  const to = String(data.get('date_to') || '');
  byId('search-error').hidden = true;
  byId('empty-state').hidden = true;

  if (from && to && from > to) {
    byId('search-error-text').textContent = 'Start date must come before end date.';
    byId('search-error').hidden = false;
    byId('results-summary').textContent = '';
    currentResults = [];
    gallery.replaceChildren();
    gallery.setAttribute('aria-busy', 'false');
    byId('search-button').textContent = 'Search';
    return;
  }

  const params = new URLSearchParams();
  for (const [key, value] of data) {
    if (String(value).trim()) params.set(key, String(value).trim());
  }
  params.set('limit', '60');
  hasSearched = true;
  const q = params.get('q') || '';
  byId('results-title').textContent = q ? 'Matches' : 'Recent';
  byId('results-summary').textContent = 'Searching…';
  byId('search-button').textContent = 'Searching…';
  gallery.setAttribute('aria-busy', 'true');
  showSkeletons();

  try {
    const payload = await request(`/api/search?${params}`, { signal: searchController.signal });
    if (revision !== searchRevision) return;
    currentResults = Array.isArray(payload.results) ? payload.results : [];
    gallery.replaceChildren(...currentResults.map(assetTile));
    const total = Number.isFinite(payload.total) ? payload.total : currentResults.length;
    const elapsed = formatElapsed(payload.elapsed_ms);
    byId('results-summary').textContent = q
      ? `${countFormat.format(currentResults.length)} of ${countFormat.format(total)}${elapsed ? ` · ${elapsed}` : ''}`
      : `${countFormat.format(currentResults.length)} of ${countFormat.format(total)} items${elapsed ? ` · ${elapsed}` : ''}`;
    byId('empty-state').hidden = currentResults.length > 0;
    byId('empty-title').textContent = lastIndexCount === 0 ? 'Index is getting started' : 'No matching moments';
    byId('empty-description').textContent = lastIndexCount === 0
      ? 'Photos appear as local previews finish indexing.'
      : 'Try a broader description or clear a filter.';
  } catch (error) {
    if (error.name === 'AbortError' || revision !== searchRevision) return;
    currentResults = [];
    gallery.replaceChildren();
    byId('results-summary').textContent = '';
    byId('search-error-text').textContent = errorText(error);
    byId('search-error').hidden = false;
  } finally {
    if (revision === searchRevision) {
      gallery.setAttribute('aria-busy', 'false');
      byId('search-button').textContent = 'Search';
    }
  }
}

function metadataPair(label, value) {
  const pair = document.createElement('div');
  pair.className = 'metadata-pair';
  const term = document.createElement('dt');
  term.textContent = label;
  const def = document.createElement('dd');
  def.textContent = value;
  pair.append(term, def);
  return pair;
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
}

function renderDetail(asset) {
  byId('detail-title').textContent = asset.filename || 'Details';
  const isMoment = Boolean(asset.moment);
  setStagePreview(
    asset.moment?.frame_url || asset.preview_url || asset.thumbnail_url,
    isMoment ? `Frame at ${asset.moment.time_label}` : (asset.media_type === 'video' ? 'Video poster' : 'Local preview'),
    `Preview of ${asset.filename || 'selected item'}`
  );

  const callout = byId('moment-callout');
  if (isMoment) {
    callout.hidden = false;
    byId('moment-callout-kind').textContent = MOMENT_KIND[asset.moment.kind] || asset.moment.kind;
    byId('moment-callout-time').textContent = `at ${asset.moment.time_label}`;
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
  const pairs = [
    metadataPair('Date', readableDate(asset.date)),
    metadataPair('Place', asset.place || 'Not recorded'),
    metadataPair('People', Array.isArray(asset.persons) && asset.persons.length ? asset.persons.join(', ') : 'None tagged'),
    metadataPair('Media', asset.media_type === 'video' ? (duration ? `Video · ${duration}` : 'Video') : 'Photo'),
  ];
  if (Number.isFinite(asset.score)) {
    pairs.push(metadataPair('Similarity', `${asset.score.toFixed(3)} (rank)`));
  }
  byId('detail-metadata').replaceChildren(...pairs);

  byId('detail-scope').textContent = isMoment
    ? `Photos opens videos at 0:00; scrub to ${asset.moment.time_label}.`
    : 'Opens the exact original in Apple Photos.';

  byId('prev-asset').hidden = selectedIndex <= 0;
  byId('next-asset').hidden = selectedIndex < 0 || selectedIndex >= currentResults.length - 1;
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
    if (controller !== transcriptController || !dialog.open) return;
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
        selectedAsset = { ...selectedAsset, moment: { kind: seg.kind || 'said', time: seg.start || 0, time_label: time.textContent, snippet: seg.text, frame_url: seg.frame_url } };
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
  renderDetail(asset);
  if (!dialog.open) {
    dialog.showModal();
    byId('close-detail').focus();
  }
  loadTranscript(asset);

  try {
    const detail = await request(`/api/assets/${encodeURIComponent(asset.uuid)}`, { signal: controller.signal });
    if (controller !== detailController || !dialog.open) return;
    selectedAsset = {
      ...asset, ...detail,
      score: Number.isFinite(detail.score) ? detail.score : asset.score,
      moment: asset.moment, moments: asset.moments, thumbnail_url: asset.thumbnail_url,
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

async function openPhotos() {
  if (!selectedAsset) return;
  const button = byId('open-photos');
  const assetId = selectedAsset.uuid;
  button.disabled = true;
  button.querySelector('span').textContent = 'Opening…';
  byId('detail-error').hidden = true;
  try {
    const time = selectedAsset.moment ? `?t=${encodeURIComponent(selectedAsset.moment.time)}` : '';
    const result = await request(`/api/assets/${encodeURIComponent(assetId)}/open${time}`, { method: 'POST' });
    if (result.ok !== true) throw new Error('Photos did not confirm the open request.');
    if (selectedAsset?.uuid === assetId && dialog.open) {
      button.querySelector('span').textContent = result.scrub_to ? `Opened · scrub to ${result.scrub_to}` : 'Opened in Photos';
    }
  } catch (error) {
    if (selectedAsset?.uuid === assetId && dialog.open) {
      byId('detail-error').textContent = `Could not open original. ${errorText(error)}`;
      byId('detail-error').hidden = false;
      button.querySelector('span').textContent = 'Open in Photos';
    }
  } finally {
    if (selectedAsset?.uuid === assetId) button.disabled = false;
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

    const parts = [`${countFormat.format(indexed)} ${indexed === 1 ? 'item' : 'items'}`];
    if (vTotal > 0) parts.push(`${countFormat.format(vDone)} ${vDone === 1 ? 'video' : 'videos'}`);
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
      status.model ? status.model.split('/').pop() : '',
      status.device,
      readableUpdateTime(status.indexed_at),
    ].filter(Boolean).join(' · ');

    const firstAvailable = lastIndexCount === 0 && indexed > 0;
    lastIndexCount = indexed;
    if (firstAvailable && hasSearched && !queryInput.value && !dialog.open) search();
  } catch (error) {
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
    for (const [id, key] of [['person', 'persons'], ['place', 'places']]) {
      const select = byId(id);
      while (select.options.length > 1) select.remove(1);
      for (const value of options[key] || []) {
        if (typeof value !== 'string') continue;
        const option = document.createElement('option');
        option.value = value;
        option.textContent = value;
        select.append(option);
      }
    }
    byId('options-error').hidden = true;
  } catch (error) {
    byId('options-error').textContent = `Could not load people and places. ${errorText(error)}`;
    byId('options-error').hidden = false;
  }
}

// Segmented media buttons
document.querySelectorAll('.seg-btn').forEach((btn) => {
  btn.addEventListener('click', () => {
    document.querySelectorAll('.seg-btn').forEach((b) => b.setAttribute('aria-pressed', String(b === btn)));
    mediaInput.value = btn.dataset.media || '';
    search();
  });
});

filtersToggle.addEventListener('click', () => {
  const open = filtersPanel.classList.toggle('is-open');
  filtersToggle.setAttribute('aria-expanded', String(open));
});

form.addEventListener('submit', (event) => { event.preventDefault(); search(); });
form.querySelectorAll('select, input[type="date"]').forEach((c) => c.addEventListener('change', search));
queryInput.addEventListener('input', updateControlsState);
clearQueryBtn.addEventListener('click', () => { queryInput.value = ''; queryInput.focus(); search(); });

function resetAll() {
  form.reset();
  mediaInput.value = '';
  document.querySelectorAll('.seg-btn').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.media === '')));
  search();
}
clearFiltersBtn.addEventListener('click', resetAll);
byId('empty-reset').addEventListener('click', resetAll);
byId('retry-search').addEventListener('click', search);
byId('refresh-status').addEventListener('click', () => { refreshStatus(); loadOptions(); });
byId('close-detail').addEventListener('click', () => dialog.close());
byId('prev-asset').addEventListener('click', () => { if (selectedIndex > 0) openDetailAt(selectedIndex - 1); });
byId('next-asset').addEventListener('click', () => { if (selectedIndex < currentResults.length - 1) openDetailAt(selectedIndex + 1); });

dialog.addEventListener('click', (event) => { if (event.target === dialog) dialog.close(); });
dialog.addEventListener('close', () => {
  detailController?.abort();
  transcriptController?.abort();
  selectedAsset = null;
  selectedIndex = -1;
  activeTile?.focus();
});
byId('detail-image').addEventListener('error', () => {
  byId('detail-image').hidden = true;
  byId('detail-preview-error').hidden = false;
});
byId('open-photos').addEventListener('click', openPhotos);

document.addEventListener('keydown', (event) => {
  if (dialog.open) {
    if (event.key === 'ArrowLeft' && selectedIndex > 0) { event.preventDefault(); openDetailAt(selectedIndex - 1); }
    else if (event.key === 'ArrowRight' && selectedIndex < currentResults.length - 1) { event.preventDefault(); openDetailAt(selectedIndex + 1); }
    return;
  }
  if (event.key === '/' && document.activeElement !== queryInput && !/INPUT|SELECT|TEXTAREA/.test(document.activeElement?.tagName || '')) {
    event.preventDefault();
    queryInput.focus();
    queryInput.select();
  }
});

document.addEventListener('visibilitychange', () => { if (!document.hidden) refreshStatus(); });
setInterval(() => { if (!document.hidden) refreshStatus(); }, 10000);
refreshStatus();
loadOptions();
search();
