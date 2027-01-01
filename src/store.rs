use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod tests;

const FORMAT: &[u8] = b"soundskip disposable audio cache 1\n";
const MAX_RECORDS: usize = 16_384;
const MAX_METADATA: u64 = 4096;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cache operation unavailable")]
    Unavailable,
    #[error("invalid cache identifier")]
    InvalidId,
    #[error("invalid private cache configuration")]
    InvalidConfiguration,
    #[error("cache already in use")]
    Locked,
    #[error("cache capacity exhausted")]
    Capacity,
    #[error("invalid cache contents")]
    Corrupt,
    #[error("cache I/O failed")]
    Io,
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

#[derive(Clone)]
pub struct Artifact {
    pub path: PathBuf,
    pub mime: String,
    pub bytes: u64,
    pub digest: String,
    _lease: Arc<Lease>,
}

struct Lease {
    _store: Arc<Inner>,
}

struct Inner {
    directory: PathBuf,
    max_bytes: u64,
    max_age: Duration,
    _lock: File,
    state: Mutex<State>,
    writer: Mutex<()>,
}

#[derive(Default)]
struct State {
    entries: BTreeMap<String, Entry>,
    retired: BTreeSet<String>,
    bytes: u64,
}

struct Entry {
    metadata: Metadata,
    lease: Weak<Lease>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    mime: String,
    bytes: u64,
    digest: String,
    created_secs: u64,
    created_nanos: u32,
}

impl Metadata {
    fn created(&self) -> Result<SystemTime, Error> {
        if self.created_nanos >= 1_000_000_000 {
            return Err(Error::Corrupt);
        }
        UNIX_EPOCH
            .checked_add(Duration::new(self.created_secs, self.created_nanos))
            .ok_or(Error::Corrupt)
    }

    fn expired(&self, max_age: Duration) -> bool {
        self.created()
            .ok()
            .and_then(|created| SystemTime::now().duration_since(created).ok())
            .is_none_or(|age| age >= max_age)
    }
}

