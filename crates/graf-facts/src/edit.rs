//! Batches of edits: the grammar, applying one, and renumbering.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;

use chrono::{Datelike, NaiveDate};

use crate::format::{
    Body, Facts, Item, Line, LineError, check_text_start, excerpt, find_carriage_return,
    format_date, is_eight_digits, numbered_lines, parse_date, parse_id, split_token,
};

/// The edit syntax, as shown to whoever writes a batch.
pub const EDIT_SYNTAX: &str = "\
+ TEXT               add an item
+ EXPIRY TEXT        add an item with an expiry
= ID TEXT            replace the text; the expiry stays
= ID EXPIRY          replace the expiry; the text stays
= ID EXPIRY TEXT     replace both
! ID...              used in this session: set the last-used date to today
- ID...              delete

More lines of TEXT each start with one space, which is not part of the text.
EXPIRY is YYYYMMDD, the last day the item holds; 00000000 removes it.
An item's first date is its last-used date, not an expiry: + sets it, = leaves it.
If it matters when a fact was true, say so in its text.
An ID can be in a ! line and also in one = or - line.
IDs and \"Next ID\" are kept by the tool.
";

/// Written in place of an expiry to remove it.
const NO_EXPIRY: &str = "00000000";

/// What one edit did to one item. Displays as one line of output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub id: u32,
    pub kind: ChangeKind,
    /// The day of the edit: the last-used date that `+` and `!` set, and what
    /// tells an expiry in the future from others.
    pub today: NaiveDate,
    /// The start of the item's text: the new text, or the deleted one.
    pub summary: String,
}

/// The effect of an edit, with the values it set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    Added {
        expiry: Option<NaiveDate>,
        lines: usize,
    },
    /// At least one of the two is `Some`.
    Replaced {
        /// The new expiry, if it changed; `Some(None)` if it was removed.
        expiry: Option<Option<NaiveDate>>,
        /// The new number of text lines, if the text changed.
        lines: Option<usize>,
    },
    /// A `=` that gave the values the item already had.
    Unchanged,
    /// The last-used date is now [`Change::today`].
    Used,
    Deleted,
}

impl Change {
    /// Whether [`Change::today`] had a part in the edit or its description: as
    /// the item's last-used date, or in how a new expiry is worded.
    pub fn uses_today(&self) -> bool {
        matches!(
            self.kind,
            ChangeKind::Added { .. }
                | ChangeKind::Used
                | ChangeKind::Replaced {
                    expiry: Some(Some(_)),
                    ..
                }
        )
    }

    fn describe_expiry(&self, expiry: NaiveDate) -> String {
        let date = format_date(expiry);
        match expiry.cmp(&self.today) {
            Ordering::Less => format!("expired {date}"),
            Ordering::Equal => format!("expires today ({date})"),
            Ordering::Greater => format!("expires {date}"),
        }
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id;
        match &self.kind {
            ChangeKind::Added { expiry, lines } => {
                write!(f, "+{id} ")?;
                if let Some(expiry) = expiry {
                    write!(f, "{}, ", self.describe_expiry(*expiry))?;
                }
                write!(f, "{}", count_lines(*lines))?;
            }
            ChangeKind::Replaced { expiry, lines } => {
                let expiry = expiry.map(|expiry| match expiry {
                    Some(expiry) => format!("now {}", self.describe_expiry(expiry)),
                    None => "now has no expiry".to_string(),
                });
                let text = lines.map(|lines| format!("text now {}", count_lines(lines)));
                let parts: Vec<String> = expiry.into_iter().chain(text).collect();
                write!(f, "={id} {}", parts.join(", "))?;
            }
            ChangeKind::Unchanged => write!(f, "={id} unchanged")?,
            ChangeKind::Used => write!(f, "!{id} used {}", format_date(self.today))?,
            ChangeKind::Deleted => write!(f, "-{id} deleted")?,
        }
        write!(f, ": {}", self.summary)
    }
}

fn count_lines(lines: usize) -> String {
    let plural = if lines == 1 { "" } else { "s" };
    format!("{lines} line{plural}")
}

