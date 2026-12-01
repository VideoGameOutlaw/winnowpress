import { test, expect } from '@playwright/test';
import { gzipSync, gunzipSync } from 'node:zlib';
import { readFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';

const FORMATS = ['gzip', 'zstd', 'lz4', 'bzip2', 'xz', 'cm'];
const VIEWS = ['Parse', 'Heat', 'Step', 'Tables', 'Blocks', 'Compare'];

const tab = (page, name) => page.getByRole('tab', { name, exact: true }).click();

/** Runs an action and waits for the analysis it causes. */
async function settled(page, act) {
  const before = await page.evaluate(() => document.body.dataset.ready);
  await act();
  await page.waitForFunction((b) => document.body.dataset.ready !== b, before);
}
async function pick(page, f) {
  // Choosing the format already in use changes nothing, so there is nothing to wait for.
  if (await page.locator(`input[value=${f}]`).isChecked()) return;
  await settled(page, () => page.getByText({ gzip: 'gzip', zstd: 'Zstandard', lz4: 'LZ4', bzip2: 'bzip2', xz: 'XZ', cm: 'Context mixing' }[f], { exact: true }).first().click());
}

test.beforeEach(async ({ page }) => {
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(e.message));
  page.on('console', (m) => m.type() === 'error' && page.errors.push(m.text()));
  await page.goto('./');
  await page.waitForFunction(() => document.body.dataset.ready);
});
test.afterEach(async ({ page }) => expect(page.errors).toEqual([]));

test('the parse shown is the text that went in', async ({ page }) => {
  const source = await page.locator('#source').inputValue();
  for (const f of FORMATS) {
    await pick(page, f);
    const shown = await page.locator('#cloth').evaluate((e) => e.textContent);
    expect(shown.replaceAll('↵\n', '\n'), f).toBe(source);
  }
});

test('totals agree with an independent gzip', async ({ page }) => {
  const text = 'winnow the grain, winnow the chaff, '.repeat(50);
  await settled(page, () => page.locator('#source').fill(text));
  const size = Number((await page.locator('#net').textContent()).replaceAll(',', ''));
  expect(size).toBeLessThanOrEqual(gzipSync(text, { level: 6 }).length + 4);
  expect(size).toBeGreaterThan(20);
  const [file] = await Promise.all([page.waitForEvent('download'), page.locator('#download').click()]);
  const bytes = await readFile(await file.path());
  expect(bytes.length).toBe(size);
  expect(gunzipSync(bytes).toString()).toBe(text);
});

test('a match explains itself and lights up its source', async ({ page }) => {
  await settled(page, () => page.locator('#source').fill('abcdefgh-abcdefgh'));
  await page.locator('.mat').first().click();
  await expect(page.locator('.detail')).toContainText('Match: copy 8 bytes from 9 back.');
  expect(await page.locator('.src').allTextContents()).toEqual([...'abcdefgh']);
});

test('arrow keys walk the parse', async ({ page }) => {
  await settled(page, () => page.locator('#source').fill('abcdefgh-abcdefgh'));
  await page.locator('#cloth').focus();
  await page.keyboard.press('ArrowRight');
  await expect(page.locator('.detail')).toContainText('Literal “a” at byte 0');
  for (let i = 0; i < 9; i++) await page.keyboard.press('ArrowRight');
  await expect(page.locator('.detail')).toContainText('Match: copy 8 bytes');
});

