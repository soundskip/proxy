use super::*;

#[test]
fn ambiguous_pcm_and_encoded_audio_cannot_prepare_submit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.wav");
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..48000 {
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();
    assert!(
        Review::prepare(
            "https://metadata.invalid/",
            &"a".repeat(64),
            &path,
            ReviewAction::Submit {
                start_ms: 2000,
                end_ms: 3000
            }
        )
        .is_err()
    );
    std::fs::write(&path, b"ID3 synthetic encoded source").unwrap();
    assert!(
        Review::prepare(
            "https://metadata.invalid/",
            &"a".repeat(64),
            &path,
            ReviewAction::Submit {
                start_ms: 2000,
                end_ms: 3000
            }
        )
        .is_err()
    );
}
