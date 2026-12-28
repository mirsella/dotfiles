// Layout check of a built report. Usage: bun --install=force check.ts RUN_DIR
// At 2560, 1600, 948, 600 and 390 px wide: holes between cards, overlaps and content spilling out of
// a card (closed and with every fold open), sideways scroll, a Before and its After on different
// lines (allowed under 500 px), "Read more" state and page errors. Saves the top of the page and the
// first section per width to RUN_DIR/shots/ for a visual look. Exits with 1 when anything is wrong.
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright-core";
import type { Page } from "playwright-core";
import { CHROMIUM } from "./lib.ts";

const root = resolve(process.argv[2] ?? ".");
const shots = `${root}/shots`;
mkdirSync(shots, { recursive: true });

// Cards whose content goes past their edge, and sections with space that no card covers, or that two cover.
const layoutFaults = (page: Page): Promise<Array<string>> =>
  page.evaluate(() => {
    const GAP = 16;
    const found: Array<string> = [];
    for (const flow of document.querySelectorAll<HTMLElement>(".flow")) {
      const { width, height } = flow.getBoundingClientRect();
      const total = (width + GAP) * height;
      let free = total;
      for (const card of flow.querySelectorAll<HTMLElement>(".card")) {
        const box = card.getBoundingClientRect();
        free -= (box.width + GAP) * (box.height + GAP);
        if (card.scrollHeight > card.clientHeight + 1) {
          found.push(`content spills out of "${card.querySelector("h3")?.firstChild?.textContent?.trim()}"`);
        }
      }
      if (Math.abs(free) > total * 0.005) {
        const section = flow.closest("section")?.querySelector("h2")?.textContent;
        found.push(`${free > 0 ? "hole" : "overlap"} in "${section}"`);
      }
    }
    return found;
  });

// Titles of cards whose Before and After are not next to each other.
const splitPairs = (page: Page): Promise<Array<string>> =>
  page.evaluate(() =>
    Array.from(document.querySelectorAll<HTMLElement>('figure[data-l="Before"]'))
      .filter((before) => {
        const after = before.nextElementSibling;
        return after && Math.abs(after.getBoundingClientRect().top - before.getBoundingClientRect().top) > 2;
      })
      .map((before) => before.closest(".card")?.querySelector("h3")?.firstChild?.textContent?.trim() ?? ""),
  );

const browser = await chromium.launch({ executablePath: CHROMIUM });
const errors: Array<string> = [];
let ok = true;
for (const [width, height] of [
  [2560, 1440],
  [1600, 1000],
  [948, 860],
  [600, 860],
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
  const closed = await layoutFaults(page);
  const split = await splitPairs(page);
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
  const open = await layoutFaults(page);
  const sideways = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1);
  // A phone may give very wide pictures a line each.
  ok &&= closed.length === 0 && open.length === 0 && !sideways && (width < 500 || split.length === 0);
  console.log(
    `${width}px: layout faults ${JSON.stringify(closed)}, with folds open ${JSON.stringify(open)}, sideways scroll ${sideways}, split pairs ${JSON.stringify(split)}, read-more ${JSON.stringify(readMore)}`,
  );
  await page.close();
}
await browser.close();
console.log("errors", JSON.stringify(errors), "| shots in", shots);
if (!ok || errors.length > 0) {
  process.exit(1);
}
