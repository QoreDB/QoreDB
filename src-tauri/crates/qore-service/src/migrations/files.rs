// SPDX-License-Identifier: Apache-2.0

//! Migration files stored in `.qoredb/migrations/`.
//!
//! Each migration is a single portable `.sql` file (`<version>_<slug>.sql`)
//! holding `-- migrate:up` / `-- migrate:down` sections, diffable in Git and
//! readable by ecosystem tools. Applied state lives in the target database,
//! not here.

use std::fs;
use std::path::Path;

use qore_core::EngineError;
use serde::{Deserialize, Serialize};

use super::runner::MigrationDirection;

#[derive(Debug, Serialize, Deserialize)]
pub struct MigrationSummary {
    pub version: String,
    pub name: String,
    pub filename: String,
}

/// Validates that a filename is a safe migration file name.
/// Rejects path traversal and enforces the `<stem>.sql` shape.
pub fn validate_migration_filename(filename: &str) -> Result<(), String> {
    if filename.is_empty() {
        return Err(EngineError::internal("Migration filename cannot be empty").to_string());
    }
    if filename.contains("..")
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(
            EngineError::internal("Migration filename contains invalid characters").to_string(),
        );
    }
    let stem = filename.strip_suffix(".sql").ok_or_else(|| {
        EngineError::internal("Migration filename must end with .sql").to_string()
    })?;
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return Err(EngineError::internal(
            "Migration name must only contain alphanumeric characters, underscores, or hyphens",
        )
        .to_string());
    }
    Ok(())
}

/// Upper bound on the version prefix: enough for a `YYYYMMDDHHMMSS` stamp.
const MAX_VERSION_DIGITS: usize = 14;

/// Validates a filename for creation.
pub fn validate_new_migration_filename(filename: &str) -> Result<(), String> {
    validate_migration_filename(filename)?;
    parse_version(filename)?;
    let stem = filename.strip_suffix(".sql").unwrap_or(filename);
    let slug = stem.split_once('_').map(|(_, rest)| rest).unwrap_or("");
    if slug.is_empty() {
        return Err(EngineError::internal(
            "Migration name must be `<version>_<name>.sql`, e.g. 0001_create_users.sql",
        )
        .to_string());
    }
    Ok(())
}

/// Parses the numeric version prefix. This is the history table's primary key,
/// so it must exist and parse.
pub fn parse_version(filename: &str) -> Result<u64, String> {
    let stem = filename.strip_suffix(".sql").unwrap_or(filename);
    let digits = stem.split('_').next().unwrap_or("");
    let invalid = || {
        EngineError::internal(format!(
            "Migration `{filename}` must start with a numeric version, e.g. 0001_create_users.sql"
        ))
        .to_string()
    };
    if digits.is_empty()
        || digits.len() > MAX_VERSION_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    digits.parse::<u64>().map_err(|_| invalid())
}

/// A problem found across a set of migration filenames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationLintIssue {
    /// Two files claim one version — they would share a single history row,
    /// so neither one's state can be tracked.
    DuplicateVersion {
        version: u64,
        files: Vec<String>,
    },
    MalformedVersion {
        file: String,
        reason: String,
    },
    /// Informational: a merged branch can legitimately land out of order.
    NonMonotonic {
        file: String,
        previous: String,
    },
}

impl MigrationLintIssue {
    pub fn affects_duplicate(&self, filename: &str) -> bool {
        matches!(self, Self::DuplicateVersion { files, .. } if files.iter().any(|f| f == filename))
    }

    pub fn affects_malformed(&self, filename: &str) -> bool {
        matches!(self, Self::MalformedVersion { file, .. } if file == filename)
    }
}

/// Lints a set of migration filenames. Pure.
pub fn lint_migrations(filenames: &[String]) -> Vec<MigrationLintIssue> {
    let mut issues = Vec::new();
    let mut by_version: std::collections::BTreeMap<u64, Vec<String>> = Default::default();

    for filename in filenames {
        match parse_version(filename) {
            Ok(v) => by_version.entry(v).or_default().push(filename.clone()),
            Err(reason) => issues.push(MigrationLintIssue::MalformedVersion {
                file: filename.clone(),
                reason,
            }),
        }
    }

    for (version, files) in &by_version {
        if files.len() > 1 {
            issues.push(MigrationLintIssue::DuplicateVersion {
                version: *version,
                files: files.clone(),
            });
        }
    }

    // Sorting is lexicographic on disk, so `10_x` precedes `9_x`. Report when the
    // on-disk order disagrees with the numeric one.
    let mut previous: Option<(u64, &String)> = None;
    for filename in filenames {
        let Ok(v) = parse_version(filename) else {
            continue;
        };
        if let Some((pv, pf)) = previous {
            if v < pv {
                issues.push(MigrationLintIssue::NonMonotonic {
                    file: filename.clone(),
                    previous: pf.clone(),
                });
            }
        }
        previous = Some((v, filename));
    }

    issues
}

