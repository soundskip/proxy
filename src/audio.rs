//! Local approved edits on decoded preview clocks; this module never grants approval.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempDir};

const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MP3_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CUTS: usize = 4096;
const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cut {
    pub start_ms: u32,
    pub end_ms: u32,
}

#[derive(Clone)]
pub struct Rendered {
    pub bytes: u64,
    pub mime: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported audio format")]
    Unsupported,
    #[error("invalid audio data")]
    Invalid,
    #[error("invalid decoded-clock cuts")]
    Cuts,
    #[error("audio resource limit exceeded")]
    Limit,
    #[error("local audio backend unavailable or failed")]
    Backend,
    #[error("local audio operation failed")]
    Io,
    #[error("audio destination already exists")]
    Exists,
}

#[derive(Clone, Copy)]
enum Format {
    Wav,
    Mp3,
}

fn format(mime: &str) -> Result<Format, Error> {
    match mime {
        "audio/wav" | "audio/x-wav" | "audio/wave" => Ok(Format::Wav),
        "audio/mpeg" => Ok(Format::Mp3),
        _ => Err(Error::Unsupported),
    }
}

struct Input {
    _dir: TempDir,
    path: std::path::PathBuf,
}

fn snapshot(original: &Path, parent: &Path, limit: u64) -> Result<Input, Error> {
    let meta = fs::symlink_metadata(original).map_err(|_| Error::Io)?;
    if !meta.file_type().is_file() {
        return Err(Error::Invalid);
    }
    if meta.len() == 0 || meta.len() > limit {
        return Err(Error::Limit);
    }
    let dir = tempfile::tempdir_in(parent).map_err(|_| Error::Io)?;
    let path = dir.path().join("original");
    let mut output = File::create(&path).map_err(|_| Error::Io)?;
    let bytes = std::io::copy(
        &mut File::open(original).map_err(|_| Error::Io)?.take(limit + 1),
        &mut output,
    )
    .map_err(|_| Error::Io)?;
    if bytes != meta.len() || bytes > limit {
        return Err(Error::Limit);
    }
    Ok(Input { _dir: dir, path })
}

fn destination(output: &Path, max_bytes: u64) -> Result<(&Path, u64), Error> {
    if max_bytes < 44 {
        return Err(Error::Limit);
    }
    if output.symlink_metadata().is_ok() {
        return Err(Error::Exists);
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok((parent, max_bytes.min(MAX_BYTES)))
}

fn publish(file: NamedTempFile, output: &Path, mime: &str, limit: u64) -> Result<Rendered, Error> {
    let bytes = file.as_file().metadata().map_err(|_| Error::Io)?.len();
    if bytes == 0 || bytes > limit {
        return Err(Error::Limit);
    }
    file.as_file().sync_all().map_err(|_| Error::Io)?;
    file.persist_noclobber(output).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::Exists
        } else {
            Error::Io
        }
    })?;
    Ok(Rendered {
        bytes,
        mime: mime.into(),
    })
}

/// Export a NEW WAV on the same decoded clock used by render. No MP3 reencoding.
pub fn preview(
    original: &Path,
    mime: &str,
    output: &Path,
    max_bytes: u64,
) -> Result<Rendered, Error> {
    let kind = format(mime)?;
    let (parent, limit) = destination(output, max_bytes)?;
    let source = snapshot(
        original,
        parent,
        match kind {
            Format::Wav => limit,
            Format::Mp3 => MAX_MP3_BYTES,
        },
    )?;
    let mut wav = NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
    match kind {
        Format::Wav => {
            inspect(&source.path, true)?;
            std::io::copy(
                &mut File::open(&source.path).map_err(|_| Error::Io)?,
                &mut wav,
            )
            .map_err(|_| Error::Io)?;
        }
        Format::Mp3 => decode(&source.path, &mut wav, limit)?,
    }
    publish(wav, output, "audio/wav", limit)
}

