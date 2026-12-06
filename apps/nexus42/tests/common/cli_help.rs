//! Shared parser for the `Commands:` rows of a clap `--help` page.
//!
//! A whole-page substring match lets a description word or a sibling row
//! satisfy a deleted-subcommand contract (`unset` contains `set`), so the
//! contracts read only the row names clap advertises:
//!
//! ```ignore
//! #[path = "common/cli_help.rs"]
//! mod cli_help;
//! ```
// Each integration test compiles its own copy of this module and calls only
// the helpers its contracts need, so the unused remainder must not fail a build.
#![allow(dead_code)]

/// The `Commands:` block of a clap `--help` page: everything after the
/// `Commands:` heading line and before the following `Options:` heading.
///
/// The heading is matched as a whole line, so prose that merely mentions
/// `Commands:` cannot start the block.
pub fn help_commands_section(help: &str) -> &str {
    let Some((_, rest)) = help.split_once("\nCommands:\n") else {
        return "";
    };
    rest.split_once("\nOptions:")
        .map_or(rest, |(section, _)| section)
}

/// Subcommand names the `Commands:` block advertises.
///
/// An entry line is `  <name>  <description>`; a wrapped description line is
/// indented past the name column and the description gap is two spaces, so
/// only a line whose remainder after the name is empty or starts with two
/// spaces is a row.
pub fn help_command_names(help: &str) -> Vec<String> {
    help_commands_section(help)
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("  ")?;
            if rest.starts_with(' ') {
                return None;
            }
            let name = rest.split_whitespace().next()?;
            let after = &rest[name.len()..];
            (after.is_empty() || after.starts_with("  ")).then(|| name.to_string())
        })
        .collect()
}

/// [`help_command_names`] for a contract that proves a row is absent: an empty
/// parse cannot support absence, so a page with no rows panics instead.
pub fn help_command_names_checked(help: &str) -> Vec<String> {
    let names = help_command_names(help);
    assert!(
        !names.is_empty(),
        "help page has no `Commands:` rows to check: {help}"
    );
    names
}

/// Whether `name` is one of the advertised row names (exact, not a substring).
pub fn advertises(help: &str, name: &str) -> bool {
    help_command_names(help).iter().any(|row| row == name)
}
