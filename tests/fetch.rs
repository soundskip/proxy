use soundskip_proxy::fetch::{self, Error};
use url::Url;

#[test]
fn binary_compiles_out_dependency_logging() {
    assert_eq!(log::STATIC_MAX_LEVEL, log::LevelFilter::Off);
}

#[test]
fn public_api_has_no_private_or_cleartext_fetch_mode() {
    for input in [
        "http://feed.example/private?token=secret",
        "https://127.0.0.1/",
        "https://[::1]/",
        "https://169.254.169.254/",
        "https://168.63.129.16/",
        "https://feed.example:8443/",
        "https://user:secret@feed.example/",
    ] {
        let mut output = Vec::new();
        let result = fetch::download(
            &Url::parse(input).unwrap(),
            Some("Bearer secret"),
            1024,
            &mut output,
        );
        assert_eq!(result.unwrap_err(), Error::Destination);
        assert!(output.is_empty());
    }
}
