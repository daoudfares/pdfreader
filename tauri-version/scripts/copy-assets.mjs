// Copies the files pdf.js fetches at runtime (character maps, standard fonts,
// image decoders, colour profiles) into public/, where Vite serves them.
import { cpSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const src = `${root}node_modules/pdfjs-dist/`;
const dest = `${root}public/pdfjs/`;

rmSync(dest, { recursive: true, force: true });
for (const dir of ['cmaps', 'standard_fonts', 'wasm', 'iccs']) {
  cpSync(src + dir, dest + dir, { recursive: true });
}
