use super::*;
use crate::{
    fetch,
    service::{Download, Error},
};
use std::{
    fs,
    io::Write,
    sync::{Arc, Mutex},
};

const XML: &str = r#"<rss version="2.0" xmlns:i="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>Synthetic &amp; local</title><i:image href="/cover.png"/><image><url>/fallback.png</url></image><item><title>Trailer without media</title></item><item><guid>one</guid><title>Test &lt;episode&gt;</title><pubDate>Mon, 01 Jan 2024 00:00:00 GMT</pubDate><i:duration>12:34</i:duration><enclosure url="https://publisher.example/audio.wav" type="audio/wav"/></item></channel></rss>"#;

struct Fake {
    xml: Mutex<String>,
    calls: Mutex<Vec<(Url, Option<String>)>>,
    fail: Mutex<bool>,
    redirect: Mutex<Option<Url>>,
    before_receipt: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Download for Fake {
    fn download(
        &self,
        url: &Url,
        authorization: Option<&str>,
        limit: u64,
        output: &mut dyn Write,
    ) -> Result<fetch::Receipt, Error> {
        self.calls
            .lock()
            .unwrap()
            .push((url.clone(), authorization.map(str::to_owned)));
        if *self.fail.lock().unwrap() {
            return Err(Error::Source);
        }
        let bytes = self.xml.lock().unwrap().as_bytes().to_vec();
        if bytes.len() as u64 > limit {
            return Err(Error::Source);
        }
        output.write_all(&bytes).map_err(|_| Error::Source)?;
        if let Some(action) = self.before_receipt.lock().unwrap().take() {
            action();
        }
        Ok(fetch::Receipt {
            final_url: self
                .redirect
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| url.clone()),
            bytes: bytes.len() as u64,
            mime: Some("application/rss+xml".into()),
        })
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    engine: Engine,
    fake: Arc<Fake>,
}

fn fixture() -> Fixture {
    fixture_with_config(|config| {
        config.max_cache_bytes = 64;
        config.max_media_bytes = 8;
        config.max_age_secs = 3600;
    })
}

fn fixture_with_config(configure: impl FnOnce(&mut config::Config)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private").join("config.json");
    let mut config = config::Config::new(&path).unwrap();
    configure(&mut config);
    config::save(&path, &config).unwrap();
    let fake = Arc::new(Fake {
        xml: Mutex::new(XML.into()),
        calls: Mutex::new(Vec::new()),
        fail: Mutex::new(false),
        redirect: Mutex::new(None),
        before_receipt: Mutex::new(None),
    });
    let engine = Engine::open(config, fake.clone()).unwrap();
    Fixture {
        _dir: dir,
        path,
        engine,
        fake,
    }
}

fn call(f: &mut Fixture, name: &str, value: Value) -> Result<Value, &'static str> {
    change(
        &mut f.engine,
        &f.path,
        name,
        &serde_json::to_vec(&value).unwrap(),
    )
}

fn add(f: &mut Fixture) -> String {
    call(f, "add", json!({"url":"https://publisher.example/private.xml?feed_secret=secret","authorization":"Bearer private-test"})).unwrap()["feed"].as_str().unwrap().into()
}

fn settings(bytes: u64, age: u64) -> Value {
    json!({"max_cache_bytes":bytes,"max_age_secs":age,"allow_mp3_reencode":true,"community_server":"https://community.example"})
}

fn cache(f: &Fixture, index: u8) -> String {
    let id = format!("{index:064x}");
    drop(
        f.engine
            .store
            .put(&id, |path| {
                fs::write(path, b"123456").unwrap();
                Ok("audio/wav".into())
            })
            .unwrap(),
    );
    id
}