/// Caller must bind these user-confirmed cuts to immutable source bytes and the correct preview clock.
/// MP3 invocation explicitly permits lossy local reencoding; failures never publish partial output.
pub fn render(
    original: &Path,
    mime: &str,
    cuts: &[Cut],
    output: &Path,
    max_bytes: u64,
) -> Result<Rendered, Error> {
    if cuts.is_empty() || cuts.len() > MAX_CUTS {
        return Err(Error::Cuts);
    }
    let kind = format(mime)?;
    let (parent, limit) = destination(output, max_bytes)?;
    let source = snapshot(
        original,
        parent,
        match kind {
            Format::Wav => MAX_BYTES,
            Format::Mp3 => MAX_MP3_BYTES,
        },
    )?;
    let mut decoded = NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
    let pcm = match kind {
        Format::Wav => &source.path,
        Format::Mp3 => {
            decode(&source.path, &mut decoded, MAX_BYTES)?;
            decoded.path()
        }
    };
    let info = inspect(pcm, matches!(kind, Format::Wav))?;
    let ranges = ranges(cuts, info.frames, info.spec.sample_rate)?;
    let kept = info.frames - ranges.iter().map(|(a, b)| b - a).sum::<u64>();
    let pcm_bytes = kept
        .checked_mul(u64::from(info.spec.channels) * 2)
        .and_then(|v| v.checked_add(44))
        .ok_or(Error::Limit)?;
    if pcm_bytes > MAX_BYTES || (matches!(kind, Format::Wav) && pcm_bytes > limit) {
        return Err(Error::Limit);
    }
    let edited = NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
    cut_pcm(pcm, edited.path(), &info, &ranges)?;
    let edited_info = inspect(edited.path(), false)?;
    if edited_info.frames != kept {
        return Err(Error::Invalid);
    }
    match kind {
        Format::Wav => publish(edited, output, "audio/wav", limit),
        Format::Mp3 => {
            let mut encoded = NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
            let mut command = ffmpeg();
            command.args(["-f", "wav", "-i"]).arg(edited.path()).args([
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-map_metadata",
                "-1",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "192k",
                "-threads",
                "1",
                "-f",
                "mp3",
                "pipe:1",
            ]);
            run(command, encoded.as_file_mut(), limit, CHILD_TIMEOUT)?;
            let mut checked = NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
            decode(encoded.path(), &mut checked, MAX_BYTES)?;
            let actual = inspect(checked.path(), false)?;
            // A pipe-encoded MP3 has no seek header for gapless trimming; allow at most three frames of padding.
            if actual.spec != info.spec || actual.frames < kept || actual.frames - kept > 3456 {
                return Err(Error::Invalid);
            }
            publish(encoded, output, "audio/mpeg", limit)
        }
    }
}

struct Pcm {
    spec: hound::WavSpec,
    frames: u64,
}

fn inspect(path: &Path, narrow: bool) -> Result<Pcm, Error> {
    let mut file = File::open(path).map_err(|_| Error::Io)?;
    let mut header = [0; 12];
    file.read_exact(&mut header).map_err(|_| Error::Invalid)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WAVE"
        || u64::from(u32::from_le_bytes(
            header[4..8].try_into().map_err(|_| Error::Invalid)?,
        )) + 8
            != file.metadata().map_err(|_| Error::Io)?.len()
    {
        return Err(Error::Invalid);
    }
    let len = file.metadata().map_err(|_| Error::Io)?.len();
    let mut offset = 12u64;
    let (mut formats, mut data, mut chunks) = (0, None, 0);
    while offset < len {
        if offset + 8 > len || chunks >= 4096 {
            return Err(Error::Invalid);
        }
        file.seek(SeekFrom::Start(offset)).map_err(|_| Error::Io)?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).map_err(|_| Error::Invalid)?;
        let size = u64::from(u32::from_le_bytes(
            chunk[4..].try_into().map_err(|_| Error::Invalid)?,
        ));
        if &chunk[..4] == b"fmt " {
            formats += 1;
            if formats != 1 || data.is_some() || !(16..=4096).contains(&size) {
                return Err(Error::Invalid);
            }
        } else if &chunk[..4] == b"data" && (formats != 1 || data.replace(size).is_some()) {
            return Err(Error::Invalid);
        }
        offset = offset
            .checked_add(8 + size + size % 2)
            .ok_or(Error::Invalid)?;
        chunks += 1;
    }
    if offset != len || formats != 1 || data.is_none() {
        return Err(Error::Invalid);
    }
    let mut reader = hound::WavReader::open(path).map_err(|_| Error::Invalid)?;
    let spec = reader.spec();
    if spec.sample_format != hound::SampleFormat::Int
        || spec.bits_per_sample != 16
        || !(1..=2).contains(&spec.channels)
        || !(8000..=48000).contains(&spec.sample_rate)
        || (narrow && (spec.channels != 1 || spec.sample_rate != 8000))
    {
        return Err(Error::Unsupported);
    }
    let frames = u64::from(reader.duration());
    if frames == 0
        || u64::from(reader.len()) != frames * u64::from(spec.channels)
        || data != Some(frames * u64::from(spec.channels) * 2)
    {
        return Err(Error::Invalid);
    }
    let mut samples = 0u64;
    for value in reader.samples::<i16>() {
        value.map_err(|_| Error::Invalid)?;
        samples += 1;
    }
    if samples != frames * u64::from(spec.channels) {
        return Err(Error::Invalid);
    }
    Ok(Pcm { spec, frames })
}

