import { SAMPLES } from './samples.js';
import { VIEWS, prepare } from './views.js';

const $ = (id) => document.getElementById(id);
const LIMIT = 65536;
const LEVELS = { gzip: [0, 12, 6], zstd: [1, 19, 9], lz4: [1, 9, 3], bzip2: [1, 9, 9], xz: [0, 9, 6], cm: [1, 1, 1], deflate: [0, 12, 6] };
const LABELS = { gzip: 'gzip', deflate: 'DEFLATE', zstd: 'Zstandard', lz4: 'LZ4', bzip2: 'bzip2', xz: 'XZ', cm: 'Context mixing' };

const worker = new Worker(new URL('worker.js', import.meta.url), { type: 'module' });
const waiting = new Map();
let calls = 0;
worker.onmessage = ({ data }) => {
  const w = waiting.get(data.id);
  waiting.delete(data.id);
  if ('error' in data) w.reject(new Error(data.error));
  else w.resolve(data.value);
};
const call = (method, ...args) =>
  new Promise((resolve, reject) => {
    waiting.set(++calls, { resolve, reject });
    worker.postMessage({ id: calls, method, args });
  });

const app = {
  format: 'gzip',
  bytes: new Uint8Array(),
  /** Set when a compressed file was opened instead of plain data. */
  packed: null,
  /** Bytes of an opened file that is not text, which the textarea cannot hold. */
  raw: null,
  data: null,
  view: 'Parse',
  ui: { page: 0, selected: -1, step: 0, table: 0 },
  compare: null,
  call,
  choose(format) {
    const r = document.querySelector(`input[name=format][value=${format}]`);
    r.checked = true;
    setFormat(format);
  },
};

function notice(text) {
  $('notice').textContent = text;
}

function setFormat(f) {
  app.format = f;
  app.packed = null;
  const [lo, hi, def] = LEVELS[f];
  Object.assign($('level'), { min: lo, max: hi, value: def, disabled: lo === hi });
  refresh();
}

let sequence = 0;
async function refresh() {
  const mine = ++sequence;
  $('level-out').textContent = $('level').value;
  try {
    let result;
    if (app.packed) {
      result = await call('analyzePacked', app.packed);
      app.bytes = result.bytes;
    } else {
      app.bytes = app.raw ?? new TextEncoder().encode($('source').value);
      if (app.bytes.length > LIMIT) {
        app.bytes = app.bytes.slice(0, LIMIT);
        notice(`Only the first ${LIMIT.toLocaleString('en-US')} bytes are used.`);
      }
      result = await call('analyze', app.bytes, app.format, Number($('level').value));
    }
    if (mine !== sequence) return;
    app.data = prepare(result.anatomy, app.packed ? result.bytes : app.bytes);
    app.ui = { page: 0, selected: -1, step: 0, table: 0 };
    app.compare = null;
    if (result.anatomy.error) notice(`The stream is damaged: ${result.anatomy.error}.`);
    totals();
    render();
    document.body.dataset.ready = String(mine);
  } catch (e) {
    if (mine === sequence) notice(`Could not read that: ${e.message}.`);
  }
}

function totals() {
  const { anatomy: a } = app.data;
  const s = a.summary;
  $('net').textContent = a.packed.toLocaleString('en-US');
  const cells = [
    ['Before', a.size.toLocaleString('en-US')],
    ['After', a.packed.toLocaleString('en-US')],
    ['Bits per byte', a.size ? ((a.packed * 8) / a.size).toFixed(2) : 'n/a'],
    ['Literals', s.literals.toLocaleString('en-US')],
    ['Matches', s.matches.toLocaleString('en-US')],
  ];
  if (app.packed) cells.unshift(['Format', LABELS[a.format] ?? a.format]);
  $('totals').replaceChildren(
    ...cells.map(([k, v]) => {
      const d = document.createElement('div');
      d.append(Object.assign(document.createElement('dt'), { textContent: k }), Object.assign(document.createElement('dd'), { textContent: v }));
      return d;
    }),
  );
}

