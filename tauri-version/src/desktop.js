// Loaded only inside the desktop app: everything that talks to the Rust side.
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { openUrl } from '@tauri-apps/plugin-opener';

export function initDesktop({ openPdf, viewerElement }) {
  // A PDF opened from the file explorer ("Open with", double click).
  const openPending = async () => {
    const name = await invoke('pending_file_name');
    if (name) {
      openPdf(name, () => invoke('take_pending_file'));
    }
  };
  listen('file-pending', openPending);
  openPending();

  // Web and mail links go to the system browser, not into the app window.
  viewerElement.addEventListener('click', (event) => {
    const link = event.target.closest('a[href]');
    if (link && link.origin !== location.origin && /^(https?|mailto):$/.test(link.protocol)) {
      event.preventDefault();
      openUrl(link.href);
    }
  });
}

export function setWindowTitle(title) {
  getCurrentWindow().setTitle(title);
}
