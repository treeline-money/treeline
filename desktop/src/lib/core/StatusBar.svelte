<script lang="ts">
  import { registry, themeManager } from "../sdk";
  import type { StatusBarItem } from "../sdk";
  import StatusBarActivity from "./StatusBarActivity.svelte";
  import HubWatchStatus from "./HubWatchStatus.svelte";
  import HubConflictModal from "./HubConflictModal.svelte";
  import ThemePicker from "./ThemePicker.svelte";

  let statusBarItems = $state<StatusBarItem[]>(registry.statusBarItems);
  let themeName = $state("");
  let choosingTheme = $state(false);

  $effect(() => {
    return registry.subscribe(() => {
      statusBarItems = registry.statusBarItems;
    });
  });

  $effect(() => {
    return themeManager.subscribe((id) => {
      themeName = themeManager.getAvailableThemes().find((t) => t.id === id)?.name ?? id;
    });
  });

  let leftItems = $derived(statusBarItems.filter((i) => i.position === "left"));
  let rightItems = $derived(statusBarItems.filter((i) => i.position === "right"));

  let conflictModalOpen = $state(false);

  // The persistent conflict toast's "Review & resolve" action opens the
  // modal from outside this component.
  $effect(() => {
    return registry.on("hub:conflict:open", () => {
      conflictModalOpen = true;
    });
  });
</script>

<footer class="statusbar">
  <div class="statusbar-left">
    <StatusBarActivity />
    {#each leftItems as item (item.id)}
      <item.component />
    {/each}
  </div>

  <div class="statusbar-right">
    <HubWatchStatus onConflictClick={() => (conflictModalOpen = true)} />
    {#each rightItems as item (item.id)}
      <item.component />
    {/each}

    <button
      class="statusbar-item"
      onclick={() => (choosingTheme = !choosingTheme)}
      title="Change theme"
      aria-haspopup="listbox"
      aria-expanded={choosingTheme}
    >
      <span class="item-icon">◐</span>
      <span class="item-text">{themeName}</span>
    </button>
  </div>
</footer>

{#if choosingTheme}
  <ThemePicker onclose={() => (choosingTheme = false)} />
{/if}

<HubConflictModal isOpen={conflictModalOpen} onClose={() => (conflictModalOpen = false)} />

<style>
  .statusbar {
    height: 24px;
    background: var(--statusbar-bg);
    border-top: 1px solid var(--statusbar-border);
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 var(--spacing-sm);
    font-size: 11px;
    user-select: none;
  }

  .statusbar-left,
  .statusbar-right {
    display: flex;
    align-items: center;
    gap: var(--spacing-xs);
  }

  .statusbar-item {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 2px var(--spacing-sm);
    background: transparent;
    border: none;
    border-radius: var(--radius-sm);
    color: var(--text-secondary);
    font-size: 11px;
    font-family: var(--font-sans);
    cursor: pointer;
    transition: background 0.1s, color 0.1s;
  }

  .statusbar-item:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .item-icon {
    font-size: 12px;
  }

  :global(.statusbar-item) {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 2px var(--spacing-sm);
    background: transparent;
    border: none;
    border-radius: var(--radius-sm);
    color: var(--text-secondary);
    font-size: 11px;
    font-family: var(--font-sans);
    cursor: pointer;
    transition: background 0.1s, color 0.1s;
  }

  :global(.statusbar-item:hover) {
    background: var(--bg-hover);
    color: var(--text-primary);
  }
</style>
