use soundskip_proxy::{
    config, fetch,
    service::{self, Approval, Download, Engine},
};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

const FEED: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>synthetic</title><link>https://publisher.example</link><description>fixture only</description><item><guid>synthetic-episode</guid><title>test</title><enclosure url="https://media.example/original.wav" type="audio/wav" length="1"/></item></channel></rss>"#;

struct Fake {
    media: Mutex<Vec<u8>>,
    mime: Mutex<String>,
    xml: Mutex<String>,
    calls: Mutex<Vec<(String, Option<String>)>>,
    fail_hosts: Mutex<Vec<String>>,
}

impl Download for Fake {
    fn download(
        &self,
        url: &Url,
        authorization: Option<&str>,
        limit: u64,
        output: &mut dyn Write,
    ) -> Result<fetch::Receipt, service::Error> {
        self.calls.lock().unwrap().push((
            url.host_str().unwrap().into(),
            authorization.map(str::to_string),
        ));
        if self
            .fail_hosts
            .lock()
            .unwrap()
            .iter()
            .any(|host| Some(host.as_str()) == url.host_str())
        {
            return Err(service::Error::Source);
        }
        let (bytes, mime) = if url.path().ends_with(".xml") {
            (
                self.xml.lock().unwrap().as_bytes().to_vec(),
                "application/rss+xml".to_string(),
            )
        } else {
            (
                self.media.lock().unwrap().clone(),
                self.mime.lock().unwrap().clone(),
            )
        };
        if bytes.len() as u64 > limit {
            return Err(service::Error::Source);
        }
        output.write_all(&bytes).unwrap();
        Ok(fetch::Receipt {
            final_url: url.clone(),
            mime: Some(mime),
            bytes: bytes.len() as u64,
        })
    }
}

fn wav() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels: 1,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..32000 {
            writer.write_sample((i % 2000) as i16 - 1000).unwrap();
        }
        writer.finalize().unwrap();
    }
    bytes.into_inner()
}

struct Fixture {
    _dir: tempfile::TempDir,
    engine: Arc<Engine>,
    fake: Arc<Fake>,
    feed: String,
    capability: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config::Config::new(&dir.path().join("config.json")).unwrap();
    let feed = "a".repeat(64);
    let capability = "b".repeat(64);
    cfg.feeds.push(config::FeedConfig {
        id: feed.clone(),
        capability: capability.clone(),
        url: "https://publisher.example/feed.xml".into(),
        authorization: Some("Bearer private-fixture".into()),
        public: false,
    });
    let fake = Arc::new(Fake {
        media: Mutex::new(wav()),
        mime: Mutex::new("audio/wav".into()),
        xml: Mutex::new(FEED.into()),
        calls: Mutex::new(Vec::new()),
        fail_hosts: Mutex::new(Vec::new()),
    });
    let engine = Arc::new(Engine::open(cfg, fake.clone()).unwrap());
    Fixture {
        _dir: dir,
        engine,
        fake,
        feed,
        capability,
    }
}

fn original(f: &Fixture) -> (String, String, String) {
    assert_eq!(f.engine.refresh().unwrap(), 1);
    let episode = f.engine.episodes(&f.feed).unwrap().remove(0);
    let artifact = f.engine.media(&episode.version).unwrap();
    (episode.id, episode.version, artifact.digest.clone())
}

#[test]
fn private_original_is_default_and_credentials_stay_at_feed_origin() {
    let f = fixture();
    let (episode, version, _) = original(&f);
    let artifact = f.engine.media(&version).unwrap();
    assert_eq!(fs::read(&artifact.path).unwrap(), wav());
    assert!(f.engine.candidates(&f.feed, &episode).is_err());
    assert!(!f.engine.episodes(&f.feed).unwrap()[0].edited);
    let calls = f.fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1.as_deref(), Some("Bearer private-fixture"));
    assert_eq!(calls[1].1, None);
}

fn restart(f: Fixture, cfg: config::Config) -> Fixture {
    let Fixture {
        _dir,
        engine,
        fake,
        feed,
        capability,
    } = f;
    drop(engine);
    let engine = Arc::new(Engine::open(cfg, fake.clone()).unwrap());
    Fixture {
        _dir,
        engine,
        fake,
        feed,
        capability,
    }
}

