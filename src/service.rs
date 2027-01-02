use crate::{audio, community, config, feed, fetch, http::Request, range, store};
use config::{Config, FeedConfig};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

pub(crate) mod feedback;
pub(crate) mod library;
pub(crate) mod review;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("private configuration unavailable")]
    Config,
    #[error("cache or state unavailable; stop any other instance")]
    Storage,
    #[error("source unavailable or unsupported")]
    Source,
    #[error("unknown or expired local item")]
    Missing,
    #[error("approval rejected; verify original digest and decoded clock")]
    Approval,
    #[error("local output unavailable")]
    Output,
    #[error("HTTP listener unavailable")]
    Listener,
}

type Result<T> = std::result::Result<T, Error>;

pub trait Download: Send + Sync {
    fn download(
        &self,
        url: &Url,
        authorization: Option<&str>,
        limit: u64,
        output: &mut dyn Write,
    ) -> Result<fetch::Receipt>;
}

pub struct Network;
impl Download for Network {
    fn download(
        &self,
        url: &Url,
        authorization: Option<&str>,
        limit: u64,
        output: &mut dyn Write,
    ) -> Result<fetch::Receipt> {
        fetch::download(url, authorization, limit, output).map_err(|_| Error::Source)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    feeds: HashMap<String, Snapshot>,
    versions: HashMap<String, Version>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    #[serde(default)]
    updated: Option<u64>,
    #[serde(default)]
    source_url: Option<String>,
    xml: String,
    final_url: Url,
    episodes: Vec<Item>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    version: String,
    key: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    feed: String,
    episode: String,
    source: Url,
    // Accept old state without retaining its credential copies.
    #[serde(
        default,
        skip_serializing,
        rename = "authorization",
        deserialize_with = "discard_authorization"
    )]
    _legacy_authorization: (),
    original: String,
    selected: String,
    digest: Option<String>,
    mime: Option<String>,
    created: u64,
    approval: Option<Approval>,
}

fn discard_authorization<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<(), D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| ())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub digest: String,
    pub clock: String,
    pub cuts: Vec<audio::Cut>,
}

#[derive(Serialize)]
pub struct Preview {
    pub digest: String,
    pub clock: String,
    pub mime: String,
}

#[derive(Serialize)]
pub struct EpisodeStatus {
    pub id: String,
    pub version: String,
    pub digest: Option<String>,
    pub edited: bool,
}

#[derive(Serialize)]
pub struct Status {
    pub feeds: usize,
    pub cached_bytes: u64,
    pub versions: usize,
}

pub struct Engine {
    pub config: Config,
    store: store::Store,
    state: Mutex<State>,
    operation: Mutex<()>,
    download: Arc<dyn Download>,
}

impl Engine {
    pub fn open(config: Config, download: Arc<dyn Download>) -> Result<Self> {
        config.validate().map_err(|_| Error::Config)?;
        config::private_dir(&config.data_dir).map_err(|_| Error::Config)?;
        let cache = config.data_dir.join("cache");
        let store = store::Store::open(
            &cache,
            config.max_cache_bytes,
            Duration::from_secs(config.max_age_secs),
        )
        .map_err(|_| Error::Storage)?;
        let path = config.data_dir.join("state.json");
        let mut state: State = if path.try_exists().map_err(|_| Error::Storage)? {
            config::read_private_limit(&path, 16 * 1024 * 1024).map_err(|_| Error::Storage)?
        } else {
            State::default()
        };
        state
            .feeds
            .retain(|id, _| config.feeds.iter().any(|f| f.id == *id));
        state
            .versions
            .retain(|_, v| config.feeds.iter().any(|f| f.id == v.feed));
        let engine = Self {
            config,
            store,
            state: Mutex::new(state),
            operation: Mutex::new(()),
            download,
        };
        if path.try_exists().map_err(|_| Error::Storage)? {
            let state = engine.state.lock().map_err(|_| Error::Storage)?;
            engine.save(&state)?;
        }
        Ok(engine)
    }

