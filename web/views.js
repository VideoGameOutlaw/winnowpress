// The six views. Each receives the panel element, the app state, and a
// function that redraws after the state changed.

const PAGE = 3000;
const LIT = 0;
const MATCH = 1;

const el = (tag, props = {}, ...kids) => {
  const { data, attrs, ...rest } = props;
  const e = Object.assign(document.createElement(tag), rest);
  for (const [k, v] of Object.entries(data ?? {})) e.dataset[k] = v;
  for (const [k, v] of Object.entries(attrs ?? {})) e.setAttribute(k, v);
  e.append(...kids);
  return e;
};
const svgEl = (tag, attrs, text) => {
  const e = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (text !== undefined) e.textContent = text;
  return e;
};
const num = (n) => n.toLocaleString('en-US');
const bits = (n) => `${n.toFixed(n % 1 ? 2 : 0)} ${n === 1 ? 'bit' : 'bits'}`;

/** A byte as shown in the cloth; a newline keeps its line break. */
const glyph = (b) => (b === 10 ? '↵\n' : b >= 32 && b < 127 ? String.fromCharCode(b) : '·');
/** A byte as named in prose. */
const name = (b) =>
  b === 32 ? 'space' : b === 10 ? 'newline' : b > 32 && b < 127 ? `“${String.fromCharCode(b)}”` : `byte ${b}`;

/** Adds positions and running costs to the operations of an anatomy. */
export function prepare(anatomy, bytes) {
  let at = 0;
  let spent = 0;
  const ops = anatomy.ops.map((o) => {
    const len = o[0] === LIT ? 1 : o[1];
    const cost = o[o.length - 1];
    const op = { kind: o[0], at, len, cost, spent, dist: o[0] === MATCH ? o[2] : 0, rep: o[0] === MATCH && o[3] === 1 };
    at += len;
    spent += cost;
    return op;
  });
  return { anatomy, bytes, ops, total: at, spent };
}