fn pending(f: &Fixture, same_origin: bool) -> String {
    if same_origin {
        *f.fake.xml.lock().unwrap() = FEED.replace("media.example", "publisher.example");
    }
    assert_eq!(f.engine.refresh().unwrap(), 1);
    f.engine.episodes(&f.feed).unwrap().remove(0).version
}

#[test]
fn pending_download_uses_current_authorization_before_or_after_refresh() {
    for authorization in [None, Some("Bearer rotated-fixture".to_string())] {
        for refresh in [None, Some(true), Some(false)] {
            let f = fixture();
            let version = pending(&f, true);
            let mut cfg = f.engine.config.clone();
            cfg.feeds[0].authorization = authorization.clone();
            let f = restart(f, cfg);
            if let Some(success) = refresh {
                if !success {
                    *f.fake.xml.lock().unwrap() = "invalid XML".into();
                }
                assert_eq!(f.engine.refresh().unwrap(), usize::from(success));
            }
            assert_eq!(f.engine.episodes(&f.feed).unwrap()[0].version, version);
            let artifact = f.engine.media(&version).unwrap();
            assert_eq!(fs::read(artifact.path).unwrap(), wav());
            assert_eq!(
                f.fake.calls.lock().unwrap().last().unwrap().1,
                authorization
            );
        }
    }
}

#[test]
fn pending_download_scopes_current_auth_to_current_registered_origin() {
    for source in [
        "https://new-publisher.example/feed.xml",
        "https://publisher.example:8443/feed.xml",
    ] {
        let f = fixture();
        let version = pending(&f, true);
        let mut cfg = f.engine.config.clone();
        cfg.feeds[0].url = source.into();
        cfg.feeds[0].authorization = Some("Bearer rotated-fixture".into());
        let f = restart(f, cfg);
        assert_eq!(f.engine.refresh().unwrap(), 1);
        let current = f.engine.episodes(&f.feed).unwrap().remove(0);
        assert_ne!(current.version, version);
        assert!(matches!(
            f.engine.media(&version),
            Err(service::Error::Missing)
        ));
        f.engine.media(&current.version).unwrap();
        let calls = f.fake.calls.lock().unwrap();
        assert_eq!(
            calls[calls.len() - 2].1.as_deref(),
            Some("Bearer rotated-fixture")
        );
        assert_eq!(calls.last().unwrap().1, None);
    }
}

#[test]
fn pending_download_can_use_auth_when_new_subscription_origin_matches() {
    let f = fixture();
    let version = pending(&f, false);
    let mut cfg = f.engine.config.clone();
    cfg.feeds[0].url = "https://media.example/feed.xml".into();
    cfg.feeds[0].authorization = Some("Bearer rotated-fixture".into());
    let f = restart(f, cfg);
    assert_eq!(f.engine.refresh().unwrap(), 1);
    let current = f.engine.episodes(&f.feed).unwrap().remove(0);
    assert_ne!(current.version, version);
    assert!(matches!(
        f.engine.media(&version),
        Err(service::Error::Missing)
    ));
    f.engine.media(&current.version).unwrap();
    assert_eq!(
        f.fake.calls.lock().unwrap().last().unwrap().1.as_deref(),
        Some("Bearer rotated-fixture")
    );
}

#[test]
fn changed_subscription_cannot_fetch_pending_media_without_successful_refresh() {
    for refresh in [false, true] {
        let f = fixture();
        let version = pending(&f, true);
        let mut cfg = f.engine.config.clone();
        cfg.feeds[0].url = "https://new-publisher.example/feed.xml".into();
        cfg.feeds[0].authorization = Some("Bearer rotated-fixture".into());
        let f = restart(f, cfg);
        if refresh {
            f.fake
                .fail_hosts
                .lock()
                .unwrap()
                .push("new-publisher.example".into());
            assert_eq!(f.engine.refresh().unwrap(), 0);
        }
        let before = f.fake.calls.lock().unwrap().len();
        assert!(matches!(
            f.engine.media(&version),
            Err(service::Error::Missing)
        ));
        assert_eq!(f.fake.calls.lock().unwrap().len(), before);
    }
}

