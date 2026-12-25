/**
 * Ask a yes-or-no question before something that can't be undone.
 *
 * Always use this and not `confirm()`: the dialog plugin replaces that with a
 * version that returns a promise, which counts as a yes before anyone answers.
 */

export interface Question {
  title: string;
  message: string;
  /** What the button that goes ahead says, such as "Delete". */
  action: string;
}

class Confirmation {
  question = $state<Question | null>(null);
  private resolve: ((yes: boolean) => void) | null = null;

  ask(question: Question): Promise<boolean> {
    this.answer(false); // An earlier question that was never answered
    this.question = question;
    return new Promise((resolve) => (this.resolve = resolve));
  }

  answer(yes: boolean): void {
    this.question = null;
    this.resolve?.(yes);
    this.resolve = null;
  }
}

export const confirmation = new Confirmation();

export function askFirst(question: Question): Promise<boolean> {
  return confirmation.ask(question);
}
