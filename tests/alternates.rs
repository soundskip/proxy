use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    process::Command,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use soundskip_proxy::alternates::{self, Error, Level, Reason};

const START: usize = 32_000;
const END: usize = 64_000;

fn noise(seed: u64, count: usize) -> Vec<i16> {
    let mut state = seed;
    let mut smooth = 0.0;
    let mut previous = 0.0;
    (0..count)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let white = state as i32 as f64 / i32::MAX as f64;
            let t = i as f64 / 8000.0;
            let pole = 0.25 + 0.65 * (t * 1.73).sin().powi(2);
            smooth = pole * smooth + (1.0 - pole) * white;
            let high = white - previous;
            previous = white;
            ((0.55 * smooth + 0.2 * (t * 2.91).sin().powi(2) * high) * 18000.0) as i16
        })
        .collect()
}

fn wav(path: &Path, samples: &[i16]) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for &sample in samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
}

fn input(path: &Path) -> Value {
    let mut file = fs::File::open(path).unwrap();
    let mut hash = Sha256::new();
    let mut buffer = [0; 65_536];
    loop {
        let count = file.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    json!({"path": path, "sha256": digest})
}

fn reference(path: &Path, variant: &str, end: usize) -> Value {
    json!({
        "variant_id": variant, "audio": input(path),
        "start_sample": START, "end_sample": end, "manually_approved": true
    })
}

fn manifest(original: &Path, references: Vec<Value>) -> Value {
    json!({
        "schema_version": 1, "clock": "decoded-mono-pcm-8000hz",
        "complete_recordings": true, "break_id": "break-a",
        "original": input(original), "references": references
    })
}

fn suggest(value: &Value) -> Result<alternates::Suggestion, Error> {
    alternates::suggest(&serde_json::to_vec(value).unwrap())
}

#[test]
fn complete_known_alternatives_are_review_only_with_sample_clock_and_no_votes() {
    let dir = tempfile::tempdir().unwrap();
    let first = noise(123, 96_000);
    let mut second = first[..START].to_vec();
    second.extend(noise(456, 24_000));
    second.extend_from_slice(&first[END..]);
    let a = dir.path().join("a.wav");
    let b = dir.path().join("b.wav");
    wav(&a, &first);
    wav(&b, &second);
    let references = vec![
        reference(&a, "fill-a", END),
        reference(&b, "fill-b", 56_000),
    ];
    let mut coverage_samples = 0;
    let mut editorial_loss_samples = 0;
    for (path, variant, end, length) in [
        (&a, "fill-a", END, first.len()),
        (&b, "fill-b", 56_000, second.len()),
    ] {
        let out = suggest(&manifest(path, references.clone())).unwrap();
        assert_eq!(out.level, Level::ReviewOnly);
        assert!(out.advisory_only);
        assert!(!out.community_evidence_used);
        assert_eq!(out.reasons, [Reason::LocalOnly]);
        assert_eq!(out.clock, "decoded-mono-pcm-8000hz");
        assert_eq!(out.total_samples, length as u64);
        let candidate = out.candidate.unwrap();
        assert_eq!(candidate.matched_variant_ids, [variant]);
        assert_eq!(candidate.start_sample, START as u64);
        assert_eq!(candidate.end_sample, end as u64);
        coverage_samples += candidate.end_sample - candidate.start_sample;
        editorial_loss_samples += candidate.start_sample.abs_diff(START as u64)
            + candidate.end_sample.abs_diff(end as u64);
        assert_eq!(
            out.references
                .iter()
                .filter(|r| r.known_variant_matched)
                .count(),
            1
        );
        assert_eq!(out.references[0].source_id, input(&a)["sha256"]);
    }
    assert_eq!(coverage_samples, 56_000);
    assert_eq!(editorial_loss_samples, 0);
    eprintln!(
        "synthetic known alternatives: coverage=56000/56000 samples; editorial loss=0 samples"
    );
}

#[test]
fn unknown_repeated_editorially_changed_and_residual_fills_withhold() {
    let dir = tempfile::tempdir().unwrap();
    let source = noise(123, 96_000);
    let source_path = dir.path().join("reference.wav");
    wav(&source_path, &source);
    let refs = vec![reference(&source_path, "fill-a", END)];
    let mut unknown = source.clone();
    unknown[START..END].copy_from_slice(&noise(555, END - START));
    let mut changed = source.clone();
    changed[40_000..44_000].copy_from_slice(&noise(777, 4000));
    let mut repeated = source.clone();
    repeated.extend_from_slice(&source);
    let mut residual = source[..48_000].to_vec();
    residual.extend(noise(991, 8000));
    residual.extend_from_slice(&source[48_000..]);
    let mut removed = source[..START].to_vec();
    removed.extend_from_slice(&source[END..]);
    for (i, samples) in [unknown, changed, repeated, residual, removed]
        .into_iter()
        .enumerate()
    {
        let path = dir.path().join(format!("original-{i}.wav"));
        wav(&path, &samples);
        let out = suggest(&manifest(&path, refs.clone())).unwrap();
        assert_eq!(out.level, Level::Withhold);
        assert!(out.candidate.is_none());
        assert_eq!(out.reasons, [Reason::NoCompleteKnownVariant]);
        assert!(out.references.iter().all(|r| !r.known_variant_matched));
    }
    eprintln!(
        "synthetic negative controls: 5/5 withheld; wrong candidates=0; editorial loss=0 samples"
    );
}

#[test]
fn identical_source_bytes_dedupe_even_under_variant_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    let alias = dir.path().join("alias.wav");
    wav(&a, &noise(123, 96_000));
    fs::copy(&a, &alias).unwrap();
    let out = suggest(&manifest(
        &a,
        vec![reference(&a, "first", END), reference(&alias, "alias", END)],
    ))
    .unwrap();
    assert_eq!(out.duplicate_references_ignored, 1);
    assert_eq!(out.references.len(), 1);
    assert_eq!(out.level, Level::ReviewOnly);
    assert_eq!(out.candidate.unwrap().matched_variant_ids, ["first"]);
    let mut conflicting = reference(&alias, "alias", END);
    conflicting["start_sample"] = json!(40_000);
    assert!(matches!(
        suggest(&manifest(
            &a,
            vec![reference(&a, "first", END), conflicting]
        )),
        Err(Error::Manifest)
    ));
}