function findOp(ops, at) {
  let lo = 0;
  let hi = ops.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (ops[mid].at <= at) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

const show = (bytes, a, b) => {
  let s = '';
  for (let i = a; i < b; i++) s += glyph(bytes[i]);
  return s;
};

function describe(op, bytes) {
  if (op.kind === LIT) return `Literal ${name(bytes[op.at])} at byte ${num(op.at)}. It costs ${bits(op.cost)}.`;
  if (op.kind === MATCH) {
    const each = (op.cost / op.len).toFixed(2);
    const rep = op.rep ? ' The distance repeats an earlier one, so it is cheap.' : '';
    return `Match: copy ${num(op.len)} ${op.len === 1 ? 'byte' : 'bytes'} from ${num(op.dist)} back. It costs ${bits(op.cost)}, or ${each} per byte.${rep}`;
  }
  return `A run or stored stretch of ${num(op.len)} bytes. It costs ${bits(op.cost)}.`;
}

function pager(app, redraw) {
  const { total } = app.data;
  const pages = Math.max(1, Math.ceil(total / PAGE));
  const p = app.ui.page;
  const go = (n) => () => {
    app.ui.page = n;
    app.ui.selected = -1;
    redraw();
  };
  const bar = el('div', { className: 'controls' });
  if (pages > 1) {
    bar.append(
      el('button', { type: 'button', textContent: 'Earlier bytes', disabled: p === 0, onclick: go(p - 1) }),
      el('span', { textContent: `Bytes ${num(p * PAGE)} to ${num(Math.min(total, (p + 1) * PAGE) - 1)} of ${num(total)}` }),
      el('button', { type: 'button', textContent: 'Later bytes', disabled: p + 1 >= pages, onclick: go(p + 1) }),
    );
  }
  return [bar, p * PAGE, Math.min(total, (p + 1) * PAGE)];
}

function empty(panel, app) {
  if (app.data.total > 0) return false;
  panel.replaceChildren(el('p', { textContent: 'There is nothing to show yet. Type something above, or pick a sample.' }));
  return true;
}

const swatch = (color, text) => el('li', {}, el('i', { attrs: { style: `background:${color}` } }), text);

function parseView(panel, app, redraw) {
  if (empty(panel, app)) return;
  const { ops, bytes } = app.data;
  const [bar, a, b] = pager(app, redraw);
  const detail = el('p', { className: 'detail', attrs: { role: 'status' } });
  const cloth = el('div', {
    className: 'cloth',
    id: 'cloth',
    tabIndex: 0,
    attrs: { role: 'group', 'aria-label': 'Parse of the text. Use the left and right arrow keys to move between steps.' },
  });
  const spans = new Map();
  let alt = false;
  for (let i = findOp(ops, a); i < ops.length && ops[i].at < b; i++) {
    const o = ops[i];
    const cls = o.kind === LIT ? 'lit' : o.kind === MATCH ? `mat${o.rep ? ' rep' : (alt = !alt) ? ' alt' : ''}` : 'run';
    const s = el('span', { className: cls, data: { i }, textContent: show(bytes, Math.max(a, o.at), Math.min(b, o.at + o.len)) });
    spans.set(i, s);
    cloth.append(s);
  }
  const keys = [...spans.keys()];
  const select = (i) => {
    cloth.querySelectorAll('.sel, .src').forEach((s) => s.classList.remove('sel', 'src'));
    app.ui.selected = i;
    const o = ops[i];
    if (!o) {
      detail.textContent = 'Choose any part of the text, or use the arrow keys, to see what the compressor did there.';
      return;
    }
    detail.textContent = describe(o, bytes);
    spans.get(i)?.classList.add('sel');
    spans.get(i)?.scrollIntoView({ block: 'nearest' });
    if (o.kind === MATCH) {
      const from = o.at - o.dist;
      for (let k = findOp(ops, from); k < i && ops[k].at < from + o.len; k++) spans.get(k)?.classList.add('src');
    }
  };
  cloth.addEventListener('click', (e) => {
    const i = e.target.dataset?.i;
    if (i !== undefined) select(Number(i));
  });
  cloth.addEventListener('keydown', (e) => {
    const d = { ArrowRight: 1, ArrowLeft: -1, ArrowDown: 10, ArrowUp: -10 }[e.key];
    if (!d) return;
    e.preventDefault();
    const at = keys.indexOf(app.ui.selected);
    select(keys[Math.max(0, Math.min(keys.length - 1, at < 0 ? 0 : at + d))]);
  });
  panel.replaceChildren(
    bar,
    el(
      'ul',
      { className: 'legend' },
      swatch('#b3261a', 'Literal'),
      swatch('#c9d6f5', 'Match'),
      swatch('#f9e3a0', 'Match at a repeated distance'),
      swatch('#f2c230', 'Source of the chosen match'),
    ),
    detail,
    cloth,
  );
  if (!ops.some((o) => o.kind === MATCH)) {
    detail.before(
      el('p', {
        textContent:
          app.data.anatomy.format === 'bzip2' || app.data.anatomy.format === 'cm'
            ? 'This format does not use matches. Every byte is coded on its own, and the Heat view shows how cheap each became.'
            : 'The encoder found no matches worth taking.',
      }),
    );
  }
  select(app.ui.selected);
}

// Cotton, straw, gold, red, deep blue: lightness falls all the way.
const HEAT = [
  [0, '#ffffff'],
  [0.5, '#fdf1c4'],
  [1.5, '#f6d05e'],
  [3, '#e8923a'],
  [4.5, '#cc4b2c'],
  [6, '#8d2350'],
  [8, '#33206b'],
  [12, '#0d0f33'],
];
const heat = (c) => HEAT.findLast(([t]) => c >= t)[1];
const onHeat = (c) => (c >= 4.5 ? '#fff' : '#17203f');

function heatView(panel, app, redraw) {
  if (empty(panel, app)) return;
  const { ops, bytes } = app.data;
  const [bar, a, b] = pager(app, redraw);
  const cloth = el('div', { className: 'cloth', tabIndex: 0, attrs: { role: 'group', 'aria-label': 'Cost of each byte' } });
  for (let i = findOp(ops, a); i < ops.length && ops[i].at < b; i++) {
    const o = ops[i];
    const c = o.cost / o.len;
    cloth.append(
      el('span', {
        textContent: show(bytes, Math.max(a, o.at), Math.min(b, o.at + o.len)),
        title: `${c.toFixed(2)} bits per byte`,
        attrs: { style: `background:${heat(c)};color:${onHeat(c)}` },
      }),
    );
  }
  const sorted = [...ops].sort((x, y) => y.cost / y.len - x.cost / x.len).slice(0, 5);
  panel.replaceChildren(
    bar,
    el('ul', { className: 'legend' }, ...HEAT.map(([t, c], i) => swatch(c, i + 1 < HEAT.length ? `${t} to ${HEAT[i + 1][0]}` : `${t} or more`))),
    el('p', { textContent: `Color is bits per byte. The operations cost ${bits(app.data.spent)} in all; the rest of the stream is headers and tables.` }),
    cloth,
    el('h3', { textContent: 'Most expensive' }),
    el('ul', {}, ...sorted.map((o) => el('li', { textContent: describe(o, bytes) }))),
  );
}

const DEFLATE_LEN = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];

