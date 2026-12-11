/** Pure helpers, kept separate from DOM code so they are easy to test. */

export function appName(): string {
  return 'Serious Tavern';
}

export function renderApp(root: HTMLElement): void {
  const heading = document.createElement('h1');
  heading.textContent = appName();
  const note = document.createElement('p');
  note.textContent = 'Harness scaffold — replace with the game UI.';
  root.replaceChildren(heading, note);
}
