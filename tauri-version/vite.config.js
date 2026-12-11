import { defineConfig } from 'vite';

export default defineConfig({
  // Keeps the Rust compiler output visible when Tauri runs Vite.
  clearScreen: false,
  server: {
    // Tauri loads this exact address (devUrl in src-tauri/tauri.conf.json).
    port: 5173,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**'] },
  },
});