pub(crate) fn ranges(cuts: &[Cut], frames: u64, rate: u32) -> Result<Vec<(u64, u64)>, Error> {
    let mut ranges = Vec::with_capacity(cuts.len());
    let mut previous_ms = 0;
    for cut in cuts {
        if cut.start_ms >= cut.end_ms
            || cut.start_ms < previous_ms
            || u64::from(cut.end_ms) * u64::from(rate) > frames * 1000
        {
            return Err(Error::Cuts);
        }
        // Remove frames whose start lies in [start_ms, end_ms); both boundaries round up.
        let start = (u64::from(cut.start_ms) * u64::from(rate)).div_ceil(1000);
        let end = (u64::from(cut.end_ms) * u64::from(rate)).div_ceil(1000);
        if start >= end {
            return Err(Error::Cuts);
        }
        ranges.push((start, end));
        previous_ms = cut.end_ms;
    }
    if ranges.iter().map(|(a, b)| b - a).sum::<u64>() >= frames {
        return Err(Error::Cuts);
    }
    Ok(ranges)
}

fn cut_pcm(input: &Path, output: &Path, info: &Pcm, ranges: &[(u64, u64)]) -> Result<(), Error> {
    let mut reader = hound::WavReader::open(input).map_err(|_| Error::Invalid)?;
    let mut writer = hound::WavWriter::create(output, info.spec).map_err(|_| Error::Io)?;
    let mut range = 0;
    for (sample, value) in reader.samples::<i16>().enumerate() {
        let frame = sample as u64 / u64::from(info.spec.channels);
        while range < ranges.len() && frame >= ranges[range].1 {
            range += 1;
        }
        let value = value.map_err(|_| Error::Invalid)?;
        if range == ranges.len() || frame < ranges[range].0 {
            writer.write_sample(value).map_err(|_| Error::Io)?;
        }
    }
    writer.finalize().map_err(|_| Error::Io)
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    command.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-xerror",
        "-max_alloc",
        "67108864",
        "-cpucount",
        "1",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-err_detect",
        "crccheck+explode",
    ]);
    command
}

// FFmpeg can accept a truncated last frame. Require a complete contiguous Layer III envelope first.
fn validate_mp3(input: &Path) -> Result<(), Error> {
    let mut file = File::open(input).map_err(|_| Error::Io)?;
    let len = file.metadata().map_err(|_| Error::Io)?.len();
    let mut tag = [0; 10];
    file.read_exact(&mut tag).map_err(|_| Error::Invalid)?;
    let mut offset = 0u64;
    if &tag[..3] == b"ID3" {
        if !(2..=4).contains(&tag[3]) || tag[4] == 255 || tag[6..].iter().any(|v| v & 128 != 0) {
            return Err(Error::Invalid);
        }
        let size = tag[6..]
            .iter()
            .fold(0u64, |size, byte| (size << 7) | u64::from(*byte));
        if size > 16 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        offset = 10
            + size
            + if tag[3] == 4 && tag[5] & 16 != 0 {
                10
            } else {
                0
            };
    }
    let mut profile = None;
    let mut frames = 0u64;
    let mut advertised = None;
    while offset < len {
        if len - offset == 128 {
            let mut trailer = [0; 3];
            file.seek(SeekFrom::Start(offset)).map_err(|_| Error::Io)?;
            file.read_exact(&mut trailer).map_err(|_| Error::Invalid)?;
            if &trailer == b"TAG" {
                offset = len;
                break;
            }
        }
        file.seek(SeekFrom::Start(offset)).map_err(|_| Error::Io)?;
        let mut header = [0; 4];
        file.read_exact(&mut header).map_err(|_| Error::Invalid)?;
        let bits = u32::from_be_bytes(header);
        let version = (bits >> 19) & 3;
        let bitrate_index = ((bits >> 12) & 15) as usize;
        let rate_index = ((bits >> 10) & 3) as usize;
        if bits >> 21 != 0x7ff
            || version == 1
            || (bits >> 17) & 3 != 1
            || bitrate_index == 0
            || bitrate_index == 15
            || rate_index == 3
            || bits & 3 == 2
        {
            return Err(Error::Invalid);
        }
        let rate = [44100, 48000, 32000][rate_index]
            / match version {
                3 => 1,
                2 => 2,
                _ => 4,
            };
        let channels = if (bits >> 6) & 3 == 3 { 1 } else { 2 };
        if profile.is_some_and(|p| p != (rate, channels)) {
            return Err(Error::Unsupported);
        }
        profile = Some((rate, channels));
        let kbps = if version == 3 {
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ][bitrate_index]
        } else {
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][bitrate_index]
        };
        let frame_len = u64::from(
            (if version == 3 { 144000 } else { 72000 }) * kbps / rate + ((bits >> 9) & 1),
        );
        if offset + frame_len > len {
            return Err(Error::Invalid);
        }
        if frames == 0 {
            let side = if version == 3 {
                if channels == 1 { 17 } else { 32 }
            } else if channels == 1 {
                9
            } else {
                17
            };
            let crc = if bits & (1 << 16) == 0 { 2 } else { 0 };
            let xing = offset + 4 + crc + side;
            if xing + 12 <= offset + frame_len {
                file.seek(SeekFrom::Start(xing)).map_err(|_| Error::Io)?;
                let mut info = [0; 12];
                file.read_exact(&mut info).map_err(|_| Error::Invalid)?;
                if (&info[..4] == b"Xing" || &info[..4] == b"Info") && info[7] & 1 != 0 {
                    advertised = Some(u64::from(u32::from_be_bytes(
                        info[8..12].try_into().map_err(|_| Error::Invalid)?,
                    )));
                }
            }
        }
        offset += frame_len;
        frames += 1;
    }
    if offset != len || frames < 2 || advertised.is_some_and(|count| count != frames - 1) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn decode(input: &Path, output: &mut NamedTempFile, limit: u64) -> Result<(), Error> {
    validate_mp3(input)?;
    let mut command = ffmpeg();
    command
        .args(["-f", "mp3", "-c:a", "mp3", "-i"])
        .arg(input)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-c:a",
            "pcm_s16le",
            "-threads",
            "1",
            "-f",
            "wav",
            "-rf64",
            "never",
            "pipe:1",
        ]);
    run(command, output.as_file_mut(), limit, CHILD_TIMEOUT)?;
    fix_streaming_wav(output.as_file_mut())?;
    inspect(output.path(), false)?;
    Ok(())
}