#[test]
fn removed_or_replaced_pending_media_is_never_downloaded() {
    for replacement in [false, true] {
        let f = fixture();
        let version = pending(&f, true);
        *f.fake.xml.lock().unwrap() = if replacement {
            FEED.replace("media.example", "publisher.example")
                .replace("original.wav", "replacement.wav")
        } else {
            format!(
                "{}{}",
                FEED.split_once("<item>").unwrap().0,
                FEED.split_once("</item>").unwrap().1
            )
        };
        assert_eq!(f.engine.refresh().unwrap(), 1);
        let before = f.fake.calls.lock().unwrap().len();
        assert!(matches!(
            f.engine.media(&version),
            Err(service::Error::Missing)
        ));
        assert_eq!(f.fake.calls.lock().unwrap().len(), before);
        if replacement {
            let current = f.engine.episodes(&f.feed).unwrap().remove(0);
            assert_ne!(current.version, version);
            f.engine.media(&current.version).unwrap();
            assert_eq!(
                f.fake.calls.lock().unwrap().last().unwrap().1.as_deref(),
                Some("Bearer private-fixture")
            );
        }
    }
}

#[test]
fn subscription_removal_revokes_pending_and_bound_media() {
    for bound in [false, true] {
        let f = fixture();
        let version = pending(&f, true);
        if bound {
            f.engine.media(&version).unwrap();
        }
        let mut cfg = f.engine.config.clone();
        cfg.feeds.clear();
        let f = restart(f, cfg);
        let before = f.fake.calls.lock().unwrap().len();
        assert!(matches!(
            f.engine.media(&version),
            Err(service::Error::Missing)
        ));
        assert_eq!(f.fake.calls.lock().unwrap().len(), before);
    }
}

#[test]
fn credential_and_origin_changes_preserve_bound_bytes_after_failed_refresh() {
    let f = fixture();
    let version = pending(&f, true);
    let digest = f.engine.media(&version).unwrap().digest.clone();
    let mut cfg = f.engine.config.clone();
    cfg.feeds[0].url = "https://new-publisher.example/feed.xml".into();
    cfg.feeds[0].authorization = None;
    let f = restart(f, cfg);
    *f.fake.xml.lock().unwrap() = "invalid XML".into();
    *f.fake.media.lock().unwrap() = b"replacement must not be fetched".to_vec();
    assert_eq!(f.engine.refresh().unwrap(), 0);
    let before = f.fake.calls.lock().unwrap().len();
    let retained = f.engine.media(&version).unwrap();
    assert_eq!(retained.digest, digest);
    assert_eq!(fs::read(retained.path).unwrap(), wav());
    assert_eq!(f.fake.calls.lock().unwrap().len(), before);
}

#[test]
fn state_never_retains_episode_authorization_and_scrubs_legacy_copies() {
    let f = fixture();
    let version = pending(&f, true);
    let path = f.engine.config.data_dir.join("state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(state["versions"][&version].get("authorization").is_none());
    state["versions"][&version]["authorization"] = "Bearer obsolete-fixture".into();
    state["feeds"][&f.feed]
        .as_object_mut()
        .unwrap()
        .remove("source_url");
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut cfg = f.engine.config.clone();
    cfg.feeds[0].authorization = Some("Bearer rotated-fixture".into());
    let f = restart(f, cfg);
    let saved = fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("authorization"));
    assert!(!saved.contains("obsolete-fixture"));
    *f.fake.xml.lock().unwrap() = "invalid XML".into();
    assert_eq!(f.engine.refresh().unwrap(), 0);
    let before = f.fake.calls.lock().unwrap().len();
    assert!(matches!(
        f.engine.media(&version),
        Err(service::Error::Missing)
    ));
    assert_eq!(f.fake.calls.lock().unwrap().len(), before);
    *f.fake.xml.lock().unwrap() = FEED.replace("media.example", "publisher.example");
    assert_eq!(f.engine.refresh().unwrap(), 1);
    assert_eq!(f.engine.episodes(&f.feed).unwrap()[0].version, version);
    f.engine.media(&version).unwrap();
    assert_eq!(
        f.fake.calls.lock().unwrap().last().unwrap().1.as_deref(),
        Some("Bearer rotated-fixture")
    );
}

