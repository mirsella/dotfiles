// The published reports are the only state: no local files are kept between runs.
// A page is a report when it has <meta name="team-update:end">. Needs BEACON_API_KEY.
//   bun reports.mjs list PREFIX               reports on Beacon sites whose slug starts with PREFIX, newest first
//   bun reports.mjs template RUN_DIR PREFIX   newest report -> RUN_DIR/site/index.src.html, ready to edit;
//                                             prints its window end and its in-progress section as text
//   bun reports.mjs index OUT_DIR PREFIX      the page listing every report -> OUT_DIR/index.html
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';

const [cmd, arg, prefix = arg] = process.argv.slice(2);
const key = process.env.BEACON_API_KEY;
if (!key || !prefix || !['list', 'template', 'index'].includes(cmd)) {
  console.error('usage: bun reports.mjs list PREFIX | template RUN_DIR PREFIX | index OUT_DIR PREFIX (needs BEACON_API_KEY)');
  process.exit(2);
}
const here = dirname(new URL(import.meta.url).pathname);
const esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
const text = h => h.replace(/<[^>]+>/g, ' ').replace(/&nbsp;/g, ' ').replace(/&amp;/g, '&').replace(/\s+/g, ' ').trim();
const meta = (h, n) => h.match(new RegExp(`<meta (?:name|property)="${n}" content="([^"]*)"`))?.[1] ?? '';

async function sites() {
  const out = [];
  for (let offset = 0; ; offset += 100) {
    const r = await fetch(`https://beacon.host/v1/sites?limit=100&offset=${offset}`, { headers: { Authorization: `Bearer ${key}`, 'X-Beacon-Client': 'claude-code' } });
    if (!r.ok) throw new Error(`Beacon site list: ${r.status} ${await r.text()}`);
    const j = await r.json();
    out.push(...j.data);
    if (out.length >= j.totalCount || !j.data.length) return out;
  }
}

async function reports() {
  const found = await Promise.all((await sites()).filter(s => s.slug.startsWith(prefix)).map(async s => {
    const r = await fetch(`${s.url}/`);
    const html = r.ok ? await r.text() : '';
    const end = meta(html, 'team-update:end');
    if (!end) return null;
    const tldr = [...(html.match(/class="tldr"[\s\S]*?<\/ol>/)?.[0] ?? '').matchAll(/<li>([\s\S]*?)<\/li>/g)].map(m => text(m[1]));
    return {
      slug: s.slug, url: s.url, end, html, tldr,
      brand: meta(html, 'team-update:brand'), range: meta(html, 'team-update:range'), call: meta(html, 'team-update:call'),
      title: text(html.match(/<h1[^>]*>([\s\S]*?)<\/h1>/)?.[1] ?? s.slug), image: meta(html, 'og:image'),
    };
  }));
  return found.filter(Boolean).sort((a, b) => Date.parse(b.end) - Date.parse(a.end));
}

const reps = await reports();
if (cmd === 'list') {
  for (const { html, ...r } of reps) console.log(JSON.stringify(r));
} else if (cmd === 'template') {
  const root = resolve(arg), prev = reps[0];
  mkdirSync(`${root}/site`, { recursive: true });
  let src;
  if (prev) {
    src = prev.html
      .replace(/<!--team-update:app-->[\s\S]*?<!--\/team-update:app-->\n?/, '')
      .replace(/content="[^"]*\bog\.[^"]*jpg"/g, 'content="m/og.jpg"')
      .replaceAll(prev.url, '{{BASE}}');
    console.log(`template: ${prev.url} (window ended ${prev.end}, ${prev.range}, before ${prev.call})`);
    const next = prev.html.match(/id="next"[\s\S]*?(?=<section id="numbers"|<footer)/)?.[0];
    if (next) console.log(`\nIts "What's next" part, to follow up on:\n${text(`<x ${next}`.replace(/<summary[\s\S]*?<\/summary>/g, '')).slice(0, 4000)}`);
  } else {
    src = readFileSync(`${here}/template.html`, 'utf8');
    console.log('template: no report found on Beacon, using the bundled template.html');
  }
  writeFileSync(`${root}/site/index.src.html`, src);
  console.log(`\nwrote ${root}/site/index.src.html`);
} else {
  const brand = reps[0]?.brand ?? '';
  const name = `${brand ? `${brand} ` : ''}team updates`;
  const cards = reps.map(r => `<a class="r" href="${esc(r.url)}/"><img src="${esc(r.image)}" alt="" loading="lazy"><div><div class="k">${esc(r.range)}${r.call ? ` · before ${esc(r.call)}` : ''}</div><h2>${esc(r.title)}</h2><ul>${r.tldr.slice(0, 3).map(t => `<li>${esc(t)}</li>`).join('')}</ul><span class="go">Open the update →</span></div></a>`).join('\n');
  const page = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>${esc(name[0].toUpperCase() + name.slice(1))}</title><meta name="description" content="Every update shared before a team call, newest first.">
<meta property="og:title" content="${esc(name[0].toUpperCase() + name.slice(1))}"><meta property="og:image" content="${esc(reps[0]?.image ?? '')}"><meta name="twitter:card" content="summary_large_image">
<style>*{box-sizing:border-box}body{margin:0;background:#f6f4ef;color:#1d1b18;font:17px/1.55 ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
.w{max-width:1100px;margin:0 auto;padding:40px clamp(14px,3vw,40px) 80px}h1{font-size:clamp(30px,5vw,44px);margin:0 0 6px;letter-spacing:-.02em}.sub{color:#6b665e;margin:0 0 30px}
.r{display:grid;grid-template-columns:minmax(0,380px) 1fr;gap:24px;background:#fff;border:1px solid #e6e1d6;border-radius:18px;padding:16px;margin:0 0 16px;color:inherit;text-decoration:none;transition:border-color .15s,transform .15s}
.r:hover{border-color:#2f5bd3;transform:translateY(-1px)}.r img{width:100%;aspect-ratio:1200/630;object-fit:cover;border-radius:12px;display:block}
.k{font-size:13px;font-weight:700;letter-spacing:.06em;text-transform:uppercase;color:#c27a00}h2{margin:4px 0 8px;font-size:23px}ul{margin:0 0 10px;padding-left:20px;color:#3b3833}li{margin:3px 0}.go{color:#2f5bd3;font-weight:600}
@media(max-width:720px){.r{grid-template-columns:1fr}}</style></head><body><div class="w">
<h1>${esc(name[0].toUpperCase() + name.slice(1))}</h1><p class="sub">A short, readable update before each team call. Newest first.</p>
${cards}
</div></body></html>`;
  mkdirSync(resolve(arg), { recursive: true });
  writeFileSync(`${resolve(arg)}/index.html`, page);
  console.log('wrote', `${resolve(arg)}/index.html`, reps.length, 'reports:', reps.map(r => r.slug).join(', '));
}
