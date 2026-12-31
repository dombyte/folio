// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Versioned schema migrations. Entry `i` migrates from version `i` to `i + 1`.
//!
//! Table and column names follow `core`
//! (account, entry, attachment, cancels, …).
//!
//! There is at most one migration per release, named after it. The one of the next release is edited in
//! place until it ships (recreate dev workspaces then); a shipped one is never changed (a test holds its hash).

pub(crate) const MIGRATIONS: &[&str] = &[V0_1, V0_2, V0_6];

const V0_1: &str = r"
CREATE TABLE setting (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE bank_profile (
    id                BLOB PRIMARY KEY,
    name              TEXT NOT NULL,
    delimiter         TEXT NOT NULL,
    encoding          TEXT NOT NULL,
    decimal_separator TEXT NOT NULL,
    date_format       TEXT NOT NULL,
    header_lines      INTEGER NOT NULL CHECK (header_lines >= 0),
    columns_json      TEXT NOT NULL,
    -- Whether the global rules apply to this profile.
    global_rules      INTEGER NOT NULL DEFAULT 1 CHECK (global_rules IN (0, 1))
) STRICT;

CREATE TABLE account (
    id                    BLOB PRIMARY KEY,
    name                  TEXT NOT NULL,
    kind                  TEXT NOT NULL CHECK (kind IN ('checking', 'savings', 'cash', 'credit_card')),
    currency              TEXT NOT NULL,
    opening_balance_cents INTEGER NOT NULL,
    archived              INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    bank_profile_id       BLOB REFERENCES bank_profile (id),
    -- IBAN, account or card number; picks the account on import.
    number                TEXT
) STRICT;

CREATE TABLE category (
    id        BLOB PRIMARY KEY,
    name      TEXT NOT NULL,
    parent_id BLOB REFERENCES category (id),
    color     TEXT,
    icon      TEXT,
    archived  INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1))
) STRICT;

-- Ids are UUIDs as 16 bytes and dates Julian day numbers: half the size of
-- text in every row and index, and nothing to parse on a full read.
CREATE TABLE entry (
    -- Stable row key (VACUUM keeps it): the search index and the insertion order use it.
    seq          INTEGER PRIMARY KEY,
    id           BLOB NOT NULL UNIQUE,
    -- The id of the first version, shared by every edit and reversal.
    thread       BLOB NOT NULL,
    date         INTEGER NOT NULL,
    currency     TEXT NOT NULL,
    description  TEXT NOT NULL,
    counterparty TEXT,
    counterparty_iban TEXT,
    -- The entry this one reverses; UNIQUE: an entry is reversed at most once.
    cancels      BLOB UNIQUE REFERENCES entry (id),
    -- Editing is a reversal plus a new entry; the new one names the entry it replaces.
    replaces     BLOB REFERENCES entry (id),
    -- Import rollback.
    import_run_id BLOB REFERENCES import_run (id),
    -- No foreign key: a deleted recurring item leaves its payments marked.
    recurring_id BLOB
) STRICT;

-- A transaction has two or more lines whose values add up to zero (checked by the app). date and
-- currency repeat the entry's for the indexes; entries never change, so they cannot drift.
CREATE TABLE line (
    entry_id    BLOB NOT NULL REFERENCES entry (id),
    position    INTEGER NOT NULL CHECK (position >= 0),
    date        INTEGER NOT NULL,
    currency    TEXT NOT NULL,
    account_id  BLOB REFERENCES account (id),
    category_id BLOB REFERENCES category (id),
    value       INTEGER NOT NULL CHECK (value <> 0),
    quantity    INTEGER NOT NULL CHECK (quantity <> 0),
    -- Duplicate candidates only, deliberately NOT unique.
    import_key  TEXT,
    PRIMARY KEY (entry_id, position),
    CHECK (account_id IS NULL OR category_id IS NULL)
) STRICT, WITHOUT ROWID;

-- Entries are immutable except for deleting as a whole; only a line's category may change, which
-- deleting or merging a category does.
CREATE TRIGGER entry_no_update BEFORE UPDATE ON entry
BEGIN SELECT RAISE(ABORT, 'entries are immutable'); END;
CREATE TRIGGER line_no_update
BEFORE UPDATE OF entry_id, position, date, currency, account_id, value, quantity, import_key ON line
BEGIN SELECT RAISE(ABORT, 'entries are immutable'); END;

