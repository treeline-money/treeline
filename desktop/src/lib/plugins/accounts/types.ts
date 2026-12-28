/**
 * Accounts Plugin Types
 */

import { executeQuery } from "../../sdk";

export type BalanceClassification = "asset" | "liability";

export interface Account {
  account_id: string;
  name: string;
  nickname: string | null;
  account_type: string | null;
  currency: string;
  balance: number | null;
  institution_name: string | null;
  created_at: string;
  updated_at: string;
}

export type AccountSource = "simplefin" | "lunchflow" | "csv_import" | "manual" | "unknown";

export interface AccountWithStats extends Account {
  transaction_count: number;
  first_transaction: string | null;
  last_transaction: string | null;
  computed_balance: number;
  balance_as_of: string | null;
  classification: BalanceClassification;
  isManual: boolean;
  source: AccountSource;
}

/**
 * Derive human-readable source label from AccountSource.
 */
export function getSourceLabel(source: AccountSource): string {
  switch (source) {
    case "simplefin": return "SimpleFIN";
    case "lunchflow": return "Lunch Flow";
    case "csv_import": return "CSV Import";
    case "manual": return "Manual";
    default: return "";
  }
}

/** Whether a sync keeps this account up to date */
export function isFromBank(account: AccountWithStats): boolean {
  return account.source === "simplefin" || account.source === "lunchflow";
}

// Default asset/liability mapping based on account_type
export function getDefaultClassification(accountType: string | null): BalanceClassification {
  if (!accountType) return "asset";
  const liabilityTypes = ["credit", "loan"];
  return liabilityTypes.includes(accountType.toLowerCase()) ? "liability" : "asset";
}

/**
 * Basic account info with classification (for account selectors, etc.)
 */
export interface AccountBasicInfo {
  id: string;
  name: string;
  institution_name: string | null;
  account_type: string | null;
  classification: BalanceClassification;
  currency: string;
}

/**
 * Load accounts with their classification.
 * Classification is stored directly in sys_accounts.
 */
export async function loadAccountsWithClassification(): Promise<AccountBasicInfo[]> {
  const res = await executeQuery(`
    SELECT account_id, name, institution_name, account_type, classification, currency
    FROM sys_accounts
    ORDER BY name
  `);

  return res.rows.map(row => ({
    id: row[0] as string,
    name: row[1] as string,
    institution_name: row[2] as string | null,
    account_type: row[3] as string | null,
    classification: (row[4] as BalanceClassification) || "asset",
    currency: row[5] as string,
  }));
}

/** Where a balance came from */
export function formatSource(source: string | null): string {
  if (!source) return "";
  const labels: Record<string, string> = {
    sync: "sync",
    manual: "manual",
    backfill: "calculated",
    import: "imported",
    csv_import: "imported",
  };
  return labels[source] || source;
}
