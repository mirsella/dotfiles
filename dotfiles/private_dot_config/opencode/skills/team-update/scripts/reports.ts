// The published reports are the only state: no local files are kept between runs.
// A page is a report when it has <meta name="team-update:end">. Needs BEACON_API_KEY.
//   bun reports.ts list PREFIX               reports on Beacon sites whose slug starts with PREFIX, newest first
//   bun reports.ts template RUN_DIR PREFIX   newest report -> RUN_DIR/site/index.src.html, ready to edit;
//                                            prints its window end, the later commits it already covers
//                                            (<meta name="team-update:also">) and its in-progress section as text
//   bun reports.ts index OUT_DIR PREFIX      the page listing every report -> OUT_DIR/index.html
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { esc, fail, htmlText } from "./lib.ts";

const [command, dirArg = "", prefixArg] = process.argv.slice(2);
const prefix = prefixArg ?? dirArg;
const key = process.env.BEACON_API_KEY;
if (!key || !prefix || (command !== "list" && command !== "template" && command !== "index")) {
  fail(
    "usage: bun reports.ts list PREFIX | template RUN_DIR PREFIX | index OUT_DIR PREFIX (needs BEACON_API_KEY)",
    2,
  );
}

interface Site {
  slug: string;
  url: string;
}
interface SitePage {
  data: Array<Site>;
  totalCount: number;
}
const isSite = (value: unknown): value is Site =>
  typeof value === "object" &&
  value !== null &&
  "slug" in value &&
  typeof value.slug === "string" &&
  "url" in value &&
  typeof value.url === "string";
const isSitePage = (value: unknown): value is SitePage =>
  typeof value === "object" &&
  value !== null &&
  "totalCount" in value &&
  typeof value.totalCount === "number" &&
  "data" in value &&
  Array.isArray(value.data) &&
  value.data.every(isSite);
interface Report {
  slug: string;
  url: string;
  end: string;
  html: string;
  tldr: Array<string>;
  brand: string;
  range: string;
  call: string;
  title: string;
  image: string;
}

const meta = (html: string, name: string): string =>
  new RegExp(`<meta (?:name|property)="${name}" content="([^"]*)"`).exec(html)?.[1] ?? "";

async function sites(): Promise<Array<Site>> {
  const all: Array<Site> = [];
  for (let offset = 0; ; offset += 100) {
    const res = await fetch(`https://beacon.host/v1/sites?limit=100&offset=${offset}`, {
      headers: { Authorization: `Bearer ${key}`, "X-Beacon-Client": "claude-code" },
    });
    if (!res.ok) {
      fail(`Beacon site list: ${res.status} ${await res.text()}`);
    }
    const page: unknown = await res.json();
    if (!isSitePage(page)) {
      fail("Beacon site list: unexpected response shape");
    }
    all.push(...page.data);
    if (all.length >= page.totalCount || page.data.length === 0) {
      return all;
    }
  }
}

async function report(site: Site): Promise<Report | null> {
  const res = await fetch(`${site.url}/`);
  if (!res.ok) {
    console.error(`warning: skipped ${site.url}: ${res.status}`);
    return null;
  }
  const html = await res.text();
  const end = meta(html, "team-update:end");
  if (!end) {
    return null;
  }
  const tldr = Array.from(
    (/class="tldr"[\s\S]*?<\/ol>/.exec(html)?.[0] ?? "").matchAll(/<li>([\s\S]*?)<\/li>/g),
    (m) => htmlText(m[1] ?? ""),
  );
  return {
    slug: site.slug,
    url: site.url,
    end,
    html,
    tldr,
    brand: meta(html, "team-update:brand"),
    range: meta(html, "team-update:range"),
    call: meta(html, "team-update:call"),
    title: htmlText(/<h1[^>]*>([\s\S]*?)<\/h1>/.exec(html)?.[1] ?? site.slug),
    image: meta(html, "og:image"),
  };
}

const reports = (await Promise.all((await sites()).filter((s) => s.slug.startsWith(prefix)).map(report)))
  .filter((r): r is Report => r !== null)
  .toSorted((a, b) => Date.parse(b.end) - Date.parse(a.end));