#[test]
fn all_enclosures_are_private_proxy_versions_before_on_demand_download() {
    let f = fixture();
    assert_eq!(f.engine.refresh().unwrap(), 1);
    let rewritten = String::from_utf8(f.engine.rewritten_feed(&f.feed).unwrap()).unwrap();
    assert!(rewritten.contains(&format!("/media/{}/{}/", f.capability, f.feed)));
    assert!(!rewritten.contains("https://media.example/original.wav"));
    assert!(rewritten.contains("<guid>synthetic-episode</guid>"));
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
}

#[test]
fn explicit_approval_removes_only_authorized_samples_and_keeps_old_versions() {
    let f = fixture();
    let (episode, old_version, digest) = original(&f);
    let approval = Approval {
        digest,
        clock: "decoded-pcm-v1".into(),
        cuts: vec![soundskip_proxy::audio::Cut {
            start_ms: 1000,
            end_ms: 2000,
        }],
    };
    let before_feed = f.engine.rewritten_feed(&f.feed).unwrap();
    let preview = f._dir.path().join("joined-preview.wav");
    f.engine
        .preview_edit(&f.feed, &episode, approval.clone(), &preview)
        .unwrap();
    assert_eq!(f.engine.rewritten_feed(&f.feed).unwrap(), before_feed);
    assert_eq!(f.engine.episodes(&f.feed).unwrap()[0].version, old_version);
    f.engine.approve(&f.feed, &episode, approval).unwrap();
    let selected = f.engine.episodes(&f.feed).unwrap().remove(0);
    assert!(selected.edited);
    assert_ne!(old_version, selected.version);
    let edited = f.engine.media(&selected.version).unwrap();
    assert_eq!(fs::read(&preview).unwrap(), fs::read(&edited.path).unwrap());
    let mut read = hound::WavReader::open(&edited.path).unwrap();
    let actual: Vec<i16> = read.samples::<i16>().map(Result::unwrap).collect();
    let all = wav();
    let mut input = hound::WavReader::new(std::io::Cursor::new(all.clone())).unwrap();
    let original: Vec<i16> = input.samples::<i16>().map(Result::unwrap).collect();
    let expected: Vec<i16> = original[..8000]
        .iter()
        .chain(&original[16000..])
        .copied()
        .collect();
    assert_eq!(
        actual, expected,
        "8000 approved samples removed; zero editorial samples lost"
    );
    assert_eq!(
        fs::read(&f.engine.media(&old_version).unwrap().path).unwrap(),
        all
    );
    assert_eq!(f.engine.refresh().unwrap(), 1);
    assert_eq!(
        f.engine.episodes(&f.feed).unwrap()[0].version,
        selected.version
    );
    f.engine.restore(&f.feed, &episode).unwrap();
    let restored = f.engine.episodes(&f.feed).unwrap().remove(0);
    assert!(!restored.edited);
    assert_eq!(
        fs::read(&f.engine.media(&restored.version).unwrap().path).unwrap(),
        wav()
    );
    assert_eq!(
        fs::read(&f.engine.media(&selected.version).unwrap().path).unwrap(),
        fs::read(&edited.path).unwrap()
    );
}

