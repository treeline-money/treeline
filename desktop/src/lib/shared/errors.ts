/** What went wrong. Errors from the core are plain text, others are objects. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
