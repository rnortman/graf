//! Batches of edits: the grammar, applying one, and renumbering.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate};

use crate::format::{
    Body, Facts, Item, Line, LineError, check_text_start, excerpt, find_carriage_return,
    is_eight_digits, numbered_lines, parse_date, parse_id, split_token,
};

/// The edit syntax, as shown to whoever writes a batch.
pub const EDIT_SYNTAX: &str = "\
+ TEXT  add an item
+ EXPIRY TEXT  add an item with an expiry (sets last-used to today)
= ID TEXT  replace text; dates unchanged
= ID EXPIRY  replace expiry
= ID EXPIRY TEXT  replace both
! ID...  used in this session: set last-used to today
- ID...  delete

Delete EXPIRY by setting to 00000000.
If it matters when a fact was true, say so in its text.
An ID can be in a ! line and also in one = or - line.
IDs and \"Next ID\" are kept by the tool.
";

/// A batch in [`EDIT_SYNTAX`], with a list before and after it.
pub const EDIT_EXAMPLE: &str = "\
Before:

// facts v1. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: 5.
1 20261201 20270115 Garage door sticks in the cold
 - remote battery replaced, no help
2 20261110 Guest wifi password is on the fridge
3 20261018 20261231 Plumber is Sam
4 20261103 Furnace filters ordered

Edits on 2026-12-26:

+ Dishwasher leaks on the long cycle
+ 20270110 Vet visit for Olive on Jan 8
 - bring the vaccination card
= 1 00000000 Garage door fixed on Dec 20
= 2 Guest wifi password is in the hall drawer
= 3 20270401
! 1 2
- 4

After:

// facts v1. Each item: ID, last-used date, optional expiry date, text. Continuation lines start with space. Next ID: 7.
1 20261226 Garage door fixed on Dec 20
2 20261226 Guest wifi password is in the hall drawer
3 20261018 20270401 Plumber is Sam
5 20261226 Dishwasher leaks on the long cycle
6 20261226 20270110 Vet visit for Olive on Jan 8
 - bring the vaccination card
";

/// Written in place of an expiry to remove it.
const NO_EXPIRY: &str = "00000000";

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

