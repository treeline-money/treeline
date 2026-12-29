/**
 * Starting and stopping plugins, when the app opens and while it runs: after installing,
 * updating or removing one, switching it on or off, or changing its files.
 */

import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { registry, themeManager, executeQuery, executeQueryWithParams } from "../sdk";
import type { Plugin, PluginContext, PluginMigration } from "../sdk/types";
import type { ExternalPluginInfo } from "./types";
import { errorText } from "../shared/errors";

// ============================================================================
// Plugin Migration Runner
// ============================================================================

/**
 * Get the schema name for a plugin (from permissions or derived from ID)
 */
function getPluginSchemaName(pluginId: string, permissions?: { schemaName?: string }): string {
  return permissions?.schemaName || `plugin_${pluginId.replace(/-/g, "_")}`;
}

/**
 * Run pending migrations for a plugin.
 * Creates the schema and schema_migrations table if needed.
 *
 * The schema is created even for plugins with no migrations: its existence is
 * how core (tl doctor) tells "installed and loaded once" from "installed but
 * never initialized".
 */
async function runPluginMigrations(
  pluginId: string,
  schemaName: string,
  migrations: PluginMigration[]
): Promise<void> {
  try {
    // 1. Create schema if not exists
    await executeQuery(`CREATE SCHEMA IF NOT EXISTS ${schemaName}`, { readonly: false });

    if (!migrations || migrations.length === 0) {
      // Flush the DDL so the schema is visible to the CLI right away
      await executeQuery("CHECKPOINT", { readonly: false });
      return;
    }

    // Sort migrations by version
    const sortedMigrations = [...migrations].sort((a, b) => a.version - b.version);

    // 2. Create schema_migrations table if not exists
    // Note: No DEFAULT on executed_at to avoid WAL replay issues with function defaults
    await executeQuery(`
      CREATE TABLE IF NOT EXISTS ${schemaName}.schema_migrations (
        version INTEGER PRIMARY KEY,
        name VARCHAR NOT NULL,
        executed_at TIMESTAMP
      )
    `, { readonly: false });

    // 3. Get current max version
    const result = await executeQuery(
      `SELECT COALESCE(MAX(version), 0) FROM ${schemaName}.schema_migrations`
    );
    const currentVersion = (result.rows[0]?.[0] as number) || 0;

    // 4. Run pending migrations
    const pendingMigrations = sortedMigrations.filter(m => m.version > currentVersion);

    if (pendingMigrations.length === 0) {
      return;
    }

    console.log(`Running ${pendingMigrations.length} migration(s) for plugin ${pluginId}...`);

    for (const migration of pendingMigrations) {
      try {
        // Execute the migration SQL
        // Split by semicolon to handle multiple statements
        const statements = migration.up
          .split(';')
          .map((s: string) => s.trim())
          .filter((s: string) => s.length > 0);

        for (const statement of statements) {
          await executeQuery(statement, { readonly: false });
        }

        // Record the migration (use JS timestamp to avoid ICU dependency)
        const now = new Date().toISOString();
        await executeQueryWithParams(
          `INSERT INTO ${schemaName}.schema_migrations (version, name, executed_at) VALUES (?, ?, ?::TIMESTAMP)`,
          [migration.version, migration.name, now],
          { readonly: false }
        );

        console.log(`  ✓ Migration ${migration.version}: ${migration.name}`);
      } catch (error) {
        console.error(`  ✗ Migration ${migration.version} failed:`, error);
        throw new Error(`Migration ${migration.version} (${migration.name}) failed: ${errorText(error)}`);
      }
    }

    // Force checkpoint after migrations to flush DDL to main database file.
    // This prevents WAL replay issues with CREATE/ALTER TABLE that have function defaults
    // (DuckDB bug: WAL replay can't resolve functions like CURRENT_TIMESTAMP, uuid()).
    await executeQuery("CHECKPOINT", { readonly: false });
  } catch (error) {
    console.error(`Failed to run migrations for plugin ${pluginId}:`, error);
    throw error;
  }
}

// ============================================================================
// Starting and stopping
// ============================================================================

const running = new Map<string, Plugin>();

