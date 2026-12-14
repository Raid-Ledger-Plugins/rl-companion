//! The `ledgerlink-inbox` v1 contract (ROK-2460, pinned at
//! `contracts/ledgerlink-inbox/v1/`): fetch the hub's wanted guild MOTDs,
//! validate them like the server's Zod schema, and render `Inbox.lua`.
//!
//! D8: unknown keys in the server's answer are ignored, and the file is
//! re-serialised from the pinned fields only (in the pinned key order), so a
//! future server field never reaches the addon folder and server bytes are
//! never written through. Only [`parse`] builds an [`Inbox`] from the wire,
//! and it always validates.

use crate::config::API_PREFIX;
use crate::lua_long_string;
use crate::token::DeviceToken;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const INBOX_PATH: &str = "companion/v1/ledgerlink-inbox";
pub const INBOX_GLOBAL: &str = "RaidLedgerInbox";
pub const INBOX_VERSION: u64 = 1;
pub const MAX_GUILDS: usize = 20;
pub const FILE_MAX_BYTES: usize = 65536;
pub const NAME_MAX: usize = 64;
/// `WOW_GUILD_MOTD_MAX`, in UTF-16 code units.
pub const MOTD_MAX: usize = 255;
pub const REGIONS: [&str; 5] = ["us", "kr", "eu", "tw", "cn"];
/// Largest answer body read before parsing (the valid maximum is under 64 KiB).
pub const BODY_MAX_BYTES: usize = 4 * FILE_MAX_BYTES;
/// JavaScript's `Number.MAX_SAFE_INTEGER`: Zod's `.int()` bound.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// `$defs/inbox`. Field order is the file's key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inbox {
    pub inbox_version: u64,
    pub guilds: Vec<InboxEntry>,
}

/// `$defs/inbox-entry`. Field order is the file's key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxEntry {
    pub hub_guild_id: u64,
    pub region: String,
    pub guild_name: String,
    pub guild_name_key: String,
    /// Required key; `null` for a realm-less (Forever) guild.
    #[serde(deserialize_with = "required_nullable")]
    pub realm: Option<String>,
    pub motd: String,
    pub motd_sha256: String,
    pub hub_updated_at: String,
}

/// `Option` without serde's implicit "missing means `None`": the key must
/// be present (`string | null` in the contract).
fn required_nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

impl Inbox {
    /// `{"inboxVersion":1,"guilds":[]}`: nothing wanted.
    pub fn empty() -> Self {
        Self {
            inbox_version: INBOX_VERSION,
            guilds: Vec::new(),
        }
    }
}

/// Why an answer was refused: the Zod-style path and a reason.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid ledgerlink inbox at `{path}`: {reason}")]
pub struct InvalidInbox {
    pub path: String,
    pub reason: String,
}

fn bad(path: String, reason: &str) -> InvalidInbox {
    InvalidInbox {
        path,
        reason: reason.to_owned(),
    }
}

/// Parse and validate an answer body. A lone surrogate escape is refused by
/// serde_json itself (path `""`).
pub fn parse(bytes: &[u8]) -> Result<Inbox, InvalidInbox> {
    let inbox: Inbox = serde_json::from_slice(bytes).map_err(|e| serde_refusal(&e))?;
    validate(&inbox)?;
    Ok(inbox)
}

/// A serde refusal as a category and position only: serde's own text can
/// quote server-sent values, and this reason reaches the user-visible log.
fn serde_refusal(e: &serde_json::Error) -> InvalidInbox {
    use serde_json::error::Category;
    let what = match e.classify() {
        Category::Syntax | Category::Eof | Category::Io => "not valid JSON",
        Category::Data => "does not match the contract",
    };
    InvalidInbox {
        path: String::new(),
        reason: format!("{what} at line {} column {}", e.line(), e.column()),
    }
}

/// The contract's rules (`LedgerlinkInboxSchema`), first failure wins.
pub fn validate(inbox: &Inbox) -> Result<(), InvalidInbox> {
    if inbox.inbox_version != INBOX_VERSION {
        return Err(bad("inboxVersion".into(), "must be 1"));
    }
    if inbox.guilds.len() > MAX_GUILDS {
        return Err(bad("guilds".into(), "more than 20 guilds"));
    }
    let mut previous = 0;
    for (i, entry) in inbox.guilds.iter().enumerate() {
        validate_entry(entry, &format!("guilds.{i}"))?;
        if entry.hub_guild_id <= previous {
            return Err(bad(format!("guilds.{i}.hubGuildId"), "not sorted/unique"));
        }
        previous = entry.hub_guild_id;
    }
    Ok(())
}

