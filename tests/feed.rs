use std::collections::HashMap;

use soundskip::client::{PodcastKind, identify};
use soundskip_proxy::feed::{self, Feed, Replacement};
use url::Url;

const PUBLISHER: &str = "https://publisher.example/feed.xml";
const FINAL: &str = "https://cdn.example/rss/feed.xml";

fn parse(xml: &str, private: bool) -> Feed {
    feed::parse(
        xml.as_bytes(),
        PUBLISHER,
        &Url::parse(FINAL).unwrap(),
        private,
    )
    .unwrap()
}

fn rss(items: &str) -> String {
    format!("<rss version='2.0'><channel><title>Example</title>{items}</channel></rss>")
}

fn item(guid: &str, url: &str) -> String {
    format!(
        "<item><guid>{guid}</guid><enclosure url='{url}' type='audio/mpeg' length='123'/></item>"
    )
}

fn replacements(feed: &Feed) -> HashMap<String, Replacement> {
    feed.episodes
        .iter()
        .map(|e| {
            (
                e.id.clone(),
                Replacement {
                    url: Url::parse(&format!("http://127.0.0.1:9898/media/cap/{}?x=1&y=2", e.id))
                        .unwrap(),
                    mime: Some("audio/wav".into()),
                    length: Some(456),
                },
            )
        })
        .collect()
}

#[test]
fn preserves_all_metadata_bytes_except_targeted_attributes() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:i="http://www.itunes.com/dtds/podcast-1.0.dtd" xmlns:p="https://podcastindex.org/namespace/1.0" xmlns:a="http://www.w3.org/2005/Atom" xmlns:x="urn:custom">
<channel><title>R&amp;D</title><link>https://publisher.example/private?token=secret</link>
<a:link href="https://publisher.example/feed.xml" rel="self"/><p:guid> podcast &amp; exact </p:guid>
<i:image href="https://publisher.example/art.png"/><description><![CDATA[<b>Show text</b> & characters]]></description><!--keep-->
<item x:tag="yes"><guid isPermaLink="false"> episode &amp; 1 </guid><title> Episode &#38; one </title><pubDate>Tue, 01 Jan 2030 00:00:00 GMT</pubDate>
<i:duration>00:04:05</i:duration><p:chapters url="https://publisher.example/chapters.json" type="application/json+chapters"/>
<p:transcript url="https://publisher.example/transcript.vtt" type="text/vtt"/><x:extension>unchanged</x:extension>
<enclosure x:keep='a &amp; b' url = '../audio.mp3?x=1&amp;y=2' length='123' type="audio/mpeg" ></enclosure>
</item></channel></rss>"#;
    let feed = parse(xml, false);
    assert_eq!(feed.episodes.len(), 1);
    let e = &feed.episodes[0];
    assert_eq!(e.title, " Episode & one ");
    assert_eq!(e.url.as_str(), "https://cdn.example/audio.mp3?x=1&y=2");
    assert_eq!(
        e.key.as_deref(),
        Some(
            identify(PodcastKind::Guid, " podcast & exact ", " episode & 1 ")
                .unwrap()
                .episode_key
                .as_str()
        )
    );
    let rewritten = String::from_utf8(feed.rewrite(&replacements(&feed)).unwrap()).unwrap();
    let expected = xml
        .replace(
            "url = '../audio.mp3?x=1&amp;y=2'",
            &format!(
                "url=\"http://127.0.0.1:9898/media/cap/{}?x=1&amp;y=2\"",
                e.id
            ),
        )
        .replace("length='123'", "length=\"456\"")
        .replace("type=\"audio/mpeg\"", "type=\"audio/wav\"");
    assert_eq!(rewritten, expected);
    let again = parse(&rewritten, false);
    assert_eq!(again.episodes[0].key, e.key);
    assert_eq!(again.episodes[0].id, e.id);
    assert_eq!(again.episodes[0].length, Some(456));
}

