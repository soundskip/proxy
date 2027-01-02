import assert from 'node:assert/strict';
import { readFile, mkdir } from 'node:fs/promises';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
import test from 'node:test';
import { chromium } from 'playwright';

const assets = fileURLToPath(new URL('../../src/web/', import.meta.url));
const token = 'a'.repeat(64);
const csp = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' blob:; connect-src 'self'; media-src 'self' blob:; base-uri 'none'; form-action 'none'";

function libraryData() {
  return {
    feeds: [
      { id: 'field', title: 'The Field Notebook', public: false, updated: Math.floor(Date.now() / 1000) - 480, episodes: [
        { id: 'map', version: 'v-map', title: 'A Map of Small Things', date: 'May 12', duration: '2:00:00', edited: false },
        { id: 'bridge', version: 'v-bridge', title: 'Under the Old Bridge', date: 'May 5', duration: '46:20', edited: true },
        { id: 'reeds', version: 'v-reeds', title: 'Wind in the Reeds', date: 'Apr 28', duration: '54:12', edited: false },
        { id: 'path', version: 'v-path', title: 'The North Path', date: 'Apr 21', duration: '1:03:48', edited: false },
        { id: 'heron', version: 'v-heron', title: 'What the Heron Saw', date: 'Apr 14', duration: '38:15', edited: false },
      ] },
      { id: 'small', title: 'Small Hours', public: false, updated: null, episodes: [
        { id: 'train', version: 'v-train', title: 'After the Last Train', date: 'May 11', duration: '30:00', edited: false },
      ] },
      { id: 'workshop', title: 'The Workshop', public: false, updated: null, episodes: [
        { id: 'wood', version: 'v-wood', title: 'Turning Green Wood', date: 'May 9', duration: '25:00', edited: false },
      ] },
      { id: 'tide', title: 'Low Tide', public: false, updated: null, episodes: [
        { id: 'coast', version: 'v-coast', title: 'A Changing Coast', date: 'May 7', duration: '45:00', edited: false },
      ] },
    ],
    cached_bytes: 384 * 1024 ** 2,
    max_cache_bytes: 1024 ** 3,
    max_media_bytes: 256 * 1024 ** 2,
    max_age_secs: 7 * 86400,
    allow_mp3_reencode: false,
    community_server: null,
  };
}

