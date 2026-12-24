# Changelog

Notable changes to graf. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0] — 2026-12-24

### Added

- **Facts lists** — a compact format for short, dated facts that an AI
  assistant reads whole and edits a few at a time, such as its own working
  context. Each item has an ID, the date it was last used and, if you like,
  an expiry date. A list is a file of its own (`.facts`) or a
  ```` ```facts ```` block in a markdown file, and need not be in a graf repo.
  See [docs/facts.md](docs/facts.md).
  - `graf facts apply` adds, changes and deletes items by ID in one batch. If
    any edit is faulty, nothing changes and every problem is reported. That
    includes an expiry date typed in square brackets, such as `[20270131]`,
    which would otherwise end up in the text unnoticed. The answer to a batch
    that was applied is only the list's new size; `graf facts list` shows the
    items, with the IDs of new ones.
    `graf facts apply --help` shows every kind of edit in one
    example, with the list before it and the items after it.
  - The same command marks the items that were used, with `! ID...`. Rewording
    an item does not change its last-used date, so
    `graf facts list --unused-for 30` shows what nobody has relied on for a
    month: good candidates for shortening or deleting.
  - An expired item stays in the list and can still be edited. An expiry date
    can also be today or past.
  - `graf facts list` also filters by expiry, `check` validates a list and
    reports its size in characters and its expired items, and `renumber` starts
    the IDs again from 1.
  - The first line of a list names the version of the format, `// facts v1.`,
    and says in a few words what an item consists of. A list without
    a version, or with one that graf does not know, is refused.
  - MCP clients get `graf_facts_apply` and `graf_facts_check`. Both require
    the user's local date, because the server's time zone can be wrong.
  - Avoid running `graf fix` or a task command on a document at the same moment
    as a facts edit to it: one of the two changes can be lost.
- `graf lint` reports a recurrence rule that cannot be parsed. Such a rule used
  to pass and silently produce no occurrences.
- `graf manifest check` validates the `refs` in each repo's config. A ref to an
  ID that is not in the manifest and a duplicate slug or ID are errors; a slug
  that the manifest binds to a different ID is a warning.

### Changed

- YAML frontmatter is now parsed by `serde-saphyr` instead of the deprecated
  `serde_yaml`, whose underlying `unsafe-libyaml` library is unmaintained
  (security advisory RUSTSEC-2024-0449). This clears the advisory from
  graf's dependency tree. Most files parse exactly as before; the visible
  differences are:
  - frontmatter parse errors are a single line ending in
    `at line L, column C`;
  - quoted numbers (`priority: "3"`) are accepted for numeric fields;
  - YAML `<<` merge keys are expanded;
  - a `comment: |` block that ends the frontmatter reads back with a
    trailing newline.
- The `migrate_completed_date` tool now rejects a date key that is present
  but empty or null, instead of treating it as absent.
- `graf lint` accepts a `.facts` file without a `.md` file beside it.
- With `--horizon N`, `graf todo` shows only the done and cancelled items
  completed within the last N days. It used to show all of them, however old.

### Fixed

- `graf todo` reports standing lint errors on every query, not only on the first
  one after a file changed. Files that cannot be parsed at all are still
  reported only once; `graf lint` always finds them.
- `graf lint` no longer objects to the recurrence rule that a finished recurring
  series keeps.
- Changed files with spaces, quotes or non-ASCII characters in their names are
  now recognised by `graf lint --changed` and by the cache behind task queries.
  Their names were misread before.
- Values spelled `null`, `Null`, `NULL` or `~` are written quoted, so a label,
  link or other text field holding that word reads back as text instead of
  failing to parse.
- Multi-line `completion_log` comments are written as `comment: |-`, so they
  round-trip without gaining a trailing newline wherever the entry sits in
  the frontmatter.

### Security

- The bundled SQLite moves from 3.51.3 to 3.54.1 (`rusqlite` 0.41.1,
  `libsqlite3-sys` 0.39.1), which carries the fix for CVE-2026-119375
  (RUSTSEC-2026-0459): a database opened together with a crafted `-wal` file
  of a different page size could return uninitialized memory.

## [0.5.0] — 2026-07-20

First public release. Versions before 0.5.0 were developed privately and are
not part of this repository's history.

### Added

- **Todo management** — `graf todo` queries tasks (due today or earlier by
  default), with `add`, `done`, `cancel`, `schedule`, and `reorder`
  subcommands. Any document becomes a tracked task by carrying a check-in or
  due date; no separate task store.
- **Recurring tasks** — RFC 5545 `rrule` recurrence in a frontmatter
  `recurrence` block, with a completion log and automatic advancement to the
  next occurrence on completion.
- **Linting** — `graf lint` validates frontmatter across the repo, over
  git-changed files (`--changed`), or over named files. `graf fix` repairs
  timestamps on changed files.
- **MCP server** — `graf mcp` serves the Model Context Protocol over stdio for
  use by Claude Code and other MCP clients. Fifteen tools spanning validation,
  todo mutation, and manifest inspection, plus four `graf_ref_*` tools that
  return frontmatter, link, and attachment reference material on demand.
- **Multi-repo support** — an application manifest maps slugs to repos, so
  documents address each other across repo boundaries as `slug:path`. Queries
  span every manifest repo by default; mutations require a single target. See
  [docs/multi-repo.md](docs/multi-repo.md).
- **SQLite metadata cache** — incremental sync against git state, rebuildable
  from scratch with `graf reindex`.
- Apache-2.0 license.