#[test]
fn sdk_feed_identity_uses_exact_original_url_not_redirect() {
    let xml = rss(&item(" Case / GUID ", "a.mp3"));
    let feed = parse(&xml, false);
    let expected = identify(PodcastKind::Feed, PUBLISHER, " Case / GUID ").unwrap();
    assert_eq!(
        feed.episodes[0].key.as_deref(),
        Some(expected.episode_key.as_str())
    );
    assert_ne!(
        feed.episodes[0].key.as_deref(),
        Some(
            identify(PodcastKind::Feed, FINAL, " Case / GUID ")
                .unwrap()
                .episode_key
                .as_str()
        )
    );
    assert!(parse(&xml, true).episodes[0].key.is_none());
}

#[test]
fn alternate_prefixes_and_namespace_rebinding_are_resolved_by_uri() {
    let xml = r#"<rss version='2.0' xmlns:other='https://podcastindex.org/namespace/1.0' xmlns:podcast='urn:not-podcast'><channel>
<podcast:guid>wrong</podcast:guid><other:guid><![CDATA[correct]]></other:guid>
<item><guid>episode</guid><enclosure url='https://example.org/a.mp3'/></item></channel></rss>"#;
    let feed = parse(xml, false);
    assert_eq!(
        feed.episodes[0].key.as_deref(),
        Some(
            identify(PodcastKind::Guid, "correct", "episode")
                .unwrap()
                .episode_key
                .as_str()
        )
    );
}

#[test]
fn escaped_namespace_uri_and_xml_line_endings_keep_logical_identity() {
    let xml = "<rss version='2.0' xmlns:p='https://podcastindex.org/namespace/1.&#48;'><channel><p:guid> show\r\n guid </p:guid><item><guid> ep\rGUID </guid><enclosure url='a.mp3'/></item></channel></rss>";
    let feed = parse(xml, false);
    let expected = identify(PodcastKind::Guid, " show\n guid ", " ep\nGUID ").unwrap();
    assert_eq!(
        feed.episodes[0].key.as_deref(),
        Some(expected.episode_key.as_str())
    );
    let rewritten = String::from_utf8(feed.rewrite(&replacements(&feed)).unwrap()).unwrap();
    assert!(rewritten.contains("<p:guid> show\r\n guid </p:guid>"));
}

#[test]
fn namespace_uri_boundary_preserves_local_and_inherited_extensions() {
    for namespace in [
        format!("urn:{}", "x".repeat(1019)),
        format!("urn:{}", "x".repeat(1020)),
        format!("urn:{}&#120;", "x".repeat(1014)),
        format!("urn:{}", "é".repeat(510)),
    ] {
        for xml in [
            format!(
                "<rss version='2.0' xmlns:x='{namespace}'><channel><x:note x:a='1' x:b='2'/></channel></rss>"
            ),
            rss(&format!("<x:note x:a='1' x:b='2' xmlns:x='{namespace}'/>")),
            rss(&format!("<note xmlns='{namespace}'/>")),
        ] {
            let feed = parse(&xml, true);
            assert_eq!(feed.rewrite(&HashMap::new()).unwrap(), xml.as_bytes());
        }
    }
}

#[test]
fn overlong_namespace_uris_fail_closed_with_sanitized_limit_errors() {
    let final_url = Url::parse(FINAL).unwrap();
    for namespace in [
        format!("urn:secret:{}", "x".repeat(1014)),
        format!("urn:{}&#120;", "x".repeat(1015)),
        format!("urn:{}x", "é".repeat(510)),
    ] {
        assert_eq!(namespace.len(), 1025);
        for xml in [
            format!(
                "<rss version='2.0' xmlns:x='{namespace}'><channel><note x:a='1' x:b='2'/></channel></rss>"
            ),
            rss(&format!("<note x:a='1' x:b='2' xmlns:x='{namespace}'/>")),
            rss(&format!("<note xmlns:x='{namespace}'/>")),
            rss(&format!("<note xmlns='{namespace}'/>")),
        ] {
            let error = feed::parse(xml.as_bytes(), PUBLISHER, &final_url, true)
                .err()
                .expect("accepted overlong namespace URI");
            assert_eq!(error, feed::Error::Limit);
            assert_eq!(error.to_string(), "feed exceeds parsing limits");
            assert!(!format!("{error:?}: {error}").contains("secret"));
        }
    }
}