impl Store {
    /// Open a dedicated private cache and hold its exclusive process lock.
    pub fn open(directory: &Path, max_bytes: u64, max_age: Duration) -> Result<Self, Error> {
        if max_bytes == 0 {
            return Err(Error::InvalidConfiguration);
        }
        private_directory(directory)?;
        let directory = fs::canonicalize(directory)?;
        let lock_path = directory.join(".lock");
        regular_if_present(&lock_path)?;
        let lock = private_options()
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(Error::Locked),
            Err(std::fs::TryLockError::Error(_)) => return Err(Error::Io),
        }
        private_file(&lock_path)?;
        initialize(&directory)?;
        let state = recover(&directory)?;
        let store = Self {
            inner: Arc::new(Inner {
                directory,
                max_bytes,
                max_age,
                _lock: lock,
                state: Mutex::new(state),
                writer: Mutex::new(()),
            }),
        };
        store.prune()?;
        {
            let state = store.state()?;
            for (id, entry) in &state.entries {
                let path = store.inner.directory.join(id).join("blob");
                let (bytes, digest) = hash_file(&path, entry.metadata.bytes)?;
                if bytes != entry.metadata.bytes || digest != entry.metadata.digest {
                    return Err(Error::Corrupt);
                }
            }
        }
        Ok(store)
    }

    /// Requires exclusive ownership, including no outstanding artifact leases.
    pub(crate) fn with_limits(
        &mut self,
        max_bytes: u64,
        max_age: Duration,
        commit: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if max_bytes == 0 || max_age.is_zero() {
            return Err(Error::InvalidConfiguration);
        }
        let inner = Arc::get_mut(&mut self.inner).ok_or(Error::Unavailable)?;
        let previous = (inner.max_bytes, inner.max_age);
        inner.max_bytes = max_bytes;
        inner.max_age = max_age;
        // Evicted cache objects are disposable even when the config commit fails.
        let result = self.prune().and_then(|()| commit());
        if result.is_err() {
            let inner = Arc::get_mut(&mut self.inner).ok_or(Error::Unavailable)?;
            (inner.max_bytes, inner.max_age) = previous;
        }
        result
    }

    pub fn get(&self, id: &str) -> Result<Option<Artifact>, Error> {
        validate_id(id)?;
        let mut state = self.state()?;
        if state.retired.contains(id) {
            return Ok(None);
        }
        let Some(entry) = state.entries.get_mut(id) else {
            return Ok(None);
        };
        if entry.metadata.expired(self.inner.max_age) {
            if entry.lease.strong_count() == 0 {
                self.retire(&mut state, id)?;
            }
            return Ok(None);
        }
        let path = self.inner.directory.join(id).join("blob");
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.len() != entry.metadata.bytes {
            return Err(Error::Corrupt);
        }
        Ok(Some(self.artifact(id, entry)))
    }

    /// The callback must bound its output and close its fresh staging file.
    pub fn put<F>(&self, id: &str, write: F) -> Result<Artifact, Error>
    where
        F: FnOnce(&Path) -> Result<String, Error>,
    {
        validate_id(id)?;
        let _writer = self.inner.writer.lock().map_err(|_| Error::Unavailable)?;
        {
            let mut state = self.state()?;
            if state.retired.contains(id) {
                return Err(Error::Unavailable);
            }
            if let Some(entry) = state.entries.get_mut(id) {
                if entry.metadata.expired(self.inner.max_age) {
                    return Err(Error::Unavailable);
                }
                return Ok(self.artifact(id, entry));
            }
            if state.entries.len() + state.retired.len() >= MAX_RECORDS {
                return Err(Error::Capacity);
            }
        }
        let mut staging = tempfile::Builder::new();
        staging.prefix(".stage-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staging.permissions(fs::Permissions::from_mode(0o700));
        }
        let stage = staging.tempdir_in(&self.inner.directory)?;
        let input = stage.path().join("input");
        let mime = write(&input)?;
        if !valid_mime(&mime) {
            return Err(Error::Unavailable);
        }
        let (bytes, digest) = freeze(&input, &stage.path().join("blob"), self.inner.max_bytes)?;
        fs::remove_file(&input)?;
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?;
        let metadata = Metadata {
            mime,
            bytes,
            digest,
            created_secs: created.as_secs(),
            created_nanos: created.subsec_nanos(),
        };
        if fs::read_dir(stage.path())?.count() != 1 {
            return Err(Error::Unavailable);
        }
        let metadata_path = stage.path().join("metadata.json");
        let mut file = private_options().create_new(true).open(&metadata_path)?;
        serde_json::to_writer(&mut file, &metadata).map_err(|_| Error::Io)?;
        file.sync_all()?;
        drop(file);
        readonly(&metadata_path)?;
        sync_directory(stage.path())?;
        let mut state = self.state()?;
        self.prune_locked(&mut state)?;
        self.make_room(&mut state, bytes)?;
        let destination = self.inner.directory.join(id);
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(Error::Corrupt);
        }
        fs::rename(stage.path(), &destination)?;
        // Track an already-renamed object even if the following durability sync fails.
        state.bytes = state.bytes.checked_add(bytes).ok_or(Error::Capacity)?;
        state.entries.insert(
            id.to_owned(),
            Entry {
                metadata,
                lease: Weak::new(),
            },
        );
        sync_directory(&self.inner.directory)?;
        let entry = state.entries.get_mut(id).ok_or(Error::Corrupt)?;
        Ok(self.artifact(id, entry))
    }

    pub fn prune(&self) -> Result<(), Error> {
        let mut state = self.state()?;
        self.prune_locked(&mut state)
    }

    /// Published resident bytes, including expired objects still held by leases.
    pub fn size(&self) -> Result<u64, Error> {
        Ok(self.state()?.bytes)
    }

    fn state(&self) -> Result<MutexGuard<'_, State>, Error> {
        self.inner.state.lock().map_err(|_| Error::Unavailable)
    }

    fn artifact(&self, id: &str, entry: &mut Entry) -> Artifact {
        let lease = entry.lease.upgrade().unwrap_or_else(|| {
            let lease = Arc::new(Lease {
                _store: Arc::clone(&self.inner),
            });
            entry.lease = Arc::downgrade(&lease);
            lease
        });
        Artifact {
            path: self.inner.directory.join(id).join("blob"),
            mime: entry.metadata.mime.clone(),
            bytes: entry.metadata.bytes,
            digest: entry.metadata.digest.clone(),
            _lease: lease,
        }
    }

    fn prune_locked(&self, state: &mut State) -> Result<(), Error> {
        let expired: Vec<_> = state
            .entries
            .iter()
            .filter(|(id, e)| {
                e.lease.strong_count() == 0
                    && (state.retired.contains(*id) || e.metadata.expired(self.inner.max_age))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.retire(state, &id)?;
        }
        self.make_room(state, 0)
    }

    fn make_room(&self, state: &mut State, extra: u64) -> Result<(), Error> {
        let allowed = self
            .inner
            .max_bytes
            .checked_sub(extra)
            .ok_or(Error::Capacity)?;
        if state.bytes <= allowed {
            return Ok(());
        }
        let mut candidates: Vec<_> = state
            .entries
            .iter()
            .filter(|(_, e)| e.lease.strong_count() == 0)
            .map(|(id, e)| {
                (
                    (e.metadata.created_secs, e.metadata.created_nanos),
                    id.clone(),
                    e.metadata.bytes,
                )
            })
            .collect();
        let reclaimable: u64 = candidates.iter().map(|(_, _, bytes)| bytes).sum();
        if state.bytes - reclaimable > allowed {
            return Err(Error::Capacity);
        }
        candidates.sort_unstable();
        for (_, id, _) in candidates {
            if state.bytes <= allowed {
                break;
            }
            self.retire(state, &id)?;
        }
        Ok(())
    }

    fn retire(&self, state: &mut State, id: &str) -> Result<(), Error> {
        let tombstone = self.inner.directory.join(format!("{id}.gone"));
        if !state.retired.contains(id) {
            let file = match private_options().create_new(true).open(&tombstone) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    private_file(&tombstone)?;
                    if fs::metadata(&tombstone)?.len() != 0 {
                        return Err(Error::Corrupt);
                    }
                    private_options().open(&tombstone)?
                }
                Err(_) => return Err(Error::Io),
            };
            file.sync_all()?;
            sync_directory(&self.inner.directory)?;
            state.retired.insert(id.to_owned());
        }
        if state.entries.contains_key(id) {
            remove_object(&self.inner.directory.join(id))?;
            if let Some(entry) = state.entries.remove(id) {
                state.bytes -= entry.metadata.bytes;
            }
            sync_directory(&self.inner.directory)?;
        }
        Ok(())
    }
}

