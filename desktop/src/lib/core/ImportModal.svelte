<script lang="ts">
  /**
   * ImportModal - Global modal for importing transactions from CSV files
   * Includes account selection/creation and column mapping
   */
  import {
    Modal,
    Icon,
    formatInCurrency,
    AddOrUpdateAccountForm,
    OWED_HINT,
    parseAmount,
    parseOptionalAmount,
    typedBalance,
    type AddAccountFormData,
  } from "../shared";
  import {
    pickCsvFile,
    suggestImport,
    importCsvPreview,
    importCsvExecute,
    undoImport,
    executeQuery,
    getDemoMode,
    listImportProfiles,
    getImportProfile,
    saveImportProfile,
    getAccountProfileMapping,
    setAccountProfileMapping,
    moveImportedFile,
    toast,
    type CsvImport,
    type ImportColumnMapping,
    type ImportPreviewResult,
    type ImportExecuteResult,
    createAccount,
    type UnreadableRow,
    type ImportProfile,
    type NumberFormat,
  } from "../sdk";
  import { symbolOfCurrency } from "../shared";
  import { dayToDate, today } from "../shared/dates";
  import { formatSource, loadAccountsWithClassification, type AccountBasicInfo } from "../plugins/accounts/types";
  import { errorText } from "../shared/errors";

  interface Props {
    open: boolean;
    onclose: () => void;
    onsuccess: () => void;
    initialAccountId?: string;
    initialFilePath?: string | null;
  }

  let { open, onclose, onsuccess, initialAccountId, initialFilePath }: Props = $props();

  // Step tracking
  type Step = "file" | "account" | "mapping" | "done";
  let currentStep = $state<Step>("file");

  // Account state
  let accounts = $state<AccountBasicInfo[]>([]);
  let selectedAccountId = $state("");
  let isLoadingAccounts = $state(false);
  let showCreateAccount = $state(false);
  let isCreatingAccount = $state(false);

  // Import state
  let filePath = $state("");
  let fileName = $state("");
  let headers = $state<string[]>([]);
  let columnMapping = $state<ImportColumnMapping>({});
  let flipSigns = $state(false);
  let debitNegative = $state(false);
  let skipRows = $state(0);
  let numberFormat = $state<NumberFormat>("us");
  let useSplitAmounts = $state(false); // Toggle for debit/credit mode
  // The column with the bank's categories, and whether they become tags
  let categoryColumn = $state("");
  let categoriesAsTags = $state(false);
  let preview = $state<ImportPreviewResult | null>(null);
  let result = $state<ImportExecuteResult | null>(null);
  let error = $state<string | null>(null);
  let isImporting = $state(false);
  let isLoadingPreview = $state(false);
  let isUndoing = $state(false);
  let previewDebounceTimer: ReturnType<typeof setTimeout> | null = null;
  let demoModeWarning = $state(false);

  // Profile state
  let availableProfiles = $state<string[]>([]);
  let selectedProfile = $state("");
  let saveProfileName = $state("");
  let isSavingProfile = $state(false);
  let saveAccountMapping = $state(false);
  let accountMappedProfile = $state<string | null>(null);

  // Statement balance state (for auto-backfill)
  let statementBalance = $state("");
  let statementBalanceDate = $state("");
  // Whether balances that don't agree with the file are replaced
  let correctBalances = $state(true);
  // The choice is only there when some of them don't.
  let keepBalances = $derived(!correctBalances && (preview?.balance_changes.length ?? 0) > 0);
  let hasUserSetBalanceDate = $state(false);
  let hasCheckedExistingSnapshot = $state(false);

  // Selected account info for display
  let selectedAccount = $derived(accounts.find(a => a.id === selectedAccountId));
  let currency = $derived(selectedAccount?.currency ?? "");

  // Derived: latest transaction date from preview (empty string if no preview yet)
  let latestTransactionDate = $derived.by(() => {
    if (!preview?.preview?.length) return "";
    return preview.preview.reduce((max, txn) =>
      txn.date > max ? txn.date : max,
      preview.preview[0].date
    );
  });

  // Auto-update statement date when preview loads (if not already set by user)
  $effect(() => {
    if (latestTransactionDate && !hasUserSetBalanceDate && currentStep === "mapping") {
      statementBalanceDate = latestTransactionDate;
    }
  });

  // Check for existing balance snapshot on the statement date (for re-imports)
  async function checkExistingSnapshot() {
    if (!statementBalanceDate || !selectedAccountId || hasCheckedExistingSnapshot) return;

    try {
      const res = await executeQuery(`
        SELECT balance
        FROM sys_balance_snapshots
        WHERE account_id = '${selectedAccountId}'
          AND DATE(snapshot_time) = '${statementBalanceDate}'
        ORDER BY snapshot_time DESC
        LIMIT 1
      `);

      if (res.rows.length > 0 && !statementBalance) {
        statementBalance = typedBalance(res.rows[0][0] as number, selectedAccount?.classification ?? "asset");
      }
      hasCheckedExistingSnapshot = true;
    } catch (e) {
      // Ignore errors - just won't pre-fill
    }
  }

  // Check for existing snapshot when date changes
  $effect(() => {
    if (statementBalanceDate && selectedAccountId && currentStep === "mapping" && !hasCheckedExistingSnapshot) {
      checkExistingSnapshot();
    }
  });

  // Date range of imported transactions (fetched after import)
  let importedDateRange = $state<string | null>(null);

  let duplicates = $derived(result ? result.skipped - result.unreadable : 0);
  const rows = (n: number) => (n === 1 ? "1 row" : `${n} rows`);
  const where = (row: UnreadableRow) => `Line ${row.line}: ${row.problem}.`;

  // Whether balance column should show in preview (from CSV column OR calculated from anchor)
  let showBalanceInPreview = $derived(
    !!columnMapping.balanceColumn ||
    (preview?.preview?.some(txn => txn.balance != null) ?? false)
  );

  // A card's file in an account that isn't a liability, for example. A few rows don't tell.
  let nearlyAllIncome = $derived.by(() => {
    const amounts = preview?.preview.map((txn) => txn.amount) ?? [];
    return amounts.length >= 5 && amounts.filter((amount) => amount > 0).length >= amounts.length * 0.8;
  });

  function formatDate(dateStr: string): string {
    return dayToDate(dateStr).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" });
  }

  async function fetchImportedDateRange(batchId: string) {
    try {
      const res = await executeQuery(`
        SELECT MIN(transaction_date) as min_date, MAX(transaction_date) as max_date
        FROM sys_transactions
        WHERE csv_batch_id = '${batchId}'
      `);
      if (res.rows && res.rows.length > 0) {
        const minDate = res.rows[0][0] as string;
        const maxDate = res.rows[0][1] as string;
        if (minDate && maxDate) {
          if (minDate === maxDate) {
            importedDateRange = formatDate(minDate);
          } else {
            importedDateRange = `${formatDate(minDate)} – ${formatDate(maxDate)}`;
          }
        }
      }
    } catch (e) {
      console.error("Failed to fetch date range:", e);
    }
  }

  // Reset state when modal opens
  $effect(() => {
    if (open) {
      resetState();
      loadAccounts().then(() => {
        if (!selectedAccount) selectedAccountId = "";
        return goOn();
      });
      loadProfiles();
      checkDemoMode();
    }
  });

  async function loadProfiles() {
    try {
      availableProfiles = await listImportProfiles();
    } catch (e) {
      console.error("Failed to load profiles:", e);
      availableProfiles = [];
    }
  }

  /** Fill in what the file says by itself. `rows` are the lines above its headers. */
  async function readFile(rows?: number) {
    const found = await suggestImport(filePath, selectedAccountId, rows);
    const { categoryColumn: category, ...columns } = found.columns;
    headers = found.headers;
    skipRows = found.skipRows;
    columnMapping = columns;
    useSplitAmounts = !!(columns.debitColumn || columns.creditColumn);
    flipSigns = found.flipSigns;
    debitNegative = found.debitNegative;
    numberFormat = found.numberFormat;
    categoryColumn = category ?? "";
  }

  async function applyProfile(profileName: string) {
    if (!profileName) {
      // Back to "Auto-detect"
      selectedProfile = "";
      try {
        await readFile();
      } catch (e) {
        error = errorText(e);
      }
      return;
    }

    try {
      const profile = await getImportProfile(profileName);
      if (profile) {
        // Apply column mappings
        columnMapping = {
          dateColumn: profile.columnMappings.date,
          amountColumn: profile.columnMappings.amount,
          descriptionColumn: profile.columnMappings.description,
          debitColumn: profile.columnMappings.debit,
          creditColumn: profile.columnMappings.credit,
          balanceColumn: profile.columnMappings.balance,
        };
        // Determine if split amounts mode
        useSplitAmounts = !!(profile.columnMappings.debit || profile.columnMappings.credit);
        // Apply options
        flipSigns = profile.options.flipSigns || false;
        debitNegative = profile.options.debitNegative || false;
        skipRows = profile.options.skipRows || 0;
        numberFormat = profile.options.numberFormat || "us";
        categoriesAsTags = !!profile.columnMappings.category;
        selectedProfile = profileName;

        try {
          const found = await suggestImport(filePath, selectedAccountId, skipRows);
          headers = found.headers;
          categoryColumn = profile.columnMappings.category || (found.columns.categoryColumn ?? "");
        } catch (e) {
          console.error("Failed to read the file with this profile:", e);
        }
      }
    } catch (e) {
      console.error("Failed to apply profile:", e);
    }
  }

  /** Show the chosen file, read with the account's own profile if it has one. */
  async function openMapping() {
    await readFile();
    currentStep = "mapping";
    // For somebody without any tags the bank's categories are a start. Others have
    // their own, and shouldn't get more without asking.
    categoriesAsTags = !!categoryColumn && !(await hasTags());

    try {
      accountMappedProfile = await getAccountProfileMapping(selectedAccountId);
    } catch (e) {
      console.error("Failed to load account profile mapping:", e);
      accountMappedProfile = null;
    }
    if (accountMappedProfile) await applyProfile(accountMappedProfile);
  }

  async function hasTags(): Promise<boolean> {
    const { rows } = await executeQuery("SELECT 1 FROM sys_transactions WHERE len(tags) > 0 LIMIT 1");
    return rows.length > 0;
  }

  async function handleSaveProfile() {
    if (!saveProfileName.trim()) return;

    isSavingProfile = true;
    try {
      const profileName = saveProfileName.trim();

      await saveImportProfile(
        profileName,
        {
          date: columnMapping.dateColumn,
          amount: columnMapping.amountColumn,
          description: columnMapping.descriptionColumn,
          debit: columnMapping.debitColumn,
          credit: columnMapping.creditColumn,
          balance: columnMapping.balanceColumn,
          category: categoriesAsTags ? categoryColumn : undefined,
        },
        {
          flipSigns,
          debitNegative,
          skipRows,
          numberFormat,
        }
      );

      // Save account mapping if checkbox is checked
      if (saveAccountMapping && selectedAccountId) {
        await setAccountProfileMapping(selectedAccountId, profileName);
      }

      // Refresh profiles list
      await loadProfiles();

      // Show success toast
      const message = saveAccountMapping && selectedAccount
        ? `Profile "${profileName}" saved and set as default for ${selectedAccount.name}`
        : `Profile "${profileName}" saved`;
      toast.success(message);

      saveProfileName = "";
      saveAccountMapping = false;
    } catch (e) {
      error = errorText(e);
    } finally {
      isSavingProfile = false;
    }
  }

  function resetState() {
    currentStep = initialFilePath ? "account" : "file";
    selectedAccountId = initialAccountId || "";
    showCreateAccount = false;
    isCreatingAccount = false;
    // If we have an initial file path from drag-drop, use it
    if (initialFilePath) {
      filePath = initialFilePath;
      fileName = initialFilePath.split(/[\\/]/).pop() || "";
    } else {
      filePath = "";
      fileName = "";
    }
    headers = [];
    columnMapping = {};
    flipSigns = false;
    debitNegative = false;
    skipRows = 0;
    numberFormat = "us";
    useSplitAmounts = false;
    categoryColumn = "";
    categoriesAsTags = false;
    preview = null;
    result = null;
    error = null;
    importedDateRange = null;
    isImporting = false;
    isLoadingPreview = false;
    // Reset profile state
    selectedProfile = "";
    saveProfileName = "";
    saveAccountMapping = false;
    accountMappedProfile = null;
    // Reset statement balance state
    statementBalance = "";
    statementBalanceDate = "";
    correctBalances = true;
    hasUserSetBalanceDate = false;
    hasCheckedExistingSnapshot = false;
  }

  async function checkDemoMode() {
    demoModeWarning = await getDemoMode();
  }

  async function loadAccounts() {
    isLoadingAccounts = true;
    try {
      accounts = await loadAccountsWithClassification();
    } catch (e) {
      error = errorText(e);
    } finally {
      isLoadingAccounts = false;
    }
  }

  async function handleCreateAccount(formData: AddAccountFormData) {
    isCreatingAccount = true;
    error = null;

    try {
      const accountId = await createAccount(
        formData,
        parseOptionalAmount(formData.initial_balance),
        today()
      );

      // It was made for this file, so go on with it.
      await loadAccounts();
      selectedAccountId = accountId;
      showCreateAccount = false;
      await goOn();
    } catch (e) {
      error = errorText(e);
    } finally {
      isCreatingAccount = false;
    }
  }

  /** To the next thing that's missing: the file, its account, or how to read it */
  async function goOn() {
    error = null;
    if (!filePath) {
      currentStep = "file";
    } else if (!selectedAccountId) {
      currentStep = "account";
      showCreateAccount = accounts.length === 0;
    } else {
      try {
        await openMapping();
      } catch (e) {
        error = errorText(e);
      }
    }
  }

  // Auto-update preview when mapping or options change
  // Note: skipRows is NOT included here - handleSkipRowsChange handles that case
  // to avoid race condition between fetching new headers and triggering preview
  $effect(() => {
    if (filePath && selectedAccountId && open && currentStep === "mapping") {
      const _mapping = JSON.stringify(columnMapping);
      const _flip = flipSigns;
      const _debit = debitNegative;
      const _format = numberFormat;
      const _tags = categoriesAsTags;
      const _anchorBalance = statementBalance;
      const _anchorDate = statementBalanceDate;
      debouncedPreview();
    }
  });

  function debouncedPreview() {
    if (previewDebounceTimer) {
      clearTimeout(previewDebounceTimer);
    }
    previewDebounceTimer = setTimeout(() => {
      loadPreview();
    }, 300);
  }

  function getErrorGuidance(errorMsg: string): string | null {
    if (errorMsg.includes("number format")) {
      return "Try another one under Format.";
    }
    if (errorMsg.includes("column") && errorMsg.includes("not found")) {
      return "The selected column doesn't exist in your CSV. Please select the correct columns from the dropdowns above.";
    }
    if (errorMsg.includes("skip_rows") || errorMsg.includes("No header row")) {
      return "Try adjusting 'Skip rows' to skip any non-data rows at the top of your file.";
    }
    return null;
  }

  /** Everything that's chosen in this window */
  function csvImport(filePath: string, accountId: string): CsvImport {
    return {
      filePath,
      accountId,
      ...columnMapping,
      categoryColumn: categoriesAsTags ? categoryColumn : undefined,
      flipSigns,
      debitNegative,
      skipRows,
      numberFormat,
      anchorBalance: parseAmount(statementBalance),
      anchorDate: statementBalanceDate || null,
      keepBalances,
    };
  }

  async function loadPreview() {
    if (!filePath || !selectedAccountId) return;

    // Don't try to preview if required columns aren't selected
    if (!columnMapping.dateColumn) {
      error = null;
      preview = null;
      return;
    }
    if (!columnMapping.amountColumn && !columnMapping.debitColumn && !columnMapping.creditColumn) {
      error = null;
      preview = null;
      return;
    }

    isLoadingPreview = true;
    try {
      preview = await importCsvPreview(csvImport(filePath, selectedAccountId));
      // At the top, because there's no preview to put it next to.
      error =
        preview.preview.length === 0 && preview.first_unreadable
          ? `None of the rows can be read. ${where(preview.first_unreadable)}`
          : null;
    } catch (e) {
      const msg = errorText(e);
      error = msg;
      preview = null;
    } finally {
      isLoadingPreview = false;
    }
  }

  async function handleSkipRowsChange() {
    if (!filePath) return;

    try {
      error = null;
      await readFile(skipRows || 0);
    } catch (e) {
      error = errorText(e);
    }
  }

  async function handleFileSelect() {
    const path = await pickCsvFile();
    if (!path) return;

    filePath = path;
    fileName = path.split(/[\\/]/).pop() || path;
    await goOn();
  }

  function handleSplitAmountsToggle() {
    useSplitAmounts = !useSplitAmounts;
    if (useSplitAmounts) {
      // Switching to split mode - clear single amount
      columnMapping.amountColumn = "";
    } else {
      // Switching to single mode - clear debit/credit
      columnMapping.debitColumn = "";
      columnMapping.creditColumn = "";
    }
  }

  async function handleImportExecute() {
    if (!filePath || !selectedAccountId) return;

    isImporting = true;
    error = null;

    try {
      result = await importCsvExecute(csvImport(filePath, selectedAccountId));
      currentStep = "done";
      // Fetch the actual date range from imported transactions
      // Note: auto-tag rules are already applied by ImportService in treeline-core
      if (result.batch_id) {
        await fetchImportedDateRange(result.batch_id);
      }
      // Move file to imported folder if it was from the watch folder
      const slashPath = filePath.replaceAll("\\", "/"); // Windows
      if (slashPath.includes(".treeline/imports/") && !slashPath.includes("/imported/")) {
        try {
          await moveImportedFile(filePath);
        } catch (e) {
          console.error("Failed to move imported file:", e);
          // Non-fatal - don't block the success flow
        }
      }
    } catch (e) {
      error = errorText(e);
    } finally {
      isImporting = false;
    }
  }

  async function handleUndoImport() {
    if (!result?.batch_id) return;

    isUndoing = true;
    error = null;

    try {
      await undoImport(result);

      // Reset and close
      onclose();
    } catch (e) {
      error = errorText(e);
    } finally {
      isUndoing = false;
    }
  }

  function handleClose() {
    if (result) {
      onsuccess();
    }
    onclose();
  }

  function handleChangeFile() {
    filePath = "";
    preview = null;
    goOn();
  }

  function handleChangeAccount() {
    selectedAccountId = "";
    preview = null;
    goOn();
  }
