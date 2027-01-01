//! Offline, advisory verification of previously approved complete local break variants.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use clap::Args;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use soundskip::{
    acoustic::{self, FingerprintChunk, Fingerprinter},
    media::{self, Control, DecodeEvent, DecodeOptions, EndStatus},
    variants::{self, BreakProfile, Profile, ReferenceMarker},
};

const MAX_MANIFEST_BYTES: u64 = 65_536;
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const CLOCK: &str = "decoded-mono-pcm-8000hz";

#[derive(Clone, Args)]
pub struct AlternateArgs {
    /// Trusted private local JSON manifest; use - to read stdin.
    #[arg(long)]
    pub manifest: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid alternate manifest")]
    Manifest,
    #[error("local alternate input unavailable")]
    Input,
    #[error("alternate input exceeds resource limits")]
    Limit,
    #[error("alternate input SHA-256 does not match")]
    Digest,
    #[error("alternate audio must be complete decodable WAV or MP3 with verified duration")]
    Audio,
    #[error("alternate matching failed; no suggestion produced")]
    Matching,
    #[error("alternate output unavailable")]
    Output,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    clock: String,
    complete_recordings: bool,
    break_id: String,
    original: Input,
    references: Vec<ApprovedReference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: PathBuf,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedReference {
    variant_id: String,
    audio: Input,
    start_sample: u64,
    end_sample: u64,
    manually_approved: bool,
}

#[derive(Clone, Serialize)]
pub struct Suggestion {
    pub schema_version: u32,
    pub advisory_only: bool,
    pub community_evidence_used: bool,
    pub clock: &'static str,
    pub algorithm: &'static str,
    pub original_sha256: String,
    pub total_samples: u64,
    pub break_id: String,
    pub level: Level,
    pub reasons: Vec<Reason>,
    pub candidate: Option<Candidate>,
    pub references: Vec<ReferenceResult>,
    pub duplicate_references_ignored: usize,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    ReviewOnly,
    Withhold,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    LocalOnly,
    NoCompleteKnownVariant,
    ConflictingLocalIntervals,
    CommunityDisagreement,
    OverlappingBreaks,
}

#[derive(Clone, Serialize)]
pub struct Candidate {
    pub start_sample: u64,
    pub end_sample: u64,
    /// Nominal fingerprint-grid quantization, not a guaranteed alignment-error bound.
    pub uncertainty_samples: u64,
    pub matched_variant_ids: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct ReferenceResult {
    /// SHA-256 of the complete reference file, used as its local source ID.
    pub source_id: String,
    pub variant_id: String,
    pub known_variant_matched: bool,
}

/// Prints one advisory JSON result after all inputs and the complete original pass validation.
pub fn run(args: AlternateArgs) -> Result<(), Error> {
    let bytes = if args.manifest == Path::new("-") {
        read_manifest(io::stdin().lock())?
    } else {
        read_manifest(open_regular(&args.manifest)?)?
    };
    let suggestion = suggest(&bytes)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &suggestion).map_err(|_| Error::Output)?;
    output.write_all(b"\n").map_err(|_| Error::Output)
}

fn read_manifest(reader: impl Read) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Input)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

/// Reads trusted local files only; returns no cuts, approvals, or playback authorization.
pub fn suggest(json: &[u8]) -> Result<Suggestion, Error> {
    suggest_in(json, std::env::temp_dir())
}

