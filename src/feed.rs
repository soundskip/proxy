use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use quick_xml::{
    XmlVersion,
    events::{BytesStart, Event},
    name::ResolveResult,
    reader::NsReader,
};
use sha2::{Digest, Sha256};
use soundskip::client::{PodcastKind, identify};
use url::Url;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_EPISODES: usize = 10_000;
const MAX_FIELD: usize = 16 * 1024;
const MAX_NAMESPACE_BYTES: usize = 1024;
const PODCAST_NS: &str = "https://podcastindex.org/namespace/1.0";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

#[derive(Clone, thiserror::Error, Debug, PartialEq, Eq)]
pub enum Error {
    #[error("invalid feed XML")]
    InvalidXml,
    #[error("unsupported feed format")]
    Unsupported,
    #[error("feed exceeds parsing limits")]
    Limit,
    #[error("ambiguous feed identity or enclosure")]
    Ambiguous,
    #[error("invalid feed enclosure")]
    Enclosure,
    #[error("complete valid enclosure replacements required")]
    Replacements,
}

#[derive(Clone)]
pub struct Episode {
    pub id: String,
    pub title: String,
    pub url: Url,
    pub mime: Option<String>,
    pub length: Option<u64>,
    pub key: Option<String>,
}

#[derive(Clone)]
pub struct Replacement {
    pub url: Url,
    pub mime: Option<String>,
    pub length: Option<u64>,
}

#[derive(Clone)]
pub struct Feed {
    pub episodes: Vec<Episode>,
    xml: Vec<u8>,
    enclosures: Vec<Enclosure>,
}

#[derive(Clone)]
struct Enclosure {
    id: String,
    attributes: HashMap<String, Range<usize>>,
    insert: usize,
}

struct Attribute {
    name: String,
    namespace: String,
    value: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Root,
    Channel,
    Item,
    PodcastGuid,
    Guid,
    Title,
    Enclosure,
    Other,
}

struct Frame {
    role: Role,
    base: Url,
    text: String,
}

#[derive(Default)]
struct Item {
    guid: Option<String>,
    title: Option<String>,
    enclosure: Option<(Episode, Enclosure)>,
}