fn validate_entry(e: &InboxEntry, at: &str) -> Result<(), InvalidInbox> {
    let p = |field: &str| format!("{at}.{field}");
    if e.hub_guild_id == 0 || e.hub_guild_id > MAX_SAFE_INTEGER {
        return Err(bad(p("hubGuildId"), "not a positive safe integer"));
    }
    if !REGIONS.contains(&e.region.as_str()) {
        return Err(bad(p("region"), "unknown region"));
    }
    check_name(&e.guild_name, &p("guildName"))?;
    check_name(&e.guild_name_key, &p("guildNameKey"))?;
    if let Some(realm) = &e.realm {
        check_name(realm, &p("realm"))?;
    }
    check_len(&e.motd, MOTD_MAX, &p("motd"))?;
    if e.motd.chars().any(motd_control) {
        return Err(bad(p("motd"), "holds a control character"));
    }
    if !is_lower_hex_64(&e.motd_sha256) {
        return Err(bad(p("motdSha256"), "not 64 lower-case hex"));
    }
    if !is_iso_utc_millis(&e.hub_updated_at) {
        return Err(bad(p("hubUpdatedAt"), "not ISO-8601 UTC with milliseconds"));
    }
    if e.motd_sha256 != sha256_hex(&e.motd) {
        return Err(bad(p("motdSha256"), "not the SHA-256 of motd"));
    }
    Ok(())
}

/// Length in UTF-16 code units, as JavaScript counts it.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn check_len(text: &str, max: usize, path: &str) -> Result<(), InvalidInbox> {
    match utf16_len(text) {
        0 => Err(bad(path.into(), "empty")),
        n if n > max => Err(bad(path.into(), "too long")),
        _ => Ok(()),
    }
}

fn check_name(text: &str, path: &str) -> Result<(), InvalidInbox> {
    check_len(text, NAME_MAX, path)?;
    if text.chars().any(name_control) {
        return Err(bad(path.into(), "holds a control character"));
    }
    Ok(())
}

/// U+0000–U+001F and U+007F–U+009F (names hold no control character).
fn name_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}')
}

/// The hub MOTD rule: the name set, except `\n` and `\r`.
fn motd_control(c: char) -> bool {
    name_control(c) && c != '\n' && c != '\r'
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Lower-hex SHA-256 of `text` as UTF-8 (`ledgerlinkInboxSha256Hex`).
pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ` with a real calendar date (Zod
/// `z.iso.datetime({ precision: 3 })`).
pub fn is_iso_utc_millis(s: &str) -> bool {
    let b = s.as_bytes();
    let shape = b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && num(11..13) < 24 && num(14..16) < 60 && num(17..19) < 60
}

/// The compact JSON of the pinned fields, in the pinned key order.
///
/// # Panics
/// Never in practice: the struct holds only strings and integers, which
/// serde_json always serialises. A failure must not pass silently as an
/// empty long string written into the addon folder.
pub fn inbox_json(inbox: &Inbox) -> String {
    serde_json::to_string(inbox).expect("an Inbox of strings and integers always serialises")
}

/// The whole `Inbox.lua`: `RaidLedgerInbox = [=…=[<json>]=…=]\n`.
pub fn render(inbox: &Inbox) -> String {
    lua_long_string::render(INBOX_GLOBAL, &inbox_json(inbox))
}

/// The JSON inside a rendered `Inbox.lua` (tests and diagnostics).
pub fn extract(text: &str) -> Option<&str> {
    lua_long_string::extract(INBOX_GLOBAL, text)
}

/// A rendered file is within `LEDGERLINK_INBOX_FILE_MAX_BYTES`.
pub fn within_cap(file: &str) -> bool {
    file.len() <= FILE_MAX_BYTES
}

/// Why a fetch gave no inbox.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// 401: the token is revoked or unknown (`revoke_after_401`, then write
    /// the empty inbox).
    #[error("the server answered HTTP 401")]
    Unauthorized,
    /// 404: an older server without the route; treat as the empty inbox.
    #[error("the server has no ledgerlink inbox (HTTP 404)")]
    Empty,
    /// Network error, 429, 5xx or another status: keep the last file.
    #[error("{0}")]
    Transient(String),
    /// 200 with a body the contract refuses: keep the last file, log it.
    #[error(transparent)]
    Invalid(#[from] InvalidInbox),
}

/// The inbox URL for a normalised server origin.
pub fn inbox_url(server: &str) -> Result<url::Url, String> {
    let mut base = url::Url::parse(server).map_err(|e| format!("Bad server URL: {e}"))?;
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    base.join(API_PREFIX)
        .and_then(|u| u.join(INBOX_PATH))
        .map_err(|e| format!("Bad server URL: {e}"))
}

/// One `GET /companion/v1/ledgerlink-inbox` with the device token.
pub async fn fetch(server: &str, token: &DeviceToken) -> Result<Inbox, FetchError> {
    let transient = FetchError::Transient;
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| transient(format!("HTTP client: {e}")))?;
    let mut res = http
        .get(inbox_url(server).map_err(transient)?)
        .bearer_auth(token.expose())
        .send()
        .await
        .map_err(|_| transient("could not reach the server".to_owned()))?;
    match res.status().as_u16() {
        200 => {}
        401 => return Err(FetchError::Unauthorized),
        404 => return Err(FetchError::Empty),
        c => return Err(transient(format!("the server answered HTTP {c}"))),
    }
    let mut body = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| transient("the answer was cut off".to_owned()))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > BODY_MAX_BYTES {
            return Err(bad(String::new(), "answer larger than the cap").into());
        }
    }
    Ok(parse(&body)?)
}
