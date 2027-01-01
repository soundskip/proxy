use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use url::Url;

const PRIVATE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const MAX_MEDIA_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_FEED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_AGE_SECS: u64 = 365 * 24 * 60 * 60;
const MAX_REFRESH_SECS: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid configuration")]
    InvalidConfig,
    #[error("private path is not secure")]
    Private,
    #[error("private file could not be read")]
    Read,
    #[error("invalid private data")]
    InvalidData,
    #[error("private file exceeds size limit")]
    TooLarge,
    #[error("private file could not be saved")]
    Write,
    #[error("secure randomness is unavailable")]
    Random,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "ConfigData")]
pub struct Config {
    pub version: u32,
    pub listen: SocketAddr,
    pub public_base: Url,
    pub data_dir: PathBuf,
    pub max_cache_bytes: u64,
    pub max_age_secs: u64,
    pub max_feed_bytes: u64,
    pub max_media_bytes: u64,
    pub refresh_secs: u64,
    pub allow_mp3_reencode: bool,
    pub community_server: Option<String>,
    pub feeds: Vec<FeedConfig>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "FeedData")]
pub struct FeedConfig {
    pub id: String,
    pub capability: String,
    pub url: String,
    pub authorization: Option<String>,
    pub public: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigData {
    version: u32,
    listen: String,
    public_base: String,
    data_dir: PathBuf,
    max_cache_bytes: u64,
    max_age_secs: u64,
    max_feed_bytes: u64,
    max_media_bytes: u64,
    refresh_secs: u64,
    allow_mp3_reencode: bool,
    community_server: Option<String>,
    feeds: Vec<FeedConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedData {
    id: String,
    capability: String,
    url: String,
    authorization: Option<String>,
    public: bool,
}

impl TryFrom<ConfigData> for Config {
    type Error = Error;

    fn try_from(value: ConfigData) -> Result<Self, Error> {
        base_url(&value.public_base)?;
        let config = Self {
            version: value.version,
            listen: value.listen.parse().map_err(|_| Error::InvalidConfig)?,
            public_base: checked_url(&value.public_base)?,
            data_dir: value.data_dir,
            max_cache_bytes: value.max_cache_bytes,
            max_age_secs: value.max_age_secs,
            max_feed_bytes: value.max_feed_bytes,
            max_media_bytes: value.max_media_bytes,
            refresh_secs: value.refresh_secs,
            allow_mp3_reencode: value.allow_mp3_reencode,
            community_server: value.community_server,
            feeds: value.feeds,
        };
        config.validate()?;
        Ok(config)
    }
}

impl TryFrom<FeedData> for FeedConfig {
    type Error = Error;

    fn try_from(value: FeedData) -> Result<Self, Error> {
        let feed = Self {
            id: value.id,
            capability: value.capability,
            url: value.url,
            authorization: value.authorization,
            public: value.public,
        };
        feed.validate()?;
        Ok(feed)
    }
}

impl Config {
    pub fn new(config_path: &Path) -> Result<Self, Error> {
        if config_path.file_name().is_none() {
            return Err(Error::InvalidConfig);
        }
        let absolute = std::path::absolute(config_path).map_err(|_| Error::InvalidConfig)?;
        let config = Self {
            version: 1,
            listen: "127.0.0.1:8787".parse().map_err(|_| Error::InvalidConfig)?,
            public_base: checked_url("http://127.0.0.1:8787")?,
            data_dir: absolute.parent().ok_or(Error::InvalidConfig)?.join("data"),
            max_cache_bytes: 1024 * 1024 * 1024,
            max_age_secs: 604800,
            max_feed_bytes: 2097152,
            max_media_bytes: 268435456,
            refresh_secs: 1800,
            allow_mp3_reencode: false,
            community_server: None,
            feeds: Vec::new(),
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.version != 1
            || self.listen.port() == 0
            || !self.data_dir.is_absolute()
            || !(1..=MAX_CACHE_BYTES).contains(&self.max_cache_bytes)
            || !(1..=MAX_AGE_SECS).contains(&self.max_age_secs)
            || !(1..=MAX_FEED_BYTES).contains(&self.max_feed_bytes)
            || !(1..=MAX_MEDIA_BYTES).contains(&self.max_media_bytes)
            || self.max_media_bytes > self.max_cache_bytes
            || !(30..=MAX_REFRESH_SECS).contains(&self.refresh_secs)
            || self.feeds.len() > 64
        {
            return Err(Error::InvalidConfig);
        }
        base_url(self.public_base.as_str())?;
        if let Some(server) = &self.community_server {
            base_url(server)?;
        }
        let mut ids = HashSet::new();
        let mut capabilities = HashSet::new();
        for feed in &self.feeds {
            feed.validate()?;
            if !ids.insert(&feed.id) || !capabilities.insert(&feed.capability) {
                return Err(Error::InvalidConfig);
            }
        }
        Ok(())
    }
}

impl FeedConfig {
    fn validate(&self) -> Result<(), Error> {
        if !valid_id(&self.id) || !valid_id(&self.capability) {
            return Err(Error::InvalidConfig);
        }
        let url = checked_url(&self.url)?;
        if url.scheme() != "https" || url.fragment().is_some() {
            return Err(Error::InvalidConfig);
        }
        if let Some(authorization) = &self.authorization
            && (authorization.is_empty()
                || authorization.len() > 8192
                || !authorization
                    .bytes()
                    .all(|byte| (0x20..=0x7e).contains(&byte)))
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

fn checked_url(value: &str) -> Result<Url, Error> {
    if value.len() > 16384
        || value
            .bytes()
            .any(|byte| byte <= b' ' || byte == 0x7f || byte == b'\\')
    {
        return Err(Error::InvalidConfig);
    }
    let url = Url::parse(value).map_err(|_| Error::InvalidConfig)?;
    let authority = value
        .split_once("://")
        .ok_or(Error::InvalidConfig)?
        .1
        .split(['/', '?', '#'])
        .next()
        .ok_or(Error::InvalidConfig)?;
    if url.host_str().is_none()
        || authority.is_empty()
        || authority.contains('@')
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidConfig);
    }
    Ok(url)
}

fn base_url(value: &str) -> Result<(), Error> {
    let url = checked_url(value)?;
    let authority_and_path = value.split_once("://").ok_or(Error::InvalidConfig)?.1;
    let suffix = authority_and_path
        .find('/')
        .map(|index| &authority_and_path[index..])
        .unwrap_or("");
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(suffix, "" | "/")
        || url.path() != "/"
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

pub fn load(path: &Path) -> Result<Config, Error> {
    read_private(path)
}

pub fn save(path: &Path, config: &Config) -> Result<(), Error> {
    config.validate()?;
    let bytes = serde_json::to_vec_pretty(config).map_err(|_| Error::InvalidData)?;
    if bytes.len() as u64 > PRIVATE_BYTES {
        return Err(Error::TooLarge);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    private_dir(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => check_file(&metadata)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Error::Write),
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::Write)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| Error::Write)?;
    }
    temporary.write_all(&bytes).map_err(|_| Error::Write)?;
    temporary.as_file().sync_all().map_err(|_| Error::Write)?;
    temporary.persist(path).map_err(|_| Error::Write)?;
    #[cfg(unix)]
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| Error::Write)?;
    Ok(())
}

pub fn read_private<T: DeserializeOwned>(path: &Path) -> Result<T, Error> {
    read_private_limit(path, PRIVATE_BYTES)
}

pub fn read_private_limit<T: DeserializeOwned>(path: &Path, max_bytes: u64) -> Result<T, Error> {
    let read_limit = max_bytes.checked_add(1).ok_or(Error::TooLarge)?;
    if max_bytes == 0 {
        return Err(Error::TooLarge);
    }
    let before = fs::symlink_metadata(path).map_err(|_| Error::Read)?;
    check_file(&before)?;
    if before.len() > max_bytes {
        return Err(Error::TooLarge);
    }
    let file = File::open(path).map_err(|_| Error::Read)?;
    let opened = file.metadata().map_err(|_| Error::Read)?;
    check_file(&opened)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev() || before.ino() != opened.ino() {
            return Err(Error::Private);
        }
    }
    let after = fs::symlink_metadata(path).map_err(|_| Error::Read)?;
    check_file(&after)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if after.dev() != opened.dev() || after.ino() != opened.ino() {
            return Err(Error::Private);
        }
    }
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Read)?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::TooLarge);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)
}

