// Builds the WebAssembly module and copies it next to the page.
// With an argument, also assembles a static site in that directory.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';

const here = import.meta.dirname;
const root = join(here, '..');
execFileSync('cargo', ['build', '--release', '-p', 'winnowpress-wasm', '--target', 'wasm32-unknown-unknown'], {
  cwd: root,
  stdio: 'inherit',
});
const target = process.env.CARGO_TARGET_DIR ?? join(root, 'target');
copyFileSync(join(target, 'wasm32-unknown-unknown/release/winnowpress_wasm.wasm'), join(here, 'winnowpress.wasm'));
if (process.argv[2]) {
  mkdirSync(process.argv[2], { recursive: true });
  for (const f of ['index.html', 'style.css', 'icon.svg', 'app.js', 'views.js', 'samples.js', 'wasm.js', 'worker.js', 'winnowpress.wasm']) {
    copyFileSync(join(here, f), join(process.argv[2], f));
  }
}