/// Uses a private temporary directory inside an existing caller-selected scratch directory.
/// The CLI selects scratch through the platform temporary-directory environment (TMPDIR on Unix).
pub fn suggest_in(json: &[u8], scratch: impl AsRef<Path>) -> Result<Suggestion, Error> {
    if json.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::Limit);
    }
    let manifest: Manifest = serde_json::from_slice(json).map_err(|_| Error::Manifest)?;
    if manifest.schema_version != 1
        || manifest.clock != CLOCK
        || !manifest.complete_recordings
        || !identifier(&manifest.break_id)
        || manifest.references.is_empty()
        || manifest.references.len() > variants::MAX_REFERENCES
    {
        return Err(Error::Manifest);
    }
    let mut variants_seen = BTreeMap::new();
    for reference in &manifest.references {
        if !identifier(&reference.variant_id)
            || !reference.manually_approved
            || reference.start_sample >= reference.end_sample
            || reference.end_sample > variants::MAX_RECORDING_SAMPLES
        {
            return Err(Error::Manifest);
        }
        validate_input(&reference.audio)?;
        let source = (
            &reference.audio.sha256,
            reference.start_sample,
            reference.end_sample,
        );
        if let Some(previous) = variants_seen.insert(&reference.variant_id, source)
            && previous != source
        {
            return Err(Error::Manifest);
        }
    }
    validate_input(&manifest.original)?;
    let scratch = tempfile::Builder::new()
        .prefix("soundskip-alternates-")
        .tempdir_in(scratch)
        .map_err(|_| Error::Input)?;
    let mut total_bytes = 0;
    let mut sources = BTreeMap::new();
    let mut references = Vec::new();
    let mut duplicates = 0;
    for reference in &manifest.references {
        let snapshot = snapshot(&reference.audio, &mut total_bytes, scratch.path())?;
        let marks = (reference.start_sample, reference.end_sample);
        if let Some(previous) = sources.insert(&reference.audio.sha256, marks) {
            if previous != marks {
                return Err(Error::Manifest);
            }
            duplicates += 1;
            continue;
        }
        let mut marker = ReferenceMarker::new(
            &reference.audio.sha256,
            &reference.variant_id,
            reference.start_sample,
            reference.end_sample,
        )
        .map_err(|_| Error::Matching)?;
        fingerprint(snapshot, |chunk| {
            marker.push(chunk).map_err(|_| Error::Matching)
        })?;
        references.push(marker.finish().map_err(|_| Error::Matching)?);
    }
    // Local approval is provenance for a reference, never an independent community label.
    let profile = Profile::new(vec![
        BreakProfile::new(&manifest.break_id, references, Vec::new())
            .map_err(|_| Error::Matching)?,
    ])
    .map_err(|_| Error::Matching)?;
    let mut scanner = profile.scanner().map_err(|_| Error::Matching)?;
    fingerprint(
        snapshot(&manifest.original, &mut total_bytes, scratch.path())?,
        |chunk| scanner.push(chunk).map_err(|_| Error::Matching),
    )?;
    let verification = scanner.finish().map_err(|_| Error::Matching)?;
    let decision = verification
        .decisions
        .into_iter()
        .next()
        .ok_or(Error::Matching)?;
    let candidate = decision.candidate.map(|candidate| Candidate {
        start_sample: candidate.interval.start_sample,
        end_sample: candidate.interval.end_sample,
        uncertainty_samples: candidate.interval.uncertainty_samples,
        matched_variant_ids: candidate.matched_variant_ids,
    });
    let reasons = decision
        .reasons
        .into_iter()
        .map(|reason| match reason {
            variants::Reason::InsufficientIndependentLabels => Reason::LocalOnly,
            variants::Reason::NoCompleteKnownVariant => Reason::NoCompleteKnownVariant,
            variants::Reason::ConflictingLocalIntervals => Reason::ConflictingLocalIntervals,
            variants::Reason::CommunityDisagreement => Reason::CommunityDisagreement,
            variants::Reason::OverlappingBreaks => Reason::OverlappingBreaks,
        })
        .collect();
    let matched: BTreeSet<_> = candidate
        .iter()
        .flat_map(|candidate| candidate.matched_variant_ids.iter())
        .collect();
    let references = decision
        .local
        .into_iter()
        .map(|reference| ReferenceResult {
            known_variant_matched: matched.contains(&reference.variant_id),
            source_id: reference.source_id,
            variant_id: reference.variant_id,
        })
        .collect();
    Ok(Suggestion {
        schema_version: 1,
        advisory_only: true,
        community_evidence_used: false,
        clock: CLOCK,
        algorithm: acoustic::ALGORITHM,
        original_sha256: manifest.original.sha256,
        total_samples: verification.total_samples,
        break_id: manifest.break_id,
        level: if candidate.is_some() {
            Level::ReviewOnly
        } else {
            Level::Withhold
        },
        reasons,
        candidate,
        references,
        duplicate_references_ignored: duplicates,
    })
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn validate_input(input: &Input) -> Result<(), Error> {
    if !input.path.is_absolute()
        || input.sha256.len() != 64
        || !input
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::Manifest);
    }
    match input
        .path
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some("wav" | "mp3") => Ok(()),
        _ => Err(Error::Audio),
    }
}

fn open_regular(path: &Path) -> Result<File, Error> {
    if !fs::symlink_metadata(path)
        .map_err(|_| Error::Input)?
        .is_file()
    {
        return Err(Error::Input);
    }
    let file = File::open(path).map_err(|_| Error::Input)?;
    if !file.metadata().map_err(|_| Error::Input)?.is_file() {
        return Err(Error::Input);
    }
    Ok(file)
}

struct Snapshot {
    file: File,
    bytes: u64,
    extension: &'static str,
}

fn snapshot(input: &Input, total_bytes: &mut u64, scratch: &Path) -> Result<Snapshot, Error> {
    let mut source = open_regular(&input.path)?;
    if source.metadata().map_err(|_| Error::Input)?.len() > MAX_FILE_BYTES {
        return Err(Error::Limit);
    }
    // Decode exactly the bytes hashed, even if the caller replaces the original path.
    let mut file = tempfile::tempfile_in(scratch).map_err(|_| Error::Input)?;
    let mut digest = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0; 65_536];
    loop {
        let count = source.read(&mut buffer).map_err(|_| Error::Input)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        *total_bytes += count as u64;
        if bytes > MAX_FILE_BYTES || *total_bytes > MAX_TOTAL_BYTES {
            return Err(Error::Limit);
        }
        digest.update(&buffer[..count]);
        file.write_all(&buffer[..count]).map_err(|_| Error::Input)?;
    }
    let actual: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != input.sha256 {
        return Err(Error::Digest);
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| Error::Input)?;
    let extension = if input
        .path
        .extension()
        .is_some_and(|extension| extension == "wav")
    {
        hound::WavReader::new(&mut file).map_err(|_| Error::Audio)?;
        "wav"
    } else {
        validate_mp3(&mut file, bytes)?;
        "mp3"
    };
    file.seek(SeekFrom::Start(0)).map_err(|_| Error::Input)?;
    Ok(Snapshot {
        file,
        bytes,
        extension,
    })
}

