# Bulk-unsubscribe from spam newsletters

For "unsubscribe from all X mails in spam" requests. One tokenized link per sender/list usually covers every message from that sender — no need to repeat per message.

## Procedure

1. Scope the senders: list the spam folder and group by `Sender.Address` with counts, so one action covers each group.
2. Per sender, read one raw message: `protonmail-cli messages read --format raw <ID>`.
3. Extract the unsubscribe URL from the raw HTML — grep for links, not plaintext:
   `grep -oiE 'https?://[^"'<> ]+' | sort -u`, then keep the unsubscribe / list-unsubscribe / `List-Unsubscribe` header candidate. Decode `&amp;` to `&` before opening; a truncated copy-paste invalidates the token.
4. Open the URL with `browser_navigate` and complete the page flow:
   - listmonk (`evalsignal.xyz`-style): check "Unsubscribe from all future e-mails" then click Unsubscribe; success reads "You have unsubscribed successfully."
   - Klaviyo (`manage.kmail-lists.com`): email is prefilled, click Unsubscribe; success reads "We'll miss you."
   - Simple confirm (Transavia-style): single click; success reads "You have been unsubscribed".
5. Snapshot after each click to confirm the success text; report sender + success line only, never the token URL.
6. Leave the old mails in place unless the user asked to purge them.

## Pitfalls

- Grep the raw HTML for the `href` — the unsubscribe URL lives behind link-wrapping (SendGrid `ct.sendgrid.net/ls/click`, Klaviyo) and never appears as plaintext.
- Clicking a tracked unsubscribe link confirms the address is live to the sender — expected, but state it when the sender uses a click-tracker.
- One send may use several lists with separate tokens (different `m=`/`r=` params per message) — when counts per sender stay high after one success, extract the link from a second message of the same sender and repeat.
