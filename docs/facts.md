# Facts Lists

A facts list is a small list of short, dated facts that a model reads whole
and edits a few items at a time: an assistant's context, or the facts inside a
graf document. `graf facts` edits one in batches, by item ID. Items a batch
does not name keep their content, and a batch with a mistake in it changes
nothing.

It works on any file. The file does not have to be in a graf repo.

## Format

```
// facts v1. Next ID: 46
12 20261222 Garage door fixed on Dec 20.
 - it was the capacitor
 - spare is in the garage cabinet
31 20260814 Deck rebuild: on hold until spring → kb/deck.md
45 20261222 20270131 Dishwasher leaks on the long cycle
```

- **Item:** `ID DATE TEXT` or `ID DATE EXPIRY TEXT`, separated by single spaces.
- **Date:** when the item was last used, as `YYYYMMDD`: the day it was added, or
  the last day someone relied on it and said so with `!`. Rewording an item does
  not change it. Items that have gone unused for long are the first candidates
  for shortening or deleting. Dates that belong to the fact itself go in the
  text, also the day on which it was true, if that matters.
- **Expiry:** optional, and any real date. The item is good through that day and
  needs a review after it. Nothing is deleted automatically.
- **Text:** cannot start with an 8-digit number, which would read as an expiry.
- **More lines of text** start with one space, which is not part of the text.
  Further indentation is.
- **Blank lines** belong to an item if more of its text follows. Others are
  dropped at the next edit.
- **Opening comment:** the first line starts with `// facts v1.` and contains
  `Next ID: N`. `v1` is the version of the format. The tool writes the line, and
  adds an explanation of the format for readers who have never seen one. An ID
  is not used again after its item is deleted.
- Order means nothing. There are no headings; use several lists for categories.
- Any other line is an error, and so is a carriage return.

## Where a list lives

**A bare file** is one list from start to end. Use the extension `.facts`:
`graf lint` accepts such a file without a `.md` file beside it. With any other
extension, a list inside a graf repo counts as an attachment and needs one.

**A markdown file** (`.md` or `.markdown`) holds lists in fenced blocks
labelled `facts`:

````markdown
```facts
```
````

- The fence must start at the left margin, outside lists and quotes. An
  indented one is ignored, so a document can show an example.
- A file can hold several lists. Each has its own IDs. Name them on the fence
  (```` ```facts house ````) and choose one with `--block house`. Names are made
  of letters, digits, `-` and `_`.
- Nothing outside the chosen block changes, and that includes the document's
  `updated` field; `graf fix` updates it as after any other edit.
- If an item's text contains a fence, the block's own fence is made longer.

**To start a list,** create an empty file, or put an empty `facts` block in a
markdown file. The tool never creates either, so a mistyped path fails.

## Editing

`graf facts apply FILE` reads edits from stdin:

```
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
IDs and "Next ID" are kept by the tool.
```

For example, on the list above:

```bash
graf facts apply home.facts --today 2026-12-23 <<'EOF'
+ 20270115 Wifi for guests is on the fridge
= 12 Garage door fixed on Dec 20.
 - it was the capacitor
! 31
- 45
EOF
```

```
+46 expires 20270115, 1 line: Wifi for guests is on the fridge
=12 text now 2 lines: Garage door fixed on Dec 20....
!31 used 20261223: Deck rebuild: on hold until spring → kb/deck.md
-45 deleted: Dishwasher leaks on the long cycle
file now has 3 items, 179 characters
```

- Quote the heredoc's `'EOF'`, so that the shell leaves `$` and backticks alone.
- `=` with text replaces all of the item's text.
- A batch can have one `=` or `-` for each item, and `!` beside it. An item that
  is both marked and deleted is deleted.
- An expiry can be any real date. If it is today or past, the report says so:
  `expires today (20261223)`, `now expired 20260612`. If you did not mean to set
  one, `= 45 00000000` removes it.
- **`--today`** is the user's local date. Without it, the date comes from the
  machine's clock and `GRAF_USER_TZ`, and the output says which date was
  assumed if an edit or its report depends on it. Agents should pass it, because
  a server's time zone can be wrong for the user.

Simultaneous `graf facts` edits wait for each other. Nothing else takes part in
this: if an editor, `graf fix`, or a graf command that changes a task rewrites
the same file at the same moment, either change can be lost.

An edit replaces the file by a new one. The new file keeps the group, the
permissions and, on Linux, the access control list. It belongs to whoever made
the edit, unless that is root. Other hard links to the old file keep the old
content; a symlink is followed and stays. A write-protected file is refused.

## Other commands

| Command | Description |
|---------|-------------|
| `graf facts list FILE` | Print the items. `--unused-for DAYS`, `--expired` and `--expires-within DAYS` filter them; `--json` prints an array with ISO dates |
| `graf facts check FILE` | Validate every list in the file, and print sizes and expired items. `--target CHARS` compares each size with a target |
| `graf facts renumber FILE` | Give the items new IDs from 1 |

All take `--block NAME`, and all but `renumber` take `--today`. Output is text
unless `--json` is given, even when stdout is not a terminal. `FILE` is a path
or `slug:path`; only the latter needs a [manifest](multi-repo.md).

A failed command exits with a non-zero status. If an edit was made but its
report could not be printed, the message says so. Expired items and an exceeded
target are not failures.

**`renumber` makes every older copy of the list wrong.** Edits written from one
name valid IDs of other items. Use it only when nobody, including a model in a
running conversation, holds a copy. It saves tokens only once IDs pass 999.

## MCP tools

| Tool | Parameters |
|------|------------|
| `graf_facts_apply` | `file`, `ops`, `today`; optional `block` |
| `graf_facts_check` | `file`, `today`; optional `block`, `target` |

They do what `graf facts apply` and `graf facts check` do. `ops` is the text
that the command reads from stdin. Two things differ:

- `file` is an absolute path, `~/path` or `slug:path`. A relative path is an
  error, because the server's directory need not be the agent's.
- `today` is required, as `YYYY-MM-DD`: the user's local date, which the server
  cannot know.

The result is an array of the lines the command would print. If anything is
wrong, the call fails with every problem listed, and `graf_facts_apply` has
changed nothing.

`list` and `renumber` have no tool. A model reads the file whole, and after a
`renumber` a model that holds an older copy would edit the wrong items.

## Repairing a list

- **Duplicate IDs,** for example after merging two git branches that each added
  an item: change one of the IDs, and raise `Next ID` above both.
- **`Next ID` too low,** after adding an item by hand: raise it as the message
  says.
- **A leftover `.graf-facts-…` file:** an edit was interrupted, and the list is
  as it was before. Delete the file; it is a copy of the whole edited file.
- **No opening comment:** add a first line `// facts v1. Next ID: N`, with N
  above every ID ever used, deleted ones included.
- **An opening comment without a version:** make it start with `// facts v1.`,
  and keep its `Next ID: N`. The first date of each item then counts as the date
  it was last used.
- **A list in a newer version,** such as `// facts v2.`: leave the list as it is,
  and update graf.
