use anyhow::{Context, Result, ensure};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// How a file has changed relative to the git index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    New,
    Modified,
    Deleted,
}

/// A file that has changed in the working tree or index.
#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub change: FileChange,
}

// TODO(git-env-leaks-into-test-repos): every git spawn in this file inherits
// the caller's GIT_* environment.

/// Returns the SHA of HEAD.
///
/// # Panics
///
/// Panics if the repo has no commits — graf requires a valid repo with at
/// least one commit.  An empty `git init` with no commits is a setup error.
pub fn rev_parse_head(repo_dir: &Path) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_dir)
        .output()
        .context("failed to run git rev-parse HEAD")?;

    assert!(
        output.status.success(),
        "git rev-parse HEAD failed — graf requires a repo with at least one commit: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let sha = String::from_utf8(output.stdout)
        .context("git rev-parse HEAD output is not UTF-8")?
        .trim()
        .to_string();

    ensure!(!sha.is_empty(), "git rev-parse HEAD returned empty string");
    Ok(sha)
}

/// Returns files changed between two commits.
///
/// A rename is returned as two entries: a `Deleted` for the old path and a
/// `New` for the new path.
pub fn diff_between(repo_dir: &Path, from: &str, to: &str) -> Result<Vec<ChangedFile>> {
    let output = std::process::Command::new("git")
        .args(["diff", "--name-status", "-z", from, to])
        .current_dir(repo_dir)
        .output()
        .context("failed to run git diff --name-status")?;

    ensure!(
        output.status.success(),
        "git diff --name-status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    parse_name_status(&output.stdout)
}

/// Returns true if `ancestor` is an ancestor of `descendant`.
pub fn is_ancestor(repo_dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let output = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo_dir)
        .output()
        .context("failed to run git merge-base --is-ancestor")?;

    // Exit code 0 = yes (is ancestor), 1 = no (not ancestor)
    // Other exit codes = actual error
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!(
            "git merge-base --is-ancestor failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

/// Returns all files changed in the index or working tree, untracked ones
/// included, whatever their extension.
///
/// A rename is returned as two entries: a `Deleted` for the old path and a
/// `New` for the new path.
pub fn changed_files(repo_dir: &Path) -> Result<Vec<ChangedFile>> {
    let output = std::process::Command::new("git")
        .args(["status", "--porcelain", "-z"])
        .current_dir(repo_dir)
        .output()
        .context("failed to run git status")?;

    ensure!(
        output.status.success(),
        "git status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    parse_porcelain(&output.stdout)
}

/// Parse `git status --porcelain -z` (v1) output into a list of changed files.
///
/// Each entry is two status columns (index, worktree), a space, and the path,
/// unquoted and ended by NUL. A rename or copy has its old path as a further
/// NUL-ended field.
fn parse_porcelain(output: &[u8]) -> Result<Vec<ChangedFile>> {
    let mut files = Vec::new();
    let mut fields = nul_ended(output);

    while let Some(entry) = fields.next() {
        ensure!(
            entry.len() >= 4 && entry[2] == b' ',
            "unexpected git status entry: {}",
            String::from_utf8_lossy(entry)
        );
        let (index, worktree) = (entry[0], entry[1]);
        let path = to_path(&entry[3..]);

        let has = |status: u8| index == status || worktree == status;
        if has(b'R') || has(b'C') {
            let old = fields.next().context("git status: old path missing")?;
            if has(b'R') {
                files.push(ChangedFile {
                    path: to_path(old),
                    change: FileChange::Deleted,
                });
            }
            files.push(ChangedFile {
                path,
                change: FileChange::New,
            });
            continue;
        }

        let change = match (index, worktree) {
            (b'?', b'?') => FileChange::New,
            (b'A', _) => FileChange::New,
            (b'D', _) | (_, b'D') => FileChange::Deleted,
            _ => FileChange::Modified,
        };
        files.push(ChangedFile { path, change });
    }

    Ok(files)
}

/// Parse `git diff --name-status -z` output into a list of changed files.
///
/// Status and path are separate NUL-ended fields; `R<pct>` and `C<pct>` have
/// the old path, then the new one. Renames are expanded into two entries:
/// Deleted(old) + New(new).
fn parse_name_status(output: &[u8]) -> Result<Vec<ChangedFile>> {
    let mut files = Vec::new();
    let mut fields = nul_ended(output);

    while let Some(status) = fields.next() {
        let path = to_path(fields.next().context("git diff: path missing")?);
        let (path, change) = match status.first() {
            Some(b'R' | b'C') => {
                let new = to_path(fields.next().context("git diff: new path missing")?);
                if status[0] == b'R' {
                    files.push(ChangedFile {
                        path,
                        change: FileChange::Deleted,
                    });
                }
                (new, FileChange::New)
            }
            Some(b'A') => (path, FileChange::New),
            Some(b'D') => (path, FileChange::Deleted),
            _ => (path, FileChange::Modified),
        };
        files.push(ChangedFile { path, change });
    }

    Ok(files)
}

fn nul_ended(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split_inclusive(|byte| *byte == 0)
        .map(|field| field.strip_suffix(&[0]).unwrap_or(field))
}

/// Git paths are bytes and need not be UTF-8.
fn to_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_untracked() {
        let output = b"?? new_file.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("new_file.md"));
        assert_eq!(files[0].change, FileChange::New);
    }

    #[test]
    fn test_parse_added() {
        let output = b"A  staged_new.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::New);
    }

    #[test]
    fn test_parse_modified_worktree() {
        let output = b" M modified.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Modified);
    }

    #[test]
    fn test_parse_modified_staged() {
        let output = b"M  staged_modified.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Modified);
    }

    #[test]
    fn test_parse_modified_both() {
        let output = b"MM both_modified.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Modified);
    }

    #[test]
    fn test_parse_deleted_worktree() {
        let output = b" D deleted.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Deleted);
    }

    #[test]
    fn test_parse_deleted_staged() {
        let output = b"D  deleted.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Deleted);
    }

    #[test]
    fn test_parse_renamed() {
        let output = b"R  new_name.md\0old_name.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, PathBuf::from("old_name.md"));
        assert_eq!(files[0].change, FileChange::Deleted);
        assert_eq!(files[1].path, PathBuf::from("new_name.md"));
        assert_eq!(files[1].change, FileChange::New);
    }

    #[test]
    fn test_parse_mixed() {
        let output = b"?? untracked.md\0A  added.md\0 M modified.md\0D  deleted.md\0MM both.md\0R  renamed.md\0old.md\0?? notes.txt\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files.len(), 8);
        assert_eq!(files[0].change, FileChange::New); // untracked.md
        assert_eq!(files[1].change, FileChange::New); // added.md
        assert_eq!(files[2].change, FileChange::Modified); // modified.md
        assert_eq!(files[3].change, FileChange::Deleted); // deleted.md
        assert_eq!(files[4].change, FileChange::Modified); // both.md
        assert_eq!(files[5].change, FileChange::Deleted); // old.md (rename)
        assert_eq!(files[6].change, FileChange::New); // renamed.md (rename)
        assert_eq!(files[7].change, FileChange::New); // notes.txt
    }

    #[test]
    fn test_paths_are_taken_as_they_are() {
        let output = b"?? my \xc3\xa9 -> \"b\".md\0?? \xff.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files[0].path, PathBuf::from("my \u{e9} -> \"b\".md"));
        assert_eq!(files[1].path.as_os_str().as_bytes(), b"\xff.md");
    }

    #[test]
    fn test_a_copy_is_a_new_file() {
        for files in [
            parse_porcelain(b"C  copy.md\0old.md\0 M next.md\0").unwrap(),
            parse_name_status(b"C100\0old.md\0copy.md\0M\0next.md\0").unwrap(),
        ] {
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].path, PathBuf::from("copy.md"));
            assert_eq!(files[0].change, FileChange::New);
            assert_eq!(files[1].path, PathBuf::from("next.md"));
        }
    }

    #[test]
    fn test_parse_empty() {
        let files = parse_porcelain(b"").unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn test_paths_with_subdirectories() {
        let output = b"?? tech/backup/new_doc.md\0 M life/todo/task.md\0";
        let files = parse_porcelain(output).unwrap();
        assert_eq!(files[0].path, PathBuf::from("tech/backup/new_doc.md"));
        assert_eq!(files[1].path, PathBuf::from("life/todo/task.md"));
    }

    // --- parse_name_status tests ---

    #[test]
    fn test_name_status_added() {
        let output = b"A\0new_file.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("new_file.md"));
        assert_eq!(files[0].change, FileChange::New);
    }

    #[test]
    fn test_name_status_modified() {
        let output = b"M\0modified.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Modified);
    }

    #[test]
    fn test_name_status_deleted() {
        let output = b"D\0removed.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].change, FileChange::Deleted);
    }

    #[test]
    fn test_name_status_rename_expands_to_two() {
        let output = b"R100\0old_name.md\0new_name.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, PathBuf::from("old_name.md"));
        assert_eq!(files[0].change, FileChange::Deleted);
        assert_eq!(files[1].path, PathBuf::from("new_name.md"));
        assert_eq!(files[1].change, FileChange::New);
    }

    #[test]
    fn test_name_status_mixed() {
        let output = b"A\0added.md\0M\0changed.md\0D\0gone.md\0R090\0old.md\0new.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].change, FileChange::New); // added
        assert_eq!(files[1].change, FileChange::Modified); // changed
        assert_eq!(files[2].change, FileChange::Deleted); // gone
        assert_eq!(files[3].change, FileChange::Deleted); // old (rename)
        assert_eq!(files[4].change, FileChange::New); // new (rename)
    }

    #[test]
    fn test_name_status_empty() {
        let files = parse_name_status(b"").unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn test_name_status_subdirectories() {
        let output = b"M\0todo/hvac-filters.md\0A\0kb/new-topic.md\0";
        let files = parse_name_status(output).unwrap();
        assert_eq!(files[0].path, PathBuf::from("todo/hvac-filters.md"));
        assert_eq!(files[1].path, PathBuf::from("kb/new-topic.md"));
    }
}
