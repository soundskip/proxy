//! Private, single-editor review sessions. A fetched join is necessary for approval;
//! the browser additionally requires completed playback before enabling its button.

use super::{Approval, Engine, Version, preview_clock, timestamp};
use crate::{audio, config};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::Cursor,
    time::{Duration, Instant},
};

const CHANGED: &str = "This episode changed or its local audio expired. Open it again.";
const INVALID: &str = "Invalid review request.";
const UNAVAILABLE: &str = "Local audio is unavailable or unsupported.";
const REVIEW: &str = "Preview this exact cut and play the join before approving.";
const IDLE_LIMIT: Duration = Duration::from_secs(30 * 60);
const SCRATCH_DIR: &str = "review-scratch";
const SCRATCH_FORMAT: &str = "soundskip private review scratch 1";

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
pub(crate) struct Review {
    active: Option<Session>,
}

struct Session {
    id: String,
    feed: String,
    episode: String,
    version: String,
    digest: String,
    clock: String,
    _scratch: tempfile::TempDir,
    wav: std::path::PathBuf,
    spec: hound::WavSpec,
    frames: u64,
    duration_ms: u32,
    editable: bool,
    ticket: Option<Ticket>,
    touched: Instant,
}

struct Ticket {
    id: String,
    cut: audio::Cut,
    fetched: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    feed: String,
    episode: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionId {
    session: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    session: String,
    start_ms: u32,
    end_ms: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wave {
    session: String,
    start_ms: u32,
    end_ms: u32,
    bins: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketId {
    session: String,
    ticket: String,
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    if body.len() > 65536 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(INVALID);
    }
    serde_json::from_slice(body).map_err(|_| INVALID)
}

fn json(value: impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(&value).map_err(|_| UNAVAILABLE)
}

fn current(engine: &Engine, request: &Open) -> Result<Version> {
    let (version, record) = engine
        .current(&request.feed, &request.episode)
        .map_err(|_| CHANGED)?;
    let source = engine.feed(&request.feed).map_err(|_| CHANGED)?;
    let state = engine.state.lock().map_err(|_| UNAVAILABLE)?;
    let snapshot = state.feeds.get(&request.feed).ok_or(CHANGED)?;
    if version != request.version
        || record.feed != request.feed
        || record.episode != request.episode
        || snapshot.source_url.as_deref() != Some(source.url.as_str())
        || timestamp()
            .map_err(|_| UNAVAILABLE)?
            .saturating_sub(record.created)
            > engine.config.max_age_secs
    {
        return Err(CHANGED);
    }
    Ok(record)
}

fn staging(engine: &Engine) -> Result<tempfile::TempDir> {
    // Engine holds the cache's exclusive process lock. Serialize cleanup with its
    // operations as well; the caller has already dropped the sole active session.
    let _operation = engine.operation.lock().map_err(|_| UNAVAILABLE)?;
    let root = engine.config.data_dir.join(SCRATCH_DIR);
    let mut directory = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    match directory.create(&root) {
        Ok(()) => {
            let mut marker = tempfile::NamedTempFile::new_in(&root).map_err(|_| UNAVAILABLE)?;
            serde_json::to_writer(&mut marker, SCRATCH_FORMAT).map_err(|_| UNAVAILABLE)?;
            marker.as_file().sync_all().map_err(|_| UNAVAILABLE)?;
            marker
                .persist_noclobber(root.join(".format"))
                .map_err(|_| UNAVAILABLE)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(UNAVAILABLE),
    }
    config::private_dir(&root).map_err(|_| UNAVAILABLE)?;
    let format: String =
        config::read_private_limit(&root.join(".format"), 128).map_err(|_| UNAVAILABLE)?;
    if format != SCRATCH_FORMAT {
        return Err(UNAVAILABLE);
    }
    for entry in std::fs::read_dir(&root).map_err(|_| UNAVAILABLE)? {
        let entry = entry.map_err(|_| UNAVAILABLE)?;
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_prefix("session-")) else {
            continue;
        };
        // Never sweep the data directory, unknown names, symlinks, or unmarked roots.
        if name.len() != 32 || !name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            continue;
        }
        config::private_dir(&entry.path()).map_err(|_| UNAVAILABLE)?;
        std::fs::remove_dir_all(entry.path()).map_err(|_| UNAVAILABLE)?;
    }
    let mut stage = tempfile::Builder::new();
    stage.prefix("session-").rand_bytes(32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        stage.permissions(std::fs::Permissions::from_mode(0o700));
    }
    stage.tempdir_in(root).map_err(|_| UNAVAILABLE)
}

impl Review {
    pub(crate) fn expire_idle(&mut self) {
        if self
            .active
            .as_ref()
            .is_some_and(|s| s.touched.elapsed() >= IDLE_LIMIT)
        {
            self.active = None;
        }
    }

