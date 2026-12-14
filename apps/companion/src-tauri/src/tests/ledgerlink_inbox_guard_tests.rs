//! The write guard's closed two-file allowlist (ROK-2460 §3a): `Inbox.lua`
//! joins `DevQueue.lua`, and nothing else in LedgerLink's folder (or
//! anywhere) becomes writable.

use crate::dev_bridge::write_guard::{
    assert_allowed, data_file_path, guarded_write, LedgerLinkDataFile, WriteGuardError,
};
use std::path::{Path, PathBuf};

const FLAVOR: &str = "_classic_era_";

fn ll(wow: &Path) -> PathBuf {
    wow.join(FLAVOR)
        .join("Interface")
        .join("AddOns")
        .join("LedgerLink")
}

#[test]
fn the_allowlist_is_exactly_dev_queue_and_inbox() {
    let names: Vec<_> = LedgerLinkDataFile::ALL
        .iter()
        .map(|f| f.file_name())
        .collect();
    assert_eq!(names, ["DevQueue.lua", "Inbox.lua"]);
    assert_eq!(
        LedgerLinkDataFile::from_file_name("Inbox.lua"),
        Some(LedgerLinkDataFile::Inbox)
    );
    assert_eq!(LedgerLinkDataFile::from_file_name("inbox.lua"), None);
}

#[test]
fn inbox_lua_is_written_into_an_installed_ledgerlink_folder() {
    let wow = super::temp_dir("inbox-guard-ok");
    std::fs::create_dir_all(ll(&wow)).expect("install LedgerLink");
    let target = data_file_path(&wow, FLAVOR, LedgerLinkDataFile::Inbox).expect("flavor ok");
    assert_eq!(target, ll(&wow).join("Inbox.lua"));
    assert_allowed(&wow, &target).expect("allowed");
    guarded_write(&wow, &target, b"RaidLedgerInbox = [=[{}]=]\n").expect("write");
    assert_eq!(
        std::fs::read(&target).expect("read"),
        b"RaidLedgerInbox = [=[{}]=]\n"
    );
    assert!(!crate::config::tmp_path(&target).exists(), "temp file left");
    let _ = std::fs::remove_dir_all(wow);
}

#[test]
fn every_other_name_or_path_is_refused_and_nothing_is_written() {
    let wow = super::temp_dir("inbox-guard-refused");
    std::fs::create_dir_all(ll(&wow)).expect("install LedgerLink");
    let mut refused = vec![
        ll(&wow).join("Inbox.lua.tmp"),
        ll(&wow).join("Core.lua"),
        ll(&wow).join("LedgerLink.toc"),
        ll(&wow).join("Inbox"),
        ll(&wow).join("sub").join("Inbox.lua"),
        ll(&wow).join("..").join("LedgerLink").join("Inbox.lua"),
        wow.join(FLAVOR)
            .join("Interface/AddOns/OtherAddon/Inbox.lua"),
        wow.join("Data/Interface/AddOns/LedgerLink/Inbox.lua"),
    ];
    if cfg!(unix) {
        refused.push(ll(&wow).join("inbox.lua"));
    }
    for target in refused {
        let shown = target.display().to_string();
        assert!(
            matches!(
                assert_allowed(&wow, &target),
                Err(WriteGuardError::Outside(_))
            ),
            "{shown}"
        );
        assert!(guarded_write(&wow, &target, b"x").is_err(), "{shown}");
        assert!(!target.exists(), "{shown} was written");
    }
    let _ = std::fs::remove_dir_all(wow);
}

#[test]
fn a_missing_ledgerlink_folder_is_not_installed_and_nothing_is_created() {
    let wow = super::temp_dir("inbox-guard-missing");
    let addons = wow.join(FLAVOR).join("Interface").join("AddOns");
    std::fs::create_dir_all(&addons).expect("mkdir AddOns");
    let target = data_file_path(&wow, FLAVOR, LedgerLinkDataFile::Inbox).expect("flavor ok");
    let got = guarded_write(&wow, &target, b"Q");
    assert!(
        matches!(got, Err(WriteGuardError::NotInstalled(_))),
        "{got:?}"
    );
    assert!(!addons.join("LedgerLink").exists(), "LedgerLink created");
    let _ = std::fs::remove_dir_all(wow);
}

#[cfg(unix)]
#[test]
fn a_symlinked_ledgerlink_folder_is_refused_for_the_inbox() {
    let wow = super::temp_dir("inbox-guard-link");
    let outside = super::temp_dir("inbox-guard-link-outside");
    let addons = wow.join(FLAVOR).join("Interface").join("AddOns");
    std::fs::create_dir_all(&addons).expect("mkdir AddOns");
    std::os::unix::fs::symlink(&outside, addons.join("LedgerLink")).expect("link");
    let target = data_file_path(&wow, FLAVOR, LedgerLinkDataFile::Inbox).expect("flavor ok");
    let got = guarded_write(&wow, &target, b"Q");
    assert!(matches!(got, Err(WriteGuardError::Outside(_))), "{got:?}");
    assert!(
        !outside.join("Inbox.lua").exists(),
        "written through the link"
    );
    let _ = std::fs::remove_dir_all(wow);
    let _ = std::fs::remove_dir_all(outside);
}

/// macOS's default volume ignores case: an install spelled `Interface/Addons`
/// is the same folder as the `AddOns` the guard builds, and must be written.
#[cfg(target_os = "macos")]
#[test]
fn a_differently_cased_addons_folder_on_macos_is_written() {
    let wow = super::temp_dir("inbox-guard-case");
    let on_disk = wow
        .join(FLAVOR)
        .join("Interface")
        .join("Addons")
        .join("LedgerLink");
    std::fs::create_dir_all(&on_disk).expect("install LedgerLink as Addons");
    let target = data_file_path(&wow, FLAVOR, LedgerLinkDataFile::Inbox).expect("flavor ok");
    if !target.parent().is_some_and(Path::exists) {
        return; // a case-sensitive volume: the folder is genuinely missing
    }
    guarded_write(&wow, &target, b"RaidLedgerInbox = [=[{}]=]\n").expect("write");
    assert_eq!(
        std::fs::read(on_disk.join("Inbox.lua")).expect("read"),
        b"RaidLedgerInbox = [=[{}]=]\n"
    );
}
