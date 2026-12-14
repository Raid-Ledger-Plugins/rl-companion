//! DevQueue.lua rendering (contract "Queue file (data, never code)"): the
//! single assignment `RaidLedgerProbeQueue = [=*[<JSON>]=*]`, the JSON being
//! `$defs/probe-queue`. LedgerLink parses the string with a JSON reader.

use crate::lua_long_string;
use serde_json::{json, Value};

pub const QUEUE_GLOBAL: &str = "RaidLedgerProbeQueue";
pub const QUEUE_VERSION: u64 = 1;
/// Most pending probes one flavor's queue holds (`$defs/probe-queue`).
pub const QUEUE_MAX: usize = 50;

/// The queue JSON, compact: `{"queueVersion":1,"probes":[…]}`.
pub fn queue_json(entries: &[Value]) -> String {
    json!({ "queueVersion": QUEUE_VERSION, "probes": entries }).to_string()
}

/// The smallest long-bracket level >= 1 the text never closes
/// ([`crate::lua_long_string::bracket_level`]).
pub fn bracket_level(text: &str) -> usize {
    lua_long_string::bracket_level(text)
}

/// The whole DevQueue.lua file.
pub fn render(entries: &[Value]) -> String {
    lua_long_string::render(QUEUE_GLOBAL, &queue_json(entries))
}

/// The JSON text between the long brackets of a rendered file (tests and
/// diagnostics); `None` when `text` is not one `RaidLedgerProbeQueue` string.
pub fn extract(text: &str) -> Option<&str> {
    lua_long_string::extract(QUEUE_GLOBAL, text)
}
