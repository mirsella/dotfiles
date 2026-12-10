// Layout check of a built report. Usage: bun --install=force check.mjs RUN_DIR
// At 2560, 1600 and 390 px wide: card overlaps (closed and with every fold open), sideways scroll,
// "Read more" state and page errors. Saves the top of the page and the first section per width
// to RUN_DIR/shots/ for a visual look.
import { chromium } from 'playwright-core';
import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';

const root = resolve(process.argv[2] ?? '.'), shots = `${root}/shots`;
mkdirSync(shots, { recursive: true });
const b = await chromium.launch({ executablePath: '/usr/bin/chromium' });
const errs = [];
const overlaps = p => p.evaluate(() => {
  const r = [];
  for (const f of document.querySelectorAll('.flow')) {
    const cs = [...f.querySelectorAll(':scope > .card')].filter(c => c.offsetParent).map(c => c.getBoundingClientRect());
    for (let i = 0; i < cs.length; i++) for (let j = i + 1; j < cs.length; j++) {
      const a = cs[i], c = cs[j];
      if (a.left < c.right - 1 && c.left < a.right - 1 && a.top < c.bottom - 1 && c.top < a.bottom - 1) r.push([i, j]);
    }
  }
  return r;
});
for (const [w, h] of [[2560, 1440], [1600, 1000], [390, 844]]) {
  const p = await b.newPage({ viewport: { width: w, height: h }, deviceScaleFactor: w < 500 ? 2 : 1 });
  p.on('pageerror', e => errs.push(`${w}: ${e}`));
  p.on('console', m => { if (m.type() === 'error') errs.push(`${w}: ${m.text()}`); });
  await p.goto(`file://${root}/out/index.html`);
  await p.waitForTimeout(1200);
  await p.screenshot({ path: `${shots}/${w}-top.png` });
  await p.evaluate(() => document.querySelector('section')?.scrollIntoView());
  await p.waitForTimeout(400);
  await p.screenshot({ path: `${shots}/${w}-first-section.png` });
  const closed = await overlaps(p);
  const more = await p.evaluate(() => {
    const ms = [...document.querySelectorAll('details.more')];
    return { total: ms.length, open: ms.filter(d => d.open).length, toggles: ms.filter(d => d.querySelector('summary').offsetParent).length };
  });
  await p.evaluate(() => document.querySelectorAll('details').forEach(d => { d.open = true; }));
  await p.waitForTimeout(500);
  const open = await overlaps(p);
  const side = await p.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1);
  console.log(`${w}px: overlaps ${JSON.stringify(closed)}, with folds open ${JSON.stringify(open)}, sideways scroll ${side}, read-more ${JSON.stringify(more)}`);
  await p.close();
}
console.log('errors', JSON.stringify(errs), '| shots in', shots);
await b.close();
