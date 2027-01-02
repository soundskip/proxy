# Offline browser smoke

Run from the repository root with Node 20+, FFmpeg, and the built proxy binary:

```sh
cargo build --locked
npm --prefix tests/browser ci --ignore-scripts --registry=https://registry.npmjs.org
npm --prefix tests/browser run validate-fixture
PLAYWRIGHT_CHANNEL=chrome npm --prefix tests/browser run smoke
```

`PLAYWRIGHT_CHANNEL=chrome` uses installed Google Chrome, including Chrome on GitHub's Ubuntu runners. Alternatively install Playwright's pinned Chromium during test setup, then omit the channel:

```sh
(cd tests/browser && npx --no-install playwright install --with-deps chromium)
npm --prefix tests/browser run smoke
```

Run `npm --prefix tests/browser test` for the library, editor and invited feedback checks plus the smoke test. The focused browser checks use local simulated responses. CI runs the suite with `PLAYWRIGHT_EXECUTABLE_PATH` set to the installed Chrome binary. Without that variable, install Playwright's Chromium as shown above.

For an existing external Playwright installation, skip npm setup and run:

```sh
SOUNDSKIP_PROXY=/absolute/path/to/soundskip-proxy \
PLAYWRIGHT_MODULE=/absolute/path/to/playwright/index.mjs \
PLAYWRIGHT_EXECUTABLE_PATH=/absolute/path/to/chrome-headless-shell \
node tests/browser/smoke.mjs
```

`SOUNDSKIP_PROXY` defaults to this repository's `target/debug/soundskip-proxy`. `PLAYWRIGHT_EXECUTABLE_PATH` and `PLAYWRIGHT_CHANNEL` are alternatives. Fixture validation does not load Playwright or need a browser:

```sh
SOUNDSKIP_PROXY=/absolute/path/to/soundskip-proxy node tests/browser/fixture.mjs
```

The fixture writes private, disposable config/state/cache files and a seeded noise WAV. Its literal-loopback HTTPS feed and enclosure URLs are rejected by the production downloader before DNS or socket I/O. There is no artwork, real feed, recording, community lookup, API mock, or production fixture endpoint. Browser routing rejects any non-admin origin. Only the launched binary's loopback listeners are contacted; normal browser updates/background activity should be disabled by Playwright's launch defaults. Tests remove private files and terminate the child process on success or failure.

Validation exercises the existing CLI's status, cached decode/export, draft preview, approval, and restore. The browser smoke launches a fresh real `web` process for each desktop/mobile viewport. It covers feed navigation, exact boundary entry and zoom, draft persistence in session memory, disabled approval before actual join playback, explicit approval and canceled/confirmed restore, settings persistence, missing/wrong-token and Origin rejection, clean-context isolation, fragment removal, empty browser storage, and loss of authorization after reload. State files prove previews do not publish edits and approval/restore each create a new version.

The script fails on external browser requests, uncaught page errors, CSP violations, or horizontal overflow. Its timeouts are bounded; allow about a minute for both viewports on a loaded runner. It intentionally does not test upstream refresh/add, public community writes, or MP3 encoding quality.