/// Leaves out the `!` edits of items that the batch deletes.
fn without_pointless_marks(mut edits: Vec<Edit>) -> Vec<Edit> {
    let deleted: HashSet<u32> = edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::Delete { id } => Some(*id),
            _ => None,
        })
        .collect();
    edits.retain(|edit| !matches!(edit, Edit::Use { id } if deleted.contains(id)));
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
    pub fn apply(&self, ops: &str, today: NaiveDate) -> Result<Facts, Vec<LineError>> {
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
        for edit in without_pointless_marks(edits) {
            facts.make(edit, today);
        }
        Ok(facts)
    }

    /// Carries out an edit that [`Reader`] accepted.
    fn make(&mut self, edit: Edit, today: NaiveDate) {
        match edit {
            Edit::Add { expiry, text } => {
                self.items.push(Item {
                    id: self.next_id,
                    last_used: today,
                    expiry,
                    text: text.into_text(),
                });
                self.next_id += 1;
            }
            Edit::Replace { id, expiry, text } => {
                let index = self.index_of(id);
                let item = &mut self.items[index];
                if let Some(Expiry(date)) = expiry {
                    item.expiry = date;
                }
                if let Some(text) = text {
                    item.text = text.into_text();
                }
            }
            Edit::Use { id } => {
                let index = self.index_of(id);
                self.items[index].last_used = today;
            }
            Edit::Delete { id } => {
                let index = self.index_of(id);
                self.items.remove(index);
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
    fn apply(ops: &str) -> Facts {
        let facts = sample().apply(ops, day(TODAY)).unwrap();
        assert_eq!(Facts::parse(&facts.render()).unwrap(), facts);
        facts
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
        let facts = apply(
            "+ 20270131 Dishwasher leaks on the long cycle; Sam can come Jan 5\n\
             = 12 00000000 Garage door fixed on Dec 20.\n - it was the capacitor\n - spare in the cabinet\n\
             - 40\n\
             ! 18 7\n\
             = 26 20270401\n\
             + Deck rebuild\n",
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
        let facts = apply("= 12 20270301\n= 26 Kibble is permanent\n");
        assert_eq!(item(&facts, 12).text, item(&sample(), 12).text);
        assert_eq!(item(&facts, 12).expiry, Some(day("20270301")));
        assert_eq!(item(&facts, 26).expiry, Some(day("20261222")));
        assert_eq!(item(&facts, 26).text, "Kibble is permanent");
    }

    #[test]
    fn replacing_with_the_values_already_there_changes_nothing() {
        let ops = "= 18 00000000\n= 7 Dana is staying with us from Dec 27 to Jan 3\n";
        assert_eq!(apply(ops), sample());
    }

    #[test]
    fn spacing_between_tokens_is_free() {
        let facts = apply("+20270131   Leak  \n=  12   00000000   Fixed  it \n!18   7\n-  40 \n");
        assert_eq!(item(&facts, 45).text, "Leak");
        assert_eq!(item(&facts, 45).expiry, Some(day("20270131")));
        assert_eq!(item(&facts, 12).text, "Fixed  it");
        assert_eq!(item(&facts, 18).last_used, day(TODAY));
    }

    #[test]
    fn removing_an_expiry_while_adding_is_harmless() {
        let facts = apply("+ 00000000 Leak\n");
        assert_eq!(item(&facts, 45).expiry, None);
        assert_eq!(item(&facts, 45).text, "Leak");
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
            let facts = apply(&ops);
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
        }
    }

    #[test]
    fn untouched_items_and_the_original_do_not_change() {
        let before = sample();
        let after = apply("- 40\n+ New\n");
        for id in [12, 18, 7, 26] {
            assert_eq!(item(&after, id), item(&before, id));
        }
        assert_eq!(before, sample());
    }

    #[test]
    fn deleted_ids_are_never_reused() {
        let facts = sample().apply("+ a\n", day(TODAY)).unwrap();
        let facts = facts.apply("- 45\n", day(TODAY)).unwrap();
        let facts = Facts::parse(&facts.render())
            .unwrap()
            .apply("+ b\n", day(TODAY))
            .unwrap();
        assert_eq!(facts.items().last().unwrap().id, 46);
        assert_eq!(facts.next_id(), 47);
    }

    #[test]
    fn an_expired_item_can_be_reworded_and_marked_as_used() {
        let facts = apply("= 40 Filters arrived\n! 40\n");
        let expected = Item {
            id: 40,
            last_used: day(TODAY),
            expiry: Some(day("20261215")),
            text: "Filters arrived".to_string(),
        };
        assert_eq!(item(&facts, 40), &expected);
    }

    #[test]
    fn an_expiry_can_be_today_or_earlier() {
        // 20260930 is the last-used date of item 18.
        let facts = apply("+ 20261222 a\n+ 20261221 b\n= 18 20260930\n= 12 20260612 d\n");
        for (id, expiry) in [
            (45, "20261222"),
            (46, "20261221"),
            (18, "20260930"),
            (12, "20260612"),
        ] {
            assert_eq!(item(&facts, id).expiry, Some(day(expiry)));
        }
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
    fn the_syntax_shows_no_square_brackets_and_no_columns() {
        assert!(!EDIT_SYNTAX.contains('['));
        assert!(!EDIT_SYNTAX.contains("   "));
    }

    #[test]
    fn the_example_is_what_the_batch_does() {
        let (before, rest) = EDIT_EXAMPLE
            .strip_prefix("Before:\n\n")
            .and_then(|rest| rest.split_once("\nEdits on "))
            .unwrap();
        let (date, rest) = rest.split_once(":\n\n").unwrap();
        let (ops, after) = rest.split_once("\nAfter:\n\n").unwrap();
        let list = Facts::parse(before).unwrap();
        assert_eq!(list.render(), before);
        let edited = list.apply(ops, date.parse().unwrap()).unwrap();
        assert_eq!(edited.render(), after);
    }

    #[test]
    fn other_text_in_brackets_is_text() {
        let facts = apply("+ [draft] Leak\n= 12 [2027] Leak\n");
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
        for ops in ["= 18 New\n! 18\n", "! 18\n= 18 New\n"] {
            let facts = apply(ops);
            assert_eq!(item(&facts, 18).text, "New");
            assert_eq!(item(&facts, 18).last_used, day(TODAY));
        }
    }

    #[test]
    fn deleting_an_item_makes_its_mark_pointless() {
        for ops in ["- 18\n! 7 18\n", "! 18 7\n- 18\n"] {
            let facts = apply(ops);
            assert!(facts.items().iter().all(|item| item.id != 18));
            assert_eq!(item(&facts, 7).last_used, day(TODAY));
        }
    }

    #[test]
    fn an_item_can_be_marked_twice() {
        assert_eq!(apply("! 18 7 18\n! 7\n"), apply("! 18 7\n"));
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
        let facts = sample().apply("! 12\n", day("20260101")).unwrap();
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
        let facts = full.apply("+ last\n", day(TODAY)).unwrap();
        assert_eq!(
            (facts.items()[0].id, facts.next_id()),
            (u32::MAX - 1, u32::MAX)
        );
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
        let facts = sample().apply(ops, day(TODAY)).unwrap();
        for id in [7, 12, 26] {
            assert_eq!(item(&facts, id).last_used, item(&sample(), id).last_used);
        }
        for id in [18, 45] {
            assert_eq!(item(&facts, id).last_used, day(TODAY));
        }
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