/// Parse bounded UTF-8 RSS 2.0 without fetching XML resources.
pub fn parse(
    bytes: &[u8],
    publisher_url: &str,
    final_url: &Url,
    private: bool,
) -> Result<Feed, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::Limit);
    }
    let xml = std::str::from_utf8(bytes).map_err(|_| Error::InvalidXml)?;
    if !xml.chars().all(xml_char) {
        return Err(Error::InvalidXml);
    }
    let publisher = Url::parse(publisher_url).map_err(|_| Error::Enclosure)?;
    if !safe_url(&publisher) || !safe_url(final_url) {
        return Err(Error::Enclosure);
    }
    let prefix = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let mut reader = NsReader::from_str(&xml[prefix..]);
    reader.config_mut().check_comments = true;
    let mut stack: Vec<Frame> = Vec::new();
    let mut root = false;
    let mut channel = false;
    let mut declaration = false;
    let mut podcast_guid = None;
    let mut item: Option<Item> = None;
    let mut items = Vec::new();
    let mut item_count = 0;
    loop {
        let start = reader.buffer_position() as usize + prefix;
        let event = reader.read_event().map_err(|_| Error::InvalidXml)?;
        let end = reader.buffer_position() as usize + prefix;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::Limit);
                }
                let (spans, insert) = attribute_spans(bytes, start, end)?;
                let (namespace, name) = expanded(&reader, tag.name(), false)?;
                let attributes = attributes(&reader, &tag)?;
                if name == "enclosure" && !namespace.is_empty() {
                    return Err(Error::Unsupported);
                }
                let parent = stack.last().map(|f| f.role);
                if stack.last().is_some_and(|f| {
                    matches!(
                        f.role,
                        Role::PodcastGuid | Role::Guid | Role::Title | Role::Enclosure
                    )
                }) {
                    return Err(Error::Unsupported);
                }
                let mut base = stack
                    .last()
                    .map(|f| f.base.clone())
                    .unwrap_or_else(|| final_url.clone());
                if let Some(attr) = attributes
                    .iter()
                    .find(|a| a.namespace == XML_NS && a.name == "base")
                {
                    base = base.join(&attr.value).map_err(|_| Error::Enclosure)?;
                    if !safe_url(&base) {
                        return Err(Error::Enclosure);
                    }
                }
                let role = if stack.is_empty() {
                    if root || !namespace.is_empty() || name != "rss" {
                        return Err(Error::Unsupported);
                    }
                    if attribute(&attributes, "version") != Some("2.0") {
                        return Err(Error::Unsupported);
                    }
                    root = true;
                    Role::Root
                } else if namespace.is_empty() {
                    match name.as_str() {
                        "channel" if parent == Some(Role::Root) && !channel => {
                            channel = true;
                            Role::Channel
                        }
                        "channel" => return Err(Error::Ambiguous),
                        "item" if parent == Some(Role::Channel) => {
                            item_count += 1;
                            if item_count > MAX_EPISODES {
                                return Err(Error::Limit);
                            }
                            item = Some(Item::default());
                            Role::Item
                        }
                        "item" => return Err(Error::Unsupported),
                        "enclosure" if parent == Some(Role::Item) => {
                            let current = item.as_mut().ok_or(Error::InvalidXml)?;
                            if current.enclosure.is_some() {
                                return Err(Error::Ambiguous);
                            }
                            let value = attribute(&attributes, "url").ok_or(Error::Enclosure)?;
                            if value.is_empty() || value.chars().any(char::is_whitespace) {
                                return Err(Error::Enclosure);
                            }
                            let url = base.join(value).map_err(|_| Error::Enclosure)?;
                            if !safe_url(&url) {
                                return Err(Error::Enclosure);
                            }
                            let mime = attribute(&attributes, "type").map(str::to_owned);
                            if mime.as_ref().is_some_and(|m| !safe_mime(m)) {
                                return Err(Error::Enclosure);
                            }
                            let length = attribute(&attributes, "length")
                                .map(|v| {
                                    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                                        return Err(Error::Enclosure);
                                    }
                                    v.parse::<u64>().map_err(|_| Error::Enclosure)
                                })
                                .transpose()?;
                            current.enclosure = Some((
                                Episode {
                                    id: String::new(),
                                    title: String::new(),
                                    url,
                                    mime,
                                    length,
                                    key: None,
                                },
                                Enclosure {
                                    id: String::new(),
                                    attributes: spans,
                                    insert,
                                },
                            ));
                            Role::Enclosure
                        }
                        "enclosure" => return Err(Error::Unsupported),
                        "guid" if parent == Some(Role::Item) => Role::Guid,
                        "title" if parent == Some(Role::Item) => Role::Title,
                        _ => Role::Other,
                    }
                } else if namespace == PODCAST_NS && name == "guid" && parent == Some(Role::Channel)
                {
                    Role::PodcastGuid
                } else {
                    Role::Other
                };
                stack.push(Frame {
                    role,
                    base,
                    text: String::new(),
                });
                if empty {
                    finish(&mut stack, &mut item, &mut items, &mut podcast_guid)?;
                }
            }
            Event::End(_) => {
                finish(&mut stack, &mut item, &mut items, &mut podcast_guid)?;
            }
            Event::Text(text) => {
                if text.as_ref().contains("]]>") {
                    return Err(Error::InvalidXml);
                }
                append(&mut stack, &text.xml_content(XmlVersion::Implicit1_0))?;
            }
            Event::CData(text) => {
                if stack.is_empty() {
                    return Err(Error::InvalidXml);
                }
                append(&mut stack, &text.xml_content(XmlVersion::Implicit1_0))?;
            }
            Event::GeneralRef(reference) => {
                let value = if let Some(c) = reference
                    .resolve_char_ref()
                    .map_err(|_| Error::InvalidXml)?
                {
                    if !xml_char(c) {
                        return Err(Error::InvalidXml);
                    }
                    c.to_string()
                } else {
                    quick_xml::escape::resolve_predefined_entity(reference.as_ref())
                        .ok_or(Error::InvalidXml)?
                        .to_owned()
                };
                if stack.is_empty() {
                    return Err(Error::InvalidXml);
                }
                append(&mut stack, &value)?;
            }
            Event::Decl(decl) => {
                if declaration
                    || root
                    || start > 3
                    || (start > 0 && !bytes.starts_with(b"\xef\xbb\xbf"))
                {
                    return Err(Error::InvalidXml);
                }
                declaration = true;
                validate_declaration(decl.as_ref())?;
                if decl.version().map_err(|_| Error::InvalidXml)?.as_ref() != "1.0" {
                    return Err(Error::Unsupported);
                }
            }
            Event::DocType(_) => return Err(Error::Unsupported),
            Event::PI(pi) => {
                if pi.target().eq_ignore_ascii_case("xml") {
                    return Err(Error::InvalidXml);
                }
            }
            Event::Comment(_) => {}
            Event::Eof => break,
        }
    }
    if !root || !channel || !stack.is_empty() {
        return Err(Error::InvalidXml);
    }
    let mut episodes = Vec::new();
    let mut enclosures = Vec::new();
    let mut guids = HashSet::new();
    let mut ids = HashSet::new();
    for item in items {
        if let Some(guid) = &item.guid
            && !guids.insert(guid.clone())
        {
            return Err(Error::Ambiguous);
        }
        let Some((mut episode, mut enclosure)) = item.enclosure else {
            continue;
        };
        let (kind, identifier) = match item.guid.as_deref() {
            Some(guid) if !guid.is_empty() => ("guid", guid),
            _ => ("enclosure", episode.url.as_str()),
        };
        episode.id = local_id(publisher_url, kind, identifier);
        if !ids.insert(episode.id.clone()) {
            return Err(Error::Ambiguous);
        }
        episode.title = item.title.unwrap_or_default();
        if !private && let Some(guid) = item.guid.as_deref().filter(|g| !g.is_empty()) {
            let (kind, identifier) = match podcast_guid.as_deref() {
                Some(value) => (PodcastKind::Guid, value),
                None => (PodcastKind::Feed, publisher_url),
            };
            episode.key = identify(kind, identifier, guid)
                .ok()
                .map(|id| id.episode_key.to_string());
        }
        enclosure.id = episode.id.clone();
        episodes.push(episode);
        enclosures.push(enclosure);
    }
    Ok(Feed {
        episodes,
        xml: bytes.to_vec(),
        enclosures,
    })
}

