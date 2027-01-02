use super::*;

#[test]
fn review_preserves_exact_setting_separately_from_sdk_destination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic-original");
    std::fs::write(&path, b"synthetic original for a vote").unwrap();
    let key = "a".repeat(64);
    for (server, alias) in [
        ("https://metadata.invalid", "https://metadata.invalid/"),
        ("https://metadata.invalid/", "https://metadata.invalid"),
    ] {
        let review = Review::prepare(
            server,
            &key,
            &path,
            ReviewAction::Vote {
                observation: "synthetic".into(),
                value: VoteValue::Positive,
            },
        )
        .unwrap();
        assert_eq!(review.pending.server, "https://metadata.invalid/");
        let response = review.review().unwrap();
        assert_eq!(response["server"], server);
        let confirmation = response["confirmation"].as_str().unwrap();
        review.verify(server, &key, &path, confirmation).unwrap();
        assert!(matches!(
            review.verify(alias, &key, &path, confirmation),
            Err(Error::Confirmation)
        ));
    }
}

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
