//! Local review uses immutable snapshots; only separately confirmed metadata is sent.

use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use soundskip::{
    Manifest, PcmAudio,
    client::{
        self, Client, Credential, EpisodeKey, Lookup, ServerUrl, Transport, http::HttpTransport,
    },
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;

pub(crate) mod web;

const MAX_AUDIO: u64 = 128 * 1024 * 1024;
const MAX_LOCAL_JSON: u64 = 2 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum Error {
    #[error("local file unavailable or exceeds limit")]
    File,
    #[error("invalid local review document")]
    Document,
    #[error("unsupported or invalid original audio")]
    Audio,
    #[error("original file digest does not match review")]
    Digest,
    #[error(
        "community operation failed; a dispatched write may have been accepted; retain the review for an explicit retry"
    )]
    Community,
    #[error("explicit public-source, invitation, rights, and review confirmation required")]
    Confirmation,
    #[error("credential must be a private regular file or bounded stdin token")]
    Credential,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    Pcm8kSamples,
    Mp3EncodedFrames,
}

#[derive(Clone, Serialize)]
pub struct Interval {
    pub start_ms: u32,
    pub end_ms: u32,
}

#[derive(Clone, Serialize)]
pub struct Proposal {
    pub public_key: String,
    pub source_digest: String,
    pub clock: Clock,
    pub intervals: Vec<Interval>,
}

#[derive(Clone, Args)]
pub struct CommunityArgs {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Clone, Subcommand)]
pub enum Command {
    /// Derive identity locally from exact public publisher strings.
    Identify {
        #[arg(long, value_enum)]
        kind: IdentityKind,
        #[arg(long)]
        podcast: String,
        #[arg(long)]
        episode_guid: String,
        #[arg(long)]
        public_source: bool,
    },
    /// Mark a reviewed original; MP3 boundaries use encoded frame time, not decoded playback.
    Mark {
        #[command(flatten)]
        source: SourceArgs,
        #[arg(long, value_enum)]
        clock: Clock,
        #[arg(long)]
        start_ms: u32,
        #[arg(long)]
        end_ms: u32,
        #[arg(long)]
        output: PathBuf,
    },
    /// Verify a local mark against the same original and show candidate intervals.
    Verify {
        #[arg(long)]
        original: PathBuf,
        #[arg(long)]
        mark: PathBuf,
    },
    /// Fresh public lookup; candidates never authorize an edit.
    Lookup {
        #[command(flatten)]
        source: SourceArgs,
        #[arg(long)]
        server: String,
    },
    /// Prepare an invited submission for review; sends nothing.
    Submit {
        #[arg(long)]
        original: PathBuf,
        #[arg(long)]
        mark: PathBuf,
        #[arg(long)]
        server: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Prepare a vote for review; sends nothing.
    Vote {
        #[command(flatten)]
        source: SourceArgs,
        #[arg(long)]
        server: String,
        #[arg(long)]
        observation: String,
        #[arg(long, value_enum)]
        value: VoteValue,
        #[arg(long)]
        output: PathBuf,
    },
    /// Prepare a report for review; sends nothing.
    Report {
        #[command(flatten)]
        source: SourceArgs,
        #[arg(long)]
        server: String,
        #[arg(long)]
        observation: String,
        #[arg(long, value_enum)]
        reason: Reason,
        #[arg(long)]
        output: PathBuf,
    },
    /// Show exact outbound metadata, destination, and confirmation digest locally.
    Review {
        #[arg(long)]
        pending: PathBuf,
    },
    /// Send only the separately reviewed operation. No automatic retries.
    Send {
        #[arg(long)]
        original: PathBuf,
        #[arg(long)]
        pending: PathBuf,
        #[arg(long)]
        confirm: String,
        /// Token only, without Bearer prefix. Use '-' for stdin.
        #[arg(long)]
        credential_file: PathBuf,
        #[arg(long)]
        public_source: bool,
        #[arg(long)]
        invited: bool,
        #[arg(long)]
        rights_confirmed: bool,
    },
}

#[derive(Clone, Args)]
pub struct SourceArgs {
    #[arg(long)]
    pub original: PathBuf,
    #[arg(long)]
    pub public_key: String,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum IdentityKind {
    Guid,
    Feed,
}
#[derive(Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum VoteValue {
    Positive,
    Negative,
}
#[derive(Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Incorrect,
    Privacy,
    Abuse,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    source_digest: String,
    clock: Clock,
    document: Manifest,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u32,
    server: String,
    public_key: String,
    source_digest: String,
    action: Action,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Submit {
        idempotency_key: String,
        mark: Mark,
    },
    Vote {
        observation: String,
        value: VoteValue,
    },
    Report {
        observation: String,
        reason: Reason,
    },
}