/// The first line's first 8 words, at most 60 characters in all, ending in
/// `...` if anything was left out.
pub fn summarize(text: &str) -> String {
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

/// A new expiry as given in an edit; `Expiry(None)` removes it.
#[derive(Clone, Copy)]
struct Expiry(Option<NaiveDate>);

/// A checked edit of one item.
enum Edit {
    Add {
        expiry: Option<NaiveDate>,
        text: Body,
    },
    Replace {
        id: u32,
        expiry: Option<Expiry>,
        text: Option<Body>,
    },
    Use {
        id: u32,
    },
    Delete {
        id: u32,
    },
}

impl Edit {
    fn text_mut(&mut self) -> Option<&mut Body> {
        match self {
            Edit::Add { text, .. } => Some(text),
            Edit::Replace { text, .. } => text.as_mut(),
            Edit::Use { .. } | Edit::Delete { .. } => None,
        }
    }
}

/// Reads a batch against the list it will be applied to.
struct Reader<'a> {
    facts: &'a Facts,
    edits: Vec<Edit>,
    errors: Vec<LineError>,
    /// Line on which each existing ID was first replaced or deleted.
    edited: HashMap<u32, usize>,
    added: u32,
    /// Whether continuation lines belong to something already reported.
    skipping: bool,
}

impl Reader<'_> {
    fn line(&mut self, number: usize, line: &str) {
        match Line::classify(line) {
            Line::Blank => {
                if let Some(text) = self.open_text() {
                    text.blank();
                }
            }
            Line::Continuation(more) => {
                if self.skipping {
                    return;
                }
                match self.open_text() {
                    Some(text) => text.continuation(more),
                    None => self.reject(number, "continuation line without item text above it"),
                }
            }
            Line::Other(line) => {
                self.skipping = false;
                if let Err(message) = self.edit_line(number, line) {
                    self.reject(number, message);
                }
            }
        }
    }

    /// The text that a continuation line would extend.
    fn open_text(&mut self) -> Option<&mut Body> {
        if self.skipping {
            return None;
        }
        self.edits.last_mut().and_then(Edit::text_mut)
    }

    fn reject(&mut self, number: usize, message: impl Into<String>) {
        self.skipping = true;
        self.errors.push(LineError::at(number, message));
    }

    fn edit_line(&mut self, number: usize, line: &str) -> Result<(), String> {
        let rest = |operator: char| {
            line.strip_prefix(operator)
                .map(|rest| rest.trim_matches(' '))
        };
        if let Some(rest) = rest('+') {
            self.add(rest)
        } else if let Some(rest) = rest('=') {
            self.replace(number, rest)
        } else if let Some(rest) = rest('!') {
            self.each_id(number, rest, |reader, token| {
                let id = reader.existing(token)?;
                reader.edits.push(Edit::Use { id });
                Ok(())
            })
        } else if let Some(rest) = rest('-') {
            self.each_id(number, rest, |reader, token| {
                let id = reader.claim(number, token)?;
                reader.edits.push(Edit::Delete { id });
                Ok(())
            })
        } else {
            Err(format!(
                "not an edit: \"{}\"; more lines of text start with a space",
                excerpt(line)
            ))
        }
    }

    fn add(&mut self, rest: &str) -> Result<(), String> {
        let (expiry, text) = expiry_and_text(rest)?;
        let text = text.ok_or("no text")?;
        // The counter must stay representable after the item takes its ID.
        if self.added >= u32::MAX - self.facts.next_id {
            return Err("no item IDs left; run `graf facts renumber`".to_string());
        }
        self.added += 1;
        self.edits.push(Edit::Add {
            expiry: expiry.and_then(|Expiry(date)| date),
            text,
        });
        Ok(())
    }

    fn replace(&mut self, number: usize, rest: &str) -> Result<(), String> {
        let (token, rest) = split_token(rest);
        if !is_number(token) {
            return Err(format!("expected an item ID, got \"{}\"", excerpt(token)));
        }
        let id = self.claim(number, token)?;
        let (expiry, text) = expiry_and_text(rest.trim_start_matches(' '))?;
        if expiry.is_none() && text.is_none() {
            return Err(format!("\"= {id}\" gives no new expiry or text"));
        }
        self.edits.push(Edit::Replace { id, expiry, text });
        Ok(())
    }

    /// Runs `edit` for each ID, reporting each faulty one separately.
    fn each_id(
        &mut self,
        number: usize,
        rest: &str,
        edit: impl Fn(&mut Self, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let tokens: Vec<&str> = rest.split(' ').filter(|token| !token.is_empty()).collect();
        if tokens.is_empty() || !tokens.iter().all(|token| is_number(token)) {
            return Err(format!("expected only item IDs, got \"{}\"", excerpt(rest)));
        }
        for token in tokens {
            if let Err(message) = edit(self, token) {
                self.reject(number, message);
            }
        }
        Ok(())
    }

    fn existing(&self, token: &str) -> Result<u32, String> {
        parse_id(token)
            .filter(|id| self.facts.items.iter().any(|item| item.id == *id))
            .ok_or_else(|| format!("no item {}", excerpt(token)))
    }

    /// Resolves an ID to replace or delete, which a batch may do only once.
    fn claim(&mut self, number: usize, token: &str) -> Result<u32, String> {
        let id = self.existing(token)?;
        if let Some(first) = self.edited.get(&id) {
            return Err(format!("item {id} is already edited on line {first}"));
        }
        self.edited.insert(id, number);
        Ok(id)
    }
}

