use super::{Engine, config, feed, store};
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs::File;
use std::{path::Path, time::Duration};
use url::Url;

#[cfg(test)]
mod tests;

const INVALID: &str = "Invalid request.";
const CONFIG: &str = "Configuration could not be saved. Check the private config file.";
const SOURCE: &str = "Feed could not be refreshed. Check its URL and credentials.";
const STATE: &str = "Local library is unavailable.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedBody {
    feed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddBody {
    url: String,
    authorization: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsBody {
    max_cache_bytes: u64,
    max_age_secs: u64,
    allow_mp3_reencode: bool,
    community_server: Option<String>,
}

fn body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, &'static str> {
    if bytes.len() > 64 * 1024
        || !serde_json::from_slice::<Value>(bytes)
            .map_err(|_| INVALID)?
            .is_object()
    {
        return Err(INVALID);
    }
    serde_json::from_slice(bytes).map_err(|_| INVALID)
}

pub(crate) fn library(engine: &Engine) -> Result<Value, &'static str> {
    let state = engine.state.lock().map_err(|_| STATE)?;
    let mut feeds = Vec::new();
    for source in &engine.config.feeds {
        let mut title = "Podcast".to_owned();
        let mut episodes = Vec::new();
        let mut updated = None;
        if let Some(snapshot) = state.feeds.get(&source.id)
            && snapshot.source_url.as_deref() == Some(source.url.as_str())
        {
            let parsed = feed::parse(
                snapshot.xml.as_bytes(),
                &source.url,
                &snapshot.final_url,
                !source.public,
            )
            .map_err(|_| STATE)?;
            let meta = metadata(&snapshot.xml, &snapshot.final_url).ok_or(STATE)?;
            if let Some(value) = meta.title.filter(|v| !v.trim().is_empty()) {
                title = display(&value, 240);
            }
            updated = snapshot.updated;
            for (index, episode) in parsed.episodes.iter().enumerate() {
                let Some(item) = snapshot.episodes.iter().find(|i| i.id == episode.id) else {
                    continue;
                };
                let edited = state.versions.get(&item.version).is_some_and(|v| {
                    v.feed == source.id && v.episode == item.id && v.approval.is_some()
                });
                let details = meta.episodes.get(index);
                episodes.push(json!({
                    "id":item.id, "version":item.version,
                    "title":if episode.title.trim().is_empty() { "Untitled episode".into() } else { display(&episode.title, 240) },
                    "date":details.and_then(|d| d.date.as_deref()).map(|s| display(s, 64)),
                    "duration":details.and_then(|d| d.duration.as_deref()).map(|s| display(s, 32)),
                    "edited":edited,
                }));
            }
        }
        feeds.push(json!({"id":source.id,"title":title,"public":source.public,"updated":updated,"episodes":episodes}));
    }
    Ok(json!({
        "feeds":feeds,
        "cached_bytes":engine.store.size().map_err(|_| STATE)?,
        "max_cache_bytes":engine.config.max_cache_bytes,
        "max_media_bytes":engine.config.max_media_bytes,
        "max_age_secs":engine.config.max_age_secs,
        "allow_mp3_reencode":engine.config.allow_mp3_reencode,
        "community_server":engine.config.community_server,
    }))
}

