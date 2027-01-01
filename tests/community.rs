use soundskip_proxy::community::{self, Clock, Command, CommunityArgs, SourceArgs};
use std::{fs, thread, time::Duration};
use tempfile::TempDir;
use tiny_http::{Header, Response, Server};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn wav(directory: &TempDir) -> std::path::PathBuf {
    let path = directory.path().join("original.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    let mut seed = 197u32;
    for _ in 0..48000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        writer.write_sample((seed >> 16) as i16).unwrap();
    }
    writer.finalize().unwrap();
    path
}
fn run(command: Command) -> Result<(), community::Error> {
    community::run(CommunityArgs { command })
}
fn mark(directory: &TempDir, original: &std::path::Path) -> std::path::PathBuf {
    let path = directory.path().join("mark.json");
    run(Command::Mark {
        source: SourceArgs {
            original: original.into(),
            public_key: KEY.into(),
        },
        clock: Clock::Pcm8kSamples,
        start_ms: 2000,
        end_ms: 3000,
        output: path.clone(),
    })
    .unwrap();
    path
}
fn serve(responses: Vec<(u16, Vec<u8>)>) -> (String, thread::JoinHandle<()>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let handle = thread::spawn(move || {
        for (status, bytes) in responses {
            let request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .expect("expected lookup");
            assert_eq!(request.method().as_str(), "GET");
            assert_eq!(request.url(), format!("/v1/episodes/{KEY}/segments"));
            assert!(
                !request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("Authorization"))
            );
            request
                .respond(
                    Response::from_data(bytes)
                        .with_status_code(status)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                )
                .unwrap();
        }
    });
    (base, handle)
}

#[test]
fn local_mark_verify_and_prepare_do_not_write_upstream() {
    let directory = TempDir::new().unwrap();
    let original = wav(&directory);
    let marked = mark(&directory, &original);
    run(Command::Verify {
        original: original.clone(),
        mark: marked.clone(),
    })
    .unwrap();
    let output = directory.path().join("pending.json");
    run(Command::Submit {
        original: original.clone(),
        mark: marked.clone(),
        server: "https://unreachable.invalid".into(),
        output: output.clone(),
    })
    .unwrap();
    let pending: serde_json::Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(pending["action"]["operation"], "submit");
    assert_eq!(
        pending["action"]["idempotency_key"].as_str().unwrap().len(),
        64
    );
    run(Command::Review {
        pending: output.clone(),
    })
    .unwrap();
    assert!(
        run(Command::Submit {
            original: original.clone(),
            mark: marked.clone(),
            server: "https://unreachable.invalid".into(),
            output
        })
        .is_err()
    );
    let mut writer = fs::OpenOptions::new().append(true).open(&original).unwrap();
    std::io::Write::write_all(&mut writer, b"changed").unwrap();
    assert!(matches!(
        run(Command::Verify {
            original,
            mark: marked
        }),
        Err(community::Error::Digest)
    ));
}

#[test]
fn fresh_loopback_lookup_handles_withdrawal_and_preserves_original() {
    let directory = TempDir::new().unwrap();
    let original = wav(&directory);
    let before = fs::read(&original).unwrap();
    let marked = mark(&directory, &original);
    let mark: serde_json::Value = serde_json::from_slice(&fs::read(marked).unwrap()).unwrap();
    let bytes = serde_json::to_vec(&mark["document"]).unwrap();
    let (server, handle) = serve(vec![(200, bytes), (404, vec![])]);
    let proposal = community::lookup(&server, KEY, &original).unwrap().unwrap();
    assert!(matches!(proposal.clock, Clock::Pcm8kSamples));
    assert_eq!(proposal.source_digest.len(), 64);
    assert_eq!(
        (proposal.intervals[0].start_ms, proposal.intervals[0].end_ms),
        (2000, 3000)
    );
    assert!(
        community::lookup(&server, KEY, &original)
            .unwrap()
            .is_none()
    );
    handle.join().unwrap();
    assert_eq!(fs::read(original).unwrap(), before);
}

#[test]
fn mismatched_and_empty_community_documents_never_propose_edits() {
    let directory = TempDir::new().unwrap();
    let original = wav(&directory);
    let (server, handle) = serve(vec![
        (
            200,
            format!(
                "{{\"version\":1,\"episodeKey\":\"{}\",\"segments\":[]}}",
                "a".repeat(64)
            )
            .into_bytes(),
        ),
        (
            200,
            format!("{{\"version\":1,\"episodeKey\":\"{KEY}\",\"segments\":[]}}").into_bytes(),
        ),
        (302, vec![]),
    ]);
    assert!(community::lookup(&server, KEY, &original).is_err());
    assert!(
        community::lookup(&server, KEY, &original)
            .unwrap()
            .is_none()
    );
    assert!(community::lookup(&server, KEY, &original).is_err());
    handle.join().unwrap();
}