/// Leaves out the `!` edits without an effect of their own: repeated ones, and
/// those of items that the batch deletes.
fn without_idle_marks(mut edits: Vec<Edit>) -> Vec<Edit> {
    let mut done: HashSet<u32> = edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::Delete { id } => Some(*id),
            _ => None,
        })
        .collect();
    edits.retain(|edit| match edit {
        Edit::Use { id } => done.insert(*id),
        _ => true,
    });
    edits
}

/// Splits an expiry, a text or both, without spaces at either end.
fn expiry_and_text(rest: &str) -> Result<(Option<Expiry>, Option<Body>), String> {
    let (token, after) = split_token(rest);
    if let Some(digits) = bracketed_digits(token) {
        return Err(format!("write the expiry without the brackets: {digits}"));
    }
    let (expiry, text) = if is_eight_digits(token) {
        let text = after.trim_start_matches(' ');
        if is_eight_digits(split_token(text).0) {
            return Err("give only the expiry; the last-used date is kept by the tool".to_string());
        }
        (Some(parse_expiry(token)?), text)
    } else {
        (None, rest)
    };
    check_text_start(text)?;
    Ok((expiry, (!text.is_empty()).then(|| Body::new(text))))
}

fn parse_expiry(token: &str) -> Result<Expiry, String> {
    if token == NO_EXPIRY {
        return Ok(Expiry(None));
    }
    let date = parse_date(token).ok_or_else(|| format!("{token} is not a date"))?;
    Ok(Expiry(Some(date)))
}

/// The digits of an expiry typed in square brackets.
fn bracketed_digits(token: &str) -> Option<&str> {
    let inner = token.strip_prefix('[')?.strip_suffix(']')?;
    is_eight_digits(inner).then_some(inner)
}

fn is_number(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit())
}

impl Facts {
    /// Applies a batch written in [`EDIT_SYNTAX`], completely or not at all.
    /// `today` becomes the last-used date of every item added or marked as used.
    pub fn apply(
        &self,
        ops: &str,
        today: NaiveDate,
    ) -> Result<(Facts, Vec<Change>), Vec<LineError>> {
        if !(0..=9999).contains(&today.year()) {
            return Err(vec![LineError::general(format!(
                "today ({today}) does not fit YYYYMMDD"
            ))]);
        }
        if let Some(error) = find_carriage_return(ops) {
            return Err(vec![error]);
        }

        let mut reader = Reader {
            facts: self,
            edits: Vec::new(),
            errors: Vec::new(),
            edited: HashMap::new(),
            added: 0,
            skipping: false,
        };
        for (number, line) in numbered_lines(ops) {
            reader.line(number, line);
        }
        let Reader { edits, errors, .. } = reader;
        if !errors.is_empty() {
            return Err(errors);
        }
        if edits.is_empty() {
            return Err(vec![LineError::general("no edits given")]);
        }

        let mut facts = self.clone();
        let changes = without_idle_marks(edits)
            .into_iter()
            .map(|edit| facts.make(edit, today))
            .collect();
        Ok((facts, changes))
    }