if (command === "list") {
  for (const { html: _html, ...r } of reports) {
    console.log(JSON.stringify(r));
  }
} else if (command === "template") {
  const root = resolve(dirArg);
  const prev = reports[0];
  if (!prev) {
    fail(
      `template: no report with prefix ${prefix} on Beacon. Every page is built from the previous one, so stop and tell the user.`,
    );
  }
  const src = prev.html
    .replace(/<!--team-update:app-->[\s\S]*?<!--\/team-update:app-->\n?/, "")
    .replace(/<meta name="team-update:also"[^>]*>\n?/, "")
    .replaceAll(/content="[^"]*\bog\.[^"]*jpg"/g, 'content="m/og.jpg"')
    .replaceAll(prev.url, "{{BASE}}");
  console.log(`template: ${prev.url} (window ended ${prev.end}, ${prev.range}, before ${prev.call})`);
  const also = meta(prev.html, "team-update:also");
  if (also) {
    console.log(`\nAlready on that page although committed after its window, so leave out: ${also}`);
  }
  const next = /id="next"[\s\S]*?(?=<section id="numbers"|<footer)/.exec(prev.html)?.[0];
  if (next) {
    const items = htmlText(`<x ${next}`.replaceAll(/<summary[\s\S]*?<\/summary>/g, "")).slice(0, 4000);
    console.log(`\nIts "What's next" part, to follow up on:\n${items}`);
  }
  mkdirSync(`${root}/site`, { recursive: true });
  writeFileSync(`${root}/site/index.src.html`, src);
  console.log(`\nwrote ${root}/site/index.src.html`);
} else {
  const brand = reports[0]?.brand ?? "";
  const title = `${brand ? `${brand} team` : "Team"} updates`;
  const cards = reports
    .map(
      (r) =>
        `<a class="r" href="${esc(r.url)}/"><img src="${esc(r.image)}" alt="" loading="lazy"><div><div class="k">${esc(r.range)}${r.call ? ` · before ${esc(r.call)}` : ""}</div><h2>${esc(r.title)}</h2><ul>${r.tldr
          .slice(0, 3)
          .map((t) => `<li>${esc(t)}</li>`)
          .join("")}</ul><span class="go">Open the update →</span></div></a>`,
    )
    .join("\n");
  const page = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>${esc(title)}</title><meta name="description" content="Every update shared before a team call, newest first.">
<meta property="og:title" content="${esc(title)}"><meta property="og:image" content="${esc(reports[0]?.image ?? "")}"><meta name="twitter:card" content="summary_large_image">
<style>*{box-sizing:border-box}body{margin:0;background:#f6f4ef;color:#1d1b18;font:17px/1.55 ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
.w{max-width:1100px;margin:0 auto;padding:40px clamp(14px,3vw,40px) 80px}h1{font-size:clamp(30px,5vw,44px);margin:0 0 6px;letter-spacing:-.02em}.sub{color:#6b665e;margin:0 0 30px}
.r{display:grid;grid-template-columns:minmax(0,380px) 1fr;gap:24px;background:#fff;border:1px solid #e6e1d6;border-radius:18px;padding:16px;margin:0 0 16px;color:inherit;text-decoration:none;transition:border-color .15s,transform .15s}
.r:hover{border-color:#2f5bd3;transform:translateY(-1px)}.r img{width:100%;aspect-ratio:1200/630;object-fit:cover;border-radius:12px;display:block}
.k{font-size:13px;font-weight:700;letter-spacing:.06em;text-transform:uppercase;color:#c27a00}h2{margin:4px 0 8px;font-size:23px}ul{margin:0 0 10px;padding-left:20px;color:#3b3833}li{margin:3px 0}.go{color:#2f5bd3;font-weight:600}
@media(max-width:720px){.r{grid-template-columns:1fr}}</style></head><body><div class="w">
<h1>${esc(title)}</h1><p class="sub">A short, readable update before each team call. Newest first.</p>
${cards}
</div></body></html>`;
  const out = resolve(dirArg);
  mkdirSync(out, { recursive: true });
  writeFileSync(`${out}/index.html`, page);
  console.log(
    "wrote",
    `${out}/index.html`,
    reports.length,
    "reports:",
    reports.map((r) => r.slug).join(", "),
  );
}