#[test]
fn mp3_marks_keep_encoded_clock_and_never_claim_decoded_time() {
    let directory = TempDir::new().unwrap();
    let original = directory.path().join("synthetic.mp3");
    // Structural synthetic frames exercise SDK identity, not a playable recording.
    let bytes: Vec<u8> = (0u32..80)
        .flat_map(|id| {
            let mut frame = vec![0; 417];
            frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
            frame[100..104].copy_from_slice(&id.to_le_bytes());
            frame
        })
        .collect();
    fs::write(&original, &bytes).unwrap();
    let parsed = soundskip::mp3::Mp3Audio::from_bytes(&bytes).unwrap();
    let output = directory.path().join("mark.json");
    run(Command::Mark {
        source: SourceArgs {
            original: original.clone(),
            public_key: KEY.into(),
        },
        clock: Clock::Mp3EncodedFrames,
        start_ms: parsed.boundary_ms(20).unwrap(),
        end_ms: parsed.boundary_ms(40).unwrap(),
        output: output.clone(),
    })
    .unwrap();
    run(Command::Verify {
        original,
        mark: output.clone(),
    })
    .unwrap();
    let mut mark: serde_json::Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(mark["clock"], "mp3_encoded_frames");
    mark["clock"] = "pcm8k_samples".into();
    fs::write(&output, serde_json::to_vec(&mark).unwrap()).unwrap();
    assert!(
        run(Command::Verify {
            original: directory.path().join("synthetic.mp3"),
            mark: output
        })
        .is_err()
    );
}

#[test]
fn private_sources_and_missing_confirmation_fail_before_network() {
    assert!(
        run(Command::Identify {
            kind: community::IdentityKind::Feed,
            podcast: "https://private.invalid/token".into(),
            episode_guid: "g".into(),
            public_source: false
        })
        .is_err()
    );
    let directory = TempDir::new().unwrap();
    assert!(matches!(
        run(Command::Send {
            original: directory.path().join("missing"),
            pending: directory.path().join("missing"),
            confirm: String::new(),
            credential_file: "-".into(),
            public_source: false,
            invited: true,
            rights_confirmed: true
        }),
        Err(community::Error::Confirmation)
    ));
    assert!(
        !community::Error::Community
            .to_string()
            .contains("private.invalid")
    );
}

#[test]
fn oversized_and_nonregular_files_are_rejected() {
    let directory = TempDir::new().unwrap();
    let original = directory.path().join("huge");
    fs::File::create(&original)
        .unwrap()
        .set_len(128 * 1024 * 1024 + 1)
        .unwrap();
    assert!(community::lookup("http://127.0.0.1:1", KEY, &original).is_err());
    assert!(community::lookup("http://127.0.0.1:1", KEY, directory.path()).is_err());
}

#[test]
fn wrong_rendition_declines_instead_of_using_reference_times() {
    let directory = TempDir::new().unwrap();
    let original = wav(&directory);
    let marked = mark(&directory, &original);
    let mark: serde_json::Value = serde_json::from_slice(&fs::read(marked).unwrap()).unwrap();
    let (server, handle) = serve(vec![(200, serde_json::to_vec(&mark["document"]).unwrap())]);
    let mut bytes = fs::read(&original).unwrap();
    bytes[44..].fill(0);
    fs::write(&original, bytes).unwrap();
    assert!(community::lookup(&server, KEY, &original).is_err());
    handle.join().unwrap();
}

#[test]
fn command_group_embeds_under_parent_clap_subcommand() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Root,
    }
    #[derive(clap::Subcommand)]
    enum Root {
        Community(CommunityArgs),
    }
    let parsed = Cli::try_parse_from([
        "soundskip-proxy",
        "community",
        "mark",
        "--original",
        "original.wav",
        "--public-key",
        KEY,
        "--clock",
        "pcm8k-samples",
        "--start-ms",
        "2000",
        "--end-ms",
        "3000",
        "--output",
        "mark.json",
    ])
    .unwrap();
    let Root::Community(args) = parsed.command;
    assert!(matches!(
        args.command,
        Command::Mark {
            clock: Clock::Pcm8kSamples,
            ..
        }
    ));
    assert!(
        Cli::try_parse_from([
            "soundskip-proxy",
            "community",
            "send",
            "--credential",
            "secret"
        ])
        .is_err()
    );
}
