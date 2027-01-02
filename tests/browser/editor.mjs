import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';

import { chromium } from 'playwright';

const base = new URL('../../src/web/', import.meta.url);
const asset = path => readFile(new URL(path, base));
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_EXECUTABLE_PATH || undefined,
  headless: true,
  args: ['--autoplay-policy=no-user-gesture-required'],
});
const fixture = `import {openEditor,BoundedAudio,timestamp,parseTimestamp} from '/editor.js';
window.drafts=new Map();window.backCount=0;
window.mount=(episode={},allowMp3=true)=>openEditor(document.querySelector('main'),{id:'feed',title:'The Field Notebook'},{id:'episode',version:'v1',title:'A Map of Small Things',edited:false,...episode},()=>{window.backCount++;document.querySelector('main').replaceChildren()},window.drafts,allowMp3);
window.BoundedAudio=BoundedAudio;window.timestamp=timestamp;window.parseTimestamp=parseTimestamp;
window.audioStats={sources:[],active:0,maxActive:0,closed:0};
const NativeAudio=window.AudioContext;
window.AudioContext=class extends NativeAudio{
createBufferSource(){const node=super.createBufferSource();const record={};window.audioStats.sources.push(record);const start=node.start.bind(node);const stop=node.stop.bind(node);const disconnect=node.disconnect.bind(node);let connected=false;
node.start=(when)=>{record.when=when;record.duration=node.buffer.duration;connected=true;window.audioStats.active++;window.audioStats.maxActive=Math.max(window.audioStats.maxActive,window.audioStats.active);start(when)};
node.stop=()=>{record.stopped=true;stop()};node.disconnect=()=>{if(connected){connected=false;window.audioStats.active--}disconnect()};return node}
close(){window.audioStats.closed++;return super.close()}
};`;
const server = createServer(async (request, response) => {
  try {
    let content;
    let mime = 'text/javascript';
    if (request.url === '/') {
      content = '<!doctype html><html lang="en"><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/common.css"><link rel="stylesheet" href="/editor.css"></head><body><main></main><script type="module" src="/fixture.js"></script></body></html>';
      mime = 'text/html';
    } else if (request.url === '/shared.js') content = await asset('shared.js');
    else if (request.url === '/fixture.js') content = fixture;
    else if (request.url === '/common.css') { content = await asset('common.css'); mime = 'text/css'; }
    else if (['/dm.woff2', '/dm-600.woff2', '/dm-700.woff2'].includes(request.url)) { content = await asset(request.url.slice(1)); mime = 'font/woff2'; }
    else if (request.url === '/editor.css') { content = await readFile(new URL('editor.css', base)); mime = 'text/css'; }
    else if (request.url === '/editor.js' || request.url === '/community.js') content = await readFile(new URL(request.url.slice(1), base));
    else { response.writeHead(404); response.end(); return; }
    response.writeHead(200, { 'Content-Type': mime, 'Content-Security-Policy': "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' blob:; media-src 'self' blob:; font-src 'self'" });
    response.end(content);
  } catch { response.writeHead(500); response.end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const origin = `http://127.0.0.1:${server.address().port}`;
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
function wav(ms) {
  const samples = Math.max(1, Math.round(ms * 8));
  const buffer = Buffer.alloc(44 + samples * 2);
  buffer.write('RIFF'); buffer.writeUInt32LE(buffer.length - 8, 4); buffer.write('WAVEfmt ', 8);
  buffer.writeUInt32LE(16, 16); buffer.writeUInt16LE(1, 20); buffer.writeUInt16LE(1, 22);
  buffer.writeUInt32LE(8000, 24); buffer.writeUInt32LE(16000, 28); buffer.writeUInt16LE(2, 32); buffer.writeUInt16LE(16, 34);
  buffer.write('data', 36); buffer.writeUInt32LE(samples * 2, 40);
  for (let i = 0; i < samples; i++) buffer.writeInt16LE(Math.round(Math.sin(i * 2 * Math.PI * 233 / 8000) * 1000), 44 + i * 2);
  return buffer;
}
let passed = 0;
async function test(name, run, options = {}) {
  const context = await browser.newContext({ viewport: options.phone ? { width: 390, height: 824 } : { width: 1120, height: 760 }, reducedMotion: 'reduce' });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  const calls = [];
  const errors = [];
  const state = { duration: 7200000, cut: null, edited: false, version: 'v1', ...options };
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/api/*', async route => {
    const name = new URL(route.request().url()).pathname.split('/').pop();
    const payload = route.request().postDataJSON();
    calls.push({ name, ...payload });
    try {
      if (state[`${name}Delay`]) await delay(state[`${name}Delay`]);
      if (name === 'cover') { await route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ error: 'No artwork.' }) }); return; }
      if (state.fail?.[name]) { await route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ error: state.fail[name] }) }); return; }
      if (state.lostBefore === name) { await route.abort('failed'); return; }
      let result = {};
      if (name === 'open') result = { session: 'session', duration_ms: state.duration, clock: state.clock || 'decoded', edited: state.edited, cut: state.cut };
      if (name === 'wave') {
        assert.ok(payload.end_ms - payload.start_ms <= 300000);
        assert.ok(payload.bins <= 2048);
        result = { peaks: Array.from({ length: payload.bins }, (_, i) => .04 + Math.abs(Math.sin(i * .33) * Math.cos(i * .13)) * .7) };
      }
      if (name === 'audio' || name === 'join') {
        if (name === 'audio') assert.ok(payload.end_ms - payload.start_ms <= 12000);
        await route.fulfill({ contentType: 'audio/wav', body: wav(name === 'join' ? (state.joinMs || 6000) : payload.end_ms - payload.start_ms) });
        return;
      }
      if (name === 'preview') {
        state.previewCut = { start_ms: payload.start_ms, end_ms: payload.end_ms };
        result = { ticket: 'ticket', before_ms: state.beforeMs ?? 3000, after_ms: state.afterMs ?? 3000, peaks: Array.from({ length: 512 }, (_, i) => .03 + Math.abs(Math.sin(i * .31)) * .5) };
      }
      if (name === 'approve') { state.version = 'v2'; state.edited = true; state.cut = state.previewCut; }
      if (name === 'restore') { assert.equal(payload.version, state.version); state.edited = false; state.version = 'v3'; state.cut = null; }
      if (name === 'library') result = { feeds: [{ id: 'feed', title: 'The Field Notebook', episodes: [{ id: 'episode', version: state.version, title: 'A Map of Small Things', edited: state.edited }] }], allow_mp3_reencode: true };
      if (state.lostAfter === name) { await route.abort('failed'); return; }
      if (state.invalidAfter === name) { await route.fulfill({ contentType: 'application/json', body: '{' }); return; }
      await route.fulfill({ contentType: 'application/json', body: JSON.stringify(result) });
    } catch (error) { if (!/closed|intercepted|Invalid Interception/.test(error.message)) errors.push(error.message); }
  });
  try {
    await page.goto(`${origin}/#${'a'.repeat(64)}`);
    await page.waitForFunction(() => window.mount);
    await run({ page, calls, state });
    assert.deepEqual(errors, []);
    console.log(`ok ${++passed} - ${name}`);
  } catch (error) {
    console.error(`not ok - ${name}`);
    throw error;
  } finally { await context.close(); }
}
async function mount(page, episode) {
  await page.evaluate(value => window.mount(value), episode);
  await page.getByRole('button', { name: 'Start cut', exact: true }).waitFor();
}
async function startCut(page) {
  await page.getByRole('button', { name: 'Start cut', exact: true }).click();
  await page.getByRole('button', { name: 'Preview cut', exact: true }).waitFor();
}
async function screenshot(page, name) {
  if (!process.env.EDITOR_SCREENSHOT_DIR) return;
  await mkdir(process.env.EDITOR_SCREENSHOT_DIR, { recursive: true });
  await page.waitForFunction(() => document.querySelector('.editor-wave')?.getAttribute('aria-busy') !== 'true');
  await page.screenshot({ path: `${process.env.EDITOR_SCREENSHOT_DIR}/${name}.png`, fullPage: true });
}
try {
  for (const [start, end] of [[14900, 15900], [100, 1100]]) {
    await test(`phone timestamp fields fit for ${start}-${end}`, async ({ page }) => {
      await page.evaluate(([start_ms, end_ms]) => {
        window.drafts.set('v1', { start_ms, end_ms });
        window.mount();
      }, [start, end]);
      await page.getByRole('slider', { name: 'Cut end' }).waitFor();
      for (const [name, value] of [['Cut start time', start], ['Cut end time', end]]) {
        const input = page.getByRole('textbox', { name, exact: true });
        assert.equal(await input.evaluate(node => window.parseTimestamp(node.value)), value);
        const box = await input.boundingBox();
        assert.ok(box.x >= 0 && box.x + box.width <= 390);
      }
    }, { duration: 16000, phone: true });
  }
  await test('timestamps round and reject invalid boundaries', async ({ page }) => {
    assert.deepEqual(await page.evaluate(() => [window.timestamp(3599999, 1), window.timestamp(3600000, 3), window.parseTimestamp('1:12:14.200'), window.parseTimestamp('72:14.2'), window.parseTimestamp('1:99'), window.parseTimestamp('NaN'), window.parseTimestamp('1:00.1234')]), ['1:00:00.0', '1:00:00.000', 4334200, 4334200, null, null, null]);
  });
  await test('long recording pans and zooms independently, edits inline and with keyboard', async ({ page, calls }) => {
    await page.evaluate(() => window.drafts.set('v1', { start_ms: 4334200, end_ms: 4382600 }));
    await page.evaluate(() => window.mount());
    const handle = page.getByRole('slider', { name: 'Cut start', exact: true });
    await handle.waitFor();
    assert.equal(await page.locator('.editor-current').textContent(), '1:12:08');
    await page.getByRole('combobox', { name: 'Waveform zoom' }).selectOption('30000');
    await page.getByRole('button', { name: /End timestamp.*outside visible/ }).waitFor();
    assert.deepEqual(await page.evaluate(() => { const { start_ms, end_ms } = window.drafts.get('v1'); return { start_ms, end_ms }; }), { start_ms: 4334200, end_ms: 4382600 });
    await handle.focus();
    await page.keyboard.press('ArrowRight');
    assert.equal(await page.evaluate(() => window.drafts.get('v1').start_ms), 4334300);
    await page.keyboard.press('Enter');
    const input = page.getByRole('textbox', { name: 'Start timestamp' });
    await input.fill('1:12:14.250');
    await page.getByRole('button', { name: 'Set', exact: true }).click();
    assert.equal(await page.evaluate(() => window.drafts.get('v1').start_ms), 4334250);
    await page.getByRole('button', { name: /Start timestamp.*edit timestamp/ }).click();
    await input.fill('2:00:00');
    await page.getByRole('button', { name: 'Set', exact: true }).click();
    assert.equal(await input.evaluate(node => node.validity.valid), false);
    await page.keyboard.press('Escape');
    await page.getByRole('slider', { name: 'Visible waveform window' }).evaluate(node => { node.value = '6000000'; node.dispatchEvent(new Event('input', { bubbles: true })); });
    assert.deepEqual(await page.evaluate(() => { const { start_ms, end_ms } = window.drafts.get('v1'); return { start_ms, end_ms }; }), { start_ms: 4334250, end_ms: 4382600 });
    assert.equal(await page.getByRole('slider', { name: 'Original audio playhead' }).getAttribute('aria-valuenow'), '4328200');
    await page.getByRole('button', { name: /Start timestamp.*outside visible/ }).click();
    await handle.waitFor();
    await screenshot(page, 'editor-zoom-desktop');
    assert.ok(calls.filter(call => call.name === 'wave').every(call => call.end_ms - call.start_ms <= 300000));
  });
  await test('pointer selection, drag handles and cancel restore the previous cut', async ({ page }) => {
    await mount(page);
    const wave = page.getByRole('group', { name: 'Original waveform', exact: true });
    const box = await wave.boundingBox();
    await page.mouse.move(box.x + box.width * .2, box.y + 100);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width * .6, box.y + 100, { steps: 5 });
    await page.mouse.up();
    const original = await page.evaluate(() => window.drafts.get('v1'));
    assert.ok(original.end_ms - original.start_ms > 45000);
    const handle = page.getByRole('slider', { name: 'Cut start', exact: true });
    const x = await handle.getAttribute('aria-valuenow');
    const hit = await handle.locator('rect').last().boundingBox();
    await page.mouse.move(hit.x + hit.width / 2, hit.y + hit.height / 2);
    await page.mouse.down();
    await page.mouse.move(hit.x + hit.width / 2 + 40, hit.y + hit.height / 2);
    await page.mouse.up();
    assert.ok(await page.evaluate(() => window.drafts.get('v1').start_ms) > Number(x));
    const beforeCancel = await page.evaluate(() => window.drafts.get('v1'));
    await page.mouse.move(box.x + 50, box.y + 100);
    await page.mouse.down();
    await page.mouse.move(box.x + 110, box.y + 100);
    await wave.dispatchEvent('pointercancel', { pointerId: 1 });
    await page.mouse.up();
    assert.deepEqual(await page.evaluate(() => window.drafts.get('v1')), beforeCancel);
  });
  await test('approval requires complete join playback and restore uses refreshed version', async ({ page, calls }) => {
    await mount(page);
    await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    const approve = page.getByRole('button', { name: 'Approve locally', exact: true });
    await approve.waitFor();
    assert.equal(await approve.isDisabled(), true);
    await page.getByRole('button', { name: 'Play join preview', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Edit cut', exact: true }).click();
    await page.getByRole('button', { name: 'Play original audio', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await approve.waitFor();
    await page.getByRole('button', { name: 'Replay preview', exact: true }).click();
    await page.getByRole('button', { name: 'Pause audio', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Pause audio', exact: true }).click();
    assert.equal(await approve.isDisabled(), true);
    assert.equal(calls.some(call => call.name === 'approve'), false);
    await page.getByRole('button', { name: 'Replay preview', exact: true }).click();
    await page.waitForFunction(() => !document.querySelector('.editor-footer .editor-primary').disabled, { timeout: 10000 });
    await screenshot(page, 'editor-preview-desktop');
    await approve.click();
    assert.equal(await page.getByRole('button', { name: 'Back to episodes', exact: true }).isDisabled(), true);
    assert.equal(await page.getByRole('button', { name: 'Edit cut', exact: true }).isDisabled(), true);
    await page.getByRole('heading', { name: 'Cut applied', exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.drafts.has('v1')), false);
    assert.equal(calls.filter(call => call.name === 'approve').length, 1);
    await page.getByRole('button', { name: 'Restore original…', exact: true }).last().click();
    await page.getByRole('button', { name: 'Restore original', exact: true }).click();
    await page.getByRole('heading', { name: 'Original restored', exact: true }).waitFor();
    assert.equal(calls.find(call => call.name === 'restore').version, 'v2');
  }, { approveDelay: 200 });
  for (const response of ['lostAfter', 'invalidAfter', 'lostBefore']) {
    await test(`unconfirmed approval retires its ticket and reloads current selection (${response})`, async ({ page, calls, state }) => {
      await mount(page); await startCut(page);
      await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
      await page.getByRole('button', { name: 'Replay preview', exact: true }).click();
      const approve = page.getByRole('button', { name: 'Approve locally', exact: true });
      await page.waitForFunction(() => !document.querySelector('.editor-footer .editor-primary').disabled);
      await approve.evaluate(node => { window.staleAction = node; });
      await approve.click();
      await page.getByRole('heading', { name: 'Check the current selection', exact: true }).waitFor();
      assert.equal(state.edited, response !== 'lostBefore');
      assert.equal(state.version, response === 'lostBefore' ? 'v1' : 'v2');
      const copy = await page.locator('main').textContent();
      assert.doesNotMatch(copy, /No cut was applied|Cut applied|now plays the edited/i);
      assert.match(copy, /private feed may have changed/);
      assert.equal(await approve.count(), 0);
      assert.equal(await page.locator('.editor-menu button').isDisabled(), true);
      assert.equal(await page.evaluate(() => window.drafts.has('v1')), true);
      await page.evaluate(() => window.staleAction.dispatchEvent(new MouseEvent('click')));
      assert.equal(calls.filter(call => call.name === 'approve').length, 1);
      assert.ok(calls.some(call => call.name === 'close'));
      assert.equal(calls.filter(call => call.name === 'library').length, 0);

      // Another tab's edit is not evidence that this particular cut succeeded.
      state.version = 'current-version';
      state.edited = true;
      state.cut = { start_ms: 18000, end_ms: 23000 };
      state.fail = { library: 'Could not load the library.' };
      const reload = page.getByRole('button', { name: 'Review current selection', exact: true });
      await reload.click();
      await page.getByRole('alert').waitFor();
      assert.equal(await reload.isEnabled(), true);
      assert.equal(calls.filter(call => call.name === 'open').length, 1);
      assert.doesNotMatch(await page.locator('main').textContent(), /No cut was applied|Cut applied/i);
      delete state.fail.library;
      await reload.click();
      await page.getByRole('slider', { name: 'Cut start', exact: true }).waitFor();
      assert.equal(calls.filter(call => call.name === 'open').at(-1).version, 'current-version');
      assert.equal(await page.getByRole('slider', { name: 'Cut start', exact: true }).getAttribute('aria-valuenow'), '18000');
      assert.equal(calls.filter(call => call.name === 'approve').length, 1);
      assert.equal(await page.getByRole('heading', { name: 'Cut applied', exact: true }).count(), 0);
    }, { [response]: 'approve', joinMs: 60, beforeMs: 30, afterMs: 30 });
  }
  for (const response of ['lostAfter', 'invalidAfter', 'lostBefore']) {
    await test(`unconfirmed restore retires its version and reloads current selection (${response})`, async ({ page, calls, state }) => {
      await page.evaluate(() => window.mount({ edited: true }));
      await page.getByRole('heading', { name: 'This episode has multiple cuts', exact: true }).waitFor();
      await page.getByRole('button', { name: 'Restore original…', exact: true }).last().click();
      const restore = page.getByRole('button', { name: 'Restore original', exact: true });
      await restore.evaluate(node => { window.staleAction = node; });
      await restore.click();
      await page.getByRole('heading', { name: 'Check the current selection', exact: true }).waitFor();
      assert.equal(state.edited, response === 'lostBefore');
      assert.equal(state.version, response === 'lostBefore' ? 'v1' : 'v3');
      assert.doesNotMatch(await page.locator('main').textContent(), /No cut was applied|Original restored|now plays the full/i);
      assert.equal(await restore.count(), 0);
      assert.equal(await page.locator('.editor-menu button').isDisabled(), true);
      await page.evaluate(() => window.staleAction.dispatchEvent(new MouseEvent('click')));
      assert.equal(calls.filter(call => call.name === 'restore').length, 1);
      assert.ok(calls.some(call => call.name === 'close'));
      await page.getByRole('button', { name: 'Review current selection', exact: true }).click();
      if (state.edited) await page.getByRole('heading', { name: 'This episode has multiple cuts', exact: true }).waitFor();
      else await page.getByRole('button', { name: 'Start cut', exact: true }).waitFor();
      assert.equal(calls.filter(call => call.name === 'open').at(-1).version, state.version);
      assert.equal(calls.filter(call => call.name === 'restore').length, 1);
      assert.equal(await page.getByRole('heading', { name: 'Original restored', exact: true }).count(), 0);
    }, { [response]: 'restore', edited: true });
  }
  await test('Shelf phone layout has editable boundaries, transport and cut duration', async ({ page, calls }) => {
    await page.evaluate(() => { window.drafts.set('v1', { start_ms: 4334200, end_ms: 4382600 }); window.mount(); });
    const preview = page.getByRole('button', { name: 'Preview cut', exact: true });
    await preview.waitFor();
    assert.match(await preview.textContent(), /48\.4 sec/);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    const start = page.getByRole('textbox', { name: 'Cut start time', exact: true });
    const end = page.getByRole('textbox', { name: 'Cut end time', exact: true });
    await screenshot(page, 'editor-shelf-phone');
    assert.ok((await preview.boundingBox()).y + (await preview.boundingBox()).height <= 824);
    await start.fill('1:12:14.250');
    await start.press('Enter');
    assert.equal(await page.evaluate(() => window.drafts.get('v1').start_ms), 4334250);
    await end.fill('1:12:00');
    await end.press('Enter');
    assert.equal(await end.evaluate(node => node.validity.valid), false);
    await preview.click();
    assert.equal(calls.some(call => call.name === 'preview'), false);
    await end.press('Escape');
    assert.equal(await end.inputValue(), '1:13:02.6');
    assert.equal(calls.some(call => ['preview', 'join', 'approve', 'audio'].includes(call.name)), false);
    await page.getByRole('slider', { name: 'Original audio position', exact: true }).evaluate(node => { node.value = '4329000'; node.dispatchEvent(new Event('input')); });
    assert.equal(await page.locator('.editor-current').textContent(), '1:12:09');
    assert.equal(await page.getByRole('slider', { name: 'Original audio playhead', exact: true }).getAttribute('aria-valuenow'), '4329000');
    await page.getByRole('combobox', { name: 'Waveform zoom' }).selectOption('30000');
    await page.getByRole('button', { name: /End timestamp.*outside visible/ }).waitFor();
    await screenshot(page, 'editor-zoom-phone');
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('heading', { name: 'Preview cut', exact: true }).waitFor();
    await screenshot(page, 'editor-preview-phone');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  }, { phone: true });
  await test('scrubbing across a long episode moves the waveform but not the draft', async ({ page }) => {
    await page.evaluate(() => { window.drafts.set('v1', { start_ms: 4334200, end_ms: 4382600 }); window.mount(); });
    const transport = page.getByRole('slider', { name: 'Original audio position', exact: true });
    await transport.evaluate(node => { node.value = '6000000'; node.dispatchEvent(new Event('input')); });
    await page.waitForFunction(() => window.drafts.get('v1').from === 5940000);
    const draft = await page.evaluate(() => window.drafts.get('v1'));
    assert.equal(draft.to, 6060000);
    assert.deepEqual([draft.start_ms, draft.end_ms], [4334200, 4382600]);
    assert.ok(await page.locator('.editor-playhead').getAttribute('d'));
  }, { phone: true });
  await test('draft mini-waves stay bounded and never enter review API payloads', async ({ page, calls }) => {
    await page.evaluate(() => { window.drafts.set('v1', { start_ms: 4334200, end_ms: 4382600, peaks: [1], from: 0, to: 1 }); window.mount(); });
    await page.waitForFunction(() => window.drafts.get('v1').peaks?.length > 1);
    const draft = await page.evaluate(() => window.drafts.get('v1'));
    const wave = calls.filter(call => call.name === 'wave').at(-1);
    assert.ok(draft.peaks.length <= 75 && draft.peaks.every(value => Number.isFinite(value) && value >= 0 && value <= 1));
    assert.equal(draft.from, wave.start_ms);
    assert.equal(draft.to, wave.end_ms);
    await page.getByRole('textbox', { name: 'Cut start time', exact: true }).fill('1:12:14.250');
    await page.getByRole('textbox', { name: 'Cut start time', exact: true }).press('Enter');
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('button', { name: 'Approve locally', exact: true }).waitFor();
    const preview = calls.filter(call => call.name === 'preview').at(-1);
    assert.deepEqual(Object.keys(preview).sort(), ['end_ms', 'name', 'session', 'start_ms']);
    assert.equal(preview.start_ms, 4334250);
    assert.equal(calls.some(call => call.name === 'approve'), false);
  });
  await test('opening an approved cut does not create an unrequested draft', async ({ page }) => {
    await page.evaluate(() => window.mount({ edited: true }));
    await page.getByRole('button', { name: 'Preview cut', exact: true }).waitFor();
    await page.waitForFunction(() => document.querySelector('.editor-wave').getAttribute('aria-busy') === 'false');
    assert.equal(await page.evaluate(() => window.drafts.has('v1')), false);
  }, { edited: true, cut: { start_ms: 1000, end_ms: 2000 } });
  await test('draft mini-wave fields are omitted until visible waveform data arrives', async ({ page }) => {
    await mount(page); await startCut(page);
    assert.deepEqual(await page.evaluate(() => Object.keys(window.drafts.get('v1')).sort()), ['end_ms', 'start_ms']);
    await page.waitForFunction(() => window.drafts.get('v1').peaks?.length > 0);
  }, { waveDelay: 500 });
  await test('bounded Web Audio schedules contiguous chunks and releases nodes', async ({ page, calls }) => {
    await page.evaluate(() => {
      window.playResult = null;
      window.testPlayer = new window.BoundedAudio(() => {}, () => {}, error => { window.playResult = error.message; });
      window.testPlayer.play(0, 1000, async (start, end, signal) => {
        const response = await fetch('/api/audio', { method: 'POST', body: JSON.stringify({ session: 'session', start_ms: start, end_ms: end }), signal });
        return response.arrayBuffer();
      }, 120, () => { window.playResult = 'complete'; });
    });
    await page.waitForFunction(() => window.playResult !== null);
    assert.equal(await page.evaluate(() => window.playResult), 'complete');
    const stats = await page.evaluate(() => window.audioStats);
    assert.ok(stats.maxActive <= 2);
    assert.equal(stats.active, 0);
    for (let i = 1; i < stats.sources.length; i++) assert.ok(Math.abs(stats.sources[i].when - stats.sources[i - 1].when - stats.sources[i - 1].duration) < .002);
    const ranges = calls.filter(call => call.name === 'audio');
    for (let i = 1; i < ranges.length; i++) assert.equal(ranges[i].start_ms, ranges[i - 1].end_ms);
    await page.evaluate(() => window.testPlayer.dispose());
  });
  await test('original audio is bounded and detachment cancels playback and pending wave work', async ({ page, calls }) => {
    await mount(page);
    await page.getByRole('button', { name: 'Play original audio', exact: true }).click();
    await page.waitForFunction(() => window.audioStats.active === 2);
    const audio = calls.filter(call => call.name === 'audio');
    assert.equal(audio.length, 2);
    assert.equal(audio[0].end_ms, audio[1].start_ms);
    await page.evaluate(() => document.querySelector('main').remove());
    await page.waitForFunction(() => window.audioStats.active === 0 && window.audioStats.closed === 1);
    await page.waitForFunction(() => !window.testPlayer);
    assert.equal(calls.filter(call => call.name === 'audio').length, 2);
    assert.ok(calls.some(call => call.name === 'close'));
  });
  await test('seeking during an audio request never starts stale chunks', async ({ page, calls }) => {
    await mount(page);
    await page.getByRole('button', { name: 'Play original audio', exact: true }).click();
    await page.getByRole('button', { name: 'Pause audio', exact: true }).waitFor();
    await page.getByRole('slider', { name: 'Original audio playhead', exact: true }).focus();
    await page.keyboard.press('ArrowRight');
    await page.waitForFunction(() => window.audioStats.active === 2);
    assert.equal(calls.filter(call => call.name === 'audio').some(call => call.start_ms === 1000), true);
    assert.equal(await page.evaluate(() => window.audioStats.sources.length), 2);
    await page.getByRole('button', { name: 'Pause audio', exact: true }).click();
    assert.equal(await page.evaluate(() => window.audioStats.active), 0);
  }, { audioDelay: 200 });
  await test('largest waveform windows stay bounded after fractional pointer panning', async ({ page, calls }) => {
    await mount(page);
    await page.getByRole('combobox', { name: 'Waveform zoom' }).selectOption('300000');
    await page.getByRole('group', { name: 'Original waveform', exact: true }).dispatchEvent('wheel', { deltaY: .7 });
    await page.waitForFunction(() => document.querySelector('.editor-wave').getAttribute('aria-busy') === 'false');
    assert.ok(calls.filter(call => call.name === 'wave').length > 0);
    assert.ok(calls.filter(call => call.name === 'wave').every(call => call.end_ms - call.start_ms <= 300000));
  });
  await test('late join response cannot replace the library after leaving', async ({ page, calls }) => {
    await mount(page); await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.editor-primary')?.textContent === 'Preparing preview…');
    await page.getByRole('button', { name: 'Back to episodes', exact: true }).click();
    await delay(350);
    assert.equal(await page.evaluate(() => document.querySelector('main').childElementCount), 0);
    assert.equal(await page.evaluate(() => window.audioStats.active), 0);
    assert.equal(calls.some(call => call.name === 'approve'), false);
  }, { joinDelay: 200 });
  await test('late open closes its scratch session after leaving', async ({ page, calls }) => {
    await page.evaluate(() => window.mount());
    await page.getByRole('button', { name: 'Back to episodes', exact: true }).click();
    await delay(350);
    assert.equal(await page.evaluate(() => window.backCount), 1);
    assert.equal(calls.filter(call => call.name === 'close').length, 1);
    assert.equal(calls.filter(call => call.name === 'wave').length, 0);
  }, { openDelay: 200 });
  await test('changing a draft cancels a pending preview and never exposes stale approval', async ({ page, calls }) => {
    await mount(page); await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('slider', { name: 'Cut end', exact: true }).focus();
    await page.keyboard.press('ArrowLeft');
    await delay(350);
    assert.equal(await page.getByRole('button', { name: 'Approve locally', exact: true }).count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Preview cut', exact: true }).isEnabled(), true);
    assert.equal(calls.filter(call => call.name === 'join').length, 0);
  }, { previewDelay: 200 });
  await test('changed downloads keep old drafts and offer fresh review without applying cuts', async ({ page, calls, state }) => {
    await mount(page); await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('heading', { name: 'This download changed', exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.drafts.has('v1')), true);
    assert.equal(calls.some(call => call.name === 'approve'), false);
    delete state.fail.preview;
    state.version = 'v2';
    await page.getByRole('button', { name: 'Review new audio', exact: true }).click();
    await page.getByRole('button', { name: 'Start cut', exact: true }).waitFor();
    assert.equal(calls.filter(call => call.name === 'open').at(-1).version, 'v2');
  }, { fail: { preview: 'This download changed. Open the episode again.' } });
  await test('MP3 permission stays opt-in and the preview explains re-encoding', async ({ page, calls }) => {
    await page.evaluate(() => window.mount({}, false));
    await page.getByRole('button', { name: 'Start cut', exact: true }).waitFor();
    await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('alert').waitFor();
    assert.match(await page.getByRole('alert').textContent(), /Enable local MP3/);
    assert.equal(calls.some(call => call.name === 'preview'), false);
    await page.evaluate(() => window.mount({}, true));
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByText('MP3 cuts are re-encoded locally; this WAV preview checks the join.', { exact: true }).waitFor();
  }, { clock: 'ffmpeg-decoded-v1' });
  await test('non-stale errors remain inline and do not enable approval', async ({ page }) => {
    await mount(page); await startCut(page);
    await page.getByRole('button', { name: 'Preview cut', exact: true }).click();
    await page.getByRole('alert').waitFor();
    assert.equal(await page.getByRole('alert').textContent(), 'Audio conversion failed.');
    assert.equal(await page.getByRole('heading', { name: 'This download changed', exact: true }).count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Preview cut', exact: true }).isEnabled(), true);
  }, { fail: { preview: 'Audio conversion failed.' } });
  await test('multi-cut episodes only offer restore and cancellation preserves the edit', async ({ page, calls }) => {
    await page.evaluate(() => window.mount({ edited: true }));
    await page.getByRole('heading', { name: 'This episode has multiple cuts', exact: true }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Start cut', exact: true }).count(), 0);
    await page.getByRole('button', { name: 'Restore original…', exact: true }).last().click();
    await page.getByRole('button', { name: 'Cancel', exact: true }).click();
    await page.getByRole('heading', { name: 'This episode has multiple cuts', exact: true }).waitFor();
    assert.equal(calls.some(call => call.name === 'approve' || call.name === 'restore'), false);
  }, { edited: true });
  console.log(`${passed} editor checks passed`);
} finally {
  await browser.close();
  await new Promise(resolve => server.close(resolve));
}
