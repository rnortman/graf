//! Lists on disk: reading, checking and replacing one, in a bare file or in a
//! block of a markdown file.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, fchown};
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use crate::edit::Change;
use crate::format::{Facts, LineError};
use crate::markdown::{Block, ChooseError, Document};

/// Start of the name of the temporary file that an edit writes beside the
/// list. One that stays behind is from an interrupted edit.
pub const TEMPORARY_PREFIX: &str = ".graf-facts-";

/// Why a file could not be read or edited. The file is unchanged.
///
/// Displays as one line per problem, without the file's path. The message of an
/// I/O error is part of the display, so `source()` does not repeat it.
#[derive(Debug)]
pub enum FileError {
    /// The list or its fence is malformed. Lines are counted from the top of
    /// the file.
    Malformed(Vec<LineError>),
    /// The batch of edits is faulty. Lines are those of the batch.
    Rejected(Vec<LineError>),
    /// The block to use is missing or not determined.
    Block(String),
    Io {
        /// What was being done.
        action: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (prefix, errors) = match self {
            FileError::Malformed(errors) => ("file ", errors),
            FileError::Rejected(errors) => ("", errors),
            FileError::Block(message) => return f.write_str(message),
            FileError::Io { action, source } => return write!(f, "cannot {action}: {source}"),
        };
        for (index, error) in errors.iter().enumerate() {
            let separator = if index == 0 { "" } else { "\n" };
            write!(f, "{separator}{prefix}{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for FileError {}

impl From<ChooseError> for FileError {
    fn from(error: ChooseError) -> Self {
        match error {
            ChooseError::Unclear(message) => FileError::Block(message),
            ChooseError::Faulty(errors) => FileError::Malformed(errors),
        }
    }
}

fn cannot(action: &'static str) -> impl Fn(io::Error) -> FileError {
    move |source| FileError::Io { action, source }
}

/// Where in the file a list is. Displays as `file`, `block` or `block NAME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The list is the whole file.
    File,
    Block {
        name: Option<String>,
        /// 1-based line of the opening fence.
        line: usize,
    },
}

impl Place {
    fn block(block: &Block<'_>) -> Self {
        Place::Block {
            name: block.name().map(str::to_string),
            line: block.line(),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::File => f.write_str("file"),
            Place::Block { name: None, .. } => f.write_str("block"),
            Place::Block {
                name: Some(name), ..
            } => write!(f, "block {name}"),
        }
    }
}

/// One list as found by [`check`].
#[derive(Debug)]
pub struct Checked {
    pub place: Place,
    /// The list, or everything wrong with it.
    pub result: Result<Facts, Vec<LineError>>,
}

/// The result of an edit that was written to the file.
#[derive(Debug)]
pub struct Applied {
    pub place: Place,
    /// The list as it is now.
    pub facts: Facts,
    /// What the batch did, in batch order. An item that was both replaced and
    /// marked as used has two entries.
    pub changes: Vec<Change>,
}

/// Reads one list. `block` names the block in a markdown file, and is needed
/// only if there are several.
pub fn read(path: &Path, block: Option<&str>) -> Result<Facts, FileError> {
    let source = Source::open(path)?;
    let (_, facts) = source.container()?.choose(block)?;
    Ok(facts)
}

/// Checks the named block, or every list in the file. A malformed list is part
/// of the result, not an error.
pub fn check(path: &Path, block: Option<&str>) -> Result<Vec<Checked>, FileError> {
    let source = Source::open(path)?;
    match source.container()? {
        Container::Bare(text) => {
            refuse_block_name(block)?;
            Ok(vec![Checked {
                place: Place::File,
                result: Facts::parse(text),
            }])
        }
        Container::Markdown(document) => Ok(document
            .matching(block)
            .map_err(FileError::Block)?
            .into_iter()
            .map(|block| Checked {
                place: Place::block(block),
                result: block.facts(),
            })
            .collect()),
    }
}

/// Applies a batch of edits to one list, completely or not at all. See
/// [`Facts::apply`].
pub fn apply(
    path: &Path,
    block: Option<&str>,
    ops: &str,
    today: NaiveDate,
) -> Result<Applied, FileError> {
    let (place, facts, changes) = rewrite(path, block, |facts| {
        facts.apply(ops, today).map_err(FileError::Rejected)
    })?;
    Ok(Applied {
        place,
        facts,
        changes,
    })
}

/// Renumbers one list and returns it. See [`Facts::renumber`].
pub fn renumber(path: &Path, block: Option<&str>) -> Result<Facts, FileError> {
    let (_, facts, ()) = rewrite(path, block, |facts| Ok((facts.renumber(), ())))?;
    Ok(facts)
}

/// Replaces one list by what `edit` makes of it, holding a lock from before
/// the read until after the write.
fn rewrite<T>(
    path: &Path,
    block: Option<&str>,
    edit: impl FnOnce(&Facts) -> Result<(Facts, T), FileError>,
) -> Result<(Place, Facts, T), FileError> {
    let target = resolve(path)?;
    let dir = target
        .parent()
        .expect("a resolved path to a regular file has a parent");

    // The rename replaces the file, and with it any lock on the file itself,
    // so the lock is on the directory. Closing `lock` releases it.
    let lock = File::open(dir).map_err(cannot("open the file's directory"))?;
    lock.lock().map_err(cannot("lock the file's directory"))?;

    // The rename needs write access to the directory only, so a write-protected
    // file is refused here.
    let original = File::options()
        .read(true)
        .write(true)
        .open(&target)
        .map_err(cannot("open the file for writing"))?;

    let source = Source::read(target.clone())?;
    let container = source.container()?;
    let (chosen, old) = container.choose(block)?;
    let (new, extra) = edit(&old)?;
    let text = container.replace(chosen, &new);

    let written = Container::new(source.markdown, &text)
        .and_then(|container| container.choose(block).map(|(_, facts)| facts));
    let problem = match written {
        Ok(facts) if facts == new => None,
        Ok(_) => Some("it reads back as a different list".to_string()),
        Err(error) => Some(error.to_string()),
    };
    if let Some(problem) = problem {
        let place = chosen.map_or(Place::File, Place::block);
        panic!(
            "bug: the edited list would not read back as intended; nothing was written\n\
             {}, {place:?}: {problem}",
            target.display()
        );
    }

    replace_file(&target, &original, dir, &text)?;
    drop(lock);
    let place = chosen.map_or(Place::File, Place::block);
    Ok((place, new, extra))
}

/// Replaces `target`, which is open as `original`, atomically by a new file
/// with the same access. `dir` is its parent directory.
fn replace_file(target: &Path, original: &File, dir: &Path, text: &str) -> Result<(), FileError> {
    let mut temporary = tempfile::Builder::new()
        .prefix(TEMPORARY_PREFIX)
        .tempfile_in(dir)
        .map_err(cannot("create a temporary file beside the file"))?;
    temporary
        .write_all(text.as_bytes())
        .map_err(cannot("write a temporary file beside the file"))?;
    copy_access(original, temporary.as_file())
        .map_err(cannot("keep the file's group and permissions"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(cannot("write a temporary file beside the file"))?;
    temporary
        .persist(target)
        .map_err(|error| cannot("replace the file")(error.error))?;
    Ok(())
}

/// Gives `to` the group, access control list and mode of `from`. The owner is
/// kept too if the caller may set it; otherwise it is the caller.
fn copy_access(from: &File, to: &File) -> io::Result<()> {
    let (old, new) = (from.metadata()?, to.metadata()?);
    if old.gid() != new.gid() {
        fchown(to, None, Some(old.gid()))?;
    }
    if old.uid() != new.uid() {
        match fchown(to, Some(old.uid()), None) {
            Err(error) if error.kind() != io::ErrorKind::PermissionDenied => return Err(error),
            _ => {}
        }
    }
    // Before the mode: in a file with an access control list, the mode's group
    // bits are the list's mask, which can allow more than the group has.
    #[cfg(target_os = "linux")]
    copy_acl(from, to)?;
    to.set_permissions(old.permissions())
}

#[cfg(target_os = "linux")]
const ACL_ATTRIBUTE: &str = "system.posix_acl_access";

/// Without a list on `from`, removes one that `to` inherited from its directory.
#[cfg(target_os = "linux")]
fn copy_acl(from: &File, to: &File) -> io::Result<()> {
    use rustix::fs::{XattrFlags, fgetxattr, fremovexattr, fsetxattr};
    use rustix::io::Errno;

    // The kernel's limit for one attribute.
    let mut acl = vec![0; 65536];
    let copied = match fgetxattr(from, ACL_ATTRIBUTE, &mut acl[..]) {
        Ok(length) => fsetxattr(to, ACL_ATTRIBUTE, &acl[..length], XattrFlags::empty()),
        Err(Errno::NODATA) => match fremovexattr(to, ACL_ATTRIBUTE) {
            Err(Errno::NODATA) => Ok(()),
            result => result,
        },
        Err(Errno::OPNOTSUPP) => Ok(()),
        Err(error) => Err(error),
    };
    Ok(copied?)
}

/// The file that `path` leads to through any symlinks.
fn resolve(path: &Path) -> Result<PathBuf, FileError> {
    let target = fs::canonicalize(path).map_err(|error| {
        let error = if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                error.kind(),
                "no such file; to start a list, create an empty file, or put an empty \
                 ```facts block in a markdown file",
            )
        } else {
            error
        };
        cannot("open the file")(error)
    })?;
    let metadata = fs::metadata(&target).map_err(cannot("open the file"))?;
    if !metadata.is_file() {
        return Err(cannot("open the file")(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        )));
    }
    Ok(target)
}

struct Source {
    markdown: bool,
    bytes: Vec<u8>,
}

impl Source {
    fn open(path: &Path) -> Result<Self, FileError> {
        Source::read(resolve(path)?)
    }

    fn read(target: PathBuf) -> Result<Self, FileError> {
        Ok(Source {
            markdown: is_markdown(&target),
            bytes: fs::read(&target).map_err(cannot("read the file"))?,
        })
    }

    fn container(&self) -> Result<Container<'_>, FileError> {
        let text = std::str::from_utf8(&self.bytes).map_err(|error| {
            let valid = &self.bytes[..error.valid_up_to()];
            let line = valid.iter().filter(|byte| **byte == b'\n').count() + 1;
            FileError::Malformed(vec![LineError::at(line, "not valid UTF-8")])
        })?;
        Container::new(self.markdown, text)
    }
}

/// Decided by the extension alone; content is never used to guess.
fn is_markdown(target: &Path) -> bool {
    target.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
    })
}

