/**
 * The themes that come with Treeline.
 *
 * They're part of the app, so everybody gets new ones with an update. Themes that people
 * make themselves are files in ~/.treeline/themes/.
 */

import dark from "./themes/dark.json";
import light from "./themes/light.json";

export interface ThemeDefinition {
  id: string;
  name: string;
  extends?: string;
  variables: Record<string, string>;
}

/** Each theme is these few colors. themes.test.ts checks that they can be read. */
interface Palette {
  /** Page, panels, what's on panels, and what the mouse is on */
  back: [string, string, string, string];
  /** The sidebar and the status bar */
  side: string;
  line: [string, string];
  /** The most important first */
  text: [string, string, string];
  accent: string;
  good: string;
  warning: string;
  bad: string;
  /** Where people type. The page, unless it says something else. */
  input?: string;
  /** Anything else that's different, such as the font */
  more?: Record<string, string>;
}

/** 0 is black, and 1 is white. */
export function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrast(a: string, b: string): number {
  const [low, high] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (high + 0.05) / (low + 0.05);
}

/** Black or white, whichever can be read on it */
function on(color: string): string {
  return contrast(color, "#ffffff") >= contrast(color, "#111111") ? "#ffffff" : "#111111";
}

function theme(id: string, name: string, p: Palette): ThemeDefinition {
  const [page, panel, raised, hover] = p.back;
  const input = p.input ?? page;
  const isDark = luminance(page) < 0.2;
  return {
    id,
    name,
    extends: isDark ? "dark" : "light",
    variables: {
      "--bg-primary": page,
      "--bg-secondary": panel,
      "--bg-tertiary": raised,
      "--bg-hover": hover,
      "--bg-active": `${p.accent}2b`,
      "--border-primary": p.line[0],
      "--border-secondary": p.line[1],
      "--border-focus": p.accent,
      "--text-primary": p.text[0],
      "--text-secondary": p.text[1],
      "--text-muted": p.text[2],
      "--text-link": p.accent,
      "--accent-primary": p.accent,
      "--accent-success": p.good,
      "--accent-warning": p.warning,
      "--accent-danger": p.bad,
      "--on-accent": on(p.accent),
      "--on-success": on(p.good),
      "--on-warning": on(p.warning),
      "--on-danger": on(p.bad),
      "--color-positive": p.good,
      "--color-negative": p.bad,
      "--color-income": p.good,
      "--color-expense": p.bad,
      "--sidebar-bg": p.side,
      "--sidebar-border": p.line[0],
      "--sidebar-item-hover": panel,
      "--sidebar-item-active": raised,
      "--tab-bg": p.side,
      "--tab-active-bg": page,
      "--tab-border": p.line[0],
      "--statusbar-bg": p.side,
      "--statusbar-border": p.line[0],
      "--palette-bg": panel,
      "--palette-border": p.line[0],
      "--palette-item-hover": raised,
      "--input-bg": input,
      "--input-border": p.line[0],
      "--input-focus-border": p.accent,
      "--code-bg": panel,
      "--logo-snow": isDark ? "#ffffff" : page,
      ...p.more,
    },
  };
}

const MONO = "'SF Mono', Menlo, 'Cascadia Mono', Consolas, 'DejaVu Sans Mono', monospace";
const SERIF = "'Iowan Old Style', Palatino, 'Palatino Linotype', 'Book Antiqua', Georgia, serif";
const SQUARE = { "--radius-sm": "0px", "--radius-md": "0px", "--radius-lg": "0px" };