#[test]
fn add_is_private_and_library_exposes_only_display_fields() {
    let mut f = fixture();
    let id = add(&mut f);
    let result = library(&f.engine).unwrap();
    assert_eq!(result["feeds"][0]["id"], id);
    assert_eq!(result["feeds"][0]["title"], "Synthetic & local");
    assert_eq!(result["feeds"][0]["public"], false);
    assert!(result["feeds"][0]["updated"].as_u64().unwrap() > 0);
    let episode = &result["feeds"][0]["episodes"][0];
    assert_eq!(episode["title"], "Test <episode>");
    assert_eq!(episode["date"], "Mon, 01 Jan 2024 00:00:00 GMT");
    assert_eq!(episode["duration"], "12:34");
    assert_eq!(episode["edited"], false);
    let encoded = result.to_string();
    for secret in [
        "https://",
        "feed_secret",
        "private-test",
        "fallback.png",
        "audio.wav",
        &f.engine.config.feeds[0].capability,
    ] {
        assert!(
            !encoded.contains(secret),
            "unexpected private field: {secret}"
        );
    }
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
    assert_eq!(
        f.fake.calls.lock().unwrap()[0].1.as_deref(),
        Some("Bearer private-test")
    );
    let saved = config::load(&f.path).unwrap();
    assert_eq!(saved.feeds[0].id, id);
    assert!(!saved.feeds[0].public);
    assert_eq!(
        artwork(&f.engine, &id).unwrap().as_str(),
        "https://publisher.example/cover.png"
    );
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
}

#[test]
fn add_snapshot_and_advertised_version_survive_restart_without_refresh() {
    let mut f = fixture();
    let id = add(&mut f);
    let before = library(&f.engine).unwrap();
    let version = f.engine.episodes(&id).unwrap()[0].version.clone();
    let rss = f.engine.rewritten_feed(&id).unwrap();
    let capability = f.engine.config.feeds[0].capability.clone();
    let config = config::load(&f.path).unwrap();
    drop(f.engine);
    *f.fake.fail.lock().unwrap() = true;
    let restarted = Engine::open(config, f.fake.clone()).unwrap();
    assert_eq!(library(&restarted).unwrap(), before);
    assert_eq!(restarted.episodes(&id).unwrap()[0].version, version);
    assert_eq!(restarted.rewritten_feed(&id).unwrap(), rss);
    assert!(restarted.authorize(&id, &capability));
    assert!(restarted.owns_version(&id, &version));
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
}

#[test]
fn failed_add_config_commit_leaves_only_unauthorized_orphan_snapshot() {
    let mut f = fixture();
    let existing = add(&mut f);
    let before = library(&f.engine).unwrap();
    let config_bytes = fs::read(&f.path).unwrap();
    let config_path = f.path.clone();
    let orphan = Arc::new(Mutex::new(None));
    let captured = orphan.clone();
    *f.fake.before_receipt.lock().unwrap() = Some(Box::new(move || {
        // Remove only the staged config so verification and State persistence still succeed.
        let staged: Vec<_> = fs::read_dir(config_path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file() && path != &config_path)
            .collect();
        assert_eq!(staged.len(), 1);
        let next = config::load(&staged[0]).unwrap();
        *captured.lock().unwrap() = Some(next.feeds.last().unwrap().clone());
        fs::remove_file(&staged[0]).unwrap();
    }));
    assert_eq!(
        call(
            &mut f,
            "add",
            json!({"url":"https://another.example/feed.xml","authorization":null})
        ),
        Err(CONFIG)
    );
    assert_eq!(fs::read(&f.path).unwrap(), config_bytes);
    assert_eq!(library(&f.engine).unwrap(), before);
    let orphan = orphan.lock().unwrap().take().unwrap();
    let state_path = f.engine.config.data_dir.join("state.json");
    let saved: super::super::State =
        config::read_private_limit(&state_path, 16 * 1024 * 1024).unwrap();
    let version = saved.feeds[&orphan.id].episodes[0].version.clone();
    assert!(saved.versions.contains_key(&version));
    assert!(!f.engine.authorize(&orphan.id, &orphan.capability));
    let config = config::load(&f.path).unwrap();
    drop(f.engine);
    let restarted = Engine::open(config, f.fake).unwrap();
    assert_eq!(library(&restarted).unwrap(), before);
    assert!(restarted.rewritten_feed(&existing).is_ok());
    assert!(!restarted.authorize(&orphan.id, &orphan.capability));
    assert!(!restarted.owns_version(&orphan.id, &version));
    assert!(restarted.rewritten_feed(&orphan.id).is_err());
    assert!(restarted.media(&version).is_err());
    let state = restarted.state.lock().unwrap();
    assert!(!state.feeds.contains_key(&orphan.id));
    assert!(!state.versions.contains_key(&version));
}