/// Lists the `.sql` filenames of a workspace's migrations directory, sorted.
pub fn list_migration_filenames(ws_path: &Path) -> Result<Vec<String>, String> {
    let dir = ws_path.join("migrations");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = fs::read_dir(&dir)
        .map_err(|e| {
            EngineError::internal(format!("Failed to read migrations: {}", e)).to_string()
        })?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| Path::new(name).extension().and_then(|e| e.to_str()) == Some("sql"))
        .collect();
    names.sort();
    Ok(names)
}

/// Splits `<version>_<slug>.sql` into its version prefix and human name.
pub fn summarize(filename: &str) -> MigrationSummary {
    let stem = filename.strip_suffix(".sql").unwrap_or(filename);
    let (version, name) = match stem.split_once('_') {
        Some((v, rest)) => (v.to_string(), rest.to_string()),
        None => (stem.to_string(), stem.to_string()),
    };
    MigrationSummary {
        version,
        name,
        filename: filename.to_string(),
    }
}

/// Reads a migration file's raw content from a workspace `migrations/` dir.
pub fn read_migration_file(ws_path: &Path, filename: &str) -> Result<String, String> {
    validate_migration_filename(filename)?;
    let path = ws_path.join("migrations").join(filename);
    fs::read_to_string(&path)
        .map_err(|e| EngineError::internal(format!("Failed to read migration: {}", e)).to_string())
}

/// The section that a line opens: `-- migrate:up`, or `--migrate:up` as dbmate
/// also reads it.
fn opened_section(line: &str) -> Option<MigrationDirection> {
    let line = line.trim_start_matches('\u{feff}').trim();
    match line.strip_prefix("--")?.trim_start() {
        "migrate:up" => Some(MigrationDirection::Up),
        "migrate:down" => Some(MigrationDirection::Down),
        _ => None,
    }
}

/// Whether `line` holds a comment meant to open a section, here or in another
/// tool, that `opened_section` does not take for one.
fn is_almost_a_marker(line: &str) -> bool {
    let line = line.to_lowercase();
    ["migrate", "goose"].iter().any(|tool| {
        line.match_indices(tool).any(|(at, _)| {
            let before = line[..at].trim_end().chars().next_back();
            let after = line[at + tool.len()..].trim_start();
            let rest = after.strip_prefix(':');
            let is_marked = match before {
                Some('+') => true,
                Some('-' | '#' | '*') => rest.is_some(),
                _ => false,
            };
            let word = rest.unwrap_or(after).trim_start();
            let end = word.find(|c: char| !c.is_alphanumeric() && c != '_');
            is_marked && matches!(&word[..end.unwrap_or(word.len())], "up" | "down")
        })
    })
}

/// Refuses a file whose sections cannot be told apart: taken for part of the
/// `up`, a `down` would undo it at once, with its data.
pub fn check_sections(content: &str) -> Result<(), String> {
    let mut seen = Vec::new();
    for (index, line) in content.lines().enumerate() {
        match opened_section(line) {
            Some(section) if seen.contains(&section) => {
                return Err(format!(
                    "Line {}: this section is already open. A migration has one \
                     `-- migrate:up` and one `-- migrate:down`.",
                    index + 1
                ));
            }
            Some(section) => seen.push(section),
            None if is_almost_a_marker(line) => {
                return Err(format!(
                    "Line {}: `{}` does not open a section. Write `-- migrate:up` or \
                     `-- migrate:down`, alone on its line.",
                    index + 1,
                    line.trim()
                ));
            }
            None => {}
        }
    }
    Ok(())
}