export const BUILT_IN_THEMES: ThemeDefinition[] = [
  dark,
  light,

  // Dark ones

  theme("midnight", "Midnight", {
    back: ["#0f1424", "#171d33", "#202844", "#2b3558"], side: "#0a0e1a", line: ["#3a4672", "#2b3558"],
    text: ["#eef1ff", "#bcc5e8", "#929cc6"], accent: "#8aa0ff", good: "#52e1c6", warning: "#f2c063", bad: "#ff7f8f",
  }),
  theme("aurora", "Aurora", {
    back: ["#0b1a1e", "#10252a", "#173239", "#1f434b"], side: "#071316", line: ["#2f626c", "#1f434b"],
    text: ["#e6fbf7", "#aedad4", "#83b5b0"], accent: "#b794f6", good: "#5ef0b0", warning: "#f5d76e", bad: "#ff8fb8",
  }),
  theme("deep-sea", "Deep Sea", {
    back: ["#061a2b", "#0a2540", "#0f3154", "#16406c"], side: "#041220", line: ["#24598f", "#16406c"],
    text: ["#e5f4ff", "#aecfeb", "#86abcc"], accent: "#3fc5ff", good: "#4ae7bf", warning: "#ffd37a", bad: "#ff8f7f",
  }),
  theme("campfire", "Campfire", {
    back: ["#1c1512", "#271d18", "#342720", "#44332a"], side: "#130e0b", line: ["#644b3d", "#44332a"],
    text: ["#fbefe6", "#dcc2b1", "#b09482"], accent: "#ff9248", good: "#b5dc86", warning: "#ffcf5c", bad: "#ff7466",
  }),
  theme("synthwave", "Synthwave", {
    back: ["#1a1033", "#241547", "#30205c", "#3f2b76"], side: "#120a26", line: ["#5d40a3", "#3f2b76"],
    text: ["#fdeaff", "#d6b9f0", "#ae92d6"], accent: "#ff6ad5", good: "#3ff2e0", warning: "#ffd166", bad: "#ff8a5c",
  }),
  theme("blackboard", "Blackboard", {
    back: ["#1f332b", "#263f35", "#2f4c41", "#385a4d"], side: "#17271f", line: ["#547868", "#3a5c4f"],
    text: ["#f6f8f0", "#d3e0d2", "#acc2b1"], accent: "#ffe27a", good: "#a9f0a0", warning: "#ffc66b", bad: "#f8a399",
    more: { "--font-sans": "'Chalkboard SE', 'Comic Neue', 'Segoe Print', 'Comic Sans MS', sans-serif" },
  }),
  theme("blueprint", "Blueprint", {
    back: ["#0f3a73", "#144482", "#1a4f92", "#20589e"], side: "#0b2f5f", line: ["#5b8fcf", "#2f69b3"],
    text: ["#ffffff", "#d6e6fa", "#b3cdee"], accent: "#ffffff", good: "#a5fedb", warning: "#ffe08a", bad: "#ffb8ad",
    more: SQUARE,
  }),
  theme("terminal", "Terminal", {
    back: ["#050805", "#0a120a", "#101c10", "#183018"], side: "#030503", line: ["#24552a", "#173818"],
    text: ["#7dff96", "#4fd86a", "#3cae54"], accent: "#33ff66", good: "#33ff66", warning: "#ffd24a", bad: "#ff7a5c",
    more: { ...SQUARE, "--font-sans": MONO, "--font-mono": MONO },
  }),
  theme("amber", "Amber Monitor", {
    back: ["#0d0800", "#171003", "#221806", "#33240a"], side: "#080500", line: ["#6b4b12", "#3d2b0c"],
    text: ["#ffc95c", "#e0a339", "#b8822c"], accent: "#ffb000", good: "#e6f08a", warning: "#ffd24a", bad: "#ff6f4d",
    more: { ...SQUARE, "--font-sans": MONO, "--font-mono": MONO },
  }),
  theme("ink", "Ink", {
    back: ["#000000", "#0d0d0d", "#1a1a1a", "#292929"], side: "#000000", line: ["#525252", "#292929"],
    text: ["#ffffff", "#d6d6d6", "#a3a3a3"], accent: "#ffffff", good: "#6ee7a0", warning: "#ffd84d", bad: "#ff8080",
  }),

  // Light ones

  theme("ledger", "Ledger", {
    back: ["#fbf8ec", "#f1eddb", "#e6e1ca", "#dad4b8"], side: "#ece7d1", line: ["#b3bd9a", "#d3d6b9"], input: "#fffef8",
    text: ["#22301f", "#43503c", "#606a54"], accent: "#1f6b45", good: "#1f6b45", warning: "#865c00", bad: "#b3261e",
    more: { "--font-sans": SERIF },
  }),
  theme("morning-paper", "Morning Paper", {
    back: ["#fff1e5", "#fbe4d3", "#f3d6c0", "#e9c7ad"], side: "#f7dcc8", line: ["#d1ab93", "#e9c7ad"], input: "#fff9f4",
    text: ["#2b2320", "#524540", "#6f5d54"], accent: "#0d5c70", good: "#006553", warning: "#825200", bad: "#a8182d",
    more: { ...SQUARE, "--font-sans": SERIF },
  }),
  theme("sakura", "Sakura", {
    back: ["#fff6f8", "#fde8ee", "#f9d9e2", "#f3c8d5"], side: "#fbdfe7", line: ["#e3a5b9", "#f3c8d5"], input: "#ffffff",
    text: ["#3b1f2b", "#66404f", "#82596a"], accent: "#b83565", good: "#25705a", warning: "#885400", bad: "#a62a12",
  }),
  theme("glacier", "Glacier", {
    back: ["#f4f9fc", "#e5f0f6", "#d4e5ef", "#c2d8e6"], side: "#dbeaf3", line: ["#9fbfd3", "#c2d8e6"], input: "#ffffff",
    text: ["#10232f", "#385262", "#526b7c"], accent: "#0f6896", good: "#0c705f", warning: "#805700", bad: "#b62e3b",
  }),
  theme("desert", "Desert", {
    back: ["#fbf3e8", "#f2e4d1", "#e7d3b9", "#dac19f"], side: "#ecdabf", line: ["#c39f73", "#dac19f"], input: "#fffaf3",
    text: ["#3a2616", "#5e4129", "#745640"], accent: "#a03e18", good: "#0e6447", warning: "#7c5200", bad: "#a32414",
  }),
  theme("lavender", "Lavender", {
    back: ["#f9f7ff", "#ede8fb", "#e0d8f6", "#d1c6ef"], side: "#e6dff9", line: ["#b5a4df", "#d1c6ef"], input: "#ffffff",
    text: ["#241a3d", "#4a3d6c", "#665989"], accent: "#6b46c1", good: "#1e6a6d", warning: "#7f5400", bad: "#b02a4c",
  }),
  theme("citrus", "Citrus", {
    back: ["#fffcee", "#fff3c9", "#ffe9a3", "#ffdd7a"], side: "#ffefb5", line: ["#e2b63f", "#ffdd7a"], input: "#ffffff",
    text: ["#33260a", "#594512", "#6f581c"], accent: "#ad4500", good: "#336a0c", warning: "#7a5300", bad: "#c02e4d",
  }),
  theme("spreadsheet-97", "Spreadsheet 97", {
    back: ["#ffffff", "#d9d5cd", "#c9c5bc", "#b9b5ac"], side: "#d4d0c8", line: ["#808080", "#b0aca4"],
    text: ["#000000", "#2e2e2e", "#4d4d4d"], accent: "#000080", good: "#005c00", warning: "#6b4e00", bad: "#982055",
    more: { ...SQUARE, "--font-sans": "'MS Sans Serif', Tahoma, Geneva, Verdana, sans-serif" },
  }),
];
