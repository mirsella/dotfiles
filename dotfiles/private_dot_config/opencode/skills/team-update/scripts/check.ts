// Layout check of a built report. Usage: bun --install=force check.ts RUN_DIR
// At 2560, 1600 and 390 px wide: card overlaps (closed and with every fold open), sideways scroll,
// "Read more" state and page errors. Saves the top of the page and the first section per width
// to RUN_DIR/shots/ for a visual look. Exits with 1 when anything is wrong.
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright-core";
import type { Page } from "playwright-core";
import { CHROMIUM } from "./lib.ts";

const root = resolve(process.argv[2] ?? ".");
const shots = `${root}/shots`;
mkdirSync(shots, { recursive: true });

const overlaps = (page: Page): Promise<Array<[number, number]>> =>
  page.evaluate(() => {
    const found: Array<[number, number]> = [];
    for (const flow of document.querySelectorAll(".flow")) {
      const boxes = Array.from(flow.querySelectorAll<HTMLElement>(":scope > .card"))
        .filter((card) => card.offsetParent !== null)
        .map((card) => card.getBoundingClientRect());
      boxes.forEach((a, i) => {
        boxes.slice(i + 1).forEach((b, k) => {
          const hit =
            a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1;
          if (hit) {
            found.push([i, i + 1 + k]);
          }
        });
      });
    }
    return found;
  });

const browser = await chromium.launch({ executablePath: CHROMIUM });
const errors: Array<string> = [];
let ok = true;
for (const [width, height] of [
  [2560, 1440],
  [1600, 1000],
  [390, 844],
] as const) {
  const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: width < 500 ? 2 : 1 });
  page.on("pageerror", (error) => errors.push(`${width}: ${error.message}`));
  page.on("console", (message) => {
    if (message.type() === "error") {
      errors.push(`${width}: ${message.text()}`);
    }
  });
  await page.goto(`file://${root}/out/index.html`);
  await page.waitForTimeout(1200);
  await page.screenshot({ path: `${shots}/${width}-top.png` });
  await page.evaluate(() => document.querySelector("section")?.scrollIntoView());
  await page.waitForTimeout(400);
  await page.screenshot({ path: `${shots}/${width}-first-section.png` });
  const closed = await overlaps(page);
  const readMore = await page.evaluate(() => {
    const all = Array.from(document.querySelectorAll<HTMLDetailsElement>("details.more"));
    return {
      total: all.length,
      open: all.filter((d) => d.open).length,
      toggles: all.filter((d) => d.querySelector<HTMLElement>("summary")?.offsetParent).length,
    };
  });
  await page.evaluate(() => {
    for (const d of document.querySelectorAll("details")) {
      d.open = true;
    }
  });
  await page.waitForTimeout(500);
  const open = await overlaps(page);
  const sideways = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1);
  ok &&= closed.length === 0 && open.length === 0 && !sideways;
  console.log(
    `${width}px: overlaps ${JSON.stringify(closed)}, with folds open ${JSON.stringify(open)}, sideways scroll ${sideways}, read-more ${JSON.stringify(readMore)}`,
  );
  await page.close();
}
await browser.close();
console.log("errors", JSON.stringify(errors), "| shots in", shots);
if (!ok || errors.length > 0) {
  process.exit(1);
}