struct Original {
    bytes: Vec<u8>,
    digest: String,
}
impl Original {
    fn open(path: &Path) -> Result<Self, Error> {
        let bytes = bounded_file(path, MAX_AUDIO)?;
        let digest = hash(&bytes);
        Ok(Self { bytes, digest })
    }
    fn pcm(&self) -> Result<PcmAudio, Error> {
        let mut reader =
            hound::WavReader::new(std::io::Cursor::new(&self.bytes)).map_err(|_| Error::Audio)?;
        let spec = reader.spec();
        if spec.channels != 1
            || spec.sample_rate != 8000
            || spec.bits_per_sample != 16
            || spec.sample_format != hound::SampleFormat::Int
        {
            return Err(Error::Audio);
        }
        let samples: Result<Vec<i16>, _> = reader.samples().collect();
        Ok(PcmAudio::from_samples(&samples.map_err(|_| Error::Audio)?))
    }
    fn mp3(&self) -> Result<soundskip::mp3::Mp3Audio, Error> {
        soundskip::mp3::Mp3Audio::from_bytes(&self.bytes).map_err(|_| Error::Audio)
    }
    fn resolve(
        &self,
        key: &str,
        document: &Manifest,
        expected: Option<Clock>,
    ) -> Result<Proposal, Error> {
        EpisodeKey::new(key).map_err(|_| Error::Document)?;
        document.validate().map_err(|_| Error::Document)?;
        if document.version != 1 || document.episode_key != key {
            return Err(Error::Document);
        }
        let clock = match document.segments.first().map(|s| s.algorithm.as_str()) {
            Some(soundskip::ALGORITHM) => Clock::Pcm8kSamples,
            Some(soundskip::MP3_ALGORITHM) => Clock::Mp3EncodedFrames,
            _ => return Err(Error::Document),
        };
        if expected.is_some_and(|value| value != clock) {
            return Err(Error::Document);
        }
        let resolution = match clock {
            Clock::Pcm8kSamples => soundskip::resolve(&self.pcm()?, key, document),
            Clock::Mp3EncodedFrames => soundskip::mp3::resolve(&self.mp3()?, key, document),
        }
        .map_err(|_| Error::Audio)?;
        Ok(Proposal {
            public_key: key.into(),
            source_digest: self.digest.clone(),
            clock,
            intervals: resolution
                .segments
                .into_iter()
                .map(|s| Interval {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                })
                .collect(),
        })
    }
}

/// The administrator must explicitly choose a public key and trusted metadata server.
pub fn lookup(server: &str, key: &str, original: &Path) -> Result<Option<Proposal>, Error> {
    lookup_with(server, key, original, HttpTransport::new())
}
fn lookup_with<T: Transport>(
    server: &str,
    key: &str,
    original: &Path,
    transport: T,
) -> Result<Option<Proposal>, Error> {
    let key = EpisodeKey::new(key).map_err(|_| Error::Document)?;
    let mut client = Client::new(
        ServerUrl::new(server).map_err(|_| Error::Document)?,
        transport,
    );
    let original = Original::open(original)?;
    match client.lookup(&key).map_err(|_| Error::Community)? {
        Lookup::NotFound => Ok(None),
        Lookup::Found(document) if document.segments.is_empty() => Ok(None),
        Lookup::Found(document) => original.resolve(key.as_str(), &document, None).map(Some),
    }
}