</script>

{#snippet unreadableRows(summary: string, first?: UnreadableRow)}
  <p class="unreadable">
    {summary}
    {#if first}{where(first)}{/if}
  </p>
{/snippet}

<Modal
  {open}
  title="Import CSV"
  onclose={handleClose}
  width="720px"
>
  <div class="import-body">
    {#if demoModeWarning}
      <div class="import-demo-warning">
        <span class="warning-icon"><Icon name="beaker" size={16} /></span>
        <div class="warning-content">
          <strong>Demo Mode Active</strong>
          <p>This data will be imported to the demo database, not your real data.</p>
        </div>
      </div>
    {/if}

    {#if error}
      <div class="import-error">
        <div class="error-message">{error}</div>
        {#if getErrorGuidance(error)}
          <div class="error-guidance">{getErrorGuidance(error)}</div>
        {/if}
      </div>
    {/if}

    {#if currentStep === "file"}
      <!-- Step 1: the file -->
      <div class="import-step">
        <p class="step-title">Select File</p>
        <p class="step-hint">Download your transactions as CSV from your bank's website, then choose the file or drop it here.</p>

        {#if selectedAccount}
          <p class="preselected-file">Account: <strong>{selectedAccount.name}</strong></p>
        {/if}

        <button class="file-select-btn" onclick={handleFileSelect}>
          Select CSV File...
        </button>
      </div>

    {:else if currentStep === "account"}
      <!-- Step 2: its account -->
      <div class="import-step">
        <p class="step-title">Select Account</p>
        <p class="step-hint">Which account is this file from?</p>

        {#if filePath}
          <p class="preselected-file">
            <Icon name="file-text" size={12} />
            <strong>{fileName}</strong>
            <button class="btn-link" onclick={handleChangeFile}>Change</button>
          </p>
        {/if}

        {#if isLoadingAccounts}
          <div class="loading">Loading accounts...</div>
        {:else if showCreateAccount}
          <div class="create-account-form">
            <AddOrUpdateAccountForm
              onsubmit={handleCreateAccount}
              oncancel={() => accounts.length > 0 ? (showCreateAccount = false) : handleChangeFile()}
              isSaving={isCreatingAccount}
              submitLabel="Continue"
              cancelLabel="Back"
            />
          </div>
        {:else}
          <div class="account-list">
            {#each accounts as account}
              <button
                class="account-option"
                class:selected={selectedAccountId === account.id}
                onclick={() => selectedAccountId = account.id}
              >
                <div class="account-info">
                  <span class="account-name">{account.name}</span>
                  {#if account.institution_name}
                    <span class="account-institution">{account.institution_name}</span>
                  {/if}
                </div>
                <span class="account-classification" class:liability={account.classification === 'liability'}>
                  {account.classification === 'liability' ? 'Liability' : 'Asset'}
                </span>
              </button>
            {/each}
            <button class="account-option create-new" onclick={() => showCreateAccount = true}>
              <Icon name="plus" size={14} />
              <span>Create New Account</span>
            </button>
          </div>
        {/if}
      </div>

    {:else if currentStep === "mapping"}
      <!-- Step 3: Column Mapping -->
      <div class="import-step">
        <!-- Context bar -->
        <div class="context-bar">
          <div class="context-item">
            <span class="context-label">Account:</span>
            <span class="context-value">{selectedAccount?.name}</span>
            <span class="context-classification" class:liability={selectedAccount?.classification === 'liability'}>
              {selectedAccount?.classification === 'liability' ? 'Liability' : 'Asset'}
            </span>
            <button class="btn-link" onclick={handleChangeAccount}>Change</button>
          </div>
          <div class="context-item">
            <span class="context-label">File:</span>
            <span class="context-value file-value">{fileName}</span>
            <button class="btn-link" onclick={handleChangeFile}>Change</button>
          </div>
        </div>

        <!-- Profile & Skip Rows (combined pre-processing) -->
        <div class="preprocessing-section">
          <div class="preprocessing-row">
            {#if availableProfiles.length > 0 || accountMappedProfile}
              <div class="preprocessing-item profile-item">
                <label for="profile-select">Profile:</label>
                <select
                  id="profile-select"
                  value={selectedProfile}
                  onchange={(e) => applyProfile(e.currentTarget.value)}
                >
                  <option value="">Auto-detect</option>
                  {#each availableProfiles as profile}
                    <option value={profile}>
                      {profile}{profile === accountMappedProfile ? " ★" : ""}
                    </option>
                  {/each}
                </select>
              </div>
            {/if}
            <div class="preprocessing-item skip-item">
              <label for="skip-rows">Skip rows:</label>
              <input
                id="skip-rows"
                type="number"
                min="0"
                max="100"
                bind:value={skipRows}
                oninput={handleSkipRowsChange}
              />
            </div>
          </div>
        </div>

        <!-- Column Mapping -->
        <div class="section">
          <div class="section-title">Columns</div>

          <div class="mapping-grid">
            <label for="date-col">Date</label>
            <select id="date-col" bind:value={columnMapping.dateColumn}>
              <option value="">-- Select --</option>
              {#each headers as header}
                <option value={header}>{header}</option>
              {/each}
            </select>

            <label for="desc-col">Description</label>
            <select id="desc-col" bind:value={columnMapping.descriptionColumn}>
              <option value="">-- Select --</option>
              {#each headers as header}
                <option value={header}>{header}</option>
              {/each}
            </select>

            {#if !useSplitAmounts}
              <label for="amount-col">Amount</label>
              <div class="amount-with-toggle">
                <select id="amount-col" bind:value={columnMapping.amountColumn}>
                  <option value="">-- Select --</option>
                  {#each headers as header}
                    <option value={header}>{header}</option>
                  {/each}
                </select>
                <button class="toggle-link" onclick={handleSplitAmountsToggle}>
                  Use debit/credit
                </button>
              </div>
            {:else}
              <label for="debit-column-select">Debit</label>
              <div class="split-amount-row">
                <select id="debit-column-select" bind:value={columnMapping.debitColumn}>
                  <option value="">-- Select --</option>
                  {#each headers as header}
                    <option value={header}>{header}</option>
                  {/each}
                </select>
              </div>

              <label for="credit-column-select">Credit</label>
              <div class="split-amount-row">
                <select id="credit-column-select" bind:value={columnMapping.creditColumn}>
                  <option value="">-- Select --</option>
                  {#each headers as header}
                    <option value={header}>{header}</option>
                  {/each}
                </select>
                <button class="toggle-link" onclick={handleSplitAmountsToggle}>
                  Use single amount
                </button>
              </div>
            {/if}

            <label for="balance-col">Balance <span class="optional">(optional)</span></label>
            <select id="balance-col" bind:value={columnMapping.balanceColumn}>
              <option value="">-- None --</option>
              {#each headers as header}
                <option value={header}>{header}</option>
              {/each}
            </select>
          </div>
        </div>

        <!-- Format Options -->
        <div class="section">
          <div class="section-title">Format</div>

          <div class="format-options">
            <div class="format-row">
              <label for="number-format">Numbers:</label>
              <select id="number-format" bind:value={numberFormat}>
                <option value="us">US: 1,234.56</option>
                <option value="eu">EU: 1.234,56</option>
                <option value="eu_space">EU: 1 234,56</option>
              </select>
            </div>

            <div class="format-checkboxes">
              <label class="checkbox-label">
                <input type="checkbox" bind:checked={flipSigns} />
                Flip signs <span class="checkbox-hint">(if charges show as positive)</span>
              </label>
              <label class="checkbox-label">
                <input type="checkbox" bind:checked={debitNegative} />
                Negate debits <span class="checkbox-hint">(if debits show as positive)</span>
              </label>
              {#if categoryColumn}
                <label class="checkbox-label">
                  <input type="checkbox" bind:checked={categoriesAsTags} />
                  Use the bank's categories as tags
                  <span class="checkbox-hint">(from "{categoryColumn}")</span>
                </label>
              {/if}
            </div>
          </div>
        </div>

        <!-- Anchor Balance - only show when CSV doesn't have a balance column -->
        {#if columnMapping.dateColumn && (columnMapping.amountColumn || columnMapping.debitColumn) && !columnMapping.balanceColumn}
          <div class="section anchor-balance-section">
            <div class="section-header">
              <div class="section-title">Anchor Balance <span class="optional">(optional)</span></div>
            </div>
            <p class="section-hint">
              {#if !statementBalance}
                Without an anchor, only transactions will be imported. Add a balance to see historical account balances.
              {:else if keepBalances}
                Your balances stay as they are. This one is only used for the preview below.
              {:else}
                Treeline will calculate your balance for each day in the file, and replace the ones you already have for those days. See the Balance column in preview below.
              {/if}
            </p>
            <div class="balance-inputs">
              <div class="balance-input-group">
                <label for="anchor-balance">Ending balance</label>
                <div class="input-with-prefix">
                  <span class="input-prefix">{symbolOfCurrency(currency)}</span>
                  <input
                    id="anchor-balance"
                    type="text"
                    inputmode="decimal"
                    placeholder="0.00"
                    bind:value={statementBalance}
                    oninput={(e) => {
                      statementBalance = e.currentTarget.value.replace(/[^0-9.-]/g, '').replace(/(\..*)\./g, '$1');
                    }}
                  />
                </div>
              </div>
              <div class="balance-input-group">
                <label for="anchor-date">As of date</label>
                <input
                  id="anchor-date"
                  type="date"
                  bind:value={statementBalanceDate}
                  onchange={() => { hasUserSetBalanceDate = true; hasCheckedExistingSnapshot = false; }}
                />
              </div>
            </div>
            {#if selectedAccount?.classification === 'liability'}
              <p class="credit-card-hint">{OWED_HINT}</p>
            {/if}
          </div>
        {/if}

        <!-- Preview -->
        {#if columnMapping.dateColumn && (columnMapping.amountColumn || columnMapping.debitColumn || columnMapping.creditColumn)}
          <div class="section preview-section">
            <div class="section-header">
              <div class="section-title">Preview</div>
              {#if isLoadingPreview}
                <span class="preview-loading">Loading...</span>
              {/if}
            </div>

            {#if preview && preview.preview.length > 0}
              {#if preview.unreadable > 0}
                {@render unreadableRows(
                  `${rows(preview.unreadable)} can't be read and won't be imported.`,
                  preview.first_unreadable
                )}
              {/if}
              {#if preview.balance_changes.length > 0}
                {@const count = preview.balance_changes.length}
                <div class="balance-changes">
                  <label class="checkbox-label">
                    <input type="checkbox" bind:checked={correctBalances} />
                    Correct my balances with this file
                  </label>
                  <p class="balance-changes-hint">
                    {#if !correctBalances}
                      Your balances stay as they are. Only the transactions are imported.
                    {:else if count === 1}
                      1 balance doesn't agree with it and will be replaced or removed.
                    {:else}
                      {count} balances don't agree with it and will be replaced or removed.
                    {/if}
                  </p>
                  <div class="balance-changes-table" class:keep={!correctBalances}>
                    <table>
                      <thead>
                        <tr>
                          <th>Date</th>
                          <th class="amount">{columnMapping.balanceColumn ? "In the file" : "Calculated"}</th>
                          <th class="amount">Existing</th>
                          <th></th>
                        </tr>
                      </thead>
                      <tbody>
                        {#each preview.balance_changes as change}
                          <tr>
                            <td class="date">{change.date}</td>
                            <td class="amount">{change.balance === null ? "—" : formatInCurrency(change.balance, currency)}</td>
                            <td class="amount existing">
                              {formatInCurrency(change.existing, currency)}
                              {#if change.existing_source}
                                <span class="source">({formatSource(change.existing_source)})</span>
                              {/if}
                            </td>
                            <td class="status">
                              <span class="badge">
                                {!correctBalances ? "Keep" : change.balance === null ? "Remove" : "Replace"}
                              </span>
                            </td>
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                  </div>
                </div>
              {/if}
              {#if nearlyAllIncome}
                <p class="unreadable">
                  Nearly all of these count as income. If they're purchases, change
                  "{useSplitAmounts ? "Negate debits" : "Flip signs"}" above.
                </p>
              {/if}
              <div class="preview-table" class:with-balance={showBalanceInPreview}>
                <div class="preview-row header">
                  <span class="preview-date">Date</span>
                  <span class="preview-desc">Description</span>
                  <span class="preview-amount">Amount</span>
                  {#if showBalanceInPreview}
                    <span class="preview-balance">Balance</span>
                  {/if}
                </div>
                <div class="preview-body">
                  {#each preview.preview.slice(0, 100) as txn}
                    <div class="preview-row">
                      <span class="preview-date">{txn.date}</span>
                      <span class="preview-desc">
                        {txn.description || ""}
                        {#each txn.tags as tag}<span class="preview-tag">{tag}</span>{/each}
                      </span>
                      <span class="preview-amount" class:negative={txn.amount < 0}>
                        {formatInCurrency(txn.amount, currency)}
                      </span>
                      {#if showBalanceInPreview}
                        <span class="preview-balance">
                          {txn.balance != null ? formatInCurrency(txn.balance, currency) : "—"}
                        </span>
                      {/if}
                    </div>
                  {/each}
                </div>
              </div>
              <div class="preview-legend">
                <span class="negative">Red = spending</span>
                <span class="positive">Green = income</span>
                {#if preview.preview.length > 100}
                  <span class="preview-count">Showing 100 of {preview.preview.length}</span>
                {/if}
              </div>
            {:else if !isLoadingPreview}
              <div class="preview-empty">
                {preview?.unreadable ? "Nothing to preview" : "Select columns to see preview"}
              </div>
            {/if}
          </div>
        {/if}
      </div>

    {:else if currentStep === "done"}
      <!-- Step 4: Done -->
      <div class="import-done">
        <div class="done-header">
          <div class="done-icon"><Icon name="check" size={24} /></div>
          <div class="done-text">
            <p class="done-message">Imported {result?.imported} {result?.imported === 1 ? "transaction" : "transactions"}</p>
            {#if duplicates > 0}
              <p class="done-skipped">{duplicates} {duplicates === 1 ? "duplicate" : "duplicates"} skipped</p>
            {/if}
            {#if result && result.unreadable > 0}
              {@render unreadableRows(`${rows(result.unreadable)} couldn't be read.`, result.first_unreadable)}
            {/if}
            {#if result && result.balance_snapshots_created > 0}
              {@const totalSnapshots = result.balance_snapshots_created}
              <p class="done-snapshots">{totalSnapshots} balance snapshot{totalSnapshots > 1 ? 's' : ''} created</p>
            {/if}
            {#if result && result.balances_replaced > 0}
              <p class="done-skipped">
                {result.balances_replaced === 1
                  ? "1 balance that didn't agree with the file was replaced"
                  : `${result.balances_replaced} balances that didn't agree with the file were replaced`}
              </p>
            {/if}
          </div>
        </div>

        <div class="done-details">
          <div class="done-detail">
            <span class="done-label">File</span>
            <span class="done-value">{fileName}</span>
          </div>
          <div class="done-detail">
            <span class="done-label">Account</span>
            <span class="done-value">{selectedAccount?.name}</span>
          </div>
          {#if importedDateRange}
            <div class="done-detail">
              <span class="done-label">Date Range</span>
              <span class="done-value">{importedDateRange}</span>
            </div>
          {/if}
        </div>

        <button class="undo-btn" onclick={handleUndoImport} disabled={isUndoing}>
          <Icon name="refresh" size={14} />
          {isUndoing ? "Undoing..." : "Undo Import"}
        </button>

        <div class="save-profile-section">
          <div class="save-profile-header">Save as profile for future imports?</div>
          <div class="save-profile-input">
            <input
              type="text"
              placeholder="Profile name (e.g., chase, amex)"
              bind:value={saveProfileName}
              onkeydown={(e) => e.key === "Enter" && handleSaveProfile()}
            />
            <button
              class="btn-save-profile"
              onclick={handleSaveProfile}
              disabled={!saveProfileName.trim() || isSavingProfile}
            >
              {isSavingProfile ? "Saving..." : "Save"}
            </button>
          </div>
          {#if saveProfileName.trim() && selectedAccount}
            <label class="account-mapping-checkbox">
              <input type="checkbox" bind:checked={saveAccountMapping} />
              Auto-use this profile for "{selectedAccount.name}"
            </label>
          {/if}
        </div>
      </div>
    {/if}
  </div>

  {#snippet actions()}
    {#if currentStep === "account"}
      <button class="btn secondary" onclick={handleClose}>Cancel</button>
      <!-- The form for a new account has its own. -->
      {#if !showCreateAccount}
        <button class="btn primary" onclick={goOn} disabled={!selectedAccountId}>
          Continue
        </button>
      {/if}
    {:else if currentStep === "file"}
      <button class="btn secondary" onclick={handleClose}>Cancel</button>
    {:else if currentStep === "mapping"}
      <button class="btn secondary" onclick={handleClose}>Cancel</button>
      {#if isImporting}
        <button class="btn primary" disabled>Importing...</button>
      {:else if preview && preview.preview.length > 0}
        <button class="btn primary" onclick={handleImportExecute}>Import</button>
      {/if}
    {:else if currentStep === "done"}
      <button class="btn primary" onclick={handleClose}>Done</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .import-body {
    padding: var(--spacing-lg);
    display: flex;
    flex-direction: column;
    gap: var(--spacing-md);
  }

  .import-demo-warning {
    display: flex;
    align-items: flex-start;
    gap: var(--spacing-md);
    padding: var(--spacing-md);
    background: color-mix(in srgb, var(--accent-warning) 15%, transparent);
    border: 1px solid color-mix(in srgb, var(--accent-warning) 40%, transparent);
    border-radius: 6px;
    color: var(--text-primary);
  }

  .warning-icon {
    color: var(--accent-warning);
    flex-shrink: 0;
    margin-top: 2px;
  }

  .warning-content strong {
    display: block;
    font-size: 13px;
    margin-bottom: 4px;
  }

  .warning-content p {
    margin: 0;
    font-size: 12px;
    color: var(--text-muted);
  }

  .import-error {
    padding: var(--spacing-md);
    background: color-mix(in srgb, var(--accent-danger) 15%, transparent);
    border: 1px solid color-mix(in srgb, var(--accent-danger) 40%, transparent);
    border-radius: 6px;
    font-size: 13px;
  }

  .import-error .error-message {
    color: var(--accent-danger, #ef4444);
    font-weight: 500;
  }

  .import-error .error-guidance {
    color: var(--text-secondary);
    font-size: 12px;
    margin-top: var(--spacing-xs);
  }

  .import-step {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-md);
  }

  .step-title {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .step-hint {
    margin: 0;
    font-size: 13px;
    color: var(--text-muted);
  }

  .preselected-file {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: var(--spacing-xs) 0 0 0;
    font-size: 12px;
    color: var(--text-muted);
  }

  .preselected-file strong {
    color: var(--text-secondary);
    font-weight: 500;
  }

  .loading {
    padding: var(--spacing-lg);
    text-align: center;
    color: var(--text-muted);
    font-size: 13px;
  }

  /* Account list */
  .account-list {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-xs);
    max-height: 250px;
    overflow-y: auto;
  }

  .account-option {
    display: flex;
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    gap: var(--spacing-sm);
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--bg-secondary);
    border: 1px solid var(--border-primary);
    border-radius: 6px;
    cursor: pointer;
    transition: all 0.15s;
    text-align: left;
  }

  .account-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .account-option:hover {
    border-color: var(--accent-primary);
  }

  .account-option.selected {
    border-color: var(--accent-primary);
    background: color-mix(in srgb, var(--accent-primary) 10%, transparent);
  }

  .account-option.create-new {
    justify-content: flex-start;
    gap: var(--spacing-sm);
    color: var(--accent-primary);
    border-style: dashed;
  }

  .account-name {
    font-size: 13px;
    font-weight: 500;
    color: var(--text-primary);
  }

  .account-institution {
    font-size: 11px;
    color: var(--text-muted);
  }

  .account-classification {
    font-size: 10px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.5px;
    padding: 3px 8px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--accent-success) 15%, transparent);
    color: var(--accent-success, #22c55e);
    flex-shrink: 0;
  }

  .account-classification.liability {
    background: color-mix(in srgb, var(--accent-danger) 15%, transparent);
    color: var(--accent-danger, #ef4444);
  }

  /* Create account form wrapper */
  .create-account-form {
    padding: var(--spacing-md);
    background: var(--bg-tertiary);
    border-radius: 8px;
  }

  /* Selected account bar */
  /* File selection */
  .file-select-btn {
    padding: var(--spacing-md) var(--spacing-lg);
    background: var(--bg-tertiary);
    border: 2px dashed var(--border-primary);
    border-radius: 8px;
    color: var(--text-primary);
    font-size: 14px;
    cursor: pointer;
    transition: border-color 0.15s, background 0.15s;
  }

  .file-select-btn:hover {
    border-color: var(--accent-primary);
  }

  .btn-link {
    background: none;
    border: none;
    color: var(--accent-primary);
    font-size: 12px;
    cursor: pointer;
    padding: 0;
  }

  .btn-link:hover {
    text-decoration: underline;
  }

  /* Context bar (account + file info) */
  .context-bar {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--bg-tertiary);
    border-radius: 6px;
    font-size: 12px;
  }

  .context-item {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
  }

  .context-item .btn-link {
    margin-left: auto;
  }

  .context-label {
    color: var(--text-muted);
    width: 55px;
    flex-shrink: 0;
  }

  .context-value {
    color: var(--text-primary);
    font-weight: 500;
  }

  .context-value.file-value {
    font-family: var(--font-mono);
    font-weight: 400;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
  }

  .context-classification {
    font-size: 10px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.5px;
    padding: 2px 6px;
    border-radius: 3px;
    background: color-mix(in srgb, var(--accent-success) 15%, transparent);
    color: var(--accent-success, #22c55e);
  }

  .context-classification.liability {
    background: color-mix(in srgb, var(--accent-danger) 15%, transparent);
    color: var(--accent-danger, #ef4444);
  }

  /* Preprocessing section (profile + skip rows) */
  .preprocessing-section {
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--bg-secondary);
    border: 1px solid var(--border-primary);
    border-radius: 6px;
  }

  .preprocessing-row {
    display: flex;
    align-items: center;
    gap: var(--spacing-lg);
  }

  .preprocessing-item {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
    font-size: 12px;
  }

  .preprocessing-item label {
    color: var(--text-muted);
    white-space: nowrap;
  }

  .profile-item {
    flex: 1;
  }

  .profile-item select {
    flex: 1;
    min-width: 120px;
    padding: 5px 8px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 12px;
    font-family: inherit;
    appearance: none;
    -webkit-appearance: none;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 12 12'%3E%3Cpath fill='%239ca3af' d='M2 4l4 4 4-4'/%3E%3C/svg%3E");
    background-repeat: no-repeat;
    background-position: right 6px center;
    padding-right: 24px;
    cursor: pointer;
  }

  .profile-item select option {
    background: var(--bg-secondary);
    color: var(--text-primary);
    font-family: inherit;
  }

  .skip-item input {
    width: 50px;
    padding: 5px 8px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 12px;
    text-align: center;
  }

  .skip-item input:focus,
  .profile-item select:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  /* Sections */
  .section {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-sm);
  }

  .section-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .section-title {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.5px;
  }

  /* Column mapping grid */
  .mapping-grid {
    display: grid;
    grid-template-columns: 90px 1fr;
    gap: var(--spacing-xs) var(--spacing-md);
    align-items: center;
  }

  .mapping-grid label {
    font-size: 12px;
    color: var(--text-secondary);
  }

  .mapping-grid select {
    padding: 7px 10px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 12px;
    font-family: inherit;
    appearance: none;
    -webkit-appearance: none;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 12 12'%3E%3Cpath fill='%239ca3af' d='M2 4l4 4 4-4'/%3E%3C/svg%3E");
    background-repeat: no-repeat;
    background-position: right 8px center;
    padding-right: 28px;
    cursor: pointer;
  }

  .mapping-grid select:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  .mapping-grid select option {
    background: var(--bg-secondary);
    color: var(--text-primary);
    font-family: inherit;
  }

  .optional {
    font-size: 10px;
    color: var(--text-muted);
    font-weight: normal;
  }

  /* Anchor Balance section */
  .anchor-balance-section {
    background: var(--bg-tertiary);
    border-radius: 6px;
    padding: var(--spacing-md);
  }

  .section-hint {
    font-size: 12px;
    color: var(--text-muted);
    margin: var(--spacing-xs) 0 var(--spacing-sm) 0;
  }

  .credit-card-hint {
    font-size: 11px;
    color: var(--text-muted);
    margin: var(--spacing-sm) 0 0 0;
    padding: var(--spacing-xs) var(--spacing-sm);
    background: color-mix(in srgb, var(--accent-warning) 10%, transparent);
    border-radius: 4px;
    border-left: 2px solid color-mix(in srgb, var(--accent-warning) 50%, transparent);
  }

  .balance-inputs {
    display: flex;
    gap: var(--spacing-md);
  }

  .balance-input-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
  }

  .balance-input-group label {
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
  }

  .input-with-prefix {
    display: flex;
    align-items: center;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    overflow: hidden;
  }

  .input-with-prefix:focus-within {
    border-color: var(--accent-primary);
  }

  .input-prefix {
    padding: 6px 10px;
    background: var(--bg-secondary);
    color: var(--text-muted);
    font-size: 12px;
    border-right: 1px solid var(--border-primary);
  }

  .input-with-prefix input {
    flex: 1;
    padding: 6px 10px;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-size: 12px;
    font-family: var(--font-mono);
    min-width: 0;
  }

  .input-with-prefix input:focus {
    outline: none;
  }

  .balance-input-group input[type="date"] {
    padding: 6px 10px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 12px;
  }

  .balance-input-group input[type="date"]:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  .amount-with-toggle {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
  }

  .amount-with-toggle select {
    flex: 1;
  }

  .toggle-link {
    background: none;
    border: none;
    color: var(--text-muted);
    font-size: 11px;
    cursor: pointer;
    padding: 0;
    white-space: nowrap;
  }

  .toggle-link:hover {
    color: var(--accent-primary);
    text-decoration: underline;
  }

  .split-amount-row {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
  }

  .split-amount-row select {
    flex: 1;
  }

  /* Format options */
  .format-options {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-sm);
  }

  .format-row {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
  }

  .format-row label {
    font-size: 12px;
    color: var(--text-secondary);
  }

  .format-row select {
    padding: 5px 8px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 12px;
    font-family: inherit;
    appearance: none;
    -webkit-appearance: none;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 12 12'%3E%3Cpath fill='%239ca3af' d='M2 4l4 4 4-4'/%3E%3C/svg%3E");
    background-repeat: no-repeat;
    background-position: right 6px center;
    padding-right: 24px;
    cursor: pointer;
  }

  .format-row select:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  .format-row select option {
    background: var(--bg-secondary);
    color: var(--text-primary);
    font-family: inherit;
  }

  .format-checkboxes {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .checkbox-label {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
    font-size: 12px;
    color: var(--text-primary);
    cursor: pointer;
  }

  .checkbox-label input {
    margin: 0;
  }

  .preview-tag {
    margin-left: var(--spacing-xs);
    padding: 1px 6px;
    font-size: 11px;
    background: var(--accent-primary);
    color: var(--bg-primary);
    border-radius: 3px;
  }

  .checkbox-hint {
    color: var(--text-muted);
  }

  /* Preview */
  .preview-section {
    padding-top: var(--spacing-sm);
    border-top: 1px solid var(--border-primary);
  }

  .preview-loading {
    font-size: 11px;
    color: var(--accent-primary);
    font-style: italic;
  }

  .preview-table {
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    overflow: hidden;
  }

  .preview-body {
    max-height: 250px;
    overflow-y: auto;
  }

  .preview-row {
    display: grid;
    grid-template-columns: 80px 1fr 90px;
    padding: 6px 10px;
    gap: var(--spacing-sm);
    font-size: 12px;
  }

  .preview-table.with-balance .preview-row {
    grid-template-columns: 80px 1fr 90px 90px;
  }

  .preview-row.header {
    background: var(--bg-tertiary);
    font-weight: 600;
    color: var(--text-muted);
  }

  .preview-row:not(.header) {
    border-top: 1px solid var(--border-primary);
  }

  .preview-date {
    color: var(--text-muted);
  }

  .preview-desc {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-primary);
  }

  .preview-amount {
    text-align: right;
    font-family: var(--font-mono);
    color: var(--accent-success, #22c55e);
  }

  .preview-amount.negative {
    color: var(--accent-danger, #ef4444);
  }

  .preview-balance {
    text-align: right;
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .preview-legend {
    display: flex;
    gap: var(--spacing-md);
    margin-top: var(--spacing-xs);
    font-size: 11px;
  }

  .preview-legend .negative {
    color: var(--accent-danger, #ef4444);
  }

  .preview-legend .positive {
    color: var(--accent-success, #22c55e);
  }

  .preview-legend .preview-count {
    margin-left: auto;
    color: var(--text-muted);
  }

  .balance-changes {
    margin-bottom: var(--spacing-md);
  }

  .balance-changes-hint {
    margin: 2px 0 var(--spacing-sm) 0;
    font-size: 12px;
    color: var(--text-muted);
  }

  .balance-changes-table {
    max-height: 170px;
    overflow-y: auto;
    border: 1px solid var(--border-primary);
    border-radius: 4px;
  }

  .balance-changes-table table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }

  .balance-changes-table th {
    position: sticky;
    top: 0;
    background: var(--bg-tertiary);
    text-align: left;
    padding: var(--spacing-sm) var(--spacing-md);
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .balance-changes-table td {
    padding: var(--spacing-xs) var(--spacing-md);
    border-top: 1px solid var(--border-primary);
    background: color-mix(in srgb, var(--accent-warning) 8%, transparent);
  }

  .balance-changes-table.keep td {
    background: none;
  }

  .balance-changes-table.keep td.existing {
    color: var(--text-primary);
    font-weight: 500;
  }

  .balance-changes-table.keep td.amount:not(.existing) {
    color: var(--text-muted);
    font-weight: 400;
  }

  .balance-changes-table.keep .badge {
    background: var(--bg-tertiary);
    color: var(--text-muted);
  }

  .balance-changes-table .date {
    font-family: var(--font-mono);
    color: var(--text-secondary);
  }

  .balance-changes-table .amount {
    text-align: right;
  }

  .balance-changes-table td.amount {
    font-family: var(--font-mono);
    font-weight: 500;
  }

  .balance-changes-table td.existing {
    color: var(--text-muted);
    font-weight: 400;
  }

  .balance-changes-table .source {
    font-family: var(--font-sans);
    font-size: 11px;
  }

  .balance-changes-table .status {
    text-align: right;
  }

  .balance-changes-table .badge {
    padding: 2px 6px;
    border-radius: 3px;
    font-size: 10px;
    font-weight: 600;
    text-transform: uppercase;
    background: color-mix(in srgb, var(--accent-warning) 15%, transparent);
    color: color-mix(in srgb, var(--accent-warning) 60%, var(--text-primary));
  }

  .preview-empty {
    padding: var(--spacing-md);
    text-align: center;
    color: var(--text-muted);
    font-size: 12px;
    font-style: italic;
    background: var(--bg-secondary);
    border-radius: 4px;
  }

  /* Done state */
  .import-done {
    padding: var(--spacing-md);
  }

  .done-header {
    display: flex;
    align-items: center;
    gap: var(--spacing-md);
    margin-bottom: var(--spacing-lg);
  }

  .done-icon {
    width: 40px;
    height: 40px;
    background: var(--accent-success, #22c55e);
    color: var(--on-success, white);
    border-radius: 50%;
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .done-text {
    flex: 1;
  }

  .done-message {
    font-size: 16px;
    font-weight: 600;
    color: var(--text-primary);
    margin: 0;
  }

  .done-skipped {
    font-size: 13px;
    color: var(--text-muted);
    margin: 2px 0 0 0;
  }

  .unreadable {
    font-size: 13px;
    /* The warning color alone is too faint on a light background. */
    color: color-mix(in srgb, var(--accent-warning, #f59e0b) 60%, var(--text-primary));
    margin: 2px 0 0 0;
  }

  .preview-section .unreadable {
    margin-bottom: var(--spacing-sm);
  }

  .done-snapshots {
    font-size: 13px;
    color: var(--accent-primary);
    margin: 2px 0 0 0;
  }

  .done-details {
    background: var(--bg-secondary);
    border-radius: 6px;
    padding: var(--spacing-sm) var(--spacing-md);
    margin-bottom: var(--spacing-md);
  }

  .done-detail {
    display: flex;
    justify-content: space-between;
    padding: var(--spacing-xs) 0;
  }

  .done-detail:not(:last-child) {
    border-bottom: 1px solid var(--border-primary);
  }

  .done-label {
    font-size: 12px;
    color: var(--text-muted);
  }

  .done-value {
    font-size: 12px;
    color: var(--text-primary);
    font-weight: 500;
  }

  .undo-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    width: 100%;
    padding: var(--spacing-sm);
    background: transparent;
    border: 1px dashed var(--border-primary);
    border-radius: 6px;
    color: var(--text-muted);
    font-size: 12px;
    cursor: pointer;
    transition: all 0.15s ease;
  }

  .undo-btn:hover:not(:disabled) {
    border-color: var(--accent-danger);
    color: var(--accent-danger);
  }

  .undo-btn:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  /* Save profile section */
  .save-profile-section {
    margin-top: var(--spacing-md);
    padding: var(--spacing-md);
    background: var(--bg-tertiary);
    border-radius: 6px;
  }

  .save-profile-header {
    font-size: 12px;
    color: var(--text-muted);
    margin-bottom: var(--spacing-sm);
  }

  .save-profile-input {
    display: flex;
    gap: var(--spacing-sm);
  }

  .save-profile-input input {
    flex: 1;
    padding: 8px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border-primary);
    border-radius: 4px;
    color: var(--text-primary);
    font-size: 13px;
  }

  .save-profile-input input:focus {
    outline: none;
    border-color: var(--accent-primary);
  }

  .btn-save-profile {
    padding: 8px 16px;
    background: var(--accent-primary);
    border: none;
    border-radius: 4px;
    color: var(--on-accent, white);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    transition: opacity 0.15s;
  }

  .btn-save-profile:hover:not(:disabled) {
    opacity: 0.9;
  }

  .btn-save-profile:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .account-mapping-checkbox {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
    margin-top: var(--spacing-sm);
    font-size: 12px;
    color: var(--text-secondary);
    cursor: pointer;
  }

  .account-mapping-checkbox input {
    margin: 0;
  }
</style>