#[test]
fn failed_add_state_save_does_not_commit_config_or_live_state() {
    let mut f = fixture();
    let config_bytes = fs::read(&f.path).unwrap();
    fs::create_dir(f.engine.config.data_dir.join("state.json")).unwrap();
    assert_eq!(
        call(
            &mut f,
            "add",
            json!({"url":"https://publisher.example/feed.xml","authorization":null})
        ),
        Err(STATE)
    );
    assert_eq!(fs::read(&f.path).unwrap(), config_bytes);
    assert!(f.engine.config.feeds.is_empty());
    let state = f.engine.state.lock().unwrap();
    assert!(state.feeds.is_empty());
    assert!(state.versions.is_empty());
}

#[test]
fn invalid_add_and_failed_fetch_leave_no_intermediate_config_or_state() {
    let mut f = fixture();
    let original = fs::read(&f.path).unwrap();
    for url in [
        "http://publisher.example/feed",
        "https://user:password@publisher.example/feed",
        "https://publisher.example/feed#fragment",
    ] {
        assert!(call(&mut f, "add", json!({"url":url,"authorization":null})).is_err());
    }
    assert!(f.fake.calls.lock().unwrap().is_empty());
    *f.fake.fail.lock().unwrap() = true;
    assert!(
        call(
            &mut f,
            "add",
            json!({"url":"https://publisher.example/feed","authorization":null})
        )
        .is_err()
    );
    *f.fake.fail.lock().unwrap() = false;
    *f.fake.xml.lock().unwrap() = "<rss broken>".into();
    assert!(
        call(
            &mut f,
            "add",
            json!({"url":"https://publisher.example/feed","authorization":null})
        )
        .is_err()
    );
    assert_eq!(fs::read(&f.path).unwrap(), original);
    assert!(f.engine.config.feeds.is_empty());
    assert!(f.engine.state.lock().unwrap().feeds.is_empty());
    assert!(!f.engine.config.data_dir.join("state.json").exists());
    let names: Vec<_> = fs::read_dir(f.path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 2);
}

#[test]
fn credentials_and_duplicates_validate_before_fetch() {
    let mut f = fixture();
    assert!(call(&mut f, "add", json!({"url":"https://publisher.example/feed","authorization":"Bearer invalid\r\nHeader"})).is_err());
    let id = add(&mut f);
    assert!(call(&mut f, "add", json!({"url":"https://publisher.example/private.xml?feed_secret=secret","authorization":null})).is_err());
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
    assert_eq!(library(&f.engine).unwrap()["feeds"][0]["id"], id);
}

#[test]
fn rotate_revokes_previous_link_and_remove_revokes_versions() {
    let mut f = fixture();
    let id = add(&mut f);
    let old_cap = f.engine.config.feeds[0].capability.clone();
    let version = f.engine.episodes(&id).unwrap()[0].version.clone();
    let old = call(&mut f, "link", json!({"feed":id})).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(old.contains(&old_cap));
    call(&mut f, "rotate", json!({"feed":id})).unwrap();
    assert!(!f.engine.authorize(&id, &old_cap));
    let new_cap = f.engine.config.feeds[0].capability.clone();
    assert!(f.engine.authorize(&id, &new_cap));
    assert!(
        call(&mut f, "link", json!({"feed":id})).unwrap()["url"]
            .as_str()
            .unwrap()
            .contains(&new_cap)
    );
    f.engine.refresh().unwrap();
    call(&mut f, "remove", json!({"feed":id})).unwrap();
    assert!(!f.engine.authorize(&id, &new_cap));
    assert!(!f.engine.owns_version(&id, &version));
    assert!(f.engine.media(&version).is_err());
    assert!(call(&mut f, "link", json!({"feed":id})).is_err());
    let cfg = config::load(&f.path).unwrap();
    drop(f.engine);
    let restarted = Engine::open(cfg, f.fake).unwrap();
    assert!(restarted.state.lock().unwrap().feeds.is_empty());
    assert!(!restarted.owns_version(&id, &version));
}

#[test]
fn refresh_is_targeted_and_failure_preserves_previous_snapshot() {
    let mut f = fixture();
    let id = add(&mut f);
    let original = library(&f.engine).unwrap();
    *f.fake.fail.lock().unwrap() = true;
    assert!(call(&mut f, "refresh", json!({"feed":id})).is_err());
    assert_eq!(library(&f.engine).unwrap(), original);
    *f.fake.fail.lock().unwrap() = false;
    *f.fake.xml.lock().unwrap() = XML.replace("Synthetic &amp; local", "Updated title");
    call(&mut f, "refresh", json!({"feed":id})).unwrap();
    assert_eq!(
        library(&f.engine).unwrap()["feeds"][0]["title"],
        "Updated title"
    );
    let current = library(&f.engine).unwrap();
    let state_path = f.engine.config.data_dir.join("state.json");
    fs::remove_file(&state_path).unwrap();
    fs::create_dir(&state_path).unwrap();
    *f.fake.xml.lock().unwrap() = XML.replace("Synthetic &amp; local", "Must not survive");
    assert!(call(&mut f, "refresh", json!({"feed":id})).is_err());
    assert_eq!(library(&f.engine).unwrap(), current);
}