-- One row per account line, as the lists and reports read them. The account lines come first, so
-- position 1 is a category line unless the entry is a transfer.
CREATE VIEW posting AS
SELECT e.seq AS seq, l.entry_id AS id, l.position AS position, l.account_id AS account_id, l.date AS date,
    l.quantity AS amount_cents, l.currency AS currency,
    CASE WHEN c.entry_id IS NULL THEN 'transfer'
         WHEN (l.value > 0) <> (e.cancels IS NOT NULL) THEN 'income' ELSE 'expense' END AS kind,
    e.description AS description,
    CASE WHEN m.entry_id IS NULL THEN c.category_id END AS category_id,
    e.counterparty AS counterparty, e.cancels AS cancels, l.import_key AS import_hash, e.replaces AS replaces,
    e.import_run_id AS import_run_id, e.counterparty_iban AS counterparty_iban, e.recurring_id AS recurring_id
FROM line l
JOIN entry e ON e.id = l.entry_id
LEFT JOIN line c ON c.entry_id = l.entry_id AND c.position = 1 AND c.account_id IS NULL
LEFT JOIN line m ON m.entry_id = l.entry_id AND m.position = 2
WHERE l.account_id IS NOT NULL;

-- The parts of the split entries, signed like the account line.
CREATE VIEW split AS
SELECT l.entry_id AS entry_id, l.position AS position, l.category_id AS category_id, -l.value AS amount_cents
FROM line l
WHERE l.account_id IS NULL AND EXISTS (SELECT 1 FROM line o WHERE o.entry_id = l.entry_id AND o.position = 2);

CREATE TABLE attachment (
    id             BLOB PRIMARY KEY,
    entry_id     BLOB NOT NULL REFERENCES entry (id),
    blob           TEXT NOT NULL,
    file_name      TEXT NOT NULL,
    mime           TEXT NOT NULL,
    size           INTEGER NOT NULL CHECK (size >= 0)
) STRICT;

CREATE TABLE recurring (
    id           BLOB PRIMARY KEY,
    account_id   BLOB NOT NULL REFERENCES account (id),
    amount_cents INTEGER NOT NULL,
    interval     TEXT NOT NULL,
    start_date   INTEGER NOT NULL,
    end_date     INTEGER,
    category_id  BLOB REFERENCES category (id),
    description  TEXT NOT NULL,
    payee        TEXT,
    note         TEXT NOT NULL,
    -- Planned only: the last due date recorded or marked done.
    settled_until INTEGER
) STRICT;

CREATE TABLE contract (
    id             BLOB PRIMARY KEY,
    recurring_id   BLOB NOT NULL REFERENCES recurring (id),
    term_until     INTEGER,
    notice_value   INTEGER,
    notice_unit    TEXT CHECK (notice_unit IN ('day', 'week', 'month')),
    renewal_months INTEGER,
    reminder_days  INTEGER NOT NULL DEFAULT 14
) STRICT;

CREATE TABLE budget (
    id           BLOB PRIMARY KEY,
    category_id  BLOB NOT NULL REFERENCES category (id),
    valid_from   INTEGER NOT NULL,
    amount_cents INTEGER NOT NULL
) STRICT;

CREATE TABLE savings_goal (
    id           BLOB PRIMARY KEY,
    name         TEXT NOT NULL,
    target_cents INTEGER NOT NULL,
    target_date  INTEGER,
    -- A goal on a category counts from this day.
    start_date   INTEGER NOT NULL,
    -- Progress comes from one account or one category.
    account_id   BLOB REFERENCES account (id),
    category_id  BLOB REFERENCES category (id)
) STRICT;

CREATE TABLE import_rule (
    id              BLOB PRIMARY KEY,
    -- NULL = global rule.
    bank_profile_id BLOB REFERENCES bank_profile (id),
    position        INTEGER NOT NULL,
    field           TEXT NOT NULL,
    operator        TEXT NOT NULL CHECK (operator IN ('contains', 'starts_with', 'equals')),
    pattern         TEXT NOT NULL,
    description     TEXT,
    category_id     BLOB REFERENCES category (id),
    kind            TEXT CHECK (kind IN ('income', 'expense', 'transfer')),
    -- Rule type transfer: the target account of the Umbuchung.
    transfer_account_id BLOB REFERENCES account (id)
) STRICT;

