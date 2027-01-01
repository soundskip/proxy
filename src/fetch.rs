use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ureq::http::{HeaderMap, HeaderValue};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use url::{Host, Url};

const MAX_REDIRECTS: usize = 5;
const MAX_URL_BYTES: usize = 16 * 1024;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Receipt {
    pub final_url: Url,
    pub mime: Option<String>,
    pub bytes: u64,
}

impl fmt::Debug for Receipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receipt")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("upstream destination is not permitted")]
    Destination,
    #[error("upstream authorization is invalid")]
    Authorization,
    #[error("upstream connection failed")]
    Transport,
    #[error("upstream download timed out")]
    Timeout,
    #[error("upstream redirect is invalid or exceeds the limit")]
    Redirect,
    #[error("upstream response is not a complete representation")]
    Response,
    #[error("upstream body exceeds the byte limit")]
    Size,
    #[error("upstream body could not be read completely")]
    Body,
    #[error("download output could not be written")]
    Output,
}

/// Download one HTTPS representation. Discard all output on error, including bytes already written.
pub fn download(
    url: &Url,
    authorization: Option<&str>,
    max_bytes: u64,
    output: &mut dyn Write,
) -> Result<Receipt, Error> {
    download_via(
        &UreqHttp(PublicResolver),
        url,
        authorization,
        max_bytes,
        output,
        Instant::now() + TOTAL_TIMEOUT,
    )
}

pub(crate) fn artwork(url: &Url) -> Result<(&'static str, Vec<u8>), Error> {
    struct Direct;
    impl Http for Direct {
        fn get(
            &self,
            url: &Url,
            _: Option<&HeaderValue>,
            remaining: Duration,
        ) -> Result<Response, Error> {
            let response = UreqHttp(PublicResolver).get(url, None, remaining)?;
            if response.status != 200 {
                return Err(Error::Response);
            }
            Ok(response)
        }
    }
    let mut data = Vec::new();
    let receipt = download_via(
        &Direct,
        url,
        None,
        1024 * 1024,
        &mut data,
        Instant::now() + IO_TIMEOUT,
    )?;
    match receipt.mime.as_deref() {
        Some("image/png") if data.starts_with(b"\x89PNG\r\n\x1a\n") => Ok(("image/png", data)),
        Some("image/jpeg") if data.starts_with(b"\xff\xd8\xff") => Ok(("image/jpeg", data)),
        _ => Err(Error::Response),
    }
}

struct Response {
    status: u16,
    headers: HeaderMap,
    body: Box<dyn Read>,
}

trait Http {
    fn get(
        &self,
        url: &Url,
        authorization: Option<&HeaderValue>,
        remaining: Duration,
    ) -> Result<Response, Error>;
}

struct UreqHttp<R>(R);

impl<R: Resolver + Clone> Http for UreqHttp<R> {
    fn get(
        &self,
        url: &Url,
        authorization: Option<&HeaderValue>,
        remaining: Duration,
    ) -> Result<Response, Error> {
        // Match the SDK's provider without introducing another native build toolchain.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .tls_config(tls)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .max_response_header_size(32 * 1024)
            .timeout_global(Some(remaining))
            .timeout_resolve(Some(IO_TIMEOUT))
            .timeout_connect(Some(IO_TIMEOUT))
            .timeout_per_read(Some(IO_TIMEOUT))
            .timeout_per_write(Some(IO_TIMEOUT))
            .build();
        // A fresh pool prevents a later hop from reusing a connection without DNS validation.
        let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), self.0.clone());
        let mut request = agent
            .get(url.as_str())
            .header("Accept-Encoding", "identity")
            .header("Connection", "close");
        if let Some(value) = authorization {
            request = request.header("Authorization", value.clone());
        }
        let response = request.call().map_err(|error| match error {
            ureq::Error::Timeout(_) => Error::Timeout,
            _ => Error::Transport,
        })?;
        let (parts, body) = response.into_parts();
        Ok(Response {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: Box::new(body.into_reader()),
        })
    }
}

#[derive(Clone, Debug)]
struct PublicResolver;

impl Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        validate_addresses(&addresses)?;
        // The connector receives these exact addresses, not the hostname for another lookup.
        Ok(addresses)
    }
}

fn validate_addresses(addresses: &ResolvedSocketAddrs) -> Result<(), ureq::Error> {
    if addresses.is_empty() || addresses.iter().any(|addr| !public_ip(addr.ip())) {
        return Err(ureq::Error::HostNotFound);
    }
    Ok(())
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let n = u32::from(ip);
    ![
        (0x0000_0000, 8),
        (0x0a00_0000, 8),
        (0x6440_0000, 10),
        (0x7f00_0000, 8),
        // Azure's platform virtual address is public-looking but reaches host services.
        (0xa83f_8110, 32),
        (0xa9fe_0000, 16),
        (0xac10_0000, 12),
        (0xc000_0000, 24),
        (0xc000_0200, 24),
        (0xc058_6300, 24),
        (0xc0a8_0000, 16),
        (0xc612_0000, 15),
        (0xc633_6400, 24),
        (0xcb00_7100, 24),
        (0xe000_0000, 3),
    ]
    .iter()
    .any(|&(network, prefix)| n >> (32 - prefix) == network >> (32 - prefix))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let n = u128::from(ip);
    // Restrict to global unicast, excluding transition and special-purpose ranges.
    n >> 125 == 1
        && ![
            (0x2001_0000_0000_0000_0000_0000_0000_0000u128, 23),
            (0x2001_0db8_0000_0000_0000_0000_0000_0000, 32),
            (0x2002_0000_0000_0000_0000_0000_0000_0000, 16),
            (0x3fff_0000_0000_0000_0000_0000_0000_0000, 20),
        ]
        .iter()
        .any(|&(network, prefix)| n >> (128 - prefix) == network >> (128 - prefix))
}

