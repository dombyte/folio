# AGENTS.md

Guide for coding agents and contributors to Folio, a local desktop app for household finances whose
workspaces are plain folders with a checksum on every database page. This file is the binding description of the architecture and the project rules. Do not
contradict it and do not quietly extend it; when in doubt, stop and ask.

## Crates

| Crate (dir)       | Package          | Role                                                                                   | Depends on               |
| ----------------- | ---------------- | -------------------------------------------------------------------------------------- | ------------------------ |
| `crates/core`     | `folio-core`     | Domain types, ledger rules (lines, reversal), due dates, repository ports. No I/O            | –                        |
| `crates/fs`    | `folio-fs`    | Atomic file writes, hex names and content hashes                                           | –                        |
| `crates/storage`  | `folio-storage`  | All SQL (SQLite with `cksumvfs`), schema, blob store, versions with retention, integrity check, port impls | core, fs              |
| `crates/importer` | `folio-importer` | CSV decoding by bank profile, rule engine (first match wins), duplicate candidates. No I/O | core, fs                 |
| `crates/online`   | `folio-online`   | Downloads exchange rates and updates, each off unless the user turns it on: the only crate that goes online | core |
| `crates/export`   | `folio-export`   | Plain ZIP export, app profile JSON, CSV. Formats only | core, fs              |
| `crates/workflow` | `folio-workflow` | Actions and queries: everything the UI can do or read; owns every transaction boundary; serial job schedule (`jobs::JobRunner`)     | core, fs, storage, importer, export |
| `crates/ui`       | `folio-ui`       | The compiled Slint UI: generated code only, plus the design rules and headless UI tests | –                        |
| `crates/app`      | `folio`          | Thin shell of the Slint desktop app (`folio`): startup, view models, jobs to UI, files, preferences | core, ui, workflow, online |

The UI itself is Slint markup in `ui/`, compiled by `folio-ui`. Only `folio-ui` and `folio` depend on Slint.

Package names carry a `folio-` prefix because a crate named `core` would shadow Rust's `core`.

```mermaid
flowchart TD
  app --> ui
  app --> workflow
  app --> online
  online --> core
  app --> core
  workflow --> storage
  workflow --> export
  workflow --> importer
  importer --> core
  importer --> fs
  export --> core
  export --> fs
  workflow --> fs
  workflow --> core
  storage --> core
  storage --> fs
```

## Architecture rules

- `core` and `fs` depend on no other Folio crate. `app` never depends on `storage`.
- Every change to entry data goes through a `workflow` function. `storage` knows no use cases.
- Transactions are opened only in `workflow`, through `UnitOfWork::transaction`; one use case is
  one transaction.
- Entry use cases are generic over `UnitOfWork` and are tested against the in-memory substitute
  in `crates/workflow/src/entry.rs`.
- List reads are SQL in `storage`, called through `workflow` and tested against real workspaces.
- A transaction is one `entry` with two or more `line` rows (double-entry). A line names an account or a
  category, never both; neither means uncategorised. `value` is in the entry's currency, adds up to zero
  and is never zero; `quantity` is what the account holds, in its unit, and `line.currency` is that unit. The two differ
  only on the receiving line of a transfer between currencies (an exchange takes both amounts, no rate). There is no `kind` column: income,
  expense and transfer follow from the lines, and the UI never shows debit or credit. `workflow` checks
  these rules, also on import, because SQLite cannot.
