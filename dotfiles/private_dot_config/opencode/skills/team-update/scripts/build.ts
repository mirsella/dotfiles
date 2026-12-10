// Build a report page. Usage: bun build.ts RUN_DIR [BASE_URL]
// Reads RUN_DIR/site/index.src.html, where media are m/<stem>.<ext> (or the hashed names of an
// earlier build), and the hashed files in RUN_DIR/out/m/ made by media.ts. Writes RUN_DIR/out/index.html:
// - each figure gets --ar from its first image or video, each media its hashed name, width and height
// - each video gets a poster (frame at 0.4 s, made once as <stem>-poster.<hash>.webp)
// - {{BASE}} and the og/twitter image (m/og.jpg, made by og.ts) become absolute URLs under BASE_URL
// - the viewer, layout, filter and video script from app.html replaces any earlier copy before </body>
// Rebuilding an already built page is safe: old sizes, posters and the old script are replaced.
import { mkdirSync, readdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { dimensions, fail, hash10, mediaKey, run } from "./lib.ts";

const root = resolve(process.argv[2] ?? ".");
const base = (process.argv[3] ?? "").replace(/\/$/, "");
const dir = `${root}/out/m`;
mkdirSync(dir, { recursive: true });

const files = new Map(
  readdirSync(dir)
    .filter((f) => !f.startsWith("."))
    .map((f) => [mediaKey(f), f]),
);
const published = (src: string): string =>
  files.get(mediaKey(src)) ?? fail(`missing media for m/${src}: run media.ts first`);
const sizes = new Map<string, [number, number]>();
const size = (name: string): [number, number] => {
  const known = sizes.get(name) ?? dimensions(`${dir}/${name}`);
  sizes.set(name, known);
  return known;
};

function poster(video: string): string {
  const key = mediaKey(video).replace(/\.\w+$/, "-poster.webp");
  const known = files.get(key);
  if (known) {
    return known;
  }
  const tmp = `${dir}/.poster.tmp.webp`;
  run([
    "ffmpeg",
    "-y",
    "-v",
    "error",
    "-ss",
    "0.4",
    "-i",
    `${dir}/${video}`,
    "-frames:v",
    "1",
    "-c:v",
    "libwebp",
    "-quality",
    "72",
    tmp,
  ]);
  const name = key.replace(".webp", `.${hash10(readFileSync(tmp))}.webp`);
  renameSync(tmp, `${dir}/${name}`);
  files.set(key, name);
  return name;
}

function media(tag: string): string {
  const clean = tag.replaceAll(/\s(?:width|height|poster)="[^"]*"/g, "");
  const src = /src="m\/([^"]+)"/.exec(clean)?.[1];
  if (!src) {
    return clean;
  }
  const name = published(src);
  const [w, h] = size(name);
  const sized = clean.replace(`src="m/${src}"`, `src="m/${name}" width="${w}" height="${h}"`);
  return sized.startsWith("<video") ? sized.replace("<video ", `<video poster="m/${poster(name)}" `) : sized;
}

let page = readFileSync(`${root}/site/index.src.html`, "utf8").replaceAll(
  /<figure\b[\s\S]*?<\/figure>/g,
  (block) => {
    let out = block.replace(/^<figure style="--ar:[^"]*"/, "<figure");
    const first = /src="m\/([^"]+)"/.exec(out)?.[1];
    if (first) {
      const [w, h] = size(published(first));
      out = out.replace(/^<figure/, `<figure style="--ar:${(w / h).toFixed(4)}"`);
    }
    return out.replaceAll(/<(?:img|video)\b[^>]*>/g, media);
  },
);

const og = files.get("og.jpg");
if (og && base) {
  page = page.replaceAll(/content="[^"]*\bog\.[^"]*jpg"/g, `content="${base}/m/${og}"`);
} else {
  console.error("note: no og image or BASE_URL; share previews will have no picture");
}
const app = readFileSync(`${import.meta.dir}/app.html`, "utf8");
page = page
  .replaceAll("{{BASE}}", base)
  .replace(/<!--team-update:app-->[\s\S]*?<!--\/team-update:app-->/, "")
  .replace("</body>", `<!--team-update:app-->\n${app}<!--/team-update:app-->\n</body>`);
writeFileSync(`${root}/out/index.html`, page);
console.log("built", `${root}/out/index.html`, page.length);