    fn save(&self, state: &State) -> Result<()> {
        let bytes = serde_json::to_vec(state).map_err(|_| Error::Storage)?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(Error::Storage);
        }
        let mut staging =
            tempfile::NamedTempFile::new_in(&self.config.data_dir).map_err(|_| Error::Storage)?;
        staging.write_all(&bytes).map_err(|_| Error::Storage)?;
        staging.as_file().sync_all().map_err(|_| Error::Storage)?;
        staging
            .persist(self.config.data_dir.join("state.json"))
            .map_err(|_| Error::Storage)?;
        #[cfg(unix)]
        File::open(&self.config.data_dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| Error::Storage)?;
        Ok(())
    }

    fn feed(&self, id: &str) -> Result<&FeedConfig> {
        self.config
            .feeds
            .iter()
            .find(|f| f.id == id)
            .ok_or(Error::Missing)
    }

    fn fetch_artifact(
        &self,
        id: &str,
        url: &Url,
        authorization: Option<&str>,
        fallback_mime: Option<&str>,
    ) -> Result<store::Artifact> {
        self.store
            .put(id, |path| {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|_| store::Error::Unavailable)?;
                let receipt = self
                    .download
                    .download(url, authorization, self.config.max_media_bytes, &mut file)
                    .map_err(|_| store::Error::Unavailable)?;
                file.sync_all().map_err(|_| store::Error::Unavailable)?;
                let bytes = file
                    .metadata()
                    .map_err(|_| store::Error::Unavailable)?
                    .len();
                if bytes != receipt.bytes || bytes == 0 || bytes > self.config.max_media_bytes {
                    return Err(store::Error::Unavailable);
                }
                Ok(receipt
                    .mime
                    .or_else(|| fallback_mime.map(str::to_owned))
                    .unwrap_or_else(|| "application/octet-stream".into()))
            })
            .map_err(|_| Error::Source)
    }

    pub fn refresh(&self) -> Result<usize> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let mut refreshed = 0;
        for source in &self.config.feeds {
            if self.refresh_feed(source).is_ok() {
                refreshed += 1;
            }
        }
        Ok(refreshed)
    }

    pub(crate) fn refresh_one(&self, source: &FeedConfig) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        self.refresh_feed(source)
    }

    fn refresh_feed(&self, source: &FeedConfig) -> Result<()> {
        let next = self.prepare_refresh(source)?;
        self.save(&next)?;
        *self.state.lock().map_err(|_| Error::Storage)? = next;
        Ok(())
    }

    fn prepare_refresh(&self, source: &FeedConfig) -> Result<State> {
        let source_url = Url::parse(&source.url).map_err(|_| Error::Config)?;
        let mut bytes = Vec::new();
        let receipt = self.download.download(
            &source_url,
            source.authorization.as_deref(),
            self.config.max_feed_bytes,
            &mut bytes,
        )?;
        if bytes.len() as u64 > self.config.max_feed_bytes {
            return Err(Error::Source);
        }
        let parsed = feed::parse(
            &bytes,
            source.url.as_str(),
            &receipt.final_url,
            !source.public,
        )
        .map_err(|_| Error::Source)?;
        if parsed.episodes.len() > 1000 {
            return Err(Error::Source);
        }
        let xml = String::from_utf8(bytes).map_err(|_| Error::Source)?;
        let mut next = self.state.lock().map_err(|_| Error::Storage)?.clone();
        let now = timestamp()?;
        let protected = next
            .feeds
            .iter()
            .filter(|(id, _)| *id != &source.id)
            .flat_map(|(_, snapshot)| snapshot.episodes.iter().map(|item| item.version.clone()))
            .collect::<std::collections::HashSet<_>>();
        next.versions.retain(|id, record| {
            protected.contains(id) || now.saturating_sub(record.created) <= self.config.max_age_secs
        });
        let previous = next.feeds.get(&source.id).cloned();
        let mut items = Vec::new();
        for episode in parsed.episodes {
            let retained = previous
                .as_ref()
                .and_then(|s| s.episodes.iter().find(|i| i.id == episode.id))
                .filter(|item| {
                    next.versions.get(&item.version).is_some_and(|r| {
                        r.source == episode.url
                            && r.feed == source.id
                            && (r.digest.is_none()
                                || self.store.get(&r.selected).ok().flatten().is_some())
                    })
                });
            if let Some(item) = retained {
                items.push(Item {
                    id: episode.id,
                    version: item.version.clone(),
                    key: episode.key,
                });
                continue;
            }
            let version = config::token().map_err(|_| Error::Storage)?;
            let original = config::token().map_err(|_| Error::Storage)?;
            next.versions.insert(
                version.clone(),
                Version {
                    feed: source.id.clone(),
                    episode: episode.id.clone(),
                    source: episode.url,
                    _legacy_authorization: (),
                    original: original.clone(),
                    selected: original,
                    digest: None,
                    mime: episode.mime,
                    created: now,
                    approval: None,
                },
            );
            items.push(Item {
                id: episode.id,
                version,
                key: episode.key,
            });
        }
        next.feeds.insert(
            source.id.clone(),
            Snapshot {
                updated: Some(now),
                source_url: Some(source.url.clone()),
                xml,
                final_url: receipt.final_url,
                episodes: items,
            },
        );
        // The index is bounded independently of the disposable byte cache.
        if next.versions.len() > 5000
            || serde_json::to_vec(&next).map_err(|_| Error::Storage)?.len() > 16 * 1024 * 1024
        {
            return Err(Error::Storage);
        }
        Ok(next)
    }

    pub fn prefetch(&self) -> Result<usize> {
        let versions = {
            let state = self.state.lock().map_err(|_| Error::Storage)?;
            state
                .feeds
                .values()
                .flat_map(|f| f.episodes.iter().take(2).map(|i| i.version.clone()))
                .collect::<Vec<_>>()
        };
        let mut count = 0;
        for version in versions {
            if self.media(&version).is_ok() {
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn media(&self, version: &str) -> Result<store::Artifact> {
        let record = self
            .state
            .lock()
            .map_err(|_| Error::Storage)?
            .versions
            .get(version)
            .cloned()
            .ok_or(Error::Missing)?;
        self.feed(&record.feed)?;
        if timestamp()?.saturating_sub(record.created) > self.config.max_age_secs {
            return Err(Error::Missing);
        }
        if let Some(digest) = &record.digest {
            let artifact = self
                .store
                .get(&record.selected)
                .map_err(|_| Error::Missing)?
                .ok_or(Error::Missing)?;
            if record.selected == record.original && artifact.digest != *digest {
                return Err(Error::Missing);
            }
            return Ok(artifact);
        }
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        self.media_locked(version)
    }

    fn media_locked(&self, version: &str) -> Result<store::Artifact> {
        let record = self
            .state
            .lock()
            .map_err(|_| Error::Storage)?
            .versions
            .get(version)
            .cloned()
            .ok_or(Error::Missing)?;
        self.feed(&record.feed)?;
        if timestamp()?.saturating_sub(record.created) > self.config.max_age_secs {
            return Err(Error::Missing);
        }
        if let Some(artifact) = self.store.get(&record.selected).map_err(|_| {
            if record.digest.is_some() {
                Error::Missing
            } else {
                Error::Storage
            }
        })? {
            if record.selected != record.original
                || record.digest.as_ref() == Some(&artifact.digest)
            {
                return Ok(artifact);
            }
            if record.digest.is_some() {
                return Err(Error::Missing);
            }
        } else if record.digest.is_some() {
            return Err(Error::Missing);
        }
        let source = self.feed(&record.feed)?;
        {
            let state = self.state.lock().map_err(|_| Error::Storage)?;
            let current = state.feeds.get(&record.feed).is_some_and(|snapshot| {
                snapshot.source_url.as_deref() == Some(source.url.as_str())
                    && snapshot
                        .episodes
                        .iter()
                        .any(|item| item.version == version && item.id == record.episode)
            });
            if !current {
                return Err(Error::Missing);
            }
        }
        let source_url = Url::parse(&source.url).map_err(|_| Error::Config)?;
        let authorization = if record.source.origin() == source_url.origin() {
            source.authorization.as_deref()
        } else {
            None
        };
        let artifact = self.fetch_artifact(
            &record.original,
            &record.source,
            authorization,
            record.mime.as_deref(),
        )?;
        let mut next = self.state.lock().map_err(|_| Error::Storage)?.clone();
        next.versions.get_mut(version).ok_or(Error::Missing)?.digest =
            Some(artifact.digest.clone());
        self.save(&next)?;
        *self.state.lock().map_err(|_| Error::Storage)? = next;
        Ok(artifact)
    }

    pub fn rewritten_feed(&self, feed_id: &str) -> Result<Vec<u8>> {
        let source = self.feed(feed_id)?;
        let (snapshot, versions) = {
            let state = self.state.lock().map_err(|_| Error::Storage)?;
            (
                state.feeds.get(feed_id).cloned().ok_or(Error::Missing)?,
                state.versions.clone(),
            )
        };
        let parsed = feed::parse(
            snapshot.xml.as_bytes(),
            source.url.as_str(),
            &snapshot.final_url,
            !source.public,
        )
        .map_err(|_| Error::Source)?;
        let mut replacements = HashMap::new();
        for item in snapshot.episodes {
            let record = versions.get(&item.version).ok_or(Error::Storage)?;
            let local = self
                .store
                .get(&record.selected)
                .map_err(|_| Error::Storage)?;
            let url = self
                .config
                .public_base
                .join(&format!(
                    "/media/{}/{}/{}",
                    source.capability, source.id, item.version,
                ))
                .map_err(|_| Error::Config)?;
            replacements.insert(
                item.id,
                feed::Replacement {
                    url,
                    mime: local
                        .as_ref()
                        .map(|a| delivery_mime(&a.mime).to_owned())
                        .or_else(|| {
                            record
                                .mime
                                .as_deref()
                                .map(|mime| delivery_mime(mime).to_owned())
                        }),
                    length: local.map(|a| a.bytes),
                },
            );
        }
        parsed.rewrite(&replacements).map_err(|_| Error::Source)
    }

    fn current(&self, feed_id: &str, episode_id: &str) -> Result<(String, Version)> {
        self.feed(feed_id)?;
        let state = self.state.lock().map_err(|_| Error::Storage)?;
        let version = state
            .feeds
            .get(feed_id)
            .and_then(|s| s.episodes.iter().find(|e| e.id == episode_id))
            .map(|e| e.version.clone())
            .ok_or(Error::Missing)?;
        let record = state
            .versions
            .get(&version)
            .cloned()
            .ok_or(Error::Missing)?;
        Ok((version, record))
    }

    fn original_locked(
        &self,
        feed_id: &str,
        episode_id: &str,
    ) -> Result<(Version, store::Artifact)> {
        let (version, mut record) = self.current(feed_id, episode_id)?;
        if record.digest.is_none() {
            self.media_locked(&version)?;
            record = self.current(feed_id, episode_id)?.1;
        }
        let original = self
            .store
            .get(&record.original)
            .map_err(|_| Error::Storage)?
            .ok_or(Error::Missing)?;
        if record.digest.as_ref() != Some(&original.digest) {
            return Err(Error::Approval);
        }
        Ok((record, original))
    }

    pub fn export_original(
        &self,
        feed_id: &str,
        episode_id: &str,
        output: &Path,
    ) -> Result<String> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let (_, original) = self.original_locked(feed_id, episode_id)?;
        let mut source = File::open(&original.path).map_err(|_| Error::Output)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut target = options.open(output).map_err(|_| Error::Output)?;
        io::copy(&mut source, &mut target).map_err(|_| Error::Output)?;
        target.sync_all().map_err(|_| Error::Output)?;
        Ok(original.digest)
    }

    pub fn preview(&self, feed_id: &str, episode_id: &str, output: &Path) -> Result<Preview> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let (_, original) = self.original_locked(feed_id, episode_id)?;
        if hash_file(&original.path)? != original.digest {
            return Err(Error::Approval);
        }
        let clock = preview_clock(&original.mime)?;
        let rendered = audio::preview(
            &original.path,
            &original.mime,
            output,
            2 * 1024 * 1024 * 1024,
        )
        .map_err(|_| Error::Output)?;
        Ok(Preview {
            digest: original.digest,
            clock: clock.into(),
            mime: rendered.mime,
        })
    }

    pub fn preview_edit(
        &self,
        feed_id: &str,
        episode_id: &str,
        approval: Approval,
        output: &Path,
    ) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let (_, original) = self.original_locked(feed_id, episode_id)?;
        self.validate_approval(&original, &approval)?;
        audio::render(
            &original.path,
            &original.mime,
            &approval.cuts,
            output,
            self.config.max_media_bytes,
        )
        .map_err(|_| Error::Approval)?;
        Ok(())
    }

    fn validate_approval(&self, original: &store::Artifact, approval: &Approval) -> Result<()> {
        let clock = preview_clock(&original.mime)?;
        if approval.clock != clock
            || approval.digest != original.digest
            || approval.cuts.is_empty()
            || approval.cuts.len() > 1000
            || (clock == "ffmpeg-decoded-v1" && !self.config.allow_mp3_reencode)
            || hash_file(&original.path)? != approval.digest
        {
            return Err(Error::Approval);
        }
        Ok(())
    }

    pub fn approve(&self, feed_id: &str, episode_id: &str, approval: Approval) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let (record, original) = self.original_locked(feed_id, episode_id)?;
        self.validate_approval(&original, &approval)?;
        let edited_key = config::token().map_err(|_| Error::Storage)?;
        let artifact = self
            .store
            .put(&edited_key, |path| {
                audio::render(
                    &original.path,
                    &original.mime,
                    &approval.cuts,
                    path,
                    self.config.max_media_bytes,
                )
                .map(|r| r.mime)
                .map_err(|_| store::Error::Unavailable)
            })
            .map_err(|_| Error::Approval)?;
        let mut selected = record;
        selected.created = timestamp()?;
        selected.approval = Some(approval);
        selected.selected = edited_key;
        selected.mime = Some(artifact.mime);
        self.publish_selection(feed_id, episode_id, selected)
    }

    fn publish_selection(&self, feed_id: &str, episode_id: &str, record: Version) -> Result<()> {
        let version = config::token().map_err(|_| Error::Storage)?;
        let mut next = self.state.lock().map_err(|_| Error::Storage)?.clone();
        next.versions.insert(version.clone(), record);
        next.feeds
            .get_mut(feed_id)
            .and_then(|s| s.episodes.iter_mut().find(|e| e.id == episode_id))
            .ok_or(Error::Missing)?
            .version = version;
        if next.versions.len() > 5000 {
            return Err(Error::Storage);
        }
        self.save(&next)?;
        *self.state.lock().map_err(|_| Error::Storage)? = next;
        Ok(())
    }

    pub fn restore(&self, feed_id: &str, episode_id: &str) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let (mut record, original) = self.original_locked(feed_id, episode_id)?;
        record.selected = record.original.clone();
        record.approval = None;
        record.created = timestamp()?;
        record.mime = Some(original.mime);
        self.publish_selection(feed_id, episode_id, record)
    }

    pub fn candidates(
        &self,
        feed_id: &str,
        episode_id: &str,
    ) -> Result<Option<community::Proposal>> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let source = self.feed(feed_id)?;
        if !source.public {
            return Err(Error::Approval);
        }
        let server = self
            .config
            .community_server
            .as_deref()
            .ok_or(Error::Config)?;
        let key = {
            let state = self.state.lock().map_err(|_| Error::Storage)?;
            state
                .feeds
                .get(feed_id)
                .and_then(|s| s.episodes.iter().find(|i| i.id == episode_id))
                .and_then(|i| i.key.clone())
                .ok_or(Error::Approval)?
        };
        let (_, original) = self.original_locked(feed_id, episode_id)?;
        community::lookup(server, &key, &original.path).map_err(|_| Error::Source)
    }

    pub fn status(&self) -> Result<Status> {
        let state = self.state.lock().map_err(|_| Error::Storage)?;
        Ok(Status {
            feeds: state.feeds.len(),
            versions: state.versions.len(),
            cached_bytes: self.store.size().map_err(|_| Error::Storage)?,
        })
    }

    pub fn episodes(&self, feed_id: &str) -> Result<Vec<EpisodeStatus>> {
        self.feed(feed_id)?;
        let state = self.state.lock().map_err(|_| Error::Storage)?;
        let snapshot = state.feeds.get(feed_id).ok_or(Error::Missing)?;
        snapshot
            .episodes
            .iter()
            .map(|item| {
                let r = state.versions.get(&item.version).ok_or(Error::Storage)?;
                Ok(EpisodeStatus {
                    id: item.id.clone(),
                    version: item.version.clone(),
                    digest: r.digest.clone(),
                    edited: r.selected != r.original,
                })
            })
            .collect()
    }

    pub fn forget(&self, feed_id: &str) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        let mut next = self.state.lock().map_err(|_| Error::Storage)?.clone();
        next.feeds.remove(feed_id);
        next.versions.retain(|_, version| version.feed != feed_id);
        self.save(&next)?;
        *self.state.lock().map_err(|_| Error::Storage)? = next;
        Ok(())
    }

    pub fn prune(&self) -> Result<()> {
        let _operation = self.operation.lock().map_err(|_| Error::Storage)?;
        self.store.prune().map_err(|_| Error::Storage)
    }

    pub fn authorize(&self, feed_id: &str, capability: &str) -> bool {
        self.config
            .feeds
            .iter()
            .any(|f| f.id == feed_id && constant_eq(&f.capability, capability))
    }

    pub fn owns_version(&self, feed_id: &str, version: &str) -> bool {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.versions.get(version).map(|v| v.feed == feed_id))
            .unwrap_or(false)
    }
}