pub(crate) fn change(
    engine: &mut Engine,
    path: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<Value, &'static str> {
    engine.state.get_mut().map_err(|_| STATE)?;
    match name {
        "link" | "refresh" | "rotate" | "remove" => {
            let request: FeedBody = body(bytes)?;
            let source = engine
                .feed(&request.feed)
                .map_err(|_| "Podcast is unavailable.")?
                .clone();
            match name {
                "link" => {
                    let url = engine
                        .config
                        .public_base
                        .join(&format!("/feeds/{}/{}.xml", source.capability, source.id))
                        .map_err(|_| STATE)?;
                    Ok(json!({"url":url}))
                }
                "refresh" => {
                    engine.refresh_feed(&source).map_err(|_| SOURCE)?;
                    Ok(json!({}))
                }
                _ => {
                    let mut next = engine.config.clone();
                    if name == "rotate" {
                        next.feeds
                            .iter_mut()
                            .find(|f| f.id == source.id)
                            .ok_or(STATE)?
                            .capability = config::token().map_err(|_| STATE)?;
                    } else {
                        next.feeds.retain(|f| f.id != source.id);
                    }
                    let pending = prepare_config(path, &engine.config, &next)?;
                    commit_config(pending, path)?;
                    engine.config = next;
                    if name == "remove" {
                        let state = engine.state.get_mut().expect("state checked before commit");
                        state.feeds.remove(&source.id);
                        state.versions.retain(|_, v| v.feed != source.id);
                    }
                    Ok(json!({}))
                }
            }
        }
        "add" => {
            let request: AddBody = body(bytes)?;
            let source = config::FeedConfig {
                id: config::token().map_err(|_| STATE)?,
                capability: config::token().map_err(|_| STATE)?,
                url: request.url,
                authorization: request.authorization,
                public: false,
            };
            let mut next = engine.config.clone();
            if next.feeds.iter().any(|f| f.url == source.url) {
                return Err("This feed is already in the library.");
            }
            next.feeds.push(source.clone());
            let pending = prepare_config(path, &engine.config, &next)?;
            let state = engine.prepare_refresh(&source).map_err(|_| SOURCE)?;
            verify_config(path, &engine.config)?;
            // Failed config commits leave an orphan that Engine::open filters out.
            engine.save(&state).map_err(|_| STATE)?;
            commit_config(pending, path)?;
            engine.config = next;
            *engine.state.get_mut().expect("state checked before commit") = state;
            Ok(json!({"feed":source.id}))
        }
        "settings" => {
            let request: SettingsBody = body(bytes)?;
            if request.max_cache_bytes < engine.config.max_media_bytes {
                return Err(
                    "Cache limit must be at least the maximum media size shown in Storage.",
                );
            }
            let mut next = engine.config.clone();
            next.max_cache_bytes = request.max_cache_bytes;
            next.max_age_secs = request.max_age_secs;
            next.allow_mp3_reencode = request.allow_mp3_reencode;
            next.community_server = request.community_server;
            let pending = prepare_config(path, &engine.config, &next)?;
            if next.max_cache_bytes != engine.config.max_cache_bytes
                || next.max_age_secs != engine.config.max_age_secs
            {
                engine
                    .store
                    .with_limits(
                        next.max_cache_bytes,
                        Duration::from_secs(next.max_age_secs),
                        || commit_config(pending, path).map_err(|_| store::Error::Unavailable),
                    )
                    .map_err(
                        |_| "Settings could not be saved. Close active playback and try again.",
                    )?;
            } else {
                commit_config(pending, path)?;
            }
            engine.config = next;
            Ok(json!({}))
        }
        _ => Err(INVALID),
    }
}

fn prepare_config(
    path: &Path,
    current: &config::Config,
    next: &config::Config,
) -> Result<tempfile::TempPath, &'static str> {
    next.validate()
        .map_err(|_| "Invalid settings or feed configuration.")?;
    verify_config(path, current)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    config::private_dir(parent).map_err(|_| CONFIG)?;
    let pending = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| CONFIG)?
        .into_temp_path();
    config::save(&pending, next).map_err(|_| CONFIG)?;
    Ok(pending)
}

fn verify_config(path: &Path, current: &config::Config) -> Result<(), &'static str> {
    let disk = config::load(path).map_err(|_| CONFIG)?;
    if serde_json::to_value(&disk).map_err(|_| CONFIG)?
        != serde_json::to_value(current).map_err(|_| CONFIG)?
    {
        return Err("Configuration changed on disk. Restart the web interface.");
    }
    Ok(())
}

fn commit_config(pending: tempfile::TempPath, path: &Path) -> Result<(), &'static str> {
    pending.persist(path).map_err(|_| CONFIG)?;
    // The rename is the commit point: a later sync failure cannot undo it.
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let _ = File::open(parent).and_then(|file| file.sync_all());
    }
    Ok(())
}

