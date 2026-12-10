// Helpers shared by the team-update scripts.
import { createHash } from "node:crypto";

/** Prints a message and exits. */
export function fail(message: string, code = 1): never {
  console.error(message);
  process.exit(code);
}

/** The first 10 hex characters of the SHA-256 of `data`, used in published file names. */
export const hash10 = (data: string | Uint8Array): string =>
  createHash("sha256").update(data).digest("hex").slice(0, 10);

export interface Exec {
  code: number;
  out: string;
  err: string;
}

/** Runs a command and collects its output; never throws on a non-zero exit. */
export async function exec(args: Array<string>, cwd?: string): Promise<Exec> {
  const proc = Bun.spawn(args, { cwd, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { code, out: out.trim(), err: err.trim() };
}

/** Runs a command and returns its output, exiting with its error when it fails. */
export function run(args: Array<string>): string {
  const proc = Bun.spawnSync(args, { stdout: "pipe", stderr: "pipe" });
  if (proc.exitCode !== 0) {
    fail(`${args.join(" ")} failed:\n${proc.stderr.toString().trim()}`);
  }
  return proc.stdout.toString().trim();
}

/** Escapes text for HTML content and double-quoted attributes. */
export const esc = (value: unknown): string =>
  String(value).replaceAll(
    /[&<>"]/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c] ?? c,
  );

/** The visible text of an HTML fragment, on one line. */
export const htmlText = (html: string): string =>
  html
    .replaceAll(/<[^>]+>/g, " ")
    .replaceAll("&nbsp;", " ")
    .replaceAll("&amp;", "&")
    .replaceAll(/\s+/g, " ")
    .trim();

/** Width and height of the first video stream of an image or video file. */
export function dimensions(file: string): [number, number] {
  const [w, h] = run([
    "ffprobe",
    "-v",
    "error",
    "-select_streams",
    "v:0",
    "-show_entries",
    "stream=width,height",
    "-of",
    "csv=p=0",
    file,
  ])
    .split(",")
    .map(Number);
  if (!w || !h) {
    fail(`could not read the size of ${file}`);
  }
  return [w, h];
}

/** `<stem>.<ext>` key of a published media name such as `clip.0123456789.mp4`; unhashed names stay as they are. */
export const mediaKey = (name: string): string => name.replace(/\.[0-9a-f]{10}(\.\w+)$/, "$1");

/** The Chromium build the browser scripts drive, so Playwright never downloads one. */
export const CHROMIUM = "/usr/bin/chromium";