#[test]
fn real_mp3_decoded_preview_clock_opt_in_and_explicit_edit() {
    let f = fixture();
    let input = f._dir.path().join("synthetic.wav");
    fs::write(&input, wav()).unwrap();
    let encoded = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(&input)
        .args([
            "-map_metadata",
            "-1",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "64k",
            "-threads",
            "1",
            "-f",
            "mp3",
            "pipe:1",
        ])
        .output()
        .expect("FFmpeg is required for service MP3 tests");
    assert!(encoded.status.success());
    *f.fake.media.lock().unwrap() = encoded.stdout.clone();
    *f.fake.mime.lock().unwrap() = "audio/mpeg".into();
    *f.fake.xml.lock().unwrap() = FEED
        .replace("original.wav", "original.mp3")
        .replace("audio/wav", "audio/mpeg");
    let (episode, old_version, digest) = original(&f);
    let preview = f._dir.path().join("decoded-mp3.wav");
    let metadata = f.engine.preview(&f.feed, &episode, &preview).unwrap();
    assert_eq!(metadata.clock, "ffmpeg-decoded-v1");
    assert_eq!(metadata.digest, digest);
    assert_eq!(
        hound::WavReader::open(&preview).unwrap().spec().sample_rate,
        8000
    );
    let approval = Approval {
        digest,
        clock: "ffmpeg-decoded-v1".into(),
        cuts: vec![soundskip_proxy::audio::Cut {
            start_ms: 1000,
            end_ms: 2000,
        }],
    };
    assert!(
        f.engine
            .approve(&f.feed, &episode, approval.clone())
            .is_err()
    );
    let mut cfg = f.engine.config.clone();
    cfg.allow_mp3_reencode = true;
    let fake = f.fake.clone();
    drop(f.engine);
    let engine = Engine::open(cfg, fake).unwrap();
    let joined = f._dir.path().join("joined.mp3");
    engine
        .preview_edit(&f.feed, &episode, approval.clone(), &joined)
        .unwrap();
    assert_eq!(engine.episodes(&f.feed).unwrap()[0].version, old_version);
    engine.approve(&f.feed, &episode, approval).unwrap();
    let selected = engine.episodes(&f.feed).unwrap().remove(0);
    assert!(selected.edited);
    assert_ne!(selected.version, old_version);
    assert_eq!(
        fs::read(&engine.media(&old_version).unwrap().path).unwrap(),
        encoded.stdout
    );
    let artifact = engine.media(&selected.version).unwrap();
    assert_eq!(artifact.mime, "audio/mpeg");
    assert!(artifact.bytes > 0);
}

#[test]
fn wrong_digest_or_clock_and_invalid_cuts_never_change_playback() {
    let f = fixture();
    let (episode, version, digest) = original(&f);
    for approval in [
        Approval {
            digest: "0".repeat(64),
            clock: "decoded-pcm-v1".into(),
            cuts: vec![soundskip_proxy::audio::Cut {
                start_ms: 0,
                end_ms: 1000,
            }],
        },
        Approval {
            digest: digest.clone(),
            clock: "encoded-mp3".into(),
            cuts: vec![soundskip_proxy::audio::Cut {
                start_ms: 0,
                end_ms: 1000,
            }],
        },
        Approval {
            digest,
            clock: "decoded-pcm-v1".into(),
            cuts: vec![soundskip_proxy::audio::Cut {
                start_ms: 2000,
                end_ms: 1000,
            }],
        },
    ] {
        assert!(f.engine.approve(&f.feed, &episode, approval).is_err());
    }
    assert_eq!(f.engine.episodes(&f.feed).unwrap()[0].version, version);
    assert_eq!(
        fs::read(&f.engine.media(&version).unwrap().path).unwrap(),
        wav()
    );
}

#[test]
fn changing_upstream_bytes_never_changes_a_published_version() {
    let f = fixture();
    let (_, version, digest) = original(&f);
    *f.fake.media.lock().unwrap() = vec![1, 2, 3];
    assert_eq!(f.engine.refresh().unwrap(), 1);
    assert_eq!(f.engine.media(&version).unwrap().digest, digest);
    assert_eq!(f.engine.episodes(&f.feed).unwrap()[0].version, version);
}

#[test]
fn approved_selection_survives_restart_and_unchanged_refresh() {
    let f = fixture();
    let (episode, old_version, digest) = original(&f);
    f.engine
        .approve(
            &f.feed,
            &episode,
            Approval {
                digest,
                clock: "decoded-pcm-v1".into(),
                cuts: vec![soundskip_proxy::audio::Cut {
                    start_ms: 1000,
                    end_ms: 2000,
                }],
            },
        )
        .unwrap();
    let selected = f.engine.episodes(&f.feed).unwrap().remove(0);
    let edited = fs::read(&f.engine.media(&selected.version).unwrap().path).unwrap();
    let cfg = f.engine.config.clone();
    let fake = f.fake.clone();
    drop(f.engine);
    let reopened = Engine::open(cfg, fake).unwrap();
    assert_eq!(reopened.refresh().unwrap(), 1);
    assert_eq!(
        reopened.episodes(&f.feed).unwrap()[0].version,
        selected.version
    );
    assert_eq!(
        fs::read(&reopened.media(&selected.version).unwrap().path).unwrap(),
        edited
    );
    assert_eq!(
        fs::read(&reopened.media(&old_version).unwrap().path).unwrap(),
        wav()
    );
}