// One at a time. If two of them interleave across awaits, sidebar items are registered
// twice, and a duplicate key in Svelte's keyed each kills the whole UI. A hub can change
// many plugins at once.
let last: Promise<unknown> = Promise.resolve();

function inTurn<T>(work: () => Promise<T>): Promise<T> {
  const turn = last.then(work);
  last = turn.catch(() => {});
  return turn;
}

type Permissions = NonNullable<ExternalPluginInfo["manifest"]["permissions"]>;

interface StartOptions {
  /** From ~/.treeline/plugins, and not built into the app */
  external?: boolean;
  /** Off for hot reload: a half-typed migration would run, and count as done. */
  migrate?: boolean;
}

/** `id` and `permissions`: from the manifest file, for a plugin that has one. */
export function startPlugin(
  plugin: Plugin,
  id: string = plugin.manifest.id,
  permissions: Permissions = plugin.manifest.permissions ?? {},
  options: StartOptions = {}
): Promise<void> {
  return inTurn(() => start(plugin, id, permissions, options));
}

async function start(
  plugin: Plugin,
  id: string,
  permissions: Permissions,
  { external = false, migrate = true }: StartOptions
): Promise<void> {
  // The new format has the tables directly, the old one had tables.read and so on.
  const tables = {
    read: permissions.read ?? permissions.tables?.read,
    write: permissions.write ?? permissions.tables?.write,
    create: permissions.create ?? permissions.tables?.create,
    schemaName: permissions.schemaName,
  };
  registry.setPluginPermissions(id, tables);

  // Also without any migrations: the schema's existence is what tells the core that the
  // plugin has been set up.
  if (migrate) {
    await runPluginMigrations(id, getPluginSchemaName(id, tables), plugin.migrations ?? []);
  }

  if (external) {
    registry.registerSidebarSection({ id: "plugins", title: "Plugins", order: 10 });
  }
  const context: PluginContext = {
    registerSidebarSection: registry.registerSidebarSection.bind(registry),
    registerSidebarItem: (item) =>
      registry.registerSidebarItem(external ? { ...item, sectionId: "plugins" } : item),
    registerView: (view) => registry.registerView(view, id),
    registerCommand: registry.registerCommand.bind(registry),
    registerStatusBarItem: registry.registerStatusBarItem.bind(registry),
    openView: registry.openView.bind(registry),
    executeCommand: registry.executeCommand.bind(registry),
    db: {} as any, // Database access is provided via SDK props
    theme: themeManager,
  };
  await plugin.activate(context);
  running.set(id, plugin);
}

/** `keepTabs`: it's about to start again, and its tabs then show the new version. */
export function stopPlugin(id: string, options: { keepTabs?: boolean } = {}): Promise<void> {
  return inTurn(() => stop(id, options));
}

async function stop(id: string, options: { keepTabs?: boolean }): Promise<void> {
  try {
    await running.get(id)?.deactivate?.();
  } catch (error) {
    console.warn(`Plugin ${id} didn't stop cleanly:`, error);
  }
  registry.unregisterPlugin(id, options);
  running.delete(id);
}

/** Start what's in ~/.treeline/plugins under this id now, instead of what runs of it. */
export function startExternalPlugin(id: string, options: { migrate?: boolean } = {}): Promise<void> {
  return inTurn(async () => {
    await stop(id, { keepTabs: true });
    const installed = await invoke<ExternalPluginInfo[]>("discover_plugins");
    const manifest = installed.find((p) => p.manifest.id === id)?.manifest;
    if (manifest) {
      await start(await loadCode(manifest), id, manifest.permissions ?? {}, { ...options, external: true });
    }
    // Whatever it doesn't have anymore
    for (const tab of registry.tabs.filter((t) => !registry.hasView(t.viewId))) {
      registry.closeTab(tab.id);
    }
  });
}

export async function loadCode(manifest: ExternalPluginInfo["manifest"]): Promise<Plugin> {
  const folder = await invoke<string>("get_plugins_dir");
  const url = convertFileSrc(`${folder}/${manifest.id}/${manifest.main}`);
  // The same address would give the same code again after an update.
  const module = await import(/* @vite-ignore */ `${url}?t=${Date.now()}`);
  if (!module.plugin) throw new Error(`${manifest.name} doesn't export 'plugin'`);
  return module.plugin;
}
