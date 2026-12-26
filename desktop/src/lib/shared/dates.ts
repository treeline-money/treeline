/** Days like "2026-04-01", which have no time zone. `new Date("2026-04-01")` is
 *  midnight in London: still March 31 in America. */

/** Today where the user is. */
export function today(): string {
  return dayOf(new Date());
}

/** The day it is, or was, where the user is. */
export function dayOf(time: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${time.getFullYear()}-${pad(time.getMonth() + 1)}-${pad(time.getDate())}`;
}

/** A day as a Date, to format it with. */
export function dayToDate(day: string): Date {
  const [year, month, date] = day.slice(0, 10).split("-").map(Number);
  return new Date(year, month - 1, date);
}
