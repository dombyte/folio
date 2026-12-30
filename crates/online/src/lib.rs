// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Everything Folio goes online for, each only when the user turned it on: exchange rates (here) and new versions
//! ([`update`]). For rates, what is sent is the currency codes and the two dates; errors never carry the address,
//! which may hold a key.

pub mod update;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use folio_core::{Currency, worth::RATE_ONE};
use serde_json::value::RawValue;
use time::Date;
use time::macros::format_description;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

/// The public Frankfurter server; a user can name their own.
pub const FRANKFURTER: &str = "https://api.frankfurter.dev";
const TIMEOUT: Duration = Duration::from_secs(10);
const LIMIT: u64 = 2 * 1024 * 1024;
/// How far back a source with monthly rates is asked day by day.
const DAILY: time::Duration = time::Duration::days(90);

/// Where rates come from: an address with `{base} {quote} {from} {to}`, and where the answer has the dates
/// and the rates, as `data[*].date`. A rate is what 1 `{base}` is worth in `{quote}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub dates: String,
    pub rates: String,
    /// The same with one rate a month, for what lies further back; none if the source has no such thing.
    pub monthly: Option<String>,
}

impl Source {
    pub fn frankfurter(address: &str) -> Self {
        let address = address.trim().trim_end_matches('/');
        let url = format!("{address}/v2/rates?from={{from}}&to={{to}}&base={{base}}&quotes={{quote}}");
        Self { monthly: Some(format!("{url}&group=month")), url, dates: "[*].date".to_owned(), rates: "[*].rate".to_owned() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Not an http or https address.
    Address,
    /// The server could not be reached, or not in time.
    Network,
    /// It answered with this status instead of 200; redirects are not followed.
    Refused(u16),
    TooLarge,
    /// The answer has no rates where they were expected, or one that is none.
    Data,
}

/// How much of `currency` one euro bought from `from` to `to`, in [`RATE_ONE`]ths: day by day, or further back
/// month by month where the source can.
pub fn fetch(source: &Source, currency: Currency, from: Date, to: Date) -> Result<Vec<(Date, i64)>, Error> {
    fetch_within(source, currency, from, to, TIMEOUT)
}

fn fetch_within(source: &Source, currency: Currency, from: Date, to: Date, timeout: Duration) -> Result<Vec<(Date, i64)>, Error> {
    let recent = to.checked_sub(DAILY).unwrap_or(from);
    match &source.monthly {
        Some(monthly) if from < recent => {
            let before = recent.previous_day().unwrap_or(recent);
            let mut rows = ask(monthly, source, currency, from, before, timeout)?;
            rows.extend(ask(&source.url, source, currency, recent, to, timeout)?);
            Ok(rows)
        }
        _ => ask(&source.url, source, currency, from, to, timeout),
    }
}

/// One request to `url`, read by the paths of `source`.
fn ask(url: &str, source: &Source, currency: Currency, from: Date, to: Date, timeout: Duration) -> Result<Vec<(Date, i64)>, Error> {
    let url = url.trim();
    // Without `{quote}` the answer would be taken for whichever currency was asked.
    if !url.contains("{quote}") || !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(Error::Address);
    }
    let url = url
        .replace("{base}", Currency::EUR.as_str())
        .replace("{quote}", currency.as_str())
        .replace("{from}", &from.to_string())
        .replace("{to}", &to.to_string());
    let agent = ureq::Agent::new_with_config(
        config().timeout_global(Some(timeout)).max_redirects(0).max_redirects_will_error(false).http_status_as_error(false).build(),
    );
    let mut response = agent.get(&url).call().map_err(|e| match e {
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => Error::Address,
        _ => Error::Network,
    })?;
    if response.status().as_u16() != 200 {
        return Err(Error::Refused(response.status().as_u16()));
    }
    let body = response.body_mut().with_config().limit(LIMIT).read_to_string().map_err(|e| match e {
        ureq::Error::BodyExceedsLimit(_) => Error::TooLarge,
        _ => Error::Network,
    })?;
    read(&body, source, to).ok_or(Error::Data)
}

/// A client with the system's certificates.
fn config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    // shortcut: rustls calls `ring` deprecated for want of post-quantum key exchange; its successor aws-lc needs
    // cmake on every release platform. Move when a rate server asks for it or `ring` is removed.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    // The system's certificates; one that cannot be read is left out, and then its server is not trusted.
    let roots = rustls_native_certs::load_native_certs().certs;
    let roots = roots.iter().map(|c| Certificate::from_der(c.as_ref()).to_owned()).collect();
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::Specific(Arc::new(roots)))
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build();
    ureq::Agent::config_builder().tls_config(tls)
}

