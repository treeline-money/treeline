<script lang="ts">
  import { Icon } from "../shared";
  import {
    getHubConflicts,
    listBackups,
    reloadWithHubData,
    resolveHubConflicts,
    registry,
    toast,
    type BackupMetadata,
    type ConflictReport,
    type DataSummary,
  } from "../sdk";
  import "./settings/settings-shared.css";
  import { errorText } from "../shared/errors";

  interface Props {
    isOpen: boolean;
    onClose: () => void;
  }

  let { isOpen, onClose }: Props = $props();

  /** Ignore close requests while the merge+push is in flight — it only
   *  takes a few seconds and closing mid-operation reads as "nothing
   *  happened" even though the push completes. */
  function requestClose() {
    if (phase !== "resolving") onClose();
  }

  type Phase = "loading" | "ready" | "resolving" | "error";
  let phase = $state<Phase>("loading");
  let report = $state<ConflictReport | null>(null);
  let errorMessage = $state<string | null>(null);
  let resolvingSide = $state<"local" | "hub" | "backup" | null>(null);
  let backups = $state<BackupMetadata[]>([]);
  /** The backup that's selected, while choosing one */
  let backup = $state<string | null>(null);

  $effect(() => {
    if (isOpen) {
      void load();
    } else {
      phase = "loading";
      report = null;
      errorMessage = null;
      resolvingSide = null;
      backup = null;
    }
  });

  async function load(oneSide = false) {
    phase = "loading";
    errorMessage = null;
    try {
      report = await getHubConflicts(oneSide);
      backups = report.whole_choice?.synced_before ? await listBackups() : [];
      backup = null;
      phase = "ready";
    } catch (e) {
      errorMessage = errorText(e);
      phase = "error";
    }
  }

  async function resolve(keep: "local" | "hub") {
    phase = "resolving";
    resolvingSide = backup ? "backup" : keep;
    try {
      const result = await resolveHubConflicts(keep, !!report?.whole_choice, backup);
      if (result.status === "cant_merge") {
        await load(true);
        return;
      }
      if (result.status === "took_hub_data" || result.status === "restored") {
        reloadWithHubData();
        return;
      }
      toast.success(
        report?.whole_choice
          ? "The hub now has this device's data"
          : keep === "local"
            ? "Conflict resolved — this device's values won and were pushed to the hub"
            : "Conflict resolved — the hub's values won; your other changes were pushed",
      );
      registry.emit("data:refresh");
      onClose();
    } catch (e) {
      errorMessage = errorText(e);
      phase = "error";
    }
  }

  function fmt(value: unknown): string {
    const s =
      value === null || value === undefined
        ? "(empty)"
        : typeof value === "string"
          ? value
          : JSON.stringify(value);
    return s.length > 80 ? s.slice(0, 77) + "…" : s;
  }

  function fmtRow(row: Record<string, unknown>): string {
    const s = Object.entries(row)
      .map(([k, v]) => `${k}: ${fmt(v)}`)
      .join(", ");
    return s.length > 120 ? s.slice(0, 117) + "…" : s;
  }

  const count = (n: number, thing: string) =>
    `${n.toLocaleString()} ${thing}${n === 1 ? "" : "s"}`;

  function describe({ accounts, transactions }: DataSummary): string {
    return `${count(accounts, "account")}, ${count(transactions, "transaction")}`;
  }

  let otherChanges = $derived(
    report ? report.local_only_changes + report.hub_only_changes : 0,
  );
</script>