#[test]
fn settings_enforce_reduced_cache_and_validate_existing_constraints() {
    let mut f = fixture();
    for i in 1..=3 {
        cache(&f, i);
    }
    assert_eq!(f.engine.store.size().unwrap(), 18);
    assert!(call(&mut f, "settings", settings(7, 300)).is_err());
    assert_eq!(f.engine.config.max_cache_bytes, 64);
    assert!(call(&mut f, "settings", settings(10, 0)).is_err());
    let calls = f.fake.calls.lock().unwrap().len();
    call(&mut f, "settings", settings(10, 300)).unwrap();
    assert!(f.engine.store.size().unwrap() <= 10);
    assert_eq!(f.engine.config.max_cache_bytes, 10);
    assert_eq!(config::load(&f.path).unwrap().max_cache_bytes, 10);
    let id = cache(&f, 4);
    assert_eq!(f.engine.store.size().unwrap(), 6);
    assert!(f.engine.store.get(&id).unwrap().is_some());
    assert!(
        f.engine
            .store
            .put(&format!("{:064x}", 5), |path| {
                fs::write(path, [0; 11]).unwrap();
                Ok("audio/wav".into())
            })
            .is_err()
    );
    assert_eq!(f.fake.calls.lock().unwrap().len(), calls);
}

#[test]
fn storage_exposes_and_enforces_default_and_custom_media_floor() {
    for media_bytes in [None, Some(768 * 1024 * 1024 + 13)] {
        let mut f = fixture_with_config(|config| {
            if let Some(bytes) = media_bytes {
                config.max_media_bytes = bytes;
            }
        });
        let floor = f.engine.config.max_media_bytes;
        assert_eq!(floor, media_bytes.unwrap_or(256 * 1024 * 1024));
        assert_eq!(library(&f.engine).unwrap()["max_media_bytes"], floor);
        let before = fs::read(&f.path).unwrap();
        assert_eq!(
            call(&mut f, "settings", settings(128 * 1024 * 1024, 300)),
            Err("Cache limit must be at least the maximum media size shown in Storage.")
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.engine.config.max_cache_bytes, 1024 * 1024 * 1024);
        call(&mut f, "settings", settings(floor, 300)).unwrap();
        assert_eq!(f.engine.config.max_cache_bytes, floor);
        assert_eq!(f.engine.config.max_media_bytes, floor);
        let saved = config::load(&f.path).unwrap();
        assert_eq!(saved.max_cache_bytes, floor);
        assert_eq!(saved.max_media_bytes, floor);
    }
}

#[test]
fn limits_require_zero_leases_and_failed_config_keeps_live_limits() {
    let mut f = fixture();
    let id = cache(&f, 1);
    let lease = f.engine.store.get(&id).unwrap().unwrap();
    let before = fs::read(&f.path).unwrap();
    assert!(call(&mut f, "settings", settings(10, 300)).is_err());
    assert_eq!(fs::read(&f.path).unwrap(), before);
    assert_eq!(f.engine.config.max_cache_bytes, 64);
    drop(lease);
    assert!(
        f.engine
            .store
            .with_limits(10, Duration::from_secs(300), || Err(store::Error::Io))
            .is_err()
    );
    for i in 2..=4 {
        cache(&f, i);
    }
    assert_eq!(f.engine.store.size().unwrap(), 24);
    call(&mut f, "settings", settings(10, 300)).unwrap();
    assert_eq!(f.engine.store.size().unwrap(), 6);
}

