//! Source guard: `kb_key_blocks` write statements live only in `crates/nexus-local-db/src/kb_store.rs`.
//!
//! Classification mirrors `.mstar/sdd/v233-knowledge-ir-p1/inventory.md` §3: `tests/` and
//! `migrations/` are fixtures by path, a file's last exact `#[cfg(test)]` line cuts its test module,
//! and a module declared behind a `#[cfg(test…)]` attribute in its parent `mod.rs` is test-only.
//! Matching is case-insensitive and ignores line breaks; comments are blanked first, while string
//! contents stay scanned because a write's SQL text lives in a string.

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

/// End byte of a raw string opening at `start` (`r"…"`, `r#"…"#`, `br#"…"#`), if any.
fn raw_string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = start;
    if bytes.get(index) == Some(&b'b') {
        index += 1;
    }
    if bytes.get(index) != Some(&b'r') {
        return None;
    }
    index += 1;
    let mut hashes = 0;
    while bytes.get(index) == Some(&b'#') {
        hashes += 1;
        index += 1;
    }
    if bytes.get(index) != Some(&b'"') {
        return None;
    }
    index += 1;
    let closing = format!("\"{}", "#".repeat(hashes));
    text.get(index..)?
        .find(&closing)
        .map(|offset| index + offset + closing.len())
}

/// Blank out Rust comments so prose that mentions SQL is not read as a write. Line comments,
/// nested block comments and raw strings are skipped as units; ordinary strings are copied
/// verbatim because a write's SQL text lives in a string. Newlines are preserved, so line numbers
/// still match the source.
fn without_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = raw_string_end(text, index) {
            out.extend_from_slice(&bytes[index..end]);
            index = end;
            continue;
        }
        match bytes[index] {
            b'"' => {
                out.push(b'"');
                index += 1;
                while index < bytes.len() {
                    let byte = bytes[index];
                    out.push(byte);
                    index += 1;
                    if byte == b'\\' {
                        if let Some(&escaped) = bytes.get(index) {
                            out.push(escaped);
                            index += 1;
                        }
                    } else if byte == b'"' {
                        break;
                    }
                }
            }
            b'\'' => {
                // A char literal is one unit, so `'"'` must not open a string. A lifetime (`'a`)
                // is not a literal: copy the quote and keep scanning.
                if bytes.get(index + 1) == Some(&b'\\') {
                    let end = (index + 4).min(bytes.len());
                    out.extend_from_slice(&bytes[index..end]);
                    index = end;
                } else if bytes.get(index + 2) == Some(&b'\'')
                    && bytes.get(index + 1) != Some(&b'\'')
                {
                    out.extend_from_slice(&bytes[index..index + 3]);
                    index += 3;
                } else {
                    out.push(b'\'');
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while let Some(&byte) = bytes.get(index) {
                    out.push(if byte == b'\n' { b'\n' } else { b' ' });
                    index += 1;
                    if byte == b'\n' {
                        break;
                    }
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let mut depth = 0;
                while index < bytes.len() {
                    if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
                        depth += 1;
                        out.extend_from_slice(b"  ");
                        index += 2;
                    } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                        depth -= 1;
                        out.extend_from_slice(b"  ");
                        index += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        out.push(if bytes[index] == b'\n' { b'\n' } else { b' ' });
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).expect("comment masking preserves UTF-8")
}

/// `(token, line)` pairs over every identifier run. Non-identifier characters separate tokens, and
/// a string `\n`/`\t`/`\r` escape counts as whitespace, so a statement split across lines still
/// meets its neighbours. Comments are already blanked by `without_comments`.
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

const fn is_keyword(token: &str, keyword: &str) -> bool {
    token.eq_ignore_ascii_case(keyword)
}

/// True when a write starts at `at`: `UPDATE kb_key_blocks`, `INSERT [OR <action>] INTO
/// kb_key_blocks`, `REPLACE INTO kb_key_blocks` or `DELETE FROM kb_key_blocks`, case-insensitively
/// and across line breaks. Token equality is the delimiter guard: `kb_key_blocks_new` and
/// `my_kb_key_blocks` do not match.
fn starts_kb_key_blocks_write(tokens: &[(&str, usize)], at: usize) -> bool {
    let at_keyword = |offset: usize, keyword: &str| {
        tokens
            .get(at + offset)
            .is_some_and(|(token, _)| is_keyword(token, keyword))
    };
    let at_table = |offset: usize| at_keyword(offset, "kb_key_blocks");
    if at_keyword(0, "update") {
        return at_table(1);
    }
    if at_keyword(0, "delete") {
        return at_keyword(1, "from") && at_table(2);
    }
    if at_keyword(0, "replace") {
        return at_keyword(1, "into") && at_table(2);
    }
    if at_keyword(0, "insert") {
        if at_keyword(1, "into") {
            return at_table(2);
        }
        if at_keyword(1, "or") {
            let conflict = ["replace", "ignore", "abort", "fail", "rollback"]
                .iter()
                .any(|action| at_keyword(2, action));
            return conflict && at_keyword(3, "into") && at_table(4);
        }
    }
    false
}

/// Lines whose tokens hold a `kb_key_blocks` write, one entry per line.
fn kb_key_blocks_write_lines(text: &str) -> Vec<usize> {
    let tokens = tokens_with_lines(text);
    let mut lines: Vec<usize> = (0..tokens.len())
        .filter(|&at| starts_kb_key_blocks_write(&tokens, at))
        .map(|at| tokens[at].1)
        .collect();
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
        let source = without_comments(production_prefix(&text));
        for line in kb_key_blocks_write_lines(&source) {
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

/// I-000371: the pre-change matcher compared one line at a time against uppercase tokens
/// (`["UPDATE", "kb_key_blocks"]`, …), so a lowercase keyword, a line-wrapped statement or an
/// `OR REPLACE` insert passed it. The fixture workspace is throwaway; no file under
/// `crates/`/`apps/` changes.
#[test]
fn case_wrapped_and_conflict_writes_are_offenders() {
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
    std::fs::write(
        src.join("conflict.rs"),
        "fn conflict() {\n    let a = \"insert or replace into kb_key_blocks (key_block_id) values (?)\";\n    let b = \"REPLACE INTO kb_key_blocks (key_block_id) values (?)\";\n}\n",
    )
    .expect("conflict-clause fixture");
    std::fs::write(
        src.join("comments.rs"),
        "fn comments() {\n    let quote = '\"';\n    // insert into kb_key_blocks is prose, not a write\n    // update\n    // kb_key_blocks\n    /* delete from\n       kb_key_blocks */\n}\n",
    )
    .expect("comment fixture");

    let mut offenders = offenders_in(workspace);
    offenders.sort();
    assert_eq!(
        offenders,
        vec![
            "crates/probe/src/conflict.rs:2".to_string(),
            "crates/probe/src/conflict.rs:3".to_string(),
            "crates/probe/src/escaped.rs:2".to_string(),
            "crates/probe/src/lowercase.rs:2".to_string(),
            "crates/probe/src/wrapped.rs:2".to_string(),
        ],
        "lowercase, wrapped and conflict-clause writes must be offenders; delimited names and \
         comment prose must not"
    );
}
