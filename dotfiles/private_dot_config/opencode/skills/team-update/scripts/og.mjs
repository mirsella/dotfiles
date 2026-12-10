// Make the 1200x630 share preview of a report. Usage: bun --install=force og.mjs RUN_DIR
// Run after a first build.mjs, then build again with BASE_URL so the page points to it.
// Uses the h1, the TL;DR and the first picture of the first four sections of RUN_DIR/out/index.html,
// and writes RUN_DIR/out/m/og.<hash>.jpg.
import { chromium } from 'playwright-core';
import { createHash } from 'node:crypto';
import { readdirSync, unlinkSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const root = resolve(process.argv[2] ?? '.');
const b = await chromium.launch({ executablePath: '/usr/bin/chromium' });
const p = await b.newPage({ viewport: { width: 1200, height: 630 } });
await p.goto(`file://${root}/out/index.html`);
const d = await p.evaluate(() => ({
  brand: document.querySelector('meta[name="team-update:brand"]')?.content ?? '',
  title: document.querySelector('h1').textContent,
  tldr: [...document.querySelectorAll('.tldr li')].map(l => l.innerHTML),
  pics: [...document.querySelectorAll('section')].slice(0, 4).map(s => {
    const m = s.querySelector('.media img,.media video');
    return m && new URL(m.getAttribute(m.tagName === 'VIDEO' ? 'poster' : 'src'), location.href).href;
  }).filter(Boolean),
}));
const html = `<!doctype html><html><head><meta charset="utf-8"><style>
*{box-sizing:border-box}body{margin:0;width:1200px;height:630px;background:#1d1b18;color:#f6f4ef;font:22px/1.4 ui-sans-serif,system-ui,sans-serif;display:grid;grid-template-columns:1fr 470px;overflow:hidden}
.l{padding:52px 20px 40px 56px;display:flex;flex-direction:column}
.k{font-size:17px;font-weight:700;letter-spacing:.08em;text-transform:uppercase;color:#ffd76a;margin-bottom:12px}
h1{font-size:44px;line-height:1.08;margin:0 0 26px;letter-spacing:-.02em}
ol{margin:0;padding-left:26px}li{margin:0 0 9px;font-size:21px}li b{color:#ffd76a}
.r{display:grid;grid-template-columns:1fr 1fr;gap:10px;padding:26px 26px 26px 0;transform:rotate(-4deg) translate(12px,-8px) scale(1.07)}
.r img{width:100%;height:280px;object-fit:cover;object-position:top;border-radius:14px;border:3px solid #3a3733}
</style></head><body><div class="l"><div class="k">${d.brand ? `${d.brand} · ` : ''}team update</div><h1>${d.title}</h1><ol>${d.tldr.map(t => `<li>${t}</li>`).join('')}</ol></div>
<div class="r">${d.pics.map(u => `<img src="${u}">`).join('')}</div></body></html>`;
writeFileSync(`${root}/out/.og.html`, html);
await p.goto(`file://${root}/out/.og.html`);
unlinkSync(`${root}/out/.og.html`);
await p.waitForTimeout(300);
const buf = await p.screenshot({ type: 'jpeg', quality: 86 });
await b.close();
const dir = `${root}/out/m`;
for (const f of readdirSync(dir)) if (f.startsWith('og.')) unlinkSync(`${dir}/${f}`);
const name = `og.${createHash('sha256').update(buf).digest('hex').slice(0, 10)}.jpg`;
writeFileSync(`${dir}/${name}`, buf);
console.log('wrote', `${dir}/${name}`, buf.length);
