//! `ledgerlink-inbox` v1 (ROK-2460 §3e): the pinned goldens, the refused
//! fixtures, D8 (unknown keys never reach the file), the escaping property
//! and the HTTP outcomes.

use super::TOKEN;
use crate::ledgerlink_inbox::{
    extract, fetch, inbox_json, parse, render, sha256_hex, utf16_len, within_cap, FetchError,
    Inbox, InboxEntry, FILE_MAX_BYTES, INBOX_GLOBAL, MAX_GUILDS, MOTD_MAX, NAME_MAX,
};
use crate::lua_long_string::bracket_level;
use crate::token::DeviceToken;
use serde_json::Value;
use std::path::PathBuf;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ROUTE: &str = "/api/companion/v1/ledgerlink-inbox";

fn contract() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/ledgerlink-inbox/v1")
}

fn json_files(dir: PathBuf) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixture dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| {
            let stem = p.file_stem().expect("stem").to_string_lossy().into_owned();
            (stem, std::fs::read(&p).expect("read fixture"))
        })
        .collect();
    out.sort();
    out
}

#[test]
fn every_valid_fixture_renders_its_golden_byte_for_byte() {
    let cases = json_files(contract().join("fixtures"));
    assert_eq!(
        cases.len(),
        5,
        "empty, max-guilds, one-guild, realmed-guild, tricky-text"
    );
    for (case, bytes) in cases {
        let inbox = parse(&bytes).unwrap_or_else(|e| panic!("{case}: {e}"));
        let golden = std::fs::read(contract().join(format!("fixtures/inbox-lua/{case}.lua")))
            .unwrap_or_else(|e| panic!("{case}.lua: {e}"));
        let file = render(&inbox);
        assert_eq!(file.as_bytes(), golden.as_slice(), "{case}");
        assert!(within_cap(&file), "{case}");
        let back: Value = serde_json::from_str(extract(&file).expect("extract")).expect("json");
        let fixture: Value = serde_json::from_slice(&bytes).expect("fixture json");
        assert_eq!(back, fixture, "{case}: the file decodes to the fixture");
    }
}

#[test]
fn the_empty_inbox_is_the_contract_line_and_tricky_text_needs_level_three() {
    assert_eq!(
        render(&Inbox::empty()),
        "RaidLedgerInbox = [=[{\"inboxVersion\":1,\"guilds\":[]}]=]\n"
    );
    let tricky = std::fs::read(contract().join("fixtures/tricky-text.json")).expect("read");
    let json = inbox_json(&parse(&tricky).expect("parse"));
    assert!(bracket_level(&json) >= 3, "level {}", bracket_level(&json));
}

/// D8: the server's unknown keys are ignored, never refused, and never
/// reach the file. These are the only two `invalid/` fixtures the Companion
/// accepts; the server's Zod schema (`.strict()`) refuses them before sending.
const STRIPPED_NOT_REFUSED: [&str; 2] = ["unknown-top-key", "unknown-entry-key"];

#[test]
fn every_other_invalid_fixture_is_refused_at_its_contract_path() {
    let dir = contract().join("fixtures/invalid");
    let expected: Value =
        serde_json::from_slice(&std::fs::read(dir.join("EXPECTED.json")).expect("EXPECTED"))
            .expect("EXPECTED json");
    let cases: Vec<_> = json_files(dir)
        .into_iter()
        .filter(|(c, _)| c != "EXPECTED")
        .collect();
    assert_eq!(cases.len(), 18);
    for (case, bytes) in cases {
        let want = expected[&case]["path"].as_str().expect("EXPECTED entry");
        if STRIPPED_NOT_REFUSED.contains(&case.as_str()) {
            let file = render(&parse(&bytes).unwrap_or_else(|e| panic!("{case}: {e}")));
            for key in ["generatedAt", "gameId"] {
                assert!(
                    !file.contains(key),
                    "{case}: unknown key {key} reached the file"
                );
            }
            continue;
        }
        let err = parse(&bytes).expect_err(&case);
        if case.contains("lone-surrogate") {
            assert_eq!(err.path, "", "{case}: serde_json refuses it while parsing");
        } else {
            assert_eq!(err.path, want, "{case}: {}", err.reason);
        }
    }
}

#[test]
fn an_unknown_server_key_is_ignored_and_absent_from_the_file() {
    let raw = std::fs::read(contract().join("fixtures/one-guild.json")).expect("read");
    let mut v: Value = serde_json::from_slice(&raw).expect("json");
    v["serverOnly"] = "SECRET_TOP".into();
    v["guilds"][0]["note"] = "SECRET_ENTRY".into();
    let inbox = parse(&serde_json::to_vec(&v).expect("ser")).expect("unknown keys are ignored");
    let file = render(&inbox);
    assert!(!file.contains("SECRET_") && !file.contains("serverOnly") && !file.contains("note"));
    let golden = std::fs::read(contract().join("fixtures/inbox-lua/one-guild.lua")).expect("lua");
    assert_eq!(file.as_bytes(), golden.as_slice());
}

#[test]
fn a_missing_realm_key_is_refused_not_read_as_null() {
    let raw = std::fs::read(contract().join("fixtures/one-guild.json")).expect("read");
    let mut v: Value = serde_json::from_slice(&raw).expect("json");
    v["guilds"][0]
        .as_object_mut()
        .expect("entry")
        .remove("realm");
    assert!(parse(&serde_json::to_vec(&v).expect("ser")).is_err());
}

