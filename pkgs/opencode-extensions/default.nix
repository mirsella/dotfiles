{
  lib,
  stdenvNoCC,
  fetchPnpmDeps,
  pnpmConfigHook,
  pnpm_10,
  nodejs,
  bun,
}:
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "opencode-extensions";
  version = "2.0.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./package.json
      ./pnpm-lock.yaml
      ./pnpm-workspace.yaml
      ./build.mjs
      ./plugins
      ./test
    ];
  };
  nativeBuildInputs = [
    nodejs
    bun
    pnpm_10
    pnpmConfigHook
  ];
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    pnpm = pnpm_10;
    fetcherVersion = 4;
    hash = "sha256-/jHILISDv8vMrqVpCIwmwiQPELU7DQI2TxusVC0s8vo=";
  };
  buildPhase = ''
    runHook preBuild
    bun build.mjs
    runHook postBuild
  '';
  doCheck = true;
  checkPhase = ''
    runHook preCheck
    bun test
    runHook postCheck
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/share/opencode"
    cp -r dist/. "$out/share/opencode/"
    # Load these plugins via immutable native-package paths. Bun otherwise
    # caches the old realpath of the Home Manager plugin-directory symlink.
    mkdir "$out/share/opencode/runtime"
    installPlugin() {
      mv "$out/share/opencode/plugins/$1.js" "$out/share/opencode/runtime/"
      mkdir "$out/share/opencode/$2"
      echo "export { default } from '../runtime/$1.js';" > "$out/share/opencode/$2/server.js"
    }
    installPlugin anthropic-grant-fallback anthropic-grant-fallback
    installPlugin claude-chat-continuity claude-chat-continuity
    installPlugin compact-skill-catalog compact-skill-catalog
    installPlugin local-models local-models
    installPlugin mcp-on-demand mcp-on-demand
    installPlugin no-temp-dir-advice no-temp-dir-advice
    installPlugin opencode-limit-retry limit-retry
    installPlugin t3-review-reuse t3-review-reuse
    installPlugin t3-tool-filter t3-tool-filter
    runHook postInstall
  '';
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    bun -e 'for (const file of new Bun.Glob("{plugins/*.js,*/server.js}").scanSync(process.argv[1])) {
      const plugin = await import(`''${process.argv[1]}/''${file}`);
      if (Object.keys(plugin).length !== 1 || typeof plugin.default?.id !== "string" || typeof plugin.default?.setup !== "function") {
        throw new Error(`Invalid plugin exports: ''${file}`);
      }
    }' "$out/share/opencode"
    runHook postInstallCheck
  '';
  meta = {
    description = "Local OpenCode server and TUI extensions";
    platforms = lib.platforms.linux;
  };
})
