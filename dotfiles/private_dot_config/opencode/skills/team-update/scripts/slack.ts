// Schedules the Slack post for today, replacing an earlier scheduled post for the same page.
// Usage: bun slack.ts CHANNEL_ID HH:MM < post.txt
// The token comes from $SLACK_TOKEN, or else the Slack MCP's credential file.
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { fail } from "./lib.ts";

const [channel, time] = process.argv.slice(2);
const hm = /^(\d{1,2}):(\d{2})$/.exec(time ?? "");
if (!channel || !hm) {
  fail("usage: bun slack.ts CHANNEL_ID HH:MM < post.txt");
}

const text = (await Bun.stdin.text()).trim();
const page = /https:\/\/\S+/.exec(text)?.[0];
if (!page) {
  fail("the post on stdin needs the page link");
}

const at = new Date();
at.setHours(Number(hm[1]), Number(hm[2]), 0, 0);
const postAt = Math.floor(at.getTime() / 1000);
if (at.getTime() < Date.now() + 60_000) {
  fail(`${time} has already passed; send the post another way`);
}

const token =
  process.env.SLACK_TOKEN ?? readFileSync(`${homedir()}/.config/agent-mcp/credentials/slack`, "utf8").trim();

interface Scheduled {
  id: string;
  text?: string;
}
interface SlackReply {
  ok: boolean;
  error?: string;
  scheduled_message_id?: string;
  scheduled_messages?: Array<Scheduled>;
}

function isReply(value: unknown): value is SlackReply {
  return typeof value === "object" && value !== null && "ok" in value;
}

interface SlackRequest {
  channel: string;
  text?: string;
  post_at?: number;
  unfurl_links?: boolean;
  scheduled_message_id?: string;
}

async function slack(method: string, body: SlackRequest): Promise<SlackReply> {
  const response = await fetch(`https://slack.com/api/${method}`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json; charset=utf-8" },
    body: JSON.stringify(body),
  });
  const reply: unknown = await response.json();
  if (!isReply(reply) || !reply.ok) {
    fail(`${method} failed: ${isReply(reply) ? reply.error : response.status}`);
  }
  return reply;
}

const { scheduled_messages: pending = [] } = await slack("chat.scheduledMessages.list", { channel });
for (const old of pending.filter((m) => m.text?.includes(page))) {
  await slack("chat.deleteScheduledMessage", { channel, scheduled_message_id: old.id });
  console.log(`replaced the earlier scheduled post ${old.id}`);
}

const { scheduled_message_id: id } = await slack("chat.scheduleMessage", {
  channel,
  text,
  post_at: postAt,
  unfurl_links: true,
});
console.log(`scheduled ${id} in ${channel} for ${at.toString()}`);