    /// The caller serializes open, approve and restore with episode selection changes.
    pub(crate) fn call(&mut self, engine: &Engine, name: &str, body: &[u8]) -> Result<Vec<u8>> {
        self.expire_idle();
        match name {
            "open" => {
                let request: Open = parse(body)?;
                self.active = None;
                current(engine, &request)?;
                let scratch = staging(engine)?;
                let wav = scratch.path().join("original.wav");
                let preview = engine
                    .preview(&request.feed, &request.episode, &wav)
                    .map_err(|_| UNAVAILABLE)?;
                let record = current(engine, &request).and_then(|r| {
                    if r.digest.as_deref() == Some(&preview.digest) {
                        Ok(r)
                    } else {
                        Err(CHANGED)
                    }
                })?;
                let reader = hound::WavReader::open(&wav).map_err(|_| UNAVAILABLE)?;
                let spec = reader.spec();
                let frames = u64::from(reader.duration());
                let duration_ms = u32::try_from(frames * 1000 / u64::from(spec.sample_rate))
                    .map_err(|_| UNAVAILABLE)?;
                if duration_ms == 0 {
                    return Err(UNAVAILABLE);
                }
                let cut = record.approval.as_ref().and_then(|a| {
                    if a.cuts.len() == 1 {
                        a.cuts.first()
                    } else {
                        None
                    }
                });
                let editable = record.approval.as_ref().is_none_or(|a| a.cuts.len() == 1);
                let id = config::token().map_err(|_| UNAVAILABLE)?;
                let response = json(serde_json::json!({
                    "session": id, "duration_ms": duration_ms, "clock": preview.clock,
                    "edited": record.selected != record.original, "cut": cut,
                }))?;
                self.active = Some(Session {
                    id,
                    feed: request.feed,
                    episode: request.episode,
                    version: request.version,
                    digest: preview.digest,
                    clock: preview.clock,
                    _scratch: scratch,
                    wav,
                    spec,
                    frames,
                    duration_ms,
                    editable,
                    ticket: None,
                    touched: Instant::now(),
                });
                Ok(response)
            }
            "wave" => {
                let request: Wave = parse(body)?;
                let session = self.session(engine, &request.session)?;
                if !(1..=2048).contains(&request.bins) {
                    return Err(INVALID);
                }
                let range = session.window(request.start_ms, request.end_ms, 300_000)?;
                json(serde_json::json!({"peaks": session.peaks(&[range], request.bins)?}))
            }
            "audio" => {
                let request: Window = parse(body)?;
                let session = self.session(engine, &request.session)?;
                let range = session.window(request.start_ms, request.end_ms, 12_000)?;
                session.audio(&[range])
            }
            "preview" => {
                let request: Window = parse(body)?;
                let session = self.session(engine, &request.session)?;
                // A new cut attempt supersedes this session's exact-cut ticket.
                session.ticket = None;
                if !session.editable {
                    return Err("Restore this multi-cut edit before making a new cut.");
                }
                if session.clock == "ffmpeg-decoded-v1" && !engine.config.allow_mp3_reencode {
                    return Err("Enable local MP3 reencoding in settings before approving a cut.");
                }
                let cut = audio::Cut {
                    start_ms: request.start_ms,
                    end_ms: request.end_ms,
                };
                let ranges = session.join_ranges(&cut)?;
                let peaks = session.peaks(&ranges, 512)?;
                let id = config::token().map_err(|_| UNAVAILABLE)?;
                let response = json(serde_json::json!({
                    "ticket": id, "before_ms": cut.start_ms.min(3000),
                    "after_ms": (session.duration_ms - cut.end_ms).min(3000), "peaks": peaks,
                }))?;
                session.ticket = Some(Ticket {
                    id,
                    cut,
                    fetched: false,
                });
                Ok(response)
            }
            "join" => {
                let request: TicketId = parse(body)?;
                let session = self.session(engine, &request.session)?;
                let ticket = session
                    .ticket
                    .as_ref()
                    .filter(|t| t.id == request.ticket)
                    .ok_or(REVIEW)?;
                let bytes = session.audio(&session.join_ranges(&ticket.cut)?)?;
                session.ticket.as_mut().ok_or(REVIEW)?.fetched = true;
                Ok(bytes)
            }
            "approve" => {
                let request: TicketId = parse(body)?;
                let session = self.session(engine, &request.session)?;
                let ticket = session
                    .ticket
                    .take()
                    .filter(|t| t.id == request.ticket && t.fetched)
                    .ok_or(REVIEW)?;
                if !session.editable {
                    return Err(REVIEW);
                }
                let approval = Approval {
                    digest: session.digest.clone(),
                    clock: session.clock.clone(),
                    cuts: vec![ticket.cut],
                };
                let result = engine
                    .approve(&session.feed, &session.episode, approval)
                    .map_err(|_| CHANGED);
                self.active = None;
                result?;
                json(serde_json::json!({}))
            }
            "restore" => {
                let request: Open = parse(body)?;
                let record = current(engine, &request)?;
                if record.selected == record.original {
                    return Err(CHANGED);
                }
                let result = (|| {
                    let original = engine
                        .store
                        .get(&record.original)
                        .map_err(|_| CHANGED)?
                        .ok_or(CHANGED)?;
                    if record.digest.as_ref() != Some(&original.digest)
                        || super::hash_file(&original.path).map_err(|_| CHANGED)? != original.digest
                    {
                        return Err(CHANGED);
                    }
                    engine
                        .restore(&request.feed, &request.episode)
                        .map_err(|_| CHANGED)
                })();
                if self
                    .active
                    .as_ref()
                    .is_some_and(|s| s.feed == request.feed && s.episode == request.episode)
                {
                    self.active = None;
                }
                result?;
                json(serde_json::json!({}))
            }
            "close" => {
                let request: SessionId = parse(body)?;
                if self
                    .active
                    .as_ref()
                    .is_some_and(|s| s.id == request.session)
                {
                    self.active = None;
                }
                json(serde_json::json!({}))
            }
            _ => Err(INVALID),
        }
    }