fn check_file(metadata: &Metadata) -> Result<(), Error> {
    if !metadata.file_type().is_file() {
        return Err(Error::Private);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            return Err(Error::Private);
        }
    }
    Ok(())
}

pub fn token() -> Result<String, Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Random)?;
    Ok(hex(&bytes))
}

pub fn private_dir(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path).map_err(|_| Error::Private)?;
        }
        Err(_) => return Err(Error::Private),
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| Error::Private)?;
    if !metadata.file_type().is_dir() {
        return Err(Error::Private);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o7077 != 0 {
            return Err(Error::Private);
        }
    }
    Ok(())
}

pub fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn valid_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        result.push(HEX[(byte >> 4) as usize] as char);
        result.push(HEX[(byte & 15) as usize] as char);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn config() -> Config {
        Config::new(&std::env::current_dir().unwrap().join("config.json")).unwrap()
    }

    fn private_config_path(directory: &Path) -> PathBuf {
        let private = directory.join("private");
        private_dir(&private).unwrap();
        private.join("config.json")
    }

    fn feed() -> FeedConfig {
        FeedConfig {
            id: "a".repeat(64),
            capability: "b".repeat(64),
            url: "https://feeds.example.test/private?token=source-secret".into(),
            authorization: Some("Bearer authorization-secret".into()),
            public: false,
        }
    }

    #[test]
    fn defaults_are_local_explicit_and_absolute() {
        let config = Config::new(Path::new("config.json")).unwrap();
        assert_eq!(config.version, 1);
        assert_eq!(config.listen.to_string(), "127.0.0.1:8787");
        assert_eq!(config.public_base.as_str(), "http://127.0.0.1:8787/");
        assert_eq!(
            config.data_dir,
            std::env::current_dir().unwrap().join("data")
        );
        assert_eq!(config.max_cache_bytes, 1073741824);
        assert_eq!(config.max_age_secs, 604800);
        assert_eq!(config.max_feed_bytes, 2097152);
        assert_eq!(config.max_media_bytes, 268435456);
        assert_eq!(config.refresh_secs, 1800);
        assert!(!config.allow_mp3_reencode);
        assert!(config.community_server.is_none());
        assert!(config.feeds.is_empty());
    }

    #[test]
    fn listen_requires_numeric_address_but_permits_explicit_exposure() {
        for listen in ["127.0.0.1:8787", "[::1]:8787", "0.0.0.0:8787", "[::]:8787"] {
            let mut config = config();
            config.listen = listen.parse().unwrap();
            assert!(config.validate().is_ok());
        }
        for listen in [
            "localhost:8787",
            "127.0.0.1",
            ":8787",
            "127.0.0.1:0",
            "http://127.0.0.1:8787",
        ] {
            let mut config = serde_json::to_value(config()).unwrap();
            config["listen"] = json!(listen);
            assert!(serde_json::from_value::<Config>(config).is_err());
        }
    }

    #[test]
    fn public_base_is_an_http_origin_without_secrets_or_path() {
        for base in [
            "http://127.0.0.1:8787",
            "https://proxy.example.test/",
            "http://[::1]:8787/",
        ] {
            let mut config = config();
            config.public_base = base.parse().unwrap();
            assert!(config.validate().is_ok());
        }
        for base in [
            "file:///private",
            "ftp://example.test/",
            "https://user:secret@example.test",
            "https://@example.test",
            "https://example.test/path",
            "https://example.test/path/..",
            "https://example.test//",
            "https://example.test?secret=token",
            "https://example.test?",
            "https://example.test/#secret",
            "https://example.test/#",
            "https://example.test\\path",
            " https://example.test",
            "https:///example.test/",
        ] {
            let mut config = serde_json::to_value(config()).unwrap();
            config["public_base"] = json!(base);
            assert!(
                serde_json::from_value::<Config>(config).is_err(),
                "accepted invalid origin"
            );
        }
    }

    #[test]
    fn feed_deserialization_validates_url_ids_and_headers() {
        let valid = serde_json::to_value(feed()).unwrap();
        assert!(serde_json::from_value::<FeedConfig>(valid.clone()).is_ok());
        for url in [
            "http://example.test/feed",
            "https://user:secret@example.test/feed",
            "https://@example.test/feed",
            "https://example.test/feed#fragment",
            "https:///example.test",
            "not a URL",
        ] {
            let mut invalid = valid.clone();
            invalid["url"] = json!(url);
            assert!(serde_json::from_value::<FeedConfig>(invalid).is_err());
        }
        for field in ["id", "capability"] {
            for id in [
                "A".repeat(64),
                "g".repeat(64),
                "a".repeat(63),
                "a/".repeat(32),
            ] {
                let mut invalid = valid.clone();
                invalid[field] = json!(id);
                assert!(serde_json::from_value::<FeedConfig>(invalid).is_err());
            }
        }
        for authorization in [
            "",
            "Bearer secret\r\nInjected: yes",
            "Bearer secret\0",
            "Bearer\tsecret",
        ] {
            let mut invalid = valid.clone();
            invalid["authorization"] = json!(authorization);
            assert!(serde_json::from_value::<FeedConfig>(invalid).is_err());
        }
        let mut unknown = valid;
        unknown["unexpected"] = json!(true);
        assert!(serde_json::from_value::<FeedConfig>(unknown).is_err());
    }

    #[test]
    fn config_deserialization_enforces_limits_and_unique_ids_and_capabilities() {
        let valid = serde_json::to_value(config()).unwrap();
        for (field, value) in [
            ("version", 2),
            ("max_cache_bytes", 0),
            ("max_cache_bytes", MAX_CACHE_BYTES + 1),
            ("max_age_secs", 0),
            ("max_age_secs", MAX_AGE_SECS + 1),
            ("max_feed_bytes", 0),
            ("max_feed_bytes", MAX_FEED_BYTES + 1),
            ("max_media_bytes", 0),
            ("max_media_bytes", MAX_MEDIA_BYTES + 1),
            ("refresh_secs", 29),
            ("refresh_secs", MAX_REFRESH_SECS + 1),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = json!(value);
            assert!(serde_json::from_value::<Config>(invalid).is_err());
        }
        let mut invalid = valid.clone();
        invalid["data_dir"] = json!("relative/path");
        assert!(serde_json::from_value::<Config>(invalid).is_err());
        let mut invalid = valid.clone();
        invalid["max_cache_bytes"] = json!(1);
        assert!(serde_json::from_value::<Config>(invalid).is_err());
        let mut unknown = valid;
        unknown["unexpected"] = json!(true);
        assert!(serde_json::from_value::<Config>(unknown).is_err());
        let mut config = config();
        config.feeds = vec![feed(), feed()];
        assert!(config.validate().is_err());
        config.feeds[1].id = "c".repeat(64);
        assert!(config.validate().is_err());
        config.feeds[1].capability = "d".repeat(64);
        assert!(config.validate().is_ok());
        config.feeds[1].id = config.feeds[0].id.clone();
        assert!(config.validate().is_err());
    }

    #[test]
    fn private_roundtrip_preserves_secrets_and_atomic_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = private_config_path(directory.path());
        let mut config = Config::new(&path).unwrap();
        config.feeds.push(feed());
        save(&path, &config).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(&config).unwrap()
        );
        config.feeds[0].capability = "c".repeat(64);
        config.feeds[0].authorization = None;
        save(&path, &config).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.feeds[0].capability, "c".repeat(64));
        assert!(loaded.feeds[0].authorization.is_none());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn private_roundtrip_preserves_exact_publisher_url_text() {
        let directory = tempfile::tempdir().unwrap();
        let path = private_config_path(directory.path());
        let mut config = Config::new(&path).unwrap();
        let mut source = feed();
        source.url = "https://EXAMPLE.test:443/feed.xml".into();
        config.feeds.push(source);
        save(&path, &config).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.feeds[0].url, "https://EXAMPLE.test:443/feed.xml");
        let encoded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            encoded["feeds"][0]["url"],
            "https://EXAMPLE.test:443/feed.xml"
        );
    }

    #[test]
    fn private_read_limit_is_explicit_and_cannot_overflow() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"{}").unwrap();
        assert!(read_private_limit::<Value>(file.path(), 2).is_ok());
        for max_bytes in [0, 1, u64::MAX] {
            assert!(matches!(
                read_private_limit::<Value>(file.path(), max_bytes),
                Err(Error::TooLarge)
            ));
        }
        file.as_file().set_len(0).unwrap();
        std::io::Seek::rewind(file.as_file_mut()).unwrap();
        file.write_all(&vec![b' '; PRIVATE_BYTES as usize]).unwrap();
        file.write_all(b"{}").unwrap();
        assert!(matches!(
            read_private::<Value>(file.path()),
            Err(Error::TooLarge)
        ));
        assert!(read_private_limit::<Value>(file.path(), 16 * 1024 * 1024).is_ok());
    }

    #[test]
    fn invalid_save_leaves_existing_file_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = private_config_path(directory.path());
        let mut config = Config::new(&path).unwrap();
        save(&path, &config).unwrap();
        let original = fs::read(&path).unwrap();
        config.feeds.push(feed());
        config.feeds[0].url = "http://user:secret@example.test".into();
        let error = save(&path, &config).unwrap_err();
        assert_eq!(error.to_string(), "invalid configuration");
        assert_eq!(format!("{error:?}"), "InvalidConfig");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn private_reads_are_bounded_and_errors_redacted() {
        let directory = tempfile::tempdir().unwrap();
        let mut file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        file.write_all(b"{\"password\":\"do-not-leak-this\"")
            .unwrap();
        let error = read_private::<Value>(file.path()).unwrap_err();
        assert_eq!(error.to_string(), "invalid private data");
        assert!(!format!("{error:?}").contains("do-not-leak"));
        file.as_file().set_len(0).unwrap();
        std::io::Seek::rewind(file.as_file_mut()).unwrap();
        file.write_all(&vec![b' '; PRIVATE_BYTES as usize - 2])
            .unwrap();
        file.write_all(b"{}").unwrap();
        assert!(read_private::<Value>(file.path()).is_ok());
        file.as_file().set_len(PRIVATE_BYTES + 1).unwrap();
        assert!(matches!(
            read_private::<Value>(file.path()),
            Err(Error::TooLarge)
        ));
        assert!(matches!(
            read_private::<Value>(directory.path()),
            Err(Error::Private)
        ));
        assert_eq!(
            read_private::<Value>(&directory.path().join("secret-path"))
                .unwrap_err()
                .to_string(),
            "private file could not be read"
        );
    }

    #[test]
    fn tokens_ids_and_digests_are_lowercase_hex() {
        let first = token().unwrap();
        let second = token().unwrap();
        assert!(valid_id(&first));
        assert!(valid_id(&second));
        assert_ne!(first, second);
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(!valid_id(&"A".repeat(64)));
        assert!(!valid_id(&"é".repeat(32)));
        assert!(!valid_id(&"a".repeat(65)));
    }

    #[cfg(unix)]
    #[test]
    fn unix_private_modes_and_symlinks_are_enforced() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("nested/private");
        private_dir(&private).unwrap();
        assert_eq!(
            fs::metadata(&private).unwrap().permissions().mode() & 0o7777,
            0o700
        );
        assert_eq!(
            fs::metadata(private.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o700
        );
        let path = private.join("config.json");
        let config = Config::new(&path).unwrap();
        save(&path, &config).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        let link = private.join("link.json");
        symlink(&path, &link).unwrap();
        assert!(matches!(load(&link), Err(Error::Private)));
        assert!(matches!(save(&link, &config), Err(Error::Private)));
        let directory_link = directory.path().join("directory-link");
        symlink(&private, &directory_link).unwrap();
        assert!(matches!(private_dir(&directory_link), Err(Error::Private)));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(load(&path), Err(Error::Private)));
        assert!(matches!(save(&path, &config), Err(Error::Private)));
        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(private_dir(&private), Err(Error::Private)));
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
