/**
 * Balances as they're typed in and shown. What's owed on a credit card or loan
 * is stored as a negative number, but typed and shown without the minus.
 * The core has the same rule: Account::stored_balance.
 */
import type { BalanceClassification } from "./AddOrUpdateAccountForm.svelte";
import { formatUserCurrency } from "./currencyStore.svelte";

export const OWED_HINT = "Amount owed (will be stored as negative)";

/** A typed balance the way it's stored, or null if it isn't a number. */
export function storedBalance(
  typed: string | number | null | undefined,
  classification: BalanceClassification
): number | null {
  const balance = parseFloat(String(typed ?? "").replace(/[^0-9.-]/g, ""));
  if (isNaN(balance)) return null;
  return classification === "liability" ? -Math.abs(balance) : balance;
}

/**
 * A stored balance the way it's typed, to fill in a form with. Nothing for a
 * card that's overpaid: saving that again would turn it into a debt.
 */
export function typedBalance(balance: number, classification: BalanceClassification): string {
  if (classification === "asset") return balance.toFixed(2);
  return balance > 0 ? "" : Math.abs(balance).toFixed(2);
}

/** What's owed is shown without a minus. A plus means the card is overpaid. */
export function shownBalance(balance: number, classification: BalanceClassification): string {
  if (classification === "asset") return formatUserCurrency(balance);
  return (balance > 0 ? "+" : "") + formatUserCurrency(Math.abs(balance));
}
