import { describe, expect, it } from "vitest";
import { BUILT_IN_THEMES, contrast } from "./themes";
import { allThemes, themeManager } from "./theme";

type Rgb = [number, number, number];

/** What somebody sees who can't tell red from green (Machado et al. 2009, complete) */
const COLOR_BLIND: Record<string, Rgb[]> = {
  nobody: [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
  protanopia: [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]],
  deuteranopia: [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.01182, 0.04294, 0.968881]],
};

function linear(hex: string): Rgb {
  return [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  }) as Rgb;
}

const times = (m: number[][], v: number[]) => m.map((row) => row.reduce((sum, x, i) => sum + x * v[i], 0));

function oklab(rgb: number[]): number[] {
  const lms = times(
    [[0.4122214708, 0.5363325363, 0.0514459929], [0.2119034982, 0.6806995451, 0.1073969566], [0.0883024619, 0.2817188376, 0.6299787005]],
    rgb.map((c) => Math.min(1, Math.max(0, c))),
  ).map(Math.cbrt);
  return times([[0.2104542553, 0.793617785, -0.0040720468], [1.9779984951, -2.428592205, 0.4505937099], [0.0259040371, 0.7827717662, -0.808675766]], lms);
}

function difference(a: string, b: string, seen: Rgb[]): number {
  const [x, y] = [a, b].map((color) => oklab(times(seen, linear(color))));
  return 100 * Math.hypot(...x.map((v, i) => v - y[i]));
}

const added = BUILT_IN_THEMES.filter((t) => !["dark", "light"].includes(t.id));

describe.each(added.map((t) => [t.name, t.variables] as const))("%s", (_, v) => {
  const backs = ["--bg-primary", "--bg-secondary", "--sidebar-bg", "--input-bg"];

  it.each([
    ["--text-primary", 7, [...backs, "--bg-tertiary", "--bg-hover"]],
    ["--text-secondary", 4.5, [...backs, "--bg-tertiary", "--bg-hover"]],
    ["--text-muted", 4.5, backs],
    ["--text-link", 4.5, backs],
    ["--color-positive", 4.5, [...backs, "--bg-tertiary"]],
    ["--color-negative", 4.5, [...backs, "--bg-tertiary"]],
    ["--accent-warning", 4.5, backs],
  ])("%s can be read", (text, enough, on) => {
    for (const back of on) {
      expect(contrast(v[text], v[back]), `${text} ${v[text]} on ${back} ${v[back]}`).toBeGreaterThanOrEqual(enough);
    }
  });

  it("buttons can be read", () => {
    const fills = { accent: "--accent-primary", success: "--accent-success", warning: "--accent-warning", danger: "--accent-danger" };
    for (const [name, fill] of Object.entries(fills)) {
      expect(contrast(v[`--on-${name}`], v[fill]), name).toBeGreaterThanOrEqual(4.5);
    }
  });

  it.each(Object.entries(COLOR_BLIND))("income isn't like expenses (%s)", (_, seen) => {
    expect(difference(v["--color-income"], v["--color-expense"], seen)).toBeGreaterThanOrEqual(8);
  });
});

it("each theme has an id and a name of its own", () => {
  for (const key of ["id", "name"] as const) {
    expect(new Set(BUILT_IN_THEMES.map((t) => t[key])).size).toBe(BUILT_IN_THEMES.length);
  }
});

it("own themes come after ours, and one with the same id instead of it", () => {
  const own = { id: "mine", name: "Mine", variables: {} };
  const dark = { ...BUILT_IN_THEMES[0], name: "My dark" };
  const [first, ...others] = allThemes([own, dark, BUILT_IN_THEMES[1]]);
  expect(first).toBe(dark);
  expect(others).toEqual([...BUILT_IN_THEMES.slice(1), own]);
});

it("every theme is light or dark, for plugins and the editor", () => {
  const modes = Object.fromEntries(BUILT_IN_THEMES.map((t) => [t.id, themeManager.modeOf(t.id)]));
  expect(modes).toMatchObject({ dark: "dark", light: "light", blueprint: "dark", blackboard: "dark", citrus: "light" });
});
