use std::cell::LazyCell;
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use clap::{Args, Subcommand};

use graf::clock::Clock;
use graf::identity::DocRef;
use graf::manifest::AppManifest;
use graf_facts::file::{self, Applied, Checked, FileError, Place};
use graf_facts::{EDIT_EXAMPLE, EDIT_SYNTAX, Facts, Item, format_date};

const FORMAT_HELP: &str = "\
A list looks like this:

// facts v1. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: 46.
12 20261222 Garage door fixed on Dec 20.
 - it was the capacitor
45 20261222 20270131 Dishwasher leaks on the long cycle

A bare file, by convention with the extension .facts, is one list. A .md or
.markdown file holds lists in fenced blocks labelled facts, which start at the
left margin. If there are several, name each on its fence (```facts house) and
choose one with --block house. Nothing outside the block is touched.

To start a list, create an empty file, or put an empty ```facts block in a
markdown file. To change one, use `graf facts apply` (see its --help).";

#[derive(Args)]
#[command(after_help = FORMAT_HELP)]
pub struct FactsArgs {
    #[command(subcommand)]
    command: FactsCommand,
}

#[derive(Subcommand)]
enum FactsCommand {
    /// Edit a list as told on stdin; all or nothing
    #[command(after_help = apply_help())]
    Apply(ApplyArgs),
    /// Print a list's items, all or filtered
    List(ListArgs),
    /// Validate, and report size and expired items
    Check(CheckArgs),
    /// Give the items new IDs from 1, for when nobody holds an older copy
    Renumber(ListRef),
}

#[derive(Args)]
struct ListRef {
    /// Bare facts file, or .md file with a ```facts block; a path or slug:path
    file: String,

    /// Name of the block, needed if a markdown file has several
    #[arg(long, value_name = "NAME")]
    block: Option<String>,
}

#[derive(Args)]
struct ApplyArgs {
    #[command(flatten)]
    list: ListRef,

    /// The user's local date (default: today by this machine's clock and
    /// GRAF_USER_TZ, which can be wrong for the user)
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_today)]
    today: Option<NaiveDate>,
}

#[derive(Args)]
struct ListArgs {
    #[command(flatten)]
    list: ListRef,

    /// Only items last used more than DAYS days ago
    #[arg(long, value_name = "DAYS")]
    unused_for: Option<u32>,

    /// Only items whose expiry has passed
    #[arg(long, conflicts_with = "expires_within")]
    expired: bool,

    /// Only items that expire within DAYS days or have expired
    #[arg(long, value_name = "DAYS")]
    expires_within: Option<u32>,

    /// The date to filter by (default: today)
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_today)]
    today: Option<NaiveDate>,

    /// Print a JSON array of {id, last_used, expiry, text}
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CheckArgs {
    /// Bare facts file, or .md file with ```facts blocks; a path or slug:path
    file: String,

    /// Check only the block with this name (default: every block)
    #[arg(long, value_name = "NAME")]
    block: Option<String>,

    /// Compare each list's size with this many characters
    #[arg(long, value_name = "CHARS")]
    target: Option<usize>,

    /// The date that decides what has expired (default: today)
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_today)]
    today: Option<NaiveDate>,
}