- Entries are immutable: a DB trigger blocks UPDATE of `entry`, and of `line` except `category`, which
  only a category delete or merge changes. A correction is a reversal plus a new entry; editing does both
  in one transaction and sets `replaces`. `entry.cancels` is UNIQUE. All versions and reversals share a
  `thread` (the first version's id). Deleting removes a thread with its attachments, or a reversal alone;
  accounts delete with their entries (one an edit moved to another account stays, without its history), categories unassign theirs. The UI lists only the latest version.
- Accounts are money accounts (checking, savings, cash, credit card, loan) or valued ones (investment, asset). Lines
  always count cents, so paying into a valued account is a transfer. A balance is what was recorded; the value of a valued
  account is its last `valuation` entered by hand plus the entries after that day, moved on by an asset's yearly rate
  (`core::worth`). Exchange rates are units per euro in 1e-8; a downloaded one never replaces one entered by hand.
- A recurring item with a target account is a regular transfer, within one currency: recording it makes a
  transfer, and no month figure counts it as income or spending. An export holding one, or a transfer between
  currencies, carries a newer version, so that an older Folio refuses it.
- An import marks the rows that pay a regular payment or transfer (same account and direction, amount within
  10 %, date within the interval's tolerance, dates in order); the review can leave one open, and rolling the import
  back opens the dates again.
- A budget is a change row per category and month that holds until a later one; removing it drops the later
  ones. A parent's limit is its own amount or the sum of its sub-categories' budgets, whichever is more, worked
  out on read (`core::budget`).
- Queries cover a fixed or free period and page; there is no "All" period. Only balances read the whole
  history. A savings goal on a category counts from its start date.
- A sum over accounts is in the main currency, each amount by the last rate up to its day (`workflow::exchange`);
  headline totals that were converted show `≈`, and what has no rate is not counted and is named. One account keeps
  its own currency.
- Actions that change or read data are ready for a later server: one named function and one transaction
  each, plain data in and out (no connections, paths or SQL; attachments as content), input checked inside,
  errors as codes, and a result that says what changed. Opening, creating, exporting and importing take the
  paths the user picked. No server or users now; the only network code is `online`.
- Amounts are integers in the smallest unit with checked arithmetic, never `f64`. IDs are UUIDv7. Timestamps are
  UTC RFC 3339 and dates are `YYYY-MM-DD`.
- The import key sits on the account line. It has a normal index and is **not** unique. It is computed
  from the file's own text (date, amount, description, counterparty), so changed rules still find
  earlier imports, and is looked up per account, so a row moved to another account is found there; a row with a bank reference column uses the reference instead and falls back to
  the text key for entries imported without one. A second import of the same file is refused by
  `import_run.file_hash`.
- The app ships no bank profiles. The app profile is plain, unencrypted JSON and never holds accounts, entries
  or paths; importing it merges by name and never overwrites.
- Folio is Apache-2.0 (`LICENSE`, `NOTICE`); every Rust file starts with the SPDX
  header (`// SPDX-FileCopyrightText: 2026 dombyte`, `// SPDX-License-Identifier: Apache-2.0`).
  Contributions come in under Apache-2.0 (section 5) with a DCO sign-off (`git commit -s`, checked by
  `.github/workflows/dco.yml`); there is no CLA. Dependencies stay under licenses that allow shipping
  Folio under Apache-2.0 and in closed-source builds: the `deny.toml` allow list (permissive, plus
  MPL-2.0 for unmodified files), never GPL, LGPL or AGPL; `about.toml` accepts the same list. The one exception is
  Slint, used under the Slint Royalty-free license 2.0 (`LicenseRef-Slint-Royalty-free-2.0`, allowed per crate in
  `deny.toml` and `about.toml`, never in the general list). Slint is not covered by Apache-2.0 and `NOTICE` says
  so. The license requires attribution (Folio shows `AboutSlint` in Settings > About) and
  forbids use on embedded devices, shipping Slint on its own and exposing its APIs. Closed-source builds stay
  possible under these terms. The notices,
  `crates/app/assets/licenses.txt`, are generated and never committed: `make licenses` (cargo-about, then
  `packaging/check-licenses.sh`) locally, `packaging/licenses.sh` in CI and before every release build. A release
  build fails without the file; a debug build goes without, and then its license tests fail. The file is compiled into the app
  (Settings > About, `licenses.rs`) and `packaging/notices.sh` turns it into
  `THIRD-PARTY-LICENSES.txt`, which every package ships with `LICENSE` and `NOTICE`. Notices outside
  the crate graph (font, objc2) are added by `packaging/licenses.sh`; crates whose notice
  cargo-about misses get a clarification in `about.toml`. Releases attach
  `folio-<version>-source.tar.gz`.
- A workspace is not encrypted. Its folders are 0700 and its files 0600.
- The viewer's private temp folder is deleted when the workspace closes and on exit.
- Folio works fully offline. Network access is only for optional features the user turns on, off by default. No
  telemetry, analytics or crash reports to third parties. Workspace data leaves the computer only when the user exports
  it. There are two online features, both in `folio-online`. The download of exchange rates sends currency codes and
  dates, never amounts; choice and address are preferences of the device, never part of a workspace, export or
  app profile; no error or log holds the address, which may hold a key. It runs on a thread of its own, not on
  the job worker, and only its result is stored through a job. `deny.toml` allows `ureq` for that crate only.
- The update check is asked about once, then at most daily; "Check now" is the user's own request. It reads
  `latest.json` and `latest.json.minisig` from one fixed HTTPS address (static files, no API; GitHub now) and sends
  nothing about the user or their data. The list must carry a signature by one of the two keys built into the app (the
  second is a spare whose private key is only kept offline); it names the version, the release notes and each file's
  size and SHA-256. Only a newer version is offered, nothing is downloaded before the user asks, and a file that
  does not match is deleted. Installing happens only when the user says so, after the
  workspace is saved and closed; closing Folio installs nothing. The AppImage, the Windows
  setup and the macOS app replace themselves (where it cannot, a disk image or a Finder window opens and the user
  drags the app across); other packages only link to the download page. The Windows setup ends every Folio, so it
  waits until no other runs. The code is Folio's own.
  Release notes come from the `feat`, `fix` and `perf` commit subjects; a file in `packaging/notes/` replaces them.
- A new dependency needs the maintainer's approval and a license that
  `deny.toml` allows; the approved ones are listed in the root `Cargo.toml` and the crate manifests.
  `zip` is limited to deflate. Font: Plus Jakarta Sans, vendored under `ui/assets/fonts`
  (OFL), is the default; the settings offer installed fonts for the app and for PDFs, and a family that is missing
  or cannot be embedded falls back to it.
- Long or background work (versions, maintenance, import) runs through
  `jobs::JobRunner`: one worker owns the `Workspace`, priority user > maintenance.
  The UI submits jobs with a completion callback that always fires (with an error if the job
  panicked), which `app` forwards with `upgrade_in_event_loop`; nothing polls per frame. Threads are never killed. The UI never touches the database directly.
  Blob cleanup runs on the same worker, so it never overlaps a write. The one exception is the full check after opening (`jobs::FullCheckRun`): it reads
  on a read-only connection and thread of its own so it never holds the worker, and dropping it (on close)
  interrupts it and joins the thread.
- Every database page carries a checksum (`cksumvfs`, vendored unchanged in `crates/storage/c`, except the source
  line at its top). Every connection is opened through `db::connect`, which first finishes SQLite's start: the
  checksums are registered there, and a connection opened meanwhile would write pages without them.
- Opening runs the quick check (`PRAGMA quick_check`; every page read is compared with its checksum). The full
  check (`integrity_check`, and whether the entries add up) follows in the background; damage becomes a notice.
  Versions and backups carry a `.sha256` and are checked in full before use. A blob is checked against its name
  on every read.
- A blob is written before the row that names it and deleted only when neither the database nor a kept
  version names it. The same content is stored once.
- Every format carries a version: `user_version`, export manifests.
  A newer version than known is refused.
- Files are written atomically (temp file, fsync, rename, directory fsync): `folio_fs::write_atomic`.
- No `unsafe` (`forbid`; only `folio-ui` has `deny`, because Slint's generated code allows it for its own vtables,
  and that crate holds no hand-written logic) and no `unwrap`/`expect`/`panic` outside tests (clippy warns).

## UI (`ui/` and `crates/app`)

The design is what `ui/design/` holds. New screens are designed and approved before any Slint is
written.

```text
ui/design/             tokens.slint (global, light and dark), components, one facade file
ui/pages/<area>/       pages by area (gate, shell, transactions, …), built only from ui/design
ui/pages/shared/       types and texts that more than one page uses
ui/translations/       <lang>/LC_MESSAGES/folio-ui.po
ui/assets/             font, icons (SVGs)
crates/ui/             compiles ui/, design rules and headless tests
crates/app/            startup, view models, jobs -> UI, files, preferences
```

- Pages never style anything themselves. A test over `ui/pages/**` rejects hex, rgb and hsl colours, length
  literals other than 0, literal radii, shadows and font sizes, and imports from anything but the design facade
  (so no `std-widgets`). Missing something? Add a component or token in `ui/design/`, never a one-off in a page.
- Every design number is a token in `ui/design/tokens.slint`. Prefer an existing token over a new one.
- Every component and state, light and dark, is in the component gallery (a dev-only window).
- Every control has an accessible role and label.
- Logic lives in Rust. `.slint` files hold layout, view state and wiring.
- Creating and editing open in the panel at the right edge: beside the page from `break-detail` on, as a sheet over
  it below. It asks before it drops typed input. A dialog over the page is only for what stops everything else:
  permanent deletion, going back to a version, an update. The start screens
  have no page beside them: their forms are one centred column.
- From `break-detail` on, the Month, Transactions, Plan and Wealth views keep a panel at the right edge, never
  empty: a summary of the view until something is picked, then that item with its actions at the bottom. There a
  click on a row picks it; below, it does what the panel's button would.
- Renderer: femtovg (OpenGL), software renderer if femtovg cannot start.
- Texts use Slint's translations: English in `@tr()` in the `.slint` files, German in
  `ui/translations/de/LC_MESSAGES/folio-ui.po` (without a context: run `slint-tr-extractor` with
  `--no-default-translation-context`), bundled into the binary (no `gettext` feature) and switched at
  runtime. Rust never builds visible strings: it passes values and codes. A test checks that every msgid has a
  German translation. Natural English (no "book"/"booking" for recording a transaction), fitting German, never
  word for word, amounts with an explicit sign, plurals through `@tr`'s plural form.
- The UI never blocks: it submits work to `JobRunner` and is called back on the event loop.
- Load only what is shown or requested. There is no "All" period and the history is never loaded whole: queries go
  through `workflow` by period, filter and page into a custom `slint::Model`; balances, totals, charts, budgets and
  subscription hints come from SQL aggregates or their own bounded queries. After a change only what is on screen is
  reloaded. One search, in the top bar (Ctrl K), covers pages, actions, names and all history; it runs in the database as
  a job, and only a misspelt name is corrected before the full-text search.
- Opening a workspace shows its opening steps, fed by the job.
- MSRV 1.100. `slint`, `slint-build` and `i-slint-backend-testing` are pinned to the same exact version.

## Testing the UI

- Benchmarks time opening and queries at 50k to 1M entries (`--ignored`, never in CI).
- A few headless tests (`i-slint-backend-testing`, element queries by accessible label) cover at least opening,
  saving and deleting, and run in CI (Linux only). There are no screenshot tests.
- Agents check looks and behaviour by driving the app through Slint's MCP server, against a fake-data workspace under
  `target/dev/` (`make dev`), light and dark. Never real data. The `mcp` feature is only passed on the command line
  (`--features slint/mcp`), never written into a `Cargo.toml`: it has no authentication and release builds must
  not contain it.

## Workspace on disk

```text
<workspace>/folio.db               SQLite with 16 KiB pages and 8 checksum bytes each; WAL, foreign keys, STRICT tables,
                               synchronous=FULL, fullfsync; UUIDs as 16-byte BLOBs, dates as Julian day
                               INTEGERs; FTS5 over entry
<workspace>/blobs/ab/<name>        attachments; named by SHA-256 of the content
<workspace>/versions/<uuidv7>-<reason>.db + .sha256
<workspace>/lock                   OS file lock: one process per workspace
<workspace>/damaged-<uuidv7>.db    a database that going back could not open or copy, with its WAL
```

The user names only the workspace folder. A version is a copy of the database made with the SQLite backup
API (not `VACUUM INTO`). It is written by idle maintenance (at most
daily), on closing and after an attachment is added or removed, each only when the database changed, and always by hand and before an
import, an import rollback, a category merge, deleting a category or an account, going back and a schema migration; a session
that ended without one gets it at the next opening. While a `damaged-*.db` exists no blob is deleted, and opening says so. Actions are
refused when `folio.db` was deleted, emptied or replaced under the open workspace. Retention: the newest 7 of the last 24
hours, the newest per day of the last 7 days, and always the newest overall. A safety version (before a risky step or a
migration) is also kept for its first 24 hours.

The backup folder is incremental: `<folder>/<workspace name>-<workspace id>/` with `snapshots/` and `blobs/`.

A workspace or backup folder that holds a link or a special file where Folio reads, writes or deletes is refused.

The export holds the current state only: the ZIP, readable without Folio (a test fails when a table is neither
exported nor listed as left out). Import reads it and a backup folder, into a new workspace with a new id.

## Language

Code, identifiers, schema and commits are in English. Comments and docs are English.
The GUI ships German and English; it follows the OS language (English unless German) until a
language is picked in the settings.

## Adding a schema change

The schema version is `PRAGMA user_version`. Migrations are in `MIGRATIONS` (`crates/storage/src/schema.rs`), at most
one per release and named after it (`V0_1`, `V0_2`); a release without a schema change has none. Opening an older
database writes a version (reason `migration`) before migrating.

- The migration of the next release is edited in place until it ships. Recreate dev workspaces then: one made with an
  earlier state of it keeps the old tables, and is only refused when a table, index, trigger or view is missing or new.
- A released migration is never changed. At each release add its hash to the test `a_released_migration_never_changes`.
- Every migration has a test that migrates a filled workspace of the release before it.
- Migrations are never merged or dropped: an update can jump over any number of releases, and the new version must
  open every older workspace.

## Commands

```sh
make check   # fmt-check, clippy -D warnings, tests (incl. 100-run crash loop, ~25 s,
             # and the headless UI tests), cargo deny, license notices and SPDX headers (needs cargo-about)
make fmt     # format
make dev     # run with Slint's MCP server against a fake-data workspace under target/dev/
make e2e-update             # the real app updates itself from a local server (Linux, jq, minisign); SHOW=1 to click through
make build                  # local release build with thin LTO, version dev-<commit>
make licenses               # generate the third-party notices (needs cargo-about)
make cksumvfs               # after a SQLite update (a storage test fails until then): read the diff, then commit
make install-desktop        # Linux: register the release build so Wayland shows the icon
```

Releases build on native GitHub runners: Linux x86_64 and aarch64 (tar.gz binary,
deb and rpm via `packaging/nfpm.yaml`, AppImage via `packaging/appimage.sh`, all from `packaging/linux.sh`), one universal macOS
dmg (`packaging/macos.sh`, ad-hoc signed, not notarized) and a Windows setup per architecture
(`cargo packager`, config in `crates/app/Cargo.toml`), plus `SHA256SUMS`. `release.yml` calls one
workflow per platform (`linux.yml`, `macos.yml`, `windows.yml`). Wayland shows a window icon only through the `.desktop` file named like the
app id: deb and rpm install it, the AppImage offers "Add to app
menu" at the first start and in the settings, the tar.gz has none.

The notes shown before an update come from the commit subjects (`packaging/notes/README.md`). `release.yml` signs
`latest.json` (`packaging/update-list.sh`) with the key in the `release` environment; its public key and the spare's
are in `crates/online/update-keys.txt`. To move to another server, upload the files there (`latest.json` and its
signature last), release a version with the new `update::FEED`, and keep publishing the list on GitHub for older
installs.

## Git

- Work on a branch named `type/description` and open a pull request. CI MUST be green before the merge
  (`.github/workflows/ci.yml`: fmt, cargo deny, license notices, clippy and tests in one Linux job; skipped
  for changes to docs only). Windows and macOS are built only by the release workflow. Renovate (`renovate.json`) opens dependency
  pull requests weekly; majors and 0.x minors wait for approval on its dashboard, and nothing merges automatically. The maintainer MAY commit to `main` directly after `make check`.
- Use regular merges. Use squash or rebase only on request.
- Several small changes MAY share one batch pull request.
- Every commit of a pull request is signed off (DCO, `git commit -s`, `CONTRIBUTING.md`); pull requests opened by
  the maintainer or a dependency bot are exempt.
- Commit subjects (MUST) use the format `<type>(<scope>)!: <imperative lowercase subject>`. The changelog is built from the subjects.
- Allowed types: `feat`, `fix`, `perf`, `refactor`, `docs`, `chore`, `build`, `ci`, `test`, `style`. Use `<type>(deps)` for dependency bumps.
- Allowed scopes: one per crate (`core`, `fs`, `storage`, `workflow`, `export`, `importer`, `online`, `app`), plus `ui`, `deps`, `ci`, `docs`, `release`.
- Add `!` when the change breaks upgrading users. Examples: a schema migration that cannot be reversed, a changed export file format, changed runtime requirements. A footer alone is not enough.

```
feat(storage): add migration v2 for budgets
fix(export)!: rename a field of the export manifest
```
