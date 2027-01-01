import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';

const repo = dirname(dirname(fileURLToPath(import.meta.url)));
const playwright = await import(process.env.SOUNDSKIP_PLAYWRIGHT
  ? pathToFileURL(process.env.SOUNDSKIP_PLAYWRIGHT).href : 'playwright').catch(() => null);
const skip = playwright ? false : 'Set SOUNDSKIP_PLAYWRIGHT to a local Playwright module.';
const serverName = 'https://markers.example';
const fixture = `
import { invitationControl, forgetInvitation, communityReview } from './community.js';
window.calls = [];
window.feed = { id: 'public-feed', title: 'Synthetic workshop', public: true };
window.episode = { id: 'episode', version: 'version-one', title: 'Synthetic episode', date: 'May 9', duration: '38:42' };
window.destination = 'https://markers.example';
window.mount = (options = {}) => {
  const root = document.querySelector('main');
  communityReview(root, { ...feed, ...options.feed }, episode, options.server ?? destination,
    options.noDraft ? null : { start_ms: 1000, end_ms: 2000 }, () => {
      window.backCount = (window.backCount || 0) + 1;
      root.replaceChildren(document.createTextNode('Editor reopened'));
    });
};
window.settings = (server = destination) => {
  document.querySelector('main').replaceChildren(invitationControl(server));
};
window.forget = forgetInvitation;
settings();
`;
const shared = `
export function cover() { const tile = document.createElement('span'); tile.className = 'cover'; tile.textContent = 'S'; return tile; }
export async function api(name, payload) {
  window.calls.push({ name, payload: structuredClone(payload) });
  if (window.delay === name) await new Promise(resolve => { window.resolvePending = resolve; });
  if (window.fail === name) throw new Error('Synthetic failure');
  if (name === 'lookup') return window.empty ? null : { clock: 'pcm8k_samples', intervals: [{ start_ms: 3000, end_ms: 4000 }] };
  if (name === 'prepare') return { server: window.wrongServer ? 'https://other.example' : payload.server,
    confirmation: 'synthetic-confirmation', body: { operation: payload.action.kind, public_key: 'synthetic-public-key', action: payload.action } };
  return { accepted: true };
}
`;

