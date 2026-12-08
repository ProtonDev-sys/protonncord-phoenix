#!/usr/bin/env node
// The live check `cargo xtask live-mcp` runs: it starts the tool server the
// plugin wrote and uses it over MCP as an AI tool would, in the one test
// conversation it finds by name. It prints counts and outcomes only: never
// a name, an ID, or what anyone wrote.

import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { deflateSync } from "node:zlib";

const folder = process.env.PROTONNCORD_DISCORD_MCP_DIR;
const wanted = process.env.PROTONCORD_LIVE_CONVERSATION;
if (!folder || !wanted) {
    console.error("PROTONNCORD_DISCORD_MCP_DIR and PROTONCORD_LIVE_CONVERSATION must be set; run this through cargo xtask live-mcp");
    process.exit(2);
}

const server = spawn(process.execPath, [join(folder, "server.mjs")], { stdio: ["pipe", "pipe", "inherit"] });
const waiting = new Map();
createInterface({ input: server.stdout }).on("line", line => {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
    waiting.delete(message.id);
});
let next = 1;
const rpc = (method, params) => new Promise((resolve, reject) => {
    const id = next++;
    const timer = setTimeout(() => reject(new Error(`${method} got no answer in 6 minutes`)), 360_000);
    waiting.set(id, message => { clearTimeout(timer); message.error ? reject(new Error(message.error.message)) : resolve(message.result); });
    server.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
});

/** Calls a tool; its structured answer, or an Error holding what it said. */
async function call(name, args = {}) {
    const result = await rpc("tools/call", { name, arguments: args });
    if (result.isError) throw new Error(result.content?.[0]?.text ?? "the tool failed");
    return Object.assign(result.structuredContent ?? {}, { parts: result.content });
}

const refusedBy = async (what, name, args) => {
    try { await call(name, args); }
    catch (error) { if (error.message.includes(what)) return true; throw new Error(`${name} failed, but not for "${what}": ${error.message.slice(0, 200)}`); }
    return false;
};

function check(passed, what) {
    if (!passed) throw new Error(what);
    console.log(`  ok  ${what}`);
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** A small PNG of one colour, to send and read back. */
function png() {
    const chunk = (type, data) => {
        const body = Buffer.concat([Buffer.from(type), data]);
        let crc = ~0;
        for (const byte of body) { crc ^= byte; for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1)); }
        const [length, sum] = [Buffer.alloc(4), Buffer.alloc(4)];
        length.writeUInt32BE(data.length);
        sum.writeUInt32BE(~crc >>> 0);
        return Buffer.concat([length, body, sum]);
    };
    const header = Buffer.alloc(13);
    header.writeUInt32BE(16, 0); header.writeUInt32BE(16, 4); header.set([8, 2, 0, 0, 0], 8);
    const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(48, 0x5a)]);
    return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", header), chunk("IDAT", deflateSync(Buffer.concat(Array(16).fill(row)))), chunk("IEND", Buffer.alloc(0))]);
}