function symbolName(table, s, format) {
  const lits = ['literal Huffman', 'literals and lengths'].includes(table.name);
  if (table.name === 'literals and lengths' && s >= 256) return s === 256 ? 'end' : `len ${DEFLATE_LEN[s - 257]}+`;
  if (lits && format) return s === 32 ? 'space' : s === 10 ? 'newline' : s > 32 && s < 127 ? String.fromCharCode(s) : `0x${s.toString(16)}`;
  if (table.name === 'bzip2 symbols') return s === 0 ? 'run A' : s === 1 ? 'run B' : `rank ${s - 1}`;
  return `code ${s}`;
}

/** Code space as an icicle: width is probability, depth is code length. */
function huffmanPicture(t, format) {
  const W = 960;
  const ROW = 26;
  const H = ROW * (t.log + 1);
  const svg = svgEl('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `Code space of ${t.name}: ${t.rows.length} symbols` });
  const sorted = [...t.rows].sort((x, y) => x[1] - y[1] || x[0] - y[0]);
  let at = 0;
  const codes = [];
  for (const [s, len] of sorted) {
    const w = W / 2 ** len;
    const code = Math.round((at / W) * 2 ** len);
    codes.push([symbolName(t, s, format), code.toString(2).padStart(len, '0')]);
    const y = len * ROW;
    svg.append(svgEl('rect', { x: at, y: 0, width: Math.max(0.5, w - 1), height: y, fill: len % 2 ? '#c9d6f5' : '#dfe7fa' }));
    svg.append(svgEl('rect', { x: at, y, width: Math.max(0.5, w - 1), height: ROW - 4, fill: '#1f3a8a' }));
    const label = symbolName(t, s, format);
    if (w > label.length * 9 + 4) svg.append(svgEl('text', { x: at + w / 2, y: y + 16, 'font-size': 14, fill: '#fff', 'text-anchor': 'middle' }, label));
    at += w;
  }
  return [svg, codes];
}

function fsePicture(t) {
  const W = 960;
  const svg = svgEl('svg', { viewBox: `0 0 ${W} 90`, role: 'img', 'aria-label': `State table of ${t.name}: ${t.rows.length} codes` });
  const total = t.rows.reduce((n, [, c]) => n + Math.abs(c), 0);
  let at = 0;
  t.rows.forEach(([s, c], i) => {
    const w = (W * Math.abs(c)) / total;
    svg.append(svgEl('rect', { x: at, y: 0, width: Math.max(0.5, w - 1), height: 90, fill: c < 0 ? '#b3261a' : i % 2 ? '#1f3a8a' : '#3f5cb0' }));
    if (w > 24) svg.append(svgEl('text', { x: at + w / 2, y: 51, 'font-size': 15, fill: '#fff', 'text-anchor': 'middle' }, s));
    at += w;
  });
  const codes = t.rows.map(([s, c]) => [`code ${s}`, c < 0 ? 'below 1' : `${c} of ${total}`]);
  return [svg, codes];
}

function tablesView(panel, app) {
  const { tables, format } = app.data.anatomy;
  if (!tables.length) {
    const why = {
      lz4: 'LZ4 has no entropy coding, so there are no tables.',
      xz: 'LZMA adapts thousands of bit probabilities as it goes and stores no tables.',
      cm: 'The context mixer learns its model while decoding and stores no tables.',
    };
    panel.replaceChildren(el('p', { textContent: why[format] ?? 'This stream uses only the tables built into the format.' }));
    return;
  }
  panel.replaceChildren(
    el('p', {
      textContent: 'In a Huffman table, width is the share of code space and depth is code length. In an FSE table, width is the number of states a code owns.',
    }),
    ...tables.slice(0, 24).flatMap((t) => {
      const [svg, codes] = t.type === 'huffman' ? huffmanPicture(t, format) : fsePicture(t);
      return [
        el('h3', { textContent: `${t.type === 'huffman' ? 'Huffman' : 'FSE'}: ${t.name}, ${t.rows.length} symbols` }),
        svg,
        el(
          'details',
          {},
          el('summary', { textContent: t.type === 'huffman' ? 'List the codes' : 'List the counts' }),
          el('ul', { className: 'codes' }, ...codes.map(([a, b]) => el('li', {}, el('span', { textContent: a }), el('span', { textContent: b })))),
        ),
      ];
    }),
  );
}

const SECTION_COLORS = ['#1f3a8a', '#b3261a', '#f2c230', '#5b7bd6', '#8a6a00', '#7d2a55'];

function blocksView(panel, app) {
  const { sections, packed } = app.data.anatomy;
  const kinds = [...new Set(sections.map((s) => s.kind))];
  const color = (k) => SECTION_COLORS[kinds.indexOf(k) % SECTION_COLORS.length];
  // Leaves only, so widths add up to the stream.
  const leaves = sections.filter((s, i) => !(sections[i + 1]?.depth > s.depth));
  const total = packed * 8 || 1;
  const rows = sections.map((s) =>
    el(
      'tr',
      {},
      el('td', {}, el('span', { attrs: { style: `display:inline-block;width:.8em;height:.8em;margin:0 .4em 0 ${s.depth}em;background:${color(s.kind)}` } }), s.kind),
      el('td', { className: 'n', textContent: num(s.bits[1] - s.bits[0]) }),
      el('td', { className: 'n', textContent: num(s.output[1] - s.output[0]) }),
      el('td', {}, el('ul', { className: 'kv' }, ...s.fields.map(([k, v]) => el('li', {}, el('b', { textContent: `${k}: ` }), v)))),
    ),
  );
  panel.replaceChildren(
    el('p', { textContent: `${num(sections.length)} sections. The strip shows where the bits of the stream go.` }),
    el(
      'div',
      { className: 'ruler', attrs: { role: 'img', 'aria-label': 'Share of the stream by section' } },
      ...leaves.slice(0, 120).map((s) =>
        el('span', { title: s.kind, attrs: { style: `flex:${Math.max(1, s.bits[1] - s.bits[0]) / total} 1 0;background:${color(s.kind)}` } }),
      ),
    ),
    el(
      'div',
      { className: 'scroll', tabIndex: 0, attrs: { role: 'region', 'aria-label': 'Sections' } },
      el(
        'table',
        {},
        el('thead', {}, el('tr', {}, el('th', { textContent: 'Section' }), el('th', { className: 'n', textContent: 'Bits' }), el('th', { className: 'n', textContent: 'Output' }), el('th', { textContent: 'Fields' }))),
        el('tbody', {}, ...rows.slice(0, 400)),
      ),
    ),
  );
}

function stepView(panel, app) {
  if (empty(panel, app)) return;
  const { ops, bytes } = app.data;
  const cloth = el('div', { className: 'cloth', attrs: { role: 'group', 'aria-label': 'Decoded so far' } });
  const detail = el('p', { className: 'detail', attrs: { role: 'status' } });
  const slider = el('input', { type: 'range', id: 'step', min: 0, max: ops.length, value: app.ui.step, attrs: { 'aria-label': 'Decoding step' } });
  const button = (text, f) => el('button', { type: 'button', textContent: text, onclick: () => go(f()) });
  const back = button('Back', () => app.ui.step - 1);
  const next = button('Next', () => app.ui.step + 1);
  const jump = button('Next match', () => {
    const i = ops.findIndex((o, k) => k >= app.ui.step && o.kind === MATCH);
    return i < 0 ? ops.length : i + 1;
  });
  const go = (n) => {
    const s = (app.ui.step = Math.max(0, Math.min(ops.length, n)));
    slider.value = s;
    back.disabled = s === 0;
    next.disabled = jump.disabled = s === ops.length;
    const o = ops[s - 1];
    if (!o) {
      detail.textContent = `Nothing is decoded yet. There are ${num(ops.length)} steps.`;
      cloth.replaceChildren(el('span', { className: 'todo', textContent: show(bytes, 0, Math.min(bytes.length, 400)) }));
      return;
    }
    const end = o.at + o.len;
    detail.textContent = `Step ${num(s)} of ${num(ops.length)}. ${describe(o, bytes)} ${num(Math.round(o.spent + o.cost))} bits read for ${num(end)} bytes so far.`;
    const start = Math.max(0, Math.min(o.at - 900, o.kind === MATCH && o.dist < 4000 ? o.at - o.dist - 40 : o.at));
    const part = (cls, a, b) => (b > a ? [el('span', { className: cls, textContent: show(bytes, a, b) })] : []);
    const from = o.kind === MATCH ? o.at - o.dist : o.at;
    const upto = Math.min(o.at, from + o.len);
    cloth.replaceChildren(
      ...(start > 0 ? [`${num(start)} bytes before this\n`] : []),
      ...part('', start, Math.max(start, from)),
      ...part('src', Math.max(start, from), upto),
      ...part('', Math.max(start, upto), o.at),
      ...part('sel', o.at, Math.min(end, o.at + 2000)),
      ...part('todo', end, Math.min(bytes.length, end + 300)),
    );
    cloth.querySelector('.sel')?.scrollIntoView({ block: 'nearest' });
  };
  slider.addEventListener('input', () => go(Number(slider.value)));
  panel.replaceChildren(el('div', { className: 'controls' }, back, next, jump), slider, detail, cloth);
  go(app.ui.step);
}

function compareView(panel, app, redraw) {
  if (!app.compare) {
    panel.replaceChildren(el('p', { textContent: 'Compressing with every format.' }));
    const bytes = app.bytes;
    app.call('compare', bytes).then((rows) => {
      if (app.bytes !== bytes) return;
      app.compare = rows;
      if (app.view === 'Compare') redraw();
    });
    return;
  }
  const worst = Math.max(app.bytes.length, ...app.compare.map((r) => r[2]), 1);
  const rows = [...app.compare].sort((a, b) => a[2] - b[2]).map(([f, level, size]) =>
    el(
      'tr',
      {},
      el('td', {}, el('button', { type: 'button', textContent: f, title: `Open the ${f} anatomy`, onclick: () => { app.view = 'Parse'; app.choose(f); } })),
      el('td', { className: 'n', textContent: level }),
      el('td', { className: 'n', textContent: num(size) }),
      el('td', { className: 'n', textContent: app.bytes.length ? `${((100 * size) / app.bytes.length).toFixed(1)}%` : 'n/a' }),
      el('td', { attrs: { style: 'width:40%' } }, el('div', { className: `bar ${f}`, attrs: { style: `width:${(100 * size) / worst}%` } })),
    ),
  );
  panel.replaceChildren(
    el('p', { textContent: `${num(app.bytes.length)} bytes in. Each format runs at its default and its highest level. Containers add a few bytes of their own, which matters on small inputs.` }),
    el(
      'div',
      { className: 'scroll', tabIndex: 0, attrs: { role: 'region', 'aria-label': 'Sizes by format' } },
      el(
        'table',
        {},
        el('thead', {}, el('tr', {}, ...['Format', 'Level', 'Bytes', 'Share', ''].map((t, i) => el('th', { textContent: t, className: i > 0 && i < 4 ? 'n' : '' })))),
        el('tbody', {}, ...rows),
      ),
    ),
  );
}

export const VIEWS = { Parse: parseView, Heat: heatView, Step: stepView, Tables: tablesView, Blocks: blocksView, Compare: compareView };