fn apply_help() -> String {
    format!(
        "\
Edits, read from stdin:

{EDIT_SYNTAX}
{EDIT_EXAMPLE}
If any edit is faulty, nothing is changed and every fault is reported.

If you are an agent, pass --today with the user's local date. The default comes
from this machine's clock and time zone, which can be wrong for the user.

Example (the quotes in <<'EOF' keep $ and ` in the text as they are):

graf facts apply home.facts --today 2026-12-26 <<'EOF'
! 1 2
EOF"
    )
}

/// Runs a `graf facts` command. On failure, prints the error and exits the
/// process with status 1 instead of returning it.
pub fn run(args: FactsArgs) -> Result<()> {
    match args.command {
        FactsCommand::Apply(args) => report_edit(apply(args)),
        FactsCommand::Renumber(args) => report_edit(renumber(args)),
        FactsCommand::List(args) => {
            list(args).unwrap_or_else(|error| fail(&format!("{error:#}")));
        }
        FactsCommand::Check(args) => check(args)?,
    }
    Ok(())
}

/// Prints the output of an edit that was made, or the error of one that was not.
fn report_edit(result: Result<String>) {
    let output = result.unwrap_or_else(|error| fail(&format!("error, nothing changed\n{error:#}")));
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = writeln!(stdout, "{output}").and_then(|()| stdout.flush()) {
        fail(&format!(
            "the file was changed, so do not repeat this; only the report could not be \
             printed: {error}"
        ));
    }
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}

fn apply(args: ApplyArgs) -> Result<String> {
    let path = resolve_path(&args.list.file)?;
    let ops =
        std::io::read_to_string(std::io::stdin()).context("cannot read the edits from stdin")?;
    let (today, assumed_zone) = match args.today {
        Some(today) => (today, None),
        None => {
            let clock = Clock::from_env();
            (clock.today(), Some(clock.zone_name()))
        }
    };

    let applied = file::apply(&path, args.list.block.as_deref(), &ops, today)?;
    let mut lines = Vec::new();
    if let Some(zone) = assumed_zone {
        lines.push(format!(
            "today taken as {}, the date in {zone}; pass --today if the user's date is different",
            format_date(today)
        ));
    }
    lines.push(new_size(&applied));
    Ok(lines.join("\n"))
}

/// The list's size after a batch, as a line of output.
pub(super) fn new_size(applied: &Applied) -> String {
    format!("{} now has {}", applied.place, size(&applied.facts))
}

fn renumber(args: ListRef) -> Result<String> {
    let path = resolve_path(&args.file)?;
    let facts = file::renumber(&path, args.block.as_deref())?;
    Ok(format!(
        "renumbered {}, next ID {}; copies read before this have the wrong IDs",
        count_items(&facts),
        facts.next_id()
    ))
}

fn list(args: ListArgs) -> Result<()> {
    let path = resolve_path(&args.list.file)?;
    let facts = file::read(&path, args.list.block.as_deref())?;
    let today = LazyCell::new(|| today_or_clock(args.today));
    let items: Vec<&Item> = facts
        .items()
        .iter()
        .filter(|item| {
            args.unused_for
                .is_none_or(|days| (*today - item.last_used).num_days() > i64::from(days))
                && (!args.expired || item.expired_on(*today))
                && args.expires_within.is_none_or(|days| {
                    item.expiry
                        .is_some_and(|expiry| (expiry - *today).num_days() <= i64::from(days))
                })
        })
        .collect();

    if args.json {
        let items: Vec<serde_json::Value> = items
            .iter()
            .map(|item| {
                serde_json::json!({
                    "id": item.id,
                    "last_used": item.last_used,
                    "expiry": item.expiry,
                    "text": item.text,
                })
            })
            .collect();
        println!("{}", serde_json::Value::from(items));
    } else {
        for item in items {
            println!("{item}");
        }
    }
    Ok(())
}

/// Reports valid lists on stdout and malformed ones on stderr, each under its
/// block's name if there are several.
fn check(args: CheckArgs) -> Result<()> {
    let checked = resolve_path(&args.file)
        .and_then(|path| Ok(file::check(&path, args.block.as_deref())?))
        .unwrap_or_else(|error| fail(&format!("{error:#}")));
    let today = today_or_clock(args.today);

    let mut all_valid = true;
    for report in reports(checked, args.target, today) {
        let text = report.lines.join("\n");
        if report.valid {
            println!("{text}");
        } else {
            all_valid = false;
            eprintln!("{text}");
        }
    }
    if !all_valid {
        std::process::exit(1);
    }
    Ok(())
}

/// What `check` says about one list.
pub(super) struct Report {
    pub(super) valid: bool,
    pub(super) lines: Vec<String>,
}

/// One report for each list, starting with its block's name if there are
/// several.
pub(super) fn reports(
    checked: Vec<Checked>,
    target: Option<usize>,
    today: NaiveDate,
) -> Vec<Report> {
    let several = checked.len() > 1;
    checked
        .into_iter()
        .map(|Checked { place, result }| {
            let mut lines = Vec::new();
            if several {
                lines.push(format!("{}:", block_label(&place)));
            }
            let valid = result.is_ok();
            match result {
                Ok(facts) => lines.extend(check_lines(&facts, target, today)),
                Err(errors) => lines.push(FileError::Malformed(errors).to_string()),
            }
            Report { valid, lines }
        })
        .collect()
}

/// The size of a list, then its expired items.
fn check_lines(facts: &Facts, target: Option<usize>, today: NaiveDate) -> Vec<String> {
    let chars = facts.chars();
    let against_target = match target {
        Some(target) if chars > target => {
            format!(", {} over the target of {target}", chars - target)
        }
        Some(target) => format!(", target {target}"),
        None => String::new(),
    };
    let mut lines = vec![format!("{}{against_target}", size(facts))];
    for item in facts.items().iter().filter(|item| item.expired_on(today)) {
        let expiry = item.expiry.expect("an expired item has an expiry");
        lines.push(format!(
            "{} expired {}: {}",
            item.id,
            format_date(expiry),
            summarize(&item.text)
        ));
    }
    lines
}

/// The first line's first 8 words, at most 60 characters in all, ending in
/// `...` if anything was left out.
fn summarize(text: &str) -> String {
    const WORDS: usize = 8;
    const CHARS: usize = 60;
    const MARK: &str = "...";

    let (first_line, more_lines) = match text.split_once('\n') {
        Some((first, _)) => (first, true),
        None => (text, false),
    };
    let mut words = first_line.split_whitespace();
    let start = words.by_ref().take(WORDS).collect::<Vec<_>>().join(" ");
    let complete = !more_lines && words.next().is_none();
    let length = start.chars().count();
    if complete && length <= CHARS {
        return start;
    }
    let room = CHARS - MARK.len();
    let kept: String = start.chars().take(room).collect();
    format!("{}{MARK}", kept.trim_end())
}

fn block_label(place: &Place) -> String {
    match place {
        Place::Block { name: None, line } => format!("block on line {line}"),
        named => named.to_string(),
    }
}

fn size(facts: &Facts) -> String {
    format!("{}, {} characters", count_items(facts), facts.chars())
}

fn count_items(facts: &Facts) -> String {
    match facts.items().len() {
        1 => "1 item".to_string(),
        count => format!("{count} items"),
    }
}

/// A date written exactly as `YYYY-MM-DD`. chrono alone also takes shorter
/// numbers, and reads `26-12-22` as the year 26.
pub(super) fn parse_today(text: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .filter(|date| date.format("%Y-%m-%d").to_string() == text)
        .with_context(|| format!("today must be a date as YYYY-MM-DD, got {text:?}"))
}

fn today_or_clock(today: Option<NaiveDate>) -> NaiveDate {
    today.unwrap_or_else(|| Clock::from_env().today())
}

/// The path of a facts file, which need not be in a graf repo. The manifest is
/// read only for `slug:path`, so that nothing else depends on it.
pub(super) fn resolve_path(file: &str) -> Result<PathBuf> {
    match DocRef::parse(file).with_context(|| format!("invalid path: {file:?}"))? {
        DocRef::Bare(_) => graf::expand_tilde(file),
        DocRef::Qualified { .. } => {
            let manifest = AppManifest::load_default()?;
            let (repo, path) = super::resolve_target(file, None, None, manifest.as_ref())?;
            Ok(repo.path.join(path))
        }
        DocRef::Uri(_) => bail!("graf:// URIs are not supported here; use a path or slug:path"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_are_short_and_marked() {
        assert_eq!(summarize("one two"), "one two");
        assert_eq!(summarize("1 2 3 4 5 6 7 8"), "1 2 3 4 5 6 7 8");
        assert_eq!(summarize("1 2 3 4 5 6 7 8 9"), "1 2 3 4 5 6 7 8...");
        assert_eq!(summarize("one\ntwo"), "one...");
        assert_eq!(summarize(&"é".repeat(60)), "é".repeat(60));
        let cut = summarize(&"é".repeat(61));
        assert_eq!(cut, format!("{}...", "é".repeat(57)));
    }
}
