//! Lists inside markdown: finding fenced `facts` blocks and replacing one.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};

use crate::format::{Facts, LineError, find_carriage_return, numbered_lines};

/// First word on the fence of a block that holds a list.
const LABEL: &str = "facts";

/// Can start the text, and is not part of its first line.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// A markdown text and the `facts` blocks in it.
#[derive(Debug)]
pub struct Document<'a> {
    text: &'a str,
    blocks: Vec<Block<'a>>,
    /// Lines with a `facts` fence that is indented or nested, so not a block.
    ignored: Vec<usize>,
}

/// A fenced `facts` block, possibly a faulty one.
#[derive(Debug)]
pub struct Block<'a> {
    line: usize,
    name: Option<&'a str>,
    fence_char: char,
    open_fence: Range<usize>,
    /// `None` if the fence is never closed.
    close_fence: Option<Range<usize>>,
    /// The whole lines between the two fence lines.
    body: Range<usize>,
    /// The text of `body`, or `None` if the fence leaves it unreadable.
    content: Option<&'a str>,
    /// Problems with the fence and the name.
    faults: Vec<LineError>,
}

/// Why no single usable block was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChooseError {
    /// No block matches, or several do.
    Unclear(String),
    /// The chosen block is faulty.
    Faulty(Vec<LineError>),
}

impl<'a> Document<'a> {
    /// Finds the blocks: `facts` fences at the left margin, outside lists and
    /// quotes. Leading YAML frontmatter is skipped.
    pub fn new(text: &'a str) -> Self {
        let mut document = Document {
            text,
            blocks: Vec::new(),
            ignored: Vec::new(),
        };
        let unmarked = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
        let skipped = text.len() - unmarked.len() + frontmatter_len(unmarked);
        let mut depth = 0;
        for (event, range) in Parser::new(&text[skipped..]).into_offset_iter() {
            match event {
                Event::Start(tag) => {
                    if let Tag::CodeBlock(kind) = tag {
                        let range = range.start + skipped..range.end + skipped;
                        match kind {
                            CodeBlockKind::Fenced(_) => document.fenced(range, depth > 0),
                            CodeBlockKind::Indented => document.indented(range),
                        }
                    }
                    depth += 1;
                }
                Event::End(_) => depth -= 1,
                _ => {}
            }
        }
        document.mark_shared_names();
        document
    }

    /// All blocks, faulty ones included.
    pub fn blocks(&self) -> &[Block<'a>] {
        &self.blocks
    }

