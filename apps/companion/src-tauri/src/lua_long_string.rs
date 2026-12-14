//! The one-line Lua data files the Companion writes into LedgerLink's folder
//! (`DevQueue.lua`, `Inbox.lua`): `<GLOBAL> = [=*[<JSON>]=*]\n`. The addon
//! takes the global as a string and decodes it with a JSON reader; the file is
//! data, never code.

/// The smallest long-bracket level, at least 1, whose closing `]=…=]` the
/// text never holds, so the JSON cannot end the Lua string early. Level 0 is
/// never used: WoW's Lua 5.1 (`LUA_COMPAT_LSTR`) refuses a `[[` nested inside
/// a `[[ … ]]` string, so a text holding `[[` would break the file.
pub fn bracket_level(text: &str) -> usize {
    (1..)
        .find(|n| !text.contains(&format!("]{}]", "=".repeat(*n))))
        .unwrap_or(1)
}

/// The whole file: `global = [=…=[json]=…=]` and one `\n`. JSON never starts
/// with a newline, so Lua's skip-first-newline rule never eats a byte of it.
pub fn render(global: &str, json: &str) -> String {
    let eq = "=".repeat(bracket_level(json));
    format!("{global} = [{eq}[{json}]{eq}]\n")
}

/// The text between the long brackets of a rendered file (tests and
/// diagnostics); `None` when `text` is not one `global` long string.
pub fn extract<'a>(global: &str, text: &'a str) -> Option<&'a str> {
    let rest = text.strip_prefix(global)?.strip_prefix(" = [")?;
    let n = rest.bytes().take_while(|b| *b == b'=').count();
    let eq = "=".repeat(n);
    let inner = rest[n..].strip_prefix('[')?;
    let inner = inner.trim_end_matches('\n');
    inner.strip_suffix(&format!("]{eq}]"))
}