fn validate_mp3(file: &mut File, bytes: u64) -> Result<(), Error> {
    // The SDK exposes no codec identity; its exact MP3 parser rejects the seek
    // headers needed for verified-duration decoding. Validate raw envelopes here;
    // the SDK still verifies compressed audio and duration on the unchanged file.
    let mut offset = 0_u64;
    loop {
        let mut header = [0; 10];
        file.read_exact(&mut header[..4])
            .map_err(|_| Error::Audio)?;
        if &header[..3] != b"ID3" {
            file.seek(SeekFrom::Start(offset))
                .map_err(|_| Error::Input)?;
            break;
        }
        file.read_exact(&mut header[4..])
            .map_err(|_| Error::Audio)?;
        let allowed_flags = match header[3] {
            2 => 0xc0,
            3 => 0xe0,
            4 => 0xf0,
            _ => return Err(Error::Audio),
        };
        if header[4] == 0xff
            || header[5] & !allowed_flags != 0
            || header[6..].iter().any(|byte| byte & 0x80 != 0)
        {
            return Err(Error::Audio);
        }
        let size = header[6..]
            .iter()
            .fold(0_u64, |size, byte| (size << 7) | u64::from(*byte));
        let footer = header[3] == 4 && header[5] & 0x10 != 0;
        offset += 10 + size + if footer { 10 } else { 0 };
        if offset > soundskip::mp3::MAX_METADATA_BYTES as u64 || offset + 4 > bytes {
            return Err(Error::Audio);
        }
        if footer {
            file.seek(SeekFrom::Start(offset - 10))
                .map_err(|_| Error::Input)?;
            let mut tail = [0; 10];
            file.read_exact(&mut tail).map_err(|_| Error::Audio)?;
            if &tail[..3] != b"3DI" || tail[3..] != header[3..] {
                return Err(Error::Audio);
            }
        } else {
            file.seek(SeekFrom::Start(offset))
                .map_err(|_| Error::Input)?;
        }
    }
    let mut frames = 0;
    while offset < bytes {
        let mut header = [0; 4];
        file.read_exact(&mut header).map_err(|_| Error::Audio)?;
        if frames > 0 && bytes - offset == 128 && &header[..3] == b"TAG" {
            return Ok(());
        }
        let version = (header[1] >> 3) & 3;
        let layer = (header[1] >> 1) & 3;
        let bitrate = (header[2] >> 4) as usize;
        let rate = ((header[2] >> 2) & 3) as usize;
        if header[0] != 0xff
            || header[1] & 0xe0 != 0xe0
            || version == 1
            || layer != 1
            || !(1..15).contains(&bitrate)
            || rate == 3
            || header[3] & 3 == 2
        {
            return Err(Error::Audio);
        }
        let (bitrates, coefficient, divisor) = if version == 3 {
            (
                [
                    0_u64, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
                ],
                144_000,
                1,
            )
        } else {
            (
                [
                    0_u64, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160,
                ],
                72_000,
                if version == 2 { 2 } else { 4 },
            )
        };
        let sample_rate = [44_100, 48_000, 32_000][rate] / divisor;
        offset += coefficient * bitrates[bitrate] / sample_rate + u64::from((header[2] >> 1) & 1);
        if offset > bytes {
            return Err(Error::Audio);
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| Error::Input)?;
        frames += 1;
    }
    if frames == 0 {
        return Err(Error::Audio);
    }
    Ok(())
}

fn fingerprint(
    snapshot: Snapshot,
    mut push: impl FnMut(&FingerprintChunk) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut fp = Fingerprinter::new();
    let mut callback_error = None;
    let options = DecodeOptions {
        block_samples: 4096,
        max_input_bytes: MAX_FILE_BYTES * 4,
        max_output_samples: variants::MAX_RECORDING_SAMPLES,
        ..DecodeOptions::default()
    };
    let summary = media::decode_seekable(
        snapshot.file,
        Some(snapshot.bytes),
        Some(snapshot.extension),
        &options,
        |event| {
            if let DecodeEvent::Samples(block) = event {
                let result = fp
                    .push(block.samples)
                    .map_err(|_| Error::Matching)
                    .and_then(|chunk| push(&chunk));
                if let Err(error) = result {
                    callback_error = Some(error);
                    return Control::Cancel;
                }
            }
            Control::Continue
        },
    );
    if let Some(error) = callback_error {
        return Err(error);
    }
    let summary = summary.map_err(|_| Error::Audio)?;
    if summary.end != EndStatus::DeclaredDurationReached {
        return Err(Error::Audio);
    }
    push(&fp.finish())
}
