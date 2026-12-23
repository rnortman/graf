use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

const LIST: &str = "\
// facts v1. Next ID: 46
12 20261201 Garage door sticks in the cold.
 - next: capacitor
31 20260814 20261115 Deck rebuild on hold
45 20261220 20270105 Dishwasher leaks
";

const TODAY: [&str; 2] = ["--today", "2026-12-22"];

/// A directory outside any repo, with an environment that has no manifest.
struct Fixture {
    dir: TempDir,
    manifest: PathBuf,
    zone: &'static str,
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn ok(self) -> String {
        assert_eq!((self.code, self.stderr.as_str()), (0, ""));
        self.stdout
    }

    fn failed(self) -> String {
        assert_eq!((self.code, self.stdout.as_str()), (1, ""));
        self.stderr
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("manifest.toml");
        Fixture {
            dir,
            manifest,
            zone: "UTC",
        }
    }

    fn with(name: &str, content: &str) -> Self {
        let fixture = Fixture::new();
        fixture.write(name, content);
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.path(name), content).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn graf(&self, args: &[&str], stdin: impl AsRef<[u8]>) -> Ran {
        self.graf_to(Stdio::piped(), args, stdin)
    }

    fn graf_to(&self, stdout: Stdio, args: &[&str], stdin: impl AsRef<[u8]>) -> Ran {
        let mut child = Command::new(env!("CARGO_BIN_EXE_graf"))
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("GRAF_MANIFEST", &self.manifest)
            .env("GRAF_CONFIG", "/nonexistent/graf-test-config.toml")
            .env("GRAF_USER_TZ", self.zone)
            .env("GRAF_NOW_OVERRIDE", "2026-12-23T01:00:00Z")
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that fails early, or reads no edits, closes the pipe.
        match child.stdin.take().unwrap().write_all(stdin.as_ref()) {
            Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => panic!("{error}"),
            _ => {}
        }
        let output = child.wait_with_output().unwrap();
        Ran {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn facts(&self, args: &[&str]) -> Ran {
        self.graf(&[&["facts"], args].concat(), "")
    }

    fn apply(&self, args: &[&str], ops: impl AsRef<[u8]>) -> Ran {
        self.graf(&[&["facts", "apply"], args].concat(), ops)
    }
}

/// Splits off the last line, which ends in a size.
fn before_size<'a>(output: &'a str, size: &str) -> &'a str {
    let start = output.trim_end().rfind('\n').map_or(0, |index| index + 1);
    let (before, last) = output.split_at(start);
    assert!(last.starts_with(size), "{last}");
    assert!(last.ends_with(" characters\n"), "{last}");
    before
}

#[test]
fn apply_edits_the_file_and_reports_each_edit() {
    let fixture = Fixture::with("a.facts", LIST);
    let ops = "+ 20270131 Wifi password is `a$b`\n= 12 Garage door fixed.\n! 45\n- 31\n";
    let output = fixture.apply(&["a.facts", TODAY[0], TODAY[1]], ops).ok();
    assert_eq!(
        before_size(&output, "file now has 3 items, "),
        "+46 expires 20270131, 1 line: Wifi password is `a$b`\n\
         =12 text now 1 line: Garage door fixed.\n\
         !45 used 20261222: Dishwasher leaks\n\
         -31 deleted: Deck rebuild on hold\n"
    );
    let (comment, items) = fixture
        .read("a.facts")
        .split_once('\n')
        .map(|(comment, items)| (comment.to_string(), items.to_string()))
        .unwrap();
    assert!(comment.contains("Next ID: 47."));
    assert_eq!(
        items,
        "12 20261201 Garage door fixed.\n\
         45 20261222 20270105 Dishwasher leaks\n\
         46 20261222 20270131 Wifi password is `a$b`\n"
    );
}