#[test]
fn changed_source_never_inherits_approved_cuts() {
    let f = fixture();
    let (episode, _, digest) = original(&f);
    f.engine
        .approve(
            &f.feed,
            &episode,
            Approval {
                digest: digest.clone(),
                clock: "decoded-pcm-v1".into(),
                cuts: vec![soundskip_proxy::audio::Cut {
                    start_ms: 1000,
                    end_ms: 2000,
                }],
            },
        )
        .unwrap();
    let edited_version = f.engine.episodes(&f.feed).unwrap()[0].version.clone();
    *f.fake.xml.lock().unwrap() = FEED.replace("original.wav", "replacement.wav");
    let mut replacement = wav();
    let last = replacement.len() - 1;
    replacement[last] ^= 1;
    *f.fake.media.lock().unwrap() = replacement.clone();
    assert_eq!(f.engine.refresh().unwrap(), 1);
    let selected = f.engine.episodes(&f.feed).unwrap().remove(0);
    assert!(!selected.edited);
    assert_ne!(selected.version, edited_version);
    let artifact = f.engine.media(&selected.version).unwrap();
    assert_ne!(artifact.digest, digest);
    assert_eq!(fs::read(&artifact.path).unwrap(), replacement);
    assert_ne!(
        fs::read(&f.engine.media(&edited_version).unwrap().path).unwrap(),
        replacement
    );
}

#[test]
fn refreshing_one_feed_keeps_failed_other_snapshot_references() {
    let f = fixture();
    let mut cfg = f.engine.config.clone();
    let second = "d".repeat(64);
    cfg.feeds.push(config::FeedConfig {
        id: second.clone(),
        capability: "e".repeat(64),
        url: "https://secondpublisher.example/feed.xml".into(),
        authorization: None,
        public: false,
    });
    let fake = f.fake.clone();
    drop(f.engine);
    let engine = Engine::open(cfg.clone(), fake.clone()).unwrap();
    assert_eq!(engine.refresh().unwrap(), 2);
    let second_version = engine.episodes(&second).unwrap()[0].version.clone();
    drop(engine);
    let state_path = cfg.data_dir.join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    for record in state["versions"].as_object_mut().unwrap().values_mut() {
        record["created"] = 0.into();
    }
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    fake.fail_hosts
        .lock()
        .unwrap()
        .push("secondpublisher.example".into());
    let reopened = Engine::open(cfg, fake).unwrap();
    assert_eq!(reopened.refresh().unwrap(), 1);
    let retained = String::from_utf8(reopened.rewritten_feed(&second).unwrap()).unwrap();
    assert!(retained.contains(&second_version));
}

#[test]
fn malformed_refresh_retains_previous_safe_snapshot() {
    let f = fixture();
    original(&f);
    let before = f.engine.rewritten_feed(&f.feed).unwrap();
    *f.fake.xml.lock().unwrap() = "<rss>broken".into();
    assert_eq!(f.engine.refresh().unwrap(), 0);
    assert_eq!(f.engine.rewritten_feed(&f.feed).unwrap(), before);
}

fn raw(engine: Arc<Engine>, request: &[u8]) -> Vec<u8> {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let (stream, _) = server.accept().unwrap();
        service::serve_connection(&engine, stream);
    });
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = stream.write_all(request);
    let mut bytes = Vec::new();
    let _ = stream.read_to_end(&mut bytes);
    worker.join().unwrap();
    bytes
}

fn http(engine: Arc<Engine>, method: &str, target: &str, headers: &str) -> (u16, String, Vec<u8>) {
    let bytes = raw(engine, format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nConnection: close\r\n{headers}\r\n").as_bytes());
    let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let headers = String::from_utf8(bytes[..split].to_vec()).unwrap();
    let code = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, headers, bytes[split + 4..].to_vec())
}

