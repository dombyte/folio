#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 dombyte
# SPDX-License-Identifier: Apache-2.0

"""End-to-end test of the real app: `make e2e`. Made-up data in a temporary folder, no window.

The headless tests in `crates/app` check every screen in one process; this one checks what they cannot:
the binary, its file dialogs, what lands on disk, and that it is still there after a restart.
"""

import shutil
import sqlite3
import sys
import tempfile
import zipfile
from pathlib import Path

sys.dont_write_bytecode = True
from harness import App, build  # noqa: E402

CONTROL, RETURN, ESCAPE = "\u0011", "\n", "\u001b"
STATEMENT = "Datum;Betrag;Verwendungszweck;Name\n01.12.2026;-3,50;Kaffee;Cafe Nord\n02.12.2026;12,00;Zurueck;Laden\n"


def step(text):
    print(f"- {text}", flush=True)


def header(workspace):
    return (workspace / "folio.db").read_bytes()[:15]


def blobs(folder):
    return [f for f in (folder / "blobs").rglob("*") if f.is_file()]


def contents(workspace):
    return sorted(f.read_bytes() for f in blobs(workspace))


def create_workspace(app, name):
    first = app.find("Create a workspace", "Button")
    app.press("Create a workspace" if first else "New workspace")
    app.answer(app.dir)
    app.press("Change location")
    app.wait(str(app.dir))
    app.fill("Name", name)
    app.press("Create workspace")
    return app.dir / name


def new_account(app, name, opening):
    app.press("Wealth")
    app.press("Add account or asset")
    app.press("Add account")
    app.fill("Name", name)
    app.fill("Opening balance", opening)
    app.key(RETURN)
    app.wait(f"{name}")
    app.gone("Opening balance")


def add_files(app):
    # Below the fold of the form in a window of this height.
    app.until("the attachment button", lambda: app.scroll_down(x=900) or app.shows("Attach a file"))
    app.press("Attach a file")


def new_transaction(app, amount, payee):
    app.key(CONTROL, "n")
    app.fill("Amount", amount)
    app.fill("Shop, company" if app.find("Shop, company") else "Employer, client", payee)
    app.key(RETURN)
    # The list's column head is called "Amount" too; the form's buttons are not.
    app.gone("Save and add another")


def ledger(app, workspace):
    step("accounts, a category and transactions")
    new_account(app, "Giro", "100")
    new_account(app, "Savings", "0")
    app.menu("Settings")
    app.press("Categories")
    app.press("New category")
    app.fill("Name", "Groceries")
    app.key(RETURN)
    app.wait("Groceries")

    app.press("Transactions")
    new_transaction(app, "12,34", "Zebra")
    new_transaction(app, "80", "Market")
    app.wait("Zebra, −12.34 €", "ListItem")

    step("edit, split, reverse, undo and delete")
    app.press("Zebra, −12.34 €", "ListItem")
    app.press("Edit")
    app.fill("Amount", "20")
    app.press("Save")
    app.wait("Zebra, −20.00 €", "ListItem")
    app.gone("Zebra, −12.34 €")
    app.press("Edit")
    app.until("the split link", lambda: app.scroll_down(x=900) or app.shows("Split into parts"))
    app.press("Split into parts")
    app.scroll_down(x=900)
    app.fill("Amount of part 1", "15")
    app.fill("Amount of part 2", "5")
    app.press("Save")
    app.gone("Amount of part 1")
    app.press("Reverse")
    app.press("Reverse", last=True)
    app.wait("Undo reversal")
    app.key(CONTROL, "z")
    app.wait("Reverse")
    app.gone("Undo reversal")
    app.press("Delete")
    app.press("I understand: deleting cannot be undone.", "Checkbox")
    app.press("Delete permanently")
    app.gone("Zebra, −20.00 €")

    step("one file attached to two transactions is stored once")
    bill = app.dir / "bill.pdf"
    bill.write_bytes(b"%PDF-1.4 made up\n%%EOF\n")
    for payee, amount in (("Bakery", "4"), ("Butcher", "9")):
        new_transaction(app, amount, payee)
        app.press(f"{payee}, −{amount}.00 €", "ListItem")
        app.press("Edit")
        app.answer(bill)
        add_files(app)
        app.until("the file in the form", lambda: app.scroll_down(x=900) or app.shows("bill.pdf"))
        app.press("Save")
        # The details column scrolls by itself, and starts at its top again once the saved entry is read.
        app.until("the attachment", lambda: app.scroll_down(x=900) or app.shows("View attachment"))
        app.press("View attachment")
    assert len(blobs(workspace)) == 1, blobs(workspace)
    app.until("the viewer was asked", lambda: (app.dir / "opened").exists())
    viewed = Path((app.dir / "opened").read_text().splitlines()[0])
    assert viewed.suffix == ".pdf" and viewed.read_bytes() == bill.read_bytes()