    fn session(&mut self, engine: &Engine, id: &str) -> Result<&mut Session> {
        let session = self.active.as_ref().filter(|s| s.id == id).ok_or(CHANGED)?;
        let valid = current(
            engine,
            &Open {
                feed: session.feed.clone(),
                episode: session.episode.clone(),
                version: session.version.clone(),
            },
        )
        .and_then(|record| {
            let original = engine
                .store
                .get(&record.original)
                .map_err(|_| CHANGED)?
                .ok_or(CHANGED)?;
            if record.digest.as_deref() != Some(&session.digest)
                || original.digest != session.digest
                || preview_clock(&original.mime).map_err(|_| CHANGED)? != session.clock
            {
                return Err(CHANGED);
            }
            Ok(())
        });
        if let Err(error) = valid {
            self.active = None;
            return Err(error);
        }
        let session = self.active.as_mut().ok_or(CHANGED)?;
        session.touched = Instant::now();
        Ok(session)
    }
}

impl Session {
    fn window(&self, start_ms: u32, end_ms: u32, limit_ms: u32) -> Result<(u64, u64)> {
        if start_ms >= end_ms || end_ms > self.duration_ms || end_ms - start_ms > limit_ms {
            return Err(INVALID);
        }
        let rate = u64::from(self.spec.sample_rate);
        Ok((
            (u64::from(start_ms) * rate).div_ceil(1000),
            (u64::from(end_ms) * rate).div_ceil(1000),
        ))
    }

    fn join_ranges(&self, cut: &audio::Cut) -> Result<Vec<(u64, u64)>> {
        // Share render's exact sample-boundary and full-removal validation.
        let cut = audio::ranges(
            std::slice::from_ref(cut),
            self.frames,
            self.spec.sample_rate,
        )
        .map_err(|_| INVALID)?[0];
        let side = u64::from(self.spec.sample_rate) * 3;
        Ok(vec![
            (cut.0.saturating_sub(side), cut.0),
            (cut.1, self.frames.min(cut.1 + side)),
        ])
    }

    fn samples(
        &self,
        ranges: &[(u64, u64)],
        mut sample: impl FnMut(u64, i16) -> Result<()>,
    ) -> Result<()> {
        let mut reader = hound::WavReader::open(&self.wav).map_err(|_| UNAVAILABLE)?;
        let channels = u64::from(self.spec.channels);
        let mut offset = 0;
        for &(start, end) in ranges {
            reader
                .seek(u32::try_from(start).map_err(|_| INVALID)?)
                .map_err(|_| UNAVAILABLE)?;
            let count = (end - start) * channels;
            let mut read = 0;
            for (index, value) in reader.samples::<i16>().take(count as usize).enumerate() {
                sample(
                    offset + index as u64 / channels,
                    value.map_err(|_| UNAVAILABLE)?,
                )?;
                read += 1;
            }
            if read != count {
                return Err(UNAVAILABLE);
            }
            offset += end - start;
        }
        Ok(())
    }

    fn peaks(&self, ranges: &[(u64, u64)], bins: usize) -> Result<Vec<f32>> {
        let frames: u64 = ranges.iter().map(|(a, b)| b - a).sum();
        if frames == 0 {
            return Err(INVALID);
        }
        let mut peaks = vec![0.0f32; bins];
        self.samples(ranges, |frame, value| {
            let bin = (frame * bins as u64 / frames) as usize;
            peaks[bin] = peaks[bin].max(f32::from(value).abs() / 32768.0);
            Ok(())
        })?;
        Ok(peaks)
    }

    fn audio(&self, ranges: &[(u64, u64)]) -> Result<Vec<u8>> {
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(&mut bytes, self.spec).map_err(|_| UNAVAILABLE)?;
        self.samples(ranges, |_, value| {
            writer.write_sample(value).map_err(|_| UNAVAILABLE)
        })?;
        writer.finalize().map_err(|_| UNAVAILABLE)?;
        Ok(bytes.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, FeedConfig},
        fetch,
        service::{Download, Error},
    };
    use serde_json::{Value, json};
    use std::{
        fs,
        io::Write,
        sync::{Arc, Mutex},
    };
    use url::Url;

