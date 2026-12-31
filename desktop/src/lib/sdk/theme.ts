/**
 * Theme System
 *
 * Themes are CSS variables. Many come with Treeline (themes.ts), and people can add their
 * own as JSON files in ~/.treeline/themes/.
 */

import { invoke } from "@tauri-apps/api/core";
import type { ThemeInterface } from "./types";
import { getAppSetting, setAppSetting } from "./settings";
import { BUILT_IN_THEMES, luminance, type ThemeDefinition } from "./themes";

export type { ThemeDefinition } from "./themes";

/**
 * Those that come with Treeline, and people's own. An own one with the same id is used
 * instead. Older versions put copies of Dark and Light in the folder: those aren't own ones.
 */
export function allThemes(own: ThemeDefinition[]): ThemeDefinition[] {
  const sorted = (t: ThemeDefinition) => JSON.stringify([t.name, Object.entries(t.variables).sort()]);
  const changed = own.filter((t) => {
    const builtIn = BUILT_IN_THEMES.find((b) => b.id === t.id);
    return !builtIn || sorted(builtIn) !== sorted(t);
  });
  return [
    ...BUILT_IN_THEMES.map((b) => changed.find((t) => t.id === b.id) ?? b),
    ...changed.filter((t) => !BUILT_IN_THEMES.some((b) => b.id === t.id)),
  ];
}

function systemTheme(): string {
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// ============================================================================
// Theme Manager
// ============================================================================

class ThemeManager implements ThemeInterface {
  private themes = new Map(BUILT_IN_THEMES.map((t) => [t.id, t]));
  private _current = "dark";
  private _mode: "light" | "dark" = "dark";
  private applied: string[] = [];
  private subscribers: Set<(themeId: string) => void> = new Set();
  private initialized = false;

  get current(): string {
    return this._current;
  }

  /** Every theme is one or the other. That's what plugins and the editor ask for. */
  get mode(): "light" | "dark" {
    return this._mode;
  }

  subscribe(callback: (themeId: string) => void): () => void {
    this.subscribers.add(callback);
    callback(this._current); // Call immediately with current value
    return () => this.subscribers.delete(callback);
  }

  /** All variables of a theme, also those of the theme it extends */
  variablesOf(themeId: string, visited: Set<string> = new Set()): Record<string, string> {
    const theme = this.themes.get(themeId);
    if (!theme || visited.has(themeId)) return {};
    visited.add(themeId);
    return { ...(theme.extends && this.variablesOf(theme.extends, visited)), ...theme.variables };
  }

  modeOf(themeId: string): "light" | "dark" {
    const page = this.variablesOf(themeId)["--bg-primary"];
    // Somebody's own theme can write its colors in any way.
    if (/^#[0-9a-f]{6}$/i.test(page)) return luminance(page) >= 0.2 ? "light" : "dark";
    return this.themes.get(themeId)?.extends === "light" ? "light" : "dark";
  }

  setTheme(themeId: string) {
    this.show(themeId);
    setAppSetting("theme", this._current).catch((err) => {
      console.warn("Failed to save theme preference:", err);
    });
  }

  /** Light or dark, like the system */
  followSystem() {
    this.show(systemTheme());
    setAppSetting("theme", "system").catch((err) => {
      console.warn("Failed to save theme preference:", err);
    });
  }

  private show(themeId: string) {
    if (!this.themes.has(themeId)) themeId = "dark";
    this._current = themeId;
    this.preview(themeId);
    this.subscribers.forEach((cb) => cb(themeId));
  }

  /** What a theme looks like. Nothing is saved, and `preview(current)` goes back. */
  preview(themeId: string) {
    const root = document.documentElement;
    const variables = this.variablesOf(themeId);
    for (const key of this.applied) {
      if (!(key in variables)) root.style.removeProperty(key);
    }
    for (const [key, value] of Object.entries(variables)) {
      root.style.setProperty(key, value);
    }
    this.applied = Object.keys(variables);
    this._mode = this.modeOf(themeId);
    root.style.colorScheme = this._mode;
  }

  getVar(name: string): string {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }

  /** Get people's own themes, and show the one that's chosen. */
  async init() {
    if (this.initialized) return;
    await this.loadOwn();
    let saved: string | null = null;
    try {
      saved = await getAppSetting("theme");
    } catch (err) {
      console.warn("Failed to read theme from settings:", err);
    }
    this.show(saved && this.themes.has(saved) ? saved : systemTheme());
    this.initialized = true;
  }

  private async loadOwn() {
    try {
      const own = await invoke<ThemeDefinition[]>("list_themes");
      this.themes = new Map(allThemes(own).map((t) => [t.id, t]));
    } catch (err) {
      console.warn("Failed to load themes:", err);
    }
  }

  getAvailableThemes(): { id: string; name: string }[] {
    return Array.from(this.themes.values()).map((t) => ({ id: t.id, name: t.name }));
  }

  /** For when somebody changed a theme file */
  async reloadThemes(): Promise<void> {
    await this.loadOwn();
    this.show(this._current);
  }
}

export const themeManager = new ThemeManager();