{#snippet changes(side: DataSummary)}
  {#if side.changes !== undefined}
    <span class="changes">{count(side.changes, "change")} since the last sync</span>
  {/if}
{/snippet}

{#if isOpen}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="sub-modal-overlay"
    onclick={requestClose}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
  >
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="sub-modal conflict-modal" onclick={(e) => e.stopPropagation()}>
      <div class="sub-modal-header">
        <span class="sub-modal-title">
          {#if backup}
            Restore a backup
          {:else}
            {report?.whole_choice ? "Choose which data to keep" : "Resolve sync conflict"}
          {/if}
        </span>
        <button class="close-btn" onclick={requestClose} aria-label="Close">
          <Icon name="x" size={18} />
        </button>
      </div>

      <div class="sub-modal-body">
        {#if phase === "loading"}
          <div class="conflict-progress">
            <div class="spinner"></div>
            <span>Comparing this device with the hub…</span>
          </div>
        {:else if phase === "resolving"}
          <div class="conflict-progress">
            <div class="spinner"></div>
            {#if resolvingSide === "backup"}
              <span>Restoring the backup here and on the hub…</span>
            {:else if report?.whole_choice}
              <span>
                {resolvingSide === "local"
                  ? "Sending this device's data to the hub…"
                  : "Getting the hub's data…"}
              </span>
            {:else}
              <span>
                Merging ({resolvingSide === "local"
                  ? "keeping this device's values"
                  : "keeping the hub's values"}) and pushing to the hub…
              </span>
            {/if}
          </div>
        {:else if phase === "error"}
          <p class="group-desc conflict-error">{errorMessage}</p>
          <div class="sub-modal-actions">
            <button class="btn secondary" onclick={() => void load()}>Retry</button>
            <button class="btn secondary" onclick={requestClose}>Close</button>
          </div>
        {:else if backup}
          <p class="group-desc">
            This device and the hub both go back to how this device was then.
            Changes made since aren't in it. What both have now is backed up
            first.
          </p>
          <div class="backups">
            {#each backups as { name, created_at } (name)}
              <label class:selected={backup === name}>
                <input type="radio" name="backup" value={name} bind:group={backup} />
                {new Date(created_at).toLocaleString(undefined, {
                  dateStyle: "medium",
                  timeStyle: "medium",
                })}
              </label>
            {/each}
          </div>
          <div class="sub-modal-actions">
            <button class="btn secondary" onclick={() => (backup = null)}>Back</button>
            <button class="btn primary" onclick={() => void resolve("local")}>
              Restore and sync
            </button>
          </div>
        {:else if report?.whole_choice}
          {@const { local, hub, synced_before } = report.whole_choice}
          <p class="group-desc">
            {#if synced_before}
              This device and the hub both changed since the last sync, and the
              changes couldn't be combined. Keep one side, and syncing works
              again. What gets replaced is backed up first.
            {:else}
              This device and the hub both have data, and haven't synced before.
              Keep one, and it replaces the other. What gets replaced is backed
              up first.
            {/if}
          </p>
          <dl class="sides">
            <div>
              <dt>This device</dt>
              <dd>{describe(local)}{@render changes(local)}</dd>
            </div>
            <div>
              <dt>Hub</dt>
              <dd>
                {#if hub}
                  {describe(hub)}{@render changes(hub)}
                {:else}
                  Encrypted with a password this device doesn't have
                {/if}
              </dd>
            </div>
          </dl>
          {#if !hub}
            <p class="group-desc">
              You'll be asked for that password after choosing the hub's data.
            </p>
          {/if}
          <div class="sub-modal-actions">
            {#if !synced_before}
              <button class="btn secondary" onclick={requestClose}>Decide later</button>
            {:else if backups.length > 0}
              <button class="btn secondary" onclick={() => (backup = backups[0].name)}>
                Restore a backup…
              </button>
            {/if}
            {#if hub}
              <button class="btn secondary" onclick={() => void resolve("local")}>
                Keep this device's data
              </button>
            {/if}
            <button class="btn primary" onclick={() => void resolve("hub")}>
              Use the hub's data
            </button>
          </div>
        {:else if report && report.total_conflicts === 0}
          <p class="group-desc">
            No conflicts found — this device and the hub merge cleanly. The
            watcher will sync automatically.
          </p>
          <div class="sub-modal-actions">
            <button class="btn secondary" onclick={requestClose}>Close</button>
          </div>
        {:else if report}
          <p class="group-desc">
            This device and the hub changed the same
            {report.total_conflicts === 1 ? "value" : "values"} in different
            ways. Pick which side wins — everything else
            {#if otherChanges > 0}({otherChanges} non-conflicting change{otherChanges === 1 ? "" : "s"}){/if}
            is kept from both sides either way.
          </p>

          <div class="conflict-list">
            {#each report.tables as table (table.table)}
              <div class="conflict-table">
                <div class="conflict-table-name">{table.table}</div>
                {#each table.conflicts as conflict}
                  {#if conflict.kind === "modified"}
                    <div class="conflict-row">
                      <div class="conflict-row-key" title={fmtRow(conflict.key)}>
                        {fmtRow(conflict.key)}
                      </div>
                      {#each conflict.columns as col (col.column)}
                        <div class="conflict-values">
                          <span class="conflict-col">{col.column}</span>
                          <span class="conflict-side">
                            <span class="side-label">this device</span>
                            {fmt(col.local)}
                          </span>
                          <span class="conflict-side">
                            <span class="side-label">hub</span>
                            {fmt(col.hub)}
                          </span>
                        </div>
                      {/each}
                    </div>
                  {:else if conflict.kind === "both_added"}
                    <div class="conflict-row">
                      <div class="conflict-row-key">Both sides added the same row</div>
                      <div class="conflict-values">
                        <span class="conflict-side">
                          <span class="side-label">this device</span>
                          {fmtRow(conflict.local_row)}
                        </span>
                        <span class="conflict-side">
                          <span class="side-label">hub</span>
                          {fmtRow(conflict.hub_row)}
                        </span>
                      </div>
                    </div>
                  {:else}
                    <div class="conflict-row">
                      <div class="conflict-row-key">
                        {#if conflict.deleted_by === "local"}
                          Deleted on this device, modified on the hub
                        {:else if conflict.deleted_by === "hub"}
                          Deleted on the hub, modified on this device
                        {:else}
                          Deleted on one side, modified on the other
                        {/if}
                      </div>
                      <div class="conflict-values">
                        <span class="conflict-side">
                          <span class="side-label">
                            deleted{conflict.deleted_by ? ` (${conflict.deleted_by === "local" ? "this device" : "hub"})` : ""}
                          </span>
                          {fmtRow(conflict.deleted_row)}
                        </span>
                        <span class="conflict-side">
                          <span class="side-label">
                            modified{conflict.deleted_by ? ` (${conflict.deleted_by === "local" ? "hub" : "this device"})` : ""}
                          </span>
                          {fmtRow(conflict.modified_row)}
                        </span>
                      </div>
                    </div>
                  {/if}
                {/each}
              </div>
            {/each}
          </div>

          <p class="group-desc conflict-note">
            The hub keeps backups of recent versions, so nothing is
            unrecoverable.
          </p>

          <div class="sub-modal-actions">
            <button class="btn secondary" onclick={requestClose}>Cancel</button>
            <button class="btn primary" onclick={() => void resolve("hub")}>
              Keep hub's values
            </button>
            <button class="btn primary" onclick={() => void resolve("local")}>
              Keep this device's values
            </button>
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .conflict-modal {
    max-width: 640px;
    width: 90vw;
  }
  /* The buttons depend on the phase, so they're inside the padded body. */
  .conflict-modal .sub-modal-actions {
    margin: var(--spacing-lg) calc(-1 * var(--spacing-lg)) calc(-1 * var(--spacing-lg));
  }
  .conflict-error {
    color: var(--color-danger, #dc2626);
  }
  .conflict-progress {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 14px;
    padding: 32px 16px;
    color: var(--text-secondary, #999);
    font-size: 13px;
    text-align: center;
  }
  .sides {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-sm);
    margin: 0 0 var(--spacing-md);
  }
  .sides div {
    display: flex;
    justify-content: space-between;
    gap: var(--spacing-md);
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--bg-secondary);
    border: 1px solid var(--border-primary);
    border-radius: 6px;
    font-size: 13px;
  }
  .sides dt {
    color: var(--text-muted);
  }
  .sides dd {
    margin: 0;
    color: var(--text-primary);
    text-align: right;
  }
  .backups {
    max-height: 40vh;
    overflow-y: auto;
    border: 1px solid var(--border-primary);
    border-radius: 6px;
    font-size: 13px;
  }
  .backups label {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
    padding: var(--spacing-sm) var(--spacing-md);
    cursor: pointer;
  }
  .backups label + label {
    border-top: 1px solid var(--border-primary);
  }
  .backups label.selected {
    background: var(--bg-secondary);
  }
  .changes {
    display: block;
    color: var(--text-muted);
    font-size: 12px;
  }
  .conflict-list {
    max-height: 40vh;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 12px;
    margin: 12px 0;
  }
  .conflict-table-name {
    font-weight: 600;
    font-size: 13px;
    margin-bottom: 4px;
  }
  .conflict-row {
    padding: 8px 10px;
    border: 1px solid var(--border-color, #333);
    border-radius: 6px;
    margin-bottom: 6px;
    font-size: 12px;
  }
  .conflict-row-key {
    color: var(--text-secondary, #999);
    margin-bottom: 6px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .conflict-values {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-bottom: 4px;
  }
  .conflict-col {
    font-weight: 600;
  }
  .conflict-side {
    display: flex;
    gap: 8px;
    align-items: baseline;
    word-break: break-word;
  }
  .side-label {
    flex: none;
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--text-secondary, #999);
    min-width: 72px;
  }
</style>
