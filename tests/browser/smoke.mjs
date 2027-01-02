import assert from 'node:assert/strict';
import { pathToFileURL } from 'node:url';
import { createFixture, launch } from './fixture.mjs';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE
  ? pathToFileURL(process.env.PLAYWRIGHT_MODULE).href : 'playwright');
const browser = await chromium.launch({
  headless: true,
  ...(process.env.PLAYWRIGHT_EXECUTABLE_PATH ? { executablePath: process.env.PLAYWRIGHT_EXECUTABLE_PATH } : {}),
  ...(process.env.PLAYWRIGHT_CHANNEL ? { channel: process.env.PLAYWRIGHT_CHANNEL } : {}),
});

async function waitFor(check, message, timeout = 15000) {
  const end = Date.now() + timeout;
  while (!await check()) {
    assert.ok(Date.now() < end, message);
    await new Promise(resolve => setTimeout(resolve, 50));
  }
}

async function visible(locator) {
  await locator.waitFor({ state: 'visible' });
}

async function noOverflow(page) {
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1), 'screen must fit viewport');
}

async function authIsolation(context, server) {
  const headers = { 'Content-Type': 'application/json', Origin: server.origin, Authorization: `Bearer ${server.token}` };
  for (const changed of [
    { Authorization: '' },
    { Authorization: `Bearer ${'0'.repeat(64)}` },
    { Origin: '' },
    { Origin: 'https://untrusted.invalid' },
  ]) {
    const response = await fetch(`${server.origin}/api/library`, { method: 'POST', headers: { ...headers, ...changed }, body: '{}', signal: AbortSignal.timeout(10000) });
    assert.equal(response.status, 403, 'API must reject missing/wrong launch token or Origin');
    assert.match(response.headers.get('cache-control') || '', /no-store/);
    assert.equal(response.headers.get('access-control-allow-origin'), null);
  }
  const isolated = await context.browser().newContext();
  try {
    const page = await isolated.newPage();
    await page.goto(server.origin);
    await visible(page.getByText(/Open the private link printed/));
    assert.equal(await page.getByRole('navigation', { name: 'Podcasts', exact: true }).count(), 0);
    const status = await page.evaluate(async () => (await fetch('/api/library', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
    })).status);
    assert.equal(status, 403, 'a fresh context must not inherit authorization');
  } finally { await isolated.close(); }
}

