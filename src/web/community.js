import { api, cover } from './shared.js';

let invitation = null;
let invitationRevision = 0;
let activeReview = null;

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(text, action, className = 'community-link') {
  const node = element('button', className, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
}

export function forgetInvitation() {
  invitation = null;
  invitationRevision++;
  activeReview?.invitationChanged();
}

export function invitationControl(server) {
  const section = element('section', 'community-invitation');
  if (!server) {
    section.hidden = true;
    return section;
  }
  const copy = element('div');
  copy.append(element('p', '', 'Invited contributions'),
    element('p', 'community-muted', 'Use an invitation from this service. You will review each submission before sending.'));
  const status = element('p', 'community-muted');
  status.setAttribute('role', 'status');
  const showStatus = () => {
    status.textContent = invitation?.server === server
      ? `Invitation loaded for ${server}. Kept only until you reload, close this page or change the service.`
      : `Invitation applies only to ${server}. The token stays in memory and is used only when you explicitly send.`;
  };
  showStatus();
  copy.append(status);
  const input = element('input');
  input.type = 'file';
  input.hidden = true;
  input.setAttribute('aria-label', 'Invitation token file');
  const add = button('Add invitation...', () => input.click());
  input.addEventListener('change', async () => {
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    const revision = ++invitationRevision;
    invitation = null;
    activeReview?.invitationChanged();
    add.disabled = true;
    try {
      if (file.size > 251) throw new Error();
      const token = (await file.text()).replace(/\n+$/, '').replace(/\r+$/, '');
      if (!/^[\x21-\x7e]{1,249}$/.test(token)) throw new Error();
      if (revision !== invitationRevision || !section.isConnected) return;
      invitation = { server, token };
      showStatus();
      activeReview?.invitationChanged();
    } catch {
      if (revision === invitationRevision && section.isConnected) {
        status.textContent = 'Could not load this invitation. Choose a plain token file without a Bearer prefix.';
      }
    } finally {
      add.disabled = false;
    }
  });
  section.append(copy, add, input);
  return section;
}

function time(ms) {
  const tenths = Math.round(ms / 100);
  return `${Math.floor(tenths / 600)}:${String(Math.floor(tenths / 10) % 60).padStart(2, '0')}.${tenths % 10}`;
}

function selection(draft) {
  return draft && Number.isSafeInteger(draft.start_ms) && Number.isSafeInteger(draft.end_ms)
    && draft.start_ms >= 0 && draft.end_ms > draft.start_ms
    ? { start_ms: draft.start_ms, end_ms: draft.end_ms } : null;
}

export function communityReview(root, feed, episode, server, draft, back) {
  activeReview?.dispose();
  const page = element('section', 'community-page');
  const controller = new AbortController();
  const context = { feed: feed.id, episode: episode.id, version: episode.version, server };
  const manual = selection(draft);
  let alive = true;
  let generation = 0;
  let pending = null;
  let busy = false;
  let proposal;
  let refreshInvitation = () => {};
  const state = {
    dispose() {
      alive = false;
      generation++;
      pending = null;
      controller.abort();
      if (activeReview === state) activeReview = null;
    },
    invitationChanged() { refreshInvitation(); },
  };
  activeReview = state;
  const current = () => alive && activeReview === state && page.isConnected;
  const leave = () => {
    if (!current() || busy) return;
    state.dispose();
    back();
  };
  const header = element('header', 'community-header');
  const backButton = button('Back', leave);
  const titles = element('div', 'community-titles');
  const title = element('h1', '', episode.title);
  titles.append(title, element('p', 'community-muted', [feed.title, episode.date, episode.duration].filter(Boolean).join(' · ')));
  header.append(backButton, cover(feed), titles);
  const content = element('div', 'community-content');
  const error = element('p', 'community-error');
  error.setAttribute('role', 'alert');
  const footer = element('footer', 'community-footer');
  page.append(header, content, error, footer);
  root.replaceChildren(page);
  title.tabIndex = -1;
  title.focus();
  const setBusy = value => {
    busy = value;
    backButton.disabled = value;
    page.setAttribute('aria-busy', String(value));
  };
  const validScope = feed.public === true && typeof server === 'string' && server.length > 0;
  if (!validScope) {
    content.append(element('h2', '', 'Community unavailable'),
      element('p', '', 'Community actions require an explicitly public subscription and a saved community service.'));
    return;
  }

  function evidence() {
    if (!current()) return;
    generation++;
    pending = null;
    refreshInvitation = () => {};
    error.textContent = '';
    content.replaceChildren();
    footer.replaceChildren(element('p', 'community-muted', 'No cut applied.'),
      button('Review audio', leave, 'community-primary'));
    const heading = element('div', 'community-heading');
    heading.append(element('h2', '', 'Community evidence'), element('p', 'community-muted community-server', server));
    content.append(heading,
      element('p', 'community-muted', 'Lookup sends the public episode key to this service only when you ask. Results never select or approve a cut.'));
    const lookupStatus = element('p', 'community-muted');
    lookupStatus.setAttribute('role', 'status');
    const results = element('div', 'community-results');
    function showProposal() {
      results.replaceChildren();
      if (proposal === undefined) return;
      if (proposal === null) {
        results.append(element('p', '', 'No matching markers found. This does not mean the episode has no ads.'));
        return;
      }
      const pcm = proposal.clock === 'pcm8k_samples';
      results.append(element('h3', '', 'Exact boundary match'),
        element('p', 'community-muted', pcm ? 'Original PCM audio' : 'Encoded MP3 frame clock. These boundaries are not decoded playback times.'));
      const intervals = element('ul', 'community-intervals');
      for (const interval of proposal.intervals || []) {
        if (!selection(interval)) continue;
        intervals.append(element('li', 'community-range', `${time(interval.start_ms)} - ${time(interval.end_ms)}`));
      }
      results.append(intervals, element('p', '', 'Both edges match. Listen to check what is between them. No cut applied.'));
    }
    showProposal();
    const lookup = button('Look up community evidence', async () => {
      if (!current() || busy) return;
      const request = ++generation;
      setBusy(true);
      lookup.disabled = true;
      error.textContent = '';
      lookupStatus.textContent = 'Looking up evidence...';
      try {
        const result = await api('lookup', context, controller.signal);
        if (!current() || request !== generation) return;
        proposal = result;
        showProposal();
        lookupStatus.textContent = 'Lookup complete.';
      } catch {
        if (!current() || request !== generation) return;
        lookupStatus.textContent = '';
        error.textContent = 'Could not look up community evidence. No cut applied. You can try again manually.';
      } finally {
        if (current() && request === generation) {
          setBusy(false);
          lookup.disabled = false;
        }
      }
    }, 'community-primary');
    content.append(lookup, lookupStatus, results);
    const feedback = element('section', 'community-feedback');
    feedback.append(element('h3', '', 'Invited feedback'),
      element('p', 'community-muted', 'Check the observation in your invitation before you vote or report. Preparing a review contacts only your local proxy.'));
    for (const kind of ['vote', 'report']) {
      const details = element('details', 'community-action');
      details.append(element('summary', 'community-link', kind === 'vote' ? 'Vote...' : 'Report...'));
      const form = element('form', 'community-action-form');
      const observationLabel = element('label', '', 'Observation ID from your invitation');
      const observation = element('input');
      observation.type = 'text';
      observation.required = true;
      observation.maxLength = 256;
      observation.autocomplete = 'off';
      observation.spellcheck = false;
      observationLabel.append(observation);
      const choiceLabel = element('label', '', kind === 'vote' ? 'Your vote' : 'Reason');
      const choice = element('select');
      const options = kind === 'vote' ? [['positive', 'Positive'], ['negative', 'Negative']]
        : [['incorrect', 'Incorrect boundaries'], ['privacy', 'Privacy'], ['abuse', 'Abuse']];
      for (const [value, text] of options) {
        const option = element('option', '', text);
        option.value = value;
        choice.append(option);
      }
      choiceLabel.append(choice);
      const review = element('button', 'community-primary', kind === 'vote' ? 'Review vote' : 'Review report');
      review.type = 'submit';
      form.append(observationLabel, choiceLabel, review);
      form.addEventListener('submit', event => {
        event.preventDefault();
        if (!form.reportValidity()) return;
        prepare({ kind, observation: observation.value.trim(), [kind === 'vote' ? 'value' : 'reason']: choice.value });
      });
      details.append(form);
      feedback.append(details);
    }
    if (manual) {
      feedback.append(button('Share selected marker...', () => prepare({ kind: 'submit', ...manual })),
        element('p', 'community-muted', `Your manually selected PCM cut: ${time(manual.start_ms)} - ${time(manual.end_ms)}. Community evidence is not used to fill this selection.`));
    }
    content.append(feedback);
  }

  async function prepare(action) {
    if (!current() || busy) return;
    const request = ++generation;
    setBusy(true);
    error.textContent = '';
    try {
      const result = await api('prepare', { ...context, action }, controller.signal);
      if (!current() || request !== generation) return;
      if (!result || result.server !== server || typeof result.confirmation !== 'string'
          || !result.confirmation || !result.body || typeof result.body !== 'object' || Array.isArray(result.body)) {
        throw new Error();
      }
      pending = { confirmation: result.confirmation, body: result.body, action, revision: invitationRevision };
      review();
    } catch {
      if (current() && request === generation) {
        error.textContent = 'Could not prepare this review. Check that the service, episode and selection are still current. Nothing was sent to the community service.';
      }
    } finally {
      if (current() && request === generation) {
        setBusy(false);
        refreshInvitation();
      }
    }
  }

  function review() {
    const reviewed = pending;
    const { action } = reviewed;
    const kind = action.kind;
    const noun = kind === 'submit' ? 'marker' : kind;
    content.replaceChildren();
    error.textContent = '';
    const heading = kind === 'submit' ? 'Share a sponsor marker?' : kind === 'vote' ? 'Send a vote?' : 'Report a marker?';
    const summary = kind === 'submit'
      ? `${time(action.start_ms)} - ${time(action.end_ms)} · ${((action.end_ms - action.start_ms) / 1000).toFixed(1)} seconds`
      : `${kind === 'vote' ? (action.value === 'positive' ? 'Positive vote' : 'Negative vote') : { incorrect: 'Incorrect boundaries', privacy: 'Privacy', abuse: 'Abuse' }[action.reason]} · Observation ${action.observation}`;
    content.append(element('h2', '', heading), element('p', 'community-range', summary),
      element('p', 'community-description', kind === 'submit'
        ? 'Sends the public episode key, PCM boundaries, anchor hashes and a retry key.'
        : `Sends the observation ID and your ${kind === 'vote' ? 'vote' : 'reason for reporting it'}.`),
      element('p', 'community-muted', 'Audio, feed credentials and listening history stay private.'),
      element('p', 'community-muted community-server', `Destination: ${server}`));
    const outgoing = element('details', 'community-outgoing');
    outgoing.append(element('summary', 'community-link', 'Review outgoing data'),
      element('pre', '', JSON.stringify(reviewed.body, null, 2)));
    content.append(outgoing);
    const permission = element('section', 'community-permission');
    const label = element('label');
    const checkbox = element('input');
    checkbox.type = 'checkbox';
    checkbox.checked = false;
    label.append(checkbox, document.createTextNode(`I checked this public episode${kind === 'submit' ? ' and marker' : ' and observation'}, have permission to ${kind === 'submit' ? 'share it' : kind}, and am invited by this service.`));
    const scoped = element('p', 'community-muted');
    permission.append(label, scoped);
    content.append(permission);
    const send = button(`Send ${noun}`, dispatch, 'community-primary');
    const cancel = button('Cancel', () => { if (!busy) evidence(); });
    footer.replaceChildren(element('p', 'community-muted', 'This will not change your feed.'), cancel, send);
    function updatePermission() {
      const loaded = invitation?.server === server && reviewed.revision === invitationRevision;
      send.disabled = busy || !checkbox.checked || !loaded || pending !== reviewed;
      scoped.textContent = loaded
        ? `Using your pseudonymous invitation for ${server}.`
        : `Load an invitation for ${server} in settings, then prepare a new review.`;
    }
    refreshInvitation = updatePermission;
    checkbox.addEventListener('change', updatePermission);
    updatePermission();

    async function dispatch() {
      if (!current() || busy || send.disabled || !checkbox.checked || pending !== reviewed
          || reviewed.revision !== invitationRevision || invitation?.server !== server) return;
      setBusy(true);
      send.disabled = true;
      cancel.disabled = true;
      checkbox.disabled = true;
      error.textContent = '';
      try {
        await api('send', { ...context, confirmation: reviewed.confirmation, credential: invitation.token,
          public_source: true, invited: true, rights_confirmed: true }, controller.signal);
        if (!current() || pending !== reviewed) return;
        pending = null;
        refreshInvitation = () => {};
        outgoing.remove();
        permission.remove();
        content.append(element('p', 'community-success', `${noun[0].toUpperCase() + noun.slice(1)} sent. Your feed is unchanged.`));
        footer.replaceChildren(element('p', 'community-muted', 'Your feed is unchanged.'),
          button('Back to editor', leave, 'community-primary'));
      } catch {
        if (!current() || pending !== reviewed) return;
        error.textContent = 'No receipt received. The service may have accepted this request. Retry only this same reviewed request, or cancel. Nothing will retry automatically.';
        send.textContent = `Retry same ${noun}`;
      } finally {
        if (current()) {
          setBusy(false);
          cancel.disabled = false;
          checkbox.disabled = false;
          updatePermission();
        }
      }
    }
  }
  evidence();
}