fn validate_url(url: &Url) -> Result<(), Error> {
    if url.as_str().len() > MAX_URL_BYTES
        || url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Destination);
    }
    match url.host().ok_or(Error::Destination)? {
        Host::Ipv4(ip) if public_v4(ip) => Ok(()),
        Host::Ipv6(ip) if public_v6(ip) => Ok(()),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if !name.contains('.')
                || ["localhost", "local", "internal", "home", "lan", "onion"]
                    .iter()
                    .any(|suffix| name == *suffix || name.ends_with(&format!(".{suffix}")))
            {
                Err(Error::Destination)
            } else {
                Ok(())
            }
        }
        _ => Err(Error::Destination),
    }
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::Timeout)
}

fn download_via(
    http: &dyn Http,
    url: &Url,
    authorization: Option<&str>,
    max_bytes: u64,
    output: &mut dyn Write,
    deadline: Instant,
) -> Result<Receipt, Error> {
    validate_url(url)?;
    let mut authorization = authorization
        .map(|value| {
            if value.is_empty()
                || value.len() > 8192
                || !value.bytes().all(|b| (32..=126).contains(&b))
            {
                return Err(Error::Authorization);
            }
            let mut header = HeaderValue::from_str(value).map_err(|_| Error::Authorization)?;
            header.set_sensitive(true);
            Ok(header)
        })
        .transpose()?;
    let mut current = url.clone();
    for redirects in 0..=MAX_REDIRECTS {
        validate_url(&current)?;
        let mut response = http.get(&current, authorization.as_ref(), remaining(deadline)?)?;
        if [301, 302, 303, 307, 308].contains(&response.status) {
            if redirects == MAX_REDIRECTS {
                return Err(Error::Redirect);
            }
            let location = single_header(&response.headers, "location")?.ok_or(Error::Redirect)?;
            let next = current.join(location).map_err(|_| Error::Redirect)?;
            validate_url(&next)?;
            if current.origin() != next.origin() {
                authorization = None;
            }
            current = next;
            continue;
        }
        if response.status != 200 || response.headers.contains_key("content-range") {
            return Err(Error::Response);
        }
        if single_header(&response.headers, "content-encoding")?
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        {
            return Err(Error::Response);
        }
        let length = single_header(&response.headers, "content-length")?
            .map(|value| {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::Response);
                }
                value.parse::<u64>().map_err(|_| Error::Response)
            })
            .transpose()?;
        if let Some(encoding) = single_header(&response.headers, "transfer-encoding")?
            && (!encoding.eq_ignore_ascii_case("chunked") || length.is_some())
        {
            return Err(Error::Response);
        }
        if length.is_some_and(|length| length > max_bytes) {
            return Err(Error::Size);
        }
        let mime = single_header(&response.headers, "content-type")?
            .map(parse_mime)
            .transpose()?;
        let mut bytes = 0u64;
        let mut buffer = [0u8; 32 * 1024];
        loop {
            remaining(deadline)?;
            // Read one byte beyond the budget to distinguish exact-sized EOF from overflow.
            let count = usize::try_from((max_bytes - bytes).saturating_add(1))
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            let read = response
                .body
                .read(&mut buffer[..count])
                .map_err(|_| Error::Body)?;
            remaining(deadline)?;
            if read == 0 {
                break;
            }
            let next_bytes = bytes.checked_add(read as u64).ok_or(Error::Size)?;
            if next_bytes > max_bytes {
                return Err(Error::Size);
            }
            if length.is_some_and(|length| next_bytes > length) {
                return Err(Error::Body);
            }
            output
                .write_all(&buffer[..read])
                .map_err(|_| Error::Output)?;
            bytes = next_bytes;
        }
        if length.is_some_and(|length| bytes != length) {
            return Err(Error::Body);
        }
        return Ok(Receipt {
            final_url: current,
            mime,
            bytes,
        });
    }
    Err(Error::Redirect)
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(Error::Response);
    }
    value
        .map(|value| value.to_str().map_err(|_| Error::Response))
        .transpose()
}

fn parse_mime(value: &str) -> Result<String, Error> {
    let mime = value.split(';').next().unwrap_or("").trim();
    let Some((kind, subtype)) = mime.split_once('/') else {
        return Err(Error::Response);
    };
    if mime.len() > 255
        || [kind, subtype].iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        })
    {
        return Err(Error::Response);
    }
    Ok(mime.to_ascii_lowercase())
}

#[cfg(test)]
mod tests;
