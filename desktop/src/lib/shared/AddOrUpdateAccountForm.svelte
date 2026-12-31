<script lang="ts">
  /**
   * Shared form component for creating new accounts
   * Used by both AccountsView and ImportModal
   */
  import { SUPPORTED_CURRENCIES } from "./currency";
  import { getCurrency } from "./currencyStore.svelte";

  export type BalanceClassification = "asset" | "liability";

  export interface AddAccountFormData {
    name: string;
    nickname: string;
    institution_name: string;
    account_type: string;
    classification: BalanceClassification;
    currency?: string;
    initial_balance: string;
  }

  interface Props {
    onsubmit: (data: AddAccountFormData) => void;
    oncancel: () => void;
    isSaving?: boolean;
    showInitialBalance?: boolean;
    showClassification?: boolean;
    submitLabel?: string;
    cancelLabel?: string;
    initialValues?: Partial<AddAccountFormData>;
    /** The bank says which one it is, so it can't be changed here. */
    bankCurrency?: string;
  }

  let {
    onsubmit,
    oncancel,
    isSaving = false,
    showInitialBalance = true,
    showClassification = true,
    submitLabel = "Add Account",
    cancelLabel = "Cancel",
    initialValues,
    bankCurrency,
  }: Props = $props();

  let form = $state<AddAccountFormData>({
    name: initialValues?.name ?? "",
    nickname: initialValues?.nickname ?? "",
    institution_name: initialValues?.institution_name ?? "",
    account_type: initialValues?.account_type ?? "",
    classification: initialValues?.classification ?? "asset",
    currency: bankCurrency ? undefined : (initialValues?.currency ?? getCurrency()),
    initial_balance: initialValues?.initial_balance ?? "",
  });

  // An account can have one that isn't in the list
  let currencies = $derived.by(() => {
    const listed = Object.entries(SUPPORTED_CURRENCIES).map(([code, { symbol, name }]) => ({
      code,
      label: `${symbol} ${name} (${code})`,
    }));
    const own = initialValues?.currency;
    return own && !SUPPORTED_CURRENCIES[own] ? [{ code: own, label: own }, ...listed] : listed;
  });

  const KINDS = [
    { type: "depository", label: "Checking or savings", classification: "asset" },
    { type: "credit", label: "Credit card", classification: "liability" },
    { type: "investment", label: "Investment", classification: "asset" },
    { type: "loan", label: "Loan", classification: "liability" },
    { type: "other", label: "Something else", classification: "asset" },
  ] as const;

  // What's rarely needed for a new account. When editing, all of it is of interest.
  let showMore = $state(!!initialValues);
  // Whether it's a card decides which sign its purchases have, so it has to be said.
  let isComplete = $derived(!!form.name.trim() && (!!initialValues || !!form.account_type));

  function chooseKind(kind: (typeof KINDS)[number]) {
    form.account_type = kind.type;
    form.classification = kind.classification;
  }

  /** Any other type is fine too. */
  function typeKind(type: string) {
    const kind = KINDS.find((kind) => kind.type === type.trim().toLowerCase());
    if (kind) chooseKind(kind);
    else form.account_type = type;
  }

  function handleSubmit() {
    if (!isComplete) return;
    onsubmit(form);
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      handleSubmit();
    } else if (e.key === "Escape") {
      oncancel();
    }
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="add-account-form" onkeydown={handleKeydown}>
  <label class="form-field">
    Account name
    <input type="text" bind:value={form.name} placeholder="e.g., Checking, Home Equity" />
  </label>

  <div class="form-field">
    <span class="field-label">What kind of account is it?</span>
    <div class="kinds">
      {#each KINDS as kind}
        <button
          type="button"
          class="kind"
          class:selected={form.account_type === kind.type}
          aria-pressed={form.account_type === kind.type}
          onclick={() => chooseKind(kind)}
        >
          {kind.label}
        </button>
      {/each}
    </div>
  </div>

  {#if showInitialBalance}
    <label class="form-field">
      {form.classification === "liability" ? "What you owe today" : "Balance today"} (optional)
      <input type="text" bind:value={form.initial_balance} placeholder="0.00" />
    </label>
  {/if}

  {#if !showMore}
    <button type="button" class="more" onclick={() => (showMore = true)}>
      More options: nickname, bank, currency, own type
    </button>
  {:else}
    <label class="form-field">
      Nickname (optional)
      <input type="text" bind:value={form.nickname} placeholder="Display name" />
    </label>

    <label class="form-field">
      Institution (optional)
      <input type="text" bind:value={form.institution_name} placeholder="e.g., Chase, Fidelity" />
    </label>

    <label class="form-field">
      Type
      <input type="text" value={form.account_type} oninput={(e) => typeKind(e.currentTarget.value)} />
      <span class="field-hint">The buttons above fill this in, or type one of your own, like "property"</span>
    </label>

    <label class="form-field">
      Currency
      {#if bankCurrency}
        <span class="bank-currency">{bankCurrency}</span>
        <span class="field-hint">Set by your bank</span>
      {:else}
        <select bind:value={form.currency} aria-label="Currency">
          {#each currencies as { code, label }}
            <option value={code}>{label}</option>
          {/each}
        </select>
      {/if}
    </label>
  {/if}

  {#if showClassification && (showMore || form.account_type === "other")}
    <div class="form-field">
      <span class="field-label">In your net worth, it's</span>
      <div class="radio-group">
        {#each [["asset", "Asset: something you have"], ["liability", "Liability: something you owe"]] as const as [value, label]}
          <label class="radio-option">
            <input type="radio" name="add-account-classification" {value} bind:group={form.classification} />
            {label}
          </label>
        {/each}
      </div>
    </div>
  {/if}

  <div class="form-actions">
    <button class="btn-secondary" onclick={oncancel} type="button">{cancelLabel}</button>
    <button
      class="btn-primary"
      onclick={handleSubmit}
      disabled={isSaving || !isComplete}
      type="button"
    >
      {isSaving ? "Creating..." : submitLabel}
    </button>
  </div>
</div>

<style>
  .add-account-form {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-md);
  }

  .form-field {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted);
  }

  .form-field input[type="text"] {
    padding: 8px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 13px;
    font-weight: 400;
  }

  .form-field select {
    padding: 8px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 13px;
    font-weight: 400;
    padding-right: 28px;
    appearance: none;
    -webkit-appearance: none;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 12 12'%3E%3Cpath fill='%239ca3af' d='M2 4l4 4 4-4'/%3E%3C/svg%3E");
    background-repeat: no-repeat;
    background-position: right 8px center;
    cursor: pointer;
  }

  .bank-currency {
    font-size: 13px;
    font-weight: 400;
    color: var(--text-primary);
  }

  .form-field select:focus,
  .form-field input[type="text"]:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  .field-label {
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted);
  }

  .field-hint {
    font-size: 11px;
    font-weight: 400;
    color: var(--text-muted);
    opacity: 0.8;
  }

  .kinds {
    display: flex;
    flex-wrap: wrap;
    gap: var(--spacing-sm);
  }

  .kind {
    padding: 7px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 6px;
    color: var(--text-primary);
    font-size: 13px;
    cursor: pointer;
  }

  .kind:hover {
    border-color: var(--text-muted);
  }

  .kind.selected {
    background: color-mix(in srgb, var(--accent-primary) 20%, transparent);
    border-color: var(--accent-primary);
  }

  .more {
    align-self: flex-start;
    padding: 0;
    background: none;
    border: none;
    color: var(--accent-primary);
    font-size: 12px;
    cursor: pointer;
  }

  .more:hover {
    text-decoration: underline;
  }

  .radio-group {
    display: flex;
    gap: var(--spacing-lg);
    margin-top: 4px;
  }

  .radio-option {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    font-weight: 400;
    color: var(--text-primary);
    cursor: pointer;
  }

  .radio-option input[type="radio"] {
    margin: 0;
    cursor: pointer;
  }

  .form-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--spacing-sm);
    margin-top: var(--spacing-sm);
    padding-top: var(--spacing-sm);
    border-top: 1px solid var(--border-primary);
  }

  .btn-secondary {
    padding: 8px 16px;
    background: var(--bg-secondary);
    border: 1px solid var(--border-primary);
    border-radius: 6px;
    color: var(--text-primary);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.15s ease;
  }

  .btn-secondary:hover {
    background: var(--bg-tertiary);
    border-color: var(--text-muted);
  }

  .btn-primary {
    padding: 8px 16px;
    background: var(--accent-primary);
    border: 1px solid var(--accent-primary);
    border-radius: 6px;
    color: var(--on-accent, white);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.15s ease;
  }

  .btn-primary:hover:not(:disabled) {
    opacity: 0.9;
  }

  .btn-primary:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }
</style>
