//! ROK-2460 §3c / §3e: the inbox task's write path against a temp WoW folder
//! and a `wiremock` server — one file name, never a created folder, no
//! rewrite of identical bytes, D13's clearing rules.

use super::TOKEN;
use crate::ledgerlink_inbox::{parse, render, Inbox};
use crate::ledgerlink_inbox_task::{
    assigns_inbox, current_inbox_guild_names, gate, poll_once, FileAction, Plan, TOKEN_UNREADABLE,
};
use crate::runtime::Runtime;
use crate::state::Shared;
use crate::token::{DeviceToken, TokenError, TokenStore};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ROUTE: &str = "/api/companion/v1/ledgerlink-inbox";
const ERA: &str = "_classic_era_";
const RETAIL: &str = "_retail_";
const STUB: &str = "-- RaidLedgerInbox is written by the Raid Ledger Companion.\n";
const EMPTY_ANSWER: &[u8] = br#"{"inboxVersion":1,"guilds":[]}"#;

fn fixture(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../contracts/ledgerlink-inbox/v1/fixtures")
        .join(name);
    std::fs::read(p).expect("fixture")
}

fn ll(wow: &Path, flavor: &str) -> PathBuf {
    wow.join(flavor).join("Interface/AddOns/LedgerLink")
}

fn inbox_file(wow: &Path, flavor: &str) -> PathBuf {
    ll(wow, flavor).join("Inbox.lua")
}

struct Env {
    wow: PathBuf,
    server: MockServer,
    shared: Shared,
    rt: Runtime,
}

/// `_classic_era_` has LedgerLink, `_retail_` has only `Interface/AddOns`.
/// Linked, collector on, `/config` lists `wow-ledgerlink` enabled.
async fn env(name: &str) -> Env {
    let dir = super::temp_dir(&format!("inbox-task-{name}"));
    let wow = dir.join("World of Warcraft");
    std::fs::create_dir_all(ll(&wow, ERA)).expect("era");
    std::fs::create_dir_all(wow.join(RETAIL).join("Interface/AddOns")).expect("retail");
    let server = MockServer::start().await;
    let shared = Shared::new(
        dir.join("config.json"),
        Box::new(crate::token::MemoryStore::default()),
    );
    let sc = serde_json::json!({"contracts": [{"id": "wow-ledgerlink", "enabled": true}]});
    shared
        .update_config(|c| {
            c.server_url = server.uri();
            c.wow_dir = wow.to_string_lossy().into_owned();
            c.set_collector_enabled("wow-ledgerlink", true);
            c.last_server_config = Some(serde_json::from_value(sc).expect("config"));
        })
        .expect("save config");
    let token = DeviceToken::parse(TOKEN).expect("token");
    shared.save_token(&server.uri(), &token).expect("token");
    let rt = Runtime::new(dir.join("sent.json"));
    Env {
        wow,
        server,
        shared,
        rt,
    }
}

async fn answer(e: &Env, status: u16, body: Option<Vec<u8>>) {
    e.server.reset().await;
    let mut res = ResponseTemplate::new(status);
    if let Some(b) = body {
        res = res.set_body_raw(b, "application/json");
    }
    Mock::given(method("GET"))
        .and(path(ROUTE))
        .respond_with(res)
        .mount(&e.server)
        .await;
}

fn rendered(name: &str) -> String {
    render(&parse(&fixture(name)).expect("valid fixture"))
}

fn empty() -> String {
    render(&Inbox::empty())
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).expect("read Inbox.lua")
}

fn age(p: &Path) -> SystemTime {
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let f = std::fs::File::options().write(true).open(p).expect("open");
    f.set_modified(old).expect("set mtime");
    old
}

fn mtime(p: &Path) -> SystemTime {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .expect("mtime")
}