async function app(t, options = {}) {
  const state = { data: libraryData(), calls: [], fail: null, delayLibrary: false, ...options };
  const pending = [];
  const server = createServer(async (request, response) => {
    response.setHeader('Cache-Control', 'private, no-store');
    response.setHeader('Content-Security-Policy', csp);
    try {
      const name = request.url.slice('/api/'.length);
      if (request.url.startsWith('/api/')) {
        let body = '';
        for await (const chunk of request) body += chunk;
        const payload = JSON.parse(body);
        state.calls.push({ name, payload });
        assert.equal(request.method, 'POST');
        assert.equal(request.headers.authorization, `Bearer ${token}`);
        assert.equal(request.headers['content-type'], 'application/json');
        if (state.fail === name) {
          response.writeHead(400, { 'Content-Type': 'application/json' });
          response.end(JSON.stringify({ error: 'The local command could not be completed.' }));
          return;
        }
        if (name === 'cover') {
          if (process.env.SOUNDSKIP_TEST_ART) {
            const file = { field: 'field', small: 'small', workshop: 'workshop', tide: 'tide' }[payload.feed] || 'field';
            response.writeHead(200, { 'Content-Type': 'image/png' });
            response.end(await readFile(join(process.env.SOUNDSKIP_TEST_ART, `${file}.png`)));
          } else {
            response.writeHead(200, { 'Content-Type': 'image/svg+xml' });
            response.end('<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect width="100" height="100" fill="#1c3043"/></svg>');
          }
          return;
        }
        let result = {};
        if (name === 'library') result = state.data;
        if (name === 'link') result = { url: 'http://127.0.0.1:8787/f/private-capability/feed.xml' };
        if (name === 'settings') Object.assign(state.data, payload);
        if (name === 'add') {
          state.data.feeds.push({ id: 'added', title: 'New local podcast', public: false, updated: null, episodes: [] });
          result = { feed: 'added' };
        }
        if (name === 'refresh') state.data.feeds.find(item => item.id === payload.feed).updated = Math.floor(Date.now() / 1000);
        if (name === 'remove') state.data.feeds = state.data.feeds.filter(item => item.id !== payload.feed);
        const send = () => {
          response.writeHead(200, { 'Content-Type': 'application/json' });
          response.end(JSON.stringify(result));
        };
        if (name === 'library' && state.delayLibrary) pending.push(send);
        else send();
        return;
      }
      const sources = {
        '/': ['text/html', '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Library test</title><link rel="stylesheet" href="/common.css"><link rel="stylesheet" href="/library.css"><main id="app"></main><script type="module" src="/test.js"></script>'],
        '/test.js': ['text/javascript', "import { mount } from './library.js'; mount(document.getElementById('app'));"],
        '/editor.js': ['text/javascript', `export function openEditor(root, feed, episode, back, drafts, allowMp3) {
          root.replaceChildren();
          const heading = document.createElement('h1');
          heading.textContent = episode.title;
          const button = document.createElement('button');
          button.textContent = 'Save draft and return';
          button.onclick = () => { drafts.set(episode.version, ${JSON.stringify(options.draft || { start_ms: 1000, end_ms: 2000, from: 0, to: 3000, peaks: Array.from({ length: 160 }, (_, i) => (i % 17) / 16) })}); back(); };
          root.append(heading, button);
          root.dataset.editor = JSON.stringify({ feed: feed.id, episode: episode.id, version: episode.version, allowMp3 });
        }`],
      };
      if (sources[request.url]) {
        const [type, content] = sources[request.url];
        response.writeHead(200, { 'Content-Type': type });
        response.end(content);
        return;
      }
      const own = ['library.js', 'library.css', 'community.js'];
      const common = ['shared.js', 'common.css', 'logo.svg', 'dm.woff2', 'dm-600.woff2', 'dm-700.woff2'];
      const file = request.url.slice(1);
      if (!own.includes(file) && !common.includes(file)) { response.writeHead(404).end(); return; }
      const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.svg') ? 'image/svg+xml' : 'font/woff2';
      response.writeHead(200, { 'Content-Type': type });
      response.end(await readFile(join(assets, file)));
    } catch (error) {
      state.serverError = error;
      response.writeHead(500).end();
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({ headless: true, executablePath: process.env.PLAYWRIGHT_EXECUTABLE_PATH });
  const context = await browser.newContext({ viewport: options.viewport || { width: 1120, height: 730 } });
  const page = await context.newPage();
  await page.addInitScript(() => {
    window.cspViolations = [];
    document.addEventListener('securitypolicyviolation', event => window.cspViolations.push(event.violatedDirective));
  });
  const errors = [];
  const external = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/*', route => {
    if (!route.request().url().startsWith(origin + '/')) { external.push(route.request().url()); route.abort(); }
    else route.continue();
  });
  t.after(async () => {
    pending.forEach(send => send());
    const violations = await page.evaluate(() => window.cspViolations);
    await browser.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    assert.deepEqual(errors, []);
    assert.deepEqual(violations, []);
    assert.deepEqual(external, []);
    assert.equal(state.serverError, undefined);
  });
  await page.goto(`${origin}/#${token}`);
  if (!state.delayLibrary) await page.locator('.lib-shell:not([hidden])').waitFor();
  return { page, state, context, release: () => { state.delayLibrary = false; pending.splice(0).forEach(send => send()); } };
}

async function ready(page) {
  await page.waitForFunction(() => document.getElementById('app').getAttribute('aria-busy') === 'false');
}

async function noOverflow(page) {
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, 'page fits viewport');
  const inlineStyles = await page.locator('[style]').evaluateAll(nodes => nodes.map(node => node.getAttribute('style')).filter(value => value.trim()));
  assert.deepEqual(inlineStyles, [], 'CSP-compatible, no inline styles');
}

async function screenshot(page, name) {
  if (!process.env.SOUNDSKIP_SCREENSHOTS) return;
  await mkdir(process.env.SOUNDSKIP_SCREENSHOTS, { recursive: true });
  await page.mouse.move(0, 0);
  await page.evaluate(() => document.fonts.ready);
  await page.screenshot({ path: join(process.env.SOUNDSKIP_SCREENSHOTS, `${name}.png`), fullPage: true });
}

test('split library: search, drafts, edited filter and editor contract', async t => {
  const { page, state } = await app(t);
  await ready(page);
  assert.equal(await page.locator('.lib-logo').getAttribute('src'), '/logo.svg');
  assert.equal(await page.evaluate(() => location.hash), '');
  assert.equal(await page.locator('.lib-feed').count(), 4);
  assert.equal(await page.locator('.lib-episode').count(), 5);
  assert.equal(state.calls.some(call => call.name === 'link'), false);
  await page.getByRole('button', { name: 'Find an episode', exact: true }).last().click();
  await page.getByRole('searchbox', { name: 'Find an episode' }).fill('bridge');
  assert.equal(await page.locator('.lib-episode').count(), 1);
  await page.getByRole('searchbox', { name: 'Find an episode' }).fill('');
  await page.locator('.lib-episode').first().click();
  assert.deepEqual(JSON.parse(await page.locator('#app').getAttribute('data-editor')), { feed: 'field', episode: 'map', version: 'v-map', allowMp3: false });
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  assert.equal(await page.getByText('Draft cut', { exact: true }).count(), 1);
  await page.getByRole('button', { name: 'Drafts 1' }).click();
  assert.equal(await page.locator('.lib-episode').count(), 1);
  await page.getByRole('button', { name: 'Edited 1' }).click();
  assert.equal(await page.locator('.lib-episode').count(), 1);
  assert.match(await page.locator('.lib-episode').innerText(), /Under the Old Bridge/);
  await page.locator('.lib-episode').click();
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  await page.getByRole('button', { name: 'Drafts 2' }).click();
  assert.equal(await page.locator('.lib-episode').count(), 2);
  assert.match(await page.locator('.lib-episode').last().innerText(), /Cut applied · Draft/);
  await page.getByRole('button', { name: 'All episodes' }).click();
  await page.getByRole('button', { name: 'Find an episode', exact: true }).last().click();
  await page.mouse.move(1100, 10);
  await screenshot(page, 'library-desktop');
  await noOverflow(page);
  await page.getByRole('button', { name: 'Find a podcast', exact: true }).click();
  await page.getByRole('searchbox', { name: 'Find a podcast' }).fill('small');
  assert.equal(await page.locator('.lib-feed').count(), 1);
  await page.locator('.lib-feed').click();
  assert.equal(await page.locator('.lib-episode').count(), 1);
  assert.match(await page.locator('.lib-feed-heading h1').innerText(), /Small Hours/);
});

test('feed management: copy on demand, refresh, rotate confirmation, remove', async t => {
  const { page, state } = await app(t);
  await ready(page);
  await page.evaluate(() => { Object.defineProperty(navigator, 'clipboard', { value: { writeText: async () => { throw new Error('denied'); } }, configurable: true }); });
  await page.getByRole('button', { name: 'Copy feed link', exact: true }).click();
  await page.getByRole('textbox', { name: 'Private feed link' }).waitFor();
  assert.equal(state.calls.filter(call => call.name === 'link').length, 1);
  assert.match(await page.getByRole('textbox', { name: 'Private feed link' }).inputValue(), /private-capability/);
  await page.getByRole('button', { name: 'Hide link' }).click();
  assert.equal(await page.getByRole('textbox', { name: 'Private feed link' }).count(), 0);
  await page.evaluate(() => { Object.defineProperty(navigator, 'clipboard', { value: { writeText: async url => { window.copiedLink = url; } }, configurable: true }); });
  await page.getByRole('button', { name: 'Copy feed link', exact: true }).click();
  await ready(page);
  assert.match(await page.evaluate(() => window.copiedLink), /private-capability/);
  assert.equal(await page.getByRole('textbox', { name: 'Private feed link' }).count(), 0);
  await page.getByRole('button', { name: 'Manage feed', exact: true }).last().click();
  await page.getByRole('button', { name: /^Refresh feed/ }).click();
  await ready(page);
  assert.deepEqual(state.calls.find(call => call.name === 'refresh').payload, { feed: 'field' });
  await page.getByRole('button', { name: /^Rotate link/ }).click();
  assert.equal(state.calls.filter(call => call.name === 'rotate').length, 0);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(state.calls.filter(call => call.name === 'rotate').length, 0);
  await page.getByRole('button', { name: /^Rotate link/ }).click();
  await screenshot(page, 'rotate-desktop');
  await page.getByRole('button', { name: 'Rotate link', exact: true }).click();
  await ready(page);
  assert.deepEqual(state.calls.find(call => call.name === 'rotate').payload, { feed: 'field' });
  await page.getByRole('button', { name: /^Remove podcast/ }).click();
  assert.equal(state.calls.filter(call => call.name === 'remove').length, 0);
  await page.getByRole('button', { name: 'Remove podcast', exact: true }).click();
  await ready(page);
  assert.equal(state.data.feeds.length, 3);
  assert.match(await page.locator('.lib-feed-heading h1').innerText(), /Small Hours/);
});

test('settings: storage, MP3 opt-in, service without community requests', async t => {
  const { page, state } = await app(t);
  await ready(page);
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await screenshot(page, 'settings-desktop');
  await page.getByRole('button', { name: /^Storage/ }).click();
  await page.getByRole('spinbutton', { name: 'Cache limit (MiB)' }).fill('2048');
  await page.getByRole('spinbutton', { name: 'Maximum age (days)' }).fill('14');
  await page.getByRole('button', { name: 'Save storage' }).click();
  await ready(page);
  assert.equal(state.data.max_cache_bytes, 2 * 1024 ** 3);
  assert.equal(state.data.max_age_secs, 14 * 86400);
  await page.getByRole('button', { name: /^MP3 re-encoding/ }).click();
  assert.equal(state.data.allow_mp3_reencode, false);
  await page.getByRole('button', { name: 'Allow MP3 editing', exact: true }).click();
  await ready(page);
  assert.equal(state.data.allow_mp3_reencode, true);
  await page.getByRole('button', { name: /^Community service/ }).click();
  await page.getByRole('textbox', { name: 'Service URL' }).fill('https://markers.example');
  await page.getByRole('button', { name: 'Save service' }).click();
  await ready(page);
  assert.equal(state.data.community_server, 'https://markers.example');
  assert.equal(state.calls.some(call => ['lookup', 'submit', 'vote', 'report'].includes(call.name)), false);
  await page.getByRole('button', { name: /^Community service/ }).click();
  await page.getByRole('textbox', { name: 'Service URL' }).fill('');
  await page.getByRole('button', { name: 'Save service' }).click();
  await ready(page);
  assert.equal(state.data.community_server, null);
  await noOverflow(page);
});

test('storage validates the exact configured media floor before sending settings', async t => {
  for (const floor of [256 * 1024 ** 2, 768 * 1024 ** 2 + 13]) await t.test(String(floor), async t => {
    const data = libraryData();
    data.max_media_bytes = floor;
    const { page, state } = await app(t, { data });
    await ready(page);
    await page.getByRole('button', { name: 'Settings', exact: true }).click();
    await page.getByRole('button', { name: /^Storage/ }).click();
    const minimum = floor / 1024 ** 2;
    const limit = page.getByRole('spinbutton', { name: 'Cache limit (MiB)' });
    assert.equal(Number(await limit.getAttribute('min')), minimum);
    const help = `Use at least ${minimum} MiB to fit the configured maximum media file size.`;
    assert.equal(await limit.getAttribute('aria-describedby'), 'lib-cache-minimum');
    assert.equal(await page.locator('#lib-cache-minimum').innerText(), help);
    const calls = state.calls.filter(call => call.name === 'settings').length;
    await limit.fill('128');
    await page.getByRole('button', { name: 'Save storage' }).click();
    assert.equal(await limit.evaluate(node => node.validity.rangeUnderflow), true);
    assert.equal(await limit.evaluate(node => node.validationMessage), help);
    assert.equal(state.calls.filter(call => call.name === 'settings').length, calls);
    await limit.fill(String(minimum));
    assert.equal(await limit.evaluate(node => node.checkValidity()), true);
    await page.getByRole('button', { name: 'Save storage' }).click();
    await ready(page);
    assert.equal(state.data.max_cache_bytes, floor);
    assert.equal(state.data.max_media_bytes, floor);
    assert.deepEqual(state.calls.filter(call => call.name === 'settings').at(-1).payload, {
      max_cache_bytes: floor, max_age_secs: state.data.max_age_secs,
      allow_mp3_reencode: false, community_server: null,
    });
    await noOverflow(page);
  });
});

test('phone: podcast list, episodes, add private feed and narrow forms', async t => {
  const { page, state } = await app(t, { viewport: { width: 390, height: 824 } });
  await ready(page);
  await screenshot(page, 'library-phone');
  assert.equal(await page.locator('.lib-content').isVisible(), true);
  assert.equal(await page.locator('.lib-shelf-podcast').count(), 4);
  assert.equal(await page.locator('.lib-cross-episode').count(), 8);
  await page.getByRole('button', { name: 'View all', exact: true }).click();
  await page.getByRole('button', { name: 'Find a podcast', exact: true }).click();
  await page.getByRole('searchbox', { name: 'Find a podcast' }).fill('Field');
  await page.locator('.lib-feed').click();
  assert.equal(await page.locator('.lib-sidebar').count(), 0);
  await screenshot(page, 'episodes-phone');
  await noOverflow(page);
  await page.getByRole('button', { name: 'Find an episode' }).first().click();
  await page.getByRole('searchbox', { name: 'Find an episode' }).fill('reed');
  assert.equal(await page.locator('.lib-episode').count(), 1);
  await page.getByRole('button', { name: 'Podcasts', exact: true }).click();
  await page.getByRole('button', { name: 'Add podcast', exact: true }).last().click();
  await page.getByRole('textbox', { name: 'Feed URL' }).fill('https://feeds.example/private');
  await page.getByText('Publisher credentials (optional)', { exact: true }).click();
  await page.getByLabel('Authorization header').fill('Bearer publisher-test-secret');
  await screenshot(page, 'add-phone');
  await noOverflow(page);
  await page.getByRole('button', { name: 'Add podcast', exact: true }).last().click();
  await ready(page);
  const added = state.calls.find(call => call.name === 'add');
  assert.deepEqual(added.payload, { url: 'https://feeds.example/private', authorization: 'Bearer publisher-test-secret' });
  assert.equal(Object.hasOwn(added.payload, 'public'), false);
  assert.equal(await page.getByLabel('Authorization header').count(), 0);
  assert.equal(await page.evaluate(() => Object.keys(localStorage).length + Object.keys(sessionStorage).length), 0);
  await page.getByRole('button', { name: 'Go to episodes' }).click();
  assert.match(await page.locator('.lib-feed-heading h1').innerText(), /New local podcast/);
  await page.getByRole('button', { name: 'Podcasts', exact: true }).click();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.setViewportSize({ width: 320, height: 640 });
  await screenshot(page, 'settings-narrow');
  await noOverflow(page);
  await page.getByRole('button', { name: /^Storage/ }).click();
  await noOverflow(page);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByRole('button', { name: /^MP3 re-encoding/ }).click();
  await noOverflow(page);
  await page.getByRole('button', { name: 'Keep disabled' }).click();
  await page.getByRole('button', { name: /^Community service/ }).click();
  await noOverflow(page);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByRole('button', { name: 'Back to library' }).click();
  await page.locator('.lib-shelf-podcast').first().click();
  await page.getByRole('button', { name: 'Manage feed', exact: true }).first().click();
  await noOverflow(page);
  await page.getByRole('button', { name: /^Rotate link/ }).click();
  await noOverflow(page);
  await screenshot(page, 'rotate-narrow');
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByRole('button', { name: /^Remove podcast/ }).click();
  await noOverflow(page);
  await page.getByRole('button', { name: 'Remove podcast', exact: true }).click();
  await ready(page);
  assert.equal(await page.locator('.lib-shelf').isVisible(), true);
  assert.equal(await page.getByRole('status').innerText(), 'Podcast removed.');
  await noOverflow(page);
});

test('untrusted text, safe errors, stale drafts and empty phone state', async t => {
  const data = libraryData();
  data.feeds[0].title = '<img src=x onerror=alert(1)>';
  data.feeds[0].episodes[0].title = '<script>throw new Error("injected")</script>';
  const { page, state } = await app(t, { data });
  await ready(page);
  assert.equal(await page.locator('.lib-feed-heading h1').innerText(), data.feeds[0].title);
  assert.equal(await page.locator('.lib-content script, .lib-content img[src="x"]').count(), 0);
  await page.locator('.lib-episode').first().click();
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  state.data.feeds[0].episodes[0].version = 'changed-version';
  await page.getByRole('button', { name: 'Manage feed', exact: true }).last().click();
  state.fail = 'refresh';
  await page.getByRole('button', { name: /^Refresh feed/ }).click();
  await ready(page);
  assert.equal(await page.getByRole('alert').innerText(), 'The local command could not be completed.');
  state.fail = null;
  await page.getByRole('button', { name: /^Refresh feed/ }).click();
  await ready(page);
  await page.getByRole('button', { name: 'Back to episodes' }).click();
  assert.equal(await page.getByText('Draft cut', { exact: true }).count(), 0);
  state.data.feeds = [state.data.feeds[0]];
  await page.getByRole('button', { name: 'Manage feed', exact: true }).last().click();
  await page.getByRole('button', { name: /^Remove podcast/ }).click();
  await page.getByRole('button', { name: 'Remove podcast', exact: true }).click();
  await ready(page);
  await page.setViewportSize({ width: 320, height: 640 });
  assert.equal(await page.getByRole('heading', { name: 'Your podcasts, on your host' }).isVisible(), true);
  await noOverflow(page);
});

test('loading and failed library keep phone retry usable', async t => {
  const { page, state, release } = await app(t, { viewport: { width: 320, height: 640 }, delayLibrary: true });
  await page.getByText('Loading your library...', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Settings', exact: true }).isDisabled(), true);
  release();
  await ready(page);
  state.fail = 'library';
  await page.locator('.lib-shelf-podcast').first().click();
  await page.locator('.lib-episode').first().click();
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  assert.equal(await page.getByRole('alert').isVisible(), true);
  await noOverflow(page);
});

test('initial library error offers a usable narrow-screen retry', async t => {
  const { page, state } = await app(t, { viewport: { width: 320, height: 640 }, fail: 'library' });
  await ready(page);
  assert.equal(await page.getByRole('alert').isVisible(), true);
  state.fail = null;
  await page.getByRole('button', { name: 'Try again' }).click();
  await ready(page);
  assert.equal(await page.locator('.lib-shelf-podcast').count(), 4);
  await noOverflow(page);
});

test('the shelf never hides an active episode filter', async t => {
  const { page } = await app(t, { viewport: { width: 390, height: 824 } });
  await ready(page);
  await page.getByRole('navigation', { name: 'Podcast shelf' }).getByRole('button').first().click();
  await page.getByRole('button', { name: 'Edited 1', exact: true }).click();
  assert.equal(await page.locator('.lib-episode').count(), 1);
  await page.getByRole('button', { name: 'Podcasts', exact: true }).click();
  assert.equal(await page.locator('.lib-cross-episode').count(), 8);
  const filters = page.getByRole('button', { name: 'Filter episodes' });
  await filters.click();
  await page.getByRole('button', { name: 'Edited 1', exact: true }).click();
  await filters.click();
  assert.equal(await page.locator('.lib-cross-episode').count(), 8);
});

test('shelf: cross-show order, search, filters and real session draft peaks', async t => {
  const { page, state } = await app(t, { viewport: { width: 390, height: 824 } });
  await ready(page);
  assert.deepEqual(await page.locator('.lib-cross-episode .lib-episode-title').allTextContents(), [
    'A Map of Small Things', 'After the Last Train', 'Turning Green Wood', 'A Changing Coast',
    'Under the Old Bridge', 'Wind in the Reeds', 'The North Path', 'What the Heron Saw',
  ]);
  assert.equal(await page.getByRole('button', { name: 'All episodes' }).isVisible(), false);
  await page.getByRole('button', { name: 'Find an episode', exact: true }).click();
  await page.getByRole('searchbox', { name: 'Find an episode' }).fill('Small Hours');
  assert.equal(await page.locator('.lib-cross-episode').count(), 1);
  assert.match(await page.locator('.lib-cross-episode').innerText(), /After the Last Train/);
  await page.getByRole('searchbox', { name: 'Find an episode' }).fill('');
  await page.getByRole('button', { name: 'Find an episode', exact: true }).click();
  await page.locator('.lib-cross-episode').first().click();
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  assert.equal(await page.locator('.lib-has-draft').count(), 1);
  assert.equal(await page.locator('.lib-draft-wave path').count(), 80);
  assert.equal(await page.locator('.lib-wave-cut').count(), 26);
  assert.equal(await page.getByText('1 sec', { exact: true }).count(), 1);
  assert.equal(state.calls.some(call => ['open', 'wave', 'audio', 'preview', 'join'].includes(call.name)), false);
  await screenshot(page, 'shelf-draft-phone');
  await noOverflow(page);
  await page.getByRole('button', { name: 'Filter episodes', exact: true }).click();
  await page.getByRole('button', { name: 'Drafts 1', exact: true }).click();
  assert.equal(await page.locator('.lib-cross-episode').count(), 1);
  await page.getByRole('button', { name: 'Edited 1', exact: true }).click();
  assert.match(await page.locator('.lib-cross-episode').innerText(), /Under the Old Bridge/);
  await page.getByRole('button', { name: 'All episodes', exact: true }).click();
  await page.setViewportSize({ width: 320, height: 640 });
  await noOverflow(page);
});

test('shelf: text-only drafts remain useful without a waveform', async t => {
  const { page, state } = await app(t, { viewport: { width: 390, height: 824 }, draft: { start_ms: 1000, end_ms: 58400 } });
  await ready(page);
  await page.locator('.lib-cross-episode').nth(2).click();
  await page.getByRole('button', { name: 'Save draft and return' }).click();
  await ready(page);
  assert.match(await page.locator('.lib-cross-episode').first().innerText(), /Turning Green Wood/);
  assert.equal(await page.getByText('Draft cut', { exact: true }).count(), 1);
  assert.equal(await page.getByText('57.4 sec', { exact: true }).count(), 1);
  assert.equal(await page.locator('.lib-draft-wave').count(), 0);
  assert.equal(state.calls.some(call => ['wave', 'audio'].includes(call.name)), false);
  await noOverflow(page);
  await page.setViewportSize({ width: 1120, height: 824 });
  assert.equal(await page.locator('.lib-feed-heading h1').innerText(), 'The Workshop');
  await noOverflow(page);
});

test('large libraries bound mounted covers and paginate subscriptions and episodes', async t => {
  const data = libraryData();
  data.feeds = Array.from({ length: 100 }, (_, index) => ({
    id: `feed-${index}`, title: `Podcast ${index}`, public: false, updated: null,
    episodes: Array.from({ length: 40 }, (_, item) => ({ id: `ep-${item}`, version: `v-${index}-${item}`, title: `Episode ${index}-${item}`, date: 'Publisher date', duration: null, edited: false })),
  }));
  const { page, state } = await app(t, { data, viewport: { width: 390, height: 824 } });
  await ready(page);
  assert.equal(await page.locator('.lib-shelf-podcast').count(), 4);
  assert.equal(await page.locator('.lib-cross-episode').count(), 24);
  assert.equal(await page.locator('.lib-art').count(), 28);
  assert.equal(state.calls.filter(call => call.name === 'cover').length <= 24, true);
  await page.getByRole('button', { name: 'Next episodes', exact: true }).click();
  assert.equal(await page.locator('.lib-cross-episode').count(), 24);
  assert.match(await page.locator('.lib-cross-episode').first().innerText(), /Episode 24-0/);
  await page.getByRole('button', { name: 'View all', exact: true }).click();
  assert.equal(await page.locator('.lib-feed').count(), 24);
  assert.equal(await page.locator('.lib-art').count(), 24);
  await page.getByRole('button', { name: 'Next podcasts', exact: true }).click();
  assert.match(await page.locator('.lib-feed').first().innerText(), /Podcast 24/);
  await page.getByRole('button', { name: 'Find a podcast', exact: true }).click();
  await page.getByRole('searchbox', { name: 'Find a podcast' }).fill('Podcast 99');
  assert.equal(await page.locator('.lib-feed').count(), 1);
  await page.locator('.lib-feed').click();
  assert.equal(await page.locator('.lib-episode').count(), 24);
  await page.getByRole('button', { name: 'Next episodes', exact: true }).click();
  assert.equal(await page.locator('.lib-episode').count(), 16);
  assert.match(await page.locator('.lib-episode').first().innerText(), /Episode 99-24/);
  await noOverflow(page);
  await page.setViewportSize({ width: 1120, height: 824 });
  await page.locator('.lib-feed').first().waitFor({ state: 'visible' });
  assert.equal(await page.locator('.lib-feed').count(), 1);
  assert.equal(await page.locator('.lib-art').count(), 2);
  assert.equal(state.calls.some(call => ['open', 'wave', 'audio', 'preview', 'join', 'link'].includes(call.name)), false);
  await noOverflow(page);
});
