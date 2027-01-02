import { api, cover } from './shared.js';
import { openEditor } from './editor.js';
import { invitationControl, forgetInvitation } from './community.js';

const drafts = new Map();
const pageSize = 24;

// Display dates are publisher text, not sortable timestamps. Preserve each
// publisher's episode order and interleave shows rather than inventing recency.
function acrossShows(feeds) {
  const episodes = [];
  let active = feeds.filter(feed => feed.episodes.length);
  for (let index = 0; active.length; index++) {
    for (const feed of active) episodes.push({ feed, episode: feed.episodes[index] });
    active = active.filter(feed => feed.episodes.length > index + 1);
  }
  return episodes;
}

function draftWave(draft) {
  if (!Array.isArray(draft.peaks) || !draft.peaks.length ||
      !draft.peaks.every(value => Number.isFinite(value) && value >= 0 && value <= 1) ||
      !Number.isFinite(draft.from) || !Number.isFinite(draft.to) || draft.to <= draft.from) return null;
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 240 46');
  svg.setAttribute('aria-hidden', 'true');
  svg.classList.add('lib-draft-wave');
  const bins = Math.min(80, draft.peaks.length);
  for (let index = 0; index < bins; index++) {
    const first = Math.floor(index * draft.peaks.length / bins);
    const end = Math.floor((index + 1) * draft.peaks.length / bins);
    let peak = 0;
    for (let sample = first; sample < end; sample++) peak = Math.max(peak, draft.peaks[sample]);
    const time = draft.from + (index + .5) / bins * (draft.to - draft.from);
    const height = Math.max(1, peak * 44);
    const x = (index + .5) / bins * 240;
    const path = document.createElementNS(svg.namespaceURI, 'path');
    path.setAttribute('d', `M${x} ${23 - height / 2}v${height}`);
    if (time >= draft.start_ms && time < draft.end_ms) path.classList.add('lib-wave-cut');
    svg.append(path);
  }
  return svg;
}
const icons = {
  back: ['M20 12H4m6-6-6 6 6 6'],
  next: ['m9 5 7 7-7 7'],
  plus: ['M12 5v14M5 12h14'],
  search: ['M10.5 18a7.5 7.5 0 1 0 0-15 7.5 7.5 0 0 0 0 15Zm5.5-2 6 6'],
  settings: ['M3 5h9m4 0h5M3 12h3m4 0h11M3 19h11m4 0h3', 'M16 5a2 2 0 1 0-4 0 2 2 0 0 0 4 0ZM10 12a2 2 0 1 0-4 0 2 2 0 0 0 4 0ZM18 19a2 2 0 1 0-4 0 2 2 0 0 0 4 0Z'],
  copy: ['M8 8h13v14H8zM16 8V2H3v14h5'],
  lock: ['M6 10V7a6 6 0 0 1 12 0v3M4 10h16v12H4zM12 14v4'],
  check: ['m4 12 5 5L21 5'],
  draft: ['m4 15-1 6 6-1L21 8l-5-5L4 15Zm10-10 5 5'],
  more: ['M4 12h.01M12 12h.01M20 12h.01'],
  refresh: ['M20 5v6h-6M4 19v-6h6', 'M5 8a8 8 0 0 1 13-3l2 6M4 13l2 6a8 8 0 0 0 13-3'],
};

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  svg.classList.add('lib-icon', `lib-icon-${name}`);
  for (const d of icons[name]) {
    const path = document.createElementNS(svg.namespaceURI, 'path');
    path.setAttribute('d', d);
    svg.append(path);
  }
  return svg;
}

function button(text, action, className = '', glyph) {
  const node = el('button', `lib-button ${className}`);
  node.type = 'button';
  if (glyph) node.append(icon(glyph));
  if (text) node.append(el('span', '', text));
  node.addEventListener('click', action);
  return node;
}

function iconButton(label, glyph, action) {
  const node = button('', action, 'lib-icon-button', glyph);
  node.setAttribute('aria-label', label);
  node.title = label;
  return node;
}

function artwork(feed, className) {
  const frame = el('span', `lib-art ${className || ''}`);
  frame.append(cover(feed));
  return frame;
}

function formatBytes(value) {
  if (value >= 1024 ** 3) return `${Number((value / 1024 ** 3).toFixed(2))} GiB`;
  if (value >= 1024 ** 2) return `${Number((value / 1024 ** 2).toFixed(1))} MiB`;
  if (value >= 1024) return `${Number((value / 1024).toFixed(1))} KiB`;
  return `${value} bytes`;
}

