// Page of the always-on-top meeting panel (src-tauri/src/calendar/prompt.rs).
// It lives outside the Next app, so it calls the IPC bridge that @tauri-apps/api wraps
// (checked against tauri 2.11.1, 2026-12-09).
(function () {
  const POLL_MS = 2000;
  const invoke = window.__TAURI_INTERNALS__.invoke;
  const card = document.getElementById('card');
  const title = document.getElementById('title');
  const when = document.getElementById('when');
  const later = document.getElementById('later');
  const start = document.getElementById('start');

  function render(prompt) {
    title.textContent = prompt.title;
    title.title = prompt.title;
    when.textContent = prompt.when;
    later.textContent = prompt.returns_at_start ? 'Remind at start' : 'Not now';
    card.classList.add('ready');
  }

  // The backend closes this window once there is nothing left to ask
  async function refresh() {
    try {
      const prompt = await invoke('calendar_prompt_current');
      if (prompt) render(prompt);
    } catch (e) {
      console.error('calendar_prompt_current failed', e);
    }
  }

  async function answer(startRecording) {
    later.disabled = start.disabled = true;
    try {
      await invoke('calendar_prompt_answer', { startRecording });
    } catch (e) {
      console.error('calendar_prompt_answer failed', e);
      later.disabled = start.disabled = false;
    }
  }

  later.addEventListener('click', () => answer(false));
  start.addEventListener('click', () => answer(true));
  refresh();
  setInterval(refresh, POLL_MS);
})();
