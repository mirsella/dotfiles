---
name: mail
description: "Use Proton Mail to read or search messages and retrieve emailed verification codes. Use the pass skill for saved passwords and TOTP codes."
---

Use `protonmail-cli` (profile `default`; override with `--profile <NAME>`). Most commands accept `--json`.

## CLI reference

- Account: `protonmail-cli whoami`.
- Recent unread: `protonmail-cli messages list --folder inbox --unread --page-size 10 --json`.
- Search: `protonmail-cli messages search --keyword "<words>" --json`, narrowed with `--from`, `--subject`, `--after`/`--before`. Prefer this server-side search over bare `search`, which uses an offline cache requiring `sync` and `index`. `search` has no `--page-size` — only `messages list` does.
- Read: `protonmail-cli messages read <ID>`; add `--format text --body-only` for the body alone. Table-based mail (bank and tax receipts) still comes back as raw HTML, so strip tags before parsing: `... | sed -e 's/<[^>]*>/ /g'`.

If login is needed, get `PROTON_USER`, `PROTON_PASSWORD`, and `PROTON_TOTP` through the pass skill. Let the user handle any CAPTCHA, then continue.

For verification codes, submit the account email authorized for the site, not necessarily the inbox that receives the message. The owner's @voxride.com and secondary Gmail addresses forward to Proton Mail; use the configured Voxride operator address for the dashboard's Cloudflare Access login.

After requesting the code, search for the specific service/domain subject. Search JSON wraps hits in `.messages` and reports `.total`; use the newest matching hit whose timestamp is after the request, not simply the newest historical hit. If none arrives, verify the address used on the form before resending. Read the selected message ID and feed the extracted code directly into the Pass skill's browser bridge; don't print the code unless the owner explicitly asks for it. See [Emailed login codes and links](references/magic-link-login.md).