async function smoke(name, viewport, mobile) {
  const fixture = await createFixture();
  let server;
  let context;
  try {
    server = await launch(fixture);
    context = await browser.newContext({ viewport, isMobile: mobile, hasTouch: mobile, serviceWorkers: 'block' });
    const external = [];
    const requests = [];
    const errors = [];
    const leakedTokens = [];
    await context.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== server.origin) {
        external.push(url.origin);
        return route.abort('blockedbyclient');
      }
      return route.continue();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    page.on('pageerror', error => errors.push(error.message));
    page.on('console', message => {
      if (/Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text());
    });
    page.on('request', request => {
      if (request.url().includes(server.token)) leakedTokens.push('launch token appeared in a request URL');
      if (new URL(request.url()).pathname.startsWith('/api/')) requests.push(new URL(request.url()).pathname);
    });
    const response = await page.goto(server.url);
    assert.match(response.headers()['cache-control'] || '', /no-store/);
    assert.ok(response.headers()['content-security-policy'], 'real server must supply CSP');
    const shelf = page.getByRole('navigation', { name: 'Podcast shelf', exact: true });
    const podcasts = page.getByRole('navigation', { name: 'Podcasts', exact: true });
    await visible(mobile ? shelf : podcasts);
    assert.equal(requests.filter(path => ['/api/open', '/api/wave', '/api/audio'].includes(path)).length, 0);
    assert.equal(page.url(), `${server.origin}/`, 'fragment must be removed immediately');
    const fonts = await page.evaluate(async () => {
      const faces = await Promise.all([500, 600, 700].map(weight => document.fonts.load(`${weight} 16px "DM Sans"`)));
      return faces.flat().map(face => face.weight);
    });
    assert.deepEqual(fonts, ['500', '600', '700'], 'the proxy must serve all interface weights locally');
    await noOverflow(page);
    await authIsolation(context, server);

    const selectFeed = async title => {
      if (mobile) await page.getByRole('button', { name: 'View all', exact: true }).click();
      await podcasts.getByRole('button', { name: new RegExp(`^${title}`) }).click();
    };
    await selectFeed('Synthetic field notes');
    await visible(page.getByRole('button', { name: /^Fixture notebook/ }));
    if (mobile) await page.getByRole('button', { name: 'Podcasts', exact: true }).click();
    await selectFeed('Synthetic workshop');
    const episodeRow = () => page.getByRole('button', { name: /^Fixture join exercise/ });
    await visible(episodeRow());
    assert.match(await episodeRow().innerText(), /Original/);
    await episodeRow().click();
    await visible(page.getByRole('button', { name: 'Start cut', exact: true }));
    await noOverflow(page);
    await page.getByRole('button', { name: 'Start cut', exact: true }).click();
    for (const [boundary, value] of [['Start', '0:04.000'], ['End', '0:08.000']]) {
      const input = page.getByRole('textbox', { name: `Cut ${boundary.toLowerCase()} time`, exact: true });
      await input.fill(value);
      await input.press('Enter');
    }
    await page.getByRole('combobox', { name: 'Waveform zoom' }).selectOption('15000');
    await visible(page.locator('.editor-wave[aria-busy="false"] .editor-peaks'));
    const assertUnchanged = async () => {
      const state = await fixture.readState();
      assert.equal(state.feeds[fixture.feed].episodes[0].version, fixture.version, 'draft must not publish a new version');
      assert.equal(state.versions[fixture.version].approval, null, 'draft must not approve a cut');
      assert.equal(state.versions[fixture.version].original, state.versions[fixture.version].selected);
    };
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    const approve = () => page.getByRole('button', { name: 'Approve locally', exact: true });
    await visible(approve());
    assert.equal(await approve().isEnabled(), false, 'approval must require completed playback');
    await assertUnchanged();
    await page.getByRole('button', { name: 'Edit cut', exact: true }).click();
    await page.getByRole('button', { name: 'Back to episodes', exact: true }).click();
    await visible(episodeRow());
    assert.match(await episodeRow().innerText(), /Draft/);
    if (mobile) {
      const waveCount = requests.filter(path => path === '/api/wave').length;
      await page.getByRole('button', { name: 'Podcasts', exact: true }).click();
      await visible(shelf);
      await visible(page.locator('.lib-draft-wave'));
      assert.equal(requests.filter(path => path === '/api/wave').length, waveCount);
      await page.getByRole('button', { name: 'Filter episodes', exact: true }).click();
    }
    await page.getByRole('button', { name: 'Drafts 1', exact: true }).click();
    await visible(episodeRow());
    await episodeRow().click();
    await visible(page.getByRole('button', { name: 'Preview cut', exact: true }));
    assert.equal(await page.getByRole('slider', { name: 'Cut start', exact: true }).getAttribute('aria-valuenow'), '4000');
    assert.equal(await page.getByRole('slider', { name: 'Cut end', exact: true }).getAttribute('aria-valuenow'), '8000');
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await visible(approve());
    assert.equal(await approve().isEnabled(), false);
    await page.getByRole('button', { name: 'Replay preview', exact: true }).click();
    await waitFor(() => approve().isEnabled(), 'full real Web Audio join playback must enable approval');
    await assertUnchanged();
    assert.equal(requests.filter(path => path === '/api/approve').length, 0);
    await noOverflow(page);
    await approve().click();
    await visible(page.getByRole('heading', { name: 'Cut applied', exact: true }));
    const approved = await fixture.readState();
    const approvedVersion = approved.feeds[fixture.feed].episodes[0].version;
    assert.notEqual(approvedVersion, fixture.version);
    assert.deepEqual(approved.versions[approvedVersion].approval.cuts, [{ start_ms: 4000, end_ms: 8000 }]);
    assert.notEqual(approved.versions[approvedVersion].selected, approved.versions[approvedVersion].original);
    await page.getByRole('button', { name: 'Restore original…', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Restore the original?', exact: true }));
    assert.equal((await fixture.readState()).feeds[fixture.feed].episodes[0].version, approvedVersion, 'restore confirmation must not mutate state');
    await page.getByRole('button', { name: 'Cancel', exact: true }).click();
    await page.getByRole('button', { name: 'Restore original…', exact: true }).click();
    await page.getByRole('button', { name: 'Restore original', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Original restored', exact: true }));
    const restored = await fixture.readState();
    const restoredVersion = restored.feeds[fixture.feed].episodes[0].version;
    assert.notEqual(restoredVersion, approvedVersion);
    assert.equal(restored.versions[restoredVersion].approval, null);
    assert.equal(restored.versions[restoredVersion].selected, restored.versions[restoredVersion].original);
    assert.equal(restored.versions[restoredVersion].digest, fixture.digest);
    await page.getByRole('button', { name: 'Done', exact: true }).click();
    if (mobile) await visible(shelf);
    await visible(page.getByRole('button', { name: 'Settings', exact: true }));
    await page.getByRole('button', { name: 'Settings', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Settings', exact: true }));
    await noOverflow(page);
    await page.getByRole('button', { name: /^Storage/ }).click();
    await page.getByRole('spinbutton', { name: 'Cache limit (MiB)', exact: true }).fill('96');
    await page.getByRole('spinbutton', { name: 'Maximum age (days)', exact: true }).fill('6');
    await page.getByRole('button', { name: 'Save storage', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Settings', exact: true }));
    assert.equal((await fixture.readConfig()).max_cache_bytes, 96 * 1024 ** 2);
    assert.equal((await fixture.readConfig()).max_age_secs, 6 * 86400);
    await page.getByRole('button', { name: /^MP3 re-encoding/ }).click();
    await page.getByRole('button', { name: 'Allow MP3 editing', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Settings', exact: true }));
    assert.equal((await fixture.readConfig()).allow_mp3_reencode, true);
    await page.getByRole('button', { name: /^Community service/ }).click();
    await page.getByRole('textbox', { name: 'Service URL', exact: true }).fill('https://127.0.0.1');
    await page.getByRole('button', { name: 'Save service', exact: true }).click();
    await visible(page.getByRole('heading', { name: 'Settings', exact: true }));
    assert.equal((await fixture.readConfig()).community_server, 'https://127.0.0.1');
    const service = page.getByRole('button', { name: /^Community service/ });
    await service.click();
    await page.getByLabel('Invitation token file').setInputFiles({
      name: 'invitation.txt', mimeType: 'text/plain', buffer: Buffer.from('synthetic-invitation\n'),
    });
    await visible(page.getByText('Invitation loaded for', { exact: false }));
    await page.getByRole('textbox', { name: 'Service URL' }).fill('https://127.0.0.1:443');
    await page.getByRole('button', { name: 'Save service', exact: true }).click();
    await service.click();
    await visible(page.getByText('Invitation applies only to', { exact: false }));
    await page.getByRole('textbox', { name: 'Service URL' }).fill('https://127.0.0.1');
    await page.getByRole('button', { name: 'Save service', exact: true }).click();
    await service.click();
    await visible(page.getByText('Invitation applies only to', { exact: false }));
    await page.getByRole('button', { name: 'Cancel', exact: true }).click();
    await page.getByRole('button', { name: 'Back to library', exact: true }).click();
    if (mobile) await selectFeed('Synthetic workshop');
    await page.getByRole('button', { name: 'All episodes', exact: true }).click();
    await visible(episodeRow());
    assert.match(await episodeRow().innerText(), /Original/);
    assert.deepEqual(await page.evaluate(() => [Object.keys(localStorage), Object.keys(sessionStorage)]), [[], []]);
    const storage = await context.storageState();
    assert.deepEqual(storage.cookies, []);
    assert.ok(storage.origins.every(origin => origin.localStorage.length === 0));
    assert.equal(requests.filter(path => path === '/api/approve').length, 1);
    assert.equal(requests.filter(path => path === '/api/restore').length, 1);
    assert.equal(requests.some(path => ['/api/refresh', '/api/add', '/api/lookup', '/api/send'].includes(path)), false);
    await page.reload();
    await visible(page.getByText(/Open the private link printed/));
    assert.deepEqual(leakedTokens, [], 'launch token must never appear in a request URL');
    assert.deepEqual(external, [], 'browser must make no external requests');
    assert.deepEqual(errors, [], 'browser must have no uncaught errors or CSP violations');
    console.log(`PASS ${name}: navigation, draft preview/playback, explicit approval/restore, settings, auth isolation`);
  } finally {
    await context?.close();
    await server?.stop();
    await fixture.cleanup();
  }
}

try {
  await smoke('desktop 1440x1000', { width: 1440, height: 1000 }, false);
  await smoke('mobile 390x844', { width: 390, height: 844 }, true);
} finally { await browser.close(); }
