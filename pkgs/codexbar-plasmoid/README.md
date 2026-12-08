# Local widget patches

`api-credit-rows.patch` adds an opt-in read-only billing row inside the existing
Claude card: the active subscription API-credit tranche reported by CodexBar's
Claude Platform source, with dollars used/total, remaining and expiry. Purchased
credit and local Claude token estimates are never treated as promotional credit.
It does not enable new provider cards, alter subscription usage, make inference
requests, or change billing settings.

Enable **Claude API credit row inside the Claude card** in General settings; the
repository's Plasma template enables it. Data is fetched using existing CLI probe
scheduling and deduplication. The API-only source does not generate subscription
notifications or panel meters.

The row needs CodexBar CLI 0.84.0: 0.85.0 segfaults on
`usage --provider claudeplatform`, so `pkgs/codexbar-cli` pins 0.84.0 and the
`~/.local/bin/codexbar` launcher uses it on every host, including Arch.

## Credentials

Credentials stay in CodexBar's private configuration, not the widget, patch,
Plasma settings or Nix store. Subscription credentials remain unchanged.

```sh
# Linux: pipe the platform.claude.com Cookie header securely, never via argv.
codexbar config login --provider claudeplatform --stdin --json
codexbar config disable --provider claudeplatform
```

Claude Console sessions can expire and require signing in again. The widget
never extracts browser cookies.

### Encrypted shared configuration

The complete shared configuration is encrypted as `config_json` in
`secrets/codexbar.yaml`, using the repository's existing age recipients. Home
Manager/SOPS installs its private restore copy at
`~/.config/codexbar/shared-config.json` (0600) on both workstations. No plaintext
configuration enters Git or the Nix store.

The live `~/.config/codexbar/config.json` remains a regular writable 0600 file:
CodexBar atomically replaces it when saving settings, so it must not be a SOPS
symlink. Existing live settings are never overwritten automatically. To restore
the snapshot, explicitly replace the live file while holding CodexBar's lock:

```sh
flock ~/.config/codexbar/config.json.lock sh -c '
  set -e
  cd ~/.config/codexbar
  install -m 600 shared-config.json config.json.restore
  mv config.json.restore config.json
'
```

After changing settings or refreshing an expired cookie, deliberately update the
encrypted snapshot before sharing it. With SOPS decryption configured, capture
without displaying or writing an extra plaintext copy:

```sh
jq --null-input --rawfile config ~/.config/codexbar/config.json '$config' |
  sops set --value-stdin secrets/codexbar.yaml '["config_json"]'
```

Commit only the encrypted YAML, then rebuild and restart `sops-nix.service` on
the other workstation to refresh its restore copy. Restoring it remains explicit.

## Data and validation

Missing, expired, stale, malformed or incomplete billing data shows **Unavailable**,
never an invented zero. This display is not a financial enforcement mechanism.

The package runs all upstream JavaScript tests plus the billing-row regressions
after applying the three patches. Reload the widget or log out/in after updating;
the build does not restart Plasma automatically.
