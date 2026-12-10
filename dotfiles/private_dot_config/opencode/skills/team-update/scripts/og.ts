// Make the 1200x630 share preview of a report. Usage: bun --install=force og.ts RUN_DIR
// Run after a first build.ts, then build again with BASE_URL so the page points to it.
// Uses the h1, the TL;DR and the first picture of the first four sections of RUN_DIR/out/index.html,
// and writes RUN_DIR/out/m/og.<hash>.jpg.
import { readdirSync, unlinkSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright-core";
import { CHROMIUM, hash10 } from "./lib.ts";

const root = resolve(process.argv[2] ?? ".");
const browser = await chromium.launch({ executablePath: CHROMIUM });
const page = await browser.newPage({ viewport: { width: 1200, height: 630 } });
await page.goto(`file://${root}/out/index.html`);
const card = await page.evaluate(() => ({
  brand: document.querySelector<HTMLMetaElement>('meta[name="team-update:brand"]')?.content ?? "",
  title: document.querySelector("h1")?.textContent ?? "",
  tldr: Array.from(document.querySelectorAll(".tldr li"), (li) => li.innerHTML),
  pictures: Array.from(document.querySelectorAll("section"))
    .slice(0, 4)
    .flatMap((section) => {
      const media = section.querySelector(".media img, .media video");
      const src = media?.getAttribute(media.tagName === "VIDEO" ? "poster" : "src");
      return src ? [new URL(src, location.href).href] : [];
    }),
}));

const html = `<!doctype html><html><head><meta charset="utf-8"><style>
*{box-sizing:border-box}body{margin:0;width:1200px;height:630px;background:#1d1b18;color:#f6f4ef;font:22px/1.4 ui-sans-serif,system-ui,sans-serif;display:grid;grid-template-columns:1fr 470px;overflow:hidden}
.l{padding:52px 20px 40px 56px;display:flex;flex-direction:column}
.k{font-size:17px;font-weight:700;letter-spacing:.08em;text-transform:uppercase;color:#ffd76a;margin-bottom:12px}
h1{font-size:44px;line-height:1.08;margin:0 0 26px;letter-spacing:-.02em}
ol{margin:0;padding-left:26px}li{margin:0 0 9px;font-size:21px}li b{color:#ffd76a}
.r{display:grid;grid-template-columns:1fr 1fr;gap:10px;padding:26px 26px 26px 0;transform:rotate(-4deg) translate(12px,-8px) scale(1.07)}
.r img{width:100%;height:280px;object-fit:cover;object-position:top;border-radius:14px;border:3px solid #3a3733}
</style></head><body><div class="l"><div class="k">${card.brand ? `${card.brand} · ` : ""}team update</div><h1>${card.title}</h1><ol>${card.tldr.map((t) => `<li>${t}</li>`).join("")}</ol></div>
<div class="r">${card.pictures.map((u) => `<img src="${u}">`).join("")}</div></body></html>`;
writeFileSync(`${root}/out/.og.html`, html);
await page.goto(`file://${root}/out/.og.html`);
unlinkSync(`${root}/out/.og.html`);
await page.waitForTimeout(300);
const jpeg = await page.screenshot({ type: "jpeg", quality: 86 });
await browser.close();

const dir = `${root}/out/m`;
for (const f of readdirSync(dir)) {
  if (f.startsWith("og.")) {
    unlinkSync(`${dir}/${f}`);
  }
}
const name = `og.${hash10(jpeg)}.jpg`;
writeFileSync(`${dir}/${name}`, jpeg);
console.log("wrote", `${dir}/${name}`, jpeg.length);
