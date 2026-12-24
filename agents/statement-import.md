# Anchored statement import agent

Use this playbook on the computer that runs Anchored. The goal is to bring new bank and card transactions into Anchored without Teller or Plaid.

## Rules

- Anchored stays on this machine at `http://127.0.0.1:3000` unless the user says otherwise.
- The user signs in to each bank or card site and completes MFA. Wait until the account pages are visible.
- Do not ask for, type, save, or repeat bank passwords, PINs, or one-time codes.
- Download the institution's official export: CSV, TSV, OFX, QFX, or QIF.
- Do not scrape page HTML for individual transactions when an export exists.
- Do not move money, change settings, or open unrelated pages.

## Steps

1. Confirm Anchored is up: `GET /api/health`.
2. List accounts: `GET /api/accounts`. Read the statement inbox path from `GET /api/inbox`.
3. For each account the user wants updated:
   - Open that institution in the browser.
   - If the session is signed out, stop and ask the user to sign in.
   - Download the latest statement or activity export.
   - Save it under the inbox folder named after the Anchored account, for example `Everyday Checking/export.csv`.
   - Or upload it: `tools/upload-statement.sh "Everyday Checking" /path/to/export.csv`.
4. Wait for the inbox scan, or confirm the upload JSON shows `ok: true`.
5. Check `GET /api/transactions` and tell the user how many rows were imported or skipped as duplicates.
6. Delete leftover downloads from the browser download folder after they are in the inbox or uploaded.

## Account matching

- Folder name or `account_name` must match the Anchored account name.
- If a bank export uses a generic filename such as `Activity.csv`, put it in the account folder or add `mapping.json` in the inbox.
- Create the Anchored account first on the Accounts page if it does not exist yet.