    const FEED: &str = r#"<rss version="2.0"><channel><title>Synthetic</title><link>https://fixture.example</link><description>Test only</description><item><guid>fixture</guid><title>Noise</title><enclosure url="https://fixture.example/noise.wav" type="audio/wav" length="1"/></item></channel></rss>"#;

    struct Fake {
        xml: Mutex<String>,
        wav: Vec<u8>,
        mime: &'static str,
    }
    impl Download for Fake {
        fn download(
            &self,
            url: &Url,
            _: Option<&str>,
            limit: u64,
            out: &mut dyn Write,
        ) -> std::result::Result<fetch::Receipt, Error> {
            let (data, mime) = if url.path().ends_with(".xml") {
                (
                    self.xml.lock().unwrap().as_bytes().to_vec(),
                    "application/rss+xml",
                )
            } else {
                (self.wav.clone(), self.mime)
            };
            assert!(data.len() as u64 <= limit);
            out.write_all(&data).unwrap();
            Ok(fetch::Receipt {
                final_url: url.clone(),
                mime: Some(mime.into()),
                bytes: data.len() as u64,
            })
        }
    }

    fn noise(rate: u32, channels: u16, seconds: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let mut seed = 1769u32;
        for _ in 0..rate * seconds * u32::from(channels) {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            writer.write_sample((seed >> 16) as i16).unwrap();
        }
        writer.finalize().unwrap();
        bytes.into_inner()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        engine: Engine,
        fake: Arc<Fake>,
        request: Value,
    }
    fn fixture() -> Fixture {
        fixture_media(noise(8000, 1, 20), "audio/wav")
    }

