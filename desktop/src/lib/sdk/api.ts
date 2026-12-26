/**
 * API interface to Tauri backend
 */

import { invoke } from "@tauri-apps/api/core";

export interface QueryResult {
  columns: string[];
  rows: unknown[][];
  row_count: number;
}

/**
 * Plugin context for permission validation in Rust
 */
export interface PluginContext {
  plugin_id: string;
  plugin_schema: string;
  allowed_reads: string[];
  allowed_writes: string[];
}

export interface ExecuteQueryOptions {
  readonly?: boolean;
  pluginContext?: PluginContext;
}

/**
 * Execute a SQL query against the DuckDB database
 * @param query SQL query string
 * @param options.readonly If true (default), opens read-only connection. Set to false for writes.
 */
export async function executeQuery(query: string, options: ExecuteQueryOptions = {}): Promise<QueryResult> {
  const { readonly = true } = options;

  try {
    const jsonString = await invoke<string>("execute_query", { query, readonly });

    // Parse JSON string from Rust backend
    const response = JSON.parse(jsonString);

    return {
      columns: response.columns || [],
      rows: response.rows || [],
      row_count: response.row_count || 0,
    };
  } catch (e) {
    // Tauri invoke errors come as strings from Rust's Result::Err
    if (typeof e === "string") {
      throw new Error(e);
    }
    throw e;
  }
}

/**
 * Query parameter type - supports primitives and arrays
 */
export type QueryParam = string | number | boolean | null | string[] | number[];

/**
 * Execute a parameterized SQL query against the DuckDB database.
 * This is the SAFE way to execute queries with user-provided values.
 *
 * @param query SQL query string with ? placeholders for parameters
 * @param params Array of values to bind to the ? placeholders
 * @param options.readonly If true (default), opens read-only connection. Set to false for writes.
 *
 * @example
 * // SELECT with parameters
 * const result = await executeQueryWithParams(
 *   "SELECT * FROM transactions WHERE amount > ? AND description LIKE ?",
 *   [100, "%coffee%"]
 * );
 *
 * @example
 * // INSERT with parameters
 * await executeQueryWithParams(
 *   "INSERT INTO categories (name, budget) VALUES (?, ?)",
 *   ["Groceries", 500],
 *   { readonly: false }
 * );
 */
export async function executeQueryWithParams(
  query: string,
  params: QueryParam[] = [],
  options: ExecuteQueryOptions = {}
): Promise<QueryResult> {
  const { readonly = true, pluginContext } = options;

  try {
    const jsonString = await invoke<string>("execute_query_with_params", {
      query,
      params,
      readonly,
      pluginContext: pluginContext ?? null
    });

    // Parse JSON string from Rust backend
    const response = JSON.parse(jsonString);

    return {
      columns: response.columns || [],
      rows: response.rows || [],
      row_count: response.row_count || 0,
    };
  } catch (e) {
    // Tauri invoke errors come as strings from Rust's Result::Err
    if (typeof e === "string") {
      throw new Error(e);
    }
    throw e;
  }
}

/**
 * Database helper object with convenience methods for parameterized queries.
 * Always use these methods instead of string interpolation to prevent SQL injection.
 */
export const db = {
  /**
   * Execute a SELECT query with parameters (read-only, returns raw row arrays)
   */
  select: <T = unknown[]>(sql: string, params: QueryParam[] = []): Promise<T[]> =>
    executeQueryWithParams(sql, params, { readonly: true }).then(r => r.rows as T[]),

  /**
   * Execute a SELECT query with parameters (read-only, returns objects keyed by column name)
   */
  selectObjects: <T = Record<string, unknown>>(sql: string, params: QueryParam[] = []): Promise<T[]> =>
    executeQueryWithParams(sql, params, { readonly: true }).then(r =>
      r.rows.map((row) => {
        const obj: Record<string, unknown> = {};
        for (let i = 0; i < r.columns.length; i++) {
          obj[r.columns[i]] = row[i];
        }
        return obj as T;
      })
    ),

  /**
   * Execute a write query (INSERT/UPDATE/DELETE) with parameters
   */
  execute: (sql: string, params: QueryParam[] = []): Promise<{ rowsAffected: number }> =>
    executeQueryWithParams(sql, params, { readonly: false }).then(r => ({ rowsAffected: r.row_count })),

  /**
   * Execute a raw query with parameters and return full result
   */
  query: (sql: string, params: QueryParam[] = [], options: ExecuteQueryOptions = {}): Promise<QueryResult> =>
    executeQueryWithParams(sql, params, options),
};