#[test]
fn config_disk_errors_do_not_change_config_links_or_library() {
    let mut f = fixture();
    let id = add(&mut f);
    let original = library(&f.engine).unwrap();
    let cap = f.engine.config.feeds[0].capability.clone();
    fs::remove_file(&f.path).unwrap();
    fs::create_dir(&f.path).unwrap();
    for name in ["remove", "rotate"] {
        assert!(call(&mut f, name, json!({"feed":id})).is_err());
        assert!(f.engine.authorize(&id, &cap));
        assert_eq!(library(&f.engine).unwrap(), original);
    }
    assert!(call(&mut f, "settings", settings(10, 300)).is_err());
    assert_eq!(f.engine.config.max_cache_bytes, 64);
    assert!(
        call(
            &mut f,
            "add",
            json!({"url":"https://another.example/feed.xml","authorization":null})
        )
        .is_err()
    );
    assert_eq!(f.fake.calls.lock().unwrap().len(), 1);
}

#[test]
fn reject_stale_config_unknown_fields_and_nonobjects() {
    let mut f = fixture();
    for bytes in [b"[]".as_slice(), b" [10,300,true,null]", b"null", b"{}", b"{\"max_cache_bytes\":10,\"max_age_secs\":300,\"allow_mp3_reencode\":false,\"community_server\":null,\"extra\":1}"] {
        assert!(change(&mut f.engine, &f.path, "settings", bytes).is_err());
    }
    let mut cfg = config::load(&f.path).unwrap();
    cfg.max_age_secs = 120;
    config::save(&f.path, &cfg).unwrap();
    assert!(call(&mut f, "settings", settings(10, 300)).is_err());
    assert_eq!(f.engine.config.max_age_secs, 3600);
    assert_eq!(config::load(&f.path).unwrap().max_age_secs, 120);
}

#[test]
fn artwork_is_current_channel_only_same_origin_https_without_credentials() {
    let mut f = fixture();
    let id = add(&mut f);
    for url in [
        "https://other.example/cover.png",
        "http://publisher.example/cover.png",
        "https://user:password@publisher.example/cover.png",
        "/cover.png?token=private",
        "/cover.png#fragment",
    ] {
        *f.fake.xml.lock().unwrap() = XML
            .replace("/cover.png", url)
            .replace("<image><url>/fallback.png</url></image>", "");
        call(&mut f, "refresh", json!({"feed":id})).unwrap();
        assert!(artwork(&f.engine, &id).is_none(), "{url}");
    }
    *f.fake.xml.lock().unwrap() = XML.replace("<i:image href=\"/cover.png\"/>", "");
    call(&mut f, "refresh", json!({"feed":id})).unwrap();
    assert_eq!(artwork(&f.engine, &id).unwrap().path(), "/fallback.png");
    *f.fake.redirect.lock().unwrap() =
        Some(Url::parse("https://redirect.example/feed.xml").unwrap());
    call(&mut f, "refresh", json!({"feed":id})).unwrap();
    assert!(artwork(&f.engine, &id).is_none());
    f.engine.config.feeds[0].url = "https://changed.example/feed.xml".into();
    assert!(artwork(&f.engine, &id).is_none());
}

#[test]
fn display_metadata_does_not_change_feed_acceptance_or_rewritten_rss() {
    let mut f = fixture();
    *f.fake.xml.lock().unwrap() = XML
        .replace(
            "<title>Synthetic &amp; local</title>",
            "<title><b>Nested channel title</b></title><title>Repeated channel title</title>",
        )
        .replace("12:34", "unusual publisher duration");
    let id = add(&mut f);
    let result = library(&f.engine).unwrap();
    assert_eq!(
        result["feeds"][0]["episodes"][0]["duration"],
        "unusual publisher duration"
    );
    let rewritten = String::from_utf8(f.engine.rewritten_feed(&id).unwrap()).unwrap();
    assert!(rewritten.contains(
        "<title><b>Nested channel title</b></title><title>Repeated channel title</title>"
    ));
    assert!(rewritten.contains("<i:duration>unusual publisher duration</i:duration>"));
}

#[test]
fn older_snapshots_without_timestamp_remain_readable() {
    let mut f = fixture();
    let id = add(&mut f);
    f.engine.refresh().unwrap();
    let state_path = f.engine.config.data_dir.join("state.json");
    let mut saved: Value = config::read_private_limit(&state_path, 16 * 1024 * 1024).unwrap();
    saved["feeds"][&id]
        .as_object_mut()
        .unwrap()
        .remove("updated");
    fs::write(&state_path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let cfg = config::load(&f.path).unwrap();
    drop(f.engine);
    let restarted = Engine::open(cfg, f.fake).unwrap();
    assert_eq!(
        library(&restarted).unwrap()["feeds"][0]["updated"],
        Value::Null
    );
}
