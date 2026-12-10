// Compress media for a report. Usage: bun media.mjs RUN_DIR FILE...
// Images become WebP (at most 900 px wide). Videos become H.264 MP4 with no audio and faststart
// (at most 900 px wide when portrait, 1280 px when landscape).
// Writes RUN_DIR/out/m/<stem>.<sha10>.<ext>; reference each one in the page as m/<stem>.<ext>.
import { createHash } from 'node:crypto';
import { mkdirSync, readdirSync, readFileSync, renameSync, statSync, unlinkSync } from 'node:fs';
import { basename, extname, resolve } from 'node:path';

const [rootArg, ...srcs] = process.argv.slice(2);
if (!rootArg || !srcs.length) { console.error('usage: bun media.mjs RUN_DIR FILE...'); process.exit(2); }
const dst = `${resolve(rootArg)}/out/m`;
mkdirSync(dst, { recursive: true });
for (const src of srcs) {
  const stem = basename(src, extname(src));
  const vid = /\.(mp4|mov|webm|mkv)$/i.test(src), ext = vid ? 'mp4' : 'webp', tmp = `${dst}/.${stem}.tmp.${ext}`;
  for (const old of readdirSync(dst)) if (old.split('.')[0] === stem) unlinkSync(`${dst}/${old}`);
  const args = vid
    ? ['-an', '-vf', "scale='if(gt(iw,ih),min(1280,iw),min(900,iw))':-2", '-c:v', 'libx264', '-crf', '27', '-preset', 'slow', '-pix_fmt', 'yuv420p', '-movflags', '+faststart']
    : ['-vf', "scale='min(900,iw)':-2", '-c:v', 'libwebp', '-quality', '82'];
  const r = Bun.spawnSync(['ffmpeg', '-y', '-v', 'error', '-i', src, ...args, tmp], { stderr: 'inherit' });
  if (r.exitCode) process.exit(r.exitCode);
  const name = `${stem}.${createHash('sha256').update(readFileSync(tmp)).digest('hex').slice(0, 10)}.${ext}`;
  renameSync(tmp, `${dst}/${name}`);
  console.log(`m/${stem}.${ext} -> ${name}`, statSync(`${dst}/${name}`).size);
}