CREATE TABLE import_run (
    id              BLOB PRIMARY KEY,
    -- Rejects a second import of the same file.
    file_hash       TEXT NOT NULL UNIQUE,
    bank_profile_id BLOB REFERENCES bank_profile (id),
    imported_at     TEXT NOT NULL,
    row_count       INTEGER NOT NULL CHECK (row_count >= 0)
) STRICT;

-- The list order, newest first (date, then the UUIDv7 id), read straight from the index.
CREATE INDEX line_date ON line (date, entry_id) WHERE account_id IS NOT NULL;
-- With the quantity, a balance is summed from the index alone.
CREATE INDEX line_account ON line (account_id, date, quantity) WHERE account_id IS NOT NULL;
CREATE INDEX line_category ON line (category_id, date) WHERE category_id IS NOT NULL;
CREATE INDEX line_import_key ON line (import_key) WHERE import_key IS NOT NULL;
CREATE INDEX entry_thread ON entry (thread);
CREATE INDEX entry_replaces ON entry (replaces);
CREATE INDEX entry_import_run ON entry (import_run_id);
CREATE INDEX attachment_entry ON attachment (entry_id);
-- Budgets: one row per change, so at most one per category and month.
CREATE UNIQUE INDEX budget_month ON budget (category_id, valid_from);
-- One contract per recurring entry.
CREATE UNIQUE INDEX contract_recurring ON contract (recurring_id);

-- Full-text search: FTS5 with the trigram tokenizer (substring, case-insensitive) over the
-- entry table itself (external content, keyed by entry.seq), kept by triggers: no copy of the text.
CREATE VIRTUAL TABLE entry_fts USING fts5 (
    description, counterparty, counterparty_iban, content = 'entry', content_rowid = 'seq', tokenize = 'trigram'
);
CREATE TRIGGER entry_fts_insert AFTER INSERT ON entry BEGIN
    INSERT INTO entry_fts (rowid, description, counterparty, counterparty_iban)
        VALUES (new.seq, new.description, new.counterparty, new.counterparty_iban);
END;
CREATE TRIGGER entry_fts_delete AFTER DELETE ON entry BEGIN
    INSERT INTO entry_fts (entry_fts, rowid, description, counterparty, counterparty_iban)
        VALUES ('delete', old.seq, old.description, old.counterparty, old.counterparty_iban);
END;
";

// SQLite cannot widen a CHECK, so `account` is made again. Dropping it leaves its references open until the
// rows are back, which only a deferred check allows.
const V0_2: &str = r"
PRAGMA defer_foreign_keys = ON;
CREATE TEMP TABLE account_keep AS SELECT * FROM account;
DROP TABLE account;
CREATE TABLE account (
    id                    BLOB PRIMARY KEY,
    name                  TEXT NOT NULL,
    kind                  TEXT NOT NULL CHECK (kind IN ('checking', 'savings', 'cash', 'credit_card', 'investment', 'asset', 'loan')),
    currency              TEXT NOT NULL,
    opening_balance_cents INTEGER NOT NULL,
    archived              INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    bank_profile_id       BLOB REFERENCES bank_profile (id),
    -- IBAN, account or card number; picks the account on import.
    number                TEXT,
    -- Assets: how the value changes a year, in hundredths of a percent.
    yearly_rate_bp        INTEGER CHECK (yearly_rate_bp BETWEEN -10000 AND 10000)
) STRICT;
INSERT INTO account SELECT *, NULL FROM account_keep;
DROP TABLE account_keep;

-- What an investment or asset was worth at the end of a day, entered by hand.
CREATE TABLE valuation (
    account_id  BLOB NOT NULL REFERENCES account (id),
    date        INTEGER NOT NULL,
    value_cents INTEGER NOT NULL CHECK (value_cents >= 0),
    PRIMARY KEY (account_id, date)
) STRICT, WITHOUT ROWID;

-- How much of a currency one euro buys on a day, in 1e-8.
CREATE TABLE rate (
    currency TEXT NOT NULL,
    date     INTEGER NOT NULL,
    per_eur  INTEGER NOT NULL CHECK (per_eur > 0),
    by_hand  INTEGER NOT NULL CHECK (by_hand IN (0, 1)),
    PRIMARY KEY (currency, date)
) STRICT, WITHOUT ROWID;
";

// Regular transfers. With it, older versions also refuse a workspace that holds a transfer between currencies.
const V0_6: &str = r"
ALTER TABLE recurring ADD COLUMN to_account_id BLOB REFERENCES account (id);
";