    /// The blocks with this name, or all blocks. Finding none is an error,
    /// given as a message.
    pub fn matching(&self, name: Option<&str>) -> Result<Vec<&Block<'a>>, String> {
        if self.blocks.is_empty() {
            return Err(format!(
                "no ```{LABEL} block in this markdown file; add an empty one to start a list, \
                 or use a .facts file for a list without markdown around it{}",
                self.ignored_fences()
            ));
        }
        let found: Vec<_> = self
            .blocks
            .iter()
            .filter(|block| name.is_none() || block.name == name)
            .collect();
        match name {
            Some(name) if found.is_empty() => Err(format!(
                "no block named \"{name}\"; {}{}",
                self.inventory(),
                self.ignored_fences()
            )),
            _ => Ok(found),
        }
    }

    /// The one block to edit, which needs a name if there are several, and
    /// its list.
    pub fn choose(&self, name: Option<&str>) -> Result<(&Block<'a>, Facts), ChooseError> {
        let found = self.matching(name).map_err(ChooseError::Unclear)?;
        match found.as_slice() {
            [block] => match block.facts() {
                Ok(facts) => Ok((block, facts)),
                Err(errors) => Err(ChooseError::Faulty(errors)),
            },
            // Blocks that share a name are all faulty.
            several if name.is_some() => Err(ChooseError::Faulty(
                several
                    .iter()
                    .flat_map(|block| block.faults.iter().cloned())
                    .collect(),
            )),
            _ => Err(ChooseError::Unclear(format!(
                "several {LABEL} blocks, so the block's name is needed; {}",
                self.inventory()
            ))),
        }
    }

    /// The text with `facts` as the content of `block`, which must be one of
    /// this document's and have a closing fence. Everything outside the block
    /// stays as it is. The fences grow if the content would close them.
    pub fn replace(&self, block: &Block<'_>, facts: &Facts) -> String {
        let close_fence = block
            .close_fence
            .clone()
            .expect("a block without a closing fence has no valid list to replace");
        let content = facts.render();
        let longest = longest_fence(&content, block.fence_char);
        let open_len = if longest >= block.open_fence.len() {
            longest + 1
        } else {
            block.open_fence.len()
        };
        let close_len = close_fence.len().max(open_len);
        let fence = |len: usize| block.fence_char.to_string().repeat(len);

        [
            &self.text[..block.open_fence.start],
            &fence(open_len),
            &self.text[block.open_fence.end..block.body.start],
            &content,
            &self.text[block.body.end..close_fence.start],
            &fence(close_len),
            &self.text[close_fence.end..],
        ]
        .concat()
    }

    /// Records the fenced code block at `range`, which starts at its fence, if
    /// it is labelled `facts`.
    fn fenced(&mut self, range: Range<usize>, nested: bool) {
        let text = self.text;
        let body_start = text[range.start..]
            .find('\n')
            .map_or(text.len(), |newline| range.start + newline + 1);
        let open_line = &text[range.start..body_start];
        let Some(fence) = Fence::read(open_line) else {
            return;
        };
        let line = line_number(text, range.start);
        let at_margin = range.start == 0 || text[..range.start].ends_with(['\n', BYTE_ORDER_MARK]);
        if nested || !at_margin {
            self.ignored.push(line);
            return;
        }

        // The range ends with the closing fence, or with the text.
        let last_line = text[..range.end].rfind('\n').map_or(0, |at| at + 1);
        let close_fence = (last_line >= body_start)
            .then(|| {
                let indent = leading(&text[last_line..range.end], ' ');
                let start = last_line + indent;
                let len = leading(&text[start..range.end], fence.char);
                let rest = text[start + len..range.end].trim_start_matches(' ');
                (indent < 4 && len >= fence.len && rest.is_empty()).then_some(start..start + len)
            })
            .flatten();
        let body_end = close_fence.as_ref().map_or(text.len(), |_| last_line);

        let mut faults = Vec::new();
        if close_fence.is_none() {
            let closing = fence.char.to_string().repeat(fence.len);
            faults.push(LineError::at(
                line,
                format!("the block is never closed; end it with a line {closing}"),
            ));
        }
        if fence.extra_words {
            faults.push(LineError::at(
                line,
                format!("only one name can follow \"{LABEL}\" on the fence"),
            ));
        }
        if let Some(name) = fence.name
            && !name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            faults.push(LineError::at(
                line,
                format!("block name \"{name}\" can have only letters, digits, - and _"),
            ));
        }
        let carriage_return = find_carriage_return(open_line);
        // A carriage return on the fence most likely repeats on every line.
        let readable = close_fence.is_some() && carriage_return.is_none();
        if let Some(error) = carriage_return {
            faults.push(LineError::at(line, error.message));
        }
        self.blocks.push(Block {
            line,
            name: fence.name,
            fence_char: fence.char,
            open_fence: range.start..range.start + fence.len,
            close_fence,
            body: body_start..body_end,
            content: readable.then(|| &text[body_start..body_end]),
            faults,
        });
    }

    /// Notes `facts` fences in a code block made by indentation.
    fn indented(&mut self, range: Range<usize>) {
        let first = line_number(self.text, range.start);
        for (number, line) in numbered_lines(&self.text[range]) {
            if Fence::read(line.trim_start()).is_some() {
                self.ignored.push(first + number - 1);
            }
        }
    }

    fn mark_shared_names(&mut self) {
        let mut lines_by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for block in &self.blocks {
            if let Some(name) = block.name {
                lines_by_name.entry(name).or_default().push(block.line);
            }
        }
        for block in &mut self.blocks {
            let Some(name) = block.name else { continue };
            let others: Vec<usize> = lines_by_name[name]
                .iter()
                .copied()
                .filter(|line| *line != block.line)
                .collect();
            if !others.is_empty() {
                block.faults.push(LineError::at(
                    block.line,
                    format!("the name \"{name}\" is also used on {}", on_lines(&others)),
                ));
            }
        }
    }

    fn inventory(&self) -> String {
        let names: Vec<&str> = self.blocks.iter().filter_map(|block| block.name).collect();
        let unnamed: Vec<usize> = self
            .blocks
            .iter()
            .filter(|block| block.name.is_none())
            .map(|block| block.line)
            .collect();
        let mut parts = Vec::new();
        if !names.is_empty() {
            parts.push(format!("names in this file: {}", names.join(", ")));
        }
        if !unnamed.is_empty() {
            parts.push(format!(
                "without a name: {} (name a block on its fence: ```{LABEL} NAME)",
                on_lines(&unnamed)
            ));
        }
        parts.join("; ")
    }

    fn ignored_fences(&self) -> String {
        if self.ignored.is_empty() {
            return String::new();
        }
        format!(
            "; ignored the {LABEL} fence on {}: a block must start at the left margin, \
             outside lists and quotes",
            on_lines(&self.ignored)
        )
    }
}

