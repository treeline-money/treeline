<script lang="ts">
  /** The list above the status bar. The whole app shows the theme the mouse or the arrow keys are on. */
  import { themeManager } from "../sdk";
  import ThemeSwatch from "../shared/ThemeSwatch.svelte";

  let { onclose }: { onclose: () => void } = $props();

  const themes = themeManager.getAvailableThemes();
  const groups = [
    { name: "Dark", themes: themes.filter((t) => themeManager.modeOf(t.id) === "dark") },
    { name: "Light", themes: themes.filter((t) => themeManager.modeOf(t.id) === "light") },
  ].filter((group) => group.themes.length > 0);
  const inOrder = groups.flatMap((group) => group.themes);

  let on = $state(themeManager.current);
  let list: HTMLDivElement;

  function look(id: string) {
    on = id;
    themeManager.preview(id);
  }

  function goBack() {
    look(themeManager.current);
  }

  function close() {
    goBack();
    onclose();
  }

  function choose(id: string) {
    themeManager.setTheme(id);
    onclose();
  }

  function handleKeyDown(e: KeyboardEvent) {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) {
      const at = inOrder.findIndex((t) => t.id === on);
      look(inOrder[(at + step + inOrder.length) % inOrder.length].id);
      list.querySelector(`[data-theme="${CSS.escape(on)}"]`)?.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter") {
      choose(on);
    } else if (e.key === "Escape") {
      close();
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
  }

  function start(node: HTMLElement) {
    node.focus();
    node.querySelector("[aria-selected=true]")?.scrollIntoView({ block: "center" });
  }
</script>

<div class="backdrop" onclick={close} role="presentation"></div>
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="themes"
  role="listbox"
  aria-label="Theme"
  tabindex="-1"
  bind:this={list}
  use:start
  onkeydown={handleKeyDown}
  onmouseleave={goBack}
>
  {#each groups as group (group.name)}
    <div class="group">{group.name}</div>
    {#each group.themes as theme (theme.id)}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <div
        class="theme"
        class:on={theme.id === on}
        role="option"
        tabindex="-1"
        aria-selected={theme.id === themeManager.current}
        data-theme={theme.id}
        onmouseenter={() => look(theme.id)}
        onclick={() => choose(theme.id)}
      >
        <ThemeSwatch id={theme.id} />
        <span class="name">{theme.name}</span>
        {#if theme.id === themeManager.current}<span class="check">✓</span>{/if}
      </div>
    {/each}
  {/each}
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 900;
  }

  .themes {
    position: fixed;
    right: 8px;
    bottom: 30px;
    z-index: 901;
    width: 240px;
    max-height: min(560px, calc(100vh - 80px));
    overflow-y: auto;
    padding: 6px;
    background: var(--palette-bg);
    border: 1px solid var(--palette-border);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-lg);
    outline: none;
    user-select: none;
  }

  .group {
    padding: 8px 8px 4px;
    font-size: 10px;
    font-weight: 600;
    letter-spacing: 0.5px;
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .theme {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 5px 8px;
    border-radius: var(--radius-md);
    font-size: 13px;
    color: var(--text-primary);
    cursor: pointer;
  }

  .theme.on {
    background: var(--palette-item-hover);
  }

  .check {
    margin-left: auto;
    color: var(--accent-primary);
  }
</style>