fn preview_clock(mime: &str) -> Result<&'static str> {
    match mime {
        "audio/wav" | "audio/x-wav" | "audio/wave" => Ok("decoded-pcm-v1"),
        "audio/mpeg" | "audio/mp3" => Ok("ffmpeg-decoded-v1"),
        _ => Err(Error::Approval),
    }
}

fn timestamp() -> Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Storage)
}

fn hash_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut file = File::open(path).map_err(|_| Error::Storage)?;
    let mut buffer = [0; 65536];
    loop {
        let len = file.read(&mut buffer).map_err(|_| Error::Storage)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn constant_eq(left: &str, right: &str) -> bool {
    if left.len() != 64 || right.len() != 64 {
        return false;
    }
    left.bytes()
        .zip(right.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

fn delivery_mime(mime: &str) -> &str {
    match mime.split(';').next().unwrap_or("").trim() {
        "audio/mpeg" => "audio/mpeg",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "audio/wav",
        "audio/mp4" | "audio/x-m4a" => "audio/mp4",
        "audio/aac" => "audio/aac",
        "audio/ogg" | "application/ogg" => "audio/ogg",
        "audio/flac" => "audio/flac",
        "audio/opus" => "audio/opus",
        _ => "application/octet-stream",
    }
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name, value).unwrap_or_else(|_| {
        tiny_http::Header::from_bytes("Content-Type", "application/octet-stream")
            .expect("valid static HTTP header")
    })
}

fn secure_headers() -> Vec<tiny_http::Header> {
    vec![
        header("Cache-Control", "private, no-store"),
        header("Referrer-Policy", "no-referrer"),
        header("X-Content-Type-Options", "nosniff"),
        header(
            "Content-Security-Policy",
            "default-src 'none'; frame-ancestors 'none'; sandbox",
        ),
        header("Connection", "close"),
    ]
}

fn text_response(request: Request, code: u16, text: &'static str) {
    let mut response = tiny_http::Response::from_string(text).with_status_code(code);
    for h in secure_headers() {
        response.add_header(h);
    }
    let _ = request.respond(response);
}

fn not_modified(value: Option<&str>, etag: &str) -> bool {
    value.is_some_and(|value| {
        value.split(',').any(|tag| {
            let tag = tag.trim();
            tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag
        })
    })
}

fn request_header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

pub(crate) fn handle(engine: &Engine, request: Request) {
    if request.headers().len() > 64 || request.url().len() > 1024 {
        return text_response(request, 400, "invalid request\n");
    }
    let authority = match engine.config.public_base
        [url::Position::BeforeHost..url::Position::AfterPort]
        .to_owned()
    {
        value if !value.is_empty() => value,
        _ => return text_response(request, 500, "unavailable\n"),
    };
    let hosts = request
        .headers()
        .iter()
        .filter(|h| h.field.equiv("Host"))
        .count();
    if hosts != 1
        || request_header(&request, "Host") != Some(authority.as_str())
        || request_header(&request, "Origin").is_some()
    {
        return text_response(request, 403, "forbidden\n");
    }
    if request.method() != &tiny_http::Method::Get && request.method() != &tiny_http::Method::Head {
        return text_response(request, 405, "method not allowed\n");
    }
    if request.url() == "/healthz" {
        return text_response(request, 200, "ok\n");
    }
    let target = request.url().to_owned();
    let parts: Vec<_> = target.split('/').collect();
    if parts.len() != 4 && parts.len() != 5 {
        return text_response(request, 404, "not found\n");
    }
    if parts.get(1) == Some(&"feeds") && parts.len() == 4 {
        let Some(feed_id) = parts[3].strip_suffix(".xml") else {
            return text_response(request, 404, "not found\n");
        };
        if !engine.authorize(feed_id, parts[2]) {
            return text_response(request, 404, "not found\n");
        }
        match engine.rewritten_feed(feed_id) {
            Ok(bytes) => {
                let etag = format!("\"{}\"", config::digest(&bytes));
                if not_modified(request_header(&request, "If-None-Match"), &etag) {
                    let mut headers = secure_headers();
                    headers.push(header("ETag", &etag));
                    let response = tiny_http::Response::new(
                        tiny_http::StatusCode(304),
                        headers,
                        io::empty(),
                        Some(0),
                        None,
                    );
                    let _ = request.respond(response);
                    return;
                }
                let mut response = tiny_http::Response::from_data(bytes);
                response.add_header(header("Content-Type", "application/rss+xml; charset=utf-8"));
                response.add_header(header("ETag", &etag));
                for h in secure_headers() {
                    response.add_header(h);
                }
                let _ = request.respond(response);
            }
            Err(_) => text_response(request, 503, "feed unavailable\n"),
        }
        return;
    }
    if parts.get(1) != Some(&"media")
        || parts.len() != 5
        || !engine.authorize(parts[3], parts[2])
        || !engine.owns_version(parts[3], parts[4])
    {
        return text_response(request, 404, "not found\n");
    }
    match engine.media(parts[4]) {
        Ok(artifact) => serve_artifact(request, artifact),
        Err(Error::Missing) => text_response(request, 410, "expired\n"),
        Err(_) => text_response(request, 503, "media unavailable\n"),
    }
}

fn serve_artifact(request: Request, artifact: store::Artifact) {
    let etag = format!("\"{}\"", artifact.digest);
    let mut headers = secure_headers();
    let mime = delivery_mime(&artifact.mime);
    headers.push(header("Content-Type", mime));
    if mime == "application/octet-stream" {
        headers.push(header("Content-Disposition", "attachment"));
    }
    headers.push(header("ETag", &etag));
    headers.push(header("Accept-Ranges", "bytes"));
    if not_modified(request_header(&request, "If-None-Match"), &etag) {
        let response = tiny_http::Response::new(
            tiny_http::StatusCode(304),
            headers,
            io::empty(),
            Some(0),
            None,
        );
        let _ = request.respond(response);
        return;
    }
    let selection = range::select(
        artifact.bytes,
        request_header(&request, "Range"),
        request_header(&request, "If-Range"),
        &etag,
    );
    let (code, start, len) = match selection {
        range::Selection::Full => (200, 0, artifact.bytes),
        range::Selection::Partial { start, len } => {
            headers.push(header(
                "Content-Range",
                &format!("bytes {}-{}/{}", start, start + len - 1, artifact.bytes),
            ));
            (206, start, len)
        }
        range::Selection::Unsatisfiable => {
            headers.push(header(
                "Content-Range",
                &format!("bytes */{}", artifact.bytes),
            ));
            let response = tiny_http::Response::new(
                tiny_http::StatusCode(416),
                headers,
                io::empty(),
                Some(0),
                None,
            );
            let _ = request.respond(response);
            return;
        }
    };
    let Ok(mut file) = File::open(&artifact.path) else {
        return text_response(request, 410, "expired\n");
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return text_response(request, 503, "unavailable\n");
    }
    let Ok(length) = usize::try_from(len) else {
        return text_response(request, 503, "unavailable\n");
    };
    let response = tiny_http::Response::new(
        tiny_http::StatusCode(code),
        headers,
        file.take(len),
        Some(length),
        None,
    );
    let _ = request.respond(response);
    drop(artifact);
}

pub fn serve_connection(engine: &Engine, stream: std::net::TcpStream) {
    if let Ok(request) = Request::read(stream) {
        handle(engine, request);
    }
}

pub fn serve(engine: Arc<Engine>) -> Result<()> {
    let server =
        Arc::new(std::net::TcpListener::bind(engine.config.listen).map_err(|_| Error::Listener)?);
    let worker_engine = Arc::clone(&engine);
    std::thread::spawn(move || {
        loop {
            let _ = worker_engine.refresh();
            let _ = worker_engine.prefetch();
            std::thread::park_timeout(Duration::from_secs(worker_engine.config.refresh_secs));
        }
    });
    let mut workers = Vec::new();
    for _ in 0..4 {
        let server = Arc::clone(&server);
        let engine = Arc::clone(&engine);
        workers.push(std::thread::spawn(move || {
            while let Ok((stream, _)) = server.accept() {
                serve_connection(&engine, stream);
            }
        }));
    }
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}
