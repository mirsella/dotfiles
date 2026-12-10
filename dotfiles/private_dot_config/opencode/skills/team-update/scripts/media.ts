// Compress media for a report. Usage: bun media.ts RUN_DIR FILE...
// Images become WebP (at most 900 px wide). Videos become H.264 MP4 with no audio and faststart
// (at most 900 px wide when portrait, 1280 px when landscape).
// Writes RUN_DIR/out/m/<stem>.<sha10>.<ext>; reference each one in the page as m/<stem>.<ext>.
import { mkdirSync, readdirSync, readFileSync, renameSync, statSync, unlinkSync } from "node:fs";
import { basename, extname, resolve } from "node:path";
import { fail, hash10, run } from "./lib.ts";

const [root, ...sources] = process.argv.slice(2);
if (!root || sources.length === 0) {
  fail("usage: bun media.ts RUN_DIR FILE...", 2);
}
const dir = `${resolve(root)}/out/m`;
mkdirSync(dir, { recursive: true });

const VIDEO = [
  "-an",
  "-vf",
  "scale='if(gt(iw,ih),min(1280,iw),min(900,iw))':-2",
  "-c:v",
  "libx264",
  "-crf",
  "27",
];
const VIDEO_TAIL = ["-preset", "slow", "-pix_fmt", "yuv420p", "-movflags", "+faststart"];
const IMAGE = ["-vf", "scale='min(900,iw)':-2", "-c:v", "libwebp", "-quality", "82"];

for (const source of sources) {
  const stem = basename(source, extname(source));
  const video = /\.(mp4|mov|webm|mkv)$/i.test(source);
  const ext = video ? "mp4" : "webp";
  const earlier = new RegExp(
    `^${stem.replaceAll(/[.*+?^${}()|[\]\\]/g, String.raw`\$&`)}\\.[0-9a-f]{10}\\.${ext}$`,
  );
  for (const old of readdirSync(dir)) {
    if (earlier.test(old)) {
      unlinkSync(`${dir}/${old}`);
    }
  }
  const tmp = `${dir}/.${stem}.tmp.${ext}`;
  run(["ffmpeg", "-y", "-v", "error", "-i", source, ...(video ? [...VIDEO, ...VIDEO_TAIL] : IMAGE), tmp]);
  const name = `${stem}.${hash10(readFileSync(tmp))}.${ext}`;
  renameSync(tmp, `${dir}/${name}`);
  console.log(`m/${stem}.${ext} -> ${name} ${statSync(`${dir}/${name}`).size}`);
}
