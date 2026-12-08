{
  fetchFromGitHub,
  fetchPnpmDeps,
  nodejs_22,
  pnpmConfigHook,
  pnpm_10,
  stdenvNoCC,
}:

stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "mcp-remote";
  version = "0.17.2";
  src = fetchFromGitHub {
    owner = "geelen";
    repo = "mcp-remote";
    tag = "v${finalAttrs.version}";
    hash = "sha256-dcJzBgwo1EUTPcrCPgyAdZLjGTkO97l3AgfZzDahxl8=";
  };
  nativeBuildInputs = [ nodejs_22 pnpm_10 pnpmConfigHook ];
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    pnpm = pnpm_10;
    fetcherVersion = 4;
    hash = "sha256-/Gjd1zDlV134k5wLqVkfiwyjrk0bbOXWDyvN5NUBOPc=";
  };
  env.HUSKY = "0";
  postPatch = ''
    cp ${./compact-guidance.ts} src/lib/compact-guidance.ts
    cp ${./compact-guidance.test.ts} src/lib/compact-guidance.test.ts
    cp ${./approval-choice.ts} src/lib/approval-choice.ts
    cp ${./approval-choice.test.ts} src/lib/approval-choice.test.ts
    substituteInPlace src/proxy.ts \
      --replace-fail "import { EventEmitter } from 'events'" \
        "import { EventEmitter } from 'events'
    import { compactGuidance } from './lib/compact-guidance'
    import { approvalChoice } from './lib/approval-choice'" \
      --replace-fail '    await localTransport.start()' \
        '    if (process.env.MCP_REMOTE_COMPACT_GUIDANCE) {
          compactGuidance(localTransport, process.env.MCP_REMOTE_COMPACT_GUIDANCE)
        }
        if (process.env.MCP_REMOTE_APPROVAL_CHOICE) {
          approvalChoice(localTransport, process.env.MCP_REMOTE_APPROVAL_CHOICE)
        }
        await localTransport.start()'

    # Seed Google OAuth from the shared refresh credential. Let the bridge's
    # normal refresh coordination and token cache handle subsequent requests.
    substituteInPlace src/lib/node-oauth-client-provider.ts \
      --replace-fail '    // A fresh process reads its tokens' \
      '    const seedFile = process.env.MCP_REMOTE_REFRESH_SEED
    if (!tokens && seedFile) {
      const { readFile } = await import("node:fs/promises")
      const seed = z.object({ refresh_token: z.string().min(1) }).parse(
        JSON.parse(await readFile(seedFile, "utf8")),
      )
      const refreshed = await this.refreshTokens(seed.refresh_token)
      if (!refreshed) throw new Error("Could not refresh the shared Google OAuth credential")
      return this.asBearerTokens(refreshed)
    }

    // A fresh process reads its tokens'
    substituteInPlace src/lib/node-oauth-client-provider.ts \
      --replace-fail '  async redirectToAuthorization(authorizationUrl: URL): Promise<void> {' \
      '  async redirectToAuthorization(authorizationUrl: URL): Promise<void> {
    if (process.env.MCP_REMOTE_REFRESH_SEED) {
      throw new Error("Google OAuth requires reauthorization; update the shared SOPS credential")
    }'
  '';
  buildPhase = ''
    runHook preBuild
    pnpm run build
    runHook postBuild
  '';
  doCheck = true;
  checkPhase = ''
    runHook preCheck
    pnpm exec vitest run src/lib/compact-guidance.test.ts src/lib/approval-choice.test.ts
    runHook postCheck
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/lib/mcp-remote"
    cp -r dist node_modules package.json "$out/lib/mcp-remote/"
    for pair in mcp-remote:proxy mcp-remote-client:client; do
      cat > "$out/bin/''${pair%:*}" <<EOF
    #!${stdenvNoCC.shell}
    exec ${nodejs_22}/bin/node "$out/lib/mcp-remote/dist/''${pair#*:}.js" "\$@"
    EOF
      chmod +x "$out/bin/''${pair%:*}"
    done
    runHook postInstall
  '';
  meta = {
    description = "Local stdio bridge for remote MCP servers";
    homepage = "https://github.com/geelen/mcp-remote";
    mainProgram = "mcp-remote";
  };
})