    /// Carries out an edit that [`Reader`] accepted.
    fn make(&mut self, edit: Edit, today: NaiveDate) -> Change {
        match edit {
            Edit::Add { expiry, text } => {
                let id = self.next_id;
                self.next_id += 1;
                let text = text.into_text();
                let change = Change {
                    id,
                    kind: ChangeKind::Added {
                        expiry,
                        lines: text.split('\n').count(),
                    },
                    today,
                    summary: summarize(&text),
                };
                self.items.push(Item {
                    id,
                    last_used: today,
                    expiry,
                    text,
                });
                change
            }
            Edit::Replace { id, expiry, text } => {
                let index = self.index_of(id);
                let item = &mut self.items[index];
                let new_expiry = expiry
                    .map(|Expiry(date)| date)
                    .filter(|date| *date != item.expiry);
                if let Some(date) = new_expiry {
                    item.expiry = date;
                }
                let new_text = text.map(Body::into_text).filter(|text| *text != item.text);
                let lines = new_text.as_ref().map(|text| text.split('\n').count());
                if let Some(text) = new_text {
                    item.text = text;
                }
                let kind = if new_expiry.is_none() && lines.is_none() {
                    ChangeKind::Unchanged
                } else {
                    ChangeKind::Replaced {
                        expiry: new_expiry,
                        lines,
                    }
                };
                Change {
                    id,
                    kind,
                    today,
                    summary: summarize(&item.text),
                }
            }
            Edit::Use { id } => {
                let index = self.index_of(id);
                self.items[index].last_used = today;
                Change {
                    id,
                    kind: ChangeKind::Used,
                    today,
                    summary: summarize(&self.items[index].text),
                }
            }
            Edit::Delete { id } => {
                let index = self.index_of(id);
                let item = self.items.remove(index);
                Change {
                    id,
                    kind: ChangeKind::Deleted,
                    today,
                    summary: summarize(&item.text),
                }
            }
        }
    }

    fn index_of(&self, id: u32) -> usize {
        self.items
            .iter()
            .position(|item| item.id == id)
            .expect("the batch was checked against this list, and a deleted item has no other edit")
    }

