// Compress media for a report. Usage: bun media.ts RUN_DIR FILE...
// Images become WebP (at most 900 px wide). Videos become H.264 MP4 with no audio and faststart
// (at most 900 px wide when portrait, 1280 px when landscape).
// Writes RUN_DIR/out/m/<stem>.<sha10>.<ext>, where <stem> is the file name reduced to a-z, 0-9 and
// dashes; reference each one in the page as the printed m/<stem>.<ext>.
import { mkdirSync, readdirSync, readFileSync, renameSync, statSync, unlinkSync } from "node:fs";
import { basename, extname, resolve } from "node:path";
import { fail, hash10, mediaKey, run } from "./lib.ts";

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
  "-preset",
  "slow",
  "-pix_fmt",
  "yuv420p",
  // A keyframe every second, so dragging the progress bar is smooth.
  "-force_key_frames",
  "expr:gte(t,n_forced)",
  "-movflags",
  "+faststart",
];
const IMAGE = ["-vf", "scale='min(900,iw)':-2", "-c:v", "libwebp", "-quality", "82"];

for (const source of sources) {
  const stem = basename(source, extname(source))
    .toLowerCase()
    .replaceAll(/[^a-z0-9]+/g, "-")
    .replaceAll(/^-|-$/g, "");
  const video = /\.(mp4|mov|webm|mkv)$/i.test(source);
  const ext = video ? "mp4" : "webp";
  // Replace any earlier version, and for a video its poster too, so build.ts makes a fresh one.
  const stale = new Set(video ? [`${stem}.${ext}`, `${stem}-poster.webp`] : [`${stem}.${ext}`]);
  for (const old of readdirSync(dir)) {
    if (stale.has(mediaKey(old))) {
      unlinkSync(`${dir}/${old}`);
    }
  }
  const tmp = `${dir}/.${stem}.tmp.${ext}`;
  run(["ffmpeg", "-y", "-v", "error", "-i", source, ...(video ? VIDEO : IMAGE), tmp]);
  const name = `${stem}.${hash10(readFileSync(tmp))}.${ext}`;
  renameSync(tmp, `${dir}/${name}`);
  console.log(`m/${stem}.${ext} -> ${name} ${statSync(`${dir}/${name}`).size}`);
}