pub(crate) fn artwork(engine: &Engine, feed: &str) -> Option<Url> {
    let source = engine.feed(feed).ok()?;
    let source_url = Url::parse(&source.url).ok()?;
    let state = engine.state.lock().ok()?;
    let snapshot = state.feeds.get(feed)?;
    if snapshot.source_url.as_deref() != Some(source.url.as_str())
        || snapshot.final_url.origin() != source_url.origin()
    {
        return None;
    }
    feed::parse(
        snapshot.xml.as_bytes(),
        &source.url,
        &snapshot.final_url,
        !source.public,
    )
    .ok()?;
    let meta = metadata(&snapshot.xml, &snapshot.final_url)?;
    [meta.itunes_art, meta.rss_art]
        .into_iter()
        .flatten()
        .find(|url| {
            url.scheme() == "https"
                && url.origin() == source_url.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

fn display(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Default)]
struct Metadata {
    title: Option<String>,
    itunes_art: Option<Url>,
    rss_art: Option<Url>,
    episodes: Vec<Details>,
}

#[derive(Default)]
struct Details {
    date: Option<String>,
    duration: Option<String>,
    enclosure: bool,
}

struct Frame {
    namespace: String,
    name: String,
    base: Url,
    text: String,
}

fn itunes(namespace: &str) -> bool {
    matches!(
        namespace,
        "http://www.itunes.com/dtds/podcast-1.0.dtd"
            | "https://www.itunes.com/dtds/podcast-1.0.dtd"
    )
}

// Display-only extraction follows strict feed validation and never changes RSS acceptance.
fn metadata(xml: &str, base: &Url) -> Option<Metadata> {
    use quick_xml::{XmlVersion, events::Event, name::ResolveResult, reader::NsReader};
    let mut reader = NsReader::from_str(xml);
    let mut stack: Vec<Frame> = Vec::new();
    let mut result = Metadata::default();
    let mut item = Details::default();
    loop {
        let event = reader.read_event().ok()?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let (ns, name) = reader.resolver().resolve_element(tag.name());
                let namespace = match ns {
                    ResolveResult::Bound(ns) => quick_xml::events::attributes::Attribute {
                        key: quick_xml::name::QName("xmlns"),
                        value: ns.as_ref().into(),
                    }
                    .normalized_value(XmlVersion::Implicit1_0)
                    .ok()?
                    .into_owned(),
                    ResolveResult::Unbound => String::new(),
                    _ => return None,
                };
                let name = name.as_ref().to_owned();
                let mut base = stack
                    .last()
                    .map(|f| f.base.clone())
                    .unwrap_or_else(|| base.clone());
                let mut href = None;
                for attribute in tag.attributes() {
                    let attr = attribute.ok()?;
                    let value = attr.normalized_value(XmlVersion::Implicit1_0).ok()?;
                    if attr.key.as_ref() == "xml:base" {
                        base = base.join(&value).ok()?;
                    }
                    if attr.key.as_ref() == "href" {
                        href = Some(value.into_owned());
                    }
                }
                let channel =
                    stack.len() == 2 && stack[1].namespace.is_empty() && stack[1].name == "channel";
                if channel && namespace.is_empty() && name == "item" {
                    item = Details::default();
                }
                if stack.len() == 3
                    && stack[2].name == "item"
                    && namespace.is_empty()
                    && name == "enclosure"
                {
                    item.enclosure = true;
                }
                if channel && itunes(&namespace) && name == "image" && result.itunes_art.is_none() {
                    result.itunes_art = href.and_then(|v| base.join(&v).ok());
                }
                stack.push(Frame {
                    namespace,
                    name,
                    base,
                    text: String::new(),
                });
                if empty {
                    finish_metadata(&mut stack, &mut result, &mut item)?;
                }
            }
            Event::End(_) => finish_metadata(&mut stack, &mut result, &mut item)?,
            Event::Text(text) => {
                append_metadata(&mut stack, &text.xml_content(XmlVersion::Implicit1_0))
            }
            Event::CData(text) => {
                append_metadata(&mut stack, &text.xml_content(XmlVersion::Implicit1_0))
            }
            Event::GeneralRef(reference) => {
                let value = if let Some(c) = reference.resolve_char_ref().ok()? {
                    c.to_string()
                } else {
                    quick_xml::escape::resolve_predefined_entity(reference.as_ref())?.to_owned()
                };
                append_metadata(&mut stack, &value);
            }
            Event::Eof => return Some(result),
            _ => {}
        }
    }
}

fn append_metadata(stack: &mut [Frame], value: &str) {
    if let Some(frame) = stack.last_mut() {
        for c in value.chars() {
            if frame.text.len() + c.len_utf8() > 16 * 1024 {
                break;
            }
            frame.text.push(c);
        }
    }
}

fn finish_metadata(
    stack: &mut Vec<Frame>,
    result: &mut Metadata,
    item: &mut Details,
) -> Option<()> {
    let frame = stack.pop()?;
    if stack.len() == 2 && stack[1].name == "channel" && stack[1].namespace.is_empty() {
        if frame.namespace.is_empty() && frame.name == "title" && result.title.is_none() {
            result.title = Some(frame.text);
        } else if frame.namespace.is_empty() && frame.name == "item" && item.enclosure {
            result.episodes.push(std::mem::take(item));
        }
    } else if stack.len() == 3 {
        let parent = &stack[2];
        if parent.namespace.is_empty() && parent.name == "item" {
            if frame.namespace.is_empty() && frame.name == "pubDate" {
                item.date = Some(frame.text);
            } else if itunes(&frame.namespace) && frame.name == "duration" {
                item.duration = Some(frame.text);
            }
        } else if parent.namespace.is_empty()
            && parent.name == "image"
            && frame.namespace.is_empty()
            && frame.name == "url"
            && result.rss_art.is_none()
        {
            result.rss_art = frame.base.join(frame.text.trim()).ok();
        }
    }
    Some(())
}
