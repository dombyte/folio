// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The signatures are fixed, made once with throwaway keys (seeds 00..1f and all zero).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use super::*;

const KEY: &str = "RWR0ZXN0a2V5MQOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4";
const SPARE: &str = "RWR0ZXN0a2V5MjtqJ7zOtqQtYqOo0CpvDXNlMhV3HeJDpjrASKGLWdop";
const NEW: &str = r#"{"format":1,"version":"0.4.0","notes":{"en":"Faster.","de":"Schneller."},"files":{"linux-x86_64":{"url":"https://example.com/folio","size":13,"sha256":"1e4481d9ec8c026d567fb0dafd6f65c528d26f218f9f64344a96b16b6555a015"}}}"#;
const LATER: &str = r#"{"format":2,"version":"0.4.0","notes":{"en":"Faster.","de":"Schneller."},"files":{"linux-x86_64":{"url":"https://example.com/folio","size":13,"sha256":"1e4481d9ec8c026d567fb0dafd6f65c528d26f218f9f64344a96b16b6555a015"}}}"#;
const NEW_SIG: &str = "untrusted comment: test\nRUR0ZXN0a2V5MXD4ia1iI0HwnxeHHg0rKRbCizfqSJj/Ov3rOra0WaNozFT6KZTbHERLHsLswYjQ7zYllzPo6lxOQ7oeQsDllQU=\ntrusted comment: folio\n1XdmpqSSVaJbp8N7uDuXzr3ZmpnGH5oJ8T4U2snNjKjmlPawfea0Ox3pcuLbHLlND+RVMZABPoxEheeApvlxCg==\n";
const SPARE_SIG: &str = "untrusted comment: test\nRUR0ZXN0a2V5MiPHE5Q/+IcUsiJOV+s0jBsRJJHH9gzwVA3Fo1U1iy1vglfziVkvEwpGmKYJ+3Pe5tnKWH1yWowFLZojwFBvjQM=\ntrusted comment: folio\nVh+HRHArUXQascueNR2IerxLWmQ0dHgnkVdEXxhkLAPtYl4dcyiCL0Kex5ZWyaGM2guqRJaTmqlzkHXZOCPxDg==\n";
const LATER_SIG: &str = "untrusted comment: test\nRUR0ZXN0a2V5MaCVa0JsohmBNWsUl0xLH6p0dbBTThzOBpF93ZO3vljdyLhpEnSv58aVdme9nslVhPdWebMJR8EgQa28wA0bSgk=\ntrusted comment: folio\nlkd5nt2rfOWziiA4zzjiuw+gY/heXql6aOgHHIsRkAJba7OGyOH8JPeyBfXEQtfwF/mPa5+tDjFCF3Lah4NbBQ==\n";
// A throwaway Minisign 2 (SLH-DSA) key and its signature of NEW: what a release is signed with.
const MINISIGN2: &str = "U0zBqjHuYd0IAXUFiIZtsneVZVZQo2oAIzZvtJ7cZlw6jOjpl5b3agAu";
const MINISIGN2_SIG: &str = include_str!("minisign2.sig");
const HASH: &str = "1e4481d9ec8c026d567fb0dafd6f65c528d26f218f9f64344a96b16b6555a015";

/// A server that answers one request after the other; returns its address and the request lines it got.
fn serving(answers: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let served = thread::spawn(move || {
        answers
            .into_iter()
            .map(|answer| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).unwrap();
                // The client may hang up on an answer it has had enough of.
                let _ = stream.write_all(&answer);
                String::from_utf8_lossy(&request[..n]).lines().next().unwrap_or_default().to_owned()
            })
            .collect()
    });
    (address, served)
}

fn ok(body: &[u8]) -> Vec<u8> {
    [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes(), body].concat()
}

fn checked(list: &str, signature: &str, current: &str) -> Result<Option<Release>, Error> {
    let (address, _served) = serving(vec![ok(list.as_bytes()), ok(signature.as_bytes())]);
    check(&format!("{address}/latest.json"), &[KEY, SPARE], current)
}