impl Feed {
    /// Replace every enclosure. Missing or unknown IDs fail without returning XML.
    pub fn rewrite(&self, replacements: &HashMap<String, Replacement>) -> Result<Vec<u8>, Error> {
        if replacements.len() != self.enclosures.len() {
            return Err(Error::Replacements);
        }
        let mut patches = Vec::new();
        for enclosure in &self.enclosures {
            let replacement = replacements.get(&enclosure.id).ok_or(Error::Replacements)?;
            if !safe_url(&replacement.url)
                || replacement.mime.as_ref().is_some_and(|m| !safe_mime(m))
            {
                return Err(Error::Replacements);
            }
            let mut additions = String::new();
            let mut replace = |name: &str, value: Option<&str>| {
                if let Some(span) = enclosure.attributes.get(name) {
                    let content = value
                        .map(|value| format!("{name}=\"{}\"", quick_xml::escape::escape(value)))
                        .unwrap_or_default();
                    patches.push((span.clone(), content));
                } else if let Some(value) = value {
                    additions
                        .push_str(&format!(" {name}=\"{}\"", quick_xml::escape::escape(value)));
                }
            };
            replace("url", Some(replacement.url.as_str()));
            let length = replacement.length.map(|v| v.to_string());
            replace("length", length.as_deref());
            if let Some(mime) = &replacement.mime {
                replace("type", Some(mime));
            }
            if !additions.is_empty() {
                patches.push((enclosure.insert..enclosure.insert, additions));
            }
        }
        patches.sort_unstable_by_key(|(span, _)| span.start);
        let mut output = Vec::new();
        let mut offset = 0;
        for (span, value) in patches {
            output.extend_from_slice(&self.xml[offset..span.start]);
            output.extend_from_slice(value.as_bytes());
            offset = span.end;
            if output.len() > MAX_BYTES {
                return Err(Error::Limit);
            }
        }
        output.extend_from_slice(&self.xml[offset..]);
        if output.len() > MAX_BYTES {
            return Err(Error::Limit);
        }
        Ok(output)
    }
}

