/// <reference types="node" />
import assert from "node:assert/strict";
import { describe, it } from "node:test";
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

const isAtLeast = (value: number, enough: number, what: string) =>
  assert.ok(value >= enough, `${what}: ${value.toFixed(2)} instead of at least ${enough}`);

for (const { name, variables: v } of added) {
  describe(name, () => {
    const backs = ["--bg-primary", "--bg-secondary", "--sidebar-bg", "--input-bg"];
    const texts: [string, number, string[]][] = [
      ["--text-primary", 7, [...backs, "--bg-tertiary", "--bg-hover"]],
      ["--text-secondary", 4.5, [...backs, "--bg-tertiary", "--bg-hover"]],
      ["--text-muted", 4.5, backs],
      ["--text-link", 4.5, backs],
      ["--color-positive", 4.5, [...backs, "--bg-tertiary"]],
      ["--color-negative", 4.5, [...backs, "--bg-tertiary"]],
      ["--accent-warning", 4.5, backs],
    ];
    for (const [text, enough, on] of texts) {
      it(`${text} can be read`, () => {
        for (const back of on) {
          isAtLeast(contrast(v[text], v[back]), enough, `${text} ${v[text]} on ${back} ${v[back]}`);
        }
      });
    }

    it("buttons can be read", () => {
      const fills = { accent: "--accent-primary", success: "--accent-success", warning: "--accent-warning", danger: "--accent-danger" };
      for (const [button, fill] of Object.entries(fills)) {
        isAtLeast(contrast(v[`--on-${button}`], v[fill]), 4.5, button);
      }
    });

    for (const [who, seen] of Object.entries(COLOR_BLIND)) {
      it(`income isn't like expenses (${who})`, () => {
        isAtLeast(difference(v["--color-income"], v["--color-expense"], seen), 8, "difference");
      });
    }
  });
}

it("each theme has an id and a name of its own", () => {
  for (const key of ["id", "name"] as const) {
    assert.equal(new Set(BUILT_IN_THEMES.map((t) => t[key])).size, BUILT_IN_THEMES.length);
  }
});

it("own themes come after ours, and one with the same id instead of it", () => {
  const own = { id: "mine", name: "Mine", variables: {} };
  const dark = { ...BUILT_IN_THEMES[0], name: "My dark" };
  assert.deepEqual(allThemes([own, dark, BUILT_IN_THEMES[1]]), [dark, ...BUILT_IN_THEMES.slice(1), own]);
});

it("every theme is light or dark, for plugins and the editor", () => {
  const modes = Object.entries({ dark: "dark", light: "light", blueprint: "dark", blackboard: "dark", citrus: "light" });
  for (const [id, mode] of modes) {
    assert.equal(themeManager.modeOf(id), mode, id);
  }
});