#[test]
fn digest_binds_reference_and_original_and_errors_do_not_leak_paths() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("private-listening-secret.wav");
    wav(&a, &noise(123, 96_000));
    let valid = manifest(&a, vec![reference(&a, "fill-a", END)]);
    for reference_digest in [true, false] {
        let mut bad = valid.clone();
        let target = if reference_digest {
            &mut bad["references"][0]["audio"]
        } else {
            &mut bad["original"]
        };
        target["sha256"] = json!("0".repeat(64));
        let error = suggest(&bad).err().unwrap();
        assert!(matches!(error, Error::Digest));
        assert!(!format!("{error:?} {error}").contains("private-listening-secret"));
    }
    wav(&a, &noise(999, 96_000));
    assert!(matches!(suggest(&valid), Err(Error::Digest)));
}

#[test]
fn schema_approval_clocks_bounds_and_identifiers_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    wav(&a, &noise(123, 96_000));
    let valid = manifest(&a, vec![reference(&a, "fill-a", END)]);
    let mut invalid = Vec::new();
    for (pointer, value) in [
        ("/schema_version", json!(2)),
        ("/clock", json!("raw-mp3-frame-ms")),
        ("/complete_recordings", json!(false)),
        ("/break_id", json!("https://private.invalid/secret")),
        ("/references/0/manually_approved", json!(false)),
        ("/references/0/start_sample", json!(END)),
        ("/references/0/end_sample", json!(u64::MAX)),
        ("/references/0/variant_id", json!("x".repeat(65))),
        ("/references/0/audio/path", json!("relative.wav")),
        ("/references/0/audio/sha256", json!("A".repeat(64))),
        (
            "/original/path",
            json!("https://private.invalid/secret.wav"),
        ),
        ("/references", json!([])),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        invalid.push(bad);
    }
    let mut unknown = valid.clone();
    unknown["votes"] = json!(["sponsor", "sponsor"]);
    invalid.push(unknown);
    let mut unknown = valid.clone();
    unknown["references"][0]["audio"]["credential"] = json!("secret");
    invalid.push(unknown);
    let mut too_many = valid.clone();
    too_many["references"] = json!(vec![valid["references"][0].clone(); 33]);
    invalid.push(too_many);
    for bad in invalid {
        assert!(matches!(suggest(&bad), Err(Error::Manifest)));
    }
    assert!(matches!(
        alternates::suggest(&vec![b' '; 65_537]),
        Err(Error::Limit)
    ));
    let mut missing = valid.clone();
    missing["original"]["path"] = json!(dir.path().join("missing.wav"));
    let error = suggest(&missing).err().unwrap();
    assert!(matches!(error, Error::Input));
    assert_eq!(error.to_string(), "local alternate input unavailable");
}

