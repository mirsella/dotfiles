// Build a report page. Usage: bun build.mjs RUN_DIR [BASE_URL]
// Reads RUN_DIR/site/index.src.html, where media are m/<stem>.<ext> (or the hashed names of an
// earlier build), and the hashed files in RUN_DIR/out/m/ made by media.mjs. Writes RUN_DIR/out/index.html:
// - each figure gets --ar from its first image or video, each media its hashed name, width and height
// - each video gets a poster (frame at 0.4 s, made once as <stem>-poster.<hash>.webp)
// - {{BASE}} and the og/twitter image (m/og.jpg, made by og.mjs) become absolute URLs under BASE_URL
// - the viewer, layout, filter and video script from app.html replaces any earlier copy before </body>
// Rebuilding an already built page is safe: old sizes, posters and the old script are replaced.
import { createHash } from 'node:crypto';
import { mkdirSync, readdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';

const here = dirname(new URL(import.meta.url).pathname);
const root = resolve(process.argv[2] ?? '.');
const base = (process.argv[3] ?? '').replace(/\/$/, '');
const mdir = `${root}/out/m`;
mkdirSync(mdir, { recursive: true });

const key = f => { const p = f.split('.'); return `${p[0]}.${p.at(-1)}`; };
const files = Object.fromEntries(readdirSync(mdir).filter(f => !f.startsWith('.')).map(f => [key(f), f]));
const run = args => {
  const r = Bun.spawnSync(args, { stderr: 'inherit' });
  if (r.exitCode) throw new Error(`${args[0]} failed on ${args.at(-1)}`);
  return r.stdout.toString().trim();
};
const dims = f => run(['ffprobe', '-v', 'error', '-select_streams', 'v:0', '-show_entries', 'stream=width,height', '-of', 'csv=p=0', `${mdir}/${f}`]).split(',').map(Number);
const need = src => files[key(src)] ?? (console.error(`missing media for m/${src}: run media.mjs first`), process.exit(1));

function poster(vid) {
  const k = `${vid.split('.')[0]}-poster.webp`;
  if (!files[k]) {
    const tmp = `${mdir}/.poster.tmp.webp`;
    run(['ffmpeg', '-y', '-v', 'error', '-ss', '0.4', '-i', `${mdir}/${vid}`, '-frames:v', '1', '-c:v', 'libwebp', '-quality', '72', tmp]);
    const name = k.replace('.webp', `.${createHash('sha256').update(readFileSync(tmp)).digest('hex').slice(0, 10)}.webp`);
    renameSync(tmp, `${mdir}/${name}`);
    files[k] = name;
  }
  return files[k];
}

function media(tag) {
  tag = tag.replace(/\s(?:width|height|poster)="[^"]*"/g, '');
  const src = tag.match(/src="m\/([^"]+)"/)[1], f = need(src), [w, h] = dims(f);
  tag = tag.replace(`src="m/${src}"`, `src="m/${f}" width="${w}" height="${h}"`);
  return tag.startsWith('<video') ? tag.replace('<video ', `<video poster="m/${poster(f)}" `) : tag;
}

let s = readFileSync(`${root}/site/index.src.html`, 'utf8');
s = s.replace(/<figure\b[\s\S]*?<\/figure>/g, block => {
  block = block.replace(/^<figure style="--ar:[^"]*"/, '<figure');
  const first = block.match(/src="m\/([^"]+)"/);
  if (first) {
    const [w, h] = dims(need(first[1]));
    block = block.replace(/^<figure/, `<figure style="--ar:${(w / h).toFixed(4)}"`);
  }
  return block.replace(/<(?:img|video)\b[^>]*>/g, media);
});
if (files['og.jpg'] && base) s = s.replace(/content="[^"]*\bog\.[^"]*jpg"/g, `content="${base}/m/${files['og.jpg']}"`);
else console.error('note: no og image or BASE_URL; share previews will have no picture');
s = s.replaceAll('{{BASE}}', base);
s = s.replace(/<!--team-update:app-->[\s\S]*?<!--\/team-update:app-->/, '');
s = s.replace('</body>', `<!--team-update:app-->\n${readFileSync(`${here}/app.html`, 'utf8')}<!--/team-update:app-->\n</body>`);
writeFileSync(`${root}/out/index.html`, s);
console.log('built', `${root}/out/index.html`, s.length);
