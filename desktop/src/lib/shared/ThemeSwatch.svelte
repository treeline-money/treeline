<script lang="ts">
  /** The app in a few pixels, in the colors of a theme */
  import { themeManager } from "../sdk";

  let { id }: { id: string } = $props();
  let v = $derived(themeManager.variablesOf(id));
</script>

<span class="swatch" style:background={v["--bg-primary"]} style:border-color={v["--border-primary"]} aria-hidden="true">
  <span class="side" style:background={v["--sidebar-bg"]} style:border-color={v["--border-primary"]}>
    <span style:background={v["--accent-primary"]}></span>
  </span>
  <span class="page">
    <span class="words" style:background={v["--text-primary"]}></span>
    <span class="words short" style:background={v["--text-muted"]}></span>
    <span class="dots">
      <span style:background={v["--color-positive"]}></span>
      <span style:background={v["--color-negative"]}></span>
      <span style:background={v["--accent-warning"]}></span>
    </span>
  </span>
</span>

<style>
  .swatch {
    display: flex;
    flex: none;
    width: var(--swatch-width, 44px);
    aspect-ratio: 3 / 2;
    border: 1px solid;
    border-radius: 4px;
    overflow: hidden;
  }

  .side {
    width: 26%;
    padding: 10% 6% 0;
    border-right: 1px solid;
  }

  .side > span {
    display: block;
    height: 10%;
    min-height: 2px;
    border-radius: 1px;
  }

  .page {
    display: flex;
    flex: 1;
    flex-direction: column;
    justify-content: space-evenly;
    padding: 4% 10%;
  }

  .words {
    width: 80%;
    height: 9%;
    min-height: 2px;
    border-radius: 1px;
  }

  .short {
    width: 50%;
  }

  .dots {
    display: flex;
    gap: 8%;
  }

  .dots > span {
    width: 16%;
    aspect-ratio: 1;
    border-radius: 50%;
  }
</style>
