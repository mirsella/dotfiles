---
name: pass
description: Use Proton Pass for saved logins and TOTP codes; use mail for emailed codes.
---

Use the matching saved login automatically. Prefer extension autofill, then `pass-cli`.
On every host `pass-cli` is a wrapper that keeps the session and its file key in
`~/.local/share/proton-pass-cli/fs`, so it works over SSH and from boot services
without a desktop login. Never set `PROTON_PASS_KEY_PROVIDER` or
`PROTON_PASS_SESSION_DIR` yourself. Check `pass-cli info`; if it has no session,
start `pass-cli login` for the user to finish.

- Discover: `vault list --output json`, then `item list --vault-name VAULT --output json`.
- Read: `item view --vault-name VAULT --item-title TITLE --field password`; full JSON uses `item.content.content.Login`.
- `--field` takes the **leaf** name only (`password`, `email`, `title`). Nested paths such as `content.content.Login.password` fail with `Field does not exist` even though they are the JSON keys, and the failed read silently yields an empty password that the site rejects as `The password field is required`.
- Never print a raw `item view --output json` dump, even without `--show-secrets`: it carries cleartext `Login.password`, `totp_uri`, `passkeys` and `extra_fields` (recovery codes). To inspect an item's shape, print key paths plus value **lengths** only, and mask on the full path — a leaf-name filter misses `extra_fields[0].content.Hidden`.
- Secure notes: read only `.item.content.note` from `item view --output json` when the item type is `note`, and pipe it directly to the consumer or load it in the requesting process. API keys stored as notes are not login `password` fields; keep their values out of logs, command arguments, and scratch files.
- TOTP: `item totp --vault-name VAULT --item-title TITLE --output json`, field `totp`.
- Google's 2FA screen lands on *security code from your phone*, where the pass TOTP is rejected with `Wrong number of digits. Try again.` Click **Try another way** → *Get a verification code from the Google Authenticator app* (URL becomes `/v3/signin/challenge/totp`) and the same code is accepted. After success Google interposes a *Make sure you can always sign in* recovery page (`gds.google.com/web/pgc`): press **Cancel** — never add recovery data on the owner's behalf.

Use variables or `pass-cli run -- COMMAND` for credential handoff.

## When valid credentials are rejected

Before rotating, re-reading, or blaming a saved item, check **where** you are
logging in. Multi-tenant SaaS serves each workspace on its own subdomain
(`<workspace>.app.example.com`) and the bare product domain has no tenant:
Inkvoice answers `No tenant in scope`, others silently bounce back to the form.
Test candidate subdomains against an unauthenticated API endpoint — `404 not
found` means no such tenant, `401 unauthorized` means it exists — then open the
login page on the workspace host and retry the same credentials. Comparing
`... --field password | sha256sum` against the value you typed is the fast way
to prove the keystrokes were exact before concluding the credential is bad.

OAuth options on a tenant-less host prove nothing either: "Continue with
Google" can return a callback error such as `?oauth_error=tenant_not_found`
with the account perfectly valid.

## Hermes Camofox fill

Saved credentials may be read in private tools for the owner's requested tasks.
For browser fills, prefer this bridge: it reads the secret command's stdout in
memory and types into the native Camofox input without returning the value.
Use the page's exact HTTPS origin and an input ref from the latest snapshot:

```sh
host-tools browser-secret --origin https://login.example.com --ref e12 -- \
  pass-cli item view --vault-name Personal --item-title TITLE --field password
```

Use it for **split-step logins** too (identifier on one page, password on the next —
Google, Proton, most SSO): the agent-side vault save-prompt only recognises single-page
forms and refuses those with `Open the site's login page first`, so type the identifier
with normal browser tools and fill the password here. Load this skill before touching any
login page — the bridge is the answer and guessing at other fill paths wastes turns.

For TOTP, add `--json-pointer /totp` and use
`pass-cli item totp --vault-name Personal --item-title TITLE --output json`.
If several tabs match the origin, the bridge reports their IDs; select one with
`--tab ID`. It checks the origin again under the native tab lock before filling.
The browser also refuses the fill when the page, or the input's own document, is
no longer on that origin. Use the bridge's successful confirmation as the fill
result. Later text responses replace remembered credential strings with
`[redacted]`; a marker elsewhere does not confirm that the intended field was
filled. After an uncertain result, inspect that field in a fresh text snapshot
before retrying. Screenshots and downloads can expose credentials, so never
screenshot a filled field to check it.
It does not submit the form. Continue with normal browser tools afterward.

Hermes's built-in browser vault is CDP-only and does not support Camofox or Proton
Pass. Use this bridge instead of asking the owner to duplicate saved credentials.
Use the Mail skill for emailed verification codes; ask for human help only when
CAPTCHA, device approval or a hardware key requires it.

### If the bridge rejects a fill

Check for a redirect to a different HTTPS origin, a stale input ref, or more than one matching tab. Retry with the refreshed target. If the bridge remains unavailable, follow the host's authorized native-tool fallback; never stage a password in a file or send it to whichever window has focus. After a native fallback fill, submit without inspecting the filled field: some sites expose even password inputs as plaintext in the accessibility tree.

If the owner must complete a challenge, stop browser activity on that origin while they interact; navigation or reload can reset the challenge. Take a fresh snapshot after they reply and verify the signed-in destination.