fn run(
    mut command: Command,
    output: &mut File,
    limit: u64,
    timeout: Duration,
) -> Result<(), Error> {
    let mut child = command.spawn().map_err(|_| Error::Backend)?;
    let stdout = child.stdout.take().ok_or(Error::Backend)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::clone(&cancel);
    let watcher = std::thread::spawn(move || {
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(Error::Backend)
                    };
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Backend);
                }
            }
            if cancelled.load(Ordering::Relaxed) || start.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Limit);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let copied = std::io::copy(&mut stdout.take(limit + 1), output).map_err(|_| Error::Io);
    if !matches!(copied, Ok(n) if n <= limit) {
        cancel.store(true, Ordering::Relaxed);
    }
    let status = watcher.join().map_err(|_| Error::Backend)?;
    let bytes = copied?;
    if bytes > limit {
        return Err(Error::Limit);
    }
    status?;
    if bytes == 0 {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn fix_streaming_wav(file: &mut File) -> Result<(), Error> {
    let len = file.metadata().map_err(|_| Error::Io)?.len();
    file.rewind().map_err(|_| Error::Io)?;
    let mut header = [0; 12];
    file.read_exact(&mut header).map_err(|_| Error::Invalid)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || len > MAX_BYTES {
        return Err(Error::Invalid);
    }
    let mut offset = 12u64;
    loop {
        if offset + 8 > len || offset > 65536 {
            return Err(Error::Invalid);
        }
        file.seek(SeekFrom::Start(offset)).map_err(|_| Error::Io)?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).map_err(|_| Error::Invalid)?;
        if &chunk[..4] == b"data" {
            let data_len = len - offset - 8;
            if data_len == 0 || !data_len.is_multiple_of(2) {
                return Err(Error::Invalid);
            }
            file.seek(SeekFrom::Start(offset + 4))
                .map_err(|_| Error::Io)?;
            file.write_all(&(data_len as u32).to_le_bytes())
                .map_err(|_| Error::Io)?;
            file.seek(SeekFrom::Start(4)).map_err(|_| Error::Io)?;
            file.write_all(&((len - 8) as u32).to_le_bytes())
                .map_err(|_| Error::Io)?;
            return Ok(());
        }
        let size = u64::from(u32::from_le_bytes(
            chunk[4..].try_into().map_err(|_| Error::Invalid)?,
        ));
        offset = offset
            .checked_add(8 + size + size % 2)
            .ok_or(Error::Invalid)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_clock_rounds_both_boundaries_up() {
        assert_eq!(
            ranges(
                &[Cut {
                    start_ms: 1,
                    end_ms: 2
                }],
                44100,
                44100
            )
            .unwrap(),
            vec![(45, 89)]
        );
    }

    #[test]
    fn backend_deadline_kills_child() {
        let mut command = Command::new("ffmpeg");
        command
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-f",
                "s16le",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut output = tempfile::tempfile().unwrap();
        let start = Instant::now();
        assert!(matches!(
            run(
                command,
                &mut output,
                1024 * 1024,
                Duration::from_millis(100)
            ),
            Err(Error::Limit)
        ));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
