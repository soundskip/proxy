use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use soundskip_proxy::audio::{self, Cut, Error};

const BUDGET: u64 = 16 * 1024 * 1024;

fn wav(path: &Path, rate: u32, channels: u16, seconds: u32) -> Vec<i16> {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    let mut samples = Vec::new();
    for frame in 0..rate * seconds {
        let frequency = match frame / rate {
            0 => 431.0,
            1 => 1823.0,
            _ => 719.0,
        };
        let value = (12000.0
            * (std::f64::consts::TAU * frequency * f64::from(frame) / f64::from(rate)).sin())
            as i16;
        for _ in 0..channels {
            writer.write_sample(value).unwrap();
            samples.push(value);
        }
    }
    writer.finalize().unwrap();
    samples
}

fn samples(path: &Path) -> (hound::WavSpec, Vec<i16>) {
    let mut reader = hound::WavReader::open(path).unwrap();
    (
        reader.spec(),
        reader.samples::<i16>().map(Result::unwrap).collect(),
    )
}

fn mp3(source: &Path, output: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(source)
        .args([
            "-map_metadata",
            "-1",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-threads",
            "1",
        ])
        .arg(output)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("FFmpeg is required for the audio tests");
    assert!(status.success());
}

#[test]
fn wav_removes_only_approved_samples_and_preview_copies_original() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    let values = wav(&original, 8000, 1, 4);
    let before = fs::read(&original).unwrap();
    let preview = dir.path().join("preview.wav");
    let receipt = audio::preview(&original, "audio/wav", &preview, BUDGET).unwrap();
    assert_eq!(receipt.mime, "audio/wav");
    assert_eq!(receipt.bytes, before.len() as u64);
    assert_eq!(fs::read(preview).unwrap(), before);
    let output = dir.path().join("edited.wav");
    let receipt = audio::render(
        &original,
        "audio/wav",
        &[
            Cut {
                start_ms: 500,
                end_ms: 1000,
            },
            Cut {
                start_ms: 2000,
                end_ms: 2500,
            },
        ],
        &output,
        BUDGET,
    )
    .unwrap();
    let expected: Vec<_> = values[..4000]
        .iter()
        .chain(&values[8000..16000])
        .chain(&values[20000..])
        .copied()
        .collect();
    assert_eq!(samples(&output).1, expected);
    assert_eq!(receipt.bytes, fs::metadata(output).unwrap().len());
    assert_eq!(fs::read(original).unwrap(), before);
    // 8,000 approved frames removed; all 24,000 editorial frames retained exactly.
    assert_eq!(values.len() - expected.len(), 8000);
}