    /// The same items with IDs from 1 in list order, and the counter reset.
    /// IDs in copies read earlier then name the wrong items.
    pub fn renumber(&self) -> Facts {
        let mut next_id = 1;
        let items = self
            .items
            .iter()
            .map(|item| {
                let id = next_id;
                next_id += 1;
                Item { id, ..item.clone() }
            })
            .collect();
        Facts { next_id, items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: &str = "20261222";

    const LIST: &str = "\
// facts v1. Next ID: 45
12 20261201 20270115 Garage door sticks in the cold.
 - remote battery replaced, no help
 - next: capacitor
40 20261103 20261215 Furnace filters: one box arrived crushed, replacement promised
18 20260930 Wifi for guests is \"birchhouse\", password on the fridge
7 20261128 Dana is staying with us from Dec 27 to Jan 3
26 20261105 20261222 Olive gets the new kibble, half portions
";

    const YAML: &str = "\
alias: Porch light
trigger:
  - platform: sun
    event: sunset
    offset: \"-00:15:00\"
action:
  - service: light.turn_on
    target:
      entity_id: light.porch
    data:
      brightness_pct: 40";

    const PYTHON: &str = "\
def due(items, today):
    out = []
    for i in items:
        if i.expiry and i.expiry < today:
            out.append(i)

    return sorted(out, key=lambda i: i.expiry)";

    const PROSE: &str = "\
Kitchen repaint is on hold. We both liked the pale green but not at that price, and the trim would have to be redone as well.

3 painters came to look. Only the second one mentioned the damp patch behind the fridge, so he is the one to call back.

Nothing should be booked before the damp is looked at.";

    fn day(token: &str) -> NaiveDate {
        parse_date(token).unwrap()
    }

    fn sample() -> Facts {
        Facts::parse(LIST).unwrap()
    }

    /// Applies to the sample, checking that the result can be read back.
    fn apply(ops: &str) -> (Facts, Vec<String>) {
        let (facts, changes) = sample().apply(ops, day(TODAY)).unwrap();
        assert_eq!(Facts::parse(&facts.render()).unwrap(), facts);
        (facts, changes.iter().map(ToString::to_string).collect())
    }

    fn rejections(ops: &str) -> Vec<String> {
        let errors = sample().apply(ops, day(TODAY)).unwrap_err();
        errors.iter().map(ToString::to_string).collect()
    }

    fn item(facts: &Facts, id: u32) -> &Item {
        facts.items().iter().find(|item| item.id == id).unwrap()
    }

    /// The lines that put `text` in an edit, with blank lines as `blank`.
    fn as_edit(text: &str, blank: &str) -> String {
        text.split('\n')
            .map(|line| match line {
                "" => format!("{blank}\n"),
                line => format!(" {line}\n"),
            })
            .collect()
    }

    #[test]
    fn a_batch_of_every_operation() {
        let (facts, output) = apply(
            "+ 20270131 Dishwasher leaks on the long cycle; Sam can come Jan 5\n\
             = 12 00000000 Garage door fixed on Dec 20.\n - it was the capacitor\n - spare in the cabinet\n\
             - 40\n\
             ! 18 7\n\
             = 26 20270401\n\
             + Deck rebuild\n",
        );
        assert_eq!(
            output,
            [
                "+45 expires 20270131, 1 line: Dishwasher leaks on the long cycle; Sam can...",
                "=12 now has no expiry, text now 3 lines: Garage door fixed on Dec 20....",
                "-40 deleted: Furnace filters: one box arrived crushed, replacement pro...",
                "!18 used 20261222: Wifi for guests is \"birchhouse\", password on the...",
                "!7 used 20261222: Dana is staying with us from Dec 27...",
                "=26 now expires 20270401: Olive gets the new kibble, half portions",
                "+46 1 line: Deck rebuild",
            ]
        );
        assert_eq!(
            facts.render().split_once('\n').unwrap().1,
            "\
12 20261201 Garage door fixed on Dec 20.
 - it was the capacitor
 - spare in the cabinet
18 20261222 Wifi for guests is \"birchhouse\", password on the fridge
7 20261222 Dana is staying with us from Dec 27 to Jan 3
26 20261105 20270401 Olive gets the new kibble, half portions
45 20261222 20270131 Dishwasher leaks on the long cycle; Sam can come Jan 5
46 20261222 Deck rebuild
"
        );
        assert_eq!(facts.next_id(), 47);
    }

    #[test]
    fn replacing_one_part_keeps_the_other() {
        let (facts, output) = apply("= 12 20270301\n= 26 Kibble is permanent\n");
        assert_eq!(item(&facts, 12).text, item(&sample(), 12).text);
        assert_eq!(item(&facts, 12).expiry, Some(day("20270301")));
        assert_eq!(item(&facts, 26).expiry, Some(day("20261222")));
        assert_eq!(
            output,
            [
                "=12 now expires 20270301: Garage door sticks in the cold....",
                "=26 text now 1 line: Kibble is permanent",
            ]
        );
    }

    #[test]
    fn replacing_with_the_values_already_there_changes_nothing() {
        let (facts, output) =
            apply("= 18 00000000\n= 7 Dana is staying with us from Dec 27 to Jan 3\n");
        assert_eq!(
            output,
            [
                "=18 unchanged: Wifi for guests is \"birchhouse\", password on the...",
                "=7 unchanged: Dana is staying with us from Dec 27...",
            ]
        );
        assert_eq!(facts, sample());
        let (_, output) = apply("= 12 20270115 Garage door\n");
        assert_eq!(output, ["=12 text now 1 line: Garage door"]);
    }

    #[test]
    fn spacing_between_tokens_is_free() {
        let (facts, _) =
            apply("+20270131   Leak  \n=  12   00000000   Fixed  it \n!18   7\n-  40 \n");
        assert_eq!(item(&facts, 45).text, "Leak");
        assert_eq!(item(&facts, 45).expiry, Some(day("20270131")));
        assert_eq!(item(&facts, 12).text, "Fixed  it");
        assert_eq!(item(&facts, 18).last_used, day(TODAY));
    }

    #[test]
    fn removing_an_expiry_while_adding_is_harmless() {
        let (facts, output) = apply("+ 00000000 Leak\n");
        assert_eq!(item(&facts, 45).expiry, None);
        assert_eq!(output, ["+45 1 line: Leak"]);
    }

    #[test]
    fn multi_line_texts_are_stored_exactly() {
        for blank in ["", " "] {
            let ops = format!(
                "+ Porch light config:\n{}+ Overdue filter function:\n{}\n+ {}",
                as_edit(YAML, blank),
                as_edit(PYTHON, blank),
                as_edit(PROSE, blank).trim_start(),
            );
            let (facts, output) = apply(&ops);
            let reread = Facts::parse(&facts.render()).unwrap();
            assert_eq!(
                item(&reread, 45).text,
                format!("Porch light config:\n{YAML}")
            );
            assert_eq!(
                item(&reread, 46).text,
                format!("Overdue filter function:\n{PYTHON}")
            );
            assert_eq!(item(&reread, 47).text, PROSE);
            assert_eq!(
                output,
                [
                    "+45 12 lines: Porch light config:...",
                    "+46 8 lines: Overdue filter function:...",
                    "+47 5 lines: Kitchen repaint is on hold. We both liked...",
                ]
            );
        }
    }

    #[test]
    fn untouched_items_and_the_original_do_not_change() {
        let before = sample();
        let (after, _) = apply("- 40\n+ New\n");
        for id in [12, 18, 7, 26] {
            assert_eq!(item(&after, id), item(&before, id));
        }
        assert_eq!(before, sample());
    }

    #[test]
    fn deleted_ids_are_never_reused() {
        let (facts, _) = sample().apply("+ a\n", day(TODAY)).unwrap();
        let (facts, _) = facts.apply("- 45\n", day(TODAY)).unwrap();
        let (facts, changes) = Facts::parse(&facts.render())
            .unwrap()
            .apply("+ b\n", day(TODAY))
            .unwrap();
        assert_eq!(changes[0].id, 46);
        assert_eq!(facts.next_id(), 47);
    }

    #[test]
    fn an_expired_item_can_be_reworded_and_marked_as_used() {
        let (facts, output) = apply("= 40 Filters arrived\n! 40\n");
        let expected = Item {
            id: 40,
            last_used: day(TODAY),
            expiry: Some(day("20261215")),
            text: "Filters arrived".to_string(),
        };
        assert_eq!(item(&facts, 40), &expected);
        assert_eq!(
            output,
            [
                "=40 text now 1 line: Filters arrived",
                "!40 used 20261222: Filters arrived",
            ]
        );
    }

    #[test]
    fn an_expiry_that_is_not_in_the_future_is_set_and_named() {
        // 20260930 is the last-used date of item 18.
        let (facts, output) = apply(
            "+ 20261222 a\n+ 20261221 b\n+ 20261223 c\n\
             = 18 20260930\n= 7 20261222\n= 12 20260612 d\n= 26 20261221 e\n",
        );
        assert_eq!(
            output,
            [
                "+45 expires today (20261222), 1 line: a",
                "+46 expired 20261221, 1 line: b",
                "+47 expires 20261223, 1 line: c",
                "=18 now expired 20260930: Wifi for guests is \"birchhouse\", password on the...",
                "=7 now expires today (20261222): Dana is staying with us from Dec 27...",
                "=12 now expired 20260612, text now 1 line: d",
                "=26 now expired 20261221, text now 1 line: e",
            ]
        );
        assert_eq!(item(&facts, 18).expiry, Some(day("20260930")));
        assert_eq!(item(&facts, 45).expiry, Some(day("20261222")));
    }

    #[test]
    fn each_kind_of_faulty_edit_has_its_own_message() {
        let cases = [
            (
                "+ 20261222 20270131 Leak",
                "give only the expiry; the last-used date is kept by the tool",
            ),
            (
                "= 12 20270131 20270201",
                "give only the expiry; the last-used date is kept by the tool",
            ),
            ("+ 20270231 Leak", "20270231 is not a date"),
            (
                "+ 20270131\tLeak",
                "text cannot start with an 8-digit number; an expiry is followed by a space",
            ),
            (
                "= 7 \t20270131 Leak",
                "text cannot start with an 8-digit number; an expiry is followed by a space",
            ),
            (
                "+ [20270110] Leak",
                "write the expiry without the brackets: 20270110",
            ),
            (
                "= 12 [20270110]",
                "write the expiry without the brackets: 20270110",
            ),
            (
                "= 12 [00000000] Leak",
                "write the expiry without the brackets: 00000000",
            ),
            ("+", "no text"),
            ("+ 20270131", "no text"),
            ("= 7", "\"= 7\" gives no new expiry or text"),
            ("= 99 Text", "no item 99"),
            ("- 99", "no item 99"),
            ("- 99999999999", "no item 99999999999"),
            ("! 012", "no item 012"),
            ("=", "expected an item ID, got \"\""),
            ("= door Fixed", "expected an item ID, got \"door\""),
            ("!", "expected only item IDs, got \"\""),
            (
                "- ladder is in the shed",
                "expected only item IDs, got \"ladder is in the shed\"",
            ),
            ("! 7, 18", "expected only item IDs, got \"7, 18\""),
            (
                "# House",
                "not an edit: \"# House\"; more lines of text start with a space",
            ),
            (
                "12 20261222 Fixed",
                "not an edit: \"12 20261222 Fixed\"; more lines of text start with a space",
            ),
        ];
        for (ops, message) in cases {
            let ops = format!("{ops}\n more\n\n and more\n");
            assert_eq!(rejections(&ops), [format!("line 1: {message}")], "{ops:?}");
        }
    }

    #[test]
    fn the_syntax_shows_nothing_in_square_brackets() {
        assert!(!EDIT_SYNTAX.contains('['));
    }

    #[test]
    fn other_text_in_brackets_is_text() {
        let (facts, _) = apply("+ [draft] Leak\n= 12 [2027] Leak\n");
        assert_eq!(facts.items().last().unwrap().text, "[draft] Leak");
        assert_eq!(item(&facts, 12).text, "[2027] Leak");
    }

    #[test]
    fn an_id_can_be_replaced_or_deleted_only_once() {
        assert_eq!(
            rejections("- 12\n= 12 Fixed\n! 18\n= 18 a\n= 18 b\n- 7 7\n"),
            [
                "line 2: item 12 is already edited on line 1",
                "line 5: item 18 is already edited on line 4",
                "line 6: item 7 is already edited on line 6",
            ]
        );
    }

    #[test]
    fn an_item_can_be_replaced_and_marked_as_used() {
        let used = "!18 used 20261222: ";
        for (ops, mark) in [("= 18 New\n! 18\n", 1), ("! 18\n= 18 New\n", 0)] {
            let (facts, output) = apply(ops);
            assert_eq!(item(&facts, 18).text, "New");
            assert_eq!(item(&facts, 18).last_used, day(TODAY));
            assert_eq!(output.len(), 2, "{output:?}");
            assert!(output[mark].starts_with(used), "{output:?}");
            assert_eq!(output[1 - mark], "=18 text now 1 line: New");
        }
    }

    #[test]
    fn deleting_an_item_makes_its_mark_pointless() {
        for ops in ["- 18\n! 7 18\n", "! 18 7\n- 18\n"] {
            let (facts, output) = apply(ops);
            assert!(facts.items().iter().all(|item| item.id != 18));
            assert_eq!(output.len(), 2, "{output:?}");
            for start in ["-18 deleted: ", "!7 used "] {
                assert!(output.iter().any(|line| line.starts_with(start)));
            }
        }
    }

    #[test]
    fn marking_an_item_twice_counts_once() {
        let (_, output) = apply("! 18 7 18\n! 7\n");
        let ids: Vec<&str> = output
            .iter()
            .map(|line| line.split_once(' ').unwrap().0)
            .collect();
        assert_eq!(ids, ["!18", "!7"]);
    }

    #[test]
    fn a_repeated_mark_still_ends_the_text_above_it() {
        assert_eq!(
            rejections("! 18\n= 18 New\n! 18\n more\n"),
            ["line 4: continuation line without item text above it"]
        );
    }

    #[test]
    fn a_mark_can_set_an_earlier_date() {
        let (facts, _) = sample().apply("! 12\n", day("20260101")).unwrap();
        assert_eq!(item(&facts, 12).last_used, day("20260101"));
    }

    #[test]
    fn continuation_lines_need_text_above() {
        let message = "continuation line without item text above it";
        assert_eq!(
            rejections(" stray\n more\n"),
            [format!("line 1: {message}")]
        );
        for edit in ["! 18", "- 18", "= 18 20270101"] {
            assert_eq!(
                rejections(&format!("{edit}\n\n stray\n more\n")),
                [format!("line 3: {message}")],
                "{edit}"
            );
        }
    }

    #[test]
    fn all_faulty_edits_are_reported_together() {
        assert_eq!(
            rejections(
                "+ fine\n! 98 7\n- 40\n+ 20261222 20270131 Leak\n - detail\nladder\n= 40 x\n"
            ),
            [
                "line 2: no item 98",
                "line 4: give only the expiry; the last-used date is kept by the tool",
                "line 6: not an edit: \"ladder\"; more lines of text start with a space",
                "line 7: item 40 is already edited on line 3",
            ]
        );
    }

    #[test]
    fn carriage_returns_give_one_error() {
        let message = "line 2: carriage return; end lines with a plain newline";
        assert_eq!(rejections("! 18\n- 40\r\n= 7\r\n"), [message]);
        assert_eq!(rejections("! 18\n+ a\rb\nnonsense\n"), [message]);
    }

    #[test]
    fn an_empty_batch_is_rejected() {
        for ops in ["", "\n \n"] {
            assert_eq!(rejections(ops), ["no edits given"]);
        }
    }

    #[test]
    fn ids_run_out_before_the_counter_overflows() {
        let full = Facts::parse("// facts v1. Next ID: 4294967294\n").unwrap();
        let (facts, changes) = full.apply("+ last\n", day(TODAY)).unwrap();
        assert_eq!((changes[0].id, facts.next_id()), (u32::MAX - 1, u32::MAX));
        assert_eq!(Facts::parse(&facts.render()).unwrap(), facts);
        assert_eq!(
            full.apply("+ last\n+ one too many\n", day(TODAY)),
            Err(vec![LineError::at(
                2,
                "no item IDs left; run `graf facts renumber`"
            )])
        );
    }

    #[test]
    fn a_date_that_does_not_fit_the_format_is_rejected() {
        let far = NaiveDate::from_ymd_opt(10000, 1, 1).unwrap();
        let errors = sample().apply("! 18\n", far).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].line, None);
    }