async function app(t) {
  const server = createServer(async (request, response) => {
    response.setHeader('Content-Security-Policy', "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'none'; img-src 'self'; base-uri 'none'; form-action 'none'");
    const sources = {
      '/': ['text/html', '<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/community.css"><main></main><script type="module" src="/fixture.js"></script>'],
      '/fixture.js': ['text/javascript', fixture], '/shared.js': ['text/javascript', shared],
    };
    try {
      let source = sources[request.url];
      if (!source && ['/community.js', '/community.css'].includes(request.url)) {
        source = [request.url.endsWith('.js') ? 'text/javascript' : 'text/css',
          await readFile(join(repo, 'src/web', request.url.slice(1)))];
      }
      if (!source) { response.writeHead(404); response.end(); return; }
      response.setHeader('Content-Type', source[0]); response.end(source[1]);
    } catch { response.writeHead(500); response.end(); }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const browser = await playwright.chromium.launch({ headless: true,
    ...(process.env.SOUNDSKIP_CHROMIUM ? { executablePath: process.env.SOUNDSKIP_CHROMIUM } : {}) });
  t.after(async () => { await browser.close(); server.close(); });
  const page = await browser.newPage({ viewport: { width: 1120, height: 700 } });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  await page.waitForFunction(() => !!window.mount);
  t.after(() => assert.deepEqual(errors, []));
  return page;
}

async function invitation(page, server = serverName) {
  await page.evaluate(server => settings(server), server);
  await page.locator('input[type=file]').setInputFiles({ name: 'invitation.txt', mimeType: 'text/plain', buffer: Buffer.from('synthetic-invitation\n') });
  await page.getByRole('status').filter({ hasText: 'Invitation loaded' }).waitFor();
}

async function prepareVote(page) {
  await page.getByText('Vote...', { exact: true }).click();
  await page.getByLabel('Observation ID from your invitation').first().fill('synthetic-observation');
  await page.getByRole('button', { name: 'Review vote', exact: true }).click();
  await page.getByRole('heading', { name: 'Send a vote?' }).waitFor();
}

test('community stays manual, scoped and separately confirmed', { skip }, async t => {
  const page = await app(t);
  await invitation(page);
  assert.equal(await page.evaluate(() => calls.length), 0);
  await page.evaluate(() => mount());
  assert.equal(await page.evaluate(() => calls.length), 0);
  await page.getByRole('button', { name: 'Look up community evidence' }).click();
  await page.getByRole('heading', { name: 'Exact boundary match' }).waitFor();
  assert.deepEqual(await page.evaluate(() => calls[0]), { name: 'lookup', payload: { feed: 'public-feed', episode: 'episode', version: 'version-one', server: serverName } });
  assert.equal(await page.getByText('0:03.0 - 0:04.0', { exact: true }).count(), 1);
  await prepareVote(page);
  const send = page.getByRole('button', { name: 'Send vote', exact: true });
  assert.equal(await send.isDisabled(), true);
  await page.getByText('Review outgoing data', { exact: true }).click();
  assert.match(await page.locator('pre').textContent(), /synthetic-observation/);
  await page.getByRole('checkbox').check();
  assert.equal(await send.isEnabled(), true);
  await page.evaluate(() => { window.fail = 'send'; });
  await send.click();
  await page.getByRole('alert').filter({ hasText: 'may have accepted' }).waitFor();
  const sent = await page.evaluate(() => calls.filter(call => call.name === 'send'));
  assert.equal(sent.length, 1);
  assert.equal(sent[0].payload.credential, 'synthetic-invitation');
  assert.equal(sent[0].payload.public_source, true);
  assert.equal(sent[0].payload.invited, true);
  assert.equal(sent[0].payload.rights_confirmed, true);
  assert.equal(await page.locator('body').textContent().then(text => text.includes('synthetic-invitation')), false);
  await page.evaluate(() => { window.fail = null; });
  await page.getByRole('button', { name: 'Retry same vote' }).click();
  await page.getByText('Vote sent. Your feed is unchanged.', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => calls.filter(call => call.name === 'send').map(call => call.payload)), [sent[0].payload, sent[0].payload]);
  await page.getByRole('button', { name: 'Back to editor' }).click();
  assert.equal(await page.evaluate(() => backCount), 1);

  await page.evaluate(() => mount());
  await page.getByRole('button', { name: 'Share selected marker...' }).click();
  await page.getByRole('heading', { name: 'Share a sponsor marker?' }).waitFor();
  assert.equal(await page.getByRole('checkbox').isChecked(), false);
  assert.deepEqual(await page.evaluate(() => calls.filter(call => call.name === 'prepare').at(-1).payload.action), { kind: 'submit', start_ms: 1000, end_ms: 2000 });
  await page.getByRole('checkbox').check();
  await page.evaluate(() => forget());
  assert.equal(await page.getByRole('button', { name: 'Send marker', exact: true }).isDisabled(), true);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByText('Report...', { exact: true }).click();
  await page.getByLabel('Observation ID from your invitation').last().fill('synthetic-report');
  await page.locator('.community-action').last().getByRole('combobox').selectOption('privacy');
  await page.getByRole('button', { name: 'Review report', exact: true }).click();
  await page.getByRole('heading', { name: 'Report a marker?' }).waitFor();
  assert.equal(await page.getByRole('checkbox').isChecked(), false);
  assert.deepEqual(await page.evaluate(() => calls.filter(call => call.name === 'prepare').at(-1).payload.action),
    { kind: 'report', observation: 'synthetic-report', reason: 'privacy' });
  await page.evaluate(() => mount({ feed: { public: false } }));
  await page.getByRole('heading', { name: 'Community unavailable' }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Look up community evidence' }).count(), 0);
});

test('different services, stale completions, no marker without manual draft', { skip }, async t => {
  const page = await app(t);
  await invitation(page, 'https://other.example');
  await page.evaluate(() => mount({ noDraft: true }));
  assert.equal(await page.getByRole('button', { name: 'Share selected marker...' }).count(), 0);
  await prepareVote(page);
  await page.getByRole('checkbox').check();
  assert.equal(await page.getByRole('button', { name: 'Send vote', exact: true }).isDisabled(), true);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.evaluate(() => { window.wrongServer = true; });
  await page.getByText('Vote...', { exact: true }).click();
  await page.getByLabel('Observation ID from your invitation').first().fill('synthetic-observation');
  await page.getByRole('button', { name: 'Review vote', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: 'Could not prepare' }).waitFor();
  assert.equal(await page.getByRole('checkbox').count(), 0);
  assert.equal(await page.evaluate(() => calls.some(call => call.name === 'send')), false);
  await page.evaluate(() => { window.wrongServer = false; window.delay = 'lookup'; });
  await page.getByRole('button', { name: 'Look up community evidence' }).click();
  await page.waitForFunction(() => !!window.resolvePending);
  await page.evaluate(() => { document.querySelector('main').textContent = 'Another screen'; resolvePending(); });
  await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 0)));
  assert.equal(await page.locator('main').textContent(), 'Another screen');
  await page.evaluate(() => { window.delay = null; window.empty = true; mount(); });
  await page.getByRole('button', { name: 'Look up community evidence' }).click();
  await page.getByText('No matching markers found. This does not mean the episode has no ads.', { exact: true }).waitFor();
  await page.setViewportSize({ width: 360, height: 740 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
});
