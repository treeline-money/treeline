# How Treeline is meant to behave

These rules are on purpose. If the code does something else, the code is wrong.
If a change needs one of them to be different, ask first.

## Signs

- Money that leaves is negative, money that comes in is positive.
- What you owe on a card or loan is stored as a negative balance. You type it
  without a minus, and it's shown without one.
- A card with a plus sign is overpaid: the bank owes you.
- Net worth is every account's latest balance, added up. Nothing gets flipped.

## Dates

- A day is the user's own day, not London's. Transactions and typed balances
  have a day and no time zone.
- A balance is what an account had at the **end** of that day.

## Balances

- The latest balance counts, whoever it came from. One you type is for the end of
  that day, so it beats what the bank sent that day.
- **Importing a CSV corrects balances.** For the days a file covers, the file is
  right: balances that don't agree with it are replaced or removed, also ones
  from your bank or typed by hand. Balances from before the file stay. You see
  the list first, and can turn it off.
- **Recalculate** does the same for the whole account, or for the dates you
  choose, starting from one balance you know.

## Currency

- **Each account has its own currency.** A new one gets the one from Settings, in the
  app and with `tl import`, unless you choose another.
- You can change it when you edit the account. The amounts stay the same: it only says
  what they're in. For a synced account, the bank says which one it is.
- **Net worth has one total for each currency.** They're never added together, because
  there are no exchange rates.
- A transaction has the currency of its account. If you select several, you get a sum
  for each currency.
- **Plugins show one currency at a time.** With several, there's a switch at the top.
  With one, everything looks like it always did.
- What you make in a plugin (a budget category, a goal, a planned payment, an emergency
  fund) is in one currency, and only counts accounts and transactions in that one. What
  you made before you had several gets the currency of the accounts it's about, or the
  one from Settings.
- `tl doctor` and `tl holdings` say which currency an amount is in, and holdings in
  different ones aren't added together.

## Transactions

- **Importing the same file twice adds nothing.** Rows count as the same if the
  account, day, amount and description match. If a file has three identical
  rows and one is already there, two are added.
- **Syncing only adds.** A transaction that's already here is never changed by a
  later sync, so your edits are safe.
- **Nothing the bank has gets left out.** Each account continues where it stopped,
  however long it was away, and whatever the other accounts have. That's up to when
  the bank gave everything it had, not the account's latest transaction: a quiet
  account doesn't make every sync a long one. A new account gets everything, also
  one you removed that comes back.
- **A sync asks no more than it has to**, and never SimpleFIN for more than 45 days
  at once. When nothing is wrong with the banks, there are no warnings.
- **Only settled transactions are synced.** Pending ones are left out, because
  they can change, disappear, or come back under another id and be here twice.
  Handling them needs a plan first: how a pending one is matched to the settled
  one, and what happens to the edits made in between.
- **Deleting hides.** A deleted transaction stays in the database, so a sync
  doesn't bring it back.
- **A split** hides the original and shows its parts, which add up to it.
  Unsplitting does the opposite. A part can't be split again.
- **Undo Import** removes what the import added and brings back the balances it
  replaced.

## Files from banks

- **A file is imported without any settings if it says enough by itself**: where its
  headers are, what the columns hold, and how it writes numbers. What it doesn't say is
  left for you to choose. An amount is never guessed at.
- **Purchases with a card are negative, however the bank writes them.** What's in a debit
  column is money out, of any account. If you imported into the account before, the signs
  stay the way they were, or the same row would be there twice.
- **The bank's categories become tags if you want them to.** The app suggests it only as
  long as you have no tags at all.
- A new account has to say what kind it is, because that decides about its signs.
- **An AI gets a preview first.** Nothing is saved until it asks a second time, and an
  import can be taken back. On a hub, it can't open files.

## Tags and rules

- A rule only adds tags. It never removes any.
- Rules run on new transactions. For existing ones you have to ask for it.
- Every rule that matches applies, not just the first.

## Several computers

- Changes from different computers are merged.
- **A transaction or account both got from the bank is there once**, with the tags
  and notes from both.
- That also holds if one of them got it again, after a backup was restored or an
  account removed.
- **What's in a file is there once too**, if two computers import the same file or two
  that overlap before they sync. Like importing both on one computer.
- **Restoring a backup takes back what people did since then, not what the bank
  sent.** On the next sync with the hub, those transactions come back.
- If both changed the same thing, you're asked. Treeline never picks a side.
- **You're only asked about what people did.** For sync times, the bank's balance
  and the day's investments, the newest wins. The same tags in another order
  aren't a change.
- If you're asked about a split transaction or a removed account, your answer is
  for everything in it.
- A computer looks at the hub before it asks the bank for anything.
- Before a computer takes over the hub's data, it makes a backup.
- A merge never takes a password away: what comes out is encrypted if this
  computer's data is.
- A computer that doesn't have the password of the hub's data says so. It never
  replaces that data by itself.
- **Turning the password on or off on a computer does the same to the hub's data**,
  the next time that computer syncs. Older backups keep the password they had.
- Whenever the hub or a computer is stopped, even while it takes over data or its
  password is turned on or off: it has the old data or the new, and that can be
  opened. Data that nobody could open is refused.

## First steps

- As long as there are no accounts, the app asks how you want to start. Not in the demo,
  and not after "Start Manual".
- **The demo shows what Treeline can do**: it opens on net worth, with a budget. For that
  it installs those two plugins, which stay when you leave it.
- Opening the demo again only adds the days since the last time.
- **The app opens with the tabs you had last time on that computer.** Without any, on net
  worth, or on the accounts if that plugin isn't there. Never on an empty page.
- Installing, updating or removing a plugin works right away, without a restart.

## In general

- An action happens completely or not at all. If Treeline is stopped, the power
  goes off or the disk is full in the middle of a save, everything from before it is
  still there.
- If something can't be read or saved, Treeline says so. It never skips it
  quietly.
- What changes your data is in the core, once. The app and `tl` only call it.
- Previewing a write runs it on a copy. The SQL never gets to the real database.