fn finish(
    stack: &mut Vec<Frame>,
    item: &mut Option<Item>,
    items: &mut Vec<Item>,
    podcast_guid: &mut Option<String>,
) -> Result<(), Error> {
    let frame = stack.pop().ok_or(Error::InvalidXml)?;
    let target = match frame.role {
        Role::PodcastGuid => Some(podcast_guid),
        Role::Guid => Some(&mut item.as_mut().ok_or(Error::InvalidXml)?.guid),
        Role::Title => Some(&mut item.as_mut().ok_or(Error::InvalidXml)?.title),
        Role::Item => {
            items.push(item.take().ok_or(Error::InvalidXml)?);
            None
        }
        _ => None,
    };
    if let Some(target) = target
        && target.replace(frame.text).is_some()
    {
        return Err(Error::Ambiguous);
    }
    Ok(())
}

fn append(stack: &mut [Frame], value: &str) -> Result<(), Error> {
    let Some(frame) = stack.last_mut() else {
        return if value.trim_matches([' ', '\t', '\r', '\n']).is_empty() {
            Ok(())
        } else {
            Err(Error::InvalidXml)
        };
    };
    if matches!(frame.role, Role::Guid | Role::PodcastGuid | Role::Title) {
        if frame.text.len() + value.len() > MAX_FIELD {
            return Err(Error::Limit);
        }
        frame.text.push_str(value);
    } else if matches!(frame.role, Role::Enclosure) && !value.trim().is_empty() {
        return Err(Error::Enclosure);
    }
    Ok(())
}

fn expanded(
    reader: &NsReader<&[u8]>,
    name: quick_xml::name::QName<'_>,
    attribute: bool,
) -> Result<(String, String), Error> {
    let name_str = name.as_ref();
    if !valid_qname(name_str) {
        return Err(Error::InvalidXml);
    }
    let (namespace, local) = if attribute {
        reader.resolver().resolve_attribute(name)
    } else {
        reader.resolver().resolve_element(name)
    };
    let namespace = match namespace {
        ResolveResult::Unbound => String::new(),
        ResolveResult::Bound(ns) => normalized_namespace(ns.as_ref())?,
        ResolveResult::Unknown(_) => return Err(Error::InvalidXml),
    };
    Ok((namespace, local.as_ref().to_owned()))
}

fn attributes(reader: &NsReader<&[u8]>, tag: &BytesStart<'_>) -> Result<Vec<Attribute>, Error> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (count, attr) in tag.attributes().enumerate() {
        if count >= 128 {
            return Err(Error::Limit);
        }
        let attr = attr.map_err(|_| Error::InvalidXml)?;
        let name = attr.key.as_ref();
        if !valid_qname(name) {
            return Err(Error::InvalidXml);
        }
        let namespace_declaration = name == "xmlns" || name.starts_with("xmlns:");
        if namespace_declaration && attr.value.len() > MAX_NAMESPACE_BYTES {
            return Err(Error::Limit);
        }
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| Error::InvalidXml)?
            .into_owned();
        if !value.chars().all(xml_char) || attr.value.contains('<') {
            return Err(Error::InvalidXml);
        }
        if namespace_declaration {
            let prefix = name.strip_prefix("xmlns:");
            if value == XMLNS_NS
                || (value == XML_NS && prefix != Some("xml"))
                || (prefix == Some("xml") && value != XML_NS)
                || (prefix.is_some() && value.is_empty())
                || value.chars().any(char::is_whitespace)
            {
                return Err(Error::InvalidXml);
            }
            continue;
        }
        let (namespace, name) = expanded(reader, attr.key, true)?;
        if !seen.insert((namespace.clone(), name.clone())) {
            return Err(Error::InvalidXml);
        }
        result.push(Attribute {
            name,
            namespace,
            value,
        });
    }
    Ok(result)
}

