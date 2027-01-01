//! Local browser administration runs on a separate, loopback-only listener.

mod transport;

use crate::{
    config, fetch,
    http::Request,
    service::{self, Engine, Error, feedback::Feedback, library, review::Review},
};
use std::{
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock, RwLockReadGuard},
    thread,
    time::Duration,
};

const JSON: &str = "application/json";
const UNAVAILABLE: &str = "The proxy is unavailable. Restart it and reopen the private link.";

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    const JS: &str = "text/javascript; charset=utf-8";
    const TEXT: &str = "text/plain; charset=utf-8";
    Some(match path {
        "/" => ("text/html; charset=utf-8", include_bytes!("index.html")),
        "/app.js" => (JS, include_bytes!("app.js")),
        "/shared.js" => (JS, include_bytes!("shared.js")),
        "/library.js" => (JS, include_bytes!("library.js")),
        "/editor.js" => (JS, include_bytes!("editor.js")),
        "/community.js" => (JS, include_bytes!("community.js")),
        "/community.css" => ("text/css", include_bytes!("community.css")),
        "/common.css" => ("text/css", include_bytes!("common.css")),
        "/library.css" => ("text/css", include_bytes!("library.css")),
        "/editor.css" => ("text/css", include_bytes!("editor.css")),
        "/dm.woff2" => ("font/woff2", include_bytes!("dm.woff2")),
        "/fraunces.woff2" => ("font/woff2", include_bytes!("fraunces.woff2")),
        "/logo.svg" => ("image/svg+xml", include_bytes!("logo.svg")),
        "/dm-LICENSE.txt" => (TEXT, include_bytes!("dm-LICENSE.txt")),
        "/fraunces-LICENSE.txt" => (TEXT, include_bytes!("fraunces-LICENSE.txt")),
        "/LICENSE" => (TEXT, include_bytes!("../../LICENSE")),
        _ => return None,
    })
}

struct Runtime {
    path: PathBuf,
    engine: RwLock<Engine>,
    review: Mutex<Review>,
    feedback: Mutex<Feedback>,
    // Background refresh must not replace a selection between version check and publication.
    selection: Mutex<()>,
}

type Reply = Result<(&'static str, Vec<u8>), &'static str>;

impl Runtime {
    fn read(&self) -> Result<RwLockReadGuard<'_, Engine>, &'static str> {
        self.engine.read().map_err(|_| UNAVAILABLE)
    }

    fn call(&self, name: &str, body: &[u8]) -> Reply {
        let value = match name {
            "library" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Empty {}
                serde_json::from_slice::<Empty>(body).map_err(|_| "Invalid library request.")?;
                let engine = self.read()?;
                library::library(&engine)?
            }
            "cover" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Cover {
                    feed: String,
                }
                let query: Cover =
                    serde_json::from_slice(body).map_err(|_| "Invalid artwork request.")?;
                let url = {
                    let engine = self.read()?;
                    library::artwork(&engine, &query.feed).ok_or("No artwork available.")?
                };
                return fetch::artwork(&url).map_err(|_| "No artwork available.");
            }
            "add" | "rotate" | "remove" | "refresh" | "settings" | "link" => {
                let mut engine = self.engine.write().map_err(|_| UNAVAILABLE)?;
                if name == "remove" {
                    *self.review.lock().map_err(|_| UNAVAILABLE)? = Review::default();
                }
                if matches!(name, "remove" | "settings") {
                    *self.feedback.lock().map_err(|_| UNAVAILABLE)? = Feedback::default();
                }
                library::change(&mut engine, &self.path, name, body)?
            }
            "lookup" | "prepare" | "send" => {
                let engine = self.read()?;
                let _selection = self.selection.lock().map_err(|_| UNAVAILABLE)?;
                self.feedback
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .call(&engine, name, body)?
            }
            "open" | "wave" | "audio" | "preview" | "join" | "approve" | "restore" | "close" => {
                let engine = self.read()?;
                let _selection = matches!(name, "open" | "approve" | "restore")
                    .then(|| self.selection.lock())
                    .transpose()
                    .map_err(|_| UNAVAILABLE)?;
                let data = self
                    .review
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .call(&engine, name, body)?;
                let mime = if matches!(name, "audio" | "join") {
                    "audio/wav"
                } else {
                    JSON
                };
                return Ok((mime, data));
            }
            _ => return Err("Unknown command."),
        };
        Ok((JSON, serde_json::to_vec(&value).map_err(|_| UNAVAILABLE)?))
    }

    fn refresh(&self) -> Result<(), &'static str> {
        loop {
            let feeds: Vec<_> = self
                .read()?
                .config
                .feeds
                .iter()
                .map(|f| f.id.clone())
                .collect();
            for id in feeds {
                let versions = {
                    let engine = self.read()?;
                    let Some(feed) = engine.config.feeds.iter().find(|f| f.id == id) else {
                        continue;
                    };
                    let _selection = self.selection.lock().map_err(|_| UNAVAILABLE)?;
                    let _ = engine.refresh_one(feed);
                    engine.episodes(&id).unwrap_or_default()
                };
                for episode in versions.iter().take(2) {
                    let _ = self.read()?.media(&episode.version);
                }
            }
            let interval = self.read()?.config.refresh_secs;
            thread::park_timeout(Duration::from_secs(interval));
        }
    }

    fn start_rss(self: &Arc<Self>, listener: TcpListener) {
        let listener = Arc::new(listener);
        for _ in 0..4 {
            let server = Arc::clone(&listener);
            let runtime = Arc::clone(self);
            thread::spawn(move || {
                while let Ok((stream, _)) = server.accept() {
                    if let Ok(request) = Request::read(stream)
                        && let Ok(engine) = runtime.read()
                    {
                        service::handle(&engine, request);
                    }
                }
            });
        }
        let runtime = Arc::clone(self);
        thread::spawn(move || runtime.refresh());

        // A browser can disappear without sending close, even when feeds refresh only daily.
        let runtime = Arc::clone(self);
        thread::spawn(move || {
            loop {
                thread::park_timeout(Duration::from_secs(60));
                let Ok(mut review) = runtime.review.lock() else {
                    break;
                };
                review.expire_idle();
            }
        });
    }
}

/// Start both listeners and print the local administrator capability to the terminal.
pub fn serve(path: PathBuf, port: u16) -> Result<(), Error> {
    let settings = config::load(&path).map_err(|_| Error::Config)?;
    let rss = TcpListener::bind(settings.listen).map_err(|_| Error::Listener)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|_| Error::Listener)?;
    let address = listener.local_addr().map_err(|_| Error::Listener)?;
    let token = config::token().map_err(|_| Error::Config)?;
    let runtime = Arc::new(Runtime {
        path,
        engine: RwLock::new(Engine::open(settings, Arc::new(service::Network))?),
        review: Mutex::default(),
        feedback: Mutex::default(),
        selection: Mutex::new(()),
    });
    runtime.start_rss(rss);
    println!("http://{address}/#{token}");
    transport::serve(listener, token, move |name, body| runtime.call(name, body))
        .map_err(|_| Error::Listener)
}
