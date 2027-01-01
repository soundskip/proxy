## Change

Describe the change and its limits.

## Verification

List commands run, results, and checks that still need hosted infrastructure.

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --locked --all-targets --all-features -- -D warnings`
- [ ] `cargo test --locked --all-features` with local FFmpeg installed
- [ ] Required `check` passes, including Docker smoke with a private mounted directory
- [ ] Private URLs, credentials, capability paths, and recordings stay out of logs and fixtures
- [ ] No automatic edits from community proposals or unknown evidence
- [ ] Setup/config/CLI changes agree with `docs/core.md` and `docs/deploy.md`
- [ ] Product guidance reviewed for website impact; no UI implemented without owner approval

## Safety

Call out network, permission, persistence, resource, or compatibility changes. Use only synthetic test data. No release or deployment is authorized by this PR.
