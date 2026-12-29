{ lib, buildNpmPackage, fetchurl, nodejs_22, python3, makeWrapper, novnc }:
let
  # fpgen-js verifies the archive and each member again during installation.
  model = fetchurl {
    url = "https://github.com/scrapfly/fingerprint-generator/releases/download/model-2/2026/model-release.zip";
    hash = "sha256-ZTC4MizapOwEKSHI2aA2mg5uAmm6Y2wBpyA+Si8QmTY=";
  };
in
buildNpmPackage {
  pname = "camofox-browser";
  version = "1.20.0";
  src = fetchurl {
    url = "https://github.com/jo-inc/camofox-browser/archive/451114d42ec1677c550a74ece8591c1815ff8616.tar.gz";
    hash = "sha256-s3f+h11gSTLNmUi2nvdWLBMRNaTDY+A8rz7BRhsrQqg=";
  };
  nodejs = nodejs_22;
  npmDepsHash = "sha256-WhRZpLcj+rVmfP4fn35/ihNaf1OBdI1f8ye6e+zpWPs=";
  npmFlags = [ "--omit=dev" "--legacy-peer-deps" "--ignore-scripts" ];
  npmInstallFlags = [ "--omit=dev" ];
  npmRebuildFlags = [ "--ignore-scripts" ];
  nativeBuildInputs = [ python3 makeWrapper ];
  # Keep credential guards as a normal JavaScript diff, without shell quoting.
  patches = [ ./credential-fill.patch ];
  patchFlags = [ "-p1" "--fuzz=0" ];
  env.PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD = "1";
  dontNpmBuild = true;
  buildPhase = ''
    runHook preBuild
    runHook postBuild
  '';
  postPatch = ''
    # Lock only the server dependencies, excluding OpenClaw development tools.
    cp ${./package.json} package.json
    cp ${./package-lock.json} package-lock.json
    cp ${../../hosts/predator/hermes/camofox.config.json} camofox.config.json
    # This pin has no lazy-launch switch and treats TAB_INACTIVITY_MS=0 as
    # five minutes. Keep the compatibility changes small and fail on drift.
    substituteInPlace lib/config.js \
      --replace-fail 'parseInt(process.env.TAB_INACTIVITY_MS) || 300000' \
      'Number.isNaN(parseInt(process.env.TAB_INACTIVITY_MS)) ? 300000 : parseInt(process.env.TAB_INACTIVITY_MS)'
    substituteInPlace server.js \
      --replace-fail '// Pre-warm browser so first request doesn'"'"'t eat a 6-7s cold start' \
      'if (process.env.CAMOFOX_PREWARM !== "false") {' \
      --replace-fail '// Idle self-shutdown removed -- Fly manages machine lifecycle via fly.toml.' \
      '} // The deployment controller owns the cold/idle lifecycle.' \
      --replace-fail '// Per-tab inactivity reaper — close tabs idle for TAB_INACTIVITY_MS' \
      'if (TAB_INACTIVITY_MS > 0) {' \
      --replace-fail '// Orphan page reaper -- force-closes Playwright pages that survived a safePageClose' \
      '} // Registered tabs are retained until the deployment controller stops them.
      // Orphan page reaper -- force-closes Playwright pages that survived a safePageClose' \
      --replace-fail "log('warn', 'xvfb not available, falling back to headless', { error: err.message, attempt });" \
      'throw new Error("Virtual display unavailable; refusing an invisible browser: " + err.message, { cause: err });'
    substituteInPlace plugins/vnc/vnc-watcher.sh \
      --replace-fail 'NOVNC_DIR="/usr/share/novnc"' 'NOVNC_DIR="${novnc}/share/webapps/novnc"'
    # Keep staging files private. Publish only completed downloads in the
    # setgid directory that the agent can read.
    substituteInPlace lib/downloads.js \
      --replace-fail "const DOWNLOAD_ROOT = path.join(os.tmpdir(), 'camofox-downloads');" \
      "const DOWNLOAD_ROOT = process.env.CAMOFOX_DOWNLOADS_DIR || path.join(os.tmpdir(), 'camofox-downloads');" \
      --replace-fail 'path.join(DOWNLOAD_ROOT, `''${downloadId}.staging`)' \
      'path.join(os.tmpdir(), `''${downloadId}.staging`)' \
      --replace-fail 'await fs.chmod(filePath, 0o600);' "" \
      --replace-fail "await fs.writeFile(filePath, raw, { mode: 0o600, flag: 'wx' });" \
      'const handle = await fs.open(filePath, "wx", 0o600);
      try {
        try {
          await handle.writeFile(raw);
        } finally {
          await handle.close();
        }
        await fs.chmod(filePath, 0o640);
      } catch (error) {
        try {
          await fs.rm(filePath, { force: true });
        } catch (cleanup) {
          throw new AggregateError([error, cleanup], "Download failed: " + error.message + "; partial cleanup failed: " + cleanup.message);
        }
        throw error;
      }' \
      --replace-fail 'if (failure) await fs.unlink(artifactPath(downloadId)).catch(() => {});' \
      'if (failure && persisted) await fs.unlink(persisted.filePath);'
    # The native writer reports {persisted:false} instead of throwing on I/O
    # failure. Make the existing export route fail before our idle stop rather
    # than maintaining a second cookie snapshot or a custom checkpoint plugin.
    substituteInPlace plugins/persistence/index.js \
      --replace-fail "await checkpoint(userId, undefined, 'storage_export', storageState);" \
      "const saved = await checkpoint(userId, undefined, 'storage_export', storageState); if (!saved?.persisted) throw new Error('Storage persistence failed');"
    substituteInPlace plugins/vnc/index.js \
      --replace-fail "await events.emitAsync('session:storage:export'," \
      "if (!events.listenerCount('session:storage:export')) throw new Error('Storage persistence plugin unavailable'); await events.emitAsync('session:storage:export',"
    patchShebangs plugins/vnc
  '';
  postBuild = ''
    # Only this native runtime dependency needs a build. Browser installation
    # and unrelated upstream postinstall hooks never run on the target.
    npm rebuild better-sqlite3 --offline --build-from-source --ignore-scripts=false
    # Keep the first browser launch offline, including its fingerprint model.
    node --input-type=module -e '
      import "camoufox";
      import { ensureModel } from "fpgen-js";
      import { readFileSync } from "node:fs";
      await ensureModel({ dir: process.argv[1], fetchImpl: async () => new Response(readFileSync("${model}")) });
    ' "$out/share/fpgen"
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/lib/camofox-browser" "$out/bin"
    cp -r server.js lib plugins package.json camofox.config.json node_modules "$out/lib/camofox-browser/"
    # Every patch must leave parseable JavaScript behind.
    ${nodejs_22}/bin/node --check "$out/lib/camofox-browser/server.js"
    # The guard test asserts the protections are present and still run before
    # the fill they protect, so a silent loss cannot ship.
    ${nodejs_22}/bin/node ${../../tests/camofox-guard-order.mjs} "$out/lib/camofox-browser/server.js"
    # The server imports the MCP cookie parser and tool contracts.
    mkdir -p "$out/lib/camofox-browser/mcp"
    cp -r mcp/lib "$out/lib/camofox-browser/mcp/"
    ${nodejs_22}/bin/node --input-type=module -e \
      'await import(process.argv[1]); await import(process.argv[2]);' \
      "$out/lib/camofox-browser/plugins/persistence/index.js" \
      "$out/lib/camofox-browser/plugins/vnc/index.js"
    ${nodejs_22}/bin/node ${../../tests/camofox-downloads.mjs} \
      "$out/lib/camofox-browser/lib/downloads.js"
    makeWrapper ${nodejs_22}/bin/node "$out/bin/camofox-browser" \
      --set CAMOUFOX_FPGEN_DATA "$out/share/fpgen" \
      --add-flags "$out/lib/camofox-browser/server.js"
    runHook postInstall
  '';
  meta = {
    description = "Pinned Camofox server with private persistence and noVNC";
    platforms = [ "x86_64-linux" ];
    license = lib.licenses.mit;
    mainProgram = "camofox-browser";
  };
}
