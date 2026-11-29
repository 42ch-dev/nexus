//! Source guard: `kb_key_blocks` write statements live only in `crates/nexus-local-db/src/kb_store.rs`.
//!
//! Classification mirrors `.mstar/sdd/v233-knowledge-ir-p1/inventory.md` §3: `tests/` and
//! `migrations/` are fixtures by path, a file's last exact `#[cfg(test)]` line cuts its test module,
//! and a module declared behind a `#[cfg(test…)]` attribute in its parent `mod.rs` is test-only.

use std::path::{Path, PathBuf};

const SCAN_ROOTS: [&str; 2] = ["crates", "apps"];
const WRITER_HOME: &str = "crates/nexus-local-db/src/kb_store.rs";
/// inventory.md §5 F3: shared disposable-home seeding module. Every caller is a `#[cfg(test)]` module,
/// a `#[tokio::test]` body, or the `native-wire-fixture-seed` bin that only Node proof scripts spawn.
const TEST_SUPPORT_FILES: [&str; 1] = ["crates/nexus-core-node/src/wire_fixture.rs"];

fn rust_sources(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("readable workspace directory") {
        let path = entry.expect("readable directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_sources(&path, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// The file text before its last line that is exactly `#[cfg(test)]`, i.e. without the test module.
fn production_prefix(text: &str) -> &str {
    let mut cut = text.len();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "#[cfg(test)]" {
            cut = offset;
        }
        offset += line.len();
    }
    &text[..cut]
}

/// True when the sibling `mod.rs` declares this module behind a `#[cfg(test…)]` attribute.
fn declared_behind_cfg_test(path: &Path) -> bool {
    let (Some(stem), Some(dir)) = (path.file_stem().and_then(|s| s.to_str()), path.parent()) else {
        return false;
    };
    let Ok(parent) = std::fs::read_to_string(dir.join("mod.rs")) else {
        return false;
    };
    let lines: Vec<&str> = parent.lines().collect();
    let declaration = format!("mod {stem};");
    (1..lines.len()).any(|index| {
        lines[index].trim() == declaration && {
            let attribute = lines[index - 1].trim();
            attribute.starts_with("#[cfg(test") || attribute.starts_with("#[cfg(all(test")
        }
    })
}

/// `(token, line)` pairs over every identifier run. Non-identifier characters — spaces, tabs,
/// line breaks, quotes, comment markers — only separate tokens, and a string `\n`/`\t`/`\r`
/// escape counts as its whitespace character, so a statement split across lines still meets its
/// neighbours.
fn tokens_with_lines(text: &str) -> Vec<(&str, usize)> {
    let mut tokens = Vec::new();
    let mut line = 1;
    let mut start: Option<(usize, usize)> = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            if ch == '\n' {
                line += 1;
            }
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            start.get_or_insert((index, line));
        } else {
            if let Some((from, token_line)) = start.take() {
                tokens.push((&text[from..index], token_line));
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '\n' {
                line += 1;
            }
        }
    }
    if let Some((from, token_line)) = start {
        tokens.push((&text[from..], token_line));
    }
    tokens
}

/// Lines holding a `kb_key_blocks` write, matched case-insensitively and across line breaks
/// (SQL keywords and unquoted identifiers are case-insensitive). Token equality is still the
/// delimiter guard: `kb_key_blocks_new` and `my_kb_key_blocks` do not match.
fn kb_key_blocks_write_lines(text: &str) -> Vec<usize> {
    let tokens = tokens_with_lines(text);
    let is = |token: &str, keyword: &str| token.eq_ignore_ascii_case(keyword);
    let mut lines = Vec::new();
    for pair in tokens.windows(2) {
        if is(pair[0].0, "update") && is(pair[1].0, "kb_key_blocks") {
            lines.push(pair[0].1);
        }
    }
    for triple in tokens.windows(3) {
        if is(triple[0].0, "insert") && is(triple[1].0, "into") && is(triple[2].0, "kb_key_blocks")
            || is(triple[0].0, "delete")
                && is(triple[1].0, "from")
                && is(triple[2].0, "kb_key_blocks")
        {
            lines.push(triple[0].1);
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn offenders_in(workspace: &Path) -> Vec<String> {
    let mut sources = Vec::new();
    for root in SCAN_ROOTS {
        rust_sources(&workspace.join(root), &mut sources);
    }

    let mut offenders = Vec::new();
    for path in sources {
        let relative = path
            .strip_prefix(workspace)
            .expect("every scanned file sits below the workspace root")
            .to_string_lossy()
            .replace('\\', "/");
        if relative == WRITER_HOME
            || TEST_SUPPORT_FILES.contains(&relative.as_str())
            || relative
                .split('/')
                .any(|component| component == "tests" || component == "migrations")
            || declared_behind_cfg_test(&path)
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("readable source file");
        for line in kb_key_blocks_write_lines(production_prefix(&text)) {
            offenders.push(format!("{relative}:{line}"));
        }
    }
    offenders
}

#[test]
fn kb_key_blocks_writes_live_only_in_the_store() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the workspace root")
        .to_path_buf();

    let offenders = offenders_in(&workspace);
    assert!(
        offenders.is_empty(),
        "production `kb_key_blocks` writes outside `{WRITER_HOME}`: {offenders:?} — \
         converge the writer onto a `kb_store.rs` primitive (inventory.md §3 rule 8)"
    );
}

/// I-000371: the old per-line, case-sensitive scan let a lowercase or line-wrapped write through.
/// The fixture workspace is throwaway; no file under `crates/`/`apps/` changes.
#[test]
fn lowercase_and_wrapped_writes_are_offenders() {
    let dir = tempfile::tempdir().expect("temp workspace");
    let workspace = dir.path();
    std::fs::create_dir_all(workspace.join("apps")).expect("apps root");
    let src = workspace.join("crates/probe/src");
    std::fs::create_dir_all(&src).expect("probe sources");
    std::fs::write(
        src.join("lowercase.rs"),
        "fn lower() {\n    let sql = \"update kb_key_blocks set body_json = ?\";\n}\n",
    )
    .expect("lowercase fixture");
    std::fs::write(
        src.join("wrapped.rs"),
        "fn wrapped() {\n    let sql = r\"INSERT INTO\nkb_key_blocks (key_block_id) VALUES (?)\";\n}\n",
    )
    .expect("wrapped fixture");
    std::fs::write(
        src.join("escaped.rs"),
        "fn escaped() {\n    let sql = \"INSERT INTO\\nkb_key_blocks (key_block_id) VALUES (?)\";\n}\n",
    )
    .expect("escaped fixture");
    std::fs::write(
        src.join("boundaries.rs"),
        "fn boundaries() {\n    let a = \"UPDATE kb_key_blocks_new\";\n    let b = \"DELETE FROM my_kb_key_blocks\";\n}\n",
    )
    .expect("boundary fixture");

    let mut offenders = offenders_in(workspace);
    offenders.sort();
    assert_eq!(
        offenders,
        vec![
            "crates/probe/src/escaped.rs:2".to_string(),
            "crates/probe/src/lowercase.rs:2".to_string(),
            "crates/probe/src/wrapped.rs:2".to_string(),
        ],
        "lowercase and line-wrapped writes must be offenders; delimited names must not"
    );
}
