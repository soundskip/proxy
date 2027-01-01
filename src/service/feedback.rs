use super::Engine;
use crate::community::web::{self, Review, ReviewAction};
use serde::Deserialize;
use serde_json::Value;
use soundskip::client::{Transport, http::HttpTransport};

type Result<T> = std::result::Result<T, &'static str>;
const STALE: &str = "Community review expired; reopen this public episode.";
const INVALID: &str = "Invalid community request.";

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Selection {
    feed: String,
    episode: String,
    version: String,
    server: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    #[serde(flatten)]
    selection: Selection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    #[serde(flatten)]
    selection: Selection,
    action: ReviewAction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    #[serde(flatten)]
    selection: Selection,
    confirmation: String,
    credential: String,
    public_source: bool,
    invited: bool,
    rights_confirmed: bool,
}

struct Pending {
    selection: Selection,
    review: Review,
}

#[derive(Default)]
pub(crate) struct Feedback {
    pending: Option<Pending>,
}

impl Feedback {
    pub(crate) fn call(&mut self, engine: &Engine, name: &str, body: &[u8]) -> Result<Value> {
        self.call_with(engine, name, body, HttpTransport::new())
    }

    fn call_with<T: Transport>(
        &mut self,
        engine: &Engine,
        name: &str,
        body: &[u8],
        transport: T,
    ) -> Result<Value> {
        if name == "prepare" {
            self.pending = None;
        }
        if body.len() > 64 * 1024
            || body.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{')
        {
            return Err(INVALID);
        }
        let _operation = engine.operation.lock().map_err(|_| STALE)?;
        match name {
            "lookup" => {
                let request: Lookup = serde_json::from_slice(body).map_err(|_| INVALID)?;
                let key = self.selection(engine, &request.selection)?;
                let original = original(engine, &request.selection)?;
                let proposal =
                    web::lookup(&request.selection.server, &key, &original.path, transport)
                        .map_err(|_| "Community lookup failed; retry only if you choose.")?;
                // Source digests are local verification details, not browser evidence.
                Ok(match proposal {
                    Some(proposal) => serde_json::json!({
                        "public_key": proposal.public_key,
                        "clock": proposal.clock,
                        "intervals": proposal.intervals,
                    }),
                    None => Value::Null,
                })
            }
            "prepare" => {
                let request: Prepare = serde_json::from_slice(body).map_err(|_| INVALID)?;
                let key = self.selection(engine, &request.selection)?;
                let original = original(engine, &request.selection)?;
                if matches!(request.action, ReviewAction::Submit { .. })
                    && !matches!(
                        original.mime.as_str(),
                        "audio/wav" | "audio/x-wav" | "audio/wave"
                    )
                {
                    return Err("Only a manual PCM WAV selection can be shared.");
                }
                let review = Review::prepare(
                    &request.selection.server,
                    &key,
                    &original.path,
                    request.action,
                )
                .map_err(|_| "Could not verify community metadata against the original.")?;
                let response = review.review().map_err(|_| INVALID)?;
                self.pending = Some(Pending {
                    selection: request.selection,
                    review,
                });
                Ok(response)
            }
            "send" => {
                let request: Send = serde_json::from_slice(body).map_err(|_| INVALID)?;
                let key = self.selection(engine, &request.selection)?;
                if !(request.public_source && request.invited && request.rights_confirmed) {
                    return Err("Confirm public source, invitation, and rights for this review.");
                }
                let original = match original(engine, &request.selection) {
                    Ok(original) => original,
                    Err(_) => {
                        self.pending = None;
                        return Err(STALE);
                    }
                };
                let pending = self.pending.as_ref().ok_or(STALE)?;
                if pending
                    .review
                    .verify(
                        &request.selection.server,
                        &key,
                        &original.path,
                        &request.confirmation,
                    )
                    .is_err()
                {
                    self.pending = None;
                    return Err(STALE);
                }
                let credential = pending
                    .review
                    .credential(&request.credential)
                    .map_err(|_| "Invalid invitation token for this service.")?;
                let receipt = pending.review.send(&credential, transport)
                    .map_err(|_| "Send failed and may have been accepted; retry this same review only if you choose.")?;
                self.pending = None;
                Ok(receipt)
            }
            _ => Err(INVALID),
        }
    }

    fn selection(&mut self, engine: &Engine, selection: &Selection) -> Result<String> {
        let selected = (|| {
            if engine.config.community_server.as_deref() != Some(selection.server.as_str())
                || !engine.feed(&selection.feed).map_err(|_| STALE)?.public
                || engine
                    .current(&selection.feed, &selection.episode)
                    .map_err(|_| STALE)?
                    .0
                    != selection.version
            {
                return Err(STALE);
            }
            let state = engine.state.lock().map_err(|_| STALE)?;
            state
                .feeds
                .get(&selection.feed)
                .and_then(|feed| {
                    feed.episodes
                        .iter()
                        .find(|episode| episode.id == selection.episode)
                })
                .and_then(|episode| episode.key.clone())
                .ok_or(STALE)
        })();
        if selected.is_err()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.selection != *selection)
        {
            self.pending = None;
        }
        selected
    }
}