impl<'a> Block<'a> {
    /// 1-based line of the opening fence.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The second word on the fence, even if it is not a valid name.
    pub fn name(&self) -> Option<&'a str> {
        self.name
    }

    /// The list in the block, or everything wrong with the block. Lines are
    /// counted from the top of the document.
    pub fn facts(&self) -> Result<Facts, Vec<LineError>> {
        let mut faults = self.faults.clone();
        let Some(content) = self.content else {
            return Err(faults);
        };
        match Facts::parse(content) {
            Ok(facts) if faults.is_empty() => return Ok(facts),
            Ok(_) => {}
            Err(errors) => faults.extend(errors.into_iter().map(|error| LineError {
                line: error.line.map(|line| self.line + line),
                ..error
            })),
        }
        Err(faults)
    }
}

/// The opening fence of a `facts` block.
struct Fence<'a> {
    char: char,
    len: usize,
    name: Option<&'a str>,
    extra_words: bool,
}

impl<'a> Fence<'a> {
    /// Reads a line that starts with the fence itself.
    fn read(line: &'a str) -> Option<Self> {
        let char = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let len = leading(line, char);
        let mut words = line[len..].split_ascii_whitespace();
        if len < 3 || words.next() != Some(LABEL) {
            return None;
        }
        Some(Fence {
            char,
            len,
            name: words.next(),
            extra_words: words.next().is_some(),
        })
    }
}

/// How many times `c`, an ASCII character, is repeated at the start.
fn leading(text: &str, c: char) -> usize {
    text.len() - text.trim_start_matches(c).len()
}

/// The longest run of `fence_char` that starts a line, leading spaces aside.
fn longest_fence(content: &str, fence_char: char) -> usize {
    content
        .lines()
        .map(|line| leading(line.trim_start_matches(' '), fence_char))
        .max()
        .unwrap_or(0)
}

fn line_number(text: &str, position: usize) -> usize {
    text[..position].matches('\n').count() + 1
}

fn on_lines(lines: &[usize]) -> String {
    let plural = if lines.len() == 1 { "" } else { "s" };
    let numbers: Vec<String> = lines.iter().map(ToString::to_string).collect();
    format!("line{plural} {}", numbers.join(", "))
}

