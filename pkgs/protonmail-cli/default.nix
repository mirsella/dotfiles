{ lib, rustPlatform, fetchgit, sqlite }:
rustPlatform.buildRustPackage {
  pname = "protonmail-cli";
  version = "0.2.0-unstable-2026-11-22";
  src = fetchgit {
    url = "https://github.com/filippofinke/protonmail-rs";
    rev = "2792bd898b3517c084c2834a385c3355ec9d6402";
    hash = "sha256-ApUJ6H3UA/LBxQtwPHb2G65iz6xN9NZY3946VLPz4mQ=";
  };
  cargoHash = "sha256-0AQYPUCgeWfWpKceQ0VegEmja8WJu5j1NjTA1/hNjb4=";
  # Only the CLI, not the MCP server.
  cargoBuildFlags = [ "--bin" "protonmail-cli" ];
  # rusqlite links the system libsqlite3; newer nixos-unstable no longer puts
  # it on the linker path implicitly.
  buildInputs = [ sqlite ];
  doCheck = false; # tests hit the live Proton API and need credentials
  # Unmerged upstream PR #3 (HV/CAPTCHA + TOTP login flow). Code-only hunks;
  # CHANGELOG/README/docs hunks excluded. Drop when merged upstream.
  patches = [ ./pr-3-auth-hv.patch ];
  # proton-crypto pins proton-rpgp/proton-srp to Proton's own registry, which
  # buildRustPackage's offline vendor cannot see. Both crates are published on
  # crates.io at the locked versions, so redirect them there.
  postPatch = ''
    cat >> Cargo.toml <<EOF

    [patch."sparse+https://rust-registry.proton.me/index/"]
    proton-rpgp = { version = "=0.3.1" }
    proton-srp = { version = "=0.8.2" }
    gopenpgp-sys = { version = "=0.3.7" }
    EOF
  '';

  meta = {
    description = "Unofficial Proton Mail CLI client written in Rust";
    homepage = "https://github.com/filippofinke/protonmail-rs";
    license = lib.licenses.mit;
    mainProgram = "protonmail-cli";
  };
}