#[test]
fn delivery_capabilities_ranges_head_and_validators() {
    let f = fixture();
    let (_, version, digest) = original(&f);
    let route = format!("/media/{}/{}/{}", f.capability, f.feed, version);
    let (code, full_headers, body) = http(f.engine.clone(), "GET", &route, "");
    assert_eq!(code, 200);
    assert_eq!(body, wav());
    assert!(
        full_headers
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", wav().len()))
    );
    assert!(
        !full_headers
            .to_ascii_lowercase()
            .contains("transfer-encoding")
    );
    let (code, head_headers, body) = http(f.engine.clone(), "HEAD", &route, "");
    assert_eq!(code, 200);
    assert!(body.is_empty());
    assert!(
        head_headers
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", wav().len()))
    );
    let (code, headers, body) = http(f.engine.clone(), "GET", &route, "Range: bytes=4-11\r\n");
    assert_eq!(code, 206);
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-range: bytes 4-11/")
    );
    assert_eq!(body, wav()[4..12]);
    let (code, head, body) = http(f.engine.clone(), "HEAD", &route, "Range: bytes=4-11\r\n");
    assert_eq!(code, 206);
    assert!(body.is_empty());
    assert!(head.to_ascii_lowercase().contains("content-length: 8"));
    let (code, _, body) = http(
        f.engine.clone(),
        "GET",
        &route,
        &format!("If-None-Match: \"{digest}\"\r\n"),
    );
    assert_eq!(code, 304);
    assert!(body.is_empty());
    assert_eq!(
        http(f.engine.clone(), "GET", &route, "Range: bytes=999999-\r\n").0,
        416
    );
    assert_eq!(
        http(
            f.engine.clone(),
            "GET",
            &route,
            "Range: bytes=0-1\r\nIf-Range: \"wrong\"\r\n"
        )
        .0,
        200
    );
    let denied = route.replace(&f.capability, &"c".repeat(64));
    assert_eq!(http(f.engine.clone(), "GET", &denied, "").0, 404);
    assert_eq!(
        http(
            f.engine.clone(),
            "GET",
            &route,
            "Origin: http://attacker.invalid\r\n"
        )
        .0,
        403
    );
    assert_eq!(
        http(f.engine.clone(), "POST", &route, "Content-Length: 0\r\n").0,
        405
    );
    assert_eq!(
        http(f.engine.clone(), "GET", "/?url=https://example.invalid", "").0,
        404
    );
}

#[test]
fn preview_is_exact_new_file_and_service_state_survives_restart() {
    let f = fixture();
    let (episode, version, digest) = original(&f);
    let output = f._dir.path().join("preview.wav");
    assert_eq!(
        f.engine.preview(&f.feed, &episode, &output).unwrap().digest,
        digest
    );
    assert_eq!(fs::read(&output).unwrap(), wav());
    assert!(f.engine.preview(&f.feed, &episode, &output).is_err());
    let cfg = f.engine.config.clone();
    let fake = f.fake.clone();
    drop(f.engine);
    let reopened = Engine::open(cfg, fake).unwrap();
    assert_eq!(reopened.episodes(&f.feed).unwrap()[0].version, version);
    assert_eq!(reopened.media(&version).unwrap().digest, digest);
}

#[test]
fn missing_bound_bytes_expire_without_refetch() {
    let f = fixture();
    let (_, version, _) = original(&f);
    let artifact = f.engine.media(&version).unwrap();
    let path = artifact.path.clone();
    drop(artifact);
    fs::remove_file(path).unwrap();
    assert!(f.engine.media(&version).is_err());
    assert_eq!(f.fake.calls.lock().unwrap().len(), 2);
    let route = format!("/media/{}/{}/{}", f.capability, f.feed, version);
    assert_eq!(http(f.engine.clone(), "GET", &route, "").0, 410);
    assert_eq!(f.fake.calls.lock().unwrap().len(), 2);
}