#[test]
fn apply_says_which_date_it_assumed() {
    let fixture = Fixture::with("a.facts", LIST);
    let output = fixture.apply(&["a.facts"], "! 12\n").ok();
    assert_eq!(
        before_size(&output, "file now has 3 items"),
        "!12 used 20261223: Garage door sticks in the cold....\n\
         today taken as 20261223, the date in UTC; pass --today if the user's date is different\n"
    );
    let output = fixture.apply(&["a.facts"], "= 31 20261222\n").ok();
    assert_eq!(
        before_size(&output, "file now has 3 items"),
        "=31 now expired 20261222: Deck rebuild on hold\n\
         today taken as 20261223, the date in UTC; pass --today if the user's date is different\n"
    );
    for ops in ["= 31 00000000 On hold\n", "- 12\n"] {
        let output = fixture.apply(&["a.facts"], ops).ok();
        assert!(!output.contains("today"), "no use of the date: {output}");
    }

    let mut fixture = Fixture::with("a.facts", LIST);
    fixture.zone = "America/Los_Angeles";
    let output = fixture.apply(&["a.facts"], "! 45\n").ok();
    assert_eq!(
        before_size(&output, "file now has 3 items"),
        "!45 used 20261222: Dishwasher leaks\n\
         today taken as 20261222, the date in America/Los_Angeles; pass --today if the user's date is different\n"
    );
}

#[test]
fn today_must_have_all_its_digits() {
    let fixture = Fixture::with("a.facts", LIST);
    for today in ["26-12-22", "2026-12-2", "+2026-12-22", "20261222"] {
        for command in ["apply", "list", "check"] {
            let ran = fixture.graf(&["facts", command, "a.facts", "--today", today], "! 12\n");
            assert_eq!(ran.code, 2, "{command} {today}");
            assert!(ran.stderr.contains("as YYYY-MM-DD"), "{}", ran.stderr);
        }
    }
    assert_eq!(fixture.read("a.facts"), LIST);
}

#[cfg(target_os = "linux")]
#[test]
fn an_edit_whose_report_is_lost_is_not_called_a_failed_edit() {
    let fixture = Fixture::with("a.facts", LIST);
    for (args, ops) in [
        (&["facts", "apply", "a.facts"][..], "- 12\n"),
        (&["facts", "renumber", "a.facts"], ""),
    ] {
        let before = fixture.read("a.facts");
        let full = std::fs::File::options()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let error = fixture.graf_to(full.into(), args, ops).failed();
        assert!(error.starts_with("the file was changed, so do not repeat this;"));
        assert_ne!(fixture.read("a.facts"), before);
    }
}

#[test]
fn list_and_renumber_use_the_named_block() {
    let house = format!("```facts house\n{LIST}```\n");
    let text = format!("{house}\n```facts car\n// facts v1. Next ID: 9\n8 20261201 Tires\n```\n");
    let fixture = Fixture::with("a.md", &text);
    assert_eq!(
        fixture.facts(&["list", "a.md", "--block", "car"]).ok(),
        "8 20261201 Tires\n"
    );
    let output = fixture.facts(&["renumber", "a.md", "--block", "car"]).ok();
    assert!(output.starts_with("renumbered 1 item, next ID 2;"));
    let after = fixture.read("a.md");
    assert!(after.starts_with(&house), "{after}");
    assert!(after.ends_with("\n1 20261201 Tires\n```\n"), "{after}");

    fixture.write("one.md", &house);
    for command in ["list", "renumber"] {
        let error = fixture
            .facts(&[command, "one.md", "--block", "car"])
            .failed();
        assert!(error.contains("no block named \"car\""), "{error}");
    }
    assert_eq!(fixture.read("one.md"), house);
}

#[test]
fn apply_edits_the_named_block() {
    let text = format!("# Home\n\n```facts house\n{LIST}```\n\n```facts car\n```\n");
    let fixture = Fixture::with("a.md", &text);
    let output = fixture
        .apply(&["a.md", "--block", "car", TODAY[0], TODAY[1]], "+ x\n")
        .ok();
    assert_eq!(
        before_size(&output, "block car now has 1 item, 13 "),
        "+1 1 line: x\n"
    );
    assert!(fixture.read("a.md").starts_with(&text[..text.len() - 4]));

    assert_eq!(
        fixture.apply(&["a.md"], "+ x\n").failed(),
        "error, nothing changed\n\
         several facts blocks, so the block's name is needed; names in this file: house, car\n"
    );
}