/// The rates of an answer up to `to`; one bad row and none are taken.
fn read(body: &str, source: &Source, to: Date) -> Option<Vec<(Date, i64)>> {
    let (dates, rates) = (pick(body, &source.dates)?, pick(body, &source.rates)?);
    if dates.len() != rates.len() {
        return None;
    }
    let rows = dates.into_iter().zip(rates).map(|(d, r)| Some((date(d)?, decimal(r)?)));
    let mut rows: Vec<_> = rows.collect::<Option<_>>()?;
    rows.retain(|r| r.0 <= to);
    // Two rates for a day are an answer about more than one currency.
    rows.sort_unstable();
    rows.windows(2).all(|w| w[0].0 != w[1].0).then_some(rows)
}

/// What is at `path`: names joined by points, `[*]` for every entry of a list.
// shortcut: no list positions and no dates as names (`rates.2026-01-01.USD`); add them when a source needs it.
fn pick<'a>(json: &'a str, path: &str) -> Option<Vec<&'a str>> {
    let mut found = vec![json];
    for part in path.trim().split('.') {
        let (name, each) = part.strip_suffix("[*]").map_or((part, false), |n| (n, true));
        if !name.is_empty() {
            for value in &mut found {
                let map: BTreeMap<String, &RawValue> = serde_json::from_str(value).ok()?;
                *value = map.get(name)?.get();
            }
        }
        if each {
            let mut all = Vec::new();
            for value in found {
                let list: Vec<&RawValue> = serde_json::from_str(value).ok()?;
                all.extend(list.into_iter().map(RawValue::get));
            }
            found = all;
        }
    }
    Some(found)
}

/// `"2026-01-31"`, also with a time after it.
fn date(value: &str) -> Option<Date> {
    let text = value.strip_prefix('"')?.strip_suffix('"')?;
    let (day, rest) = text.split_at_checked(10)?;
    if !rest.is_empty() && !rest.starts_with(['T', ' ']) {
        return None;
    }
    Date::parse(day, format_description!("[year]-[month]-[day]")).ok()
}

