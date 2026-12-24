//! The list format: types, parsing and rendering.

use std::collections::HashMap;
use std::fmt;

use chrono::NaiveDate;

/// The only format version that this crate reads and writes.
const VERSION: &str = "1";

/// First line of every list. `{version}` stands for [`VERSION`] and `{next_id}`
/// for the ID counter.
const OPENING_COMMENT: &str = "// facts v{version}. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: {next_id}.";

const NEXT_ID_LABEL: &str = "Next ID:";

/// One fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u32,
    /// The day someone last relied on the item.
    pub last_used: NaiveDate,
    /// Last day on which the item is still good. Can be any date, also one
    /// before `last_used`.
    pub expiry: Option<NaiveDate>,
    /// Lines joined by `\n`, without the leading space of continuation lines.
    pub text: String,
}

impl Item {
    /// Whether the expiry day has passed. The expiry day itself is still good.
    pub fn expired_on(&self, today: NaiveDate) -> bool {
        self.expiry.is_some_and(|expiry| expiry < today)
    }
}

/// The item as it is written in a list, without a final newline.
impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} ", self.id, format_date(self.last_used))?;
        if let Some(expiry) = self.expiry {
            write!(f, "{} ", format_date(expiry))?;
        }
        for (index, line) in self.text.split('\n').enumerate() {
            if index > 0 {
                f.write_str(if line.is_empty() { "\n" } else { "\n " })?;
            }
            f.write_str(line)?;
        }
        Ok(())
    }
}

/// A problem in a list or a batch of edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineError {
    /// 1-based; `None` when the problem belongs to no single line.
    pub line: Option<usize>,
    pub message: String,
}

impl LineError {
    pub(crate) fn at(line: usize, message: impl Into<String>) -> Self {
        LineError {
            line: Some(line),
            message: message.into(),
        }
    }