fn validate_declaration(value: &str) -> Result<(), Error> {
    let wrapped = format!("<{value}>");
    attribute_spans(wrapped.as_bytes(), 0, wrapped.len())?;
    let tag = BytesStart::from_content(value, 3);
    let mut previous = 0;
    for attribute in tag.attributes() {
        let attribute = attribute.map_err(|_| Error::InvalidXml)?;
        let order = match attribute.key.as_ref() {
            "version" if attribute.value == "1.0" => 1,
            "encoding" if attribute.value.eq_ignore_ascii_case("utf-8") => 2,
            "standalone" if matches!(attribute.value.as_ref(), "yes" | "no") => 3,
            _ => return Err(Error::Unsupported),
        };
        if order <= previous {
            return Err(Error::InvalidXml);
        }
        previous = order;
    }
    Ok(())
}

fn normalized_namespace(value: &str) -> Result<String, Error> {
    if value.len() > MAX_NAMESPACE_BYTES {
        return Err(Error::Limit);
    }
    // The reader stores namespace bindings escaped, unlike ordinary attribute values.
    quick_xml::events::attributes::Attribute {
        key: quick_xml::name::QName("xmlns"),
        value: value.into(),
    }
    .normalized_value(XmlVersion::Implicit1_0)
    .map(|v| v.into_owned())
    .map_err(|_| Error::InvalidXml)
}

fn attribute<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|a| a.namespace.is_empty() && a.name == name)
        .map(|a| a.value.as_str())
}

// Patches retain publisher bytes, including unknown attributes and quote styles.
fn attribute_spans(
    bytes: &[u8],
    start: usize,
    end: usize,
) -> Result<(HashMap<String, Range<usize>>, usize), Error> {
    let tag = &bytes[start..end];
    if !tag.starts_with(b"<") || !tag.ends_with(b">") {
        return Err(Error::InvalidXml);
    }
    let mut cursor = 1;
    while cursor < tag.len() && !tag[cursor].is_ascii_whitespace() && !b"/>".contains(&tag[cursor])
    {
        cursor += 1;
    }
    let mut spans = HashMap::new();
    loop {
        let before_spaces = cursor;
        while cursor < tag.len() && tag[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= tag.len() {
            return Err(Error::InvalidXml);
        }
        if b"/>".contains(&tag[cursor]) {
            if &tag[cursor..] != b">" && &tag[cursor..] != b"/>" {
                return Err(Error::InvalidXml);
            }
            return Ok((spans, start + cursor));
        }
        if cursor == before_spaces {
            return Err(Error::InvalidXml);
        }
        let begin = cursor;
        while cursor < tag.len() && !tag[cursor].is_ascii_whitespace() && tag[cursor] != b'=' {
            cursor += 1;
        }
        let name = std::str::from_utf8(&tag[begin..cursor]).map_err(|_| Error::InvalidXml)?;
        while cursor < tag.len() && tag[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if tag.get(cursor) != Some(&b'=') {
            return Err(Error::InvalidXml);
        }
        cursor += 1;
        while cursor < tag.len() && tag[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let quote = *tag.get(cursor).ok_or(Error::InvalidXml)?;
        if !b"\"'".contains(&quote) {
            return Err(Error::InvalidXml);
        }
        cursor += 1;
        while cursor < tag.len() && tag[cursor] != quote {
            cursor += 1;
        }
        if cursor >= tag.len() {
            return Err(Error::InvalidXml);
        }
        cursor += 1;
        if matches!(name, "url" | "length" | "type") {
            spans.insert(name.to_owned(), start + begin..start + cursor);
        }
    }
}

fn local_id(publisher: &str, kind: &str, identifier: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"soundskip-proxy-feed-episode-v1\0");
    for value in [publisher, kind, identifier] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn safe_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= 8192
}

fn safe_mime(mime: &str) -> bool {
    !mime.is_empty() && mime.len() <= 256 && mime.bytes().all(|b| (32..127).contains(&b))
}

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

fn valid_qname(name: &str) -> bool {
    let mut parts = name.split(':');
    let first = parts.next().is_some_and(valid_ncname);
    let second = parts.next().is_none_or(valid_ncname);
    first && second && parts.next().is_none()
}

fn valid_ncname(name: &str) -> bool {
    fn start(c: char) -> bool {
        matches!(c, 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
    }
    let mut chars = name.chars();
    chars.next().is_some_and(start) && chars.all(|c| start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}'))
}
