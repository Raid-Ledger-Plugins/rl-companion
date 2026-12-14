//! The LedgerLink inbox task (ROK-2460 §3b, §3c): poll
//! `GET /companion/v1/ledgerlink-inbox` and keep every flavor's
//! `Interface/AddOns/LedgerLink/Inbox.lua` equal to the answer.
//!
//! This is the production Companion's only write into the game's addon
//! folder, and it writes exactly one file: every write goes through
//! [`guarded_write`] with [`LedgerLinkDataFile::Inbox`], which never creates
//! the LedgerLink folder and refuses links and any other name.

use crate::config::AppConfig;
use crate::dev_bridge::health::discover_flavors;
use crate::dev_bridge::write_guard::{
    data_file_path, guarded_write, LedgerLinkDataFile, WriteGuardError,
};
use crate::ledgerlink_inbox::{
    extract, fetch, parse, render, within_cap, FetchError, Inbox, FILE_MAX_BYTES, INBOX_GLOBAL,
};
use crate::manifest::WOW_LEDGERLINK;
use crate::runtime::Runtime;
use crate::server_config::revoke_after_401;
use crate::state::Shared;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Poll while the gate holds (spec Q2).
pub const POLL_EVERY: Duration = Duration::from_secs(5 * 60);

/// [`Plan::Keep`]'s reason when the token store cannot be read.
pub const TOKEN_UNREADABLE: &str = "token store unreadable";

/// [`Plan::Keep`]'s reason when the server, link, WoW folder or gate changed
/// while the request was out: its answer is dropped, and the change's own
/// kick runs a fresh poll.
pub const SUPERSEDED: &str = "the settings changed during the request";

/// What one flavor's `Inbox.lua` got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    Written,
    /// Same bytes on disk: nothing written.
    Unchanged,
    /// The rendered file exceeds the cap: the old file is kept.
    TooLarge,
    /// No LedgerLink folder for this flavor: skipped silently.
    NotInstalled,
    /// Clearing: no file, already empty, or the shipped stub (D13).
    Left,
    Failed(String),
}

/// What a poll decided to do with the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Write(Inbox),
    /// Write the empty inbox only over a file that holds a non-empty one
    /// (D13): gate false, unlinked, 401, or an empty answer.
    Clear,
    /// A blip: keep the last file.
    Keep(String),
}

/// D12: linked, the WoW LedgerLink collector switched on, and the cached
/// `/config` lists `wow-ledgerlink` as enabled.
pub fn gate(cfg: &AppConfig, linked: bool) -> bool {
    linked
        && cfg.collector_enabled(WOW_LEDGERLINK.id, WOW_LEDGERLINK.default_enabled)
        && cfg
            .last_server_config
            .as_ref()
            .and_then(|s| s.contract(WOW_LEDGERLINK.contract_id))
            .is_some_and(|c| c.enabled)
}

/// The fetch outcome's plan (a 401 also revokes the token, in [`poll_once`]).
/// An empty answer (200 with no guilds, or a 404 from an older server)
/// follows D13's clear-only rule like a 401: a linked user with nothing
/// wanted gets no write into the addon folder unless a real inbox is there.
pub fn plan(fetched: Result<Inbox, FetchError>) -> Plan {
    match fetched {
        Ok(inbox) if inbox.guilds.is_empty() => Plan::Clear,
        Ok(inbox) => Plan::Write(inbox),
        Err(FetchError::Empty | FetchError::Unauthorized) => Plan::Clear,
        Err(e @ (FetchError::Transient(_) | FetchError::Invalid(_))) => Plan::Keep(e.to_string()),
    }
}

