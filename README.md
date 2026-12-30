# Folio

Folio is a personal finance manager for the desktop. It keeps your accounts, transactions,
budgets and receipts on your computer, not encrypted. Folio has no user account and
no cloud storage, and it does not connect to a network unless you turn on the download of exchange rates or the check for
updates.

Folio operates on Linux, macOS and Windows. The user interface is in English and in German.

## Contents

1. [Safety information](#1-safety-information)
2. [Install Folio](#2-install-folio)
3. [Make a workspace](#3-make-a-workspace)
4. [Open and close a workspace](#4-open-and-close-a-workspace)
5. [The main window](#5-the-main-window)
6. [Accounts and assets](#6-accounts-and-assets)
7. [Categories](#7-categories)
8. [Transactions](#8-transactions)
9. [Import a bank statement](#9-import-a-bank-statement)
10. [Overview and reports](#10-overview-and-reports)
11. [Planning](#11-planning)
12. [Undo, redo and keyboard shortcuts](#12-undo-redo-and-keyboard-shortcuts)
13. [Settings](#13-settings)
14. [Versions and backups](#14-versions-and-backups)
15. [Export and import](#15-export-and-import)
16. [Data protection](#16-data-protection)
17. [Messages](#17-messages)
18. [Build from the source code](#18-build-from-the-source-code)
19. [License](#19-license)

## 1. Safety information

**CAUTION:** Folio does not encrypt your data. Any person who can read the folder of a workspace can
read your data. Use disk encryption to protect it.

**CAUTION:** Set a backup to a second location. Local versions are in the workspace folder. Thus, a
defective disk can cause damage to the workspace and its versions together.

**CAUTION:** Do not change, move or delete the files in the workspace folder with a different
application. Folio can then not open the workspace correctly.

## 2. Install Folio

### 2.1 Download the package

1. Go to the releases page of the Folio repository on GitHub.
2. Download the package for your operating system and your processor. The file names show the
   processor as `x86_64` or `aarch64`. The `.deb` and Windows files use `amd64` or `x64`, and
   `arm64`. The macOS file is for all processors.
3. Download the file `SHA256SUMS`.
4. Do a check of the package with this command:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   ```

5. Make sure that the command shows `OK` for your package.

On Windows, use this PowerShell command. Make sure that the value is the same as the value for
the file in `SHA256SUMS`.

```powershell
Get-FileHash .\folio_<version>_x64-setup.exe
```

### 2.2 Install on Linux

| Package | Use it when | Command |
| --- | --- | --- |
| `.deb` | Your system is Debian, Ubuntu or a related system. | `sudo apt install ./folio_<version>_<arch>.deb` |
| `.rpm` | Your system is Fedora, openSUSE or a related system. | `sudo dnf install ./folio-<version>-1.<arch>.rpm` |
| AppImage | You do not want to install a system package. | `chmod +x Folio-*.AppImage`, then start the file. |
| `.tar.gz` | You want only the application file. | `tar -xzf folio-*.tar.gz`, then start `folio`. |

The `.deb` and the `.rpm` packages add Folio to the application menu.

To add the AppImage to the application menu:

1. Start the AppImage. At the first start, tick **Add Folio to your app menu** and click **Continue**.

To do this later:

1. Start the AppImage and open a workspace.
2. Go to **Settings** › **Appearance**.
3. At **Add to app menu**, click **Add**.

Folio puts a copy of the AppImage into the folder `~/.local/share/folio`. After this step, start
Folio from the application menu. You can delete the downloaded AppImage. To remove the menu entry,
click **Remove** in the same row.

**NOTE:** On Wayland, the window icon shows only when Folio is in the application menu.

### 2.3 Install on macOS

1. Open the file `Folio-<version>-macos-universal.dmg`.
2. Drag **Folio** into the folder **Applications**.
3. In **Applications**, open **Folio**. macOS shows a message and does not start the application.
4. Close the message.
5. Open **System Settings** › **Privacy & Security**.
6. In the section **Security**, click **Open Anyway** and enter your login password.
7. In the dialog, confirm that you want to open Folio.

**NOTE:** The macOS package has no Apple notarization. Thus, steps 3 to 7 are necessary at the
first start.

### 2.4 Install on Windows

1. Start the setup file for your processor: `x64` (Intel or AMD) or `arm64`.
2. If Windows shows **Windows protected your PC**, click **More info** and then **Run anyway**.
3. Do the steps of the setup.
4. Start Folio from the Start menu.

**NOTE:** The setup file has no code signature. Thus, Windows SmartScreen shows a message at the
first start.

To remove Folio, go to **Settings** › **Apps** › **Installed apps** in Windows. Folio does not
delete your workspaces.

### 2.5 Update Folio

At the first start, you can tick **Check for updates once a day**. Folio then asks GitHub once a
day (see 16). You can change this in **Settings** › **About Folio**. To check at once, click **Check now** there.

When a new version is available, click **Update…** and then **Download**. Folio checks the signature of the file.
Click **Restart now** to close the workspace, install the new version and start again, or **Later** to do it from
the notice when it suits you. If you close Folio first, nothing is installed. This works for the Windows setup,
the macOS app and the AppImage. For the deb, rpm and tar.gz packages, download the new one and
install it as before. If Folio cannot replace itself on macOS, a window with the new Folio opens: drag Folio onto
**Applications**.

## 3. Make a workspace

A workspace is a folder that contains your accounts, transactions and attachments. Only your user
account can read it (on Linux and macOS).

1. On the start screen, click **Create new workspace**.
2. In the field **Workspace name**, type a name.
3. Click **Folder** and select the folder that will contain the workspace. Folio makes a new
   folder with the workspace name in it. A folder with this name must not exist, or it must be empty.
4. Click **Create**.

## 4. Open and close a workspace

### 4.1 Open a workspace

Do one of these steps:

- Below **Recently used**, click the workspace.
- Click **Open another workspace …** and select the workspace folder.

To remove a workspace from the list **Recently used**, click **Remove from list**. Folio does not
delete the workspace folder.

**NOTE:** Only one Folio window can open a workspace at a time.

### 4.2 Close the workspace

Click **Close workspace** at the bottom of the navigation bar. When you close the Folio window, Folio
also closes the workspace.

## 5. The main window

The navigation bar on the left side opens the pages:

- **Overview**, **Transactions**, **Import** and **Reports**
- **Money**: **Accounts**, **Assets** and **Categories**
- **Planning**: **Calendar**, **Budgets**, **Goals** and **Regular payments**
- **Settings** and **Close workspace**.

To add a transaction from all pages, click **New transaction** at the top of the navigation bar.

To close a dialog and discard the changes, click **Cancel** or **X**, or push `Esc`.

## 6. Accounts and assets

The page **Accounts** shows the money you spend from and owe: bank accounts, cards, savings, cash
and loans. The page **Assets** shows what changes in value: investments, property and valuables.
Each has one currency. The totals are in the **Main currency**. A different currency counts only when the workspace has an exchange rate
for it. Archived accounts do not count. To select the main currency, go to **Settings**, then
**Currencies and rates**.

### 6.1 Add an account, investment, asset or loan

1. Go to **Accounts** and click **Add account**, or go to **Assets** and click **Add asset**.
2. Select the **Type**. On **Accounts**: **Checking**, **Credit card**, **Savings**, **Cash** or
   **Loan**. On **Assets**: **Investment** or **Asset**. When you edit one, you can select any type.
3. Type a **Name**.
4. Select the **Currency**.
5. Type the amount:
   - For an account, the **Opening balance**. For a debt, type a minus sign before the amount.
   - For an investment or an asset, the **Value**, and select the date of this value (**Value on**).
   - For a loan, the **Amount owed**, without a minus sign.
6. Optional: for an asset, type the **Change in value per year**, for example `-15` for a car.
   Folio then estimates the value.
7. Optional: type the **IBAN or account number** as your bank export shows it.
8. Click **Add**.

**CAUTION:** Make sure that the currency is correct. You cannot change the currency after you make
the account.

**NOTE:** When an account has an IBAN or an account number, the import selects this account
automatically. Payments to this account become transfers.

**NOTE:** To put money into an investment or to repay a loan, add a transfer. It does not count as
an expense.

**New value:** on the page **Assets**, click **Update value**, type the value and click
**Save value**. Folio shows a note when a value is more than 90 days old.

**Value over time:** click an investment or an asset to see its history. There you can also change
or delete a value, and click **Pay in** or **Take out** to add a transfer.

**Exchange rates:** see 6.3.

### 6.2 Edit, archive or delete an account

When you click an account or a loan, Folio shows its transactions. To edit an account, open the menu
**More** (`…`) of the account, click **Edit**, change the values and click **Save**.

Archive an account that you do not use at this time, for example a closed bank account. In the
menu of the account, click **Archive** and confirm. An archived account keeps its transactions and
its balance. You cannot add new transactions to it.
To use the account again, open the list **Archived** and click **Restore**.

**CAUTION:** When you delete an account, Folio also deletes all of its transactions, also the two
parts of each transfer. You cannot undo this step.

To delete an account:

1. In the menu of the account, click **Delete**.
2. Type the name of the account.
3. Click **Delete permanently**.

### 6.3 Exchange rates

Go to **Settings**, then **Currencies and rates**.

To enter a rate, click **Add rate**. A rate that you enter stays: a download does not overwrite it.

To download rates, below **Download exchange rates** select **Frankfurter** or **Custom**. The
download is **Off** until you select one.

- **Frankfurter**: a free service with the rates of central banks. You can type the address of your own
  Frankfurter server.
- **Custom**: type the address of a service. Folio replaces `{base}` with `EUR`, `{quote}` with a currency
  code, and `{from}` and `{to}` with dates (`2026-01-31`). The answer must be JSON. Type where it has the
  dates and the rates, for example `data[*].date` and `data[*].rate`. A rate is what 1 `{base}` is worth
  in `{quote}`. If the address holds a key, use `https`, so that others on the network cannot read it.

Click **Test** to see if the download works. Folio downloads at most once a day, when a workspace opens,
and when you click **Update now**. It downloads only the currencies that your accounts use. Folio downloads only the days that are new. The first time, and after you change the source, it also
downloads the last six years: from Frankfurter one rate a month for the time more than 90 days ago.

These settings apply to this computer only. They are not part of a workspace, an export or an app profile.
The list of rates shows the rates that you entered and the newest downloaded rate of each currency.

## 7. Categories

Categories have two levels: a main category and its sub-categories. Each main category has a
color.

### 7.1 Add categories

When you have no categories, you can add a set of usual categories: go to **Categories** and
click **Add suggestions**.

To add one category:

1. Click **New category**.
2. Type a name.
3. Optional: select a **Parent category**.
4. For a main category, select a **Colour** and an **Icon**. A sub-category uses those of its
   parent.
5. Click **Create category**.

### 7.2 Merge two categories

1. In the menu **More** (`…`) of the category that you want to remove, click **Merge into…**.
2. In the field **Merge into**, select the category that stays.
3. Click **Merge**.

Folio moves the transactions, the sub-categories and the import rules to the category that
stays. To undo the merge, push `Ctrl`+`Z`.

### 7.3 Archive or delete a category

To archive or delete a category, use the menu **More** (`…`) of the category.

You cannot select an archived category for new transactions. Transactions with this category keep
it. To use the category again, click **Restore**.

When you delete a category, its transactions stay but have no category. Folio also deletes its
sub-categories.

## 8. Transactions

A transaction is an income, an expense or a transfer.

Folio does not change a saved transaction. To correct a transaction, Folio adds a reversal and a
new transaction. Thus, the history of each transaction stays available.

### 8.1 Add a transaction

1. Click **New transaction** or push `Ctrl`+`N`.
2. Select **Expense**, **Income** or **Transfer**.
3. Type the **Amount** without a sign, for example `12.50`.
4. Select the **Account**.
5. Optional: type a **Description**.
6. Optional: select a **Category**.
7. Optional: type the **Payee** or the **Payer**.
8. Make sure that the **Date** is correct.
9. Optional: click **Add files** and select a receipt.
10. Click **Save** or push `Enter`.

### 8.2 Add a transfer

A transfer moves money between two of your accounts. It has one part in each account.

1. Click **New transaction**.
2. Select **Transfer**.
3. Type the amount.
4. Select the **From account** and the **To account**.
5. Click **Save**.

**NOTE:** The two accounts must have the same currency.

### 8.3 Find transactions

1. Go to **Transactions**.
2. Select the account, the category and the period.
3. Optional: in the field **Search**, type a word from the description, the payee or payer, the
   IBAN or the category name.
4. Click a transaction to see the panel **Details**.

### 8.4 Edit a transaction

1. Click the transaction.
2. In the panel **Details**, click **Edit**.
3. Change the values.
4. Click **Save**.

Folio saves the change as a reversal and a new transaction. The list shows only the newest version,
with the label **edited**.

### 8.5 Cancel a transaction with a reversal

A reversal is a transaction with the opposite amount. It cancels the transaction and keeps a record
of the correction.

1. Click the transaction.
2. Click **Reverse**.
3. Click **Reverse** in the dialog.

For a transfer, Folio cancels the two parts.

### 8.6 Delete a transaction

**CAUTION:** Folio deletes the transaction, its reversal, the other part of a transfer and its
attachments. You cannot undo this step.

1. Click the transaction.
2. In the panel **Details**, click **Delete**.
3. Select **I understand: deleting cannot be undone.**
4. Click **Delete permanently**.

### 8.7 Attachments

Folio accepts PDF, PNG and JPEG files with a maximum file size of 50 MB.

To add an attachment, click **Add files** in the dialog.

In the panel **Details**, the section **Attachments** has these controls:

- **View attachment**: Folio opens the file in the application of your system for images or PDF
  files.
- **Save attachment as**: Folio saves a copy.
- **Delete attachment**: Folio removes the file. The transaction does not change.

**NOTE:** For **View attachment**, Folio copies the file into a temporary folder. Folio deletes
this folder when you close the workspace.

### 8.8 Print or export the list

1. Go to **Transactions** and set the filters.
2. Click **Print** to open a PDF in your PDF viewer and print it there, or click **Export** to save a CSV file.

The output contains only the transactions that the filters show.

## 9. Import a bank statement

Folio imports the CSV files that you download from your bank. A bank profile tells Folio the
layout of the CSV file of one bank. Make one bank profile for each bank.

### 9.1 Make a bank profile

1. Download a CSV statement from your bank.
2. Go to **Transactions** and click **Import**.
3. Click the tab **Bank profiles**.
4. Click **New bank profile** and type a name.
5. Click **Choose CSV file …** and select the CSV file.
6. Make sure that **Delimiter**, **Encoding**, **Number format** and **Date format** are correct.
7. Make sure that Folio shows the correct line with the column names. If not, click the number of
   the correct line.
8. Click the head of each column and select the data in the column.
9. Make sure that **Preview, as Folio reads it** shows the rows correctly.
10. Click **Save**.

To make a rule from a row of a statement, open the menu **More** (`…`) of the row on the page
**Review** and click **Rule from this row**.

A bank profile must have a date column and an amount column. The description can use more than
one column. These columns are optional:

| Column | Function |
| --- | --- |
| **Counterparty** | The person or company that receives or sends the money. |
| **IBAN** | The account of the payee or payer. |
| **Bank category** | The category from your bank. Only rules use it. |
| **Bank reference** | The transaction number from your bank. Folio uses it to find duplicates. |

### 9.2 Import a file

1. Go to **Transactions** and click **Import**.
2. Select the **Account**.
3. Click **Choose your CSV file** and select the file.
4. Click **Next**.
5. Select the **Bank profile** and click **Next**.
6. Examine the rows on the page **Review**.
7. Click **Import … transactions**.

Before the import, Folio saves a version of the workspace.

**NOTE:** Folio does not import the same file two times.

### 9.3 Review the rows

The page **Review** shows the rows of the file, the sum of **Money in** and **Money out**, and the
**Balance afterwards**.

Folio marks a row as **Possibly already recorded** when a previous import has the same bank reference. When the
file has no bank reference, Folio compares the date, the amount and the text.

1. For each row, select or clear the check box.
2. Import a possible duplicate only when it is a different transaction.

### 9.4 Rules

A rule sets a category, a new description, a transfer account or the type (income or expense) on
the rows of an import. A rule compares one text of a row with a search text. The text is the description, the payee or payer,
the IBAN or the bank category. A rule ignores the difference between `A` and `a`.

Folio applies the rules from the top to the bottom. For each row, only the first rule that agrees
with the row applies.

**Global rules** apply to all bank profiles, after the rules of the bank profile. To stop the
global rules for one bank profile, clear **Apply global rules afterwards** in that profile.

To add a rule:

1. Go to **Transactions**, click **Import** and then click the tab **Bank profiles**.
2. Click the bank profile, or find the card **Global rules**.
3. Click **Add rule**.
4. After **If**, select the text and **contains**, **starts with** or **is**.
5. Type the search text.
6. After **then**, select a category.
7. Optional: click **More options** to select a **Type** or to replace the description. For the type
   **Transfer**, select the **Other account**.
8. Click **Save**.

To change the sequence, click the up or down arrow of a rule. To do a test of the rules, type a text
in the field **Rule test**.

### 9.5 Undo an import

To see what an import made, go to **Transactions**, click **Import**, click the tab **History** and
click **Show** at the import. **Back to import history** returns to the list.

To undo an import:

1. Go to **Transactions**, click **Import** and then click the tab **History**.
2. Find the import and click **Undo import**.
3. Click **Undo import** in the dialog.

Folio removes all transactions of this import, also their reversals and their changes. You can then
import the same file again.

## 10. Overview and reports

The page **Overview** shows cards, for example **Net worth**, **Savings rate** and
**Recent**. The **Net worth** card shows how your net worth changed. It names
currencies without an exchange rate, and rates and values that are old. The card **What you own**
shows a ring of the cash and accounts, investments and assets you have today, and lists your debts. Point at a part
to see its amount. The savings rate is the part of your income that stays after your expenses.

The **Get started** steps lead you through a new workspace. Click **X** to hide them on this computer.
To show them again, go to **Settings**, then **Workspace**, and click **Show again**.

To change the overview:

1. Click **Customize overview**.
2. Drag a card by its grip to move it. Drag its bottom right corner to change its size.
3. Click the eye icon to remove a card.
4. Open the settings of a card (the three dots) to set its period and currencies.
5. Click **Done**.

Each workspace keeps its own overview layout.

The page **Reports** shows **Cash flow**, **Spending by category**, **Net worth**
and **Largest payees** for the period and the currency that you select. Click **Print as PDF** or **Export CSV**
to print or save the reports.

## 11. Planning

### 11.1 Calendar

The **Calendar** shows the recorded transactions, the due payments and the notice deadlines of
each day. Click a day to see its details.

### 11.2 Budgets

A budget is a monthly limit for one category.

1. Go to **Budgets**.
2. Click the category.
3. Type the amount per month, or click the amount **Suggested**.
4. Push `Enter` or click **Save**.

The budget applies from the month that the page shows, and in all months after it. It continues
into the next years until you remove it or set a different amount for a later month.

- A new amount for an earlier month does not change a later one. The dialog shows the later change.
- **Remove budget** removes the budget from the month that the page shows. It also removes all
  later changes.

A budget of a category includes its sub-categories:

- If the budgets of the sub-categories add up to less, the page shows the amount that is not
  assigned to them.
- If they add up to more, the budget of the category increases to their sum. Your amount returns when
  the sum decreases.
- A category without its own budget shows the sum of the budgets of its sub-categories.
- Archived sub-categories do not count.

The suggested amount is the median of the 6 full months before the month that the page shows.

### 11.3 Savings goals

1. Go to **Goals**.
2. Click **New savings goal**.
3. Type a name and the **Target amount**.
4. Optional: set a **Target date**.
5. Below **Track progress from**, select one of these sources:
   - **Account**: the balance of the account.
   - **Category**: income in the category adds to the goal. Expenses in the category decrease
     the goal. **Count from** sets the first day that counts.
   - **Net worth**: your net worth.
6. Click **Create goal**.

When the goal has a target date, Folio shows the monthly sum that is necessary.

### 11.4 Regular payments

A regular payment is a payment or an income that occurs at a regular interval, for example rent or
a salary.

1. Go to **Regular payments**.
2. Click **New regular payment**.
3. Type the **Name**, select **Expense** or **Income**, type the **Amount** and select the
   **Account**.
4. Select the **Interval** and the **First due date**.
5. Optional: set the **Last due date**.
6. If it is a contract, select **It's a contract with a minimum term and notice period**.
   Then set **Minimum term ends**, **Notice period**, **Renews for** and **Remind me**.
7. Click **Add payment**.

Folio does not record due payments automatically. When a payment is due, do one of these steps:

- Click **Record**, examine the values and click **Save**.
- Click **Already recorded** when the transaction came in with an import.

Before a notice deadline, Folio shows a message.

The card **Detected regular payments** shows regular payments that are not planned yet. For
a payment, click **Add** or **Dismiss**.

## 12. Undo, redo and keyboard shortcuts

You can undo a reversal, a category merge, a budget change and a due payment that you recorded or
marked as recorded.

| Function | Keys |
| --- | --- |
| New transaction | `Ctrl`+`N` |
| Undo | `Ctrl`+`Z` |
| Redo | `Ctrl`+`Shift`+`Z` or `Ctrl`+`Y` |
| Save the dialog | `Enter` |
| Save a transaction | `Ctrl`+`Enter` |
| Close the dialog | `Esc` |

On macOS, use `Cmd` for `Ctrl`.

## 13. Settings

| Section | Setting | Function |
| --- | --- | --- |
| **Appearance** | **Theme** | Selects **System**, **Light** or **Dark**. |
| | **Language** | Selects English or German. With **System**, Folio uses the language of your system. |
| | **Date format** | Sets how Folio shows and reads dates. |
| | **Add to app menu** | Only for the AppImage. Refer to [section 2.2](#22-install-on-linux). |
| **Workspace** | **Close workspace** | Closes the workspace. The row **Location** shows the workspace folder. |
| | **Check now** | Examines the database and the attachments (**Data check**). |
| **Versions and backups** | | Refer to [section 14](#14-versions-and-backups). |
| **Export and app profile** | | Refer to [section 15](#15-export-and-import) and [section 13.1](#131-app-profile). |
| **Keyboard shortcuts** | | Shows the keyboard shortcuts. |
| **About Folio** | | Shows the version and the licenses. |

### 13.1 App profile

An app profile is a file with your categories, bank profiles, rules and settings. It does not
contain accounts or transactions. Use it to copy these items to a different workspace.

1. In the workspace that has the items, go to **Settings** › **Export and app profile** and click
   **Export profile …**.
2. Select the parts and save the file.
3. In the other workspace, go to the same section and click **Import profile …**.
4. Select the file and the parts.
5. Click **Import**.

When the workspace has a category or a bank profile with the same name, Folio does not change it.

A newer Folio reads the profiles of an older one. Folio 0.1.0 does not read newer profiles.

## 14. Versions and backups

### 14.1 Local versions

A version is a copy of the workspace at one time. Versions are in the workspace folder. Thus, they are not
a backup.

When the data changed, Folio saves a version:

- One time each day
- When you close the workspace
- Before an import, an undo of an import, a category merge, or a category or account deletion.

Folio keeps the newest 7 versions of the last 24 hours and one version for each of the last 7 days. A version saved before a risky step stays for 24 hours.

To go back to a version:

1. Go to **Settings** › **Versions and backups**.
2. At **Local versions**, click **Restore** next to the version.
3. Click **Restore**.

Folio saves the workspace as a version before it goes back.

### 14.2 Set a second location

A second location is a folder on a different disk, for example a USB stick or a network drive.
Folio makes a folder for your workspace in it. Each backup adds a copy of the database and only the
attachments that are not there yet.

If the disk is not connected, Folio tells you. It makes up the missed backup later. If you delete the folder of your
workspace on the disk, select the location again.

With **With every version**, each new version is also backed up. Folio makes a version when you add
or remove an attachment, before risky steps, when you close the workspace and at most daily.

1. Connect the disk.
2. Go to **Settings** › **Versions and backups**.
3. At **Second location**, click **Choose folder** and select a folder on the disk.
4. At **Back up to the second location**, select **With every version**, **Daily**, **Weekly** or
   **Manual only**.
5. At **Backups kept there**, select the number of backups. Folio also keeps the newest backup of
   each of the last 7 days.

To stop the backups, click **Remove**. Folio does not delete the backups on the disk.

## 15. Export and import

**Export everything as ZIP …** writes all data in open formats, to use it without Folio or to make
a new workspace from it. Go to **Settings** › **Export and app profile** and click the button.

**CAUTION:** Keep the file as safe as a bank statement.

The ZIP file contains `README.txt`, the folder `data/` (all records as JSON), `transactions.csv` for
spreadsheets and the folder `attachments/`.

### 15.1 Import into a new workspace

You can make a new workspace from a `.zip` export or a backup folder. The source does not change.

1. On the start screen, click **Import a workspace**.
2. Click **Choose a file** and select the `.zip` file, or click **Choose a backup folder** and
   select the folder of the workspace in your second location.
3. Type a name and select the folder that will contain the new workspace.
4. Click **Import**.

The new workspace has no second location. Set one again.

## 16. Data protection

Folio keeps your data in a workspace folder on your computer. Folio has no user account and no server.

Folio sends no data, unless you click **Check now** (2.5) or turn on one of these:

- The download of exchange rates (6.3).
- The check for updates (2.5).

| | Check for updates | Download of exchange rates |
| --- | --- | --- |
| Who gets the request | [GitHub](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement) | [Frankfurter](https://frankfurter.dev) (`api.frankfurter.dev`), or the server that you type in |
| When | At most once a day, when you click **Check now**, and when you download an update | When Folio updates the rates, and when you click **Test** |
| What it gets | Your IP address and the usual data of a web request, for example the name and version of the program library that sends it | The same, and the currency codes and the dates |

Neither sends amounts, names, transactions or files.

Folio does not encrypt your data. The file permissions of your system and disk encryption protect
it. A person or a program that can read the folder can read the data.

### 16.1 Integrity checks

Folio finds damaged data, for example after a defect of a disk:

| Check | When |
| --- | --- |
| A checksum of each database page | Each time that Folio reads the page |
| Quick database check (`PRAGMA quick_check`) | At each opening |
| Full database check, and whether each transaction adds up | After each opening, and before Folio goes back to a version |
| SHA-256 name of an attachment | Each time that Folio reads the attachment |
| SHA-256 file of each version and backup (`.sha256`) | Before Folio uses the copy |
| SHA-256 hash and size of each file in the manifest of a `.zip` file | Before an import |

Folio writes each file to a temporary file first and then replaces the previous file. Thus, a stop
of the power supply does not cause a damaged file. Folio writes an attachment before the database
refers to it, and deletes it only when no database copy refers to it.

### 16.2 Limits

**NOTE:** The checksums have no key. They find damage, not a change that a person makes on purpose.

**NOTE:** A checksum does not contain the page number. Thus, a page written to a wrong place passes it.

**NOTE:** After a crash of Folio, a damaged part of the write-ahead log (`folio.db-wal`) removes the
last changes without a message.

### 16.3 The workspace folder

| Item | Contents |
| --- | --- |
| `folio.db` | The database |
| `blobs/` | The attachments |
| `versions/` | The local versions |
| `lock` | Prevents a second Folio window on the same workspace |

## 17. Messages

| Message | Cause | Correction |
| --- | --- | --- |
| **This workspace is already open in another window.** | A different Folio window uses the workspace. | Close the other window. |
| **This folder holds no workspace.** | The folder is not a workspace folder. | Select the folder that contains `folio.db`. |
| **This file was imported before.** | You imported this file before. | To import the file again, undo the first import. |
| **Folio can’t read this file with this profile.** | The CSV file has a different layout. | Select the correct bank profile or edit the profile. |
| **Database damaged** | Folio cannot read the database. | Click **Restore the last version**. |
| **The data check found damage in the workspace** | The check after opening found a damaged database. | Go back to a recent version. Refer to [section 14.1](#141-local-versions). |
| **Check your backup folder** | Folio went back to a version and could not read the backup settings. | Go to the settings and select the backup folder again. |
| **… attachment is missing.** | The file of an attachment is not in the workspace. | Restore a version or a backup that contains the file. |

## 18. Build from the source code

You must have Rust 1.100 or a newer version and a C compiler.

```sh
git clone https://github.com/dombyte/folio.git
cd folio
make build
target/release/folio
```

A release build needs the license notices, which `make build` generates with cargo-about
(`cargo install cargo-about --version 0.9.3 --locked --features cli`). Build releases through `make`: a plain
`cargo build --release` embeds whatever list is already there, which may be out of date.

Without `make` (usual on Windows), run these two commands in Git Bash instead:

```sh
sh packaging/licenses.sh
cargo build --release
```

On Linux, `make install-desktop` adds the build to the application menu. `make check` does all
checks (needs cargo-deny and cargo-about). For the rules for contributors, refer to [AGENTS.md](AGENTS.md).

## 19. License

Copyright © 2026 dombyte. Licensed under the [Apache License, Version 2.0](LICENSE); refer also
to [NOTICE](NOTICE). Folio is distributed WITHOUT ANY WARRANTY. Contributions come in under the
same license with a DCO sign-off, refer to [CONTRIBUTING.md](CONTRIBUTING.md).

Folio contains open-source components by other authors under their own licenses (MIT, Apache 2.0,
BSD, MPL 2.0, OFL and others). Every package ships them as `THIRD-PARTY-LICENSES.txt`, and the app
lists them under Settings > About. The list is generated at build time (`make licenses`).
