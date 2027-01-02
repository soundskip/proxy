# Upstream downloads

`fetch::download` streams one upstream representation into a caller-owned writer. It returns the final URL, normalized MIME type when supplied, and bytes written. Treat a successful fetch as a downloaded representation, not proof that a publisher supplied a complete intended episode. It does not establish SDK completeness or authorize edits.

The caller supplies a byte limit and must discard all output on error. A failed transfer can leave partial bytes in the writer. Stage downloads privately and publish only after the complete call succeeds. The function neither opens paths nor flushes the writer.

## Transport policy

Production accepts only HTTPS on port 443. This also protects feed credentials embedded in paths or queries, which cannot be reliably recognized. HTTP, URL userinfo, fragments, local hostnames, private addresses, shared-address space, documentation ranges, multicast and transition addresses are rejected. IPv6 is restricted to public global unicast outside special-purpose ranges. Some otherwise usable public origins are deliberately excluded by this conservative policy.

DNS resolution has a deadline. Every address returned to the connector must pass the public-address policy; mixed public/private results fail closed. The connector uses those exact validated socket addresses, while TLS checks the original hostname against public WebPKI roots. Each redirect gets a new agent and connection, so no connection pool bypasses resolution checks. Environment proxies, automatic redirects and cookies are disabled.

Only 301, 302, 303, 307 and 308 redirects are followed, with a maximum of five hops. Destinations undergo the same URL, DNS and TLS checks. HTTPS-to-HTTP redirects fail. The optional Authorization argument is a complete header value, such as `Bearer ...`; it is sent only to the initial origin and same-origin redirects. An origin change permanently removes it, even if a later hop returns to the initial origin. No other credentials or user headers are forwarded.

The download budget is 120 seconds across redirects and body reads, with 10-second DNS, connect, read and write limits and 32 KiB response headers. A trusted output writer must itself have bounded writes: a blocking filesystem or arbitrary caller writer cannot be interrupted by the network timeout. Timed-out operating-system DNS lookups can finish in background threads; callers should bound concurrent downloads.

## Representation checks

Requests specify `Accept-Encoding: identity`. Downloads require status 200 and reject Content-Range, non-identity content encodings, duplicate framing headers, conflicting Content-Length and Transfer-Encoding, and unsupported transfer codings. Chunked framing is decoded without changing payload bytes. Declared lengths must fit the caller's limit, observed bytes must match declared lengths, and unknown-length bodies receive the same streaming limit. A body that exceeds the budget never writes beyond that budget.

Errors contain fixed messages without upstream URLs, response bodies, credentials, paths or transport error strings. Receipt Debug output omits its URL and MIME.

## Binary logging policy

The proxy enables `log` features `max_level_off` and `release_max_level_off` in its root Cargo manifest. This compiles out all `log` facade logging in both debug and release builds, including dependencies. HTTP dependency debug output can expose private URL paths; trace output can include redirects, credentials and raw wire bytes. Runtime filters alone cannot guarantee those remain disabled throughout a download.

This is a binary-wide privacy decision, not a fetch-only filter. Installing a logger, raising its level or setting `RUST_LOG` cannot restore compiled-out records. Dependency warning and error logs are also unavailable. Report failures through the module's fixed errors and other explicitly sanitized application diagnostics. Direct stdout/stderr writes and other logging systems are unaffected and still require privacy review. In particular, `web` deliberately prints its administrator launch secret at startup, and feed administration prints subscription capabilities. Keep those commands in a private terminal, outside log capture. [Browser safety boundary](web.md#deployment-boundary-and-safety). If this crate becomes a reusable published library, reassess this application-level policy before imposing it on downstream binaries.

## Tests

Unit tests inject private HTTP and DNS boundaries. Real socket fixtures bind only loopback and supply synthetic bytes. Their fixed resolver and HTTP adaptation exist only under `cfg(test)`; no production setting enables private-address fetching. Service tests should inject a fetch closure rather than weaken this module's policy. No test contacts a real feed or community service.