#[test]
fn hub_updated_at_needs_utc_milliseconds_and_a_real_date() {
    use crate::ledgerlink_inbox::is_iso_utc_millis as ok;
    assert!(ok("2026-12-01T18:30:00.000Z") && ok("2024-02-29T23:59:59.999Z"));
    for bad in [
        "2026-12-01T18:30:00Z",
        "2026-12-01T18:30:00.000000Z",
        "2026-12-01T18:30:00.000+00:00",
        "2026-12-01 18:30:00.000Z",
        "2025-02-29T00:00:00.000Z",
        "2026-13-01T00:00:00.000Z",
        "2026-12-01T24:00:00.000Z",
    ] {
        assert!(!ok(bad), "{bad}");
    }
}

/// Deterministic xorshift so the property test needs no new dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn entry(id: u64, motd: String) -> InboxEntry {
    InboxEntry {
        hub_guild_id: id,
        region: "eu".into(),
        guild_name: "Bracket ]=] Guild".into(),
        guild_name_key: "bracket ]=] guild".into(),
        realm: Some("Realm [[x]]".into()),
        motd_sha256: sha256_hex(&motd),
        motd,
        hub_updated_at: "2026-12-01T18:30:00.000Z".into(),
    }
}

#[test]
fn random_bracket_heavy_text_always_renders_one_decodable_long_string() {
    const ALPHABET: [&str; 10] = ["]", "=", "[", "\"", "\\", "\n", "é", "漢", "🙂", "a"];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..2000 {
        let mut motd = String::new();
        let len = 1 + rng.next() % 60;
        for _ in 0..len {
            let piece = ALPHABET[(rng.next() % 10) as usize];
            if utf16_len(&motd) + utf16_len(piece) <= MOTD_MAX {
                motd.push_str(piece);
            }
        }
        let inbox = Inbox {
            inbox_version: 1,
            guilds: vec![entry(1, motd)],
        };
        let file = render(&inbox);
        assert!(file.starts_with(&format!("{INBOX_GLOBAL} = [=")), "{file}");
        assert_eq!(file.matches('\n').count(), 1, "one line: {file}");
        let json = extract(&file).expect("one long string");
        let close = format!("]{}]", "=".repeat(bracket_level(json)));
        assert!(
            !json.contains(&close),
            "the JSON closes its own string: {file}"
        );
        assert_eq!(parse(json.as_bytes()).expect("round trip"), inbox);
    }
}

#[test]
fn twenty_worst_case_entries_fit_the_file_cap() {
    let worst = |n: usize| "\u{1}".repeat(n);
    let guilds = (1..=MAX_GUILDS as u64)
        .map(|id| InboxEntry {
            guild_name: worst(NAME_MAX),
            guild_name_key: worst(NAME_MAX),
            realm: Some(worst(NAME_MAX)),
            ..entry(id, worst(MOTD_MAX))
        })
        .collect();
    let file = render(&Inbox {
        inbox_version: 1,
        guilds,
    });
    assert!(file.len() <= FILE_MAX_BYTES, "{} bytes", file.len());
}

async fn answering(status: u16, body: &str) -> Result<Inbox, FetchError> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ROUTE))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    let token = DeviceToken::parse(TOKEN).expect("token");
    fetch(&server.uri(), &token).await
}

#[tokio::test]
async fn fetch_maps_each_status_to_its_outcome() {
    let one = std::fs::read_to_string(contract().join("fixtures/one-guild.json")).expect("read");
    let got = answering(200, &one).await.expect("200 parses");
    assert_eq!(got.guilds.len(), 1);
    assert_eq!(answering(401, "{}").await, Err(FetchError::Unauthorized));
    assert_eq!(answering(404, "").await, Err(FetchError::Empty));
    for status in [429, 500, 503, 403] {
        let got = answering(status, "").await;
        assert!(
            matches!(got, Err(FetchError::Transient(_))),
            "{status}: {got:?}"
        );
    }
    let bad = answering(200, r#"{"inboxVersion":2,"guilds":[]}"#).await;
    assert!(matches!(bad, Err(FetchError::Invalid(_))), "{bad:?}");
}

#[tokio::test]
async fn fetch_reports_an_unreachable_server_as_transient() {
    let token = DeviceToken::parse(TOKEN).expect("token");
    let got = fetch("http://127.0.0.1:9", &token).await;
    assert!(matches!(got, Err(FetchError::Transient(_))), "{got:?}");
}

/// A serde refusal reaches the user-visible log: it names a category and a
/// position, never a server-sent value.
#[test]
fn a_serde_refusal_never_quotes_the_server_value() {
    let wrong_type = parse(br#"{"inboxVersion":"SECRET_VALUE","guilds":[]}"#).expect_err("type");
    let text = wrong_type.to_string();
    assert!(!text.contains("SECRET_VALUE"), "{text}");
    assert!(
        text.contains("does not match the contract at line 1 column"),
        "{text}"
    );
    let broken = parse(b"{\"inboxVersion\":1,").expect_err("eof");
    assert!(
        broken.reason.starts_with("not valid JSON at line 1"),
        "{broken}"
    );
}
