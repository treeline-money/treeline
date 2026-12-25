//! How Treeline's connections are protected. The verifier comes from the
//! operating system, so these matter on each one. The `live` tests need the
//! internet:
//!
//!   cargo test -p treeline-core --test http_tests -- --ignored --nocapture

use std::io::{Read, Write};
use std::net::{TcpListener, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use treeline_core::http;

/// Accept one connection and hand it over on a thread.
fn serve_once<T: Send + 'static>(
    handle: impl FnOnce(std::net::TcpStream) -> T + Send + 'static,
) -> (String, std::thread::JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        handle(stream)
    });
    (url, server)
}

fn get(url: &str) -> reqwest::Result<reqwest::blocking::Response> {
    http::blocking_client_builder()
        .unwrap()
        .timeout(Duration::from_secs(30))
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .send()
}

#[test]
fn the_first_message_offers_post_quantum_key_exchange() {
    let (url, server) = serve_once(|mut stream| {
        // A TLS record: 5 bytes of header, the last 2 of which are its length.
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).unwrap();
        let mut hello = vec![0u8; u16::from_be_bytes([header[3], header[4]]) as usize];
        stream.read_exact(&mut hello).unwrap();
        hello
    });
    let _ = get(&url); // The server hangs up, so this fails.
    let hello = server.join().unwrap();

    // The key itself, not only a mention: its number in the TLS registry, then
    // its length of 1216 bytes. Without it, the server has to ask first.
    let key_share = [0x11, 0xec, 0x04, 0xc0];
    assert!(
        hello.windows(4).any(|bytes| bytes == key_share),
        "no X25519MLKEM768 key in a first message of {} bytes",
        hello.len()
    );
}

#[test]
fn a_certificate_nobody_vouches_for_is_refused() {
    let made_up = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(made_up.signing_key.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![made_up.cert.der().clone()], key.unwrap())
    .unwrap();

    let (url, server) = serve_once(move |mut stream| {
        let mut tls = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = rustls::Stream::new(&mut tls, &mut stream);
        let mut request = [0u8; 1024];
        let received = tls.read(&mut request);
        let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        received.unwrap_or(0)
    });
    let error = get(&url).expect_err("a made-up certificate was accepted");
    assert_eq!(server.join().unwrap(), 0, "a request was sent anyway");
    let explained = http::explain_error(&error);
    assert!(explained.starts_with("TLS error"), "{explained}");
}

/// Cloudflare reports how the connection was made.
const CLOUDFLARE: &str = "https://cloudflare.com/cdn-cgi/trace";

#[test]
#[ignore = "live"]
fn live_post_quantum_is_used_when_the_server_has_it() {
    let trace = get(CLOUDFLARE).unwrap().text().unwrap();
    assert!(trace.contains("kex=X25519MLKEM768"), "{trace}");
}

#[test]
#[ignore = "live"]
fn live_the_systems_own_tls_still_works() {
    let client = reqwest::blocking::Client::builder()
        .use_native_tls()
        .build()
        .unwrap();
    let trace = client.get(CLOUDFLARE).send().unwrap().text().unwrap();
    assert!(trace.contains("kex="), "{trace}");
}

/// A real certificate, but for some other site.
#[test]
#[ignore = "live"]
fn live_the_wrong_sites_certificate_is_refused() {
    let address = "cloudflare.com:443"
        .to_socket_addrs()
        .unwrap()
        .next()
        .unwrap();
    let error = http::blocking_client_builder()
        .unwrap()
        .resolve("treeline.money", address)
        .build()
        .unwrap()
        .get("https://treeline.money/")
        .send()
        .expect_err("another site's certificate was accepted");
    let explained = http::explain_error(&error);
    assert!(explained.starts_with("TLS error"), "{explained}");
}

/// Everything Treeline connects to. Any answer will do: only the connection is
/// being tested.
#[test]
#[ignore = "live"]
fn live_every_service_can_be_reached() {
    for url in [
        "https://bridge.simplefin.org/",
        "https://beta-bridge.simplefin.org/",
        "https://www.lunchflow.app/",
        "https://api.github.com/zen",
        "https://github.com/treeline-money/treeline/releases",
        "https://treeline.money/",
        "https://fly.io/", // Runs behind the same servers as hubs hosted there
    ] {
        match get(url) {
            Ok(response) => println!("{} {url}", response.status()),
            Err(e) => panic!("{url}: {}", http::explain_error(&e)),
        }
    }
}