#[test]
fn invalid_plans_never_create_output() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    wav(&original, 8000, 1, 3);
    let invalid = [
        vec![],
        vec![Cut {
            start_ms: 1000,
            end_ms: 1000,
        }],
        vec![Cut {
            start_ms: 2000,
            end_ms: 1000,
        }],
        vec![Cut {
            start_ms: 0,
            end_ms: 3001,
        }],
        vec![Cut {
            start_ms: 0,
            end_ms: 3000,
        }],
        vec![
            Cut {
                start_ms: 1000,
                end_ms: 2000,
            },
            Cut {
                start_ms: 500,
                end_ms: 700,
            },
        ],
        vec![
            Cut {
                start_ms: 0,
                end_ms: 1000,
            },
            Cut {
                start_ms: 500,
                end_ms: 1500,
            },
        ],
    ];
    for cuts in invalid {
        let output = dir.path().join("absent.wav");
        assert!(matches!(
            audio::render(&original, "audio/wav", &cuts, &output, BUDGET),
            Err(Error::Cuts)
        ));
        assert!(!output.exists());
    }
    assert!(serde_json::from_str::<Cut>(r#"{"start_ms":0,"end_ms":1,"clock":"encoded"}"#).is_err());
    assert!(serde_json::from_str::<Cut>(r#"{"start_ms":-1,"end_ms":1}"#).is_err());
}

#[test]
fn unsupported_corrupt_and_oversized_wav_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    let output = dir.path().join("absent.wav");
    wav(&original, 44100, 2, 1);
    assert!(matches!(
        audio::preview(&original, "audio/wav", &output, BUDGET),
        Err(Error::Unsupported)
    ));
    wav(&original, 8000, 1, 3);
    assert!(matches!(
        audio::preview(&original, "audio/aac", &output, BUDGET),
        Err(Error::Unsupported)
    ));
    assert!(matches!(
        audio::preview(&original, "audio/wav", &output, 50),
        Err(Error::Limit)
    ));
    assert!(matches!(
        audio::render(
            &original,
            "audio/wav",
            &[Cut {
                start_ms: 0,
                end_ms: 1000
            }],
            &output,
            50
        ),
        Err(Error::Limit)
    ));
    let mut bytes = fs::read(&original).unwrap();
    bytes.truncate(bytes.len() - 3);
    fs::write(&original, bytes).unwrap();
    assert!(audio::preview(&original, "audio/wav", &output, BUDGET).is_err());
    assert!(!output.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn wav_cannot_hide_a_second_audio_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    wav(&original, 8000, 1, 1);
    let mut bytes = fs::read(&original).unwrap();
    bytes.extend_from_slice(b"data\x02\x00\x00\x00\x01\x00");
    let riff_size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    fs::write(&original, bytes).unwrap();
    let output = dir.path().join("absent.wav");
    assert!(matches!(
        audio::preview(&original, "audio/wav", &output, BUDGET),
        Err(Error::Invalid)
    ));
    assert!(!output.exists());
}

#[test]
fn new_destination_and_original_are_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    wav(&original, 8000, 1, 1);
    let before = fs::read(&original).unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/wav", &original, BUDGET),
        Err(Error::Exists)
    ));
    let output = dir.path().join("existing.wav");
    fs::write(&output, b"sentinel").unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/wav", &output, BUDGET),
        Err(Error::Exists)
    ));
    assert_eq!(fs::read(output).unwrap(), b"sentinel");
    assert_eq!(fs::read(original).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.wav");
    wav(&original, 8000, 1, 1);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&original, &link).unwrap();
    assert!(audio::preview(&link, "audio/wav", &dir.path().join("new"), BUDGET).is_err());
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/wav", &link, BUDGET),
        Err(Error::Exists)
    ));
}

#[test]
fn truncated_mp3_and_inconsistent_frame_metadata_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("synthetic.wav");
    wav(&source, 44100, 2, 3);
    let original = dir.path().join("synthetic.mp3");
    mp3(&source, &original);
    let bytes = fs::read(&original).unwrap();
    let output = dir.path().join("absent.wav");
    fs::write(&original, &bytes[..bytes.len() - 1]).unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/mpeg", &output, BUDGET),
        Err(Error::Invalid)
    ));
    // Even a frame-aligned truncation must disagree with the intact Info frame count.
    let mut frame_aligned = bytes.clone();
    let info = frame_aligned.windows(4).position(|v| v == b"Info").unwrap();
    frame_aligned[info + 8..info + 12].copy_from_slice(&1u32.to_be_bytes());
    fs::write(&original, frame_aligned).unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/mpeg", &output, BUDGET),
        Err(Error::Invalid)
    ));
    assert!(!output.exists());
}

#[test]
fn low_rate_mono_mp3_also_edits_and_respects_output_budget() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("synthetic.wav");
    wav(&source, 8000, 1, 3);
    let original = dir.path().join("synthetic.mp3");
    mp3(&source, &original);
    let output = dir.path().join("edited.mp3");
    let cuts = [Cut {
        start_ms: 1000,
        end_ms: 2000,
    }];
    assert!(matches!(
        audio::render(&original, "audio/mpeg", &cuts, &output, 1000),
        Err(Error::Limit)
    ));
    assert!(!output.exists());
    audio::render(&original, "audio/mpeg", &cuts, &output, BUDGET).unwrap();
    let preview = dir.path().join("after.wav");
    audio::preview(&output, "audio/mpeg", &preview, BUDGET).unwrap();
    let (spec, values) = samples(&preview);
    assert_eq!((spec.channels, spec.sample_rate), (1, 8000));
    assert!((16000..=19456).contains(&values.len()));
}