/// A file's text, by what surrounds the lists in it.
enum Container<'a> {
    /// The whole text is one list.
    Bare(&'a str),
    Markdown(Document<'a>),
}

impl<'a> Container<'a> {
    fn new(markdown: bool, text: &'a str) -> Result<Self, FileError> {
        if markdown {
            return Ok(Container::Markdown(Document::new(text)));
        }
        if text.starts_with('\u{feff}') {
            return Err(FileError::Malformed(vec![LineError::at(
                1,
                "byte-order mark; save the file as UTF-8 without one",
            )]));
        }
        Ok(Container::Bare(text))
    }

    /// The list to use, with its block if it is in one.
    fn choose(&self, block: Option<&str>) -> Result<(Option<&Block<'a>>, Facts), FileError> {
        match self {
            Container::Bare(text) => {
                refuse_block_name(block)?;
                let facts = Facts::parse(text).map_err(FileError::Malformed)?;
                Ok((None, facts))
            }
            Container::Markdown(document) => {
                let (block, facts) = document.choose(block)?;
                Ok((Some(block), facts))
            }
        }
    }

    /// The text with `facts` in place of the list that was in `block`.
    fn replace(&self, block: Option<&Block<'_>>, facts: &Facts) -> String {
        match (self, block) {
            (Container::Markdown(document), Some(block)) => document.replace(block, facts),
            (Container::Bare(_), None) => facts.render(),
            _ => unreachable!("only lists in markdown files are in a block"),
        }
    }
}

fn refuse_block_name(block: Option<&str>) -> Result<(), FileError> {
    match block {
        Some(name) => Err(FileError::Block(format!(
            "block \"{name}\" was asked for, but only .md and .markdown files have blocks; \
             this file is one list"
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse_date;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::TempDir;

    const LIST: &str = "// facts v1. Next ID: 3\n1 20260101 a\n2 20260101 20260201 b\n";

    fn today() -> NaiveDate {
        parse_date("20261222").unwrap()
    }

    fn file(name: &str, content: impl AsRef<[u8]>) -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn message<T>(result: Result<T, FileError>) -> String {
        result.err().unwrap().to_string()
    }

    #[test]
    fn edits_a_bare_file() {
        let (dir, path) = file("home.facts", LIST);
        let applied = apply(&path, None, "+ c\n- 1\n", today()).unwrap();
        assert_eq!(applied.place.to_string(), "file");
        let changes: Vec<String> = applied.changes.iter().map(ToString::to_string).collect();
        assert_eq!(changes, ["+3 1 line: c", "-1 deleted: a"]);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            applied.facts.render(),
            "the file holds the returned list"
        );
        assert_eq!(read(&path, None).unwrap(), applied.facts);
        assert_eq!(names(dir.path()), ["home.facts"]);
    }

    #[test]
    fn an_empty_file_is_a_list_to_start_from() {
        let (_dir, path) = file("new", "");
        assert_eq!(read(&path, None).unwrap(), Facts::default());
        let applied = apply(&path, None, "+ first\n", today()).unwrap();
        assert_eq!(applied.changes[0].id, 1);
    }

    #[test]
    fn edits_one_block_of_a_markdown_file() {
        for name in ["a.md", "a.MD", "a.markdown"] {
            let other = "```facts other\nbroken\n```\n";
            let (_dir, path) = file(name, format!("# A\n```facts x\n{LIST}```\n{other}"));
            let applied = apply(&path, Some("x"), "+ c\n", today()).unwrap();
            assert_eq!(applied.place.to_string(), "block x");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                format!("# A\n```facts x\n{}```\n{other}", applied.facts.render())
            );
        }
        let (_dir, path) = file("a.md", "```facts\n```\n");
        let applied = apply(&path, None, "+ c\n", today()).unwrap();
        assert_eq!(applied.place.to_string(), "block");
    }

    #[test]
    fn renumbers_in_place() {
        let (_dir, path) = file(
            "a.facts",
            "// facts v1. Next ID: 9\n8 20260101 a\n4 20260101 b\n",
        );
        let facts = renumber(&path, None).unwrap();
        assert_eq!(facts.next_id(), 3);
        assert_eq!(read(&path, None).unwrap(), facts);
    }

    #[test]
    fn checks_every_block_or_the_named_one() {
        let text = format!("```facts x\n{LIST}```\n\n```facts\n# House\n```\n");
        let (_dir, path) = file("a.md", &text);
        let all = check(&path, None).unwrap();
        assert_eq!(
            all.iter().map(|checked| &checked.place).collect::<Vec<_>>(),
            [
                &Place::Block {
                    name: Some("x".to_string()),
                    line: 1
                },
                &Place::Block {
                    name: None,
                    line: 7
                },
            ]
        );
        assert_eq!(all[0].result.as_ref().unwrap().items().len(), 2);
        assert_eq!(all[1].result.as_ref().unwrap_err()[0].line, Some(8));
        assert_eq!(check(&path, Some("x")).unwrap().len(), 1);
        assert!(message(check(&path, Some("y"))).starts_with("no block named \"y\""));

        let (_dir, path) = file("a.facts", "# House\n");
        let bare = check(&path, None).unwrap();
        assert_eq!(bare[0].place, Place::File);
        assert!(bare[0].result.is_err());
    }

    #[test]
    fn a_failed_edit_leaves_the_file_alone() {
        let (dir, path) = file("a.facts", LIST);
        let before = fs::metadata(&path).unwrap();
        assert_eq!(
            message(apply(&path, None, "+ c\n! 9\nx\n", today())),
            "line 2: no item 9\n\
             line 3: not an edit: \"x\"; more lines of text start with a space"
        );
        let after = fs::metadata(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), LIST);
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_eq!(after.ino(), before.ino());
        assert_eq!(names(dir.path()), ["a.facts"]);
    }

    #[test]
    fn a_malformed_file_hides_problems_in_the_edits() {
        let (_dir, path) = file("a.md", "Title\n\n```facts\n# House\n1 20260101 a\n```\n");
        assert_eq!(
            message(apply(&path, None, "x\n", today())),
            "file line 4: not an item: \"# House\"\n\
             file line 5: no opening comment, so the next ID is unknown; add a first line \"// facts v1. Next ID: N\", with N above every ID ever used"
        );
    }

    #[test]
    fn files_that_cannot_hold_a_list_are_refused() {
        let cases: [(&str, &[u8], &str); 4] = [
            (
                "a.facts",
                b"// facts v1. Next ID: 1\n\xff\n",
                "file line 2: not valid UTF-8",
            ),
            ("a.md", b"\xff", "file line 1: not valid UTF-8"),
            (
                "a.facts",
                b"\xef\xbb\xbf// facts v1. Next ID: 1\n",
                "file line 1: byte-order mark; save the file as UTF-8 without one",
            ),
            (
                "notes.txt",
                b"hello\n",
                "file line 1: not an item: \"hello\"",
            ),
        ];
        for (name, content, expected) in cases {
            let (_dir, path) = file(name, content);
            assert_eq!(message(read(&path, None)), expected);
            assert_eq!(message(apply(&path, None, "+ a\n", today())), expected);
            assert_eq!(fs::read(&path).unwrap(), content);
        }
        let (_dir, path) = file("a.md", LIST);
        assert!(message(read(&path, None)).contains("use a .facts file"));
    }

    #[test]
    fn a_block_name_needs_a_markdown_file() {
        let (_dir, path) = file("a.facts", LIST);
        let expected = "block \"x\" was asked for, but only .md and .markdown files have blocks; this file is one list";
        assert_eq!(message(read(&path, Some("x"))), expected);
        assert_eq!(message(check(&path, Some("x"))), expected);
        assert_eq!(message(renumber(&path, Some("x"))), expected);
    }

    #[test]
    fn a_missing_file_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.facts");
        assert_eq!(
            message(apply(&path, None, "+ a\n", today())),
            "cannot open the file: no such file; to start a list, create an empty file, or put an empty ```facts block in a markdown file"
        );
        assert!(names(dir.path()).is_empty());
        assert_eq!(
            message(apply(dir.path(), None, "+ a\n", today())),
            "cannot open the file: not a regular file"
        );
    }

    #[test]
    fn permissions_are_kept() {
        for mode in [0o640, 0o664, 0o600] {
            let (_dir, path) = file("a.facts", LIST);
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            apply(&path, None, "+ c\n", today()).unwrap();
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, mode);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_access_control_list_is_kept() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};

        // Owner rw, user 65534 r, group nothing, mask r, others nothing.
        let entries: [(u16, u16, u32); 5] = [
            (0x01, 6, u32::MAX),
            (0x02, 4, 65534),
            (0x04, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ];
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, access, id) in entries {
            acl.extend(tag.to_le_bytes());
            acl.extend(access.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }

        let (_dir, path) = file("a.facts", LIST);
        setxattr(&path, ACL_ATTRIBUTE, &acl, XattrFlags::empty()).unwrap();
        apply(&path, None, "+ c\n", today()).unwrap();
        let mut kept = vec![0; 1024];
        let length = getxattr(&path, ACL_ATTRIBUTE, &mut kept[..]).unwrap();
        assert_eq!(kept[..length], acl);
    }

    /// Fails for root, who may write anywhere.
    #[test]
    fn write_protection_is_respected() {
        let (dir, path) = file("a.facts", LIST);
        let protect = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };

        protect(&path, 0o444);
        let error = message(apply(&path, None, "- 1\n", today()));
        assert!(
            error.starts_with("cannot open the file for writing: "),
            "{error}"
        );
        assert_eq!(read(&path, None).unwrap().items().len(), 2);

        protect(&path, 0o644);
        protect(dir.path(), 0o555);
        let error = message(apply(&path, None, "- 1\n", today()));
        protect(dir.path(), 0o755);
        assert!(
            error.starts_with("cannot create a temporary file beside the file: "),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), LIST);
        assert_eq!(names(dir.path()), ["a.facts"]);
    }

    #[test]
    fn a_list_that_would_not_read_back_is_not_written() {
        let (dir, path) = file("a.facts", LIST);
        let result = std::panic::catch_unwind(|| {
            rewrite(&path, None, |old| {
                let mut new = old.clone();
                new.next_id = 1;
                Ok((new, ()))
            })
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), LIST);
        assert_eq!(names(dir.path()), ["a.facts"]);
    }

    #[test]
    fn a_symlink_stays_and_its_target_is_edited() {
        // The target's extension decides how the file is read.
        let (dir, path) = file("a.facts", LIST);
        let elsewhere = tempfile::tempdir().unwrap();
        let link = elsewhere.path().join("link.md");
        symlink(&path, &link).unwrap();
        let applied = apply(&link, None, "+ c\n", today()).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(read(&path, None).unwrap(), applied.facts);
        assert_eq!(names(dir.path()), ["a.facts"]);
        assert_eq!(names(elsewhere.path()), ["link.md"]);
    }

    #[test]
    fn simultaneous_edits_lose_nothing() {
        const THREADS: usize = 8;
        const EDITS: usize = 10;
        let (dir, path) = file("a.md", "```facts\n```\n");
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let path = &path;
                scope.spawn(move || {
                    for edit in 0..EDITS {
                        apply(path, None, &format!("+ {thread}/{edit}\n"), today()).unwrap();
                    }
                });
            }
        });
        let facts = read(&path, None).unwrap();
        let mut texts: Vec<&str> = facts
            .items()
            .iter()
            .map(|item| item.text.as_str())
            .collect();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), THREADS * EDITS);
        assert_eq!(names(dir.path()), ["a.md"]);
    }
}