fn original(engine: &Engine, selection: &Selection) -> Result<crate::store::Artifact> {
    let (_, original) = engine
        .original_locked(&selection.feed, &selection.episode)
        .map_err(|_| STALE)?;
    if super::hash_file(&original.path).map_err(|_| STALE)? != original.digest {
        return Err(STALE);
    }
    Ok(original)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config, fetch,
        service::{Download, Error, library},
    };
    use soundskip::client::{Request, RequestContext, Response, TransportError};
    use std::{cell::RefCell, io::Write, rc::Rc, sync::Arc};
    use url::Url;

    struct Synthetic;
    fn wav() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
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
        let mut seed = 91u32;
        for _ in 0..48000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            writer.write_sample((seed >> 16) as i16).unwrap();
        }
        writer.finalize().unwrap();
        bytes.into_inner()
    }
    impl Download for Synthetic {
        fn download(
            &self,
            url: &Url,
            _: Option<&str>,
            _: u64,
            out: &mut dyn Write,
        ) -> std::result::Result<fetch::Receipt, Error> {
            let (bytes, mime) = if url.path().ends_with(".xml") {
                (br#"<rss version="2.0"><channel><title>Synthetic</title><item><guid>synthetic</guid><enclosure url="https://media.invalid/original.wav" type="audio/wav" length="96044"/></item></channel></rss>"#.to_vec(), "application/rss+xml")
            } else {
                (wav(), "audio/wav")
            };
            out.write_all(&bytes).unwrap();
            Ok(fetch::Receipt {
                final_url: url.clone(),
                mime: Some(mime.into()),
                bytes: bytes.len() as u64,
            })
        }
    }
    fn fixture() -> (tempfile::TempDir, Engine, Value) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config::Config::new(&dir.path().join("config.json")).unwrap();
        cfg.community_server = Some("https://metadata.invalid/".into());
        cfg.feeds.push(config::FeedConfig {
            id: "a".repeat(64),
            capability: "b".repeat(64),
            url: "https://publisher.invalid/feed.xml".into(),
            authorization: None,
            public: true,
        });
        let engine = Engine::open(cfg, Arc::new(Synthetic)).unwrap();
        engine.refresh().unwrap();
        let episode = engine.episodes(&"a".repeat(64)).unwrap().remove(0);
        let selection = serde_json::json!({"feed":"a".repeat(64),"episode":episode.id,"version":episode.version,"server":"https://metadata.invalid/"});
        (dir, engine, selection)
    }
    fn no_io(
        _: &Request,
        _: &mut RequestContext<'_>,
    ) -> std::result::Result<Response, TransportError> {
        panic!("operation must not contact community transport")
    }
    fn call(feedback: &mut Feedback, engine: &Engine, name: &str, body: &Value) -> Result<Value> {
        feedback.call_with(engine, name, &serde_json::to_vec(body).unwrap(), no_io)
    }
    fn prepare(feedback: &mut Feedback, engine: &Engine, selection: &Value) -> Value {
        let mut body = selection.clone();
        body["action"] = serde_json::json!({"kind":"submit","start_ms":2000,"end_ms":3000});
        call(feedback, engine, "prepare", &body).unwrap()
    }
    fn send(selection: &Value, review: &Value) -> Value {
        let mut body = selection.clone();
        body["confirmation"] = review["confirmation"].clone();
        body["credential"] = "synthetic-invitation".into();
        body["public_source"] = true.into();
        body["invited"] = true.into();
        body["rights_confirmed"] = true.into();
        body
    }

    fn save_server(engine: &mut Engine, path: &std::path::Path, server: &str) {
        let settings = serde_json::json!({
            "max_cache_bytes":engine.config.max_cache_bytes,
            "max_age_secs":engine.config.max_age_secs,
            "allow_mp3_reencode":engine.config.allow_mp3_reencode,
            "community_server":server,
        });
        library::change(
            engine,
            path,
            "settings",
            &serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
        assert_eq!(engine.config.community_server.as_deref(), Some(server));
        assert_eq!(
            config::load(path).unwrap().community_server.as_deref(),
            Some(server)
        );
        assert_eq!(
            library::library(engine).unwrap()["community_server"],
            server
        );
    }

    #[test]
    fn saved_service_prepares_verifies_and_sends_all_actions() {
        for server in ["https://metadata.invalid", "https://metadata.invalid/"] {
            let (dir, mut engine, mut selection) = fixture();
            let path = dir.path().join("private/config.json");
            config::save(&path, &engine.config).unwrap();
            save_server(&mut engine, &path, server);
            selection["server"] = library::library(&engine).unwrap()["community_server"].clone();
            let mut feedback = Feedback::default();
            for (action, endpoint) in [
                (
                    serde_json::json!({"kind":"submit","start_ms":2000,"end_ms":3000}),
                    "observations",
                ),
                (
                    serde_json::json!({"kind":"vote","observation":"synthetic","value":"positive"}),
                    "votes",
                ),
                (
                    serde_json::json!({"kind":"report","observation":"synthetic","reason":"incorrect"}),
                    "reports",
                ),
            ] {
                let mut request = selection.clone();
                request["action"] = action;
                let review = call(&mut feedback, &engine, "prepare", &request).unwrap();
                assert_eq!(review["server"], server);
                let mut calls = 0;
                let receipt = feedback
                    .call_with(
                        &engine,
                        "send",
                        &serde_json::to_vec(&send(&selection, &review)).unwrap(),
                        |request: &Request, _: &mut RequestContext<'_>| {
                            calls += 1;
                            assert_eq!(
                                request.url(),
                                format!("https://metadata.invalid/v1/community/{endpoint}")
                            );
                            assert_eq!(
                                request.authorization(),
                                Some("Bearer synthetic-invitation")
                            );
                            assert_eq!(
                                serde_json::from_slice::<Value>(request.body()).unwrap(),
                                review["body"]
                            );
                            Ok(Response {
                                status: 200,
                                headers: vec![("Content-Type".into(), "application/json".into())],
                                body: if endpoint == "observations" {
                                    br#"{"observationId":"synthetic-observation"}"#.to_vec()
                                } else {
                                    br#"{"ok":true}"#.to_vec()
                                },
                            })
                        },
                    )
                    .unwrap();
                assert_eq!(calls, 1);
                assert_eq!(receipt["accepted"], true);
                assert!(feedback.pending.is_none());
            }
        }
    }

    #[test]
    fn equivalent_service_strings_cannot_override_saved_or_pending_destination() {
        for (server, alias) in [
            ("https://metadata.invalid", "https://metadata.invalid/"),
            ("https://metadata.invalid/", "https://metadata.invalid"),
        ] {
            let (dir, mut engine, mut selection) = fixture();
            let path = dir.path().join("private/config.json");
            config::save(&path, &engine.config).unwrap();
            save_server(&mut engine, &path, server);
            selection["server"] = server.into();
            let mut feedback = Feedback::default();
            let mut changed = selection.clone();
            changed["server"] = alias.into();
            let mut request = changed.clone();
            request["action"] =
                serde_json::json!({"kind":"vote","observation":"synthetic","value":"positive"});
            assert!(call(&mut feedback, &engine, "prepare", &request).is_err());
            assert!(call(&mut feedback, &engine, "lookup", &changed).is_err());
            let review = prepare(&mut feedback, &engine, &selection);
            assert!(call(&mut feedback, &engine, "send", &send(&changed, &review)).is_err());
            assert!(feedback.pending.is_none());
            let review = prepare(&mut feedback, &engine, &selection);
            save_server(&mut engine, &path, alias);
            assert!(call(&mut feedback, &engine, "send", &send(&changed, &review)).is_err());
            assert!(feedback.pending.is_none());
        }
    }

    #[test]
    fn exact_review_manual_retry_and_single_use() {
        let (_dir, engine, selection) = fixture();
        let mut feedback = Feedback::default();
        let review = prepare(&mut feedback, &engine, &selection);
        assert_eq!(review.as_object().unwrap().len(), 3);
        assert!(review["body"]["document"].is_object());
        let text = review.to_string();
        assert!(!text.contains("source_digest"));
        assert!(!text.contains("publisher.invalid"));
        let request = send(&selection, &review);
        let bodies = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..2 {
            let bodies = bodies.clone();
            assert!(
                feedback
                    .call_with(
                        &engine,
                        "send",
                        &serde_json::to_vec(&request).unwrap(),
                        move |request: &Request, _: &mut RequestContext<'_>| {
                            assert_eq!(
                                request.authorization(),
                                Some("Bearer synthetic-invitation")
                            );
                            bodies.borrow_mut().push(request.body().to_vec());
                            Err(TransportError::Timeout)
                        }
                    )
                    .is_err()
            );
            assert!(feedback.pending.is_some());
        }
        assert_eq!(bodies.borrow()[0], bodies.borrow()[1]);
        assert_eq!(
            serde_json::from_slice::<Value>(&bodies.borrow()[0]).unwrap(),
            review["body"]
        );
        let receipt = feedback
            .call_with(
                &engine,
                "send",
                &serde_json::to_vec(&request).unwrap(),
                |_: &Request, _: &mut RequestContext<'_>| {
                    Ok(Response {
                        status: 200,
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: br#"{"observationId":"synthetic-observation"}"#.to_vec(),
                    })
                },
            )
            .unwrap();
        assert_eq!(receipt["accepted"], true);
        assert!(feedback.pending.is_none());
        assert!(call(&mut feedback, &engine, "send", &request).is_err());
    }

    #[test]
    fn source_destination_version_and_confirmation_are_bound() {
        let (_dir, mut engine, selection) = fixture();
        let mut feedback = Feedback::default();
        for field in ["feed", "episode", "version", "server", "confirmation"] {
            let review = prepare(&mut feedback, &engine, &selection);
            let mut request = send(&selection, &review);
            request[field] = "changed".into();
            assert!(call(&mut feedback, &engine, "send", &request).is_err());
            assert!(feedback.pending.is_none());
        }
        let review = prepare(&mut feedback, &engine, &selection);
        let request = send(&selection, &review);
        engine.config.community_server = Some("https://changed.invalid/".into());
        assert!(call(&mut feedback, &engine, "send", &request).is_err());
        assert!(feedback.pending.is_none());
        engine.config.community_server = Some("https://metadata.invalid/".into());
        let review = prepare(&mut feedback, &engine, &selection);
        engine.config.feeds[0].public = false;
        assert!(call(&mut feedback, &engine, "send", &send(&selection, &review)).is_err());
        assert!(feedback.pending.is_none());
    }

    #[test]
    fn prepare_is_local_explicit_and_replaces_prior_review() {
        let (_dir, engine, selection) = fixture();
        let mut feedback = Feedback::default();
        let first = prepare(&mut feedback, &engine, &selection);
        let mut request = selection.clone();
        request["action"] = serde_json::json!({"kind":"submit","start_ms":2001,"end_ms":3000});
        assert!(call(&mut feedback, &engine, "prepare", &request).is_err());
        assert!(feedback.pending.is_none());
        assert!(call(&mut feedback, &engine, "send", &send(&selection, &first)).is_err());
        for action in [
            serde_json::json!({"kind":"vote","observation":"synthetic","value":"negative"}),
            serde_json::json!({"kind":"report","observation":"synthetic","reason":"privacy"}),
        ] {
            request["action"] = action;
            let review = call(&mut feedback, &engine, "prepare", &request).unwrap();
            assert_eq!(review["body"]["observationId"], "synthetic");
            let mut outgoing = send(&selection, &review);
            for flag in ["public_source", "invited", "rights_confirmed"] {
                outgoing[flag] = false.into();
                assert!(call(&mut feedback, &engine, "send", &outgoing).is_err());
                outgoing[flag] = true.into();
            }
        }
        request["action"] = serde_json::json!({"kind":"vote","observation":"x","value":"positive","server":"override"});
        assert!(call(&mut feedback, &engine, "prepare", &request).is_err());
    }

    #[test]
    fn changed_original_invalidates_review_before_dispatch() {
        let (_dir, engine, selection) = fixture();
        let mut feedback = Feedback::default();
        let review = prepare(&mut feedback, &engine, &selection);
        let (_, original) = engine
            .original_locked(
                selection["feed"].as_str().unwrap(),
                selection["episode"].as_str().unwrap(),
            )
            .unwrap();
        std::fs::remove_file(&original.path).unwrap();
        std::fs::write(&original.path, b"changed original").unwrap();
        assert!(call(&mut feedback, &engine, "send", &send(&selection, &review)).is_err());
        assert!(feedback.pending.is_none());
    }

    #[test]
    fn invalid_original_cannot_prepare_submission() {
        let (_dir, engine, selection) = fixture();
        let mut feedback = Feedback::default();
        let (_, original) = engine
            .original_locked(
                selection["feed"].as_str().unwrap(),
                selection["episode"].as_str().unwrap(),
            )
            .unwrap();
        std::fs::remove_file(&original.path).unwrap();
        std::fs::write(&original.path, vec![0; 1024]).unwrap();
        let mut request = selection.clone();
        request["action"] = serde_json::json!({"kind":"submit","start_ms":2000,"end_ms":3000});
        assert!(call(&mut feedback, &engine, "prepare", &request).is_err());
        assert!(feedback.pending.is_none());
    }

    #[test]
    fn lookup_is_manual_and_never_changes_selection_or_exposes_digest() {
        let (_dir, engine, selection) = fixture();
        let mut feedback = Feedback::default();
        let review = prepare(&mut feedback, &engine, &selection);
        let document = review["body"]["document"].clone();
        let before = engine
            .episodes(selection["feed"].as_str().unwrap())
            .unwrap()
            .remove(0);
        let response = feedback
            .call_with(
                &engine,
                "lookup",
                &serde_json::to_vec(&selection).unwrap(),
                move |request: &Request, _: &mut RequestContext<'_>| {
                    assert!(request.authorization().is_none());
                    Ok(Response {
                        status: 200,
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: serde_json::to_vec(&document).unwrap(),
                    })
                },
            )
            .unwrap();
        assert!(response.get("source_digest").is_none());
        assert_eq!(response["intervals"][0]["start_ms"], 2000);
        let after = engine
            .episodes(selection["feed"].as_str().unwrap())
            .unwrap()
            .remove(0);
        assert_eq!(before.version, after.version);
        assert!(!after.edited);
    }
}