#[tokio::test]
async fn only_the_flavor_with_ledgerlink_gets_the_file_and_no_folder_is_created() {
    let e = env("two-flavors").await;
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    let (plan, actions) = poll_once(&e.shared, &e.rt).await;
    assert!(matches!(plan, Plan::Write(_)));
    assert_eq!(
        actions,
        vec![
            (ERA.to_owned(), FileAction::Written),
            (RETAIL.to_owned(), FileAction::NotInstalled),
        ]
    );
    assert_eq!(read(&inbox_file(&e.wow, ERA)), rendered("one-guild.json"));
    assert!(!ll(&e.wow, RETAIL).exists(), "LedgerLink folder created");
    let names: Vec<_> = std::fs::read_dir(ll(&e.wow, ERA))
        .expect("dir")
        .map(|d| d.expect("entry").file_name())
        .collect();
    assert_eq!(names, vec!["Inbox.lua"], "only Inbox.lua, no temp left");
}

#[tokio::test]
async fn an_unchanged_answer_leaves_the_file_alone_and_a_changed_one_rewrites_it() {
    let e = env("unchanged").await;
    let file = inbox_file(&e.wow, ERA);
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    poll_once(&e.shared, &e.rt).await;
    let old = age(&file);
    let (_, actions) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(actions[0], (ERA.to_owned(), FileAction::Unchanged));
    assert_eq!(mtime(&file), old, "identical bytes were rewritten");
    answer(&e, 200, Some(fixture("realmed-guild.json"))).await;
    let (_, actions) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(actions[0], (ERA.to_owned(), FileAction::Written));
    assert_ne!(mtime(&file), old);
    assert_eq!(read(&file), rendered("realmed-guild.json"));
}

#[tokio::test]
async fn a_401_writes_the_empty_inbox_and_drops_the_link() {
    let e = env("401").await;
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    poll_once(&e.shared, &e.rt).await;
    answer(&e, 401, None).await;
    let (plan, _) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(plan, Plan::Clear);
    assert_eq!(read(&inbox_file(&e.wow, ERA)), empty());
    assert!(e.shared.token().expect("store").is_none(), "token kept");
    assert!(!ll(&e.wow, RETAIL).exists());
}

#[tokio::test]
async fn a_404_from_an_older_server_clears_a_real_inbox_and_keeps_the_link() {
    let e = env("404").await;
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    poll_once(&e.shared, &e.rt).await;
    answer(&e, 404, None).await;
    let (plan, _) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(plan, Plan::Clear);
    assert_eq!(read(&inbox_file(&e.wow, ERA)), empty());
    assert!(e.shared.token().expect("store").is_some());
}

/// D13 for an empty answer (200 no guilds, or 404): only a non-empty inbox
/// is rewritten; the stub, an already-empty file and a missing file are not.
#[tokio::test]
async fn an_empty_answer_writes_only_over_a_non_empty_inbox() {
    for (status, body) in [(200, Some(EMPTY_ANSWER.to_vec())), (404, None)] {
        let e = env(&format!("empty-answer-{status}")).await;
        std::fs::create_dir_all(ll(&e.wow, RETAIL)).expect("retail ll");
        std::fs::write(inbox_file(&e.wow, ERA), STUB).expect("era stub");
        let stub_time = age(&inbox_file(&e.wow, ERA));
        answer(&e, status, body.clone()).await;
        let (plan, actions) = poll_once(&e.shared, &e.rt).await;
        assert_eq!(plan, Plan::Clear, "{status}");
        assert_eq!(
            actions,
            vec![
                (ERA.to_owned(), FileAction::Left),
                (RETAIL.to_owned(), FileAction::Left),
            ],
            "{status}: stub and missing file left"
        );
        assert_eq!(read(&inbox_file(&e.wow, ERA)), STUB);
        assert_eq!(mtime(&inbox_file(&e.wow, ERA)), stub_time);
        assert!(
            !inbox_file(&e.wow, RETAIL).exists(),
            "{status}: file created"
        );
        std::fs::write(inbox_file(&e.wow, ERA), rendered("one-guild.json")).expect("era");
        let (_, actions) = poll_once(&e.shared, &e.rt).await;
        assert_eq!(
            actions[0],
            (ERA.to_owned(), FileAction::Written),
            "{status}"
        );
        assert_eq!(read(&inbox_file(&e.wow, ERA)), empty());
        let empty_time = age(&inbox_file(&e.wow, ERA));
        let (_, actions) = poll_once(&e.shared, &e.rt).await;
        assert_eq!(actions[0], (ERA.to_owned(), FileAction::Left), "{status}");
        assert_eq!(mtime(&inbox_file(&e.wow, ERA)), empty_time);
    }
}

