import { api, bytes, cover } from './shared.js';
import { communityReview } from './community.js';

const SVG = 'http://www.w3.org/2000/svg';
const WINDOW_MS = 120000;
const CHUNK_MS = 12000;
let activeEditor;

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function svg(tag, attributes = {}) {
  const node = document.createElementNS(SVG, tag);
  for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
  return node;
}

function button(text, action, className = '') {
  const node = element('button', className, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
}

function clamp(value, low, high) { return Math.min(high, Math.max(low, value)); }

export function timestamp(ms, precision = 0) {
  const units = 10 ** precision;
  const ticks = Math.round(Math.max(0, ms) / 1000 * units);
  const seconds = Math.floor(ticks / units) % 60;
  const minutes = Math.floor(ticks / units / 60) % 60;
  const hours = Math.floor(ticks / units / 3600);
  const fraction = precision ? `.${String(ticks % units).padStart(precision, '0')}` : '';
  return `${hours ? `${hours}:${String(minutes).padStart(2, '0')}` : minutes}:${String(seconds).padStart(2, '0')}${fraction}`;
}

export function parseTimestamp(value) {
  if (!/^\d+(?::[0-5]\d){1,2}(?:\.\d{1,3})?$/.test(value.trim())) return null;
  return Math.round(value.trim().split(':').reduce((sum, part) => sum * 60 + Number(part), 0) * 1000);
}

// Two scheduled chunks cap decoded memory without tying playback to waveform navigation.
export class BoundedAudio {
  constructor(onTime, onState, onError) {
    this.onTime = onTime;
    this.onState = onState;
    this.onError = onError;
    this.generation = 0;
    this.nodes = new Set();
    this.position = 0;
  }

  stop() {
    this.position = this.current();
    this.generation++;
    this.controller?.abort();
    cancelAnimationFrame(this.frame);
    this.running = false;
    for (const node of this.nodes) {
      node.onended = null;
      try { node.stop(); } catch {}
      node.disconnect();
    }
    this.nodes.clear();
    this.anchor = null;
    this.onState(false);
    return this.position;
  }

  current() {
    if (!this.running || this.anchor === null || !this.context) return this.position;
    return clamp(this.anchor.position + Math.max(0, this.context.currentTime - this.anchor.time) * 1000,
      this.anchor.position, this.scheduledEnd);
  }

  async play(start, end, load, chunkSize = CHUNK_MS, completed = () => {}) {
    this.stop();
    const generation = this.generation;
    this.position = start;
    this.anchor = null;
    this.scheduledEnd = start;
    this.controller = new AbortController();
    const signal = this.controller.signal;
    try {
      const Audio = globalThis.AudioContext || globalThis.webkitAudioContext;
      if (!Audio) throw new Error('This browser cannot play the local preview. Try a browser with Web Audio support.');
      this.context ||= new Audio();
      await this.context.resume();
      if (generation !== this.generation) return;
      this.running = true;
      this.onState(true);
      let next = start;
      let scheduledTime = this.context.currentTime + 0.06;
      let pumping = false;
      const fail = error => {
        if (generation !== this.generation) return;
        this.stop();
        if (error.name !== 'AbortError') this.onError(error);
      };
      const pump = async () => {
        if (pumping || generation !== this.generation) return;
        pumping = true;
        try {
          while (this.nodes.size < 2 && next < end && generation === this.generation) {
            const from = next;
            const to = Math.min(end, from + chunkSize);
            const encoded = await load(from, to, signal);
            if (generation !== this.generation) return;
            const buffer = await this.context.decodeAudioData(encoded);
            if (generation !== this.generation) return;
            if (!buffer.length) throw new Error('The audio preview is empty.');
            const source = this.context.createBufferSource();
            source.buffer = buffer;
            source.connect(this.context.destination);
            const underrun = scheduledTime < this.context.currentTime;
            if (underrun) scheduledTime = this.context.currentTime + 0.04;
            if (this.anchor === null || underrun) this.anchor = { position: from, time: scheduledTime };
            this.nodes.add(source);
            this.scheduledEnd = to;
            source.onended = () => {
              source.disconnect();
              this.nodes.delete(source);
              if (generation !== this.generation) return;
              if (to === end) {
                this.position = end;
                this.stop();
                this.onTime(end);
                completed();
              } else void pump();
            };
            source.start(scheduledTime);
            scheduledTime += buffer.duration;
            next = to;
          }
        } catch (error) { fail(error); }
        finally { pumping = false; }
      };
      const tick = () => {
        if (generation !== this.generation) return;
        this.onTime(this.current());
        this.frame = requestAnimationFrame(tick);
      };
      tick();
      await pump();
    } catch (error) {
      if (generation !== this.generation) return;
      this.stop();
      if (error.name !== 'AbortError') this.onError(error);
    }
  }

  dispose() {
    this.stop();
    void this.context?.close().catch(() => {});
  }
}

export function openEditor(root, feed, episode, back, drafts, allowMp3, server) {
  activeEditor?.();
  const screen = element('section', 'editor');
  screen.setAttribute('aria-label', 'Episode review');
  root.replaceChildren(screen);
  let alive = true;
  let session;
  let duration = 0;
  let cursor = 0;
  let viewStart = 0;
  let viewSize = WINDOW_MS;
  let selection = null;
  let mode = 'loading';
  let busy = false;
  let committing = false;
  let ticket = null;
  let joined = null;
  let previewInfo = null;
  let listened = false;
  let currentEpisode = episode;
  let edited = episode.edited;
  let restoreOnly = false;
  let mp3 = false;
  let approvedVersion = true;
  let waveGeneration = 0;
  let operation = 0;
  let waveController;
  let waveTimer;
  let plotWidth = 1024;
  let operationController;
  let drag = null;
  const pending = new Set();
  const header = element('header', 'editor-header');
  const title = element('div', 'editor-title');
  const heading = element('h1', '', episode.title);
  heading.tabIndex = -1;
  title.append(element('p', '', feed.title), heading);
  const artwork = element('div', 'editor-cover');
  artwork.append(cover(feed));
  const menu = element('div', 'editor-menu');
  menu.hidden = true;
  const more = button('•••', () => {
    menu.hidden = !menu.hidden;
    more.setAttribute('aria-expanded', String(!menu.hidden));
  }, 'editor-more');
  more.setAttribute('aria-label', 'Episode actions');
  more.setAttribute('aria-expanded', 'false');
  screen.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !menu.hidden) {
      menu.hidden = true;
      more.setAttribute('aria-expanded', 'false');
      more.focus();
    }
  });
  const restoreAction = button('Restore original…', () => confirmRestore());
  restoreAction.disabled = !edited;
  menu.append(restoreAction);
  if (feed.public && server) {
    menu.append(button('Community markers…', () => {
      if (busy || committing || !isAlive()) return;
      if (!session || mode !== 'editing') {
        showError(new Error('Open the original audio first.'));
        return;
      }
      const stored = !mp3 && !edited ? drafts.get(currentEpisode.version) : null;
      const draft = stored ? { start_ms: stored.start_ms, end_ms: stored.end_ms } : null;
      dispose();
      communityReview(root, feed, currentEpisode, server, draft || null, () => {
        openEditor(root, feed, currentEpisode, back, drafts, allowMp3, server);
      });
    }));
  }
  const backButton = button('', () => leave(), 'editor-back');
  const backIcon = svg('svg', { viewBox: '0 0 24 24', width: 24, height: 24, 'aria-hidden': 'true' });
  backIcon.append(svg('path', { d: 'm15 5-7 7 7 7' }));
  backButton.append(backIcon, element('span', 'editor-back-label', 'Episodes'));
  header.append(backButton, artwork, title, more, menu);
  header.firstChild.setAttribute('aria-label', 'Back to episodes');
  const body = element('div', 'editor-body');
  const errorBox = element('p', 'editor-error');
  errorBox.setAttribute('role', 'alert');
  errorBox.hidden = true;
  screen.append(header, errorBox, body);
  heading.focus();

  const player = new BoundedAudio(time => {
    if (!isAlive()) return;
    if (mode === 'editing') {
      cursor = time;
      timeLabel.textContent = timestamp(cursor);
      transport.value = String(Math.round(cursor));
      transport.setAttribute('aria-valuetext', timestamp(cursor, 1));
    }
    drawPlayhead(time);
  }, playing => {
    if (!isAlive()) return;
    playButton.textContent = playing ? 'Ⅱ' : '▶';
    playButton.setAttribute('aria-label', playing ? 'Pause audio' : mode === 'preview' ? 'Play join preview' : 'Play original audio');
    playButton.setAttribute('aria-pressed', String(playing));
  }, showError);

  function isAlive() { return alive && root.contains(screen) && screen.isConnected; }
  function closeSession(id) { if (id) void api('close', { session: id }).catch(() => {}); }
  function dispose() {
    if (!alive) return;
    alive = false;
    operation++;
    waveGeneration++;
    waveController?.abort();
    clearTimeout(waveTimer);
    operationController?.abort();
    for (const controller of pending) controller.abort();
    player.dispose();
    observer.disconnect();
    resizeObserver.disconnect();
    window.removeEventListener('pagehide', dispose);
    closeSession(session);
    session = null;
    if (activeEditor === dispose) activeEditor = null;
  }
  activeEditor = dispose;
  const observer = new MutationObserver(() => { if (!isAlive()) dispose(); });
  observer.observe(document.documentElement, { childList: true, subtree: true });
  window.addEventListener('pagehide', dispose, { once: true });
  function leave() { if (!committing) { dispose(); back(); } }
  function setCommitting(value) {
    committing = value;
    header.firstChild.disabled = value;
    more.disabled = value;
    playButton.disabled = value;
    previewReplay.disabled = value;
    const edit = footer.querySelector('.editor-edit-cut');
    if (edit) edit.disabled = value;
  }
  function cancelWork() {
    operation++;
    operationController?.abort();
    player.stop();
    busy = false;
  }
  function showError(error) {
    if (!isAlive() || error.name === 'AbortError') return;
    const message = error.message || 'The request failed. Try again.';
    if (/\b(?:changed|stale|version)\b/i.test(message)) { changed(); return; }
    errorBox.textContent = message;
    errorBox.hidden = false;
  }
  function clearError() { errorBox.hidden = true; errorBox.textContent = ''; }
  function changed(uncertain = false) {
    cancelWork();
    waveController?.abort();
    waveGeneration++;
    clearTimeout(waveTimer);
    closeSession(session);
    session = null;
    ticket = null;
    joined = null;
    previewInfo = null;
    listened = false;
    approveButton.disabled = true;
    approvedVersion = false;
    restoreAction.disabled = true;
    mode = 'changed';
    clearError();
    if (uncertain) {
      messageScreen('Check the current selection', 'The request failed or its response was lost. Your private feed may have changed.',
        'Reload the current episode and review it before making another change.',
        button('Back to episodes', leave), button('Review current selection', reopen, 'editor-primary'));
    } else {
      messageScreen('This download changed', 'Your draft still belongs to the previous download.',
        'Listen to the current recording and review the cut again.',
        button('Back to episodes', leave), button('Review new audio', reopen, 'editor-primary'));
    }
  }
  async function reopen() {
    if (busy) return;
    busy = true;
    try {
      const fresh = await request('library', {});
      if (!isAlive()) return;
      const currentFeed = fresh.feeds.find(item => item.id === feed.id);
      const current = currentFeed?.episodes.find(item => item.id === episode.id);
      if (!current) throw new Error('This episode is no longer in the library. Go back to episodes.');
      openEditor(root, currentFeed, current, back, drafts, fresh.allow_mp3_reencode, fresh.community_server);
    } catch (error) { showError(error); }
    finally { busy = false; }
  }
  async function request(name, payload) {
    const controller = new AbortController();
    pending.add(controller);
    try { return await api(name, payload, controller.signal); }
    finally { pending.delete(controller); }
  }

  const toolbar = element('div', 'editor-toolbar');
  const draftLabel = element('p', 'editor-draft-label', 'Original audio');
  const playButton = button('▶', togglePlayback, 'editor-play');
  playButton.setAttribute('aria-label', 'Play original audio');
  playButton.setAttribute('aria-pressed', 'false');
  const timeLabel = element('span', 'editor-current', '0:00');
  const overview = element('input', 'editor-overview');
  overview.type = 'range';
  overview.min = '0';
  overview.step = '100';
  overview.setAttribute('aria-label', 'Visible waveform window');
  overview.addEventListener('input', () => setView(Number(overview.value) - viewSize / 2));
  const durationLabel = element('span', 'editor-duration');
  const transport = element('input', 'editor-transport');
  transport.type = 'range';
  transport.min = '0';
  transport.step = '100';
  transport.setAttribute('aria-label', 'Original audio position');
  transport.addEventListener('input', () => seekTo(Number(transport.value)));
  const zoomLabel = element('label', 'editor-zoom');
  zoomLabel.append(element('span', 'editor-sr-only', 'Waveform zoom'));
  const zoom = element('select');
  for (const [value, text] of [[15000, '15 sec'], [30000, '30 sec'], [60000, '1 min'], [120000, '2 min'], [300000, '5 min']]) {
    const option = element('option', '', text);
    option.value = value;
    zoom.append(option);
  }
  zoom.value = String(WINDOW_MS);
  zoom.addEventListener('change', () => {
    const center = viewStart + viewSize / 2;
    viewSize = Math.min(duration, Number(zoom.value));
    setView(center - viewSize / 2);
  });
  const zoomIcon = svg('svg', { viewBox: '0 0 24 24', width: 20, height: 20, 'aria-hidden': 'true', class: 'editor-zoom-icon' });
  zoomIcon.append(svg('circle', { cx: 10, cy: 10, r: 7 }), svg('path', { d: 'M15 15l6 6' }));
  zoomLabel.append(zoomIcon, zoom);
  const scrub = element('div', 'editor-scrub');
  const track = svg('svg', { viewBox: '0 0 100 4', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  const progress = svg('line', { x1: 0, x2: 0, y1: 2, y2: 2, class: 'editor-transport-progress' });
  track.append(svg('line', { x1: 0, x2: 100, y1: 2, y2: 2 }), progress);
  scrub.append(track, transport);
  toolbar.append(playButton, scrub, timeLabel, durationLabel);
  const draftHeading = element('div', 'editor-draft-heading');
  draftHeading.append(draftLabel, zoomLabel);
  const previewToolbar = element('div', 'editor-preview-toolbar');
  const previewTitle = element('h2', 'editor-preview-title', 'Preview cut');
  const previewHint = element('p', '', '3 seconds on each side');
  const previewReplay = button('Replay preview', togglePlayback, 'editor-preview-replay');
  const waveArea = element('div', 'editor-wave-area');
  const wave = svg('svg', { viewBox: '0 0 1024 190', preserveAspectRatio: 'none', class: 'editor-wave', role: 'group', 'aria-label': 'Original waveform' });
  const waveTitle = svg('title');
  waveTitle.textContent = 'Click to seek. Drag to select a cut. Scroll to pan, or tab to the waveform window slider. Seeking and panning preserve your cut.';
  const shade = svg('rect', { class: 'editor-selection', y: 0, height: 190 });
  const peaks = svg('path', { class: 'editor-peaks' });
  const selectedPeaks = svg('path', { class: 'editor-selected-peaks' });
  const waveTicks = svg('path', { class: 'editor-wave-ticks', 'aria-hidden': 'true' });
  const playhead = svg('path', { class: 'editor-playhead' });
  const boundaryLayer = svg('g');
  const seek = svg('rect', { x: 0, y: 54, width: 1024, height: 136, fill: 'transparent', tabindex: 0, role: 'slider', 'aria-label': 'Original audio playhead', 'aria-valuemin': 0 });
  seek.addEventListener('keydown', event => {
    let position;
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') position = cursor + (event.key === 'ArrowLeft' ? -1 : 1) * (event.shiftKey ? 10000 : 1000);
    if (event.key === 'Home') position = 0;
    if (event.key === 'End') position = duration;
    if (position === undefined) return;
    event.preventDefault();
    seekTo(position);
  });
  wave.append(waveTitle, shade, peaks, selectedPeaks, waveTicks, seek, playhead, boundaryLayer);
  const axis = element('div', 'editor-axis');
  for (let i = 0; i < 5; i++) axis.append(element('span'));
  const precision = element('form', 'editor-precision');
  precision.hidden = true;
  const precisionLabel = element('label');
  const precisionInput = element('input');
  precisionInput.type = 'text';
  precisionInput.autocomplete = 'off';
  precisionInput.spellcheck = false;
  const precisionName = element('span');
  precisionLabel.append(precisionName, precisionInput);
  precision.append(precisionLabel, button('Set', () => {}, 'editor-precision-set'), button('Cancel', closePrecision));
  precision.children[1].type = 'submit';
  let precisionBoundary = 'start_ms';
  precision.addEventListener('submit', event => {
    event.preventDefault();
    const value = parseTimestamp(precisionInput.value);
    const valid = value !== null && value >= 0 && value <= duration &&
      (precisionBoundary === 'start_ms' ? value < selection.end_ms : value > selection.start_ms);
    precisionInput.setCustomValidity(valid ? '' : 'Enter a time inside this recording, with start before end. Use m:ss or h:mm:ss, with up to three decimal places.');
    if (!valid) { precisionInput.reportValidity(); return; }
    changeBoundary(precisionBoundary, value);
    closePrecision();
  });
  precisionInput.addEventListener('input', () => precisionInput.setCustomValidity(''));
  precisionInput.addEventListener('keydown', event => { if (event.key === 'Escape') closePrecision(); });
  waveArea.append(precision, wave, axis, overview);
  const fields = element('div', 'editor-fields');
  const boundaryInputs = {};
  for (const [boundary, name] of [['start_ms', 'Start'], ['end_ms', 'End']]) {
    const label = element('label', 'editor-field');
    const input = element('input');
    input.type = 'text';
    input.autocomplete = 'off';
    input.spellcheck = false;
    input.setAttribute('aria-label', `Cut ${name.toLowerCase()} time`);
    const commit = () => {
      if (!selection || mode !== 'editing') return;
      const value = parseTimestamp(input.value);
      const valid = value !== null && value >= 0 && value <= duration &&
        (boundary === 'start_ms' ? value < selection.end_ms : value > selection.start_ms);
      input.setCustomValidity(valid ? '' : 'Enter a time inside this recording, with start before end. Use m:ss or h:mm:ss, with up to three decimal places.');
      if (!valid) { input.reportValidity(); return; }
      if (value !== selection[boundary]) changeBoundary(boundary, value);
      input.value = timestamp(selection[boundary], 3).replace(/0{1,2}$/, '');
    };
    input.addEventListener('change', commit);
    input.addEventListener('input', () => input.setCustomValidity(''));
    input.addEventListener('keydown', event => {
      if (event.key === 'Enter') { event.preventDefault(); commit(); }
      if (event.key === 'Escape') {
        input.value = timestamp(selection[boundary], 3).replace(/0{1,2}$/, '');
        input.setCustomValidity('');
      }
    });
    boundaryInputs[boundary] = input;
    label.append(element('span', '', name), input);
    fields.append(label);
    if (boundary === 'start_ms') {
      const arrow = svg('svg', { viewBox: '0 0 24 24', width: 24, height: 24, class: 'editor-fields-arrow', 'aria-hidden': 'true' });
      arrow.append(svg('path', { d: 'M4 12h16m-7-7 7 7-7 7' }));
      fields.append(arrow);
    }
  }
  const footer = element('footer', 'editor-footer');
  const summary = element('p', 'editor-summary');
  const previewButton = button('Start cut', () => {
    if (!selection) {
      const start = Math.min(cursor, Math.max(0, duration - 1));
      setSelection(start, Math.min(duration, start + 30000));
    } else if (Object.values(boundaryInputs).every(input => input.reportValidity())) void preparePreview();
  }, 'editor-primary');
  const previewLabel = element('span', 'editor-preview-label');
  const cutDuration = element('span', 'editor-cut-duration');
  const status = element('p', 'editor-status', 'Preparing original audio…');
  status.setAttribute('role', 'status');
  body.append(status);

  function closePrecision() {
    precision.hidden = true;
    boundaryLayer.querySelector(`[data-boundary="${precisionBoundary}"]`)?.focus();
  }
  function editTimestamp(boundary) {
    precisionBoundary = boundary;
    precisionName.textContent = boundary === 'start_ms' ? 'Start' : 'End';
    precisionInput.setAttribute('aria-label', `${precisionName.textContent} timestamp`);
    precisionInput.value = timestamp(selection[boundary], 3);
    precisionInput.setCustomValidity('');
    precision.hidden = false;
    precisionInput.focus();
    precisionInput.select();
  }
  function setSelection(start, end) {
    if (restoreOnly || mode !== 'editing') return;
    if (busy) cancelWork();
    player.stop();
    ticket = null;
    joined = null;
    listened = false;
    selection = { start_ms: Math.round(clamp(start, 0, duration - 1)), end_ms: Math.round(clamp(end, 1, duration)) };
    if (selection.end_ms <= selection.start_ms) selection.end_ms = Math.min(duration, selection.start_ms + 1);
    saveDraft();
    updateSelection();
  }
  function changeBoundary(boundary, value) {
    if (!selection || !isAlive()) return;
    setSelection(boundary === 'start_ms' ? clamp(value, 0, selection.end_ms - 1) : selection.start_ms,
      boundary === 'end_ms' ? clamp(value, selection.start_ms + 1, duration) : selection.end_ms);
  }
  function saveDraft() {
    if (!selection) return;
    const draft = { start_ms: selection.start_ms, end_ms: selection.end_ms };
    if (wavePeaks.length) {
      const count = Math.min(75, wavePeaks.length);
      draft.peaks = Array.from({ length: count }, (_, index) => {
        let value = 0;
        for (let i = Math.floor(index * wavePeaks.length / count); i < Math.floor((index + 1) * wavePeaks.length / count); i++) {
          if (!Number.isFinite(wavePeaks[i])) return 0;
          value = Math.max(value, clamp(wavePeaks[i], 0, 1));
        }
        return value;
      });
      draft.from = viewStart;
      draft.to = Math.min(duration, viewStart + viewSize);
    }
    drafts.set(currentEpisode.version, draft);
  }
  function updateSelection() {
    draftLabel.textContent = selection ? 'Draft cut' : 'Original audio';
    summary.textContent = selection ? `Draft cut · ${((selection.end_ms - selection.start_ms) / 1000).toFixed(1)} seconds selected` : 'Drag across the waveform or start a cut at the playhead.';
    fields.hidden = !selection;
    for (const [boundary, input] of Object.entries(boundaryInputs)) {
      if (selection && document.activeElement !== input) {
        input.value = timestamp(selection[boundary], 3).replace(/0{1,2}$/, '');
        input.setCustomValidity('');
      }
    }
    previewButton.disabled = busy;
    if (!previewButton.contains(previewLabel)) previewButton.replaceChildren(previewLabel, cutDuration);
    previewLabel.textContent = selection ? 'Preview cut' : 'Start cut';
    previewButton.setAttribute('aria-label', selection ? 'Preview cut' : 'Start cut');
    cutDuration.hidden = !selection;
    if (selection) cutDuration.textContent = `${((selection.end_ms - selection.start_ms) / 1000).toFixed(1)} sec`;
    drawWave();
  }
  function setView(start) {
    if (!isAlive() || mode !== 'editing') return;
    viewStart = Math.round(clamp(start, 0, Math.max(0, duration - viewSize)));
    overview.value = String(viewStart + viewSize / 2);
    overview.setAttribute('aria-valuetext', `${timestamp(viewStart)} to ${timestamp(viewStart + viewSize)}`);
    for (let i = 0; i < 5; i++) axis.children[i].textContent = timestamp(viewStart + viewSize * i / 4);
    wavePeaks = [];
    wave.setAttribute('aria-busy', 'true');
    waveController?.abort();
    waveGeneration++;
    drawWave();
    clearTimeout(waveTimer);
    waveTimer = setTimeout(() => void loadWave(), 80);
  }
  let wavePeaks = [];
  function syncPlot() {
    plotWidth = Math.max(1, wave.getBoundingClientRect().width || 1024);
    wave.setAttribute('viewBox', `0 0 ${plotWidth} 190`);
    seek.setAttribute('width', plotWidth);
  }
  const resizeObserver = new ResizeObserver(() => {
    if (!isAlive()) return;
    syncPlot();
    if (mode === 'editing') drawWave();
    else if (mode === 'preview') drawPreviewWave();
  });
  resizeObserver.observe(wave);
  function peakPath(values, start = 0, end = plotWidth) {
    const count = Math.min(values.length, Math.max(1, Math.round(plotWidth / 3)));
    const strokes = [];
    for (let index = 0; index < count; index++) {
      const x = (index + 0.5) / count * plotWidth;
      if (x < start || x > end) continue;
      let value = 0;
      for (let sample = Math.floor(index * values.length / count); sample < Math.floor((index + 1) * values.length / count); sample++) value = Math.max(value, values[sample]);
      const height = clamp(value, 0, 1) * 72;
      strokes.push(`M${x.toFixed(2)},${(103 - height).toFixed(2)}v${Math.max(1, height * 2).toFixed(2)}`);
    }
    return strokes.join('');
  }
  function xAt(ms) { return (ms - viewStart) / viewSize * plotWidth; }
  function drawPlayhead(time = cursor) {
    let x;
    if (mode === 'preview') x = time / (previewInfo.before_ms + previewInfo.after_ms) * plotWidth;
    else x = xAt(time);
    playhead.setAttribute('d', x >= 0 && x <= plotWidth ? `M${x},0v190M${x - 4},0h8v6l-4,5l-4,-5z` : '');
    progress.setAttribute('x2', duration ? String(cursor / duration * 100) : '0');
    seek.setAttribute('aria-valuenow', String(Math.round(cursor)));
    seek.setAttribute('aria-valuetext', timestamp(cursor, 1));
  }
  function drawWave() {
    if (mode !== 'editing') return;
    syncPlot();
    waveTicks.setAttribute('d', Array.from({ length: 25 }, (_, index) => `M${index / 24 * plotWidth},190v-${index % 6 ? 6 : 11}`).join(''));
    peaks.setAttribute('d', peakPath(wavePeaks));
    const focused = boundaryLayer.contains(document.activeElement) ? document.activeElement.getAttribute('data-focus') : null;
    boundaryLayer.replaceChildren();
    shade.setAttribute('width', '0');
    selectedPeaks.setAttribute('d', '');
    if (selection) {
      const left = clamp(xAt(selection.start_ms), 0, plotWidth);
      const right = clamp(xAt(selection.end_ms), 0, plotWidth);
      shade.setAttribute('x', left);
      shade.setAttribute('width', Math.max(0, right - left));
      selectedPeaks.setAttribute('d', peakPath(wavePeaks, left, right));
      for (const boundary of ['start_ms', 'end_ms']) drawBoundary(boundary);
    }
    if (focused) boundaryLayer.querySelector(`[data-focus="${focused}"]`)?.focus();
    drawPlayhead();
  }
  function drawBoundary(boundary) {
    const start = boundary === 'start_ms';
    const value = selection[boundary];
    const x = xAt(value);
    const offscreen = x < 0 || x > plotWidth;
    const label = svg('g', { role: 'button', tabindex: 0, class: `editor-boundary-label${offscreen ? ' editor-boundary-offscreen' : ''}`, 'data-focus': `label-${boundary}`, 'aria-label': `${start ? 'Start' : 'End'} timestamp ${timestamp(value, 3)}${offscreen ? ', outside visible window. Show boundary' : ', edit timestamp'}` });
    const rightward = offscreen ? x < 0 : start ? x < plotWidth - 120 : x < 120;
    const labelX = offscreen ? (rightward ? 16 : plotWidth - 16) : x + (rightward ? 24 : -24);
    const labelY = start ? 21 : 43;
    const text = svg('text', { x: labelX, y: labelY, 'text-anchor': rightward ? 'start' : 'end' });
    text.textContent = offscreen ? `${x < 0 ? '‹ ' : ''}${start ? 'Starts' : 'Ends'} at ${timestamp(value, 1)}${x > plotWidth ? ' ›' : ''}` : timestamp(value, 1);
    const hit = svg('rect', { x: clamp(labelX - (rightward ? 0 : 170), 0, Math.max(0, plotWidth - 170)), y: labelY - 21, width: 170, height: 25, fill: 'transparent' });
    label.append(hit, text);
    const activate = () => {
      if (offscreen) setView(value - viewSize / 2);
      else editTimestamp(boundary);
    };
    label.addEventListener('click', activate);
    label.addEventListener('keydown', event => {
      if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); activate(); }
    });
    if (!offscreen) {
      const handle = svg('g', { role: 'slider', tabindex: 0, class: 'editor-boundary', 'data-boundary': boundary, 'data-focus': boundary, 'aria-label': `${start ? 'Cut start' : 'Cut end'}`, 'aria-valuemin': start ? 0 : selection.start_ms + 1, 'aria-valuemax': start ? selection.end_ms - 1 : duration, 'aria-valuenow': value, 'aria-valuetext': timestamp(value, 3) });
      handle.append(svg('line', { x1: x, x2: x, y1: 0, y2: 190 }),
        svg('rect', { x: start ? x : x - 14, y: start ? 0 : 160, width: 14, height: 30, rx: 3, class: 'editor-grip' }),
        svg('path', { d: `M${start ? x + 5 : x - 9},${start ? 10 : 170}v10m3,-10v10`, class: 'editor-grip-lines' }),
        svg('rect', { x: x - 22, y: 54, width: 44, height: 136, fill: 'transparent' }));
      handle.addEventListener('keydown', event => {
        const direction = event.key === 'ArrowLeft' || event.key === 'ArrowDown' ? -1 : event.key === 'ArrowRight' || event.key === 'ArrowUp' ? 1 : 0;
        if (direction) {
          event.preventDefault();
          changeBoundary(boundary, value + direction * (event.shiftKey ? 1000 : 100));
          boundaryLayer.querySelector(`[data-boundary="${boundary}"]`)?.focus();
        } else if (event.key === 'Enter') { event.preventDefault(); editTimestamp(boundary); }
      });
      handle.addEventListener('pointerdown', event => beginDrag(event, boundary));
      boundaryLayer.append(handle);
    }
    boundaryLayer.append(label);
  }
  async function loadWave() {
    if (!session || mode !== 'editing' || !isAlive()) return;
    waveController?.abort();
    waveController = new AbortController();
    const generation = ++waveGeneration;
    wave.setAttribute('aria-busy', 'true');
    try {
      const result = await api('wave', { session, start_ms: Math.floor(viewStart), end_ms: Math.ceil(Math.min(duration, viewStart + viewSize)), bins: Math.min(2048, Math.max(64, Math.round(plotWidth / 3))) }, waveController.signal);
      if (!isAlive() || generation !== waveGeneration || mode !== 'editing') return;
      wavePeaks = result.peaks;
      if (drafts.has(currentEpisode.version)) saveDraft();
      drawWave();
    } catch (error) { if (generation === waveGeneration) showError(error); }
    finally { if (generation === waveGeneration) wave.setAttribute('aria-busy', 'false'); }
  }
  function seekTo(position) {
    const playing = player.running;
    player.stop();
    cursor = Math.round(clamp(position, 0, duration));
    timeLabel.textContent = timestamp(cursor);
    transport.value = String(cursor);
    transport.setAttribute('aria-valuetext', timestamp(cursor, 1));
    if (cursor < viewStart || cursor > viewStart + viewSize) setView(cursor - viewSize / 2);
    else drawPlayhead();
    if (playing && cursor < duration) playOriginal();
  }
  function pointerTime(event) {
    const rect = wave.getBoundingClientRect();
    return clamp(viewStart + (event.clientX - rect.left) / rect.width * viewSize, 0, duration);
  }
  function beginDrag(event, boundary = null) {
    if (mode !== 'editing' || restoreOnly || event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    wave.setPointerCapture(event.pointerId);
    drag = { pointer: event.pointerId, boundary, time: pointerTime(event), x: event.clientX, selection: selection && { ...selection }, moved: false };
  }
  wave.addEventListener('pointerdown', event => {
    if (event.target.closest('[role="button"]')) return;
    beginDrag(event);
  });
  wave.addEventListener('pointermove', event => {
    if (!drag || drag.pointer !== event.pointerId) return;
    if (Math.abs(event.clientX - drag.x) > 3) drag.moved = true;
    if (!drag.moved) return;
    if (drag.boundary) changeBoundary(drag.boundary, pointerTime(event));
    else setSelection(Math.min(drag.time, pointerTime(event)), Math.max(drag.time, pointerTime(event)));
  });
  wave.addEventListener('pointerup', event => {
    if (!drag || drag.pointer !== event.pointerId) return;
    const previous = drag;
    drag = null;
    if (wave.hasPointerCapture(event.pointerId)) wave.releasePointerCapture(event.pointerId);
    if (!previous.moved && !previous.boundary) seekTo(pointerTime(event));
    if (previous.boundary) boundaryLayer.querySelector(`[data-boundary="${previous.boundary}"]`)?.focus();
  });
  function cancelDrag() {
    if (!drag) return;
    const previous = drag;
    drag = null;
    selection = previous.selection;
    if (selection) saveDraft();
    else drafts.delete(currentEpisode.version);
    updateSelection();
  }
  wave.addEventListener('pointercancel', cancelDrag);
  wave.addEventListener('lostpointercapture', cancelDrag);
  wave.addEventListener('wheel', event => {
    if (mode !== 'editing') return;
    event.preventDefault();
    if (event.ctrlKey || event.metaKey) {
      const choices = Array.from(zoom.options);
      const index = clamp(zoom.selectedIndex + Math.sign(event.deltaY), 0, choices.length - 1);
      zoom.value = choices[index].value;
      zoom.dispatchEvent(new Event('change'));
    } else setView(viewStart + (event.deltaX || event.deltaY) / 500 * viewSize);
  }, { passive: false });

  function playOriginal() {
    if (!isAlive() || !session || cursor >= duration || mode !== 'editing') return;
    clearError();
    void player.play(Math.round(cursor), duration, (start, end, signal) => bytes('audio', { session, start_ms: start, end_ms: end }, signal));
  }
  function togglePlayback() {
    if (busy || (mode !== 'editing' && mode !== 'preview')) return;
    if (player.running) { player.stop(); return; }
    if (mode === 'preview') playJoin();
    else playOriginal();
  }
  function renderEditor() {
    cancelWork();
    mode = 'editing';
    playButton.setAttribute('aria-label', 'Play original audio');
    clearError();
    previewToolbar.replaceChildren();
    toolbar.prepend(playButton);
    footer.replaceChildren(summary, previewButton);
    wave.setAttribute('aria-label', 'Original waveform');
    seek.setAttribute('tabindex', '0');
    body.replaceChildren(toolbar, draftHeading, waveArea, fields, footer);
    timeLabel.textContent = timestamp(cursor);
    transport.value = String(Math.round(cursor));
    transport.setAttribute('aria-valuetext', timestamp(cursor, 1));
    precision.hidden = true;
    updateSelection();
    setView(viewStart);
  }
  async function preparePreview() {
    if (busy || !selection || !session) return;
    if (mp3 && !allowMp3) {
      showError(new Error('Enable local MP3 re-encoding in Settings before previewing a cut.'));
      return;
    }
    cancelWork();
    clearError();
    busy = true;
    previewButton.disabled = true;
    previewButton.textContent = 'Preparing preview…';
    const identity = operation;
    operationController = new AbortController();
    try {
      const info = await api('preview', { session, start_ms: selection.start_ms, end_ms: selection.end_ms }, operationController.signal);
      if (!isAlive() || identity !== operation) return;
      if (!(info.before_ms + info.after_ms > 0)) throw new Error('Leave some audio before or after the cut so you can hear the join.');
      const buffer = await bytes('join', { session, ticket: info.ticket }, operationController.signal);
      if (!isAlive() || identity !== operation) return;
      previewInfo = info;
      ticket = info.ticket;
      joined = buffer;
      listened = false;
      renderPreview();
    } catch (error) { if (identity === operation) showError(error); }
    finally {
      if (isAlive() && identity === operation) {
        busy = false;
        previewButton.disabled = false;
        updateSelection();
      }
    }
  }
  const approveButton = button('Approve locally', approve, 'editor-primary');
  const listenHint = element('p', 'editor-listen-hint', 'Play the full join preview to enable approval.');
  listenHint.setAttribute('role', 'status');
  function renderPreview() {
    mode = 'preview';
    playButton.setAttribute('aria-label', 'Play join preview');
    waveController?.abort();
    waveGeneration++;
    precision.hidden = true;
    wave.setAttribute('aria-label', 'Joined preview waveform');
    wave.setAttribute('aria-busy', 'false');
    seek.setAttribute('tabindex', '-1');
    peaks.setAttribute('d', peakPath(previewInfo.peaks));
    selectedPeaks.setAttribute('d', '');
    shade.setAttribute('width', '0');
    const total = previewInfo.before_ms + previewInfo.after_ms;
    const x = total ? previewInfo.before_ms / total * plotWidth : 0;
    boundaryLayer.replaceChildren();
    boundaryLayer.append(svg('line', { x1: x, x2: x, y1: 0, y2: 190, class: 'editor-join-line' }));
    for (const [value, offset, anchor] of [[selection.start_ms, -16, 'end'], [selection.end_ms, 16, 'start']]) {
      const text = svg('text', { x: x + offset, y: 27, 'text-anchor': anchor, class: 'editor-join-label' });
      text.textContent = timestamp(value, 1);
      boundaryLayer.append(text);
    }
    axis.children[0].textContent = '0:00';
    axis.children[1].textContent = '';
    axis.children[2].textContent = timestamp(total / 2);
    axis.children[3].textContent = '';
    axis.children[4].textContent = timestamp(total);
    drawPlayhead(0);
    const question = element('div', 'editor-question');
    question.append(element('p', '', `Remove ${((selection.end_ms - selection.start_ms) / 1000).toFixed(1)} seconds from this episode?`),
      element('p', 'editor-result-length', `Length after approval: ${timestamp(duration - selection.end_ms + selection.start_ms, 1)}`),
      element('p', 'editor-private-note', 'Only your private feed will change.'));
    if (mp3) question.append(element('p', 'editor-format-note', 'MP3 cuts are re-encoded locally; this WAV preview checks the join.'));
    approveButton.disabled = !listened;
    listenHint.textContent = listened ? 'Preview complete. You can approve this cut locally.' : 'Play the full join preview to enable approval.';
    listenHint.hidden = false;
    previewHint.textContent = previewInfo.before_ms === 3000 && previewInfo.after_ms === 3000
      ? '3 seconds on each side'
      : `${timestamp(previewInfo.before_ms, 1)} before · ${timestamp(previewInfo.after_ms, 1)} after`;
    previewToolbar.replaceChildren(playButton, previewReplay, previewHint);
    footer.replaceChildren(question, button('Edit cut', () => { if (!busy) renderEditor(); }, 'editor-edit-cut'), approveButton);
    body.replaceChildren(previewTitle, previewToolbar, waveArea, listenHint, footer);
    drawPreviewWave();
  }
  function drawPreviewWave() {
    syncPlot();
    waveTicks.setAttribute('d', '');
    peaks.setAttribute('d', peakPath(previewInfo.peaks));
    const total = previewInfo.before_ms + previewInfo.after_ms;
    const x = total ? previewInfo.before_ms / total * plotWidth : 0;
    const line = boundaryLayer.querySelector('line');
    line?.setAttribute('x1', x);
    line?.setAttribute('x2', x);
    const center = clamp(x, 116, plotWidth - 116);
    boundaryLayer.querySelectorAll('text').forEach((label, i) => label.setAttribute('x', center + (i ? 16 : -16)));
    drawPlayhead(player.running ? player.current() : 0);
  }
  function playJoin() {
    if (!joined || mode !== 'preview') return;
    clearError();
    // decodeAudioData consumes its input; keep the bounded join for replay.
    void player.play(0, previewInfo.before_ms + previewInfo.after_ms, () => Promise.resolve(joined.slice(0)), Infinity, () => {
      if (!isAlive() || mode !== 'preview') return;
      listened = true;
      approveButton.disabled = false;
      listenHint.textContent = 'Preview complete. You can approve this cut locally.';
    });
  }
  async function approve() {
    if (busy || !listened || !ticket || mode !== 'preview') return;
    cancelWork();
    clearError();
    busy = true;
    approveButton.disabled = true;
    approveButton.textContent = 'Applying cut…';
    setCommitting(true);
    const identity = operation;
    try {
      await request('approve', { session, ticket });
      if (!isAlive() || identity !== operation) return;
      edited = true;
      drafts.delete(currentEpisode.version);
      approvedVersion = false;
      closeSession(session);
      session = null;
      try {
        const fresh = await request('library', {});
        if (!isAlive() || identity !== operation) return;
        const current = fresh.feeds.find(item => item.id === feed.id)?.episodes.find(item => item.id === episode.id);
        if (current?.edited) { currentEpisode = current; approvedVersion = true; }
      } catch { /* Approval succeeded even if refreshing the library failed. */ }
      if (!isAlive() || identity !== operation) return;
      mode = 'approved';
      restoreAction.disabled = !approvedVersion;
      messageScreen('Cut applied', `Your private feed now plays the edited episode (${timestamp(duration - selection.end_ms + selection.start_ms, 1)}).`,
        'If your player already downloaded this episode, refresh the feed and download it again.',
        approvedVersion ? button('Restore original…', confirmRestore) : element('span'), button('Done', leave, 'editor-primary'));
    } catch {
      // A failed response cannot prove that the single-use mutation did not commit.
      if (isAlive() && identity === operation) changed(true);
    } finally {
      if (identity === operation) busy = false;
      approveButton.textContent = 'Approve locally';
      setCommitting(false);
    }
  }
  function messageScreen(title, text, detail, secondary, primary) {
    const message = element('div', 'editor-message');
    const h = element('h2', '', title);
    h.tabIndex = -1;
    message.append(h, element('p', '', text), element('p', 'editor-message-detail', detail));
    const actions = element('footer', 'editor-footer editor-message-actions');
    actions.append(secondary, primary);
    body.replaceChildren(message, actions);
    h.focus();
  }
  function confirmRestore() {
    if (!edited || !approvedVersion || busy || !['editing', 'preview', 'approved', 'restore-only'].includes(mode)) return;
    const previous = mode;
    cancelWork();
    clearError();
    menu.hidden = true;
    more.setAttribute('aria-expanded', 'false');
    mode = 'restore';
    messageScreen('Restore the original?', `Your private feed will play the full ${timestamp(duration)} episode again.`,
      "Existing downloads and previously issued links won't change.",
      button('Cancel', () => {
        if (previous === 'editing') renderEditor();
        else if (previous === 'preview') renderPreview();
        else if (previous === 'restore-only') {
          mode = 'restore-only';
          messageScreen('This episode has multiple cuts', 'Restore the original before making a new single cut.', 'Your existing edit will stay in place until you confirm a change.', button('Back to episodes', leave), button('Restore original…', confirmRestore, 'editor-primary'));
        }
        else { mode = 'approved'; messageScreen('Cut applied', 'Your private feed plays the edited episode.', 'Refresh the feed in your player to download it again.', button('Restore original…', confirmRestore), button('Done', leave, 'editor-primary')); }
      }), button('Restore original', restore, 'editor-primary'));
  }
  async function restore() {
    if (busy || mode !== 'restore') return;
    busy = true;
    setCommitting(true);
    const controls = body.querySelectorAll('button');
    for (const control of controls) control.disabled = true;
    try {
      await request('restore', { feed: feed.id, episode: episode.id, version: currentEpisode.version });
      if (!isAlive()) return;
      drafts.delete(currentEpisode.version);
      edited = false;
      restoreAction.disabled = true;
      closeSession(session);
      session = null;
      mode = 'restored';
      messageScreen('Original restored', 'Your private feed now plays the full episode.', 'Refresh the feed in your player to download it again.', element('span'), button('Done', leave, 'editor-primary'));
    } catch {
      if (isAlive()) changed(true);
    } finally {
      busy = false;
      setCommitting(false);
      for (const control of controls) control.disabled = false;
    }
  }

  // Opening may finish after navigation; retain its response so its scratch session can be closed.
  void api('open', { feed: feed.id, episode: episode.id, version: episode.version }).then(result => {
    if (!isAlive()) { closeSession(result.session); return; }
    session = result.session;
    duration = result.duration_ms;
    if (!Number.isSafeInteger(duration) || duration <= 0) throw new Error('This recording has no playable audio.');
    edited = result.edited;
    mp3 = result.clock === 'ffmpeg-decoded-v1';
    restoreAction.disabled = !edited;
    const stored = drafts.get(episode.version) || result.cut;
    selection = stored ? { start_ms: stored.start_ms, end_ms: stored.end_ms } : null;
    if (selection && !(selection.start_ms >= 0 && selection.end_ms > selection.start_ms && selection.end_ms <= duration)) selection = null;
    restoreOnly = edited && !result.cut;
    viewSize = Math.min(duration, WINDOW_MS);
    cursor = selection ? Math.max(0, selection.start_ms - 6000) : 0;
    viewStart = clamp(cursor - viewSize / 3, 0, Math.max(0, duration - viewSize));
    overview.max = String(duration);
    transport.max = String(duration);
    durationLabel.textContent = timestamp(duration);
    seek.setAttribute('aria-valuemax', duration);
    if (restoreOnly) {
      mode = 'restore-only';
      messageScreen('This episode has multiple cuts', 'Restore the original before making a new single cut.', 'Your existing edit will stay in place until you confirm a change.', button('Back to episodes', leave), button('Restore original…', confirmRestore, 'editor-primary'));
    } else renderEditor();
  }).catch(error => {
    if (!isAlive()) return;
    showError(error);
    if (mode === 'loading') {
      status.textContent = 'Could not open this recording.';
      body.append(button('Back to episodes', leave));
    }
  });
  return dispose;
}
