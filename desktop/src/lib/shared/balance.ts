/**
 * Balances as they're typed in and shown. What's owed on a credit card or loan
 * is stored as a negative number, but typed and shown without the minus. The
 * core turns what's typed into what's stored: Account::stored_balance.
 */
import type { BalanceClassification } from "./AddOrUpdateAccountForm.svelte";
import { formatInCurrency } from "./currencyStore.svelte";

export const OWED_HINT = "Amount owed (will be stored as negative)";

/**
 * An amount someone typed, or null if it isn't one. Commas only separate
 * thousands: 12,50 is refused, or it could end up as 12 or 1250. A field with
 * type="number" gives a number.
 */
export function parseAmount(typed: string | number | null | undefined): number | null {
  const text = String(typed ?? "").replace(/[\s\p{Sc}]/gu, "");
  const isAmount = /^[+-]?(\d+|\d{1,3}(,\d{2,3})*,\d{3})?(\.\d*)?$/.test(text) && /\d/.test(text);
  return isAmount ? Number(text.replaceAll(",", "")) : null;
}

/** An amount that may be left out. */
export function parseOptionalAmount(typed: string | null | undefined): number | null {
  const amount = parseAmount(typed);
  if (amount === null && typed?.trim()) throw new Error(`"${typed}" isn't an amount like 1,234.56`);
  return amount;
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
export function shownBalance(balance: number, classification: BalanceClassification, currency: string): string {
  if (classification === "asset") return formatInCurrency(balance, currency);
  return (balance > 0 ? "+" : "") + formatInCurrency(Math.abs(balance), currency);
}