#[tokio::test]
async fn a_non_empty_answer_replaces_the_shipped_stub() {
    let e = env("over-stub").await;
    std::fs::write(inbox_file(&e.wow, ERA), STUB).expect("stub");
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    let (_, actions) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(actions[0], (ERA.to_owned(), FileAction::Written));
    assert_eq!(read(&inbox_file(&e.wow, ERA)), rendered("one-guild.json"));
}

/// A keychain that cannot be read right now.
struct BrokenStore;

impl TokenStore for BrokenStore {
    fn load(&self, _: &str) -> Result<Option<DeviceToken>, TokenError> {
        Err(TokenError::Keychain("locked".into()))
    }
    fn save(&self, _: &str, _: &DeviceToken) -> Result<(), TokenError> {
        Err(TokenError::Keychain("locked".into()))
    }
    fn clear(&self, _: &str) -> Result<(), TokenError> {
        Err(TokenError::Keychain("locked".into()))
    }
}

#[tokio::test]
async fn an_unreadable_token_store_keeps_the_last_file_and_never_fetches() {
    let e = env("token-blip").await;
    let file = inbox_file(&e.wow, ERA);
    std::fs::write(&file, rendered("one-guild.json")).expect("era");
    let old = age(&file);
    e.server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&e.server)
        .await;
    let blip = Shared::new(
        super::temp_dir("inbox-task-token-blip-cfg").join("config.json"),
        Box::new(BrokenStore),
    );
    let cfg = e.shared.config();
    blip.update_config(|c| *c = cfg).expect("save config");
    let (plan, actions) = poll_once(&blip, &e.rt).await;
    assert_eq!(plan, Plan::Keep(TOKEN_UNREADABLE.to_owned()));
    assert!(actions.is_empty());
    assert_eq!(read(&file), rendered("one-guild.json"));
    assert_eq!(mtime(&file), old);
}

#[tokio::test]
async fn a_5xx_or_an_invalid_answer_keeps_the_last_file() {
    let e = env("5xx").await;
    let file = inbox_file(&e.wow, ERA);
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    poll_once(&e.shared, &e.rt).await;
    let old = age(&file);
    let mut bad_sha: serde_json::Value =
        serde_json::from_slice(&fixture("one-guild.json")).expect("json");
    bad_sha["guilds"][0]["motdSha256"] = "0".repeat(64).into();
    let cases = [
        (503, None, "HTTP 503"),
        (
            200,
            Some(br#"{"inboxVersion":2,"guilds":[]}"#.to_vec()),
            "`inboxVersion`",
        ),
        (
            200,
            Some(serde_json::to_vec(&bad_sha).expect("bytes")),
            "`guilds.0.motdSha256`",
        ),
    ];
    for (status, body, why) in cases {
        answer(&e, status, body).await;
        let (plan, actions) = poll_once(&e.shared, &e.rt).await;
        assert!(
            matches!(&plan, Plan::Keep(reason) if reason.contains(why)),
            "{status}: {plan:?}"
        );
        assert!(actions.is_empty());
        assert_eq!(read(&file), rendered("one-guild.json"));
        assert_eq!(mtime(&file), old);
    }
}

#[tokio::test]
async fn gate_false_clears_a_real_inbox_but_leaves_the_stub_and_never_fetches() {
    let e = env("gate-off").await;
    std::fs::create_dir_all(ll(&e.wow, RETAIL)).expect("retail ll");
    std::fs::write(inbox_file(&e.wow, ERA), rendered("one-guild.json")).expect("era");
    std::fs::write(inbox_file(&e.wow, RETAIL), STUB).expect("stub");
    let stub_time = age(&inbox_file(&e.wow, RETAIL));
    e.server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&e.server)
        .await;
    e.shared
        .update_config(|c| c.set_collector_enabled("wow-ledgerlink", false))
        .expect("save");
    let (plan, actions) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(plan, Plan::Clear);
    assert_eq!(
        actions,
        vec![
            (ERA.to_owned(), FileAction::Written),
            (RETAIL.to_owned(), FileAction::Left),
        ]
    );
    assert_eq!(read(&inbox_file(&e.wow, ERA)), empty());
    assert_eq!(read(&inbox_file(&e.wow, RETAIL)), STUB);
    assert_eq!(mtime(&inbox_file(&e.wow, RETAIL)), stub_time);
    let era_time = age(&inbox_file(&e.wow, ERA));
    let (_, actions) = poll_once(&e.shared, &e.rt).await;
    assert_eq!(
        actions[0],
        (ERA.to_owned(), FileAction::Left),
        "already empty"
    );
    assert_eq!(mtime(&inbox_file(&e.wow, ERA)), era_time);
}

