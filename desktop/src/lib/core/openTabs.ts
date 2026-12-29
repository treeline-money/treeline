/**
 * The app opens with the tabs that were open the last time, and never on an empty page.
 */

import { registry, getAppSetting, setAppSetting } from "../sdk";

let saved = "";
let timer: ReturnType<typeof setTimeout> | undefined;

/** Once all plugins are there */
export async function reopenTabs(): Promise<void> {
  const last = await getAppSetting("openTabs");
  // A plugin can be gone since.
  const views = (last?.views ?? []).filter((view) => registry.hasView(view));
  views.forEach((view) => registry.openView(view));

  const active = registry.tabs.find((tab) => tab.viewId === last?.active);
  if (active) registry.setActiveTab(active.id);
  if (!registry.activeTab) openFirstPage();
}

/** What there is to see without having opened anything yet */
export function openFirstPage(): void {
  const views = ["net-worth", "accounts", ...registry.sidebarItems.map((item) => item.viewId)];
  const first = views.find((view) => registry.hasView(view));
  if (first) registry.openView(first);
}

/** From now on, remember what's open. */
export function rememberTabs(): void {
  registry.subscribe(() => {
    clearTimeout(timer);
    timer = setTimeout(save, 300);
  });
}

async function save(): Promise<void> {
  const openTabs = {
    views: registry.tabs.map((tab) => tab.viewId),
    active: registry.activeTab?.viewId,
  };
  // The registry also reports badges and commands.
  const now = JSON.stringify(openTabs);
  if (now === saved) return;
  saved = now;
  try {
    await setAppSetting("openTabs", openTabs);
  } catch (e) {
    console.error("Failed to remember the open tabs:", e);
  }
}