pub fn run(args: CommunityArgs) -> Result<(), Error> {
    match args.command {
        Command::Identify {
            kind,
            podcast,
            episode_guid,
            public_source,
        } => {
            if !public_source {
                return Err(Error::Confirmation);
            }
            let identity = client::identify(
                match kind {
                    IdentityKind::Guid => client::PodcastKind::Guid,
                    IdentityKind::Feed => client::PodcastKind::Feed,
                },
                &podcast,
                &episode_guid,
            )
            .map_err(|_| Error::Document)?;
            print_json(
                &serde_json::json!({"podcast_key": identity.podcast_key, "public_key": identity.episode_key}),
            )
        }
        Command::Mark {
            source,
            clock,
            start_ms,
            end_ms,
            output,
        } => {
            EpisodeKey::new(&source.public_key).map_err(|_| Error::Document)?;
            let original = Original::open(&source.original)?;
            let document = match clock {
                Clock::Pcm8kSamples => {
                    soundskip::mark_pcm_v1(&original.pcm()?, &source.public_key, start_ms, end_ms)
                }
                Clock::Mp3EncodedFrames => {
                    soundskip::mp3::mark(&original.mp3()?, &source.public_key, start_ms, end_ms)
                }
            }
            .map_err(|_| Error::Audio)?;
            original.resolve(&source.public_key, &document, Some(clock))?;
            write_private(
                &output,
                &Mark {
                    source_digest: original.digest,
                    clock,
                    document,
                },
            )
        }
        Command::Verify { original, mark } => {
            let mark: Mark = read_json(&mark)?;
            print_json(&verify_mark(&Original::open(&original)?, &mark)?)
        }
        Command::Lookup { source, server } => {
            print_json(&lookup(&server, &source.public_key, &source.original)?)
        }
        Command::Submit {
            original,
            mark,
            server,
            output,
        } => {
            let original = Original::open(&original)?;
            let mark: Mark = read_json(&mark)?;
            verify_mark(&original, &mark)?;
            let public_key = mark.document.episode_key.clone();
            let mut random = [0u8; 32];
            getrandom::fill(&mut random).map_err(|_| Error::File)?;
            prepare(
                &output,
                &server,
                public_key,
                original.digest,
                Action::Submit {
                    idempotency_key: hash(&random),
                    mark,
                },
            )
        }
        Command::Vote {
            source,
            server,
            observation,
            value,
            output,
        } => {
            let original = Original::open(&source.original)?;
            prepare(
                &output,
                &server,
                source.public_key,
                original.digest,
                Action::Vote { observation, value },
            )
        }
        Command::Report {
            source,
            server,
            observation,
            reason,
            output,
        } => {
            let original = Original::open(&source.original)?;
            prepare(
                &output,
                &server,
                source.public_key,
                original.digest,
                Action::Report {
                    observation,
                    reason,
                },
            )
        }
        Command::Review { pending } => {
            let pending: Pending = read_json(&pending)?;
            pending.validate()?;
            print_json(
                &serde_json::json!({"server":pending.server,"endpoint":pending.endpoint(),"body":pending.body(),"confirmation":pending.confirmation()?,"local_source_digest":pending.source_digest,"public_key":pending.public_key}),
            )
        }
        Command::Send {
            original,
            pending,
            confirm,
            credential_file,
            public_source,
            invited,
            rights_confirmed,
        } => {
            if !(public_source && invited && rights_confirmed) {
                return Err(Error::Confirmation);
            }
            let pending: Pending = read_json(&pending)?;
            pending.validate()?;
            if pending.confirmation()? != confirm {
                return Err(Error::Confirmation);
            }
            let original = Original::open(&original)?;
            if original.digest != pending.source_digest {
                return Err(Error::Digest);
            }
            if let Action::Submit { mark, .. } = &pending.action {
                verify_mark(&original, mark)?;
            }
            let credential = credential(&credential_file, &pending.server)?;
            let receipt = send_with(&pending, &credential, HttpTransport::new())?;
            print_json(&receipt)
        }
    }
}