#[test]
fn invalid_out_of_recording_and_truncated_audio_never_produce_a_suggestion() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    wav(&a, &noise(123, 96_000));
    let mut bad_marks = reference(&a, "fill-a", END);
    bad_marks["end_sample"] = json!(120_000);
    assert!(matches!(
        suggest(&manifest(&a, vec![bad_marks])),
        Err(Error::Matching)
    ));
    let invalid = dir.path().join("invalid.wav");
    fs::write(&invalid, b"not audio").unwrap();
    assert!(matches!(
        suggest(&manifest(&invalid, vec![reference(&a, "fill-a", END)])),
        Err(Error::Audio)
    ));
    let truncated = dir.path().join("truncated.wav");
    let bytes = fs::read(&a).unwrap();
    fs::write(&truncated, &bytes[..bytes.len() - 8000]).unwrap();
    assert!(matches!(
        suggest(&manifest(&truncated, vec![reference(&a, "fill-a", END)])),
        Err(Error::Audio)
    ));
}

#[test]
fn real_mp3_uses_sdk_decoded_sample_clock_and_rejects_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("source.wav");
    let mp3 = dir.path().join("source.mp3");
    wav(&a, &noise(123, 96_000));
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&a)
        .args([
            "-ar",
            "44100",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "96k",
            "-write_xing",
            "1",
        ])
        .arg(&mp3)
        .output()
        .expect("FFmpeg with libmp3lame is required for the real MP3 fixture");
    assert!(output.status.success(), "synthetic MP3 encoding failed");
    let out = suggest(&manifest(&mp3, vec![reference(&mp3, "mp3-fill", END)])).unwrap();
    assert_eq!(out.level, Level::ReviewOnly);
    assert_eq!(out.clock, "decoded-mono-pcm-8000hz");
    assert!(out.total_samples >= 96_000);
    let candidate = out.candidate.unwrap();
    assert_eq!(candidate.start_sample, START as u64);
    assert_eq!(candidate.end_sample, END as u64);
    let disguised = dir.path().join("mp3-disguised.wav");
    fs::copy(&mp3, &disguised).unwrap();
    assert!(matches!(
        suggest(&manifest(&a, vec![reference(&disguised, "fill-a", END)])),
        Err(Error::Audio)
    ));
    let unverified = dir.path().join("unverified.mp3");
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&a)
        .args([
            "-ar",
            "44100",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "96k",
            "-write_xing",
            "0",
        ])
        .arg(&unverified)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(matches!(
        suggest(&manifest(&unverified, vec![reference(&a, "fill-a", END)])),
        Err(Error::Audio)
    ));
    let bytes = fs::read(&mp3).unwrap();
    fs::write(&mp3, &bytes[..bytes.len() - 8000]).unwrap();
    assert!(matches!(
        suggest(&manifest(&mp3, vec![reference(&a, "fill-a", END)])),
        Err(Error::Audio)
    ));
}