#[test]
fn a_failed_apply_changes_nothing() {
    let fixture = Fixture::with("a.facts", LIST);
    let cases: [(&[u8], &str); 3] = [
        (
            b"+ fine\n! 98\n= 99 x\n",
            "line 2: no item 98\n\
             line 3: no item 99\n",
        ),
        (b"", "no edits given\n"),
        (
            b"+ \xff\n",
            "cannot read the edits from stdin: stream did not contain valid UTF-8\n",
        ),
    ];
    for (ops, expected) in cases {
        let error = fixture
            .apply(&["a.facts", TODAY[0], TODAY[1]], ops)
            .failed();
        assert_eq!(error, format!("error, nothing changed\n{expected}"));
        assert_eq!(fixture.read("a.facts"), LIST);
    }

    fixture.write("bad.md", "Title\n\n```facts\n# House\n```\n");
    assert_eq!(
        fixture.apply(&["bad.md"], "nonsense\n").failed(),
        "error, nothing changed\nfile line 4: not an item: \"# House\"\n"
    );
    let missing = fixture.apply(&["missing.facts"], "+ x\n").failed();
    assert!(missing.starts_with("error, nothing changed\ncannot open the file: no such file;"));
    assert!(!fixture.path("missing.facts").exists());
}

#[test]
fn list_prints_items_and_filters_them() {
    let fixture = Fixture::with("a.facts", LIST);
    let (_, items) = LIST.split_once('\n').unwrap();
    assert_eq!(fixture.facts(&["list", "a.facts"]).ok(), items);

    let ids = |filters: &[&str]| -> Vec<u64> {
        let args = [&["list", "a.facts", "--json"], &TODAY[..], filters].concat();
        let items: serde_json::Value = serde_json::from_str(&fixture.facts(&args).ok()).unwrap();
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(ids(&[]), [12, 31, 45]);
    assert_eq!(ids(&["--unused-for", "20"]), [12, 31]);
    assert_eq!(ids(&["--unused-for", "21"]), [31]);
    assert_eq!(ids(&["--expired"]), [31]);
    assert_eq!(ids(&["--expires-within", "14"]), [31, 45]);
    assert_eq!(ids(&["--expires-within", "13"]), [31]);
    assert_eq!(ids(&["--unused-for", "20", "--expires-within", "14"]), [31]);
    assert_eq!(ids(&["--unused-for", "1000"]), [0; 0]);

    // One day later by the clock.
    let output = fixture
        .facts(&["list", "a.facts", "--expires-within", "13"])
        .ok();
    assert!(output.contains("\n45 "), "{output}");

    let both = ["list", "a.facts", "--expired", "--expires-within", "1"];
    assert_eq!(fixture.facts(&both).code, 2);
}

#[test]
fn list_as_json_has_iso_dates() {
    let fixture = Fixture::with("a.facts", LIST);
    let output = fixture.facts(&["list", "a.facts", "--json"]).ok();
    let items: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        items[0],
        serde_json::json!({
            "id": 12,
            "last_used": "2026-12-01",
            "expiry": null,
            "text": "Garage door sticks in the cold.\n- next: capacitor",
        })
    );
    assert_eq!(items[1]["expiry"], "2026-11-15");
}

#[test]
fn check_reports_size_target_and_expired_items() {
    let fixture = Fixture::with("a.facts", LIST);
    let check = |extra: &[&str]| fixture.facts(&[&["check", "a.facts"], extra].concat()).ok();
    let output = check(&TODAY);
    let (size, expired) = output.split_once('\n').unwrap();
    assert_eq!(expired, "31 expired 20261115: Deck rebuild on hold\n");
    let chars = LIST.split_once('\n').unwrap().1.chars().count();
    assert_eq!(size, format!("3 items, {chars} characters"));

    let with_target = |target: usize| {
        let output = check(&["--target", &target.to_string()]);
        output.lines().next().unwrap().to_string()
    };
    assert_eq!(with_target(chars), format!("{size}, target {chars}"));
    assert_eq!(
        with_target(chars - 1),
        format!("{size}, 1 over the target of {}", chars - 1)
    );

    assert!(check(&[]).ends_with("\n31 expired 20261115: Deck rebuild on hold\n"));

    // The expiry day itself is still good.
    assert!(!check(&["--today", "2026-11-15"]).contains("expired"));
}