fn initialize(directory: &Path) -> Result<(), Error> {
    let marker = directory.join(".format");
    if !marker.try_exists()? {
        for entry in fs::read_dir(directory)? {
            if entry?.file_name() != ".lock" {
                return Err(Error::InvalidConfiguration);
            }
        }
        let mut file = private_options().create_new(true).open(&marker)?;
        file.write_all(FORMAT)?;
        file.sync_all()?;
        sync_directory(directory)?;
    }
    private_file(&marker)?;
    let mut bytes = Vec::new();
    File::open(marker)?.take(128).read_to_end(&mut bytes)?;
    if bytes != FORMAT {
        return Err(Error::Corrupt);
    }
    Ok(())
}

fn recover(directory: &Path) -> Result<State, Error> {
    let mut state = State::default();
    let mut objects = Vec::new();
    let mut stages = Vec::new();
    let mut count = 0;
    for entry in fs::read_dir(directory)? {
        count += 1;
        if count > MAX_RECORDS * 2 + 4 {
            return Err(Error::Capacity);
        }
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Error::Corrupt)?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(Error::Corrupt);
        }
        if name == ".lock" || name == ".format" {
            if !kind.is_file() {
                return Err(Error::Corrupt);
            }
        } else if name.starts_with(".stage-") && kind.is_dir() {
            stages.push(entry.path());
        } else if let Some(id) = name.strip_suffix(".gone") {
            validate_id(id).map_err(|_| Error::Corrupt)?;
            private_file(&entry.path())?;
            if !kind.is_file() || entry.metadata()?.len() != 0 {
                return Err(Error::Corrupt);
            }
            state.retired.insert(id.to_owned());
        } else if valid_id(&name) && kind.is_dir() {
            objects.push((name, entry.path()));
        } else {
            return Err(Error::Corrupt);
        }
    }
    if objects.len() + state.retired.len() > MAX_RECORDS * 2 {
        return Err(Error::Capacity);
    }
    for (id, path) in objects {
        if state.retired.contains(&id) {
            remove_object(&path)?;
            continue;
        }
        private_directory(&path)?;
        let mut names = BTreeSet::new();
        for child in fs::read_dir(&path)? {
            names.insert(child?.file_name());
            if names.len() > 2 {
                return Err(Error::Corrupt);
            }
        }
        if names
            != ["blob".into(), "metadata.json".into()]
                .into_iter()
                .collect()
        {
            return Err(Error::Corrupt);
        }
        let metadata_path = path.join("metadata.json");
        private_file(&metadata_path)?;
        if fs::metadata(&metadata_path)?.len() > MAX_METADATA {
            return Err(Error::Corrupt);
        }
        let metadata: Metadata =
            serde_json::from_reader(File::open(metadata_path)?).map_err(|_| Error::Corrupt)?;
        if !valid_mime(&metadata.mime) || !valid_id(&metadata.digest) {
            return Err(Error::Corrupt);
        }
        metadata.created()?;
        let blob = path.join("blob");
        private_file(&blob)?;
        if fs::metadata(&blob)?.len() != metadata.bytes {
            return Err(Error::Corrupt);
        }
        readonly(&blob)?;
        state.bytes = state
            .bytes
            .checked_add(metadata.bytes)
            .ok_or(Error::Corrupt)?;
        state.entries.insert(
            id,
            Entry {
                metadata,
                lease: Weak::new(),
            },
        );
    }
    if state.entries.len() + state.retired.len() > MAX_RECORDS {
        return Err(Error::Capacity);
    }
    for stage in stages {
        fs::remove_dir_all(stage)?;
    }
    sync_directory(directory)?;
    Ok(state)
}