#[test]
fn mpeg_versions_and_frame_rates_remain_supported_with_real_sdk_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    wav(&source, &noise(123, 96_000));
    for rate in [8000, 22050, 32000, 48000] {
        let mp3 = dir.path().join(format!("source-{rate}.mp3"));
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&source)
            .args([
                "-ar",
                &rate.to_string(),
                "-c:a",
                "libmp3lame",
                "-b:a",
                "32k",
                "-write_xing",
                "1",
            ])
            .arg(&mp3)
            .output()
            .expect("FFmpeg with libmp3lame is required for MPEG version controls");
        assert!(output.status.success(), "synthetic MP3 encoding failed");
        let out = suggest(&manifest(&mp3, vec![reference(&mp3, "fill-a", END)])).unwrap();
        assert_eq!(out.level, Level::ReviewOnly);
        assert!(out.total_samples >= 96_000);
    }
}

#[test]
fn actual_formats_must_match_extensions_for_originals_and_references() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    wav(&source, &noise(123, 96_000));
    let mut unsupported = vec![source.clone()];
    for (extension, codec) in [
        ("m4a", "aac"),
        ("aac", "aac"),
        ("mp2", "mp2"),
        ("flac", "flac"),
    ] {
        let encoded = dir.path().join(format!("encoded.{extension}"));
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&source)
            .args(["-ar", "44100", "-c:a", codec])
            .arg(&encoded)
            .output()
            .expect("FFmpeg is required for synthetic format controls");
        assert!(output.status.success(), "synthetic format encoding failed");
        unsupported.push(encoded);
    }
    let prefixed = dir.path().join("prefixed.m4a");
    let mut bytes = vec![0; 417];
    bytes[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    bytes.extend(fs::read(&unsupported[1]).unwrap());
    fs::write(&prefixed, bytes).unwrap();
    unsupported.push(prefixed);
    for encoded in unsupported {
        for extension in ["wav", "mp3"] {
            if encoded == source && extension == "wav" {
                continue;
            }
            let disguised = dir.path().join(format!("private-disguised.{extension}"));
            fs::copy(&encoded, &disguised).unwrap();
            for value in [
                manifest(&disguised, vec![reference(&source, "fill-a", END)]),
                manifest(&source, vec![reference(&disguised, "fill-a", END)]),
            ] {
                let error = suggest(&value)
                    .err()
                    .expect("disguised format was accepted");
                assert!(matches!(error, Error::Audio));
                assert!(!format!("{error:?} {error}").contains("private-disguised"));
            }
        }
    }
}

#[test]
fn malformed_or_excessive_id3_metadata_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    wav(&source, &noise(123, 96_000));
    let bad = dir.path().join("bad.mp3");
    for bytes in [
        b"ID3".as_slice(),
        b"ID3\x05\0\0\0\0\0\0",
        b"ID3\x04\0\0\x80\0\0\0",
        b"ID3\x04\0\0\x7f\x7f\x7f\x7f",
        b"ID3\x04\0\x10\0\0\0\0not-footer",
        b"ID3\x04\0\0\0\0\0\0\xff\xfd\x90\0",
    ] {
        fs::write(&bad, bytes).unwrap();
        assert!(matches!(
            suggest(&manifest(&bad, vec![reference(&source, "fill-a", END)])),
            Err(Error::Audio)
        ));
    }
}

