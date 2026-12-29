/**
 * Plugin Registration
 *
 * Core plugins are registered here statically.
 * External plugins are loaded dynamically from ~/.treeline/plugins/
 */

import { invoke } from "@tauri-apps/api/core";
import { registry, getDisabledPlugins, getAppSetting, enablePlugin, disablePlugin } from "../sdk";
import type { Plugin } from "../sdk/types";
import { startHotReload } from "./hotReload";
import { loadCode, startPlugin, stopPlugin } from "./running";
import type { ExternalPluginInfo } from "./types";

// Import core plugins
import { plugin as queryPlugin } from "./query";
import { plugin as transactionsPlugin } from "./transactions";
import { plugin as accountsPlugin } from "./accounts";

// List of core plugins (built into the app)
const corePlugins: Plugin[] = [accountsPlugin, transactionsPlugin, queryPlugin];

/** Start all plugins that aren't switched off. One that fails doesn't stop the others. */
export async function initializePlugins(): Promise<void> {
  registry.registerSidebarSection({ id: "main", title: "Core", order: 1 });

  const disabled = await getDisabledPlugins();
  const attempt = async (name: string, start: () => Promise<void>) => {
    try {
      await start();
      console.log(`✓ Loaded plugin: ${name}`);
    } catch (error) {
      console.error(`✗ Failed to load plugin: ${name}`, error);
    }
  };

  for (const plugin of corePlugins.filter((p) => !disabled.includes(p.manifest.id))) {
    await attempt(plugin.manifest.name, () => startPlugin(plugin));
  }

  let installed: ExternalPluginInfo[] = [];
  try {
    installed = await invoke<ExternalPluginInfo[]>("discover_plugins");
  } catch (error) {
    console.error("Failed to discover external plugins:", error);
  }
  for (const { manifest } of installed.filter((p) => !disabled.includes(p.manifest.id))) {
    await attempt(manifest.name, async () => {
      const options = { external: true };
      await startPlugin(await loadCode(manifest), manifest.id, manifest.permissions, options);
    });
  }

  // Auto-start hot-reload if the setting is enabled
  try {
    const hotReloadEnabled = await getAppSetting("pluginHotReload");
    if (hotReloadEnabled) {
      await startHotReload();
    }
  } catch (error) {
    console.error("Failed to start plugin hot-reload:", error);
  }
}

/** Switch a core plugin on or off, now and for the next time */
export async function switchCorePlugin(id: string, on: boolean): Promise<void> {
  const plugin = corePlugins.find((p) => p.manifest.id === id);
  if (!plugin) return;
  if (on) {
    await enablePlugin(id);
    await startPlugin(plugin);
  } else {
    await disablePlugin(id);
    await stopPlugin(id);
  }
}

/**
 * Get list of all available core plugins (for settings UI)
 */
export function getCorePluginManifests() {
  return corePlugins.map(p => p.manifest);
}