fn freeze(input: &Path, blob: &Path, max_bytes: u64) -> Result<(u64, String), Error> {
    let input_metadata = fs::symlink_metadata(input)?;
    if !input_metadata.is_file() {
        return Err(Error::Unavailable);
    }
    if input_metadata.len() > max_bytes {
        return Err(Error::Capacity);
    }
    let mut output = private_options().create_new(true).open(blob)?;
    let mut input = File::open(input)?;
    let result = transfer(&mut input, &mut output, max_bytes)?;
    output.sync_all()?;
    drop(output);
    readonly(blob)?;
    Ok(result)
}

fn hash_file(path: &Path, max_bytes: u64) -> Result<(u64, String), Error> {
    transfer(&mut File::open(path)?, &mut std::io::sink(), max_bytes)
}

fn transfer(
    input: &mut File,
    output: &mut dyn Write,
    max_bytes: u64,
) -> Result<(u64, String), Error> {
    let mut digest = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let cap = usize::try_from(max_bytes.saturating_sub(total).min(buffer.len() as u64))
            .map_err(|_| Error::Capacity)?;
        if cap == 0 {
            if input.read(&mut buffer[..1])? != 0 {
                return Err(Error::Capacity);
            }
            break;
        }
        let n = input.read(&mut buffer[..cap])?;
        if n == 0 {
            break;
        }
        output.write_all(&buffer[..n])?;
        digest.update(&buffer[..n]);
        total += n as u64;
    }
    let hex = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((total, hex))
}

fn validate_id(id: &str) -> Result<(), Error> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(Error::InvalidId)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_mime(mime: &str) -> bool {
    if mime.len() > 128 || !mime.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return false;
    }
    let essence = mime.split(';').next().unwrap_or("");
    let Some((kind, subtype)) = essence.split_once('/') else {
        return false;
    };
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    token(kind) && token(subtype)
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn private_directory(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(Error::InvalidConfiguration);
            }
            private_permissions(&metadata)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path)?;
        }
        Err(_) => return Err(Error::Io),
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(Error::Corrupt);
    }
    private_permissions(&metadata)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(Error::Corrupt);
        }
    }
    Ok(())
}

fn private_permissions(metadata: &fs::Metadata) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::InvalidConfiguration);
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;
    Ok(())
}

fn regular_if_present(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => private_file(path),
        Ok(_) => Err(Error::Corrupt),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Error::Io),
    }
}

fn readonly(path: &Path) -> Result<(), Error> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

fn remove_object(path: &Path) -> Result<(), Error> {
    // Windows cannot unlink read-only files; only known cache children are changed.
    #[cfg(windows)]
    for name in ["blob", "metadata.json"] {
        let child = path.join(name);
        if let Ok(metadata) = fs::symlink_metadata(&child)
            && metadata.is_file()
        {
            let mut permissions = metadata.permissions();
            permissions.set_readonly(false);
            fs::set_permissions(child, permissions)?;
        }
    }
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Error::Io),
    }
}

fn sync_directory(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
