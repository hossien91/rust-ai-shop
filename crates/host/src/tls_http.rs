//! HTTPS with bun's TLS fingerprint, in-process.
//!
//! The opencode free tier fingerprints the client's TLS stack: the same
//! request (body, headers, identity) gets `200` from bun and
//! `429 FreeUsageLimitError` from rustls, curl/node and BoringSSL's defaults.
//! The accepted ClientHello is bun's BoringSSL profile:
//!
//! * 17 cipher suites in bun's order,
//! * groups `X25519MLKEM768`, `X25519`, `P-256`, `P-384`,
//! * ALPN `http/1.1` only,
//! * OCSP stapling and signed certificate timestamps on, no GREASE,
//! * 14 signature schemes: the three brainpool schemes (`0x0904`, `0x0905`,
//!   `0x0906`) followed by BoringSSL's default verify list.
//!
//! `wreq` drives BoringSSL through `btls`, so [`TlsOptions`] can express
//! every field except the brainpool signature schemes, which upstream
//! BoringSSL does not define. The vendored source in `vendor/boringssl`
//! adds them (see `vendor/boringssl-brainpool.patch`); `.cargo/config.toml`
//! points `btls-sys` at that tree. With those rows in place the ClientHello
//! is byte-for-byte bun's and no child process (or bun binary) is needed.
//!
//! `wreq` is async while the plugin host calls `http` synchronously: one
//! shared multi-threaded Tokio runtime carries `block_on` for each call, and
//! one shared [`Client`] keeps connections pooled across requests.

use std::sync::OnceLock;
use std::time::Duration;

use plugin_sdk::{HttpMethod, HttpRequest, HttpResponse, PluginError};
use wreq::Client;
use wreq::tls::{AlpnProtocol, TlsOptions};

/// bun's 17 cipher suites, TLS 1.3 first, as BoringSSL cipher names.
const BUN_CIPHERS: &str = "TLS_AES_128_GCM_SHA256:TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:\
TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256:TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256:\
TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384:\
TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256:TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256:\
TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA:TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA:\
TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA:TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA:\
TLS_RSA_WITH_AES_128_GCM_SHA256:TLS_RSA_WITH_AES_256_GCM_SHA384:\
TLS_RSA_WITH_AES_128_CBC_SHA:TLS_RSA_WITH_AES_256_CBC_SHA";

/// bun's supported groups (no GREASE/hybrid extras).
const BUN_CURVES: &str = "X25519MLKEM768:X25519:P-256:P-384";

/// bun's 14 signature schemes, in bun's order:
/// `0905,0906,0904,0403,0804,0401,0503,0805,0501,0806,0601,0807,0603,0201`.
const BUN_SIGALGS: &str = "ecdsa_brainpoolP384r1_sha384:ecdsa_brainpoolP512r1_sha512:\
ecdsa_brainpoolP256r1_sha256:ecdsa_secp256r1_sha256:rsa_pss_rsae_sha256:rsa_pkcs1_sha256:\
ecdsa_secp384r1_sha384:rsa_pss_rsae_sha384:rsa_pkcs1_sha384:rsa_pss_rsae_sha512:\
rsa_pkcs1_sha512:ed25519:ecdsa_secp521r1_sha512:rsa_pkcs1_sha1";

/// The TLS profile that matches bun's recorded ClientHello/JA4.
fn bun_tls_options() -> TlsOptions {
    TlsOptions::builder()
        .alpn_protocols([AlpnProtocol::HTTP1])
        .curves_list(BUN_CURVES)
        .sigalgs_list(BUN_SIGALGS)
        .cipher_list(BUN_CIPHERS)
        .preserve_tls13_cipher_list(true)
        .enable_ocsp_stapling(true)
        .enable_signed_cert_timestamps(true)
        .permute_extensions(false)
        .grease_enabled(false)
        .build()
}

/// One client for the whole process: pooled connections plus the fixed
/// bun-shaped TLS configuration.
fn client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .tls_options(bun_tls_options())
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// One Tokio runtime for the whole process; `block_on` runs each plugin's
/// request on the calling thread and drives the shared client's I/O.
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("rust-ai-shop-tls")
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn wreq_method(method: HttpMethod) -> wreq::Method {
    match method {
        HttpMethod::Get => wreq::Method::GET,
        HttpMethod::Post => wreq::Method::POST,
        HttpMethod::Put => wreq::Method::PUT,
        HttpMethod::Patch => wreq::Method::PATCH,
        HttpMethod::Delete => wreq::Method::DELETE,
    }
}

/// Send one HTTPS request through the bun-shaped BoringSSL stack.
///
/// Any HTTP status is returned as data (plugins render 4xx/5xx bodies);
/// only transport and timeout failures become [`PluginError::Host`].
pub fn fetch(request: &HttpRequest<'_>, timeout: Duration) -> Result<HttpResponse, PluginError> {
    let host_error = |message: String| PluginError::Host {
        operation: "http",
        message,
    };
    let client = client()
        .map_err(|message| host_error(format!("TLS client could not be initialized: {message}")))?;
    let runtime = runtime().map_err(|message| {
        host_error(format!("TLS runtime could not be initialized: {message}"))
    })?;

    runtime.block_on(async {
        let mut builder = client
            .request(wreq_method(request.method), request.url)
            .timeout(timeout);
        for &(name, value) in request.headers {
            builder = builder.header(name, value);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body.to_vec());
        }

        let exchange = async {
            let response = builder.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect();
            let body = response.bytes().await.map_err(|error| error.to_string())?;
            Ok::<HttpResponse, String>(HttpResponse {
                status,
                headers,
                body: body.to_vec(),
            })
        };

        match tokio::time::timeout(timeout, exchange).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(reason)) => Err(host_error(format!(
                "request to {} failed: {reason}",
                request.url
            ))),
            Err(_) => Err(host_error(format!(
                "request to {} timed out after {timeout:?}",
                request.url
            ))),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bun_tls_sigalg_list_keeps_bun_order_and_count() {
        let names: Vec<&str> = BUN_SIGALGS.split(':').collect();
        assert_eq!(names.len(), 14);
        assert_eq!(
            &names[..3],
            [
                "ecdsa_brainpoolP384r1_sha384",
                "ecdsa_brainpoolP512r1_sha512",
                "ecdsa_brainpoolP256r1_sha256",
            ]
        );
        assert_eq!(names[13], "rsa_pkcs1_sha1");
    }

    #[test]
    fn bun_cipher_list_matches_bun_count() {
        assert_eq!(BUN_CIPHERS.split(':').count(), 17);
    }

    /// An unreachable port is a transport error, not a panic or a fallback.
    #[test]
    fn fetch_reports_an_unreachable_endpoint() {
        let request = HttpRequest::get("https://127.0.0.1:9/probe");
        let result = fetch(&request, Duration::from_secs(10));
        assert!(result.is_err(), "connection to port 9 must fail");
    }
}