    #[test]
    fn only_adding_and_marking_set_the_date() {
        let ops = "+ a\n= 7 b\n= 12 20270301\n= 26 00000000 c\n! 18\n- 40\n";
        let (facts, _) = sample().apply(ops, day(TODAY)).unwrap();
        for id in [7, 12, 26] {
            assert_eq!(item(&facts, id).last_used, item(&sample(), id).last_used);
        }
        for id in [18, 45] {
            assert_eq!(item(&facts, id).last_used, day(TODAY));
        }
    }

    #[test]
    fn a_change_uses_today_for_a_last_used_date_or_a_new_expiry() {
        let ops = "+ a\n= 7 b\n= 12 20270301\n= 26 00000000 c\n! 18\n- 40\n";
        let (_, changes) = sample().apply(ops, day(TODAY)).unwrap();
        let uses: Vec<bool> = changes.iter().map(Change::uses_today).collect();
        assert_eq!(uses, [true, false, true, false, true, false]);
    }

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

    #[test]
    fn renumbering_counts_from_one_in_list_order() {
        let facts = sample().renumber();
        let ids: Vec<u32> = facts.items().iter().map(|item| item.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5]);
        assert_eq!(facts.next_id(), 6);
        assert_eq!(facts.items()[1].text, item(&sample(), 40).text);
        assert_eq!(Facts::default().renumber(), Facts::default());
    }
}
