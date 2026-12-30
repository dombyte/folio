// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! New versions of Folio: a signed list at a fixed address, and the download of one file it names. Nothing about
//! the user is sent. Only the signature is trusted, so the list and the files can live on any web server.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Where the list is. Installed copies only know this address: keep it served when the files move elsewhere.
pub const FEED: &str = "https://github.com/dombyte/folio/releases/latest/download/latest.json";

/// The version of the list's format this build reads.
const FORMAT: u32 = 1;
const LIST_LIMIT: u64 = 256 * 1024;
const PACKAGE_LIMIT: u64 = 512 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// A whole package on a slow line. The user can cancel earlier.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The server could not be reached, not in time, or the connection broke off.
    Network,
    /// It answered with this status instead of 200.
    Refused(u16),
    /// Not signed by one of Folio's keys.
    Signature,
    /// A list of a later format: this version cannot update itself from it.
    Format,
    /// A list that cannot be read, or a file that is not the one it describes.
    Data,
    /// The user stopped the download.
    Cancelled,
    /// The file could not be written.
    Disk,
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Package {
    pub url: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
}

/// A release newer than the running version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    pub version: String,
    /// Plain text per language code; may be empty.
    #[serde(default)]
    notes: BTreeMap<String, String>,
    /// By the kind of installation, such as `linux-x86_64`.
    #[serde(default)]
    files: BTreeMap<String, Package>,
}

impl Release {
    /// The notes in `language`, else in English, else none.
    pub fn notes(&self, language: &str) -> &str {
        self.notes.get(language).or_else(|| self.notes.get("en")).map_or("", |n| n)
    }

    pub fn package(&self, kind: &str) -> Option<&Package> {
        self.files.get(kind)
    }
}

/// `X.Y.Z` as numbers; none for anything else, such as a development build or a pre-release.
pub fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.').map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// The release newer than `current` that the list at `feed` names, signed by one of `keys` (base64 minisign public
/// keys). None when `current` is the newest, or is not a released version.
pub fn check(feed: &str, keys: &[&str], current: &str) -> Result<Option<Release>, Error> {
    let Some(current) = version(current) else { return Ok(None) };
    let agent = agent(feed, TIMEOUT, TIMEOUT);
    let list = read(&agent, feed)?;
    let signature = read(&agent, &format!("{feed}.minisig"))?;
    let signature = std::str::from_utf8(&signature).ok().and_then(|s| Signature::decode(s).ok()).ok_or(Error::Signature)?;
    let signed = keys.iter().filter_map(|k| PublicKey::from_base64(k).ok()).any(|k| k.verify(&list, &signature, false).is_ok());
    if !signed {
        return Err(Error::Signature);
    }
    #[derive(Deserialize)]
    struct Head {
        format: u32,
    }
    if serde_json::from_slice::<Head>(&list).map_err(|_| Error::Data)?.format != FORMAT {
        return Err(Error::Format);
    }
    let release: Release = serde_json::from_slice(&list).map_err(|_| Error::Data)?;
    Ok((version(&release.version).ok_or(Error::Data)? > current).then_some(release))
}

/// Downloads `package` to `into`, which appears only if it is complete and the one described. `progress` hears the
/// bytes so far after each piece and ends the download by returning false. `feed` is where the list came from.
pub fn download(feed: &str, package: &Package, into: &Path, progress: impl FnMut(u64) -> bool) -> Result<(), Error> {
    if package.size > PACKAGE_LIMIT {
        return Err(Error::Data);
    }
    // A name of its own: a cancelled download may still be running beside a new one. Dropping it deletes it.
    let dir = into.parent().ok_or(Error::Disk)?;
    let mut part = tempfile::Builder::new().prefix(".folio-update-").tempfile_in(dir).map_err(|_| Error::Disk)?;
    fetch_to(feed, package, part.as_file_mut(), progress)?;
    part.persist(into).map_err(|_| Error::Disk)?;
    Ok(())
}

fn fetch_to(feed: &str, package: &Package, file: &mut std::fs::File, mut progress: impl FnMut(u64) -> bool) -> Result<(), Error> {
    let mut response = get(&agent(feed, TIMEOUT, DOWNLOAD_TIMEOUT), &package.url)?;
    let mut body = response.body_mut().as_reader();
    let (mut hash, mut done, mut buffer) = (Sha256::new(), 0_u64, vec![0; 64 * 1024]);
    loop {
        let n = body.read(&mut buffer).map_err(|_| Error::Network)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > package.size {
            return Err(Error::Data);
        }
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n]).map_err(|_| Error::Disk)?;
        if !progress(done) {
            return Err(Error::Cancelled);
        }
    }
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if done != package.size || hash != package.sha256 {
        return Err(Error::Data);
    }
    file.sync_all().map_err(|_| Error::Disk)
}

/// Follows redirects (GitHub serves release files through one), never from https down to http.
fn agent(feed: &str, start: Duration, body: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        crate::config()
            .https_only(feed.starts_with("https://"))
            .timeout_connect(Some(start))
            .timeout_recv_response(Some(start))
            .timeout_recv_body(Some(body))
            .max_redirects(5)
            .http_status_as_error(false)
            .build(),
    )
}

fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::http::Response<ureq::Body>, Error> {
    let response = agent.get(url).call().map_err(|_| Error::Network)?;
    match response.status().as_u16() {
        200 => Ok(response),
        status => Err(Error::Refused(status)),
    }
}

fn read(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, Error> {
    get(agent, url)?.body_mut().with_config().limit(LIST_LIMIT).read_to_vec().map_err(|e| match e {
        ureq::Error::BodyExceedsLimit(_) => Error::Data,
        _ => Error::Network,
    })
}

#[cfg(test)]
mod tests;
