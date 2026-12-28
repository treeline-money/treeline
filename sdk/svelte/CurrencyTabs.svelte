<script lang="ts">
  /**
   * Which currency to look at. Not there if there's only one.
   *
   * import CurrencyTabs from "@treeline-money/plugin-sdk/CurrencyTabs.svelte";
   */
  import { currencyName } from "../dist/index.js";

  interface Props {
    currencies: string[];
    current: string;
    onchoose: (currency: string) => void;
  }
  let { currencies, current, onchoose }: Props = $props();
</script>

{#if currencies.length > 1}
  <div class="currency-tabs" role="tablist" aria-label="Currency">
    {#each currencies as currency (currency)}
      <button
        class="currency-tab"
        class:on={currency === current}
        role="tab"
        aria-selected={currency === current}
        onclick={() => onchoose(currency)}
      >
        {currencyName(currency)}
      </button>
    {/each}
  </div>
{/if}

<style>
  .currency-tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .currency-tab {
    padding: 4px 10px;
    background: transparent;
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.5px;
    cursor: pointer;
  }

  .currency-tab:hover {
    background: var(--bg-tertiary);
    color: var(--text-primary);
  }

  .currency-tab.on {
    background: var(--bg-active);
    border-color: var(--accent-primary);
    color: var(--accent-primary);
  }
</style>