function render() {
  for (const t of $('tabs').children) {
    const on = t.dataset.view === app.view;
    t.setAttribute('aria-selected', on);
    t.tabIndex = on ? 0 : -1;
  }
  $('panel').setAttribute('aria-labelledby', `tab-${app.view}`);
  if (app.data) VIEWS[app.view]($('panel'), app, render);
}

async function open(file) {
  if (!file) return;
  const bytes = new Uint8Array(await file.arrayBuffer());
  notice('');
  app.raw = app.packed = null;
  const sig = [...bytes.slice(0, 6)].map((b) => b.toString(16).padStart(2, '0')).join('');
  if (/^(1f8b|425a68|fd377a585a00|28b52ffd|04224d18|5750434d01|5.2a4d18)/.test(sig)) {
    app.packed = bytes.slice(0, LIMIT * 4);
    notice(`Showing the stream inside ${file.name}.`);
  } else {
    try {
      $('source').value = new TextDecoder('utf-8', { fatal: true }).decode(bytes.slice(0, LIMIT));
    } catch {
      app.raw = bytes;
      notice(`${file.name} is not text; unprintable bytes appear as dots.`);
    }
  }
  refresh();
}

// ---- wiring ----

for (const f of ['gzip', 'zstd', 'lz4', 'bzip2', 'xz', 'cm']) {
  const l = document.createElement('label');
  const i = Object.assign(document.createElement('input'), { type: 'radio', name: 'format', value: f, checked: f === 'gzip' });
  i.addEventListener('change', () => setFormat(f));
  l.append(i, Object.assign(document.createElement('span'), { textContent: LABELS[f] }));
  $('formats').append(l);
}
for (const name of Object.keys(SAMPLES)) $('sample').append(new Option(name));
for (const name of Object.keys(VIEWS)) {
  const b = Object.assign(document.createElement('button'), { type: 'button', textContent: name, id: `tab-${name}` });
  b.setAttribute('role', 'tab');
  b.setAttribute('aria-controls', 'panel');
  b.dataset.view = name;
  b.addEventListener('click', () => {
    app.view = name;
    render();
  });
  $('tabs').append(b);
}
$('tabs').addEventListener('keydown', (e) => {
  const all = [...$('tabs').children];
  const at = all.findIndex((t) => t.dataset.view === app.view);
  const to = { ArrowRight: at + 1, ArrowLeft: at - 1, Home: 0, End: all.length - 1 }[e.key];
  if (to === undefined) return;
  e.preventDefault();
  const next = all[(to + all.length) % all.length];
  next.click();
  next.focus();
});
let timer;
const edited = () => {
  app.raw = app.packed = null;
  notice('');
  clearTimeout(timer);
  timer = setTimeout(refresh, 200);
};
$('source').addEventListener('input', edited);
$('sample').addEventListener('change', () => {
  $('source').value = SAMPLES[$('sample').value];
  edited();
});
$('level').addEventListener('input', () => {
  $('level-out').textContent = $('level').value;
  app.packed = null;
  clearTimeout(timer);
  timer = setTimeout(refresh, 120);
});
$('file').addEventListener('change', (e) => open(e.target.files[0]));
const drop = $('source');
for (const type of ['dragenter', 'dragover']) {
  document.addEventListener(type, (e) => {
    e.preventDefault();
    drop.classList.add('over');
  });
}
document.addEventListener('dragleave', () => drop.classList.remove('over'));
document.addEventListener('drop', (e) => {
  e.preventDefault();
  drop.classList.remove('over');
  open(e.dataTransfer.files[0]);
});
$('download').addEventListener('click', async () => {
  const bytes = app.packed ?? (await call('pack', app.bytes, app.format, Number($('level').value)));
  const ext = { gzip: 'gz', zstd: 'zst', lz4: 'lz4', bzip2: 'bz2', xz: 'xz', cm: 'wpcm' }[app.data?.anatomy.format ?? app.format];
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([bytes]));
  a.download = `stream.${ext}`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
});

$('source').value = SAMPLES['A verse'];
setFormat('gzip');