/**
 * Delete an account and all associated data (transactions, balance snapshots)
 * This is a cascading delete handled by rust-core
 */
export async function deleteAccount(accountId: string): Promise<void> {
  await inCore("delete_account", { accountId });
}

/** What people can fill in for an account. Anything left empty isn't stored. */
export interface AccountFields {
  name: string;
  nickname: string;
  institution_name: string;
  account_type: string;
  classification: "asset" | "liability";
}

/**
 * Add an account, with what it had at the end of a day if that's known.
 * For a card or loan that's what's owed. Returns the account's id.
 */
export function createAccount(
  fields: AccountFields,
  balance: number | null,
  day: string
): Promise<string> {
  return inCore("create_account", { fields, currency: "USD", balance, day });
}

export async function editAccount(id: string, fields: AccountFields): Promise<void> {
  await inCore("edit_account", { id, fields });
}

/** Save what an account had at the end of a day. For a card or loan, what's owed. */
export async function addBalance(accountId: string, balance: number, day: string): Promise<void> {
  await inCore("add_balance", { accountId, balance, day });
}

export async function deleteBalance(id: string): Promise<void> {
  await inCore("delete_balance", { id });
}

/** An auto-tag rule, as it's stored. */
export interface RuleFields {
  id: string;
  name: string;
  sql_condition: string;
  display_conditions: unknown;
  tags: string[];
  enabled: boolean;
}

/** Add a rule, or change the one with this id. */
export async function saveRule(rule: RuleFields): Promise<void> {
  await inCore("save_rule", { rule });
}

export async function deleteRule(id: string): Promise<void> {
  await inCore("delete_rule", { id });
}

/** Tag every transaction that matches a condition. Returns how many changed. */
export function tagMatching(sqlCondition: string, tags: string[]): Promise<number> {
  return inCore("tag_matching", { sqlCondition, tags });
}

/** Skip a bank connection when syncing, without disconnecting it. */
export async function setIntegrationPaused(name: string, paused: boolean): Promise<void> {
  await inCore("set_integration_paused", { name, paused });
}

export type AccountSyncMode = "full" | "balances_only" | "disabled";

/** What to sync for one account, by the id the provider gave it. */
export async function setAccountMode(name: string, account: string, mode: AccountSyncMode): Promise<void> {
  await inCore("set_account_mode", { name, account, mode });
}

export async function removeIntegration(name: string): Promise<void> {
  await inCore("remove_integration", { name });
}

/** What people can fill in for a transaction. */
export interface TransactionFields {
  description: string | null;
  notes?: string | null;
  amount: number;
  transaction_date: string;
  tags: string[];
}

/** Add a transaction by hand. Returns its id. */
export async function addTransaction(accountId: string, fields: TransactionFields): Promise<string> {
  const { id } = await inCore<{ id: string }>("add_transaction", { accountId, fields });
  return id;
}

export async function editTransaction(id: string, fields: TransactionFields): Promise<void> {
  await inCore("edit_transaction", { id, fields });
}

export async function setTransactionTags(
  changes: { transaction_id: string; tags: string[] }[]
): Promise<void> {
  await inCore("set_transaction_tags", { changes });
}

export async function deleteTransactions(ids: string[]): Promise<void> {
  await inCore("delete_transactions", { ids });
}

/** Replace a transaction by parts that add up to it. Returns the parts. */
export async function splitTransaction(
  id: string,
  parts: { description: string; amount: number }[]
): Promise<{ id: string; description: string | null; amount: number }[]> {
  const saved = await inCore<{ id: string; description: string | null; amount: string }[]>(
    "split_transaction",
    { id, parts }
  );
  return saved.map((part) => ({ ...part, amount: Number(part.amount) }));
}

/** Bring back a transaction that was split, instead of its parts. */
export async function unsplitTransaction(id: string): Promise<void> {
  await inCore("unsplit_transaction", { id });
}

/** Call a command. Its errors are plain text: turn them into real ones. */
async function inCore<T = void>(command: string, args: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (e) {
    throw typeof e === "string" ? new Error(e) : e;
  }
}
