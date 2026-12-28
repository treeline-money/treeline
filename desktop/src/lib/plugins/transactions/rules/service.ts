/**
 * Auto-Tag Rules Service
 *
 * Loads rules, and suggests conditions for new ones. They're saved by the core.
 */

import { executeQuery, saveRule as save } from "../../../sdk/api";
import type { TagRule, RuleTestResult } from "./types";

/**
 * Generate a unique ID for a rule
 */
export function generateRuleId(): string {
  return `rule_${Date.now()}_${Math.random().toString(36).substr(2, 9)}`;
}

/**
 * Load all rules from database
 */
export async function loadRules(): Promise<TagRule[]> {
  const result = await executeQuery(`
    SELECT
      rule_id,
      name,
      sql_condition,
      display_conditions,
      tags,
      enabled,
      sort_order,
      created_at,
      updated_at
    FROM sys_transactions_rules
    ORDER BY sort_order ASC, created_at ASC
  `);

  return result.rows.map((row) => ({
    id: row[0] as string,
    name: row[1] as string,
    sqlCondition: row[2] as string,
    displayConditions: row[3] ? JSON.parse(row[3] as string) : undefined,
    tags: (row[4] as string[]) || [],
    enabled: row[5] as boolean,
    createdAt: row[7] ? new Date(row[7] as string).toISOString() : new Date().toISOString(),
    updatedAt: row[8] ? new Date(row[8] as string).toISOString() : new Date().toISOString(),
  }));
}

/**
 * Get the WHERE clause for a rule
 * sqlCondition is always the canonical source
 */
export function getRuleWhereClause(rule: TagRule): string | null {
  if (rule.sqlCondition && rule.sqlCondition.trim()) {
    return rule.sqlCondition.trim();
  }
  return null;
}

/**
 * Test a raw SQL WHERE clause against existing transactions
 */
export async function testSqlCondition(sqlCondition: string, limit: number = 10): Promise<RuleTestResult> {
  if (!sqlCondition.trim()) {
    return { matchingCount: 0, sampleMatches: [] };
  }

  try {
    // Count total matches
    const countResult = await executeQuery(`
      SELECT COUNT(*) as cnt
      FROM transactions
      WHERE ${sqlCondition}
    `);
    const matchingCount = (countResult.rows[0]?.[0] as number) || 0;

    // Get sample matches
    const sampleResult = await executeQuery(`
      SELECT transaction_id, description, amount, account_name, transaction_date, tags, currency
      FROM transactions
      WHERE ${sqlCondition}
      ORDER BY transaction_date DESC
      LIMIT ${limit}
    `);

    const sampleMatches = sampleResult.rows.map((row) => ({
      transaction_id: row[0] as string,
      description: row[1] as string,
      amount: row[2] as number,
      account_name: row[3] as string,
      transaction_date: row[4] as string,
      tags: (row[5] as string[]) || [],
      currency: row[6] as string,
    }));

    return { matchingCount, sampleMatches };
  } catch (e) {
    console.error("Failed to test SQL condition:", e);
    throw e; // Re-throw so UI can show the error
  }
}

/**
 * Extract a merchant pattern from a transaction description.
 * Similar logic to FrequencyBasedSuggester.
 */
function extractMerchantPattern(description: string): string | null {
  if (!description) return null;

  // Clean up the description
  const cleaned = description
    .toUpperCase()
    .replace(/[*#]/g, " ")
    .replace(/\s+/g, " ")
    .trim();

  // Take first word as merchant pattern
  const words = cleaned.split(" ").filter((w) => w.length > 2);
  if (words.length === 0) return null;

  // Use first word, or first two if first is very short
  if (words[0].length <= 3 && words.length > 1) {
    return words.slice(0, 2).join(" ");
  }

  return words[0];
}

/**
 * Generate a SQL WHERE clause suggestion from transaction descriptions.
 * Analyzes the descriptions to find common patterns and suggests an appropriate clause.
 * For a single transaction, uses the full description for easier editing.
 */
export function generateSqlFromTransactions(descriptions: string[]): {
  sql: string;
  pattern: string | null;
  confidence: "high" | "medium" | "low";
} {
  if (descriptions.length === 0) {
    return { sql: "", pattern: null, confidence: "low" };
  }

  // For a single transaction, use the full description so user can edit it
  if (descriptions.length === 1) {
    const fullDesc = descriptions[0].trim();
    const escaped = fullDesc.replace(/'/g, "''");
    return {
      sql: `description ILIKE '%${escaped}%'`,
      pattern: fullDesc,
      confidence: "high",
    };
  }

  // For multiple transactions, extract patterns to find common merchant
  const patterns = descriptions.map(extractMerchantPattern).filter((p): p is string => p !== null);

  if (patterns.length === 0) {
    // No patterns found, use first description as-is
    const escaped = descriptions[0].replace(/'/g, "''");
    return {
      sql: `description ILIKE '%${escaped.toLowerCase()}%'`,
      pattern: descriptions[0],
      confidence: "low",
    };
  }

  // Find the most common pattern
  const patternCounts = new Map<string, number>();
  for (const p of patterns) {
    patternCounts.set(p, (patternCounts.get(p) || 0) + 1);
  }

  // Sort by count descending
  const sortedPatterns = [...patternCounts.entries()].sort((a, b) => b[1] - a[1]);
  const topPattern = sortedPatterns[0][0];
  const topCount = sortedPatterns[0][1];

  // Determine confidence based on how many descriptions share the pattern
  const confidence: "high" | "medium" | "low" =
    topCount === descriptions.length ? "high" : topCount > descriptions.length / 2 ? "medium" : "low";

  // Escape single quotes for SQL
  const escaped = topPattern.replace(/'/g, "''");

  return {
    sql: `description ILIKE '%${escaped.toLowerCase()}%'`,
    pattern: topPattern,
    confidence,
  };
}

/** Add a rule, or change the one with this id. */
export async function saveRule(rule: TagRule): Promise<void> {
  await save({
    id: rule.id,
    name: rule.name,
    sql_condition: rule.sqlCondition,
    display_conditions: rule.displayConditions ?? null,
    tags: rule.tags,
    enabled: rule.enabled,
  });
}
