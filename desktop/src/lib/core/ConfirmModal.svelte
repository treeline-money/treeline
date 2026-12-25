<script lang="ts">
  import { confirmation } from "../sdk";
  import "./settings/settings-shared.css";

  let cancelButton = $state<HTMLButtonElement>();
  $effect(() => cancelButton?.focus());
</script>

{#if confirmation.question}
  {@const { title, message, action } = confirmation.question}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="sub-modal-overlay confirm-overlay"
    onclick={(e) => e.target === e.currentTarget && confirmation.answer(false)}
    onkeydown={(e) => e.key === "Escape" && confirmation.answer(false)}
    role="alertdialog"
    aria-modal="true"
    aria-labelledby="confirm-title"
    aria-describedby="confirm-message"
    tabindex="-1"
  >
    <div class="sub-modal confirm-modal">
      <div class="sub-modal-header">
        <span class="sub-modal-title" id="confirm-title">{title}</span>
      </div>
      <div class="sub-modal-body">
        <p class="message" id="confirm-message">{message}</p>
      </div>
      <div class="sub-modal-actions">
        <button
          class="btn secondary"
          bind:this={cancelButton}
          onclick={() => confirmation.answer(false)}>Cancel</button
        >
        <button class="btn danger" onclick={() => confirmation.answer(true)}>{action}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .confirm-overlay {
    z-index: 1002; /* Above other windows, which it can be asked from */
  }
  .confirm-modal {
    max-width: 420px;
  }
  .message {
    margin: 0;
    font-size: 13px;
    line-height: 1.5;
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }
</style>