fn power(values: &[i16], rate: u32, frequency: f64) -> f64 {
    let (mut real, mut imaginary) = (0.0, 0.0);
    for (index, value) in values.iter().enumerate() {
        let phase = std::f64::consts::TAU * frequency * index as f64 / f64::from(rate);
        real += f64::from(*value) * phase.cos();
        imaginary += f64::from(*value) * phase.sin();
    }
    (real * real + imaginary * imaginary) / (values.len() as f64).powi(2)
}

#[test]
fn real_mp3_preview_and_render_remove_middle_marker_on_decoded_clock() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("synthetic.wav");
    wav(&source, 44100, 2, 3);
    let original = dir.path().join("synthetic.mp3");
    mp3(&source, &original);
    let original_bytes = fs::read(&original).unwrap();
    let preview = dir.path().join("before.wav");
    let receipt = audio::preview(&original, "audio/mpeg", &preview, BUDGET).unwrap();
    assert_eq!(receipt.mime, "audio/wav");
    let (spec, before) = samples(&preview);
    assert_eq!((spec.sample_rate, spec.channels), (44100, 2));
    assert_eq!(before.len(), 44100 * 3 * 2);
    let output = dir.path().join("edited.mp3");
    let receipt = audio::render(
        &original,
        "audio/mpeg",
        &[Cut {
            start_ms: 1000,
            end_ms: 2000,
        }],
        &output,
        BUDGET,
    )
    .unwrap();
    assert_eq!(receipt.mime, "audio/mpeg");
    assert_eq!(receipt.bytes, fs::metadata(&output).unwrap().len());
    let after = dir.path().join("after.wav");
    audio::preview(&output, "audio/mpeg", &after, BUDGET).unwrap();
    let (after_spec, values) = samples(&after);
    assert_eq!(after_spec, spec);
    let mono: Vec<_> = values.iter().step_by(2).copied().collect();
    assert!((88200..=88200 + 3456).contains(&mono.len()));
    let first = &mono[10000..30000];
    let last = &mono[60000..80000];
    assert!(power(first, 44100, 431.0) > 1_000_000.0);
    assert!(power(last, 44100, 719.0) > 1_000_000.0);
    assert!(power(first, 44100, 1823.0) < 1000.0);
    assert!(power(last, 44100, 1823.0) < 1000.0);
    // Exclude the encoded seam/padding; the removed marker must be absent throughout the retained interior.
    assert!(power(&mono[5000..mono.len() - 5000], 44100, 1823.0) < 1000.0);
    assert_eq!(fs::read(original).unwrap(), original_bytes);
}

#[test]
fn mp3_limits_bad_content_and_redacted_errors_leave_no_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("secret-source.wav");
    wav(&source, 8000, 1, 3);
    let original = dir.path().join("secret.mp3");
    mp3(&source, &original);
    let output = dir.path().join("absent.wav");
    let error = audio::preview(&original, "audio/mpeg", &output, 1000)
        .err()
        .unwrap();
    assert!(matches!(error, Error::Limit));
    assert!(!error.to_string().contains("secret"));
    assert!(!output.exists());
    fs::write(&original, b"https://private.invalid/secret-token").unwrap();
    assert!(audio::preview(&original, "audio/mpeg", &output, BUDGET).is_err());
    assert!(audio::preview(&source, "audio/mpeg", &output, BUDGET).is_err());
    assert!(!output.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    fs::OpenOptions::new()
        .write(true)
        .open(&original)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
    assert!(matches!(
        audio::preview(&original, "audio/mpeg", &output, BUDGET),
        Err(Error::Limit)
    ));
}