#[test]
fn a_signed_newer_release_is_offered_and_nothing_about_the_user_is_sent() {
    let (address, served) = serving(vec![ok(NEW.as_bytes()), ok(NEW_SIG.as_bytes())]);
    let release = check(&format!("{address}/latest.json"), &[KEY], "0.3.9").unwrap().unwrap();
    assert_eq!((release.version.as_str(), release.notes("de"), release.notes("fr")), ("0.4.0", "Schneller.", "Faster."));
    assert_eq!(release.package("linux-x86_64").unwrap().size, 13);
    assert_eq!(release.package("macos"), None);
    assert_eq!(served.join().unwrap(), ["GET /latest.json HTTP/1.1", "GET /latest.json.minisig HTTP/1.1"]);
    assert!(checked(NEW, SPARE_SIG, "0.3.0").unwrap().is_some(), "the spare key counts");
}

#[test]
fn a_minisign_2_signature_is_accepted() {
    let (address, _served) = serving(vec![ok(NEW.as_bytes()), ok(MINISIGN2_SIG.as_bytes())]);
    assert!(check(&format!("{address}/latest.json"), &[MINISIGN2], "0.3.0").unwrap().is_some());
}

#[test]
fn the_same_an_older_and_a_development_version_are_offered_nothing() {
    assert_eq!(checked(NEW, NEW_SIG, "0.4.0"), Ok(None));
    assert_eq!(checked(NEW, NEW_SIG, "0.10.0"), Ok(None), "numbers, not text");
    assert_eq!(check("http://127.0.0.1:1/x", &[KEY], "0.0.0-dev"), Ok(None), "not even asked");
    assert_eq!(version("1.2"), None);
    assert_eq!(version("1.+2.3"), None);
}

#[test]
fn a_changed_list_an_unknown_key_and_a_later_format_are_refused() {
    assert_eq!(checked(&NEW.replace("0.4.0", "9.0.0"), NEW_SIG, "0.3.0"), Err(Error::Signature));
    assert_eq!(checked(NEW, "not a signature", "0.3.0"), Err(Error::Signature));
    let (address, _served) = serving(vec![ok(NEW.as_bytes()), ok(SPARE_SIG.as_bytes())]);
    assert_eq!(check(&format!("{address}/l"), &[KEY], "0.3.0"), Err(Error::Signature));
    assert_eq!(checked(LATER, LATER_SIG, "0.3.0"), Err(Error::Format));
    let (address, _served) = serving(vec![b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()]);
    assert_eq!(check(&format!("{address}/l"), &[KEY], "0.3.0"), Err(Error::Refused(404)));
}

fn package(address: &str, size: u64, sha256: &str) -> Package {
    Package { url: format!("{address}/file"), size, sha256: sha256.to_owned() }
}

#[test]
fn only_the_described_file_appears_and_a_redirect_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().join("Folio.AppImage");
    let (files, _served) = serving(vec![ok(b"the new Folio")]);
    let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {files}/f\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let (address, _served) = serving(vec![redirect.into_bytes()]);
    let mut heard = 0;
    download(&address, &package(&address, 13, HASH), &into, |done| {
        heard = done;
        true
    })
    .unwrap();
    assert_eq!((std::fs::read(&into).unwrap().as_slice(), heard), (b"the new Folio".as_slice(), 13));
}

#[test]
fn a_wrong_long_short_or_cancelled_file_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().join("Folio.AppImage");
    for (body, size, hash, go_on, want) in [
        (b"the bad Folio".as_slice(), 13, HASH, true, Error::Data),
        (b"the new Folio and more", 13, HASH, true, Error::Data),
        (b"the new", 13, HASH, true, Error::Data),
        (b"the new Folio", 13, HASH, false, Error::Cancelled),
    ] {
        let (address, _served) = serving(vec![ok(body)]);
        assert_eq!(download(&address, &package(&address, size, hash), &into, |_| go_on), Err(want), "{body:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    let huge = package("http://127.0.0.1:1", PACKAGE_LIMIT + 1, HASH);
    assert_eq!(download("http://x", &huge, &into, |_| true), Err(Error::Data));
}

#[test]
fn an_https_list_never_leads_to_plain_http() {
    let dir = tempfile::tempdir().unwrap();
    let plain = package("http://127.0.0.1:1", 13, HASH);
    assert_eq!(download(FEED, &plain, &dir.path().join("f"), |_| true), Err(Error::Network));
}

#[test]
fn every_built_in_key_is_a_public_key() {
    let lines = include_str!("../../update-keys.txt").lines().map(str::trim);
    for key in lines.filter(|l| !l.is_empty() && !l.starts_with('#')) {
        assert!(PublicKey::from_base64(key).is_ok(), "{key}");
    }
}