/// Length of leading YAML frontmatter, closing line included; 0 if none.
/// Blank lines may precede it. Must agree with `frontmatter_yaml_range` in graf
/// on where the frontmatter ends.
fn frontmatter_len(text: &str) -> usize {
    let is_marker = |line: &str| line.trim_end() == "---";
    let mut position = text.len() - text.trim_start().len();
    let mut lines = text[position..].split_inclusive('\n');
    match lines.next() {
        Some(first) if is_marker(first) => position += first.len(),
        _ => return 0,
    }
    for line in lines {
        position += line.len();
        if is_marker(line) {
            return position;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEMS: &str = "// facts v1. Next ID: 3\n1 20260101 a\n2 20260101 b\n";

    fn facts(text: &str) -> Facts {
        Facts::parse(text).unwrap()
    }

    fn unclear(text: &str, name: Option<&str>) -> String {
        match Document::new(text).choose(name).unwrap_err() {
            ChooseError::Unclear(message) => message,
            ChooseError::Faulty(errors) => panic!("{errors:?}"),
        }
    }

    fn faults(text: &str, name: Option<&str>) -> Vec<String> {
        match Document::new(text).choose(name).unwrap_err() {
            ChooseError::Unclear(message) => panic!("{message}"),
            ChooseError::Faulty(errors) => errors.iter().map(ToString::to_string).collect(),
        }
    }

    fn replaced(text: &str, name: Option<&str>, new: &Facts) -> String {
        let document = Document::new(text);
        let (block, _) = document.choose(name).unwrap();
        let after = document.replace(block, new);
        assert_eq!(&Document::new(&after).choose(name).unwrap().1, new);
        after
    }

    fn found(text: &str) -> Vec<(Option<&str>, usize)> {
        let document = Document::new(text);
        let blocks = document.blocks().iter();
        blocks.map(|block| (block.name(), block.line())).collect()
    }

    #[test]
    fn a_single_block_needs_no_name() {
        for fence in ["```facts", "``` facts", "~~~facts", "````facts house"] {
            let close = &fence[..fence.len() - fence.trim_start_matches(['`', '~']).len()];
            let text = format!("# Title\n\n{fence}\n{ITEMS}{close}\n\nAfter\n");
            let document = Document::new(&text);
            let (block, list) = document.choose(None).unwrap();
            assert_eq!(list, facts(ITEMS), "{fence}");
            assert_eq!(block.line(), 3);
        }
    }

    #[test]
    fn an_empty_block_is_an_empty_list() {
        let text = "```facts\n```";
        let after = replaced(text, None, &facts(ITEMS));
        assert_eq!(after, format!("```facts\n{}```", facts(ITEMS).render()));
    }

    #[test]
    fn other_code_blocks_are_not_lists() {
        let text = "```\nfacts\n```\n```factsheet\n```\n```Facts\n```\n```text facts\n```\n";
        assert_eq!(
            unclear(text, None),
            "no ```facts block in this markdown file; add an empty one to start a list, or use a .facts file for a list without markdown around it"
        );
        assert_eq!(unclear(ITEMS, None), unclear(text, None));
    }

    #[test]
    fn several_blocks_are_told_apart_by_name() {
        let text = format!(
            "```facts house\n{ITEMS}```\n\n```facts garden\n```\n\n```facts\n```\n~~~facts\n~~~\n"
        );
        let document = Document::new(&text);
        assert_eq!(document.choose(Some("house")).unwrap().1, facts(ITEMS));
        assert_eq!(document.choose(Some("garden")).unwrap().0.line(), 7);
        assert_eq!(document.matching(None).unwrap().len(), 4);
        let inventory = "names in this file: house, garden; without a name: lines 10, 12 (name a block on its fence: ```facts NAME)";
        assert_eq!(
            unclear(&text, None),
            format!("several facts blocks, so the block's name is needed; {inventory}")
        );
        assert_eq!(
            unclear(&text, Some("attic")),
            format!("no block named \"attic\"; {inventory}")
        );
    }

    #[test]
    fn indented_and_nested_fences_are_ignored_but_mentioned() {
        let examples = "  ```facts\n  ```\n\n- list\n\n  ```facts\n  ```\n\n> ```facts\n> ```\n\n- ```facts\n  ```\n\ntext\n\n    ```facts\n    ```\n\n";
        let hint = "; ignored the facts fence on lines 1, 6, 9, 12, 17: a block must start at the left margin, outside lists and quotes";
        assert!(unclear(examples, None).ends_with(hint));

        let text = format!("{examples}```facts house\n{ITEMS}```\n");
        assert_eq!(found(&text), [(Some("house"), 20)]);
        assert_eq!(
            unclear(&text, Some("attic")),
            format!("no block named \"attic\"; names in this file: house{hint}")
        );
        assert!(replaced(&text, None, &Facts::default()).starts_with(examples));
    }

    #[test]
    fn fences_that_markdown_does_not_read_as_fences_are_skipped() {
        let longer = "````markdown\n```facts\n1 example\n```\n````\n";
        let comment = "<!--\n```facts\n```\n-->\n";
        let frontmatter = "---\nsummary: |\n  ```facts\n  not closed\n---\n";
        let text = format!("{frontmatter}{longer}\n{comment}\n```facts\n{ITEMS}```\n");
        assert_eq!(found(&text), [(None, 17)]);
        assert_eq!(Document::new(&text).choose(None).unwrap().1, facts(ITEMS));
    }

    #[test]
    fn frontmatter_ends_at_its_closing_line() {
        for text in [
            "---\na: 1\n---\n",
            "\n---\r\na: 1\r\n--- \r\n",
            "---\na: 1\n---",
        ] {
            assert_eq!(frontmatter_len(text), text.len(), "{text:?}");
        }
        assert_eq!(frontmatter_len("---\n---\nb\n---\n"), 8);
        for text in ["", "a\n---\n---\n", "---\na: 1\n", "----\n---\n"] {
            assert_eq!(frontmatter_len(text), 0, "{text:?}");
        }
    }

    #[test]
    fn a_byte_order_mark_hides_nothing_and_is_kept() {
        for before in ["", "---\n```facts decoy\n```\n---\n"] {
            let text = format!("\u{feff}{before}```facts\n```\n");
            assert_eq!(found(&text).len(), 1, "{text:?}");
            assert_eq!(
                replaced(&text, None, &facts(ITEMS)),
                format!("\u{feff}{before}```facts\n{}```\n", facts(ITEMS).render())
            );
        }
    }

    #[test]
    fn a_faulty_block_matters_only_when_chosen() {
        let cases = [
            (
                "```facts bad extra\n```\n",
                "bad",
                "only one name can follow \"facts\" on the fence",
            ),
            (
                "```facts ho.use\n```\n",
                "ho.use",
                "block name \"ho.use\" can have only letters, digits, - and _",
            ),
            (
                "```facts bad\r\n// facts v1. Next ID: 1\r\n```\r\n",
                "bad",
                "carriage return; end lines with a plain newline",
            ),
            (
                "~~~~facts bad\nnonsense\n~~~\n",
                "bad",
                "the block is never closed; end it with a line ~~~~",
            ),
        ];
        for (block, name, message) in cases {
            assert_eq!(faults(block, None), [format!("line 1: {message}")]);
            let text = format!("```facts good\n```\n{block}");
            assert_eq!(
                faults(&text, Some(name)),
                [format!("line 3: {message}")],
                "{block:?}"
            );
            assert!(unclear(&text, None).contains(name));
            let after = replaced(&text, Some("good"), &facts(ITEMS));
            assert!(after.ends_with(block), "{after}");
        }
    }

    #[test]
    fn a_fence_with_text_after_it_does_not_close_a_block() {
        for last in ["```text", "    ```", "``", "```\t"] {
            let text = format!("```facts\n{last}");
            assert_eq!(
                faults(&text, None),
                ["line 1: the block is never closed; end it with a line ```"],
                "{last:?}"
            );
        }
        assert_eq!(
            faults("```facts", None),
            ["line 1: the block is never closed; end it with a line ```"]
        );
    }

    #[test]
    fn blocks_that_share_a_name_cannot_be_chosen() {
        let text = "```facts a\n```\n```facts b\n```\n```facts a\n```\n";
        assert_eq!(
            faults(text, Some("a")),
            [
                "line 1: the name \"a\" is also used on line 5",
                "line 5: the name \"a\" is also used on line 1",
            ]
        );
        assert!(Document::new(text).choose(Some("b")).is_ok());
    }

    #[test]
    fn errors_in_the_list_are_counted_from_the_top_of_the_document() {
        let text = "Title\n\n```facts a.b\n// facts v1. Next ID: 3\n1 20260101 a\n# House\n```\n";
        assert_eq!(
            faults(text, None),
            [
                "line 3: block name \"a.b\" can have only letters, digits, - and _",
                "line 6: not an item: \"# House\"",
            ]
        );
    }

    #[test]
    fn the_version_of_a_list_in_a_block_is_checked() {
        let faults = |body: &str| faults(&format!("Title\n\n```facts\n{body}```\n"), None);
        assert_eq!(
            faults("// facts v2. Next ID: 3\n# House\n1 x\n"),
            [
                "line 4: the list is in facts format v2, and this program reads only v1; leave the list as it is and update the program"
            ]
        );
        assert_eq!(
            faults("// Items. Next ID: 3\n1 20260101 a\n"),
            ["line 4: the opening comment must start with \"// facts v1.\""]
        );
        assert_eq!(
            faults("1 20260101 a\n"),
            [
                "line 4: no opening comment, so the next ID is unknown; add a first line \"// facts v1. Next ID: N\", with N above every ID ever used"
            ]
        );
    }

    #[test]
    fn everything_outside_the_block_is_kept() {
        let before = "---\r\ntldr: x\r\n---\r\nMixed\r\nendings \n\n";
        let after = "\r\n\r\n\t* odd   markdown\n<b>\n```facts other\nbroken";
        let text = format!("{before}```  facts  house  \n{ITEMS}  `````  {after}");
        let new = facts("// facts v1. Next ID: 9\n8 20260101 c\n");
        assert_eq!(
            replaced(&text, Some("house"), &new),
            format!(
                "{before}```  facts  house  \n{}  `````  {after}",
                new.render()
            )
        );
    }

    #[test]
    fn fences_grow_past_the_longest_run_in_the_list() {
        let with = |line: &str| facts(&format!("// facts v1. Next ID: 2\n1 20260101 a\n {line}\n"));
        let cases = [
            ("```", "```", "```sh", "````", "````"),
            ("```", "```", "   `````", "``````", "``````"),
            ("```", "``````", "```", "````", "``````"),
            ("~~~", "~~~", "~~~", "~~~~", "~~~~"),
            ("~~~", "~~~", "```", "~~~", "~~~"),
            ("`````", "`````", "```", "`````", "`````"),
            ("```", "```", "inline ``` run", "```", "```"),
        ];
        for (open, close, line, new_open, new_close) in cases {
            let list = with(line);
            assert_eq!(
                replaced(&format!("{open}facts x\n{close}\nend\n"), None, &list),
                format!("{new_open}facts x\n{}{new_close}\nend\n", list.render()),
                "{open} {line}"
            );
        }
    }
}