/// Splits a migration file body into its `up` and `down` scripts, in whichever
/// order they come. Without any marker, the whole file is the `up`.
/// Mirrors the frontend `parseMigration` (dbmate `-- migrate:up/down` format).
pub fn split_up_down(content: &str) -> (String, String) {
    let (mut up, mut down) = (None, None);
    let mut open: Option<(MigrationDirection, usize)> = None;
    let mut close = |open: Option<(MigrationDirection, usize)>, end: usize| {
        let Some((section, start)) = open else { return };
        let script = match section {
            MigrationDirection::Up => &mut up,
            MigrationDirection::Down => &mut down,
        };
        script.get_or_insert_with(|| content[start..end].trim().to_string());
    };
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if let Some(section) = opened_section(line) {
            close(open, offset);
            open = Some((section, offset + line.len()));
        }
        offset += line.len();
    }
    if open.is_none() {
        return (content.trim().to_string(), String::new());
    }
    close(open, content.len());
    (up.unwrap_or_default(), down.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_good_and_bad_names() {
        assert!(validate_migration_filename("0001_create_users.sql").is_ok());
        assert!(validate_migration_filename("0002_add-index.sql").is_ok());
        assert!(validate_migration_filename("evil.json").is_err());
        assert!(validate_migration_filename("../escape.sql").is_err());
        assert!(validate_migration_filename("a/b.sql").is_err());
        assert!(validate_migration_filename(".sql").is_err());
        assert!(validate_migration_filename("").is_err());
    }

    #[test]
    fn summarizes_filename() {
        let s = summarize("0001_create_users.sql");
        assert_eq!(s.version, "0001");
        assert_eq!(s.name, "create_users");
        assert_eq!(s.filename, "0001_create_users.sql");
    }

    #[test]
    fn splits_up_and_down() {
        let content = "-- migrate:up\nCREATE TABLE t (id int);\n\n-- migrate:down\nDROP TABLE t;\n";
        let (up, down) = split_up_down(content);
        assert_eq!(up, "CREATE TABLE t (id int);");
        assert_eq!(down, "DROP TABLE t;");

        let (up_only, down_empty) = split_up_down("SELECT 1;");
        assert_eq!(up_only, "SELECT 1;");
        assert!(down_empty.is_empty());
    }

    #[test]
    fn sections_are_found_as_dbmate_writes_them() {
        for content in [
            "--migrate:up\r\nA;\r\n--migrate:down\r\nB;\r\n",
            "\u{feff}-- header\n  --  migrate:up  \nA;\n-- migrate:down\nB;",
            "-- migrate:down\nB;\n-- migrate:up\nA;",
        ] {
            assert_eq!(check_sections(content), Ok(()));
            assert_eq!(split_up_down(content), ("A;".into(), "B;".into()));
        }
    }

    #[test]
    fn a_section_that_cannot_be_read_is_refused() {
        for marker in [
            "-- Migrate:Down",
            "-- migrate: down",
            "-- migrate:down transaction:false",
            "SELECT 1; -- migrate:down",
            "# migrate:down",
            "/* migrate:down */",
            "-- +goose Down",
            "-- +migrate Down",
            "-- migrate:up",
        ] {
            let content = format!("-- migrate:up\nA;\n{marker}\nB;");
            assert!(
                check_sections(&content).unwrap_err().starts_with("Line 3"),
                "{marker}"
            );
        }
        for comment in [
            "-- migrate up the users first",
            "-- how to migrate: upgrade, then test",
            "SELECT 'migrate:down'",
        ] {
            assert_eq!(check_sections(comment), Ok(()), "{comment}");
        }
    }

    fn files(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_padded_and_timestamp_versions() {
        assert_eq!(parse_version("0001_create_users.sql").unwrap(), 1);
        assert_eq!(
            parse_version("20260716120000_x.sql").unwrap(),
            20260716120000
        );
    }

    #[test]
    fn rejects_missing_or_non_numeric_version() {
        assert!(parse_version("create_users.sql").is_err());
        assert!(parse_version("v1_x.sql").is_err());
        assert!(parse_version("_x.sql").is_err());
        // Beyond MAX_VERSION_DIGITS.
        assert!(parse_version("123456789012345_x.sql").is_err());
    }

    #[test]
    fn new_filenames_must_carry_version_and_slug() {
        assert!(validate_new_migration_filename("0001_create_users.sql").is_ok());
        assert!(validate_new_migration_filename("create_users.sql").is_err());
        assert!(validate_new_migration_filename("0001_.sql").is_err());
        assert!(validate_new_migration_filename("0001.sql").is_err());
    }

    #[test]
    fn legacy_filenames_stay_readable_and_deletable() {
        // The permissive validator still gates read/delete, so files already on
        // disk never become unreachable.
        assert!(validate_migration_filename("legacy_no_version.sql").is_ok());
        assert!(validate_new_migration_filename("legacy_no_version.sql").is_err());
    }

    #[test]
    fn lint_detects_duplicate_version_across_padding() {
        let issues = lint_migrations(&files(&["0001_a.sql", "1_b.sql"]));
        let dup = issues
            .iter()
            .find(|i| matches!(i, MigrationLintIssue::DuplicateVersion { .. }))
            .expect("duplicate reported");
        assert!(dup.affects_duplicate("0001_a.sql"));
        assert!(dup.affects_duplicate("1_b.sql"));
    }

    #[test]
    fn lint_flags_malformed_version() {
        let issues = lint_migrations(&files(&["oops.sql"]));
        assert!(issues.iter().any(|i| i.affects_malformed("oops.sql")));
    }

    #[test]
    fn lint_flags_non_monotonic_as_warning_not_error() {
        // Lexicographic order puts 10 before 9; that is reported, not refused.
        let issues = lint_migrations(&files(&["0010_b.sql", "0009_a.sql"]));
        assert!(
            issues
                .iter()
                .any(|i| matches!(i, MigrationLintIssue::NonMonotonic { .. }))
        );
        assert!(
            !issues
                .iter()
                .any(|i| matches!(i, MigrationLintIssue::DuplicateVersion { .. }))
        );
    }

    #[test]
    fn lint_clean_set_has_no_issues() {
        assert!(lint_migrations(&files(&["0001_a.sql", "0002_b.sql"])).is_empty());
    }
}