#[test]
fn explicit_disk_scratch_handles_large_snapshot_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = dir.path().join("scratch");
    fs::create_dir(&scratch).unwrap();
    let source = dir.path().join("large.wav");
    wav(&source, &noise(123, 96_000));
    // Ignored container bytes exercise snapshot storage without hours of decoding.
    let mut file = fs::OpenOptions::new().write(true).open(&source).unwrap();
    let length = file.seek(SeekFrom::End(0)).unwrap();
    let padding = 65 * 1024 * 1024_u32;
    file.write_all(b"JUNK").unwrap();
    file.write_all(&padding.to_le_bytes()).unwrap();
    let length = length + 8 + u64::from(padding);
    file.set_len(length).unwrap();
    file.seek(SeekFrom::Start(4)).unwrap();
    file.write_all(&((length - 8) as u32).to_le_bytes())
        .unwrap();
    drop(file);
    assert!(length > 64 * 1024 * 1024);
    let value = manifest(&source, vec![reference(&source, "fill-a", END)]);
    let json = serde_json::to_vec(&value).unwrap();
    let out = alternates::suggest_in(&json, &scratch).unwrap();
    assert_eq!(out.level, Level::ReviewOnly);
    assert_eq!(out.total_samples, 96_000);
    assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);

    let mut bad_digest = value;
    bad_digest["references"][0]["audio"]["sha256"] = json!("0".repeat(64));
    assert!(matches!(
        alternates::suggest_in(&serde_json::to_vec(&bad_digest).unwrap(), &scratch),
        Err(Error::Digest)
    ));
    assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
    assert!(matches!(
        alternates::suggest_in(&json, scratch.join("missing-private-scratch")),
        Err(Error::Input)
    ));
    assert!(matches!(
        alternates::suggest_in(&json, &source),
        Err(Error::Input)
    ));
    assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
}

#[test]
fn duplicate_variant_ids_cannot_refer_to_different_sources() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    let b = dir.path().join("b.wav");
    wav(&a, &noise(123, 96_000));
    wav(&b, &noise(456, 96_000));
    assert!(matches!(
        suggest(&manifest(
            &a,
            vec![reference(&a, "same", END), reference(&b, "same", END)]
        )),
        Err(Error::Manifest)
    ));
}

#[test]
fn oversized_and_non_regular_inputs_are_rejected_before_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    wav(&a, &noise(123, 96_000));
    let mut value = manifest(&a, vec![reference(&a, "fill-a", END)]);
    let huge = dir.path().join("huge.wav");
    fs::File::create(&huge)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
    value["original"] = json!({"path": huge, "sha256": "0".repeat(64)});
    assert!(matches!(suggest(&value), Err(Error::Limit)));
    let directory = dir.path().join("directory.wav");
    fs::create_dir(&directory).unwrap();
    value["original"]["path"] = json!(directory);
    assert!(matches!(suggest(&value), Err(Error::Input)));
    #[cfg(unix)]
    {
        let symlink = dir.path().join("symlink.wav");
        std::os::unix::fs::symlink(&a, &symlink).unwrap();
        value["original"] = input(&symlink);
        assert!(matches!(suggest(&value), Err(Error::Input)));
    }
}

#[test]
fn run_reads_a_private_manifest_file_without_writing_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.wav");
    wav(&a, &noise(123, 96_000));
    let path = dir.path().join("manifest.json");
    fs::write(
        &path,
        serde_json::to_vec(&manifest(&a, vec![reference(&a, "fill-a", END)])).unwrap(),
    )
    .unwrap();
    let before = fs::read(&a).unwrap();
    alternates::run(alternates::AlternateArgs { manifest: path }).unwrap();
    assert_eq!(fs::read(&a).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn cli_args_accept_only_the_explicit_local_manifest_option() {
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: alternates::AlternateArgs,
    }
    use clap::Parser;
    let args = Cli::try_parse_from(["alternates", "--manifest", "-"])
        .unwrap()
        .args;
    assert_eq!(args.manifest, Path::new("-"));
    assert!(Cli::try_parse_from(["alternates"]).is_err());
    assert!(Cli::try_parse_from(["alternates", "--manifest", "-", "--approve"]).is_err());
}