#[test]
fn unknown_upstream_mime_is_download_only_not_active_web_content() {
    let f = fixture();
    *f.fake.mime.lock().unwrap() = "text/html".into();
    *f.fake.media.lock().unwrap() = b"synthetic invalid audio payload".to_vec();
    let (_, version, _) = original(&f);
    let route = format!("/media/{}/{}/{}", f.capability, f.feed, version);
    let (code, headers, body) = http(f.engine.clone(), "GET", &route, "");
    assert_eq!(code, 200);
    let headers = headers.to_ascii_lowercase();
    assert!(headers.contains("content-type: application/octet-stream"));
    assert!(headers.contains("content-disposition: attachment"));
    assert!(headers.contains("content-security-policy: default-src 'none'"));
    assert_eq!(body, b"synthetic invalid audio payload");
    let feed = String::from_utf8(f.engine.rewritten_feed(&f.feed).unwrap()).unwrap();
    assert!(feed.contains("application/octet-stream"));
}

#[test]
fn strict_http_rejects_host_rebinding_and_ambiguous_or_oversized_headers() {
    let f = fixture();
    let wrong_host = raw(
        f.engine.clone(),
        b"GET /healthz HTTP/1.1\r\nHost: attacker.invalid\r\n\r\n",
    );
    assert!(wrong_host.starts_with(b"HTTP/1.1 403"));
    let duplicate = raw(
        f.engine.clone(),
        b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nHost: attacker.invalid\r\n\r\n",
    );
    assert!(duplicate.is_empty());
    let body = raw(
        f.engine.clone(),
        b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nContent-Length: 1\r\n\r\nx",
    );
    assert!(body.is_empty());
    let transfer = raw(f.engine.clone(), b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
    assert!(transfer.is_empty());
    let giant = format!(
        "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nX-Large: {}\r\n\r\n",
        "a".repeat(17000)
    );
    assert!(raw(f.engine.clone(), giant.as_bytes()).is_empty());
}

#[test]
fn cli_private_source_crud_rotates_and_revokes_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private/config.json");
    let bin = env!("CARGO_BIN_EXE_soundskip-proxy");
    assert!(
        std::process::Command::new(bin)
            .args(["init", "--config"])
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    let source = path.parent().unwrap().join("source.json");
    fs::write(&source, br#"{"url":"https://publisher.example/private.xml?secret=fixture","authorization":"Bearer fixture-secret","public":false}"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        let denied = std::process::Command::new(bin)
            .args(["feed", "add", "--config"])
            .arg(&path)
            .arg("--source-file")
            .arg(&source)
            .output()
            .unwrap();
        assert!(!denied.status.success());
        assert!(!String::from_utf8_lossy(&denied.stderr).contains("fixture-secret"));
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let added = std::process::Command::new(bin)
        .args(["feed", "add", "--config"])
        .arg(&path)
        .arg("--source-file")
        .arg(&source)
        .output()
        .unwrap();
    assert!(added.status.success());
    let initial = config::load(&path).unwrap();
    let feed = &initial.feeds[0];
    assert!(!feed.public);
    assert!(!String::from_utf8_lossy(&added.stdout).contains("fixture-secret"));
    let rotated = std::process::Command::new(bin)
        .args(["feed", "rotate", "--config"])
        .arg(&path)
        .arg("--feed")
        .arg(&feed.id)
        .output()
        .unwrap();
    assert!(rotated.status.success());
    let updated = config::load(&path).unwrap();
    assert_ne!(feed.capability, updated.feeds[0].capability);
    let listed = std::process::Command::new(bin)
        .args(["feed", "list", "--config"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(listed.status.success());
    let listed = String::from_utf8(listed.stdout).unwrap();
    assert!(listed.contains(&updated.feeds[0].capability));
    assert!(!listed.contains(&feed.capability));
    assert!(!listed.contains("publisher.example"));
    let removed = std::process::Command::new(bin)
        .args(["feed", "remove", "--config"])
        .arg(&path)
        .arg("--feed")
        .arg(&feed.id)
        .output()
        .unwrap();
    assert!(removed.status.success());
    assert!(config::load(&path).unwrap().feeds.is_empty());
}

#[test]
fn cli_initializes_private_config_without_overwrite_or_url_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let path: PathBuf = dir.path().join("private/config.json");
    let bin = env!("CARGO_BIN_EXE_soundskip-proxy");
    assert!(
        std::process::Command::new(bin)
            .args(["init", "--config"])
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !std::process::Command::new(bin)
            .args(["init", "--config"])
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = std::process::Command::new(bin)
        .args(["status", "--config"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("cached_bytes")
    );
}
