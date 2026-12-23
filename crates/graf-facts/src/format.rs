//! The list format: types, parsing and rendering.

use std::collections::HashMap;
use std::fmt;

use chrono::NaiveDate;

/// First line of every list. `{next_id}` stands for the ID counter.
// TODO(facts-brenn-managed-file): names `graf facts apply` as the way to edit.
const OPENING_COMMENT: &str = "// Each item: ID, as-of date (YYYYMMDD, last written or confirmed true), optional expiry date (good through that day, then review), text. Lines starting with a space continue the item above. Order means nothing. Next ID: {next_id}. Edit with `graf facts apply` (see `graf facts --help`).";

const NEXT_ID_LABEL: &str = "Next ID:";

/// One fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u32,
    /// When the item was last written or confirmed true.
    pub date: NaiveDate,
    /// Last day on which the item is still good.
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
        write!(f, "{} {} ", self.id, format_date(self.date))?;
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

/// A valid list. IDs are unique and below `next_id`, no item expires before
/// its own date, and every text can be written and read back unchanged.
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
    /// non-blank line is an empty list.
    pub fn parse(text: &str) -> Result<Facts, Vec<LineError>> {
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
        let mut out = OPENING_COMMENT.replace("{next_id}", &self.next_id.to_string());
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

    /// Estimated model tokens for the rendered list, at 3.1 characters each.
    pub fn approx_tokens(&self) -> usize {
        (self.render().chars().count() * 10).div_ceil(31)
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
    /// when the comment is faulty.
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
                    "no opening comment, so the next ID is unknown; add a first line \
                     \"// Next ID: N\", with N above every ID ever used",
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
    let date = parse_date(date_token).ok_or_else(|| {
        format!(
            "expected the item's date as YYYYMMDD after the ID, got \"{}\"",
            excerpt(date_token)
        )
    })?;

    let (token, after) = split_token(rest);
    let (expiry, text) = if is_eight_digits(token) {
        let expiry = parse_date(token).ok_or_else(|| format!("{token} is not a date"))?;
        if expiry < date {
            return Err(format!(
                "expiry {token} is before the item's date {date_token}"
            ));
        }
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
        date,
        expiry,
        text: text.to_string(),
    })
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
        format!("// Next ID: {next_id}\n{body}")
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
                    date: day("20261222"),
                    expiry: None,
                    text: "Garage door fixed on Dec 20.\n- it was the capacitor".to_string(),
                },
                Item {
                    id: 45,
                    date: day("20261222"),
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
            "// Each item: ID, as-of date (YYYYMMDD, last written or confirmed true), optional expiry date (good through that day, then review), text. Lines starting with a space continue the item above. Order means nothing. Next ID: 46. Edit with `graf facts apply` (see `graf facts --help`).\n"
        );
        assert_eq!(Facts::parse(&facts.render()).unwrap(), facts);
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
        let facts =
            Facts::parse("\n \n// Next ID: 3\n\n1 20260101 a\n \n\n b\n\n \n2 20260101 c\n\n")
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
        let used = Facts::parse("// Next ID: 7").unwrap();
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
                "line 2: no opening comment, so the next ID is unknown; add a first line \"// Next ID: N\", with N above every ID ever used"
            ]
        );
    }

    #[test]
    fn the_opening_comment_needs_one_valid_counter() {
        let message = "line 1: the opening comment must contain \"Next ID: N\" exactly once";
        for comment in [
            "// facts",
            "// Next ID: ",
            "// Next ID: x",
            "// Next ID:5",
            "// Next ID: 0",
            "// Next ID: 05",
            "// Next ID: 4294967296",
            "// Next ID: 5. Next ID: 6",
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
            (
                "1 20260102 20260101 a",
                "expiry 20260101 is before the item's date 20260102".into(),
            ),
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
                "// Next ID: 4",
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
            parse_errors("// Next ID: 3\n1 20260101 a\r\n2 20260101 b\r\n"),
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
    fn token_estimate_counts_characters_of_the_whole_list() {
        let empty = Facts::default().render().chars().count();
        let text = "é".repeat(310);
        let facts = Facts::parse(&list(2, &format!("1 20260101 {text}\n"))).unwrap();
        // The item adds its text, "1 20260101 " and a newline.
        let expected = (empty + 310 + 12) as f64 / 3.1;
        assert!((facts.approx_tokens() as f64 - expected).abs() < 1.0);
    }
}
