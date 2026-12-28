/**
 * Accounts can have different currencies. There are no exchange rates, so amounts in
 * different ones are never added together: a view shows one currency at a time.
 *
 * What people make themselves (a budget category, a goal, a planned payment) belongs to
 * one currency. As long as there's only one, that isn't written down: it's simply the
 * one that everything has.
 *
 * This is part of the plugin, not of the app, so it also works in older versions of it.
 */
import type { PluginSDK } from "./index.js";

/** The one from Settings comes first. */
function inOrder(currencies: string[], userCurrency: string): string[] {
  return [...new Set(currencies)].sort(
    (a, b) => Number(b === userCurrency) - Number(a === userCurrency) || a.localeCompare(b),
  );
}

/** The currency of these accounts, if they all have the same one. */
export async function currencyOfAccounts(sdk: PluginSDK, ids: string[]): Promise<string | null> {
  if (ids.length === 0) return null;
  const rows = await sdk.query<unknown[]>(
    `SELECT DISTINCT currency FROM accounts WHERE account_id IN (${ids.map(() => "?").join(", ")})`,
    ids,
  );
  return rows.length === 1 ? ((rows[0][0] as string) || null) : null;
}

/**
 * The currencies to choose from: those in `source` ("accounts" or "transactions"), and
 * those of what's in `tables`. The one from Settings comes first. With only one, there's
 * nothing to choose, and everything can stay as simple as it is without this.
 *
 * `tables` are your plugin's own, and need a `currency VARCHAR` column. When there turn
 * out to be several currencies, every row in there that doesn't say which one it has gets
 * the usual one: from Settings, if there's an account that has it. `decide` can do better
 * than that before, for rows that say which accounts they're about.
 *
 * @example
 * ```typescript
 * const currencies = await loadCurrencies(sdk, "transactions");
 * const several = currencies.length > 1;
 * const spending = await sdk.sql(
 *   `SELECT SUM(-amount) AS total FROM transactions
 *    WHERE amount < 0 ${several ? "AND currency = ?" : ""}`,
 *   several ? [chosen] : [],
 * );
 * sdk.currency.format(spending[0].total, chosen);
 * ```
 */
export async function loadCurrencies(
  sdk: PluginSDK,
  source: "accounts" | "transactions",
  tables: string[] = [],
  decide?: () => Promise<void>,
): Promise<string[]> {
  const user = sdk.currency.getUserCurrency();
  const distinct = async (table: string) => {
    const rows = await sdk.query<unknown[]>(
      `SELECT DISTINCT currency FROM ${table} WHERE currency IS NOT NULL AND currency != ''`,
    );
    return rows.map((row) => String(row[0]));
  };
  const used = inOrder(await distinct(source), user);
  const planned = (await Promise.all(tables.map(distinct))).flat();
  const all = inOrder([...used, ...planned], user);
  if (all.length === 0) return [user];

  if (all.length > 1) {
    const usual = used[0] ?? all[0];
    const undecided = async (table: string) => {
      const [row] = await sdk.query<unknown[]>(`SELECT COUNT(*) FROM ${table} WHERE currency IS NULL`);
      return Number(row?.[0]) > 0;
    };
    for (const table of tables) {
      if (!(await undecided(table))) continue;
      await decide?.();
      if (!(await undecided(table))) continue;
      await sdk.execute(`UPDATE ${table} SET currency = ? WHERE currency IS NULL`, [usual]);
    }
  }
  return all;
}

/** Banks can also have points or miles. In SimpleFIN, those are a web address. */
export function currencyName(currency: string): string {
  return currency.split("/").filter(Boolean).pop() ?? currency;
}