#[test]
fn sdk_invalid_or_missing_identity_never_gets_a_public_key() {
    for body in [
        "<item><enclosure url='a.mp3'/></item>".to_owned(),
        "<item><guid/><enclosure url='a.mp3'/></item>".to_owned(),
        format!("<item><guid>{}</guid><enclosure url='a.mp3'/></item>", "g".repeat(4097)),
        "<p:guid xmlns:p='https://podcastindex.org/namespace/1.0'/><item><guid>g</guid><enclosure url='a.mp3'/></item>".to_owned(),
    ] {
        assert!(parse(&rss(&body), false).episodes[0].key.is_none());
    }
}

#[test]
fn missing_guid_stays_local_and_ids_are_stable_under_reorder_or_url_changes() {
    let a = item("a", "a.mp3");
    let b = item("b", "b.mp3");
    let first = parse(&rss(&format!("{a}{b}")), false);
    let reordered = parse(&rss(&format!("{b}{a}")), false);
    assert_eq!(first.episodes[0].id, reordered.episodes[1].id);
    let changed = parse(&rss(&item("a", "different.mp3")), false);
    assert_eq!(first.episodes[0].id, changed.episodes[0].id);
    let missing = parse(
        &rss("<item><title>No identity</title><enclosure url='a.mp3'/></item>"),
        false,
    );
    assert!(missing.episodes[0].key.is_none());
    assert_ne!(missing.episodes[0].id, first.episodes[0].id);
    for episode in first.episodes.iter().chain(missing.episodes.iter()) {
        assert_eq!(episode.id.len(), 64);
        assert!(
            episode
                .id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
}

#[test]
fn relative_urls_inherit_xml_base_including_enclosure_base() {
    let xml = r#"<rss version='2.0' xml:base='../'><channel xml:base='episodes/'><item xml:base='season/'><guid>g</guid><enclosure xml:base='../audio/' url='a.mp3'/></item></channel></rss>"#;
    let feed = parse(xml, false);
    assert_eq!(
        feed.episodes[0].url.as_str(),
        "https://cdn.example/episodes/audio/a.mp3"
    );
    let output = feed.rewrite(&replacements(&feed)).unwrap();
    assert_eq!(
        parse(std::str::from_utf8(&output).unwrap(), false).episodes[0]
            .url
            .host_str(),
        Some("127.0.0.1")
    );
}

#[test]
fn unknown_length_removes_stale_attribute_and_none_mime_preserves_publisher_type() {
    let xml = rss(&item("a", "a.mp3"));
    let feed = parse(&xml, true);
    let mut map = replacements(&feed);
    let replacement = map.get_mut(&feed.episodes[0].id).unwrap();
    replacement.length = None;
    replacement.mime = None;
    let output = String::from_utf8(feed.rewrite(&map).unwrap()).unwrap();
    assert!(!output.contains("length="));
    assert!(output.contains("type='audio/mpeg'"));
    let reparsed = parse(&output, true);
    assert_eq!(reparsed.episodes[0].length, None);
    assert_eq!(reparsed.episodes[0].mime.as_deref(), Some("audio/mpeg"));
}

#[test]
fn missing_attributes_are_added_without_changing_other_bytes() {
    for enclosure in [
        "<enclosure url='a.mp3'/>",
        "<enclosure url='a.mp3' ></enclosure>",
    ] {
        let xml = rss(&format!("<item><guid>a</guid>{enclosure}</item>"));
        let feed = parse(&xml, true);
        let output = String::from_utf8(feed.rewrite(&replacements(&feed)).unwrap()).unwrap();
        let reparsed = parse(&output, true);
        assert_eq!(reparsed.episodes[0].length, Some(456));
        assert_eq!(reparsed.episodes[0].mime.as_deref(), Some("audio/wav"));
    }
}

#[test]
fn requires_complete_exact_replacement_map_even_if_public_episode_vector_is_mutated() {
    let mut feed = parse(
        &rss(&format!("{}{}", item("a", "a.mp3"), item("b", "b.mp3"))),
        true,
    );
    assert!(feed.rewrite(&HashMap::new()).is_err());
    let complete = replacements(&feed);
    let mut partial = complete.clone();
    partial.remove(&feed.episodes[1].id);
    assert!(feed.rewrite(&partial).is_err());
    partial.insert("unknown".into(), complete[&feed.episodes[0].id].clone());
    assert!(feed.rewrite(&partial).is_err());
    feed.episodes.clear();
    assert!(feed.rewrite(&HashMap::new()).is_err());
    assert!(feed.rewrite(&complete).is_ok());
}

#[test]
fn no_enclosure_posts_are_preserved() {
    let xml = rss("<item><guid>text</guid><description>Text only</description></item>");
    let feed = parse(&xml, true);
    assert!(feed.episodes.is_empty());
    assert_eq!(feed.rewrite(&HashMap::new()).unwrap(), xml.as_bytes());
}

#[test]
fn duplicate_or_ambiguous_identifiers_and_enclosures_fail_closed() {
    for xml in [
        rss(&format!(
            "{}{}",
            item("same", "a.mp3"),
            item("same", "b.mp3")
        )),
        rss("<item><guid>a</guid><guid>b</guid><enclosure url='a.mp3'/></item>"),
        rss("<item><guid>a</guid><enclosure url='a.mp3'/><enclosure url='b.mp3'/></item>"),
        rss("<item><enclosure url='a.mp3'/></item><item><enclosure url='a.mp3'/></item>"),
        rss(
            "<p:guid xmlns:p='https://podcastindex.org/namespace/1.0'>a</p:guid><p:guid xmlns:p='https://podcastindex.org/namespace/1.0'>b</p:guid>",
        ),
        "<rss version='2.0'><channel/><channel/></rss>".into(),
    ] {
        assert!(
            feed::parse(xml.as_bytes(), PUBLISHER, &Url::parse(FINAL).unwrap(), true).is_err(),
            "accepted {xml}"
        );
    }
}

#[test]
fn malformed_unsupported_or_external_resource_xml_is_rejected() {
    for xml in [
        "<!DOCTYPE rss SYSTEM 'https://example.org/entity'><rss version='2.0'><channel/></rss>".into(),
        "<!DOCTYPE rss [<!ENTITY x SYSTEM 'file:///etc/passwd'>]><rss version='2.0'><channel>&x;</channel></rss>".into(),
        rss("<description>&unknown;</description>"),
        rss("<description>&#0;</description>"),
        rss("<description>&#xFFFF;</description>"),
        rss("<description>unclosed & entity</description>"),
        rss("<description>invalid ]]> text</description>"),
        rss("<description a='1'b='2'/>"),
        rss("<description bad='&unknown;'/>"),
        rss("<description bad='&#0;'/>"),
        rss("<description a='1' a='2'/>"),
        rss("<description xmlns:a='urn:same' xmlns:b='urn:same' a:c='1' b:c='2'/>"),
        rss("<description><broken></description>"),
        rss("<unbound:extension/>"),
        rss("<item><enclosure xmlns='urn:not-rss' url='a.mp3'/></item>"),
        rss("<item><wrapper><enclosure url='a.mp3'/></wrapper></item>"),
        rss("<x xmlns:a='urn:same' xmlns:b='urn:sam&#101;' a:c='1' b:c='2'/>"),
        rss("<x xmlns:a='http://www.w3.org/XML/1998/name&#115;pace'/>"),
        rss("<:broken/>"),
        rss("<0broken/>"),
        rss("<item><guid><nested/></guid><enclosure url='a.mp3'/></item>"),
        "<rss version='2.0'><channel>".into(),
        "<feed xmlns='http://www.w3.org/2005/Atom'/>".into(),
        "<rss xmlns='urn:not-rss' version='2.0'><channel/></rss>".into(),
        "<rss version='0.91'><channel/></rss>".into(),
        "<?xml version='1.0' encoding='ISO-8859-1'?><rss version='2.0'><channel/></rss>".into(),
        "<?xml version='1.1'?><rss version='2.0'><channel/></rss>".into(),
        "<?xml version='1.0' version='1.0'?><rss version='2.0'><channel/></rss>".into(),
        "<?xml version='1.0' encoding='UTF-8' encoding='ISO-8859-1'?><rss version='2.0'><channel/></rss>".into(),
        "<?xml version='1.0' unknown='value'?><rss version='2.0'><channel/></rss>".into(),
        "<?xml version='1.0' standalone='bad'?><rss version='2.0'><channel/></rss>".into(),
        format!("{}<rss version='2.0'><channel/></rss>", rss("")),
        format!("{}not xml", rss("")),
    ] {
        assert!(feed::parse(xml.as_bytes(), PUBLISHER, &Url::parse(FINAL).unwrap(), true).is_err(), "accepted {xml}");
    }
    assert!(feed::parse(b"\xff", PUBLISHER, &Url::parse(FINAL).unwrap(), true).is_err());
}

#[test]
fn malformed_enclosures_and_replacement_urls_are_rejected_without_secrets_in_errors() {
    for attributes in [
        "",
        "url=''",
        "url='file:///private/secret'",
        "url='https://user:secret@example.org/a'",
        "url='a.mp3#fragment'",
        "url='a b.mp3'",
        "url='a.mp3' length='-1'",
        "url='a.mp3' length='18446744073709551616'",
        "url='a.mp3' length='wrong'",
        "url='a.mp3' type='bad&#10;mime'",
        "url='a.mp3' url='b.mp3'",
    ] {
        let xml = rss(&format!(
            "<item><guid>a</guid><enclosure {attributes}/></item>"
        ));
        let error = feed::parse(xml.as_bytes(), PUBLISHER, &Url::parse(FINAL).unwrap(), true)
            .err()
            .expect("accepted malformed enclosure");
        assert!(!format!("{error:?}: {error}").contains("secret"));
    }
    let feed = parse(&rss(&item("a", "a.mp3")), true);
    let mut map = replacements(&feed);
    map.get_mut(&feed.episodes[0].id).unwrap().url = Url::parse("file:///private/secret").unwrap();
    assert!(feed.rewrite(&map).is_err());
}

#[test]
fn size_depth_attribute_and_field_limits_are_bounded() {
    let final_url = Url::parse(FINAL).unwrap();
    let oversized = vec![b' '; 4 * 1024 * 1024 + 1];
    assert!(feed::parse(&oversized, PUBLISHER, &final_url, true).is_err());
    let deep = rss(&format!("{}{}", "<x>".repeat(128), "</x>".repeat(128)));
    assert!(feed::parse(deep.as_bytes(), PUBLISHER, &final_url, true).is_err());
    let attributes = (0..129).map(|n| format!(" a{n}='x'")).collect::<String>();
    let xml = rss(&format!("<x{attributes}/>"));
    assert!(feed::parse(xml.as_bytes(), PUBLISHER, &final_url, true).is_err());
    let xml = rss(&format!(
        "<item><guid>{}</guid><enclosure url='a.mp3'/></item>",
        "g".repeat(16 * 1024 + 1)
    ));
    assert!(feed::parse(xml.as_bytes(), PUBLISHER, &final_url, true).is_err());
}

#[test]
fn xml_bom_character_references_and_cdata_have_logical_identifier_values() {
    let xml = format!(
        "\u{feff}<?xml version='1.0' encoding='utf-8'?>{}",
        rss("<item><guid><![CDATA[ a ]]>&amp;&#x62;&#99;</guid><enclosure url='a.mp3'/></item>")
    );
    let feed = parse(&xml, false);
    assert_eq!(
        feed.episodes[0].key.as_deref(),
        Some(
            identify(PodcastKind::Feed, PUBLISHER, " a &bc")
                .unwrap()
                .episode_key
                .as_str()
        )
    );
    assert!(
        feed.rewrite(&replacements(&feed))
            .unwrap()
            .starts_with(b"\xef\xbb\xbf")
    );
}