test('stepping rebuilds the text', async ({ page }) => {
  await settled(page, () => page.locator('#source').fill('abcdefgh-abcdefgh'));
  await tab(page, 'Step');
  await page.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(page.locator('.detail')).toContainText('Step 1 of 10.');
  await page.getByRole('button', { name: 'Next match' }).click();
  await expect(page.locator('.detail')).toContainText('Step 10 of 10.');
  await expect(page.locator('.sel')).toHaveText('abcdefgh');
  await expect(page.locator('.src')).toHaveText('abcdefgh');
  await expect(page.locator('#panel .cloth')).toHaveText('abcdefgh-abcdefgh');
  await expect(page.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
});

test('tabs follow the keyboard pattern', async ({ page }) => {
  await page.getByRole('tab', { name: 'Parse' }).focus();
  for (const v of [...VIEWS.slice(1), 'Parse']) {
    await page.keyboard.press('ArrowRight');
    await expect(page.getByRole('tab', { name: v, exact: true })).toBeFocused();
    await expect(page.getByRole('tab', { name: v, exact: true })).toHaveAttribute('aria-selected', 'true');
  }
});

test('Huffman tables are complete codes', async ({ page }) => {
  await settled(page, () => page.locator('#sample').selectOption('Program code'));
  await tab(page, 'Tables');
  const lists = page.locator('.codes');
  expect(await lists.count()).toBeGreaterThanOrEqual(3);
  for (let i = 0; i < (await lists.count()); i++) {
    const codes = await lists.nth(i).locator('li span:last-child').allTextContents();
    const kraft = codes.reduce((s, c) => s + 2 ** -c.length, 0);
    expect(kraft).toBeCloseTo(1, 9);
    for (const a of codes) for (const b of codes) if (a !== b) expect(b.startsWith(a)).toBe(false);
  }
});

test('block bits add up to the stream', async ({ page }) => {
  for (const f of ['gzip', 'lz4', 'bzip2']) {
    await pick(page, f);
    await tab(page, 'Blocks');
    const rows = await page.locator('#panel tbody tr td:nth-child(2)').allTextContents();
    const sum = rows.reduce((n, t) => n + Number(t.replaceAll(',', '')), 0);
    const net = Number((await page.locator('#net').textContent()).replaceAll(',', ''));
    expect(net * 8 - sum, f).toBeGreaterThanOrEqual(0);
    expect(net * 8 - sum, f).toBeLessThan(8);
  }
});

test('comparison lists every format and opens one', async ({ page }) => {
  await settled(page, () => page.locator('#sample').selectOption('JSON rows'));
  await tab(page, 'Compare');
  await expect(page.locator('#panel tbody tr')).toHaveCount(10);
  const sizes = (await page.locator('#panel tbody td:nth-child(3)').allTextContents()).map((t) => Number(t.replaceAll(',', '')));
  expect(sizes).toEqual([...sizes].sort((a, b) => a - b));
  await settled(page, () => page.getByRole('button', { name: 'lz4' }).first().click());
  await expect(page.locator('input[value=lz4]')).toBeChecked();
});

test('opens compressed files made elsewhere', async ({ page }) => {
  const text = 'made by somebody else, made by somebody else\n'.repeat(30);
  const py = (code) => execFileSync('python3', ['-c', code], { input: text });
  const files = [
    ['a.gz', gzipSync(text)],
    ['a.bz2', py('import sys,bz2;sys.stdout.buffer.write(bz2.compress(sys.stdin.buffer.read()))')],
    ['a.xz', py('import sys,lzma;sys.stdout.buffer.write(lzma.compress(sys.stdin.buffer.read()))')],
  ];
  for (const [name, buffer] of files) {
    await settled(page, () => page.locator('#file').setInputFiles({ name, mimeType: 'application/octet-stream', buffer }));
    await expect(page.locator('#notice')).toContainText(`Showing the stream inside ${name}.`);
    await tab(page, 'Parse');
    const shown = await page.locator('#cloth').evaluate((e) => e.textContent);
    expect(shown.replaceAll('↵\n', '\n')).toBe(text);
  }
});

test('damaged and binary files are handled', async ({ page }) => {
  const bad = Buffer.from(gzipSync('some text worth keeping, some text worth keeping'));
  bad[bad.length - 6] ^= 1;
  await settled(page, () => page.locator('#file').setInputFiles({ name: 'bad.gz', mimeType: 'application/gzip', buffer: bad }));
  await expect(page.locator('#notice')).toContainText('damaged: checksum mismatch');
  await settled(page, () =>
    page.locator('#file').setInputFiles({ name: 'b.bin', mimeType: 'application/octet-stream', buffer: Buffer.from([255, 254, 0, 1, 255, 254, 0, 1]) }),
  );
  await expect(page.locator('#notice')).toContainText('is not text');
});

test('empty input is fine everywhere', async ({ page }) => {
  await settled(page, () => page.locator('#source').fill(''));
  for (const f of FORMATS) {
    await pick(page, f);
    for (const v of VIEWS) await tab(page, v);
  }
});

for (const width of [375, 1024, 1440]) {
  test(`no sideways overflow or broken words at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    for (const f of ['gzip', 'zstd', 'bzip2']) {
      await pick(page, f);
      for (const v of VIEWS) {
        await tab(page, v);
        if (v === 'Compare') await expect(page.locator('#panel tbody tr')).toHaveCount(10);
        const wide = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
        expect(wide, `${f} ${v}`).toBeLessThanOrEqual(0);
        // A word that spans two line boxes was broken in the middle.
        const broken = await page.evaluate(() => {
          const bad = [];
          const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
          for (let n = w.nextNode(); n; n = w.nextNode()) {
            if (n.parentElement.closest('.cloth, textarea, script, .skip')) continue;
            for (const m of n.data.matchAll(/[\p{L}\p{N}]+/gu)) {
              const r = document.createRange();
              r.setStart(n, m.index);
              r.setEnd(n, m.index + m[0].length);
              const tops = new Set([...r.getClientRects()].map((x) => Math.round(x.top)));
              if (tops.size > 1) bad.push(m[0]);
            }
          }
          return bad;
        });
        expect(broken, `${f} ${v}`).toEqual([]);
      }
    }
  });
}