/// `Inbox.lua`'s first `cap + 1` bytes; `None` when it cannot be read.
fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut out = Vec::new();
    file.take(FILE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// A line assigns `RaidLedgerInbox` (the shipped stub is comments only).
pub fn assigns_inbox(bytes: &[u8]) -> bool {
    String::from_utf8_lossy(bytes).lines().any(|line| {
        line.trim_start()
            .strip_prefix(INBOX_GLOBAL)
            .map(str::trim_start)
            .is_some_and(|rest| rest.starts_with('=') && !rest.starts_with("=="))
    })
}

/// Every flavor's `Inbox.lua` path under `wow_dir`.
fn inbox_paths(wow_dir: &Path) -> Vec<(String, PathBuf)> {
    discover_flavors(wow_dir)
        .into_iter()
        .filter_map(|f| {
            let p = data_file_path(wow_dir, &f, LedgerLinkDataFile::Inbox).ok()?;
            Some((f, p))
        })
        .collect()
}

fn guarded(wow_dir: &Path, path: &Path, bytes: &[u8]) -> FileAction {
    match guarded_write(wow_dir, path, bytes) {
        Ok(()) => FileAction::Written,
        Err(WriteGuardError::NotInstalled(_)) => FileAction::NotInstalled,
        Err(e) => FileAction::Failed(e.to_string()),
    }
}

/// §3c: write `inbox` into every flavor that has LedgerLink, skipping a file
/// that already holds the same bytes.
pub fn write_inbox(wow_dir: &Path, inbox: &Inbox) -> Vec<(String, FileAction)> {
    let rendered = render(inbox);
    inbox_paths(wow_dir)
        .into_iter()
        .map(|(flavor, path)| {
            let action = if !within_cap(&rendered) {
                FileAction::TooLarge
            } else if read_capped(&path).as_deref() == Some(rendered.as_bytes()) {
                FileAction::Unchanged
            } else {
                guarded(wow_dir, &path, rendered.as_bytes())
            };
            (flavor, action)
        })
        .collect()
}

/// D13: write the empty inbox only where the file exists, is not already
/// empty, and assigns `RaidLedgerInbox` (the shipped stub is left alone).
pub fn clear_inbox(wow_dir: &Path) -> Vec<(String, FileAction)> {
    let empty = render(&Inbox::empty());
    inbox_paths(wow_dir)
        .into_iter()
        .map(|(flavor, path)| {
            let action = match read_capped(&path) {
                Some(cur) if cur != empty.as_bytes() && assigns_inbox(&cur) => {
                    guarded(wow_dir, &path, empty.as_bytes())
                }
                _ => FileAction::Left,
            };
            (flavor, action)
        })
        .collect()
}

/// The guild names in the inbox on disk, sorted and deduplicated, for a
/// future status line (spec §3d, not wired yet).
pub fn current_inbox_guild_names(wow_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = inbox_paths(wow_dir)
        .into_iter()
        .filter_map(|(_, path)| read_capped(&path))
        .filter_map(|bytes| {
            let text = String::from_utf8(bytes).ok()?;
            parse(extract(&text)?.as_bytes()).ok()
        })
        .flat_map(|inbox| inbox.guilds.into_iter().map(|g| g.guild_name))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The configured WoW folder; `None` when blank.
fn wow_dir(cfg: &AppConfig) -> Option<PathBuf> {
    let dir = cfg.wow_dir.trim();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// Run the file step off the async workers (file IO only).
async fn apply(dir: PathBuf, plan: Plan) -> Vec<(String, FileAction)> {
    let job = move || match plan {
        Plan::Write(inbox) => write_inbox(&dir, &inbox),
        Plan::Clear => clear_inbox(&dir),
        Plan::Keep(_) => Vec::new(),
    };
    tokio::task::spawn_blocking(job).await.unwrap_or_default()
}

/// The WoW folder changed since the last poll: clear the previous root's
/// inbox (D13's clear-only rule, the same guarded write). A missing or
/// unreadable old folder has no flavors and is skipped silently.
async fn leave_previous_root(rt: &Runtime, root: Option<&Path>) {
    let Some(old) = rt.swap_inbox_root(root.map(Path::to_path_buf)) else {
        return;
    };
    if root == Some(old.as_path()) {
        return;
    }
    let job = move || clear_inbox(&old);
    let actions = tokio::task::spawn_blocking(job).await.unwrap_or_default();
    for (flavor, action) in actions {
        if action == FileAction::Written {
            let text =
                format!("cleared LedgerLink Inbox.lua in {flavor} of the previous WoW folder");
            rt.log_for(WOW_LEDGERLINK.id, text);
        }
    }
}

/// The request's answer still belongs to the current settings: same server,
/// same link, same WoW folder, and the gate still holds.
fn still_current(shared: &Shared, rt: &Runtime, sent: &AppConfig, link_gen: u64) -> bool {
    let now = shared.config();
    now.server_url == sent.server_url
        && now.wow_dir == sent.wow_dir
        && rt.link_gen() == link_gen
        && gate(&now, true)
}

/// One poll: check the gate, fetch, write. Returns the plan it followed and
/// each flavor's action (the caller logs).
pub async fn poll_once(shared: &Shared, rt: &Runtime) -> (Plan, Vec<(String, FileAction)>) {
    // One snapshot: the request goes to this origin with this origin's token.
    let cfg = shared.config();
    let link_gen = rt.link_gen();
    let root = wow_dir(&cfg);
    leave_previous_root(rt, root.as_deref()).await;
    let plan = match shared.token_for(&cfg.server_url) {
        // A keychain blip is not an unlink: keep the last file.
        Err(_) => Plan::Keep(TOKEN_UNREADABLE.to_owned()),
        Ok(Some(t)) if gate(&cfg, true) => {
            let fetched = fetch(&cfg.server_url, &t).await;
            // Checked before a 401's revoke, which moves the link generation.
            let current = still_current(shared, rt, &cfg, link_gen);
            if matches!(fetched, Err(FetchError::Unauthorized)) {
                revoke_after_401(shared, rt, &cfg.server_url, &t);
            }
            if current {
                plan(fetched)
            } else {
                Plan::Keep(SUPERSEDED.to_owned())
            }
        }
        Ok(_) => Plan::Clear,
    };
    let actions = match root {
        Some(dir) => apply(dir, plan.clone()).await,
        None => Vec::new(),
    };
    (plan, actions)
}

/// The log line for a poll, if it changed or wrote anything.
fn note(plan: &Plan, actions: &[(String, FileAction)]) -> Option<String> {
    let mut parts: Vec<String> = actions
        .iter()
        .filter_map(|(flavor, a)| match a {
            FileAction::Written if *plan == Plan::Clear => {
                Some(format!("cleared LedgerLink Inbox.lua in {flavor}"))
            }
            FileAction::Written => Some(format!("updated LedgerLink Inbox.lua in {flavor}")),
            FileAction::TooLarge => Some(format!(
                "LedgerLink inbox over the size cap; kept {flavor}'s file"
            )),
            FileAction::Failed(e) => Some(format!("could not write Inbox.lua in {flavor} ({e})")),
            _ => None,
        })
        .collect();
    if let Plan::Keep(why) = plan {
        parts.push(format!(
            "LedgerLink inbox not refreshed ({why}); kept the last file"
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Poll every `every` and whenever `Runtime::inbox_kick` fires; log what
/// changed. Never returns.
pub async fn serve(shared: &Shared, rt: &Runtime, every: Duration) {
    let mut last: Option<String> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = rt.inbox_kick.notified() => {}
        }
        let (plan, actions) = poll_once(shared, rt).await;
        let line = note(&plan, &actions);
        // A repeated blip is logged once, not every tick; writes always.
        let wrote = actions.iter().any(|(_, a)| *a == FileAction::Written);
        if line.is_some() && (wrote || line != last) {
            if let Some(text) = &line {
                rt.log_for(WOW_LEDGERLINK.id, text.clone());
            }
        }
        last = line;
    }
}

/// Poll after each `/config` refresh, every [`POLL_EVERY`], after an
/// accepted `wow-ledgerlink` upload, a link/unlink, a server switch, a 401,
/// a LedgerLink switch or a WoW folder change (all via
/// `Runtime::inbox_kick`). Call once from `setup`.
pub fn start(app: AppHandle, rt: Arc<Runtime>) {
    tauri::async_runtime::spawn(async move {
        let shared = app.state::<Shared>();
        serve(&shared, &rt, POLL_EVERY).await;
    });
}
