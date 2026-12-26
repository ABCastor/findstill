(() => {
  const choices = ['system', 'light', 'dark'];
  const storageKey = 'findstill-theme';
  const param = new URLSearchParams(window.location.search).get('theme');
  let choice = 'system';
  if (param && choices.includes(param)) {
    choice = param;
  } else {
    try { choice = localStorage.getItem(storageKey) || choice; } catch {}
  }
  if (!choices.includes(choice)) choice = 'system';

  const root = document.documentElement;
  const media = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;

  function resolvedTheme(c) {
    if (c === 'light' || c === 'dark') return c;
    return media && media.matches ? 'dark' : 'light';
  }

  function apply() {
    root.dataset.themeChoice = choice;
    root.dataset.theme = resolvedTheme(choice);
  }

  apply();
  if (media && typeof media.addEventListener === 'function') {
    media.addEventListener('change', () => {
      if (choice === 'system') apply();
    });
  }

  document.addEventListener('DOMContentLoaded', () => {
    const buttons = document.querySelectorAll('[data-theme-toggle]');
    if (!buttons.length) return;
    function render() {
      apply();
      const next = choices[(choices.indexOf(choice) + 1) % choices.length];
      const label = `Theme: ${choice}. Switch to ${next}`;
      buttons.forEach((button) => {
        button.setAttribute('aria-label', label);
        button.title = label;
      });
    }
    buttons.forEach((button) => {
      button.addEventListener('click', () => {
        choice = choices[(choices.indexOf(choice) + 1) % choices.length];
        try { localStorage.setItem(storageKey, choice); } catch {}
        render();
      });
    });
    render();
  });
})();
