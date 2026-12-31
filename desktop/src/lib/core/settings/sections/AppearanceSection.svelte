<script lang="ts">
  import { themeManager, type AppSettings } from "../../../sdk";
  import ThemeSwatch from "../../../shared/ThemeSwatch.svelte";
  import "../settings-shared.css";

  interface Props {
    currentTheme: AppSettings["theme"];
    onThemeChange: (theme: AppSettings["theme"]) => void;
  }

  let { currentTheme, onThemeChange }: Props = $props();

  const themes = themeManager.getAvailableThemes();
  const groups = [
    { name: "Dark", themes: themes.filter((t) => themeManager.modeOf(t.id) === "dark") },
    { name: "Light", themes: themes.filter((t) => themeManager.modeOf(t.id) === "light") },
  ].filter((group) => group.themes.length > 0);
</script>

{#snippet option(id: string, name: string, swatches: string[])}
  <label class="theme-option" class:selected={currentTheme === id}>
    <input type="radio" name="theme" value={id} checked={currentTheme === id} onchange={() => onThemeChange(id)} />
    <span class="theme-preview">
      {#each swatches as swatch (swatch)}<ThemeSwatch id={swatch} />{/each}
    </span>
    <span class="theme-label">{name}</span>
  </label>
{/snippet}

<section class="section">
  <h3 class="section-title">Appearance</h3>

  <div class="setting-group">
    <h4 class="group-title">Theme</h4>
    <div class="theme-options">
      {@render option("system", "Like the system", ["light", "dark"])}
    </div>
  </div>

  {#each groups as group (group.name)}
    <div class="setting-group">
      <h4 class="group-title">{group.name}</h4>
      <div class="theme-options">
        {#each group.themes as theme (theme.id)}
          {@render option(theme.id, theme.name, [theme.id])}
        {/each}
      </div>
    </div>
  {/each}
</section>

<style>
  .theme-options {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(104px, 1fr));
    gap: var(--spacing-md);
  }

  .theme-option {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    cursor: pointer;
  }

  .theme-option input {
    position: absolute;
    opacity: 0;
    pointer-events: none;
  }

  .theme-preview {
    --swatch-width: 90px;
    display: flex;
    padding: 2px;
    border: 2px solid transparent;
    border-radius: 7px;
  }

  .theme-preview:has(> :nth-child(2)) {
    --swatch-width: 45px;
    align-items: center;
    height: 66px;
  }

  .theme-option:hover .theme-preview {
    border-color: var(--border-primary);
  }

  .theme-option.selected .theme-preview {
    border-color: var(--accent-primary);
  }

  .theme-option input:focus-visible + .theme-preview {
    outline: 2px solid var(--border-focus);
    outline-offset: 2px;
  }

  .theme-label {
    font-size: 12px;
    text-align: center;
    color: var(--text-secondary);
  }

  .theme-option.selected .theme-label {
    color: var(--text-primary);
    font-weight: 500;
  }
</style>
