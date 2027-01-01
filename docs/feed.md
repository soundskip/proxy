# RSS parsing and preservation

`feed::parse` accepts UTF-8 RSS 2.0 up to 4 MiB. Pass the original publisher subscription URL separately from the final fetch URL. The parser resolves relative enclosure URLs and inherited `xml:base` against the final URL without making network requests. The fetch layer must validate destinations before connecting.

Each playable item needs one unambiguous HTTP(S) enclosure. Items without enclosures remain in the XML but do not appear in `Feed::episodes`. Duplicate GUIDs, repeated identity fields, multiple enclosures, invalid lengths, userinfo, fragments, unsupported RSS versions and malformed XML return a sanitized error. The parser rejects DTDs, undefined entities and non-UTF-8 declarations. Limits include 128 nested elements, 128 attributes per element, 10,000 items and 16 KiB per extracted field. Titles and GUIDs accept text, character references and CDATA; nested markup in those extracted fields is unsupported. Atom and RSS 1.0 are unsupported.

Namespace URIs are limited to 1 KiB of UTF-8 XML source bytes, including character references, before normalization or copying into expanded names. This applies to local and inherited bindings, including unused declarations and default namespaces; overlong URIs return `feed::Error::Limit`.

## Identity

Local episode IDs are lowercase SHA-256 digests scoped to the exact original publisher URL. The exact logical item GUID supplies the stable identity; absent or empty GUIDs use the resolved enclosure URL for local identity only. Reordering items or changing an enclosure URL leaves a GUID-based ID unchanged. Changing the original publisher URL changes local IDs.

Only `private: false`, an explicit caller assertion that the subscription is public, permits a v1 episode key. The parser calls the SDK's `client::identify` with the exact channel Podcasting 2.0 GUID when present, otherwise the original publisher URL, and the exact item GUID. Namespace URIs determine field meanings; prefix spelling does not. XML entities and line endings use their XML logical values, without trimming, case folding or URL normalization. Missing or SDK-invalid identity produces no key. Private feeds always produce no keys. A caller must not set `private: false` for a tokenized or otherwise private subscription.

## Rewriting

`Feed::rewrite` requires a replacement for every parsed episode and rejects unknown IDs. Call it only after the service has selected a safe local media route for each episode. A missing artifact must not result in a partial rewrite exposing original enclosures. The service can retain its previous safe snapshot when parsing or rewriting fails.

Rewriting changes only the enclosure `url`, `length` and, when supplied, `type` attributes. An unknown replacement length removes the old length; an absent MIME preserves the original type. Missing supplied attributes are added. All other bytes remain unchanged, including namespace declarations, extension attributes, channel links, GUID attributes, artwork, comments, CDATA, dates, self-links and item ordering. The XML is owned independently of the public episode descriptor vector, so changing that vector cannot disable replacement checks.

Publisher duration, chapters and transcripts retain the original audio timeline. They may no longer match edited playback. Rewritten feeds are private delivery, not anonymization: publisher metadata and extensions can still contain direct media URLs, private links or credentials. Serve these feeds only to trusted holders of the private feed capability. Do not put feed XML or parser inputs in diagnostics.

## Tests

Run `cargo test --locked --test feed` for synthetic preservation, SDK identity, namespace, relative URL, malformed XML, duplicate identity, complete replacement and resource-limit checks. No test fetches a real feed or media recording.
