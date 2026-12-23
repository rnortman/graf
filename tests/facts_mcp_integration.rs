use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

const LIST: &str = "\
// facts v1. Next ID: 46
12 20261201 Garage door sticks in the cold.
31 20260814 20261115 Deck rebuild on hold
45 20261220 20270105 Dishwasher leaks
";

const TODAY: &str = "2026-12-22";

/// A directory outside any repo, with an environment that has no manifest.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn with(name: &str, content: &str) -> Self {
        let fixture = Fixture {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::write(fixture.path(name), content).unwrap();
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    /// The results of requests sent to one server, which must answer them all.
    fn session(&self, requests: &[(&str, Value)]) -> Vec<Value> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_graf"))
            .arg("mcp")
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("GRAF_MANIFEST", self.path("manifest.toml"))
            .env("GRAF_CONFIG", "/nonexistent/graf-test-config.toml")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for (id, (method, params)) in requests.iter().enumerate() {
            let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            writeln!(stdin, "{request}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let results: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].clone())
            .collect();
        assert_eq!(results.len(), requests.len());
        results
    }

    fn calls(&self, calls: &[(&str, Value)]) -> Vec<Result<Vec<String>, String>> {
        let requests: Vec<(&str, Value)> = calls
            .iter()
            .map(|(tool, arguments)| {
                let params = json!({"name": tool, "arguments": arguments});
                ("tools/call", params)
            })
            .collect();
        self.session(&requests).iter().map(outcome).collect()
    }

    fn call(&self, tool: &str, arguments: Value) -> Result<Vec<String>, String> {
        self.calls(&[(tool, arguments)]).remove(0)
    }
}

fn outcome(result: &Value) -> Result<Vec<String>, String> {
    let text = result["content"][0]["text"].as_str().unwrap();
    if result["isError"] == true {
        Err(text.to_string())
    } else {
        Ok(serde_json::from_str(text).unwrap())
    }
}

#[test]
fn the_server_describes_both_tools() {
    let fixture = Fixture::with("a.facts", LIST);
    let results = fixture.session(&[("initialize", json!({})), ("tools/list", json!({}))]);
    let instructions = results[0]["instructions"].as_str().unwrap();
    assert!(instructions.contains("are edited with graf_facts_apply."));

    let tools = results[1]["tools"].as_array().unwrap();
    let tool = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    let apply = tool("graf_facts_apply");
    let description = apply["description"].as_str().unwrap();
    assert!(description.contains("\n+ EXPIRY TEXT        add an item with an expiry\n"));
    assert_eq!(
        apply["inputSchema"]["required"],
        json!(["file", "ops", "today"])
    );
    let check = tool("graf_facts_check");
    assert_eq!(check["inputSchema"]["required"], json!(["file", "today"]));
}

#[test]
fn apply_returns_one_line_per_edit_and_the_size() {
    let fixture = Fixture::with("a.facts", LIST);
    let ops = "+ 20270131 Costs $5 with `cp`\n more\n! 12\n- 45";
    let lines = fixture
        .call(
            "graf_facts_apply",
            json!({"file": "~/a.facts", "ops": ops, "today": TODAY}),
        )
        .unwrap();
    assert_eq!(
        lines[..3],
        [
            "+46 expires 20270131, 2 lines: Costs $5 with `cp`...",
            "!12 used 20261222: Garage door sticks in the cold.",
            "-45 deleted: Dishwasher leaks",
        ]
    );
    let written = fixture.read("a.facts");
    let chars = written.split_once('\n').unwrap().1.chars().count();
    assert_eq!(
        lines[3],
        format!("file now has 3 items, {chars} characters")
    );
    assert_eq!(lines.len(), 4);
    assert!(
        fixture
            .read("a.facts")
            .ends_with("\n46 20261222 20270131 Costs $5 with `cp`\n more\n")
    );
}

#[test]
fn a_slug_path_is_accepted() {
    let fixture = Fixture::with("a.facts", LIST);
    std::fs::create_dir_all(fixture.path("repo/kb")).unwrap();
    std::fs::write(fixture.path("repo/kb/b.facts"), LIST).unwrap();
    let repo = fixture.path("repo");
    let repo = repo.to_str().unwrap();
    let id = ["--id", "example.com/home", "--slug", "home"];
    for args in [
        [&["manifest", "init", "--repo", repo][..], &id].concat(),
        vec!["manifest", "add", repo],
    ] {
        let status = Command::new(env!("CARGO_BIN_EXE_graf"))
            .args(args)
            .env("HOME", fixture.dir.path())
            .env("GRAF_MANIFEST", fixture.path("manifest.toml"))
            .env("GRAF_CONFIG", "/nonexistent/graf-test-config.toml")
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    let arguments = json!({"file": "home:kb/b.facts", "ops": "- 12", "today": TODAY});
    let lines = fixture.call("graf_facts_apply", arguments).unwrap();
    assert!(lines[0].starts_with("-12 deleted"), "{lines:?}");
    assert!(!fixture.read("repo/kb/b.facts").contains("Garage"));
}

#[test]
fn a_rejected_batch_is_an_error_and_the_server_goes_on() {
    let fixture = Fixture::with("a.facts", LIST);
    let file = fixture.path("a.facts");
    let apply = |ops: &str| {
        let arguments = json!({"file": file, "ops": ops, "today": TODAY});
        ("graf_facts_apply", arguments)
    };
    let outcomes = fixture.calls(&[
        apply("! 98\n= 12 fine\n- 99"),
        apply("- 12\r\n- 45\r\n"),
        apply(""),
        (
            "graf_facts_check",
            json!({"file": file, "today": TODAY, "target": 8000}),
        ),
    ]);
    assert_eq!(
        outcomes[0].as_ref().unwrap_err(),
        "Error: nothing changed\n\
         line 1: no item 98\n\
         line 3: no item 99"
    );
    assert_eq!(
        outcomes[1].as_ref().unwrap_err(),
        "Error: nothing changed\nline 1: carriage return; end lines with a plain newline"
    );
    assert_eq!(
        outcomes[2].as_ref().unwrap_err(),
        "Error: nothing changed\nno edits given"
    );
    let checked = outcomes[3].as_ref().unwrap();
    assert!(checked[0].ends_with(", target 8000"), "{checked:?}");
    assert_eq!(checked[1], "31 expired 20261115: Deck rebuild on hold");
    assert_eq!(fixture.read("a.facts"), LIST);
}

#[test]
fn faulty_parameters_are_errors() {
    let fixture = Fixture::with("a.facts", LIST);
    let faults = [
        ("file", Value::Null, "missing required field: file"),
        ("file", json!(["~/a.facts"]), "file must be a string"),
        (
            "file",
            json!("a.facts"),
            "\"a.facts\" is a relative path; give an absolute path, ~/path or slug:path",
        ),
        ("today", Value::Null, "missing required field: today"),
        ("today", json!(20261222), "today must be a string"),
        (
            "today",
            json!("20261222"),
            "today must be a date as YYYY-MM-DD, got \"20261222\"",
        ),
        (
            "today",
            json!("26-12-22"),
            "today must be a date as YYYY-MM-DD, got \"26-12-22\"",
        ),
        ("block", json!(1), "block must be a string"),
    ];
    let with = |name: &str, value: &Value| {
        let mut arguments = json!({"file": "~/a.facts", "ops": "- 12", "today": TODAY});
        arguments[name] = value.clone();
        arguments
    };

    let applied: Vec<_> = faults
        .iter()
        .map(|(name, value, _)| ("graf_facts_apply", with(name, value)))
        .collect();
    let checked: Vec<_> = faults
        .iter()
        .map(|(name, value, _)| ("graf_facts_check", with(name, value)))
        .collect();
    let applied = fixture.calls(&applied);
    let checked = fixture.calls(&checked);
    for (index, (_, _, message)) in faults.iter().enumerate() {
        assert_eq!(
            applied[index].as_ref().unwrap_err(),
            &format!("Error: nothing changed\n{message}")
        );
        assert_eq!(
            checked[index].as_ref().unwrap_err(),
            &format!("Error: {message}")
        );
    }

    for (tool, name, value, message) in [
        (
            "graf_facts_apply",
            "ops",
            json!(["- 12"]),
            "ops must be a string",
        ),
        (
            "graf_facts_check",
            "target",
            json!("8000"),
            "target must be a non-negative integer",
        ),
    ] {
        let error = fixture.call(tool, with(name, &value)).unwrap_err();
        assert!(error.ends_with(message), "{error}");
    }
    assert_eq!(fixture.read("a.facts"), LIST);
}

#[test]
fn a_block_is_chosen_by_name() {
    let text = format!("# Notes\n\n```facts house\n{LIST}```\n\n```facts car\n```\n");
    let fixture = Fixture::with("a.md", &text);
    let arguments = |block: Value| json!({"file": "~/a.md", "ops": "+ Tires are at the dealer", "today": TODAY, "block": block});
    let outcomes = fixture.calls(&[
        ("graf_facts_apply", arguments(Value::Null)),
        ("graf_facts_apply", arguments(json!("car"))),
        ("graf_facts_check", arguments(Value::Null)),
        ("graf_facts_check", arguments(json!("car"))),
    ]);
    let error = outcomes[0].as_ref().unwrap_err();
    assert!(error.contains("house") && error.contains("car"), "{error}");
    let applied = outcomes[1].as_ref().unwrap();
    assert_eq!(applied[0], "+1 1 line: Tires are at the dealer");
    assert!(applied[1].starts_with("block car now has 1 item, "));
    let every = outcomes[2].as_ref().unwrap();
    assert_eq!(
        (every[0].as_str(), every[3].as_str()),
        ("block house:", "block car:")
    );
    let one = outcomes[3].as_ref().unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0], "1 item, 35 characters");
}

#[test]
fn check_reports_malformed_lists_as_an_error() {
    let fixture = Fixture::with("a.facts", "// facts v1. Next ID: 2\n1 20261222 a\n# b\nc\n");
    let error = fixture
        .call(
            "graf_facts_check",
            json!({"file": "~/a.facts", "today": TODAY}),
        )
        .unwrap_err();
    assert_eq!(
        error,
        "Error: file line 3: not an item: \"# b\"\nfile line 4: not an item: \"c\""
    );

    let text = format!("```facts house\n{LIST}```\n\n```facts car\n# b\n```\n");
    let fixture = Fixture::with("a.md", &text);
    let error = fixture
        .call(
            "graf_facts_check",
            json!({"file": "~/a.md", "today": TODAY}),
        )
        .unwrap_err();
    assert!(
        error.starts_with("Error: not every block is valid\nblock house:\n3 items, "),
        "{error}"
    );
    assert!(
        error.ends_with("\nblock car:\nfile line 9: not an item: \"# b\""),
        "{error}"
    );
}