    pub(crate) fn general(message: impl Into<String>) -> Self {
        LineError {
            line: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for LineError {}

/// A valid list. IDs are unique and below `next_id`, and every text can be
/// written and read back unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub(crate) next_id: u32,
    pub(crate) items: Vec<Item>,
}

impl Default for Facts {
    fn default() -> Self {
        Facts {
            next_id: 1,
            items: Vec::new(),
        }
    }
}

impl Facts {
    /// Parses a list, reporting every faulty line. Text without a single
    /// non-blank line is an empty list. A list in another format version gives
    /// one error only, since the rules for its lines are unknown.
    pub fn parse(text: &str) -> Result<Facts, Vec<LineError>> {
        if let Some(error) = find_other_version(text) {
            return Err(vec![error]);
        }
        if let Some(error) = find_carriage_return(text) {
            return Err(vec![error]);
        }

        let mut parser = Parser::default();
        for (number, line) in numbered_lines(text) {
            parser.line(number, line);
        }
        parser.finish()
    }

    /// The list as text, opening comment included.
    pub fn render(&self) -> String {
        let mut out = OPENING_COMMENT
            .replace("{version}", VERSION)
            .replace("{next_id}", &self.next_id.to_string());
        out.push('\n');
        for item in &self.items {
            out.push_str(&format!("{item}\n"));
        }
        out
    }

    /// The items in list order.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The ID the next added item will get.
    pub fn next_id(&self) -> u32 {
        self.next_id
    }

    /// Characters of the items as written, newlines included, without the
    /// opening comment.
    pub fn chars(&self) -> usize {
        self.items
            .iter()
            .map(|item| item.to_string().chars().count() + 1)
            .sum()
    }
}

/// What the parser last read, which decides where a continuation line goes.
#[derive(Default)]
enum Above {
    /// Nothing that can be continued.
    #[default]
    Nothing,
    Item(Item, Body),
    /// A line already reported; its continuation lines are skipped.
    Faulty,
}

#[derive(Default)]
struct Parser {
    /// Line number and counter of the opening comment. The counter is `None`
    /// when it is missing or invalid.
    comment: Option<(usize, Option<u32>)>,
    seen_content: bool,
    first_item_line: Option<usize>,
    lines_by_id: HashMap<u32, usize>,
    above: Above,
    items: Vec<Item>,
    errors: Vec<LineError>,
}

impl Parser {
    fn line(&mut self, number: usize, line: &str) {
        match Line::classify(line) {
            Line::Blank => {
                if let Above::Item(_, body) = &mut self.above {
                    body.blank();
                }
                return;
            }
            Line::Continuation(text) => match &mut self.above {
                Above::Item(_, body) => body.continuation(text),
                Above::Faulty => {}
                Above::Nothing => self.fault(number, "continuation line without an item above it"),
            },
            Line::Other(line) if line.starts_with("//") => self.comment_line(number, line),
            Line::Other(line) if line.starts_with(|c: char| c.is_ascii_digit()) => {
                self.item_line(number, line);
            }
            Line::Other(line) => self.fault(number, format!("not an item: \"{}\"", excerpt(line))),
        }
        self.seen_content = true;
    }

    fn comment_line(&mut self, number: usize, line: &str) {
        if self.seen_content {
            self.fault(number, "only the first line can be a // comment");
            return;
        }
        if parse_version(line).is_none() {
            self.errors.push(LineError::at(
                number,
                format!("the opening comment must start with \"// facts v{VERSION}.\""),
            ));
        }
        let next_id = parse_next_id(line);
        self.comment = Some((number, next_id));
        if next_id.is_none() {
            self.errors.push(LineError::at(
                number,
                "the opening comment must contain \"Next ID: N\" exactly once",
            ));
        }
    }

    fn item_line(&mut self, number: usize, line: &str) {
        self.first_item_line.get_or_insert(number);
        let item = match parse_item_line(line) {
            Ok(item) => item,
            Err(message) => {
                self.fault(number, message);
                return;
            }
        };
        if let Some(first) = self.lines_by_id.get(&item.id) {
            let message = format!("item {} is already on line {first}", item.id);
            self.fault(number, message);
            return;
        }
        self.lines_by_id.insert(item.id, number);
        self.close_item();
        let body = Body::new(&item.text);
        self.above = Above::Item(item, body);
    }

    fn fault(&mut self, number: usize, message: impl Into<String>) {
        self.close_item();
        self.above = Above::Faulty;
        self.errors.push(LineError::at(number, message));
    }

    fn close_item(&mut self) {
        if let Above::Item(mut item, body) = std::mem::take(&mut self.above) {
            item.text = body.into_text();
            self.items.push(item);
        }
    }

    fn finish(mut self) -> Result<Facts, Vec<LineError>> {
        self.close_item();

        let next_id = match (self.comment, self.first_item_line) {
            (Some((line, Some(next_id))), _) => {
                let highest = self.items.iter().map(|item| item.id).max();
                if let Some(highest) = highest.filter(|id| *id >= next_id) {
                    self.errors.push(LineError::at(
                        line,
                        format!(
                            "Next ID is {next_id}, but item {highest} exists; it must be at least {}",
                            highest + 1
                        ),
                    ));
                }
                next_id
            }
            (None, Some(line)) => {
                self.errors.push(LineError::at(
                    line,
                    format!(
                        "no opening comment, so the next ID is unknown; add a first line \
                         \"// facts v{VERSION}. Next ID: N\", with N above every ID ever used"
                    ),
                ));
                1
            }
            // A faulty comment is already in `errors`.
            (Some((_, None)), _) | (None, None) => 1,
        };

        if self.errors.is_empty() {
            Ok(Facts {
                next_id,
                items: self.items,
            })
        } else {
            self.errors.sort_by_key(|error| error.line);
            Err(self.errors)
        }
    }
}

fn parse_item_line(line: &str) -> Result<Item, String> {
    let (id_token, rest) = split_token(line);
    let id = parse_id(id_token).ok_or_else(|| {
        format!(
            "\"{}\" is not an item ID (1 to {}, no leading zeros)",
            excerpt(id_token),
            u32::MAX - 1
        )
    })?;

    let (date_token, rest) = split_token(rest);
    let last_used = parse_date(date_token).ok_or_else(|| {
        format!(
            "expected the item's date as YYYYMMDD after the ID, got \"{}\"",
            excerpt(date_token)
        )
    })?;

    let (token, after) = split_token(rest);
    let (expiry, text) = if is_eight_digits(token) {
        let expiry = parse_date(token).ok_or_else(|| format!("{token} is not a date"))?;
        (Some(expiry), after)
    } else {
        (None, rest)
    };

    if text.is_empty() {
        return Err("no text".to_string());
    }
    if text.starts_with(' ') {
        return Err("more than one space before the text".to_string());
    }
    check_text_start(text)?;
    Ok(Item {
        id,
        last_used,
        expiry,
        text: text.to_string(),
    })
}

fn find_other_version(text: &str) -> Option<LineError> {
    let (number, first) =
        numbered_lines(text).find(|(_, line)| !matches!(Line::classify(line), Line::Blank))?;
    let version = parse_version(first).filter(|version| *version != VERSION)?;
    Some(LineError::at(
        number,
        format!(
            "the list is in facts format v{version}, and this program reads only v{VERSION}; \
             leave the list as it is and update the program"
        ),
    ))
}

/// The number in `// facts vN` or `// facts vN.` at the start of an opening
/// comment. It stays text, so that it can have any size.
fn parse_version(comment: &str) -> Option<&str> {
    let after = comment.strip_prefix("// facts v")?;
    let word = after.split_whitespace().next()?;
    if !after.starts_with(word) {
        return None;
    }
    let number = word.strip_suffix('.').unwrap_or(word);
    let valid = number.starts_with(|c: char| matches!(c, '1'..='9'))
        && number.bytes().all(|b| b.is_ascii_digit());
    valid.then_some(number)
}

fn parse_next_id(comment: &str) -> Option<u32> {
    let (_, after) = comment.split_once(NEXT_ID_LABEL)?;
    if after.contains(NEXT_ID_LABEL) {
        return None;
    }
    let after = after.strip_prefix(' ')?;
    let end = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    parse_decimal(&after[..end])
}

/// A decimal from 1, without leading zeros.
fn parse_decimal(token: &str) -> Option<u32> {
    if token.starts_with('0') || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

/// An item ID. `u32::MAX` is excluded because the counter must be higher.
pub(crate) fn parse_id(token: &str) -> Option<u32> {
    parse_decimal(token).filter(|id| *id < u32::MAX)
}

pub(crate) fn is_eight_digits(token: &str) -> bool {
    token.len() == 8 && token.bytes().all(|b| b.is_ascii_digit())
}

/// Refuses text that looks as if it started with an expiry, whatever white
/// space is around the number.
pub(crate) fn check_text_start(text: &str) -> Result<(), String> {
    if text.split_whitespace().next().is_some_and(is_eight_digits) {
        return Err(
            "text cannot start with an 8-digit number; an expiry is followed by a space"
                .to_string(),
        );
    }
    Ok(())
}

/// A real date written as YYYYMMDD.
pub(crate) fn parse_date(token: &str) -> Option<NaiveDate> {
    if !is_eight_digits(token) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| token[range].parse::<u32>().ok();
    let year = i32::try_from(number(0..4)?).ok()?;
    NaiveDate::from_ymd_opt(year, number(4..6)?, number(6..8)?)
}

/// `YYYYMMDD`, as in lists and edits.
pub fn format_date(date: NaiveDate) -> String {
    date.format("%Y%m%d").to_string()
}

/// Splits at the first space, which belongs to neither part.
pub(crate) fn split_token(text: &str) -> (&str, &str) {
    text.split_once(' ').unwrap_or((text, ""))
}

/// The start of `text`, for quoting in an error.
pub(crate) fn excerpt(text: &str) -> String {
    const LIMIT: usize = 40;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let start: String = text.chars().take(LIMIT).collect();
    format!("{}...", start.trim_end())
}

/// Lines with their 1-based numbers. A final newline does not start a line.
pub(crate) fn numbered_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .enumerate()
        .map(|(index, line)| (index + 1, line))
}

/// Reports only the first one, so that CRLF line endings give one error.
pub(crate) fn find_carriage_return(text: &str) -> Option<LineError> {
    let (before, _) = text.split_once('\r')?;
    Some(LineError::at(
        before.matches('\n').count() + 1,
        "carriage return; end lines with a plain newline",
    ))
}

/// The line kinds that lists and edits share.
pub(crate) enum Line<'a> {
    /// Empty or a single space.
    Blank,
    /// The text after the one leading space.
    Continuation(&'a str),
    Other(&'a str),
}

impl<'a> Line<'a> {
    pub(crate) fn classify(line: &'a str) -> Self {
        match line.strip_prefix(' ') {
            Some("") => Line::Blank,
            Some(text) => Line::Continuation(text),
            None if line.is_empty() => Line::Blank,
            None => Line::Other(line),
        }
    }
}

/// An item's text while its lines are being read. Blank lines count only once
/// a continuation line follows them.
pub(crate) struct Body {
    text: String,
    pending_blanks: usize,
}

impl Body {
    pub(crate) fn new(first_line: &str) -> Self {
        Body {
            text: first_line.to_string(),
            pending_blanks: 0,
        }
    }

    pub(crate) fn blank(&mut self) {
        self.pending_blanks += 1;
    }

    pub(crate) fn continuation(&mut self, line: &str) {
        for _ in 0..std::mem::take(&mut self.pending_blanks) {
            self.text.push('\n');
        }
        self.text.push('\n');
        self.text.push_str(line);
    }

    pub(crate) fn into_text(self) -> String {
        self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(token: &str) -> NaiveDate {
        parse_date(token).unwrap()
    }

    /// A list with the given counter and body, under a minimal comment.
    fn list(next_id: u32, body: &str) -> String {
        format!("// facts v1. Next ID: {next_id}\n{body}")
    }

    fn parse_errors(text: &str) -> Vec<String> {
        Facts::parse(text)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// The rendered list without its opening comment.
    fn rendered_body(facts: &Facts) -> String {
        facts.render().split_once('\n').unwrap().1.to_string()
    }

    #[test]
    fn parses_every_part_of_an_item() {
        let facts = Facts::parse(&list(
            46,
            "12 20261222 Garage door fixed on Dec 20.\n - it was the capacitor\n45 20261222 20270131 Dishwasher leaks\n",
        ))
        .unwrap();
        assert_eq!(facts.next_id(), 46);
        assert_eq!(
            facts.items(),
            [
                Item {
                    id: 12,
                    last_used: day("20261222"),
                    expiry: None,
                    text: "Garage door fixed on Dec 20.\n- it was the capacitor".to_string(),
                },
                Item {
                    id: 45,
                    last_used: day("20261222"),
                    expiry: Some(day("20270131")),
                    text: "Dishwasher leaks".to_string(),
                },
            ]
        );
    }

    #[test]
    fn renders_the_opening_comment_with_the_counter() {
        let facts = Facts::parse(&list(46, "")).unwrap();
        assert_eq!(
            facts.render(),
            "// facts v1. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: 46.\n"
        );
        assert_eq!(Facts::parse(&facts.render()).unwrap(), facts);
    }

    #[test]
    fn a_list_with_another_explanation_is_written_with_the_current_one() {
        let items = "1 20260101 a\n";
        let old = "// facts v1. Each item: ID, last-used date (YYYYMMDD), optional expiry date (good through that day, then review), text. Lines starting with a space continue the item above. Order means nothing. Next ID: 3. Edit with `graf facts apply` (see `graf facts --help`).";
        let facts = Facts::parse(&format!("{old}\n{items}")).unwrap();
        assert_eq!(facts, Facts::parse(&list(3, items)).unwrap());
        assert_eq!(
            facts.render(),
            format!(
                "// facts v1. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: 3.\n{items}"
            )
        );
    }

    #[test]
    fn item_and_continuation_lines_round_trip_exactly() {
        let body = "3 20261222 20261222 trailing spaces  \n    nested\n\n \tafter a blank line\n   \n1 20260101 inner  spaces → kb/a.md\n  - x \n2 20260101 2027013 seven digits\n4 20260101 202701311 nine digits\n";
        let facts = Facts::parse(&list(9, body)).unwrap();
        assert_eq!(rendered_body(&facts), body);
        assert_eq!(
            facts.items()[0].text,
            "trailing spaces  \n   nested\n\n\tafter a blank line\n  "
        );
    }

    #[test]
    fn blank_lines_are_kept_only_inside_an_item() {
        let facts = Facts::parse(
            "\n \n// facts v1. Next ID: 3\n\n1 20260101 a\n \n\n b\n\n \n2 20260101 c\n\n",
        )
        .unwrap();
        assert_eq!(
            rendered_body(&facts),
            "1 20260101 a\n\n\n b\n2 20260101 c\n"
        );
    }

    #[test]
    fn text_without_items_is_an_empty_list() {
        for text in ["", "\n", " \n\n"] {
            assert_eq!(Facts::parse(text).unwrap(), Facts::default(), "{text:?}");
        }
        assert_eq!(Facts::default().next_id(), 1);
        let used = Facts::parse("// facts v1. Next ID: 7").unwrap();
        assert_eq!((used.next_id(), used.items().len()), (7, 0));
    }

    #[test]
    fn a_final_newline_is_optional() {
        let with = Facts::parse(&list(2, "1 20260101 a\n")).unwrap();
        assert_eq!(Facts::parse(&list(2, "1 20260101 a")).unwrap(), with);
    }

    #[test]
    fn items_without_an_opening_comment_are_refused() {
        assert_eq!(
            parse_errors("\n1 20260101 a\n2 20260101 b\n"),
            [
                "line 2: no opening comment, so the next ID is unknown; add a first line \"// facts v1. Next ID: N\", with N above every ID ever used"
            ]
        );
    }

    #[test]
    fn the_opening_comment_needs_one_valid_counter() {
        let message = "line 1: the opening comment must contain \"Next ID: N\" exactly once";
        for comment in [
            "// facts v1.",
            "// facts v1. Next ID: ",
            "// facts v1. Next ID: x",
            "// facts v1. Next ID:5",
            "// facts v1. Next ID: 0",
            "// facts v1. Next ID: 05",
            "// facts v1. Next ID: 4294967296",
            "// facts v1. Next ID: 5. Next ID: 6",
        ] {
            assert_eq!(
                parse_errors(&format!("{comment}\n1 20260101 a\n")),
                [message],
                "{comment}"
            );
        }
    }

    #[test]
    fn the_counter_must_be_above_every_id() {
        assert_eq!(
            parse_errors(&list(5, "7 20260101 a\n5 20260101 b\n")),
            ["line 1: Next ID is 5, but item 7 exists; it must be at least 8"]
        );
    }

    #[test]
    fn each_faulty_item_line_has_its_own_message() {
        let id_message =
            |id: &str| format!("\"{id}\" is not an item ID (1 to 4294967294, no leading zeros)");
        let cases = [
            ("0 20260101 a", id_message("0")),
            ("01 20260101 a", id_message("01")),
            ("1. 20260101 a", id_message("1.")),
            ("4294967295 20260101 a", id_message("4294967295")),
            (
                "1 2026-01-01 a",
                "expected the item's date as YYYYMMDD after the ID, got \"2026-01-01\"".into(),
            ),
            (
                "1 20260231 a",
                "expected the item's date as YYYYMMDD after the ID, got \"20260231\"".into(),
            ),
            (
                "1  20260101 a",
                "expected the item's date as YYYYMMDD after the ID, got \"\"".into(),
            ),
            ("1 20260101 20270231 a", "20270231 is not a date".into()),
            ("1 20260101 00000000 a", "00000000 is not a date".into()),
            ("1 20260101", "no text".into()),
            ("1 20260101 ", "no text".into()),
            ("1 20260101 20270101", "no text".into()),
            (
                "1 20260101  a",
                "more than one space before the text".into(),
            ),
            (
                "1 20260101 20270101 20280101 a",
                "text cannot start with an 8-digit number; an expiry is followed by a space".into(),
            ),
            (
                "1 20260101 20270101\ta",
                "text cannot start with an 8-digit number; an expiry is followed by a space".into(),
            ),
            ("# House", "not an item: \"# House\"".into()),
            ("- a", "not an item: \"- a\"".into()),
            (
                "// facts v1. Next ID: 4",
                "only the first line can be a // comment".into(),
            ),
        ];
        for (line, message) in cases {
            assert_eq!(
                parse_errors(&list(9, &format!("{line}\n more\n"))),
                [format!("line 2: {message}")],
                "{line:?}"
            );
        }
    }

    #[test]
    fn all_faulty_lines_are_reported_in_order() {
        assert_eq!(
            parse_errors(&list(
                2,
                " stray\n1 20260101 a\n# House\n1 20260101 b\n5 20260101 c\n"
            )),
            [
                "line 1: Next ID is 2, but item 5 exists; it must be at least 6",
                "line 2: continuation line without an item above it",
                "line 4: not an item: \"# House\"",
                "line 5: item 1 is already on line 3",
            ]
        );
    }

    #[test]
    fn crlf_gives_one_error() {
        assert_eq!(
            parse_errors("// facts v1. Next ID: 3\n1 20260101 a\r\n2 20260101 b\r\n"),
            ["line 2: carriage return; end lines with a plain newline"]
        );
    }

    #[test]
    fn long_lines_are_shortened_in_errors() {
        let line = "é".repeat(50);
        assert_eq!(
            parse_errors(&line),
            [format!("line 1: not an item: \"{}...\"", "é".repeat(40))]
        );
    }

    #[test]
    fn expiry_day_is_still_good() {
        let facts = Facts::parse(&list(2, "1 20260101 20260105 a\n")).unwrap();
        assert!(!facts.items()[0].expired_on(day("20260105")));
        assert!(facts.items()[0].expired_on(day("20260106")));
    }

    #[test]
    fn the_size_is_the_characters_of_the_items_lines() {
        assert_eq!(Facts::default().chars(), 0);
        assert_eq!(Facts::parse(&list(7, "")).unwrap().chars(), 0);
        let body = "1 20260101 ééé → x\n\n  - ü\n2 20260101 20270101 b\n";
        let facts = Facts::parse(&list(3, body)).unwrap();
        assert_eq!(facts.chars(), body.chars().count());
        assert_ne!(facts.chars(), body.len());
    }

    #[test]
    fn a_list_in_another_version_gives_one_error() {
        for (comment, version) in [
            ("// facts v2. Next ID: 3", "2"),
            ("// facts v2", "2"),
            ("// facts v10 anything", "10"),
            ("// facts v99999999999999999999.", "99999999999999999999"),
        ] {
            assert_eq!(
                parse_errors(&format!("\n{comment}\n# House\n1 x\r\n1 y\n")),
                [format!(
                    "line 2: the list is in facts format v{version}, and this program reads only v1; leave the list as it is and update the program"
                )],
                "{comment}"
            );
        }
    }

    #[test]
    fn the_opening_comment_needs_a_version() {
        let message = "line 1: the opening comment must start with \"// facts v1.\"";
        for start in [
            "//",
            "// Each item: ID, text.",
            "// facts",
            "// facts 1.",
            "// facts v",
            "// facts v 1.",
            "// facts v0.",
            "// facts v01.",
            "// facts v1.0",
            "// facts v1..",
            "// facts vx.",
            "// Facts v1.",
            "//facts v1.",
            "//  facts v1.",
        ] {
            assert_eq!(
                parse_errors(&format!("{start} Next ID: 3\n1 20260101 a\n# House\n")),
                [message, "line 3: not an item: \"# House\""],
                "{start}"
            );
        }
        assert_eq!(
            parse_errors("// my list\n1 20260101 a\n"),
            [
                message,
                "line 1: the opening comment must contain \"Next ID: N\" exactly once"
            ]
        );
    }

    #[test]
    fn the_dot_after_the_version_is_optional() {
        let facts = Facts::parse("// facts v1 Next ID: 3\n1 20260101 a\n").unwrap();
        assert_eq!(facts, Facts::parse(&list(3, "1 20260101 a\n")).unwrap());
    }

    #[test]
    fn an_expiry_can_be_before_the_last_used_date() {
        let body = "1 20260102 20260101 a\n";
        let facts = Facts::parse(&list(2, body)).unwrap();
        assert_eq!(facts.items()[0].expiry, Some(day("20260101")));
        assert_eq!(rendered_body(&facts), body);
    }
}
