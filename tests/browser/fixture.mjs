import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { chmod, mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const binary = resolve(process.env.SOUNDSKIP_PROXY || fileURLToPath(new URL('../../target/debug/soundskip-proxy', import.meta.url)));
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const json = async path => JSON.parse(await readFile(path, 'utf8'));
const privateWrite = (path, bytes) => writeFile(path, bytes, { mode: 0o600 });
const writeJson = (path, value) => privateWrite(path, JSON.stringify(value));

function episodeId(url, guid) {
  const hash = createHash('sha256').update('soundskip-proxy-feed-episode-v1\0');
  for (const value of [url, 'guid', guid]) {
    const bytes = Buffer.from(value);
    const length = Buffer.alloc(8);
    length.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(length).update(bytes);
  }
  return hash.digest('hex');
}

function noiseWav() {
  const samples = 16 * 8000;
  const wav = Buffer.alloc(44 + samples * 2);
  wav.write('RIFF');
  wav.writeUInt32LE(wav.length - 8, 4);
  wav.write('WAVEfmt ', 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(8000, 24);
  wav.writeUInt32LE(16000, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(samples * 2, 40);
  let seed = 0x12345678;
  for (let i = 0; i < samples; i++) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    wav.writeInt16LE((seed >>> 20) - 2048, 44 + i * 2);
  }
  return wav;
}

async function freePort() {
  const server = createServer();
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const port = server.address().port;
  await new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
  return port;
}

export async function createFixture() {
  const root = await mkdtemp(join(tmpdir(), 'soundskip-browser-'));
  await chmod(root, 0o700);
  try {
    const data = join(root, 'data');
    const cache = join(data, 'cache');
    await mkdir(cache, { recursive: true, mode: 0o700 });
    const original = 'c'.repeat(64);
    const object = join(cache, original);
    await mkdir(object, { mode: 0o700 });
    const wav = noiseWav();
    const digest = sha256(wav);
    const created = Math.floor(Date.now() / 1000);
    await privateWrite(join(cache, '.format'), 'soundskip disposable audio cache 1\n');
    await privateWrite(join(object, 'blob'), wav);
    await writeJson(join(object, 'metadata.json'), {
      mime: 'audio/wav', bytes: wav.length, digest, created_secs: created, created_nanos: 0,
    });
    const feeds = [];
    const snapshots = {};
    const versions = {};
    for (const [index, title] of ['Synthetic workshop', 'Synthetic field notes'].entries()) {
      const id = String(index + 1).repeat(64);
      // Literal loopback is rejected before DNS or socket I/O by the production downloader.
      const url = `https://127.0.0.1/feed-${index}.xml`;
      const source = `https://127.0.0.1/noise-${index}.wav`;
      const guid = `synthetic-${index}`;
      const episode = episodeId(url, guid);
      const version = String(index + 4).repeat(64);
      const episodeTitle = index ? 'Fixture notebook' : 'Fixture join exercise';
      const xml = `<?xml version="1.0"?><rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>${title}</title><description>Synthetic offline browser fixture</description><item><guid>${guid}</guid><title>${episodeTitle}</title><pubDate>Tue, 02 Jun 2026 12:00:00 GMT</pubDate><itunes:duration>00:16</itunes:duration><enclosure url="${source}" type="audio/wav" length="${wav.length}"/></item></channel></rss>`;
      feeds.push({ id, capability: String(index + 7).repeat(64), url, authorization: 'Bearer synthetic-private-fixture', public: false });
      snapshots[id] = { source_url: url, xml, final_url: url, episodes: [{ id: episode, version, key: null }] };
      versions[version] = { feed: id, episode, source, original, selected: original, digest, mime: 'audio/wav', created, approval: null };
    }
    const port = await freePort();
    const config = join(root, 'config.json');
    const state = join(data, 'state.json');
    await writeJson(config, {
      version: 1, listen: `127.0.0.1:${port}`, public_base: `http://127.0.0.1:${port}/`, data_dir: data,
      max_cache_bytes: 64 * 1024 ** 2, max_age_secs: 604800, max_feed_bytes: 2097152,
      max_media_bytes: 32 * 1024 ** 2, refresh_secs: 604800, allow_mp3_reencode: false,
      community_server: null, feeds,
    });
    await writeJson(state, { feeds: snapshots, versions });
    const feed = feeds[0].id;
    const { id: episode, version } = snapshots[feed].episodes[0];
    return { root, config, state, feed, episode, version, digest, wav,
      readState: () => json(state), readConfig: () => json(config),
      cleanup: () => rm(root, { recursive: true, force: true }),
    };
  } catch (error) {
    await rm(root, { recursive: true, force: true });
    throw error;
  }
}

export function cli(fixture, command, args = []) {
  return execFileSync(binary, [command, '--config', fixture.config, ...args], {
    encoding: 'utf8', timeout: 20000, stdio: ['ignore', 'pipe', 'pipe'],
  });
}

export async function validateFixture() {
  const fixture = await createFixture();
  try {
    const episodeArgs = ['--feed', fixture.feed, '--episode', fixture.episode];
    const status = JSON.parse(cli(fixture, 'status'));
    assert.equal(status.feeds, 2);
    assert.equal(status.versions, 2);
    assert.equal(status.cached_bytes, fixture.wav.length);
    const episodes = () => JSON.parse(cli(fixture, 'status', ['--feed', fixture.feed]));
    assert.deepEqual(episodes(), [{ id: fixture.episode, version: fixture.version, digest: fixture.digest, edited: false }]);
    const preview = JSON.parse(cli(fixture, 'preview-original', [...episodeArgs, '--output', join(fixture.root, 'decoded.wav')]));
    assert.equal(preview.digest, fixture.digest);
    assert.ok(preview.clock);
    const output = join(fixture.root, 'export.wav');
    cli(fixture, 'export-original', [...episodeArgs, '--output', output]);
    assert.deepEqual(await readFile(output), fixture.wav);
    const approval = join(fixture.root, 'approval.json');
    await writeJson(approval, { digest: preview.digest, clock: preview.clock, cuts: [{ start_ms: 4000, end_ms: 8000 }] });
    cli(fixture, 'preview-edit', [...episodeArgs, '--approval-file', approval, '--output', join(fixture.root, 'join.wav')]);
    assert.equal(episodes()[0].edited, false);
    cli(fixture, 'approve', [...episodeArgs, '--approval-file', approval]);
    assert.equal(episodes()[0].edited, true);
    assert.notEqual(episodes()[0].version, fixture.version);
    cli(fixture, 'restore', episodeArgs);
    assert.equal(episodes()[0].edited, false);
    console.log('PASS offline fixture: status, cached decode/export, draft preview, approval, restore');
  } finally { await fixture.cleanup(); }
}

export async function launch(fixture) {
  const child = spawn(binary, ['web', '--config', fixture.config, '--port', '0'], { stdio: ['ignore', 'pipe', 'pipe'] });
  const stop = async () => {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = once(child, 'exit');
    child.kill('SIGTERM');
    const timer = setTimeout(() => child.kill('SIGKILL'), 3000);
    try { await exited; } finally { clearTimeout(timer); }
  };
  try {
    const url = await new Promise((resolve, reject) => {
      let stdout = '';
      const timer = setTimeout(() => finish(new Error('web launch timed out')), 15000);
      const finish = (error, url) => {
        clearTimeout(timer);
        child.stdout.off('data', onData);
        child.off('error', onError);
        child.off('exit', onExit);
        error ? reject(error) : resolve(url);
      };
      const onError = () => finish(new Error('could not launch SOUNDSKIP_PROXY'));
      const onExit = () => finish(new Error('web exited before printing its launch URL; build the integrated web binary'));
      const onData = bytes => {
        stdout += bytes.toString();
        const match = stdout.match(/^http:\/\/127\.0\.0\.1:\d+\/#([0-9a-f]{64})\r?$/m);
        if (match) finish(null, match[0].trim());
        else if (stdout.length > 16384) finish(new Error('unexpected web launch output'));
      };
      child.stdout.on('data', onData);
      child.on('error', onError);
      child.on('exit', onExit);
      child.stderr.resume();
    });
    return { url, origin: new URL(url).origin, token: new URL(url).hash.slice(1), stop };
  } catch (error) { await stop(); throw error; }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await validateFixture();
}
