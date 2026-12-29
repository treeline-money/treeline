/**
 * Plugin Hot-Reload
 *
 * Watches for file changes in external plugins and reloads them without restarting the app.
 * Uses the Rust file watcher backend to detect changes in ~/.treeline/plugins/.
 */

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getDisabledPlugins } from "../sdk/settings";
import { startExternalPlugin } from "./running";

// Event listener cleanup
let unlisten: UnlistenFn | null = null;

// A hub that changes many files at once fires a burst of events for each plugin.
const waiting = new Set<string>();

async function reload(id: string): Promise<void> {
  if (waiting.has(id)) return;
  waiting.add(id);
  await new Promise((done) => setTimeout(done, 100));
  waiting.delete(id);
  if (!unlisten) return; // hot-reload was stopped meanwhile
  try {
    if ((await getDisabledPlugins()).includes(id)) return;
    await startExternalPlugin(id, { migrate: false });
    console.log(`[hot-reload] Reloaded plugin: ${id}`);
  } catch (error) {
    console.error(`[hot-reload] Failed to reload plugin ${id}:`, error);
  }
}

/**
 * Start hot-reload: watch the plugins directory and listen for change events.
 */
export async function startHotReload(): Promise<void> {
  // Start the file watcher on the Rust side
  await invoke("watch_plugins_dir");

  // Listen for change events from the backend
  unlisten = await listen<string>("plugin-file-changed", (event) => {
    reload(event.payload);
  });

  console.log("[hot-reload] Plugin hot-reload started");
}

/**
 * Stop hot-reload: stop the file watcher and remove event listener.
 */
export async function stopHotReload(): Promise<void> {
  if (unlisten) {
    unlisten();
    unlisten = null;
  }

  try {
    await invoke("unwatch_plugins_dir");
  } catch (error) {
    console.error("[hot-reload] Failed to stop file watcher:", error);
  }

  console.log("[hot-reload] Plugin hot-reload stopped");
}