#[test]
fn check_covers_every_block() {
    let text = format!("```facts house\n{LIST}```\n\n```facts\n# Car\n```\n");
    let fixture = Fixture::with("a.md", &text);
    let ran = fixture.facts(&["check", "a.md", TODAY[0], TODAY[1]]);
    assert_eq!(ran.code, 1);
    assert!(ran.stdout.starts_with("block house:\n3 items, "));
    assert_eq!(
        ran.stderr,
        "block on line 9:\nfile line 10: not an item: \"# Car\"\n"
    );

    let named = ["check", "a.md", "--block", "house"];
    assert!(fixture.facts(&named).ok().starts_with("3 items"));
    let error = fixture.facts(&["check", "a.md", "--block", "x"]).failed();
    assert!(error.starts_with("no block named \"x\";"), "{error}");
}

#[test]
fn renumber_says_that_older_copies_are_wrong() {
    let fixture = Fixture::with("a.facts", LIST);
    assert_eq!(
        fixture.facts(&["renumber", "a.facts"]).ok(),
        "renumbered 3 items, next ID 4; copies read before this have the wrong IDs\n"
    );
    let ids: Vec<char> = fixture
        .read("a.facts")
        .lines()
        .filter_map(|line| line.chars().next().filter(char::is_ascii_digit))
        .collect();
    assert_eq!(ids, ['1', '2', '3']);

    let error = fixture.facts(&["renumber", "missing.facts"]).failed();
    assert!(error.starts_with("error, nothing changed\n"), "{error}");
}

#[test]
fn only_slug_paths_need_the_manifest() {
    let fixture = Fixture::with("a.facts", LIST);
    let error = fixture.facts(&["list", "home:kb/b.facts"]).failed();
    assert!(error.starts_with("no manifest found"), "{error}");
    let uri = ["list", "graf://example.com/home/a.facts"];
    assert_eq!(
        fixture.facts(&uri).failed(),
        "graf:// URIs are not supported here; use a path or slug:path\n"
    );

    std::fs::write(&fixture.manifest, "not [ toml").unwrap();
    let absolute = fixture.path("a.facts");
    for path in ["a.facts", "./a.facts", "~/a.facts", utf8(&absolute)] {
        fixture.facts(&["list", path]).ok();
    }
    let error = fixture.facts(&["list", "home:kb/b.facts"]).failed();
    assert!(error.starts_with("parsing "), "{error}");
}

#[test]
fn a_slug_path_is_found_through_the_manifest() {
    let fixture = Fixture::new();
    let repo = fixture.path("repo");
    std::fs::create_dir_all(repo.join("kb")).unwrap();
    let init = [
        "manifest",
        "init",
        "--id",
        "example.com/home",
        "--slug",
        "home",
        "--repo",
        utf8(&repo),
    ];
    assert_eq!(fixture.graf(&init, "").code, 0);
    assert_eq!(fixture.graf(&["manifest", "add", utf8(&repo)], "").code, 0);

    fixture.write("repo/kb/b.facts", LIST);
    let output = fixture.apply(&["home:kb/b.facts"], "- 12\n").ok();
    assert!(output.starts_with("-12 deleted"), "{output}");
    assert!(!fixture.read("repo/kb/b.facts").contains("Garage"));

    let error = fixture.apply(&["work:kb/b.facts"], "- 12\n").failed();
    assert!(error.starts_with("error, nothing changed\nunknown repo slug"));
}

#[test]
fn help_explains_the_format_and_the_edits() {
    let fixture = Fixture::new();
    let format = fixture.facts(&["--help"]).ok();
    assert!(format.contains("// facts v1. Next ID: 46\n12 20261222 "));
    let edits = fixture.facts(&["apply", "--help"]).ok();
    assert!(edits.contains("\n+ EXPIRY TEXT        add an item with an expiry\n"));
    assert!(edits.contains("<<'EOF'\n+ "));
}

#[test]
fn the_docs_show_the_edit_syntax_as_the_tool_does() {
    let docs = include_str!("../docs/facts.md");
    assert!(docs.contains(&format!("```\n{}```\n", graf_facts::EDIT_SYNTAX)));
}

fn utf8(path: &Path) -> &str {
    path.to_str().unwrap()
}