/// A positive number, also in quotes, as [`RATE_ONE`]ths, from its text: never through a float.
fn decimal(value: &str) -> Option<i64> {
    let text = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() || !whole.bytes().chain(part.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Nine places, the last one only to round.
    let nine: i64 = format!("{part:0<9}").get(..9)?.parse().ok()?;
    let units = whole.parse::<i64>().ok()?.checked_mul(RATE_ONE)?.checked_add((nine + 5) / 10)?;
    (units > 0).then_some(units)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use time::macros::date;

    use super::*;

    /// A server that answers one request with `answer`; returns its address and the request line it got.
    fn server(answer: String) -> (String, thread::JoinHandle<String>) {
        let (address, served) = serving(vec![answer]);
        (address, thread::spawn(move || served.join().unwrap().remove(0)))
    }

    /// The same for one request after the other.
    fn serving(answers: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let served = thread::spawn(move || {
            let line = |answer: String| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).unwrap();
                // The client may hang up on an answer it has had enough of.
                let _ = stream.write_all(answer.as_bytes());
                String::from_utf8_lossy(&request[..n]).lines().next().unwrap_or_default().to_owned()
            };
            answers.into_iter().map(line).collect()
        });
        (address, served)
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    fn january(source: &Source) -> Result<Vec<(Date, i64)>, Error> {
        fetch(source, "USD".parse().unwrap(), date!(2026 - 01 - 01), date!(2026 - 01 - 31))
    }

    #[test]
    fn a_frankfurter_answer_is_read_without_floats_and_only_codes_and_dates_are_sent() {
        let body = r#"[{"date":"2026-01-02","base":"EUR","quote":"USD","rate":1.0711},
                       {"date":"2026-01-03","base":"EUR","quote":"USD","rate":"0.123456789"},
                       {"date":"2026-02-01","base":"EUR","quote":"USD","rate":2}]"#;
        let (address, served) = server(ok(body));
        let found = january(&Source::frankfurter(&address)).unwrap();
        assert_eq!(found, [(date!(2026 - 01 - 02), 107_110_000), (date!(2026 - 01 - 03), 12_345_679)], "nothing past `to`");
        assert_eq!(served.join().unwrap(), "GET /v2/rates?from=2026-01-01&to=2026-01-31&base=EUR&quotes=USD HTTP/1.1");
    }

    #[test]
    fn years_back_are_asked_month_by_month_and_the_last_90_days_day_by_day() {
        let month = ok(r#"[{"date":"2025-01-01","rate":2}]"#);
        let day = ok(r#"[{"date":"2026-12-01","rate":3}]"#);
        let (address, served) = serving(vec![month, day]);
        let source = Source::frankfurter(&address);
        let found = fetch(&source, "USD".parse().unwrap(), date!(2021 - 01 - 01), date!(2026 - 12 - 31)).unwrap();
        assert_eq!(found, [(date!(2025 - 01 - 01), 2 * RATE_ONE), (date!(2026 - 12 - 01), 3 * RATE_ONE)]);
        let lines = served.join().unwrap();
        assert!(lines[0].contains("from=2021-01-01&to=2026-10-01&") && lines[0].contains("&group=month"), "{lines:?}");
        assert!(lines[1].contains("from=2026-10-02&to=2026-12-31&") && !lines[1].contains("group"), "{lines:?}");
    }

    #[test]
    fn a_custom_answer_is_read_by_its_paths_and_a_bad_row_spoils_all() {
        let source = |url: String| Source {
            monthly: None,
            url: url + "/?c={quote}",
            dates: "data.rows[*].day".into(),
            rates: "data.rows[*].v".into(),
        };
        let (address, _served) = server(ok(r#"{"data":{"rows":[{"day":"2026-01-02T16:00:00Z","v":"1.5"}]}}"#));
        assert_eq!(january(&source(address)), Ok(vec![(date!(2026 - 01 - 02), 150_000_000)]));
        for body in [
            r#"{"data":{"rows":[{"day":"2026-01-02","v":1.5},{"day":"2026-01-03","v":-1}]}}"#,
            r#"{"data":{"rows":[{"day":"2026-01-02","v":1e3}]}}"#,
            r#"{"data":{"rows":[{"day":"2026-13-02","v":1}]}}"#,
            r#"{"data":{"rows":[{"day":"2026-01-1-","v":1}]}}"#,
            r#"{"data":{"rows":[{"day":"+026-01-01","v":1}]}}"#,
            r#"{"data":{"rows":[{"day":"2026-01-02","v":1},{"day":"2026-01-02","v":160}]}}"#,
            r#"{"data":{}}"#,
            "<html>",
        ] {
            let (address, _served) = server(ok(body));
            assert_eq!(january(&source(address)), Err(Error::Data), "{body}");
        }
    }

    #[test]
    fn refusals_redirects_large_and_slow_answers_are_errors_without_the_address() {
        for (answer, want) in [
            ("HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n".to_owned(), Error::Refused(429)),
            ("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n".to_owned(), Error::Refused(302)),
            (ok(&" ".repeat(usize::try_from(LIMIT).unwrap() + 1)), Error::TooLarge),
        ] {
            let (address, _served) = server(answer);
            assert_eq!(january(&Source::frankfurter(&address)), Err(want));
        }
        // Accepts and says nothing.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::frankfurter(&format!("http://{}/secret-key", silent.local_addr().unwrap()));
        let usd = "USD".parse().unwrap();
        let slow = fetch_within(&source, usd, date!(2026 - 01 - 01), date!(2026 - 01 - 31), Duration::from_millis(200));
        assert_eq!(slow, Err(Error::Network));
        let fixed = Source { url: "https://example.com/usd".into(), ..Source::frankfurter("") };
        assert_eq!(january(&fixed), Err(Error::Address), "no {{quote}}");
        for address in ["ftp://example.com", "example.com", "http://"] {
            let found = january(&Source::frankfurter(address));
            assert!(matches!(found, Err(Error::Address | Error::Network)), "{address}: {found:?}");
        }
    }
}