    fn fixture_media(wav: Vec<u8>, mime: &'static str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(&dir.path().join("config.json")).unwrap();
        let feed = "a".repeat(64);
        config.feeds.push(FeedConfig {
            id: feed.clone(),
            capability: "b".repeat(64),
            url: "https://fixture.example/feed.xml".into(),
            authorization: None,
            public: false,
        });
        let fake = Arc::new(Fake {
            xml: Mutex::new(FEED.into()),
            wav,
            mime,
        });
        let engine = Engine::open(config, fake.clone()).unwrap();
        assert_eq!(engine.refresh().unwrap(), 1);
        let episode = engine.episodes(&feed).unwrap().remove(0);
        let request = json!({"feed": feed, "episode": episode.id, "version": episode.version});
        Fixture {
            _dir: dir,
            engine,
            fake,
            request,
        }
    }
    fn call(review: &mut Review, f: &Fixture, name: &str, body: Value) -> Result<Value> {
        let bytes = review.call(&f.engine, name, &serde_json::to_vec(&body).unwrap())?;
        Ok(serde_json::from_slice(&bytes).unwrap())
    }
    fn open(review: &mut Review, f: &Fixture) -> String {
        call(review, f, "open", f.request.clone()).unwrap()["session"]
            .as_str()
            .unwrap()
            .into()
    }
    fn preview(review: &mut Review, f: &Fixture, session: &str, start: u32, end: u32) -> String {
        call(
            review,
            f,
            "preview",
            json!({"session": session, "start_ms": start, "end_ms": end}),
        )
        .unwrap()["ticket"]
            .as_str()
            .unwrap()
            .into()
    }
    fn join(review: &mut Review, f: &Fixture, session: &str, ticket: &str) -> Vec<u8> {
        review
            .call(
                &f.engine,
                "join",
                &serde_json::to_vec(&json!({"session": session, "ticket": ticket})).unwrap(),
            )
            .unwrap()
    }
    fn samples(bytes: &[u8]) -> Vec<i16> {
        hound::WavReader::new(Cursor::new(bytes))
            .unwrap()
            .samples::<i16>()
            .map(|s| s.unwrap())
            .collect()
    }
    fn corrupt(path: &std::path::Path) {
        let mut changed = fs::read(path).unwrap();
        changed[1000] ^= 127;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions).unwrap();
        }
        fs::write(path, changed).unwrap();
    }

    fn refreshed_request(f: &Fixture) -> Value {
        let episode = f
            .engine
            .episodes(f.request["feed"].as_str().unwrap())
            .unwrap()
            .remove(0);
        json!({"feed": f.request["feed"], "episode": episode.id, "version": episode.version})
    }

    #[test]
    fn realistic_review_join_approve_and_restore_exact_original() {
        let f = fixture();
        let mut review = Review::default();
        let session = open(&mut review, &f);
        let scratch = review
            .active
            .as_ref()
            .unwrap()
            ._scratch
            .path()
            .to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&scratch).unwrap().permissions().mode() & 0o077,
                0
            );
            assert_eq!(
                fs::metadata(&review.active.as_ref().unwrap().wav)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
        let wave = call(
            &mut review,
            &f,
            "wave",
            json!({"session": session, "start_ms": 0, "end_ms": 20000, "bins": 2048}),
        )
        .unwrap();
        assert_eq!(wave["peaks"].as_array().unwrap().len(), 2048);
        assert!(
            wave["peaks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| (0.0..=1.0).contains(&p.as_f64().unwrap()))
        );
        let ticket = preview(&mut review, &f, &session, 7001, 11003);
        let joined = join(&mut review, &f, &session, &ticket);
        let original = samples(&f.fake.wav);
        let mut expected = original[32008..56008].to_vec();
        expected.extend_from_slice(&original[88024..112024]);
        assert_eq!(samples(&joined), expected);
        call(
            &mut review,
            &f,
            "approve",
            json!({"session": session, "ticket": ticket}),
        )
        .unwrap();
        assert!(!scratch.exists());
        let edited = refreshed_request(&f);
        assert_ne!(edited["version"], f.request["version"]);
        let artifact = f.engine.media(edited["version"].as_str().unwrap()).unwrap();
        let mut expected = original[..56008].to_vec();
        expected.extend_from_slice(&original[88024..]);
        assert_eq!(samples(&fs::read(artifact.path).unwrap()), expected);
        assert!(call(&mut review, &f, "restore", f.request.clone()).is_err());
        call(&mut review, &f, "restore", edited).unwrap();
        let restored = refreshed_request(&f);
        assert_ne!(restored["version"], f.request["version"]);
        assert_eq!(
            fs::read(
                f.engine
                    .media(restored["version"].as_str().unwrap())
                    .unwrap()
                    .path
            )
            .unwrap(),
            f.fake.wav
        );
        assert!(call(&mut review, &f, "restore", restored).is_err());
    }

    #[test]
    fn approve_requires_fetched_join_and_ticket_is_single_use() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let t = preview(&mut r, &f, &s, 7000, 11000);
        assert_eq!(
            call(&mut r, &f, "approve", json!({"session": s, "ticket": t})).unwrap_err(),
            REVIEW
        );
        assert!(
            r.call(
                &f.engine,
                "join",
                &serde_json::to_vec(&json!({"session": s, "ticket": t})).unwrap()
            )
            .is_err()
        );
        let t = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &t);
        call(&mut r, &f, "approve", json!({"session": s, "ticket": t})).unwrap();
        assert!(call(&mut r, &f, "approve", json!({"session": s, "ticket": t})).is_err());
    }

    #[test]
    fn changed_or_invalid_cut_invalidates_previous_ticket() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let old = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &old);
        let new = preview(&mut r, &f, &s, 7001, 11000);
        assert!(call(&mut r, &f, "approve", json!({"session": s, "ticket": old})).is_err());
        // A failed approval attempt also consumes the current ticket.
        assert!(
            r.call(
                &f.engine,
                "join",
                &serde_json::to_vec(&json!({"session": s, "ticket": new})).unwrap()
            )
            .is_err()
        );
        let t = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &t);
        assert!(
            call(
                &mut r,
                &f,
                "preview",
                json!({"session": s, "start_ms": 12000, "end_ms": 10000})
            )
            .is_err()
        );
        assert!(call(&mut r, &f, "approve", json!({"session": s, "ticket": t})).is_err());
        assert_eq!(refreshed_request(&f), f.request);
    }

    #[test]
    fn all_windows_and_json_are_bounded() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        for (start, end, bins) in [
            (0, 20001, 20),
            (1000, 1000, 20),
            (2000, 1000, 20),
            (0, 1000, 0),
            (0, 1000, 2049),
        ] {
            assert!(
                call(
                    &mut r,
                    &f,
                    "wave",
                    json!({"session":s,"start_ms":start,"end_ms":end,"bins":bins})
                )
                .is_err()
            );
        }
        for (start, end) in [(0, 12001), (0, 20001), (1000, 1000)] {
            assert!(
                r.call(
                    &f.engine,
                    "audio",
                    &serde_json::to_vec(&json!({"session":s,"start_ms":start,"end_ms":end}))
                        .unwrap()
                )
                .is_err()
            );
        }
        let audio = r
            .call(
                &f.engine,
                "audio",
                &serde_json::to_vec(&json!({"session":s,"start_ms":2001,"end_ms":14001})).unwrap(),
            )
            .unwrap();
        assert_eq!(samples(&audio), samples(&f.fake.wav)[16008..112008]);
        for body in [
            b"[]".as_slice(),
            b"null",
            b"{} {}",
            br#"{"session":"x","unknown":1}"#,
        ] {
            assert!(r.call(&f.engine, "close", body).is_err());
        }
        assert!(r.call(&f.engine, "close", &vec![b' '; 65537]).is_err());
        assert!(
            call(
                &mut r,
                &f,
                "preview",
                json!({"session":s,"start_ms":0,"end_ms":20000})
            )
            .is_err()
        );
        assert!(
            call(
                &mut r,
                &f,
                "wave",
                json!({"session":s,"start_ms":-1,"end_ms":1000,"bins":20})
            )
            .is_err()
        );
        assert!(
            call(
                &mut r,
                &f,
                "wave",
                json!({"session":s,"start_ms":0.5,"end_ms":1000,"bins":20})
            )
            .is_err()
        );
    }

    #[test]
    fn long_wave_window_is_streamed_and_audio_responses_stay_bounded() {
        let f = fixture_media(noise(8000, 1, 310), "audio/wav");
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let wave = call(
            &mut r,
            &f,
            "wave",
            json!({"session":s,"start_ms":5000,"end_ms":305000,"bins":2048}),
        )
        .unwrap();
        assert_eq!(wave["peaks"].as_array().unwrap().len(), 2048);
        assert!(
            call(
                &mut r,
                &f,
                "wave",
                json!({"session":s,"start_ms":0,"end_ms":300001,"bins":2048})
            )
            .is_err()
        );
        assert!(
            call(
                &mut r,
                &f,
                "wave",
                json!({"session":s,"start_ms":0,"end_ms":1000,"bins":u64::MAX})
            )
            .is_err()
        );
        let bytes = r
            .call(
                &f.engine,
                "audio",
                &serde_json::to_vec(&json!({"session":s,"start_ms":290000,"end_ms":302000}))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(bytes.len(), 44 + 8000 * 2 * 12);
        // Peak storage is capped at 2048 floats, independent of the episode length.
        // PCM storage is on disk; only the requested <=12s is returned in memory.
    }

    #[test]
    fn maintenance_reclaims_abandoned_audio_without_another_request() {
        let f = fixture();
        let mut review = Review::default();
        open(&mut review, &f);
        let path = review
            .active
            .as_ref()
            .unwrap()
            ._scratch
            .path()
            .to_path_buf();
        review.expire_idle();
        assert!(path.exists());
        review.active.as_mut().unwrap().touched = Instant::now() - IDLE_LIMIT;
        review.expire_idle();
        assert!(!path.exists());
        assert!(review.active.is_none());
    }

    #[test]
    fn replacement_close_drop_and_idle_expiry_remove_staged_audio() {
        let f = fixture();
        let mut r = Review::default();
        let old = open(&mut r, &f);
        let first = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
        let new = open(&mut r, &f);
        assert!(!first.exists());
        let second = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
        let ticket = preview(&mut r, &f, &new, 7000, 11000);
        assert!(
            call(
                &mut r,
                &f,
                "preview",
                json!({"session":old,"start_ms":2000,"end_ms":3000})
            )
            .is_err()
        );
        join(&mut r, &f, &new, &ticket);
        call(&mut r, &f, "close", json!({"session":old})).unwrap();
        assert!(second.exists());
        call(&mut r, &f, "close", json!({"session":new})).unwrap();
        assert!(!second.exists());
        open(&mut r, &f);
        let third = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
        r.active.as_mut().unwrap().touched = Instant::now() - IDLE_LIMIT;
        assert!(
            call(
                &mut r,
                &f,
                "wave",
                json!({"session":new,"start_ms":0,"end_ms":1000,"bins":20})
            )
            .is_err()
        );
        assert!(!third.exists());
        open(&mut r, &f);
        let fourth = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
        drop(r);
        assert!(!fourth.exists());
    }

    #[test]
    fn changed_refresh_removal_digest_and_expiry_invalidate_session() {
        for change in 0..7 {
            let mut f = fixture();
            let mut r = Review::default();
            let s = open(&mut r, &f);
            let path = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
            let t = preview(&mut r, &f, &s, 7000, 11000);
            join(&mut r, &f, &s, &t);
            match change {
                0 => {
                    *f.fake.xml.lock().unwrap() = FEED.replace("noise.wav", "replaced.wav");
                    assert_eq!(f.engine.refresh().unwrap(), 1);
                }
                1 => {
                    f.engine
                        .forget(f.request["feed"].as_str().unwrap())
                        .unwrap();
                }
                2 => {
                    let mut state = f.engine.state.lock().unwrap();
                    state
                        .versions
                        .get_mut(f.request["version"].as_str().unwrap())
                        .unwrap()
                        .digest = Some("0".repeat(64));
                }
                3 => {
                    let mut state = f.engine.state.lock().unwrap();
                    state
                        .versions
                        .get_mut(f.request["version"].as_str().unwrap())
                        .unwrap()
                        .created = 0;
                }
                4 => {
                    f.engine.config.feeds[0].url = "https://changed.example/feed.xml".into();
                }
                5 => {
                    let artifact = f
                        .engine
                        .media(f.request["version"].as_str().unwrap())
                        .unwrap();
                    fs::remove_file(artifact.path).unwrap();
                }
                _ => {
                    f.engine.config.feeds.clear();
                }
            }
            assert_eq!(
                call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).unwrap_err(),
                CHANGED
            );
            assert!(!path.exists());
            assert!(r.active.is_none());
        }
    }

    #[test]
    fn changed_bytes_cannot_be_approved_even_with_same_cache_metadata() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let t = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &t);
        let artifact = f
            .engine
            .media(f.request["version"].as_str().unwrap())
            .unwrap();
        corrupt(&artifact.path);
        assert!(call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).is_err());
        assert_eq!(refreshed_request(&f), f.request);
        assert!(r.active.is_none());
    }

    #[test]
    fn decode_failure_leaves_no_review_scratch() {
        let f = fixture_media(b"unsupported synthetic bytes".to_vec(), "audio/wav");
        let mut r = Review::default();
        assert!(call(&mut r, &f, "open", f.request.clone()).is_err());
        assert!(r.active.is_none());
        assert!(
            std::fs::read_dir(f.engine.config.data_dir.join(SCRATCH_DIR))
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == ".format")
        );
    }

    #[test]
    fn next_session_reclaims_only_owned_crash_scratch_after_engine_restart() {
        let f = fixture();
        let mut r = Review::default();
        open(&mut r, &f);
        let orphan = r.active.take().unwrap()._scratch.keep();
        let root = f.engine.config.data_dir.join(SCRATCH_DIR);
        let unrelated = root.join("session-not-owned");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("keep"), b"unrelated").unwrap();
        let legacy = f.engine.config.data_dir.join("review-legacy");
        fs::create_dir(&legacy).unwrap();
        fs::write(legacy.join("keep"), b"unrelated").unwrap();
        let Fixture {
            _dir,
            engine,
            fake,
            request,
        } = f;
        let config = engine.config.clone();
        drop(engine);
        let f = Fixture {
            _dir,
            engine: Engine::open(config, fake.clone()).unwrap(),
            fake,
            request,
        };
        open(&mut r, &f);
        assert!(!orphan.exists());
        assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"unrelated");
        assert_eq!(fs::read(legacy.join("keep")).unwrap(), b"unrelated");
        assert_eq!(
            r.active.as_ref().unwrap()._scratch.path().parent(),
            Some(root.as_path())
        );
    }

    #[test]
    fn unmarked_scratch_directory_is_never_cleaned() {
        let f = fixture();
        let root = f.engine.config.data_dir.join(SCRATCH_DIR);
        config::private_dir(&root).unwrap();
        let candidate = root.join(format!("session-{}", "a".repeat(32)));
        config::private_dir(&candidate).unwrap();
        fs::write(candidate.join("keep"), b"unrelated").unwrap();
        let mut r = Review::default();
        assert!(call(&mut r, &f, "open", f.request.clone()).is_err());
        assert_eq!(fs::read(candidate.join("keep")).unwrap(), b"unrelated");
    }

    #[cfg(unix)]
    #[test]
    fn scratch_symlink_is_rejected_without_following_it() {
        use std::os::unix::fs::symlink;
        let f = fixture();
        let mut r = Review::default();
        let id = open(&mut r, &f);
        call(&mut r, &f, "close", json!({"session":id})).unwrap();
        let outside = f.engine.config.data_dir.join("unrelated");
        config::private_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"unrelated").unwrap();
        let root = f.engine.config.data_dir.join(SCRATCH_DIR);
        symlink(&outside, root.join(format!("session-{}", "a".repeat(32)))).unwrap();
        assert!(call(&mut r, &f, "open", f.request.clone()).is_err());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"unrelated");
    }

    #[test]
    fn stale_version_cannot_open_or_restore_and_failed_open_cleans_old_session() {
        let f = fixture();
        let mut r = Review::default();
        open(&mut r, &f);
        let path = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
        let mut request = f.request.clone();
        request["version"] = json!("stale");
        assert!(call(&mut r, &f, "open", request.clone()).is_err());
        assert!(!path.exists());
        assert!(call(&mut r, &f, "restore", request).is_err());
    }

    #[test]
    fn multi_cut_edits_are_restore_only_and_single_cut_is_reported() {
        for count in [1, 2] {
            let f = fixture();
            let mut r = Review::default();
            open(&mut r, &f);
            let session = r.active.take().unwrap();
            let mut cuts = vec![audio::Cut {
                start_ms: 3000,
                end_ms: 4000,
            }];
            if count == 2 {
                cuts.push(audio::Cut {
                    start_ms: 8000,
                    end_ms: 9000,
                });
            }
            f.engine
                .approve(
                    &session.feed,
                    &session.episode,
                    Approval {
                        digest: session.digest,
                        clock: session.clock,
                        cuts,
                    },
                )
                .unwrap();
            let request = refreshed_request(&f);
            let opened = call(&mut r, &f, "open", request.clone()).unwrap();
            assert_eq!(opened["edited"], true);
            assert_eq!(opened["cut"].is_null(), count == 2);
            let p = call(
                &mut r,
                &f,
                "preview",
                json!({"session":opened["session"],"start_ms":4000,"end_ms":5000}),
            );
            assert_eq!(p.is_err(), count == 2);
            let path = r.active.as_ref().unwrap()._scratch.path().to_path_buf();
            call(&mut r, &f, "restore", request).unwrap();
            assert!(!path.exists());
        }
    }

    #[test]
    fn edge_joins_are_shortened_without_silence_or_removed_samples() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let original = samples(&f.fake.wav);
        for (start, end, expected) in [
            (0, 1000, original[8000..32000].to_vec()),
            (19000, 20000, original[128000..152000].to_vec()),
            (
                1000,
                19000,
                [original[..8000].to_vec(), original[152000..].to_vec()].concat(),
            ),
        ] {
            let t = preview(&mut r, &f, &s, start, end);
            assert_eq!(samples(&join(&mut r, &f, &s, &t)), expected);
        }
    }

    #[test]
    fn unchanged_refresh_keeps_ticket_but_external_approval_invalidates_it() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let t = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &t);
        assert_eq!(f.engine.refresh().unwrap(), 1);
        assert_eq!(refreshed_request(&f), f.request);
        let session = r.active.as_ref().unwrap();
        f.engine
            .approve(
                &session.feed,
                &session.episode,
                Approval {
                    digest: session.digest.clone(),
                    clock: session.clock.clone(),
                    cuts: vec![audio::Cut {
                        start_ms: 2000,
                        end_ms: 3000,
                    }],
                },
            )
            .unwrap();
        let scratch = session._scratch.path().to_path_buf();
        assert!(call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).is_err());
        assert!(!scratch.exists());
    }

    #[test]
    fn restore_rejects_changed_original_bytes() {
        let f = fixture();
        let mut r = Review::default();
        let s = open(&mut r, &f);
        let t = preview(&mut r, &f, &s, 7000, 11000);
        join(&mut r, &f, &s, &t);
        call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).unwrap();
        let request = refreshed_request(&f);
        let record = current(
            &f.engine,
            &parse::<Open>(&serde_json::to_vec(&request).unwrap()).unwrap(),
        )
        .unwrap();
        let artifact = f.engine.store.get(&record.original).unwrap().unwrap();
        corrupt(&artifact.path);
        assert!(call(&mut r, &f, "restore", request.clone()).is_err());
        assert_eq!(refreshed_request(&f), request);
    }

    #[test]
    fn mp3_review_uses_decoded_clock_and_rechecks_reencoding_permission() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("noise.wav");
        let mp3 = dir.path().join("noise.mp3");
        fs::write(&wav, noise(44100, 2, 8)).unwrap();
        assert!(
            std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-loglevel", "error", "-i"])
                .arg(wav)
                .args(["-c:a", "libmp3lame", "-b:a", "192k"])
                .arg(&mp3)
                .status()
                .unwrap()
                .success()
        );
        let mut f = fixture_media(fs::read(mp3).unwrap(), "audio/mpeg");
        let mut r = Review::default();
        let s = open(&mut r, &f);
        assert_eq!(r.active.as_ref().unwrap().clock, "ffmpeg-decoded-v1");
        assert!(
            call(
                &mut r,
                &f,
                "preview",
                json!({"session":s,"start_ms":3001,"end_ms":4002})
            )
            .is_err()
        );
        f.engine.config.allow_mp3_reencode = true;
        let t = preview(&mut r, &f, &s, 3001, 4002);
        let joined = join(&mut r, &f, &s, &t);
        let session = r.active.as_ref().unwrap();
        let decoded = samples(&fs::read(&session.wav).unwrap());
        let ranges = session
            .join_ranges(&audio::Cut {
                start_ms: 3001,
                end_ms: 4002,
            })
            .unwrap();
        let expected = ranges
            .iter()
            .flat_map(|(a, b)| decoded[*a as usize * 2..*b as usize * 2].iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(samples(&joined), expected);
        f.engine.config.allow_mp3_reencode = false;
        assert!(call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).is_err());
        assert_eq!(refreshed_request(&f), f.request);
        // Reopening and reviewing permits publication only after a fresh join fetch.
        f.engine.config.allow_mp3_reencode = true;
        let s = open(&mut r, &f);
        let t = preview(&mut r, &f, &s, 3001, 4002);
        join(&mut r, &f, &s, &t);
        call(&mut r, &f, "approve", json!({"session":s,"ticket":t})).unwrap();
        assert_ne!(refreshed_request(&f), f.request);
    }

    #[test]
    fn noninteger_sample_boundaries_match_render_in_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("decoded.wav");
        let original = noise(44100, 2, 8);
        fs::write(&wav, &original).unwrap();
        let reader = hound::WavReader::open(&wav).unwrap();
        let session = Session {
            id: String::new(),
            feed: String::new(),
            episode: String::new(),
            version: String::new(),
            digest: String::new(),
            clock: "ffmpeg-decoded-v1".into(),
            spec: reader.spec(),
            frames: u64::from(reader.duration()),
            duration_ms: 8000,
            editable: true,
            ticket: None,
            touched: Instant::now(),
            wav,
            _scratch: dir,
        };
        let ranges = session
            .join_ranges(&audio::Cut {
                start_ms: 3001,
                end_ms: 4002,
            })
            .unwrap();
        assert_eq!(ranges, vec![(45, 132345), (176489, 308789)]);
        let original = samples(&original);
        let expected = [&original[90..264690], &original[352978..617578]].concat();
        assert_eq!(samples(&session.audio(&ranges).unwrap()), expected);
        let render_ranges = vec![(0, 132345), (176489, 352800)];
        assert_eq!(session.window(1, 2, 12000).unwrap(), (45, 89));
        assert_eq!(session.peaks(&render_ranges, 512).unwrap().len(), 512);
        // No full-file allocation: waveform/audio callers impose their limits before streaming.
        assert!(session.window(0, 301000, 300000).is_err());
    }
}