#[tokio::test]
async fn gate_false_creates_no_file_where_none_exists() {
    let e = env("gate-off-absent").await;
    e.shared
        .update_config(|c| c.set_collector_enabled("wow-ledgerlink", false))
        .expect("save");
    let (_, actions) = poll_once(&e.shared, &e.rt).await;
    assert!(actions.iter().all(|(_, a)| *a == FileAction::Left));
    assert!(!inbox_file(&e.wow, ERA).exists());
    assert!(!ll(&e.wow, RETAIL).exists());
}

#[test]
fn the_gate_needs_link_collector_and_server_contract() {
    let on = serde_json::json!({"contracts": [{"id": "wow-ledgerlink", "enabled": true}]});
    let off = serde_json::json!({"contracts": [{"id": "wow-ledgerlink", "enabled": false}]});
    let mut cfg = crate::config::AppConfig {
        last_server_config: Some(serde_json::from_value(on).expect("on")),
        ..Default::default()
    };
    assert!(!gate(&cfg, true), "collector off by default");
    cfg.set_collector_enabled("wow-ledgerlink", true);
    assert!(gate(&cfg, true));
    assert!(!gate(&cfg, false), "unlinked");
    cfg.last_server_config = Some(serde_json::from_value(off).expect("off"));
    assert!(!gate(&cfg, true), "server contract disabled");
    cfg.last_server_config = None;
    assert!(!gate(&cfg, true), "no /config yet");
}

#[test]
fn the_stub_and_comments_do_not_count_as_an_assignment() {
    assert!(!assigns_inbox(STUB.as_bytes()));
    assert!(!assigns_inbox(b"-- RaidLedgerInbox = nil\n"));
    assert!(!assigns_inbox(b"if RaidLedgerInbox == nil then end\n"));
    assert!(assigns_inbox(empty().as_bytes()));
    assert!(assigns_inbox(b"  RaidLedgerInbox=1\n"));
}

#[tokio::test]
async fn the_guild_names_come_from_the_file_on_disk() {
    let e = env("names").await;
    assert!(current_inbox_guild_names(&e.wow).is_empty());
    answer(&e, 200, Some(fixture("one-guild.json"))).await;
    poll_once(&e.shared, &e.rt).await;
    let expected: Vec<String> = parse(&fixture("one-guild.json"))
        .expect("fixture")
        .guilds
        .into_iter()
        .map(|g| g.guild_name)
        .collect();
    assert_eq!(current_inbox_guild_names(&e.wow), expected);
}

fn pending(contract: &'static str) -> crate::collector::PendingUpload {
    crate::collector::PendingUpload {
        contract,
        scope: "s".into(),
        item: "i".into(),
        sha256: "0".repeat(64),
        label: "l".into(),
        body: serde_json::Value::Null,
        blobs: Vec::new(),
        campaign: None,
    }
}

async fn kicked(rt: &Runtime) -> bool {
    tokio::time::timeout(Duration::from_millis(50), rt.inbox_kick.notified())
        .await
        .is_ok()
}

#[tokio::test]
async fn an_accepted_wow_upload_an_unlink_and_a_401_wake_the_inbox_task() {
    let rt = Runtime::new(super::temp_dir("inbox-kick").join("sent.json"));
    let accepted = crate::runtime::effect(&crate::upload::UploadOutcome::Accepted);
    rt.finish(&pending("bg3-save"), &accepted);
    assert!(!kicked(&rt).await, "another collector's upload");
    rt.finish(&pending("wow-ledgerlink"), &accepted);
    assert!(kicked(&rt).await, "accepted wow-ledgerlink upload (U8)");
    rt.unlinked();
    assert!(kicked(&rt).await, "unlink");
    rt.config_unauthorized();
    assert!(kicked(&rt).await, "401");
}