async function run() {
    const hello = await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "live-check", version: "1" } });
    const { tools } = await rpc("tools/list", {});
    check(hello.serverInfo?.name === "discord-mcp" && tools.length >= 90, `the server answers MCP with ${tools.length} tools`);

    // Discord signs in a little after the plugin starts.
    let status;
    for (let attempt = 0; attempt < 60; attempt++) {
        status = await call("discord_connection_status").catch(() => undefined);
        if (status?.signed_in) break;
        await sleep(2000);
    }
    check(status?.signed_in === true && status.allowed?.read === true && status.allowed?.friends === false && status.allowed?.pings === false, "Discord is signed in; the switches are at their defaults");

    const me = await call("discord_get_me");
    check(/^\d+$/.test(me.id ?? "") && !("email" in me) && !("phone" in me), "the account is named, without its email or phone number");
    const whole = await call("discord_api_request", { path: "/users/@me" });
    check(whole.status === 200 && whole.body?.id === me.id && !("email" in whole.body) && !("phone" in whole.body) && !("token" in whole.body), "a raw request for the account carries no email, phone number or token");

    const servers = (await call("discord_list_servers")).servers;
    check(Array.isArray(servers), `${servers.length} servers are listed`);
    const bar = await call("discord_list_server_folders");
    const inBar = bar.server_bar.flatMap(entry => (entry.kind === "folder" ? entry.servers : [entry]));
    const known = new Set(servers.map(one => one.id));
    check(bar.can_change === true && inBar.length === servers.length && inBar.every(one => known.has(one.id)),
        `the server bar is read: ${bar.server_bar.filter(entry => entry.kind === "folder").length} folders, every server in it once`);
    if (servers.length) {
        const channels = await call("discord_list_server_channels", { server_id: servers[0].id });
        check(Array.isArray(channels.categories), "a server's channels are listed");
    }
    const friends = (await call("discord_list_friends", { kind: "all" })).people;
    check(Array.isArray(friends), `${friends.length} friends, requests and blocks are listed`);

    const dms = (await call("discord_list_dms", { limit: 500 })).conversations;
    const found = dms.filter(dm => dm.type === "dm" && dm.recipients?.some(user => user.name === wanted || user.username === wanted.toLowerCase()));
    check(found.length === 1, `the test conversation is found by name among ${dms.length} DMs`);
    const channel = found[0].id;

    const read = (await call("discord_read_messages", { channel_id: channel, limit: 5 })).messages;
    check(Array.isArray(read) && read.every(message => message.id && message.author?.id), `the conversation's newest ${read.length} messages are read`);

    // What is off is refused, and says which switch.
    check(await refusedBy("Friends and DMs", "discord_open_dm", { user_id: me.id }), "opening a DM is refused while Friends and DMs is off");
    check(await refusedBy("Anything else", "discord_api_request", { method: "PATCH", path: "/users/@me", body: {} }), "changing the profile is refused while Anything else is off");
    check(await refusedBy("Join and leave servers", "discord_leave_server", { server_id: "100000000000000000" }), "leaving a server is refused while that switch is off");

    const stamp = `mcp check ${Date.now()}`;
    const subscription = (await call("discord_subscribe_channel", { channel_id: channel, include_own: true })).subscription;
    check(typeof subscription === "string", "a subscription to the conversation is open");
    const scratch = await mkdtemp(join(tmpdir(), "protonncord-mcp-"));
    let sent;
    try {
        const picture = join(scratch, "check.png");
        await writeFile(picture, png());
        sent = await call("discord_send_message", { channel_id: channel, content: stamp, files: [picture] });
        check(sent.id && sent.content === stamp && sent.attachments?.length === 1,
            `a message with a file is sent (text ${sent.content === stamp ? "as written" : `${JSON.stringify(sent.content)}, not as written`}, ${sent.attachments?.length ?? 0} file, kind ${sent.type})`);

        const heard = await call("discord_wait_for_message", { subscription_id: subscription, timeout_seconds: 30 });
        check(heard.events.some(event => event.event === "message_create" && event.message?.id === sent.id), "it arrives as an event on the subscription");

        const edited = await call("discord_edit_message", { channel_id: channel, message_id: sent.id, content: `${stamp} edited` });
        check(edited.content === `${stamp} edited`, "it is edited");
        await call("discord_add_reaction", { channel_id: channel, message_id: sent.id, emoji: "\u{1F44D}" });
        const now = await call("discord_get_message", { channel_id: channel, message_id: sent.id });
        check(now.edited && now.reactions?.some(reaction => reaction.mine && reaction.count === 1), "it is read back edited, with the reaction");
        const reacted = (await call("discord_list_reactions", { channel_id: channel, message_id: sent.id, emoji: "\u{1F44D}" })).users;
        check(reacted.length === 1 && reacted[0].id === me.id, "the reaction is the account's");
        await call("discord_remove_reaction", { channel_id: channel, message_id: sent.id, emoji: "\u{1F44D}" });

        const fetched = await call("discord_download_attachment", { channel_id: channel, message_id: sent.id });
        const same = (await readFile(fetched.download.path)).equals(png());
        await rm(fetched.download.path, { force: true });
        check(same && fetched.parts.some(part => part.type === "image"), "its file is downloaded back, the same bytes, and shown as an image");

        const context = (await call("discord_get_message_context", { channel_id: channel, message_id: sent.id, limit: 5 })).messages;
        check(context.some(message => message.id === sent.id), "it is read with the messages around it");
        const many = await call("discord_bulk_read_messages", { channel_id: channel, limit: 120 });
        check(many.count >= 1 && many.messages[many.messages.length - 1].id === sent.id, `${many.count} messages are read in pages, oldest first`);
    } finally {
        if (sent?.id) {
            await call("discord_delete_own_message", { channel_id: channel, message_id: sent.id });
            const gone = await call("discord_get_message", { channel_id: channel, message_id: sent.id }).then(() => false, () => true);
            check(gone, "it is deleted");
        }
        await rm(scratch, { recursive: true, force: true });
    }
    const ended = await call("discord_unsubscribe", { subscription_id: subscription });
    const left = (await call("discord_list_subscriptions")).subscriptions;
    check(ended.removed === 1 && left.length === 0, "the subscription is ended");

    // Search lags a new message; only that Discord answers is checked.
    const searched = await call("discord_search_messages", { channel_id: channel, content: "mcp check", limit: 5 }).catch(error => ({ error: error.message }));
    check(!searched.error || /index/i.test(searched.error), searched.error ? "search answered that it is still indexing" : `search answered with ${searched.total} matches`);

    const open = await call("discord_get_open_channel");
    check("open" in open, "what the window shows is told");

    // The rest of what only reads, each asked once. Discord changes these
    // routes now and then: one that fails is listed, and fails the check.
    const other = found[0].recipients[0].id;
    const reads = [
        ["discord_get_channel", { channel_id: channel }],
        ["discord_list_conversation_members", { channel_id: channel }],
        ["discord_list_pins", { channel_id: channel }],
        ["discord_get_user", { user_id: other }],
        ["discord_get_note", { user_id: other }],
        ["discord_get_mentions", { limit: 1 }],
        ["discord_list_commands", { channel_id: channel, limit: 1 }],
        ["discord_api_request", { path: "/users/@me/settings" }],
    ];
    const server = servers[0]?.id;
    if (server) {
        const listed = await call("discord_list_server_channels", { server_id: server });
        const first = [...listed.uncategorised, ...listed.categories.flatMap(category => category.channels)].find(one => one.type === "text");
        reads.push(["discord_get_server", { server_id: server }], ["discord_list_server_roles", { server_id: server }], ["discord_list_server_emojis", { server_id: server }],
            ["discord_list_server_members", { server_id: server, limit: 5 }], ["discord_get_member", { server_id: server, user_id: me.id }], ["discord_list_server_events", { server_id: server }]);
        if (first) reads.push(["discord_list_threads", { channel_id: first.id, limit: 1 }], ["discord_read_messages", { channel_id: first.id, limit: 1 }]);
    }
    const failed = [];
    for (const [name, args] of reads) {
        const outcome = await call(name, args).then(answer => (answer.status >= 400 ? `HTTP ${answer.status}` : undefined), error => error.message.replace(/\d{15,20}/g, "<id>").slice(0, 160));
        if (outcome) failed.push(`${name}: ${outcome}`);
    }
    for (const line of failed) console.log(`  --  ${line}`);
    check(failed.length === 0, `${reads.length} more reading tools answer`);
}

run().then(
    () => { console.log("The tool server did everything asked of it."); server.kill(); process.exit(0); },
    error => { console.error(`error: ${String(error.message).replace(/\d{15,20}/g, "<id>")}`); server.kill(); process.exit(1); },
);
