# Emailed login codes and links

## One-time code

1. Request the code using the identity authorized for that site. On a Cloudflare Access gate, confirm the destination shown on the verification page.
2. Query `protonmail-cli messages search --subject '<service and target domain>' --after YYYY-MM-DD --json`. Use `.messages[]` to select the newest matching ID and verify its timestamp against the request; `--after` only narrows the search by date.
3. Use a fresh code-input ref and the exact HTTPS origin of the verification page, which may be the identity provider rather than the destination app. Run the bridge with a command that reads the selected message and emits only the code. For a known six-digit format:

   ```sh
   host-tools browser-secret --origin https://access.example.com --ref e1 -- \
     bash -o pipefail -c 'protonmail-cli messages read "$1" --format text --body-only | python3 -c "import re,sys; xs=set(re.findall(r\"(?<![\\w\\d])\\d{6}(?![\\w\\d])\",sys.stdin.read())); assert len(xs)==1, \"ambiguous login code\"; print(xs.pop())"' bash "$MESSAGE_ID"
   ```

   If extraction is ambiguous, narrow it to the message's code marker; don't guess between tokens.
4. Click Verify and confirm the protected app loaded; a successful fill alone doesn't establish a session.

## Magic-link login

For passwordless services that email a sign-in link (e.g. Healthchecks.io
`/accounts/login/`), the code-only flow does not apply — extract the URL.

## Procedure

1. In the browser, submit the owner's email on the service login page to
   trigger the magic-link email.
2. Find the newest matching message:
   `protonmail-cli messages search --subject '<service>' --json`, then select the newest matching ID from `.messages` and verify it was sent after the request. Prefer server-side `messages search` over the offline cache.
3. Read it: `protonmail-cli messages read <ID>`. The body is HTML — grep for
   `href="..."` and dedupe (`grep -oE 'href="[^"]+"' | sort -u`). The login
   URL is the long token link (Healthchecks: `/accounts/check_token/.../`);
   ignore homepage/docs links.
4. Open the token URL with `browser_navigate`. A successful login lands on the
   account dashboard (Healthchecks: `My Projects` list), no password typed.
5. Never print the token URL or message body into chat beyond what is needed;
   report only the resulting state.

## Pitfalls

- Grep the raw HTML for `href`, do not look for a plaintext code — magic-link
  messages contain no code, so code-extraction comes back empty by design.
- The newest message wins: request the link first, then search, otherwise a
  stale token from an earlier session is used and the login silently lands
  nowhere.

## Healthchecks.io status notes (post-login verification example)

- The checks list view shows status as icon color only (green check = Up,
  amber `!` = Late, red = Down, grey = Paused, blue = New) with no Up/Late
  text — use `browser_vision` on the list or open the check `details/` page,
  which states `This check is late/down` in text.
- A `* * * * *` cron check that pings near the minute boundary renders Late
  between the boundary and the ping even when healthy — confirm real outages
  in the Events table (`Status: up -> down` / `down -> up` rows), not the
  list icon, before reporting downtime.