function ageLabel(seconds) {
  if (seconds % 86400 === 0) return `${seconds / 86400} ${seconds === 86400 ? 'day' : 'days'}`;
  if (seconds % 3600 === 0) return `${seconds / 3600} ${seconds === 3600 ? 'hour' : 'hours'}`;
  return `${seconds} seconds`;
}

function updatedLabel(seconds) {
  if (seconds === null || seconds === undefined) return 'Not refreshed yet';
  const minutes = Math.max(0, Math.floor((Date.now() / 1000 - seconds) / 60));
  if (minutes < 1) return 'Updated just now';
  if (minutes < 60) return `Updated ${minutes} min ago`;
  if (minutes < 1440) return `Updated ${Math.floor(minutes / 60)} hr ago`;
  return `Updated ${Math.floor(minutes / 1440)} days ago`;
}

export function mount(root) {
  let data;
  let selected;
  let screen = 'library';
  let phoneEpisodes = false;
  const mobile = matchMedia('(max-width: 760px)');
  let feedPage = 0;
  let episodePage = 0;
  let filtersOpen = false;
  let filter = 'all';
  let podcastQuery = '';
  let episodeQuery = '';
  let podcastSearch = false;
  let episodeSearch = false;
  let busy = true;
  let epoch = 0;
  let controller;
  let notice = '';
  let problem = '';
  let status;
  let railStatus;
  let content;

  const feed = () => data?.feeds.find(item => item.id === selected);

  function message(text, error = false) {
    notice = error ? '' : text;
    problem = error ? text : '';
    for (const node of [status, railStatus]) {
      if (!node) continue;
      node.classList.toggle('lib-error', error);
      node.setAttribute('role', error ? 'alert' : 'status');
      node.textContent = text;
      node.hidden = !text;
    }
  }

  function setBusy(value) {
    busy = value;
    root.setAttribute('aria-busy', String(value));
    root.querySelectorAll('button, input, select, summary').forEach(node => {
      if ('disabled' in node) node.disabled = value;
      else node.setAttribute('aria-disabled', String(value));
    });
  }

  async function load() {
    controller?.abort();
    controller = new AbortController();
    const request = ++epoch;
    setBusy(true);
    try {
      const result = await api('library', {}, controller.signal);
      if (request !== epoch) return;
      data = result;
      const versions = new Set(data.feeds.flatMap(item => item.episodes.map(episode => episode.version)));
      for (const version of drafts.keys()) if (!versions.has(version)) drafts.delete(version);
      if (!feed()) selected = data.feeds[0]?.id;
      busy = false;
      render();
    } catch (error) {
      if (request !== epoch || error.name === 'AbortError') return;
      busy = false;
      render();
      message(error.message, true);
    }
  }

  function go(next, focus = true) {
    if (busy) return;
    screen = next;
    notice = '';
    problem = '';
    render(focus);
  }

  async function command(name, payload, next, success) {
    if (busy) return;
    const request = epoch;
    setBusy(true);
    message(name === 'refresh' ? 'Refreshing feed...' : 'Saving...');
    try {
      const result = await api(name, payload);
      if (request !== epoch) return;
      if (name === 'add') {
        selected = result.feed;
        phoneEpisodes = true;
      }
      if (name === 'remove') phoneEpisodes = false;
      screen = next;
      notice = success;
      problem = '';
      await load();
    } catch (error) {
      if (request !== epoch) return;
      setBusy(false);
      message(error.message, true);
    }
  }

  async function copyLink(host) {
    if (busy || !feed()) return;
    host.querySelector('.lib-copy-fallback')?.remove();
    const request = epoch;
    const id = selected;
    setBusy(true);
    message('');
    try {
      const { url } = await api('link', { feed: id });
      if (request !== epoch || id !== selected) return;
      try {
        await navigator.clipboard.writeText(url);
        if (request === epoch) message('Feed link copied. Share it only with a podcast app you trust.');
      } catch {
        if (request !== epoch) return;
        const fallback = el('div', 'lib-copy-fallback');
        const label = el('label', '', 'Copy this private feed link. Anyone with it can read the feed and audio.');
        const input = el('input', 'lib-input');
        input.type = 'text';
        input.readOnly = true;
        input.value = url;
        input.setAttribute('aria-label', 'Private feed link');
        label.append(input);
        fallback.append(label, button('Hide link', () => fallback.remove()));
        host.append(fallback);
        input.focus();
        input.select();
      }
    } catch (error) {
      if (request === epoch) message(error.message, true);
    } finally {
      if (request === epoch) setBusy(false);
    }
  }

  function settingsPayload(changes) {
    return {
      max_cache_bytes: data.max_cache_bytes,
      max_age_secs: data.max_age_secs,
      allow_mp3_reencode: data.allow_mp3_reencode,
      community_server: data.community_server,
      ...changes,
    };
  }

  function searchField(label, value, change) {
    const wrapper = el('label', 'lib-search');
    const input = el('input');
    input.type = 'search';
    input.value = value;
    input.placeholder = label;
    input.setAttribute('aria-label', label);
    input.autocomplete = 'off';
    input.addEventListener('input', () => change(input.value));
    wrapper.append(icon('search'), input);
    return wrapper;
  }

  function header() {
    const bar = el('header', 'lib-header');
    const home = button('', () => { phoneEpisodes = false; episodePage = 0; go('library'); }, 'lib-home');
    home.setAttribute('aria-label', 'Soundskip library');
    const logo = el('img', 'lib-logo');
    logo.src = '/logo.svg';
    logo.alt = 'Soundskip';
    home.append(logo);
    const settings = button('Settings', () => go('settings'), 'lib-settings-button', mobile.matches ? 'more' : 'settings');
    settings.setAttribute('aria-label', 'Settings');
    if (['settings', 'storage', 'mp3', 'service'].includes(screen)) settings.setAttribute('aria-current', 'page');
    bar.append(home);
    if (mobile.matches) {
      const search = iconButton(screen === 'subscriptions' ? 'Find a podcast' : 'Find an episode', 'search', () => {
        if (screen === 'subscriptions') {
          podcastSearch = !podcastSearch;
          if (!podcastSearch) podcastQuery = '';
        } else {
          episodeSearch = !episodeSearch;
          if (!episodeSearch) episodeQuery = '';
          screen = 'library';
        }
        episodePage = 0;
        render();
        root.querySelector(screen === 'subscriptions' ? '.lib-podcast-search input' : '.lib-episode-search input')?.focus();
      });
      search.setAttribute('aria-expanded', String(screen === 'subscriptions' ? podcastSearch : episodeSearch));
      bar.append(search, iconButton('Add podcast', 'plus', () => go('add')), settings);
    } else {
      bar.append(settings, button('Add podcast', () => go('add'), 'lib-primary lib-header-add', 'plus'));
    }
    return bar;
  }

  function sidebar() {
    const rail = el('aside', 'lib-sidebar');
    const heading = el('div', 'lib-rail-heading');
    if (mobile.matches) heading.append(iconButton('Back to library', 'back', () => { phoneEpisodes = false; go('library'); }));
    heading.append(el('h2', '', 'Podcasts'));
    const toggle = iconButton('Find a podcast', 'search', () => {
      podcastSearch = !podcastSearch;
      if (!podcastSearch) podcastQuery = '';
      render();
      if (podcastSearch) root.querySelector('.lib-podcast-search input')?.focus();
    });
    toggle.setAttribute('aria-expanded', String(podcastSearch));
    heading.append(toggle, button('Add podcast', () => go('add'), 'lib-primary lib-phone-add', 'plus'));
    const search = searchField('Find a podcast', podcastQuery, value => {
      podcastQuery = value;
      feedPage = 0;
      fillFeeds(list);
    });
    search.classList.add('lib-podcast-search');
    search.classList.toggle('lib-search-open', podcastSearch);
    const list = el('nav', 'lib-feeds');
    list.setAttribute('aria-label', 'Podcasts');
    fillFeeds(list);
    railStatus = el('p', 'lib-message lib-list-message');
    railStatus.hidden = true;
    rail.append(heading, railStatus, search, list);
    return rail;
  }

  function fillFeeds(list) {
    list.replaceChildren();
    const found = (data?.feeds || []).filter(item => item.title.toLocaleLowerCase().includes(podcastQuery.toLocaleLowerCase()));
    feedPage = Math.min(feedPage, Math.max(0, Math.ceil(found.length / pageSize) - 1));
    for (const item of found.slice(feedPage * pageSize, (feedPage + 1) * pageSize)) {
      const row = button('', () => {
        if (busy) return;
        selected = item.id;
        phoneEpisodes = true;
        episodeQuery = '';
        episodePage = 0;
        filter = 'all';
        go('library');
      }, 'lib-feed');
      if (selected === item.id && screen === 'library') row.setAttribute('aria-current', 'page');
      const text = el('span', 'lib-feed-text');
      text.append(el('span', 'lib-feed-title', item.title));
      const latest = item.episodes[0];
      text.append(el('span', 'lib-feed-latest', latest?.title || 'No episodes yet'));
      if (latest?.date) text.append(el('span', 'lib-feed-date', latest.date));
      row.append(artwork(item), text, icon('next'));
      list.append(row);
    }
    if (!found.length && data?.feeds.length) list.append(el('p', 'lib-empty-search', 'No podcasts match your search.'));
    pagination(list, found.length, feedPage, page => { feedPage = page; fillFeeds(list); list.querySelector('button')?.focus(); }, 'podcasts');
  }

  function pagination(list, count, page, change, label) {
    if (count <= pageSize) return;
    const controls = el('div', 'lib-pagination');
    if (page > 0) controls.append(button(`Previous ${label}`, () => change(page - 1)));
    controls.append(el('span', '', `${page * pageSize + 1}-${Math.min(count, (page + 1) * pageSize)} of ${count}`));
    if ((page + 1) * pageSize < count) controls.append(button(`Next ${label}`, () => change(page + 1)));
    list.append(controls);
  }

  function back(text, next) {
    return button(text, () => go(next), 'lib-back', 'back');
  }

  function pageTitle(title, next = 'settings') {
    const heading = el('div', 'lib-page-heading');
    const previous = iconButton('Back', 'back', () => go(next));
    heading.append(previous, el('h1', '', title));
    content.append(heading);
  }

  function paragraphs(parent, lines) {
    for (const text of lines) parent.append(el('p', 'lib-copy', text));
  }

  function actions(parent, primary, action, cancel = 'Cancel', next = 'settings') {
    const footer = el('div', 'lib-actions');
    if (cancel) footer.append(button(cancel, () => go(next)));
    footer.append(button(primary, action, 'lib-primary'));
    parent.append(footer);
  }

  function selectedHeading(managing = false) {
    const item = feed();
    const mobileNav = el('div', 'lib-episode-nav');
    mobileNav.append(button('Podcasts', () => {
      phoneEpisodes = false;
      episodePage = 0;
      filter = 'all';
      episodeQuery = '';
      episodeSearch = false;
      go('library');
    }, 'lib-back', 'back'));
    mobileNav.append(iconButton('Find an episode', 'search', () => {
      episodeSearch = !episodeSearch;
      if (!episodeSearch) episodeQuery = '';
      if (screen !== 'library') screen = 'library';
      render();
      if (episodeSearch) root.querySelector('.lib-episode-search input')?.focus();
    }));
    mobileNav.append(iconButton('Manage feed', 'more', () => go('manage')));
    const heading = el('div', `lib-feed-heading${managing ? ' lib-managing-heading' : ''}`);
    if (managing) heading.append(iconButton('Back to episodes', 'back', () => go('library')));
    const text = el('div', 'lib-feed-heading-text');
    text.append(el('h1', '', item.title));
    const meta = el('p', 'lib-feed-meta');
    if (!item.public) meta.append(icon('lock'));
    meta.append(el('span', '', item.public ? 'Public feed' : 'Private feed'));
    meta.append(el('span', 'lib-updated', ` · ${updatedLabel(item.updated)}`));
    text.append(meta);
    heading.append(artwork(item), text);
    if (!managing) heading.append(button('Copy feed link', () => copyLink(content), 'lib-outline lib-copy-link', 'copy'));
    heading.append(iconButton('Manage feed', 'more', () => go('manage')));
    if (!managing) content.append(mobileNav);
    content.append(heading);
  }

  function episodeState(episode) {
    if (episode.edited && drafts.has(episode.version)) return ['Cut applied · Draft', 'draft', 'lib-draft'];
    if (episode.edited) return ['Cut applied', 'check', 'lib-edited'];
    if (drafts.has(episode.version)) return ['Draft cut', 'draft', 'lib-draft'];
    return ['Original', null, ''];
  }

  function fillEpisodes(list, crossShow = false) {
    list.replaceChildren();
    const source = crossShow ? acrossShows(data.feeds) : feed().episodes.map(episode => ({ feed: feed(), episode }));
    const episodes = source.filter(({ feed: item, episode }) => {
      if (filter === 'drafts' && !drafts.has(episode.version)) return false;
      if (filter === 'edited' && !episode.edited) return false;
      const title = crossShow ? `${episode.title} ${item.title}` : episode.title;
      return title.toLocaleLowerCase().includes(episodeQuery.toLocaleLowerCase());
    });
    if (crossShow) episodes.sort((a, b) => Number(drafts.has(b.episode.version)) - Number(drafts.has(a.episode.version)));
    episodePage = Math.min(episodePage, Math.max(0, Math.ceil(episodes.length / pageSize) - 1));
    for (const { feed: item, episode } of episodes.slice(episodePage * pageSize, (episodePage + 1) * pageSize)) {
      const draft = drafts.get(episode.version);
      const row = button('', () => {
        if (busy) return;
        selected = item.id;
        ++epoch;
        controller?.abort();
        screen = 'editor';
        openEditor(root, item, episode, () => {
          screen = 'library';
          notice = '';
          problem = '';
          load();
        }, drafts, data.allow_mp3_reencode, data.community_server);
      }, `lib-episode${crossShow ? ' lib-cross-episode' : ''}${draft ? ' lib-has-draft' : ''}`);
      const title = el('span', 'lib-episode-title', episode.title);
      const meta = el('span', 'lib-episode-meta', (crossShow ? [item.title, draft ? null : episode.duration] : [episode.date, episode.duration]).filter(Boolean).join(' · '));
      const [label, glyph, className] = episodeState(episode);
      const state = el('span', `lib-episode-state ${className}`);
      if (glyph && !crossShow) state.append(icon(glyph));
      state.append(el('span', '', label));
      row.append(title, meta);
      if (crossShow) {
        row.append(artwork(item));
        if (draft) {
          const preview = el('span', 'lib-draft-preview');
          const wave = draftWave(draft);
          if (wave) preview.append(wave);
          if (Number.isFinite(draft.start_ms) && Number.isFinite(draft.end_ms) && draft.end_ms > draft.start_ms) {
            state.append(el('span', 'lib-draft-duration', `${Number(((draft.end_ms - draft.start_ms) / 1000).toFixed(1))} sec`));
          }
          preview.append(state);
          row.append(preview);
        } else if (episode.edited) meta.append(el('span', 'lib-applied-label', ' · Cut applied'));
      } else row.append(state);
      row.append(icon(crossShow && !draft ? 'more' : 'next'));
      list.append(row);
    }
    if (!episodes.length) {
      const text = source.length ? 'No episodes match this view.' : 'No episodes yet. Refresh a feed to check for episodes.';
      list.append(el('p', 'lib-empty-search', text));
    }
    pagination(list, episodes.length, episodePage, page => { episodePage = page; fillEpisodes(list, crossShow); list.querySelector('button')?.focus(); }, 'episodes');
  }

  function library() {
    if (!feed()) {
      const empty = el('div', 'lib-empty');
      empty.append(el('h1', '', 'Your podcasts, on your host'));
      paragraphs(empty, ['Add a feed to make a private subscription link for your podcast app.', 'Audio and edits stay on your host. You preview and approve each cut.']);
      empty.append(button('Add podcast', () => go('add'), 'lib-primary', 'plus'));
      content.append(empty);
      return;
    }
    const crossShow = mobile.matches && !phoneEpisodes;
    if (crossShow) {
      if (!filtersOpen) filter = 'all';
      const podcasts = el('section', 'lib-shelf');
      const heading = el('div', 'lib-shelf-heading');
      heading.append(el('h1', '', 'Podcasts'), button('View all', () => { feedPage = 0; go('subscriptions'); }, 'lib-view-all'));
      const shelf = el('nav', 'lib-shelf-podcasts');
      shelf.setAttribute('aria-label', 'Podcast shelf');
      for (const item of data.feeds.slice(0, 4)) {
        const tile = button('', () => {
          selected = item.id;
          phoneEpisodes = true;
          episodeQuery = '';
          episodePage = 0;
          filter = 'all';
          go('library');
        }, 'lib-shelf-podcast');
        tile.setAttribute('aria-label', item.title);
        tile.title = item.title;
        tile.append(artwork(item));
        shelf.append(tile);
      }
      podcasts.append(heading, shelf);
      const headingEpisodes = el('div', 'lib-home-heading');
      headingEpisodes.append(el('h2', '', 'Episodes'));
      const toggleFilters = iconButton('Filter episodes', 'settings', () => { filtersOpen = !filtersOpen; render(); root.querySelector('.lib-home-heading button')?.focus(); });
      toggleFilters.setAttribute('aria-expanded', String(filtersOpen));
      headingEpisodes.append(toggleFilters);
      content.append(podcasts, headingEpisodes);
    } else selectedHeading();
    const tabs = el('div', 'lib-tabs');
    tabs.hidden = crossShow && !filtersOpen;
    tabs.setAttribute('role', 'group');
    tabs.setAttribute('aria-label', 'Filter episodes');
    for (const [key, label] of [['all', 'All episodes'], ['drafts', 'Drafts'], ['edited', 'Edited']]) {
      const tab = button(label, () => {
        filter = key;
        episodePage = 0;
        render();
        root.querySelector('.lib-tab[aria-pressed="true"]')?.focus();
      }, 'lib-tab');
      tab.setAttribute('aria-pressed', String(filter === key));
      if (key !== 'all') {
        const count = (crossShow ? data.feeds.flatMap(item => item.episodes) : feed().episodes).filter(episode => key === 'edited' ? episode.edited : drafts.has(episode.version)).length;
        tab.append(el('span', 'lib-count', String(count)));
      }
      tabs.append(tab);
    }
    const toggle = iconButton('Find an episode', 'search', () => {
      episodeSearch = !episodeSearch;
      if (!episodeSearch) episodeQuery = '';
      render();
      if (episodeSearch) root.querySelector('.lib-episode-search input')?.focus();
    });
    toggle.setAttribute('aria-expanded', String(episodeSearch));
    tabs.append(toggle);
    content.append(tabs);
    const list = el('div', 'lib-episodes');
    if (episodeSearch) {
      const search = searchField('Find an episode', episodeQuery, value => { episodeQuery = value; episodePage = 0; fillEpisodes(list, crossShow); });
      search.classList.add('lib-episode-search');
      content.append(search);
    }
    fillEpisodes(list, crossShow);
    content.append(list);
  }

  function manage() {
    if (!feed()) { library(); return; }
    selectedHeading(true);
    content.append(el('h2', 'lib-section-title', 'Manage feed'));
    const link = el('section', 'lib-manage-link');
    link.append(button('Copy feed link', () => copyLink(link), 'lib-primary'));
    link.append(el('h3', 'lib-body-heading', 'Feed link'));
    paragraphs(link, ['Anyone with this link can read this private feed and its audio.', 'Share it only with a podcast app you trust.']);
    content.append(link);
    content.append(settingRow('Refresh feed', 'Fetch the latest episodes from the publisher.', updatedLabel(feed().updated), () => command('refresh', { feed: selected }, 'manage', 'Feed refreshed.'), 'refresh'));
    content.append(settingRow('Rotate link', 'The current feed and audio links will stop working. Use the new link in your podcast app.', '', () => go('rotate')));
    content.append(settingRow('Remove podcast', 'Removes this subscription and disables its feed and audio links. Cached audio expires as usual. Your app keeps its downloads.', '', () => go('remove')));
  }

  function confirmFeed() {
    if (!feed()) { library(); return; }
    selectedHeading(true);
    const rotating = screen === 'rotate';
    content.append(el('h2', 'lib-section-title', rotating ? 'Rotate feed link?' : 'Remove this podcast?'));
    paragraphs(content, rotating ? [
      'The current feed and audio links will stop working.',
      'Replace the subscription link in your podcast app.',
      'Audio already downloaded by your app will stay there.',
    ] : [
      'The feed and its audio links will stop working.',
      'Cached audio expires as usual. Your podcast app keeps its downloads.',
      'You can add the podcast again later with a new link.',
    ]);
    actions(content, rotating ? 'Rotate link' : 'Remove podcast', () => command(rotating ? 'rotate' : 'remove', { feed: selected }, rotating ? 'manage' : 'library', rotating ? 'Link rotated. Copy the new feed link into your podcast app.' : 'Podcast removed.'), 'Cancel', 'manage');
  }

  function field(parent, labelText, type, value = '') {
    const label = el('label', 'lib-field', labelText);
    const input = el('input', 'lib-input');
    input.type = type;
    input.value = value;
    input.autocomplete = 'off';
    input.spellcheck = false;
    label.append(input);
    parent.append(label);
    return input;
  }

  function add() {
    pageTitle('Add podcast', 'library');
    const form = el('form', 'lib-form');
    form.autocomplete = 'off';
    const url = field(form, 'Feed URL', 'url');
    url.required = true;
    url.maxLength = 16384;
    url.placeholder = 'https://feeds.example/podcast.xml';
    const details = el('details', 'lib-credentials');
    details.append(el('summary', '', 'Publisher credentials (optional)'));
    const authorization = field(details, 'Authorization header', 'password');
    authorization.maxLength = 8192;
    paragraphs(details, ['Enter the full Authorization header supplied by your publisher. Credentials stay on your host.']);
    form.append(details, el('h2', 'lib-body-heading', 'Private and local by default'));
    paragraphs(form, ['Your host downloads the feed and audio from the publisher.', 'No community lookups for private feeds.']);
    const footer = el('div', 'lib-actions');
    const submit = el('button', 'lib-button lib-primary', 'Add podcast');
    submit.type = 'submit';
    footer.append(submit);
    form.append(footer);
    form.addEventListener('submit', event => {
      event.preventDefault();
      if (busy || !form.reportValidity()) return;
      const payload = { url: url.value.trim(), authorization: authorization.value || null };
      authorization.value = '';
      url.value = '';
      command('add', payload, 'added', 'Podcast added.');
    });
    content.append(form);
  }

  function added() {
    pageTitle('Podcast added', 'library');
    if (feed()) {
      const card = el('div', 'lib-added-feed');
      card.append(artwork(feed()), el('h2', '', feed().title));
      content.append(card);
    }
    paragraphs(content, ['Copy this private feed link into your podcast app.', 'Anyone with the link can read the feed and its audio. Share it only with an app you trust.']);
    const row = el('div', 'lib-actions');
    row.append(button('Go to episodes', () => go('library')), button('Copy feed link', () => copyLink(content), 'lib-primary', 'copy'));
    content.append(row);
  }

  function settingRow(title, description, value, action, glyph = 'next') {
    const row = button('', action, 'lib-setting-row');
    const text = el('span', 'lib-setting-text');
    text.append(el('span', 'lib-setting-title', title));
    if (description) text.append(el('span', 'lib-setting-description', description));
    row.append(text);
    if (value) row.append(el('span', 'lib-setting-value', value));
    row.append(icon(glyph));
    return row;
  }

  function usage(parent) {
    const progress = el('progress', 'lib-storage-progress');
    progress.max = data.max_cache_bytes;
    progress.value = Math.min(data.cached_bytes, data.max_cache_bytes);
    progress.setAttribute('aria-label', `${formatBytes(data.cached_bytes)} cached audio used of ${formatBytes(data.max_cache_bytes)}`);
    parent.append(progress);
  }

  function settings() {
    content.append(el('h1', 'lib-settings-title', 'Settings'), back('Back to library', 'library'));
    const storage = button('', () => go('storage'), 'lib-storage-card');
    const row = el('span', 'lib-storage-heading');
    row.append(el('span', 'lib-setting-title', 'Storage'), el('span', '', `${formatBytes(data.cached_bytes)} of ${formatBytes(data.max_cache_bytes)}`), icon('next'));
    storage.append(row);
    usage(storage);
    storage.append(el('span', 'lib-setting-description', `Keep audio for up to ${ageLabel(data.max_age_secs)}. Older files may expire sooner if the cache fills.`));
    content.append(storage);
    content.append(settingRow('MP3 re-encoding', 'Allow local edits to MP3 episodes.', data.allow_mp3_reencode ? 'On' : 'Off', () => go('mp3')));
    content.append(settingRow('Community service', 'Configure a service for public episode marker lookups.', data.community_server ? 'Configured' : 'Not configured', () => go('service')));
  }

  function storage() {
    pageTitle('Storage');
    const used = el('div', 'lib-storage-heading lib-storage-used');
    used.append(el('h2', '', `${formatBytes(data.cached_bytes)} used`), el('span', '', `${formatBytes(data.max_cache_bytes)} capacity`));
    content.append(used);
    usage(content);
    paragraphs(content, ['Cached audio only. Temporary files use additional space.']);
    const form = el('form', 'lib-form lib-storage-form');
    const limit = field(form, 'Cache limit (MiB)', 'number', String(data.max_cache_bytes / 1024 ** 2));
    limit.required = true;
    const minimum = data.max_media_bytes / 1024 ** 2;
    const minimumMessage = `Use at least ${minimum} MiB to fit the configured maximum media file size.`;
    limit.min = String(minimum);
    limit.max = String(1024 ** 2);
    limit.step = 'any';
    const help = el('p', 'lib-copy', minimumMessage);
    help.id = 'lib-cache-minimum';
    form.append(help);
    limit.setAttribute('aria-describedby', help.id);
    limit.addEventListener('input', () => {
      limit.setCustomValidity(limit.validity.rangeUnderflow ? minimumMessage : '');
    });
    const age = field(form, 'Maximum age (days)', 'number', String(data.max_age_secs / 86400));
    age.required = true;
    age.min = String(1 / 86400);
    age.max = '365';
    age.step = 'any';
    paragraphs(form, [`Media expires after ${ageLabel(data.max_age_secs)}, or sooner when space is needed.`, 'Refresh the feed to get a new link when an episode expires.']);
    const footer = el('div', 'lib-actions');
    footer.append(button('Cancel', () => go('settings')));
    const save = el('button', 'lib-button lib-primary', 'Save storage');
    save.type = 'submit';
    footer.append(save);
    form.append(footer);
    form.addEventListener('submit', event => {
      event.preventDefault();
      if (!form.reportValidity()) return;
      command('settings', settingsPayload({ max_cache_bytes: Math.round(Number(limit.value) * 1024 ** 2), max_age_secs: Math.round(Number(age.value) * 86400) }), 'settings', 'Storage settings saved.');
    });
    content.append(form);
  }

  function mp3() {
    pageTitle('MP3 re-encoding');
    content.append(el('h2', 'lib-section-title', data.allow_mp3_reencode ? 'MP3 editing is enabled' : 'Allow MP3 editing on this host?'));
    paragraphs(content, ['To apply a cut, FFmpeg makes a new MP3. Re-encoding can reduce audio quality.', 'You still preview and approve every edit. The original stays available while it is cached.']);
    actions(content, data.allow_mp3_reencode ? 'Disable MP3 editing' : 'Allow MP3 editing', () => command('settings', settingsPayload({ allow_mp3_reencode: !data.allow_mp3_reencode }), 'settings', data.allow_mp3_reencode ? 'MP3 editing disabled.' : 'MP3 editing enabled.'), data.allow_mp3_reencode ? 'Keep enabled' : 'Keep disabled');
  }

  function service() {
    pageTitle('Community service');
    const form = el('form', 'lib-form');
    const url = field(form, 'Service URL', 'url', data.community_server || '');
    url.placeholder = 'https://markers.example';
    url.maxLength = 16384;
    paragraphs(form, ['Saving will not contact the service. Leave the URL empty to disconnect it.', 'Private feeds never use community lookups.']);
    if (data.community_server) {
      const invitation = invitationControl(data.community_server);
      form.append(invitation);
      url.addEventListener('input', () => {
        invitation.hidden = url.value.trim() !== data.community_server;
      });
    }
    const footer = el('div', 'lib-actions');
    footer.append(button('Cancel', () => go('settings')));
    const save = el('button', 'lib-button lib-primary', 'Save service');
    save.type = 'submit';
    footer.append(save);
    form.append(footer);
    form.addEventListener('submit', event => {
      event.preventDefault();
      if (!form.reportValidity()) return;
      if (url.value.trim() !== data.community_server) forgetInvitation();
      command('settings', settingsPayload({ community_server: url.value.trim() || null }), 'settings', 'Community service setting saved. No service request was sent.');
    });
    content.append(form);
  }

  function render(focus = false) {
    if (screen === 'editor') return;
    const task = !['library', 'subscriptions', 'settings'].includes(screen);
    const shell = el('div', `lib-shell lib-screen-${screen}${task ? ' lib-task' : ''}${phoneEpisodes ? ' lib-phone-episodes' : ''}${!data?.feeds.length ? ' lib-no-feeds' : ''}${mobile.matches && !phoneEpisodes ? ' lib-shelf-home' : ''}`);
    shell.append(header());
    const body = el('div', 'lib-body');
    railStatus = null;
    if ((!mobile.matches && !task) || screen === 'subscriptions') body.append(sidebar());
    content = el('section', 'lib-content');
    content.setAttribute('aria-label', 'Library content');
    status = el('p', 'lib-message');
    status.hidden = true;
    content.append(status);
    if (!data) {
      content.append(el('h1', '', 'Podcasts'), el('p', 'lib-copy', busy ? 'Loading your library...' : 'Could not load your library.'));
      if (!busy) content.append(button('Try again', () => load(), 'lib-outline'));
    } else {
      const pages = { library, subscriptions: () => {}, manage, rotate: confirmFeed, remove: confirmFeed, add, added, settings, storage, mp3, service };
      (pages[screen] || library)();
    }
    body.append(content);
    shell.append(body);
    root.replaceChildren(shell);
    message(problem || notice, Boolean(problem));
    setBusy(busy);
    if (focus) {
      const heading = content.querySelector('h1') || shell.querySelector('h2');
      if (heading) { heading.tabIndex = -1; heading.focus(); }
    }
  }

  mobile.addEventListener('change', () => {
    if (!mobile.matches && screen === 'subscriptions') screen = 'library';
    render();
  });
  render();
  load();
}
