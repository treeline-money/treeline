/** The window for importing a file. There's one, whoever opens it. */

interface Request {
  /** A file that's already chosen, such as one that was dropped on the app */
  file?: string;
  /** The account it's from */
  account?: string;
}

class ImportWindow {
  request = $state<Request | null>(null);

  /** What an open window already knows stays. */
  open(request: Request = {}): void {
    this.request = { ...this.request, ...request };
  }

  close(): void {
    this.request = null;
  }
}

export const importWindow = new ImportWindow();
