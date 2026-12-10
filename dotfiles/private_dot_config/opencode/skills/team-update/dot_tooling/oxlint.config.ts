import cloudflare from "@cloudflare/oxlint-config";
import { defineConfig } from "oxlint";

// The scripts are command-line tools: printing is their output.
export default defineConfig({
  extends: [cloudflare],
  env: cloudflare.env,
  ignorePatterns: cloudflare.ignorePatterns,
  rules: { "no-console": "off" },
});