fn verify_mark(original: &Original, mark: &Mark) -> Result<Proposal, Error> {
    if original.digest != mark.source_digest {
        return Err(Error::Digest);
    }
    original.resolve(&mark.document.episode_key, &mark.document, Some(mark.clock))
}
fn prepare(
    path: &Path,
    server: &str,
    public_key: String,
    source_digest: String,
    action: Action,
) -> Result<(), Error> {
    let pending = Pending {
        version: 1,
        server: ServerUrl::new(server)
            .map_err(|_| Error::Document)?
            .as_str()
            .into(),
        public_key,
        source_digest,
        action,
    };
    pending.validate()?;
    write_private(path, &pending)
}
impl Pending {
    fn validate(&self) -> Result<(), Error> {
        if self.version != 1 || !is_digest(&self.source_digest) {
            return Err(Error::Document);
        }
        let server = ServerUrl::new(&self.server).map_err(|_| Error::Document)?;
        if server.as_str() != self.server {
            return Err(Error::Document);
        }
        EpisodeKey::new(&self.public_key).map_err(|_| Error::Document)?;
        match &self.action {
            Action::Submit {
                idempotency_key,
                mark,
            } => {
                mark.document.validate().map_err(|_| Error::Document)?;
                if !is_digest(idempotency_key)
                    || mark.source_digest != self.source_digest
                    || mark.document.episode_key != self.public_key
                    || mark.document.version != 1
                    || mark.document.segments.is_empty()
                {
                    return Err(Error::Document);
                }
            }
            Action::Vote { observation, .. } | Action::Report { observation, .. } => {
                if observation.is_empty()
                    || observation.len() > 1024
                    || observation.chars().any(char::is_control)
                {
                    return Err(Error::Document);
                }
            }
        }
        Ok(())
    }
    fn endpoint(&self) -> &'static str {
        match self.action {
            Action::Submit { .. } => "v1/community/observations",
            Action::Vote { .. } => "v1/community/votes",
            Action::Report { .. } => "v1/community/reports",
        }
    }
    fn body(&self) -> serde_json::Value {
        match &self.action {
            Action::Submit {
                idempotency_key,
                mark,
            } => serde_json::json!({"idempotencyKey": idempotency_key, "document":mark.document}),
            Action::Vote { observation, value } => {
                serde_json::json!({"observationId":observation,"value":match value { VoteValue::Positive => 1, VoteValue::Negative => -1 }})
            }
            Action::Report {
                observation,
                reason,
            } => serde_json::json!({"observationId":observation,"reason":reason}),
        }
    }
    fn confirmation(&self) -> Result<String, Error> {
        Ok(hash(
            &serde_json::to_vec(self).map_err(|_| Error::Document)?,
        ))
    }
}
fn send_with<T: Transport>(
    pending: &Pending,
    credential: &Credential,
    transport: T,
) -> Result<serde_json::Value, Error> {
    pending.validate()?;
    let server = ServerUrl::new(&pending.server).map_err(|_| Error::Document)?;
    let mut client = Client::new(server.clone(), transport).with_write_server(server);
    let accepted =
        serde_json::json!({"accepted":true,"published_coverage":false,"edit_authorized":false});
    match &pending.action {
        Action::Submit {
            idempotency_key,
            mark,
        } => client
            .submit(credential, idempotency_key, &mark.document)
            .map(|result| serde_json::json!({"accepted":true,"observation_id":result.observation_id,"replayed":result.replayed,"published_coverage":false,"edit_authorized":false})),
        Action::Vote { observation, value } => client.vote(
            credential,
            observation,
            match value {
                VoteValue::Positive => client::Vote::Positive,
                VoteValue::Negative => client::Vote::Negative,
            },
        ).map(|_| accepted.clone()),
        Action::Report {
            observation,
            reason,
        } => client.report(
            credential,
            observation,
            match reason {
                Reason::Incorrect => client::ReportReason::Incorrect,
                Reason::Privacy => client::ReportReason::Privacy,
                Reason::Abuse => client::ReportReason::Abuse,
            },
        ).map(|_| accepted.clone()),
    }
    .map_err(|_| Error::Community)
}
fn credential(path: &Path, server: &str) -> Result<Credential, Error> {
    let mut token = Vec::new();
    if path == Path::new("-") {
        std::io::stdin()
            .take(252)
            .read_to_end(&mut token)
            .map_err(|_| Error::Credential)?;
    } else {
        if !fs::symlink_metadata(path)
            .map_err(|_| Error::Credential)?
            .is_file()
        {
            return Err(Error::Credential);
        }
        let file = File::open(path).map_err(|_| Error::Credential)?;
        let meta = file.metadata().map_err(|_| Error::Credential)?;
        if !meta.is_file() {
            return Err(Error::Credential);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(Error::Credential);
            }
            file.take(252)
                .read_to_end(&mut token)
                .map_err(|_| Error::Credential)?;
        }
        #[cfg(not(unix))]
        return Err(Error::Credential);
    }
    if token.len() > 251 {
        return Err(Error::Credential);
    }
    let token = std::str::from_utf8(&token)
        .map_err(|_| Error::Credential)?
        .trim_end_matches('\n')
        .trim_end_matches('\r');
    Credential::new(
        ServerUrl::new(server).map_err(|_| Error::Credential)?,
        token,
    )
    .map_err(|_| Error::Credential)
}
fn bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, Error> {
    if !fs::symlink_metadata(path)
        .map_err(|_| Error::File)?
        .is_file()
    {
        return Err(Error::File);
    }
    let file = File::open(path).map_err(|_| Error::File)?;
    let meta = file.metadata().map_err(|_| Error::File)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(Error::File);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::File)?;
    if bytes.len() as u64 > limit {
        return Err(Error::File);
    }
    Ok(bytes)
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Error> {
    let bytes = bounded_file(path, MAX_LOCAL_JSON)?;
    if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{') {
        return Err(Error::Document);
    }
    let shape: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| Error::Document)?;
    if !named_objects(&shape) {
        return Err(Error::Document);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Document)
}
fn named_objects(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => fields.iter().all(|(name, value)| {
            (!matches!(name.as_str(), "mark" | "document" | "action") || value.is_object())
                && (name != "segments"
                    || value
                        .as_array()
                        .is_some_and(|segments| segments.iter().all(serde_json::Value::is_object)))
                && named_objects(value)
        }),
        serde_json::Value::Array(values) => values.iter().all(named_objects),
        _ => true,
    }
}
fn write_private<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| Error::Document)?;
    if bytes.len() as u64 > MAX_LOCAL_JSON {
        return Err(Error::Document);
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| Error::File)?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| Error::File)
}
fn print_json<T: Serialize>(value: &T) -> Result<(), Error> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value).map_err(|_| Error::File)?;
    writeln!(out).map_err(|_| Error::File)
}
fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundskip::client::{Method, Request, RequestContext, Response, TransportError};
    use std::{cell::RefCell, rc::Rc};
    #[cfg(unix)]
    use std::{thread, time::Duration};

    fn original() -> Original {
        let mut seed = 91u32;
        let samples: Vec<i16> = (0..48000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 16) as i16
            })
            .collect();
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
            for sample in samples {
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }
        let bytes = bytes.into_inner();
        Original {
            digest: hash(&bytes),
            bytes,
        }
    }
    fn pending(server: &str, original: &Original) -> Pending {
        let key = "a".repeat(64);
        let document = soundskip::mark_pcm_v1(&original.pcm().unwrap(), &key, 2000, 3000).unwrap();
        Pending {
            version: 1,
            server: ServerUrl::new(server).unwrap().as_str().into(),
            public_key: key,
            source_digest: original.digest.clone(),
            action: Action::Submit {
                idempotency_key: "b".repeat(64),
                mark: Mark {
                    source_digest: original.digest.clone(),
                    clock: Clock::Pcm8kSamples,
                    document,
                },
            },
        }
    }
    #[test]
    fn uncertain_submit_retains_exact_allowlisted_body_and_key() {
        let original = original();
        let pending = pending("https://metadata.invalid", &original);
        let credential =
            Credential::new(ServerUrl::new(&pending.server).unwrap(), "invited-test").unwrap();
        let bodies = Rc::new(RefCell::new(vec![]));
        for _ in 0..2 {
            let seen = bodies.clone();
            let expected = pending.body();
            assert!(
                send_with(
                    &pending,
                    &credential,
                    move |request: &Request, _: &mut RequestContext<'_>| {
                        assert_eq!(request.method(), Method::Post);
                        assert_eq!(request.authorization(), Some("Bearer invited-test"));
                        let body: serde_json::Value =
                            serde_json::from_slice(request.body()).unwrap();
                        assert_eq!(body, expected);
                        seen.borrow_mut().push(request.body().to_vec());
                        Err(TransportError::Timeout)
                    }
                )
                .is_err()
            );
        }
        let bodies = bodies.borrow();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0], bodies[1]);
        assert!(
            !std::str::from_utf8(&bodies[0])
                .unwrap()
                .contains(&original.digest)
        );
    }
    #[test]
    fn credential_scope_fails_before_transport() {
        let pending = pending("https://metadata.invalid", &original());
        let credential = Credential::new(
            ServerUrl::new("https://different.invalid").unwrap(),
            "secret",
        )
        .unwrap();
        assert!(
            send_with(
                &pending,
                &credential,
                |_: &Request, _: &mut RequestContext<'_>| -> Result<Response, TransportError> {
                    panic!("scope must reject before I/O")
                }
            )
            .is_err()
        );
    }
    #[test]
    fn review_digest_covers_destination_body_original_and_clock() {
        let baseline = pending("https://metadata.invalid", &original());
        let confirmation = baseline.confirmation().unwrap();
        let mut changed = baseline.clone();
        changed.server = "https://other.invalid/".into();
        assert_ne!(confirmation, changed.confirmation().unwrap());
        let mut changed = baseline.clone();
        changed.source_digest = "f".repeat(64);
        assert_ne!(confirmation, changed.confirmation().unwrap());
        let mut changed = baseline;
        if let Action::Submit { mark, .. } = &mut changed.action {
            mark.clock = Clock::Mp3EncodedFrames;
        }
        assert_ne!(confirmation, changed.confirmation().unwrap());
    }
    #[cfg(unix)]
    #[test]
    fn local_cli_send_loopback_submit_vote_report_and_retry() {
        let original = original();
        let directory = tempfile::tempdir().unwrap();
        let audio_path = directory.path().join("original.wav");
        fs::write(&audio_path, &original.bytes).unwrap();
        let token_path = directory.path().join("token");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&token_path)
            .unwrap()
            .write_all(b"test-invitation\n")
            .unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/", server.server_addr());
        let submit = pending(&base, &original);
        let vote = Pending {
            action: Action::Vote {
                observation: "test-observation".into(),
                value: VoteValue::Positive,
            },
            ..submit.clone()
        };
        let report = Pending {
            action: Action::Report {
                observation: "test-observation".into(),
                reason: Reason::Privacy,
            },
            ..submit.clone()
        };
        let expected: Vec<_> = [&submit, &submit, &vote, &report]
            .into_iter()
            .map(|p| (p.endpoint(), p.body()))
            .collect();
        let handle = thread::spawn(move || {
            for (index, (endpoint, body)) in expected.into_iter().enumerate() {
                let mut request = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .expect("expected explicit write");
                assert_eq!(request.method().as_str(), "POST");
                assert_eq!(request.url(), format!("/{endpoint}"));
                assert!(
                    request
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("Authorization")
                            && h.value.as_str() == "Bearer test-invitation")
                );
                let mut bytes = vec![];
                request
                    .as_reader()
                    .take(MAX_LOCAL_JSON)
                    .read_to_end(&mut bytes)
                    .unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                    body
                );
                let response = if index < 2 {
                    r#"{"observationId":"test-observation"}"#
                } else {
                    r#"{"ok":true}"#
                };
                request
                    .respond(
                        tiny_http::Response::from_string(response)
                            .with_status_code(if index == 0 { 201 } else { 200 })
                            .with_header(
                                tiny_http::Header::from_bytes("Content-Type", "application/json")
                                    .unwrap(),
                            ),
                    )
                    .unwrap();
            }
        });
        for (index, operation) in [&submit, &submit, &vote, &report].into_iter().enumerate() {
            let path = directory.path().join(format!("pending-{index}.json"));
            write_private(&path, operation).unwrap();
            let before = fs::read(&path).unwrap();
            let command = |confirm| Command::Send {
                original: audio_path.clone(),
                pending: path.clone(),
                confirm,
                credential_file: token_path.clone(),
                public_source: true,
                invited: true,
                rights_confirmed: true,
            };
            assert!(matches!(
                run(CommunityArgs {
                    command: command("wrong".into())
                }),
                Err(Error::Confirmation)
            ));
            run(CommunityArgs {
                command: command(operation.confirmation().unwrap()),
            })
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        handle.join().unwrap();
        assert_eq!(fs::read(audio_path).unwrap(), original.bytes);
    }
    #[cfg(unix)]
    #[test]
    fn credentials_reject_world_readable_files_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        fs::write(&token, b"a-secret").unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(credential(&token, "https://metadata.invalid").is_err());
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(credential(&token, "https://metadata.invalid").is_ok());
        let link = dir.path().join("link");
        symlink(token, &link).unwrap();
        assert!(credential(&link, "https://metadata.invalid").is_err());
    }
    #[test]
    fn changed_original_cannot_send_a_confirmed_review() {
        let original = original();
        let pending = pending("https://metadata.invalid", &original);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pending.json");
        write_private(&path, &pending).unwrap();
        let audio_path = directory.path().join("original.wav");
        let mut changed = original.bytes;
        changed.push(0);
        fs::write(&audio_path, changed).unwrap();
        let result = run(CommunityArgs {
            command: Command::Send {
                original: audio_path,
                pending: path,
                confirm: pending.confirmation().unwrap(),
                credential_file: directory.path().join("absent-token"),
                public_source: true,
                invited: true,
                rights_confirmed: true,
            },
        });
        assert!(matches!(result, Err(Error::Digest)));
    }
    #[test]
    fn malformed_review_rejects_unknown_fields_and_secrets_never_reach_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review");
        fs::write(
            &path,
            br#"{"source_digest":"secret","clock":"pcm8k_samples","document":{},"unknown":true}"#,
        )
        .unwrap();
        assert!(read_json::<Mark>(&path).is_err());
        let original = original();
        let prepared = pending("https://metadata.invalid", &original);
        let mut positional = serde_json::to_value(&prepared).unwrap();
        let document = &positional["action"]["mark"]["document"];
        positional["action"]["mark"]["document"] = serde_json::json!([
            document["version"],
            document["episodeKey"],
            document["segments"]
        ]);
        fs::write(&path, serde_json::to_vec(&positional).unwrap()).unwrap();
        assert!(read_json::<Pending>(&path).is_err());
        for error in [
            Error::File,
            Error::Document,
            Error::Audio,
            Error::Digest,
            Error::Community,
            Error::Confirmation,
            Error::Credential,
        ] {
            assert!(!format!("{error:?}: {error}").contains("a-secret"));
        }
    }
}