def statement(app):
    step("a bank profile, an import, its history and rolling it back")
    file = app.dir / "statement.csv"
    file.write_text(STATEMENT)
    app.press("Transactions")
    app.press("Import")
    app.press("Set up a profile for this bank…")
    app.answer(file)
    app.press("Choose CSV file …")
    app.wait("statement.csv")
    app.fill("Name", "Testbank")
    app.press("Save")
    app.press("Back to Transactions")
    for again in (False, True):
        app.answer(file)
        app.press("Choose your CSV file")
        app.wait("statement.csv")
        app.press("Check rows")
        if again:
            app.wait("This file was imported before.")
            break
        app.press("Import 2 transactions")
        app.press("Import another file")
    app.press("Import history")
    app.press(app.label_starting("Show the transactions of"))
    app.wait("Laden, +12.00 €", "ListItem")
    assert not app.shows("Market, −80.00 €")
    app.press("Back to import history")
    app.press(app.label_starting("Undo the import of"))
    app.press("Undo import", last=True)
    app.wait("No imports yet")


def safety_copies(app, workspace):
    step("a version, a backup folder and going back")
    usb = app.dir / "usb"
    usb.mkdir()
    app.menu("Settings")
    app.press("Backups")
    app.press("Save a version now")
    app.until("a version on disk", lambda: list((workspace / "versions").glob("*-manual.db")))
    new_account(app, "Temporary", "1")
    app.menu("Settings")
    app.press("Backups")
    app.press(app.label_starting("Restore "))  # newest first: the one saved above
    app.wait("Go back to this version?")
    app.press("Restore", last=True)
    app.gone("Go back to this version?")
    app.press("Wealth")
    app.wait("Giro")
    app.gone("Temporary")
    app.menu("Settings")
    app.press("Backups")
    app.answer(usb)
    app.until("the folder button", lambda: app.scroll_down() or app.shows("Choose folder"))
    app.press("Choose folder")
    app.press("Save a version now")  # each version is backed up
    app.until("a backup with the attachment", lambda: list(usb.glob("*/snapshots/*.db")) and blobs(next(usb.iterdir())))
    folder = next(usb.iterdir())

    step("an added attachment is in the backup at once")
    before = len(blobs(folder))
    receipt = app.dir / "receipt.pdf"
    receipt.write_bytes(b"%PDF-1.4 another one\n%%EOF\n")
    app.press("Transactions")
    app.press("Market, −80.00 €", "ListItem")
    app.press("Edit")
    app.answer(receipt)
    add_files(app)
    app.press("Save")
    app.until("the receipt in the backup", lambda: len(blobs(folder)) == before + 1)
    app.press("Close")
    return folder


def exports(app):
    step("the plain ZIP export")
    zip_file = app.dir / "export.zip"
    app.menu("Settings")
    app.press("Export and app profile")
    app.press("Export everything as ZIP …")
    app.answer(zip_file)
    app.press("Export", last=True)
    app.until("the export", lambda: zip_file.exists() and zipfile.is_zipfile(zip_file))
    with zipfile.ZipFile(zip_file) as z:
        assert z.testzip() is None
        assert {"manifest.json", "data/transactions.jsonl", "transactions.csv"} <= set(z.namelist())
        assert "Market" in z.read("transactions.csv").decode()
    return zip_file


def import_workspace(app, source, name, folder=False):
    app.press("Restore")
    app.answer(source)
    app.press("Choose a backup folder" if folder else "Choose an export")
    app.fill("Name", name)
    app.answer(app.dir)
    app.press("Change location")
    app.wait(f"Will be created as {app.dir / name}")
    return app.dir / name


def close(app):
    app.menu("Close workspace")
    app.wait("New workspace")


def has_history(app):
    app.press("Transactions")
    for row in ("Market, −80.00 €", "Bakery, −4.00 €"):
        app.wait(row, "ListItem")


def journey(app):
    step("a new workspace: readable by its owner only, with a checksum on every page")
    plain = create_workspace(app, "Plain")
    app.wait("No accounts yet", "Text")
    assert header(plain) == b"SQLite format 3"
    assert (plain / "folio.db").read_bytes()[20] == 8  # the bytes each page keeps for its checksum
    assert plain.stat().st_mode & 0o077 == 0 and (plain / "folio.db").stat().st_mode & 0o077 == 0

    ledger(app, plain)
    statement(app)
    backup = safety_copies(app, plain)
    zip_file = exports(app)

    step("restart: the workspace opens at once, with everything in it")
    close(app)
    app.stop()
    with sqlite3.connect(plain / "folio.db") as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    app.start()
    app.press("Plain")
    has_history(app)

    step("logout while open: the last change still gets its version")
    new_account(app, "Cash", "5")
    newest = lambda: max(p.name for p in (plain / "versions").glob("*.db"))  # retention caps the count
    before, process = newest(), app.process
    app.stop()  # SIGTERM
    assert process.returncode == 0, process.returncode
    assert newest() > before, "no version on the way out"
    app.start()
    app.press("Plain")
    close(app)

    step("the ZIP into a new workspace")
    imported = import_workspace(app, zip_file, "From ZIP")
    app.press("Restore workspace")
    has_history(app)
    assert len(blobs(imported)) == 2

    step("the backup folder into another workspace")
    close(app)
    restored = import_workspace(app, backup, "From backup", folder=True)
    app.press("Restore workspace")
    has_history(app)
    assert contents(restored) == contents(plain)


def main():
    build()
    workdir = Path(tempfile.mkdtemp(prefix="folio-e2e-"))
    app = App(workdir)
    try:
        app.start()
        journey(app)
    except BaseException:
        print(f"\nfailed; the files and app.log stay in {workdir}", file=sys.stderr)
        raise
    finally:
        app.stop()
    shutil.rmtree(workdir)
    print("e2e passed")


if __name__ == "__main__":
    main()
