// Tests of the tool server against a stand-in for the plugin: no Discord,
// no ProtonnCord. Run with `node --test native/plugins/discord-mcp`.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import * as server from "./server.mjs";

const SECRET = "s".repeat(64);
let folder;
let stop = false;
/** What the stand-in plugin was asked, and how it answers. */
let asked = [];
let answer = () => ({ status: 200, body: {} });

async function plugin() {
    const requests = join(folder, "requests");
    while (!stop) {
        for (const name of (await readdir(requests).catch(() => [])).filter(name => name.endsWith(".json")).sort()) {
            const request = JSON.parse(await readFile(join(requests, name), "utf8"));
            await rm(join(requests, name));
            asked.push(request);
            let reply;
            try { reply = { id: request.id, ok: true, result: await answer(request.tool, request.arguments, request) }; }
            catch (error) { reply = { id: request.id, ok: false, error: error.message }; }
            if (reply.result === "never") continue;
            await writeFile(join(folder, "responses", `${request.id}.json`), JSON.stringify(reply));
        }
        await new Promise(resolve => setTimeout(resolve, 5));
    }
}

before(async () => {
    folder = await mkdtemp(join(tmpdir(), "protonncord-mcp-test-"));
    await mkdir(join(folder, "requests"));
    await mkdir(join(folder, "responses"));
    await writeFile(join(folder, "config.json"), JSON.stringify({ schemaVersion: 2, secret: SECRET }));
    process.env.PROTONNCORD_DISCORD_MCP_DIR = folder;
    void plugin();
});
after(async () => {
    stop = true;
    await new Promise(resolve => setTimeout(resolve, 20));
    await rm(folder, { recursive: true, force: true });
});

/** Answers API requests from a table of `METHOD path` to a body or a function. */
function discordIs(routes) {
    asked = [];
    answer = (tool, args) => {
        if (tool !== "api") throw new Error(`unexpected ${tool}`);
        const [path] = args.path.split("?");
        const route = routes[`${args.method} ${path}`];
        if (route === undefined) return { status: 404, body: { message: "Unknown", code: 10003 } };
        const body = typeof route === "function" ? route(args, new URLSearchParams(args.path.split("?")[1] ?? "")) : route;
        return body?.status ? body : { status: 200, body };
    };
}

const result = async (name, args) => (await server.callTool(name, args)).structuredContent;
const apiCalls = () => asked.filter(request => request.tool === "api").map(request => request.arguments);

test("every tool is described and takes an object", () => {
    assert.ok(server.TOOLS.length >= 90);
    const names = new Set();
    for (const tool of server.TOOLS) {
        assert.match(tool.name, /^discord_[a-z_]+$/);
        assert.ok(!names.has(tool.name), `${tool.name} twice`);
        names.add(tool.name);
        assert.ok(tool.description.length > 20, tool.name);
        assert.equal(tool.inputSchema.type, "object");
        assert.equal(tool.inputSchema.additionalProperties, false);
        for (const required of tool.inputSchema.required) assert.ok(required in tool.inputSchema.properties, `${tool.name} requires ${required}`);
        for (const [key, schema] of Object.entries(tool.inputSchema.properties)) assert.ok(schema && typeof schema === "object", `${tool.name}.${key}`);
    }
    // The tools the first DiscordMCP had keep their names.
    for (const old of ["discord_connection_status", "discord_list_servers", "discord_list_server_folders", "discord_list_server_activity", "discord_create_server_folder",
        "discord_rename_server_folder", "discord_delete_server_folder", "discord_move_servers", "discord_reorder_server_folder", "discord_list_server_channels", "discord_list_dms",
        "discord_read_messages", "discord_bulk_read_messages", "discord_search_messages", "discord_get_message", "discord_download_attachment", "discord_send_message",
        "discord_delete_own_message", "discord_subscribe_channel", "discord_wait_for_message", "discord_list_subscriptions", "discord_unsubscribe_channel"]) {
        assert.ok(names.has(old), old);
    }
});

test("a request carries the secret and is answered once", async () => {
    asked = [];
    answer = tool => ({ plugin: "0.4.0", signed_in: false, allowed: {}, tool });
    const status = await server.bridge("status");
    assert.equal(status.tool, "status");
    assert.equal(asked.length, 1);
    assert.equal(asked[0].secret, SECRET);
    assert.match(asked[0].id, /^[0-9a-f-]{36}$/);
    assert.ok(Math.abs(asked[0].createdAt - Date.now()) < 5000);
    assert.deepEqual(await readdir(join(folder, "responses")), []);
    assert.deepEqual(await readdir(join(folder, "requests")), []);
});

test("a refusal is the tool's error, and silence is explained", async () => {
    answer = () => { throw new Error("The user has \"Send messages\" switched off"); };
    await assert.rejects(server.bridge("api", {}), /Send messages/);
    answer = () => "never";
    await assert.rejects(server.bridge("status", {}, 150), /not running/);
    assert.deepEqual(await readdir(join(folder, "requests")), []);
});

test("what Discord refuses is said with its reason", async () => {
    discordIs({ "GET /channels/5": { status: 403, body: { message: "Missing Access", code: 50001 } }, "POST /invites/abc": { status: 400, body: { captcha_key: ["captcha-required"] } } });
    await assert.rejects(server.discord("GET", "/channels/5"), /HTTP 403.*Missing Access.*50001/);
    await assert.rejects(server.discord("POST", "/invites/abc", { body: {} }), /captcha/);
    await assert.rejects(server.discord("GET", "/nothing"), /HTTP 404/);
});

test("a message is shaped for reading", () => {
    const shaped = server.shapeMessage({
        id: "1000000000000000000", channel_id: "5", type: 19, content: "hello", timestamp: "2025-01-02T03:04:05+00:00", edited_timestamp: null, pinned: false, flags: 4096,
        author: { id: "7", username: "ann", global_name: "Ann" }, mention_everyone: false, mentions: [], mention_roles: [],
        attachments: [{ id: "9", filename: "SPOILER_a.png", size: 10, url: "https://cdn.discordapp.com/a.png", content_type: "image/png" }],
        reactions: [{ emoji: { id: null, name: "\u{1F44D}" }, count: 2, me: true }, { emoji: { id: "33", name: "party" }, count: 1, me: false }],
        message_reference: { message_id: "8", channel_id: "5" }, referenced_message: { author: { id: "6", username: "bo" }, content: "x".repeat(400) },
        poll: { question: { text: "Tea?" }, answers: [{ answer_id: 1, poll_media: { text: "Yes" } }, { answer_id: 2, poll_media: { text: "No" } }], allow_multiselect: false, results: { answer_counts: [{ id: 1, count: 3, me_voted: true }] } },
    });
    assert.deepEqual(shaped.author, { id: "7", name: "Ann", username: "ann" });
    assert.equal(shaped.type, "reply");
    assert.equal(shaped.silent, true);
    assert.equal(shaped.pinned, undefined);
    assert.deepEqual(shaped.reactions, [{ emoji: "\u{1F44D}", count: 2, mine: true }, { emoji: "party:33", count: 1 }]);
    assert.equal(shaped.reply_to.message_id, "8");
    assert.equal(shaped.reply_to.content.length, 300);
    assert.equal(shaped.attachments[0].spoiler, true);
    assert.deepEqual(shaped.poll.answers, [{ id: 1, text: "Yes", votes: 3, voted: true }, { id: 2, text: "No", votes: 0 }]);
    const forwarded = server.shapeMessage({ id: "2", channel_id: "5", type: 0, content: "", message_reference: { type: 1, channel_id: "4", message_id: "3" }, message_snapshots: [{ message: { content: "passed on" } }] });
    assert.equal(forwarded.reply_to, undefined);
    assert.deepEqual(forwarded.forwarded, [{ from_channel_id: "4", from_message_id: "3", content: "passed on" }]);
});

test("ids, dates and emojis are written as Discord takes them", () => {
    assert.equal(server.snowflakeTime("175928847299117063"), "2016-04-30T11:18:25.796Z");
    assert.equal(BigInt(server.snowflakeAt("2016-04-30T11:18:25.796Z")) >> 22n, 175928847299117063n >> 22n);
    assert.throws(() => server.snowflakeAt("soon"), /not a date/);
    assert.equal(server.emojiPath("\u{1F44D}"), "%F0%9F%91%8D");
    assert.equal(server.emojiPath("<:party:123456789012345678>"), "party%3A123456789012345678");
    assert.equal(server.emojiPath("<a:spin:123456789012345678>"), "spin%3A123456789012345678");
    assert.equal(server.emojiPath("party:123456789012345678"), "party%3A123456789012345678");
});

test("messages are read oldest first, in pages", async () => {
    const all = Array.from({ length: 250 }, (_, index) => ({ id: String(1000 + index), channel_id: "5", type: 0, content: `m${index}`, author: { id: "7", username: "ann" } }));
    discordIs({
        "GET /channels/5/messages": (args, query) => {
            const limit = Number(query.get("limit"));
            if (query.has("after")) return all.filter(message => BigInt(message.id) > BigInt(query.get("after"))).slice(0, limit).reverse();
            const upTo = query.has("before") ? all.filter(message => BigInt(message.id) < BigInt(query.get("before"))) : all;
            return upTo.slice(-limit).reverse();
        },
    });
    const newest = await result("discord_read_messages", { channel_id: "5", limit: 3 });
    assert.deepEqual(newest.messages.map(message => message.content), ["m247", "m248", "m249"]);
    const many = await result("discord_bulk_read_messages", { channel_id: "5", limit: 230 });
    assert.equal(many.count, 230);
    assert.equal(many.messages[0].content, "m20");
    assert.equal(many.messages[229].content, "m249");
    assert.equal(apiCalls().filter(call => call.path.startsWith("/channels/5/messages")).length, 4);
    // Between two messages: paged forward from the first, stopped at the second.
    const between = await result("discord_bulk_read_messages", { channel_id: "5", after: "1009", before: "1125", limit: 1000 });
    assert.equal(between.count, 115);
    assert.equal(between.messages[0].content, "m10");
    assert.equal(between.messages[114].content, "m124");
    const several = await result("discord_bulk_read_messages", { channel_ids: ["5", "6"], limit: 2 });
    assert.equal(several.channels[0].count, 2);
    assert.match(several.channels[1].error, /404/);
});

test("a message is sent with its reply, files and no surprise", async () => {
    const scratch = await mkdtemp(join(tmpdir(), "protonncord-mcp-file-"));
    const file = join(scratch, "note.txt");
    await writeFile(file, "hello");
    const puts = [];
    const realFetch = globalThis.fetch;
    globalThis.fetch = async (url, options) => { puts.push({ url: String(url), method: options.method, size: options.body.length }); return { ok: true, status: 200 }; };
    try {
        discordIs({
            "POST /channels/5/attachments": args => ({ attachments: args.body.files.map(one => ({ id: one.id, upload_url: `https://discord-attachments-uploads-prd.storage.googleapis.com/${one.filename}`, upload_filename: `up/${one.filename}` })) }),
            "POST /channels/5/messages": args => ({ id: "99", channel_id: "5", type: 0, content: args.body.content, author: { id: "7", username: "me" }, attachments: [] }),
        });
        const sent = await result("discord_send_message", { channel_id: "5", content: "hi", reply_to_message_id: "123456789012345678", files: [file], spoiler_files: true, silent: true });
        assert.equal(sent.id, "99");
        const [slots, message] = apiCalls();
        assert.deepEqual(slots.body.files, [{ filename: "SPOILER_note.txt", file_size: 5, id: "0" }]);
        assert.deepEqual(puts, [{ url: "https://discord-attachments-uploads-prd.storage.googleapis.com/SPOILER_note.txt", method: "PUT", size: 5 }]);
        assert.equal(message.body.content, "hi");
        assert.equal(message.body.flags, 4096);
        assert.deepEqual(message.body.message_reference, { message_id: "123456789012345678", channel_id: "5", fail_if_not_exists: false });
        assert.equal(message.body.allowed_mentions.replied_user, false);
        assert.deepEqual(message.body.attachments, [{ id: "0", filename: "SPOILER_note.txt", uploaded_filename: "up/SPOILER_note.txt" }]);
        assert.match(message.body.nonce, /^\d{17,20}$/);
        await assert.rejects(result("discord_send_message", { channel_id: "5" }), /needs content/);
        await assert.rejects(result("discord_send_message", { channel_id: "5", files: [join(scratch, "missing")] }), /no file/);
    } finally {
        globalThis.fetch = realFetch;
        await rm(scratch, { recursive: true, force: true });
    }
});

test("only Discord's own files are downloaded", async () => {
    discordIs({});
    await assert.rejects(result("discord_download_attachment", { url: "https://example.com/a.png" }), /Discord's own servers/);
    await assert.rejects(result("discord_download_attachment", { url: "http://cdn.discordapp.com/a.png" }), /Discord's own servers/);
    await assert.rejects(result("discord_download_attachment", { url: "file:///C:/Windows/win.ini" }), /Discord's own servers/);
    await assert.rejects(result("discord_download_attachment", {}), /Give url/);
    const realFetch = globalThis.fetch;
    globalThis.fetch = async () => ({ ok: true, status: 200, headers: new Map([["content-type", "image/png"], ["content-length", "3"]]), arrayBuffer: async () => new Uint8Array([1, 2, 3]).buffer });
    try {
        discordIs({ "GET /channels/5/messages": () => [{ id: "123456789012345678", channel_id: "5", attachments: [{ id: "1", filename: "a b/..\\c.png", size: 3, url: "https://cdn.discordapp.com/attachments/5/1/c.png?ex=1" }] }] });
        const fetched = await server.callTool("discord_download_attachment", { channel_id: "5", message_id: "123456789012345678" });
        const { path, size } = fetched.structuredContent.download;
        assert.equal(size, 3);
        assert.ok(path.startsWith(join(folder, "downloads")) && !path.includes(".."), path);
        assert.deepEqual([...(await readFile(path))], [1, 2, 3]);
        assert.deepEqual(fetched.content[1], { type: "image", data: "AQID", mimeType: "image/png" });
    } finally {
        globalThis.fetch = realFetch;
    }
});

test("search goes to the server or the conversation, and waits for the index", async () => {
    let tries = 0;
    discordIs({
        "GET /channels/5": { id: "5", type: 0, guild_id: "40" },
        "GET /channels/6": { id: "6", type: 1 },
        "GET /guilds/40/messages/search": () => (++tries < 2 ? { status: 202, body: { retry_after: 0.01, code: 110000 } } : { total_results: 1, messages: [[{ id: "1", channel_id: "5", content: "before" }, { id: "2", channel_id: "5", content: "found", hit: true }]] }),
        "GET /channels/6/messages/search": { total_results: 0, messages: [] },
    });
    const found = await result("discord_search_messages", { channel_id: "5", content: "found", author_ids: ["7", "8"], has: ["image"], after_date: "2020-01-01" });
    assert.equal(found.total, 1);
    assert.deepEqual(found.messages.map(message => message.content), ["found"]);
    const asked = new URLSearchParams(apiCalls().at(-1).path.split("?")[1]);
    assert.deepEqual(asked.getAll("author_id"), ["7", "8"]);
    assert.deepEqual(asked.getAll("channel_id"), ["5"]);
    assert.equal(asked.get("has"), "image");
    assert.equal(asked.get("min_id"), server.snowflakeAt("2020-01-01"));
    assert.equal((await result("discord_search_messages", { channel_id: "6", content: "x" })).total, 0);
    await assert.rejects(result("discord_search_messages", { content: "x" }), /server_id/);
});

// --- the server bar

const fixed = ids => { const out = Buffer.alloc(ids.length * 8); ids.forEach((id, index) => out.writeBigUInt64LE(BigInt(id), index * 8)); return out; };
const wrap = (field, inner) => ({ field, wire: 2, value: server.protoWrite(inner) });
const A = "100000000000000001", B = "100000000000000002", C = "100000000000000003", D = "100000000000000004";

/** Settings as Discord stores them: other fields around the folders. */
function settings(folders) {
    return server.protoWrite([
        { field: 1, wire: 2, value: Buffer.from([8, 1]) },
        { field: 14, wire: 2, value: folders },
        { field: 15, wire: 0, value: 7n },
    ]).toString("base64");
}

const BAR = server.protoWrite([
    wrap(1, [{ field: 1, wire: 2, value: fixed([A]) }]),
    wrap(1, [{ field: 1, wire: 2, value: fixed([B, C]) }, wrap(2, [{ field: 1, wire: 0, value: 77n }]), wrap(3, [{ field: 1, wire: 2, value: Buffer.from("Games") }]), wrap(4, [{ field: 1, wire: 0, value: 0xff0000n }])]),
    { field: 2, wire: 2, value: fixed([A, B, C]) },
]);

function barIs(folders = BAR) {
    const patched = [];
    discordIs({
        "GET /users/@me/settings-proto/1": { settings: settings(folders) },
        "GET /users/@me/guilds": [A, B, C, D].map((id, index) => ({ id, name: `S${index}` })),
        "PATCH /users/@me/settings-proto/1": args => { patched.push(args.body.settings); return { settings: args.body.settings }; },
    });
    /** The folders of the one patch sent. */
    return () => {
        assert.equal(patched.length, 1);
        const fields = server.protoRead(Buffer.from(patched[0], "base64"));
        assert.deepEqual(fields.map(field => field.field), [14]);
        return server.foldersRead(fields[0].value);
    };
}

test("the server bar is read as Discord stores it, and written back the same", async () => {
    const read = server.foldersRead(BAR);
    assert.deepEqual(read.entries.map(entry => [entry.id, entry.name, entry.color, entry.guild_ids]), [[undefined, undefined, undefined, [A]], ["77", "Games", 0xff0000, [B, C]]]);
    assert.deepEqual(read.positions, [A, B, C]);
    assert.ok(server.foldersWrite(read).equals(BAR));
    barIs();
    const listed = await result("discord_list_server_folders");
    assert.equal(listed.can_change, true);
    assert.deepEqual(listed.server_bar, [
        { kind: "server", id: D, name: "S3" },
        { kind: "server", id: A, name: "S0" },
        { kind: "folder", folder_id: "77", name: "Games", color: "#ff0000", servers: [{ id: B, name: "S1" }, { id: C, name: "S2" }] },
    ]);
    assert.equal(apiCalls().some(call => call.method !== "GET"), false);
});

test("folders are made, renamed, filled, emptied and removed", async () => {
    let patch = barIs();
    const made = await result("discord_create_server_folder", { name: "New", guild_ids: [A, C], color: "#00ff00" });
    let bar = patch();
    assert.deepEqual(bar.entries.map(entry => [entry.name, entry.guild_ids]), [[undefined, [D]], ["New", [A, C]], ["Games", [B]]]);
    assert.equal(bar.entries[1].color, 0x00ff00);
    assert.match(bar.entries[1].id, /^[1-9]\d*$/);
    assert.deepEqual(bar.positions, [D, A, C, B]);
    assert.equal(made.server_bar[1].name, "New");

    patch = barIs();
    await result("discord_rename_server_folder", { folder_id: "77", name: "Play" });
    assert.deepEqual(patch().entries.map(entry => entry.name), [undefined, undefined, "Play"]);

    patch = barIs();
    await result("discord_move_servers", { guild_ids: [A], folder_id: "77", position: 0 });
    assert.deepEqual(patch().entries.map(entry => entry.guild_ids), [[D], [A, B, C]]);

    patch = barIs();
    await result("discord_move_servers", { guild_ids: [C] });
    assert.deepEqual(patch().entries.map(entry => [entry.id, entry.guild_ids]), [[undefined, [D]], [undefined, [A]], ["77", [B]], [undefined, [C]]]);

    // A folder left empty goes.
    patch = barIs();
    await result("discord_move_servers", { guild_ids: [B, C] });
    assert.deepEqual(patch().entries.map(entry => [entry.id, entry.guild_ids]), [[undefined, [D]], [undefined, [A]], [undefined, [B]], [undefined, [C]]]);

    patch = barIs();
    await result("discord_reorder_server_folder", { folder_id: "77", guild_ids: [C, B] });
    assert.deepEqual(patch().entries[2].guild_ids, [C, B]);

    patch = barIs();
    await result("discord_delete_server_folder", { folder_id: "77" });
    assert.deepEqual(patch().entries.map(entry => [entry.id, entry.guild_ids]), [[undefined, [D]], [undefined, [A]], [undefined, [B]], [undefined, [C]]]);

    patch = barIs();
    await result("discord_move_server_bar_entry", { entry_id: "77", position: 0 });
    assert.deepEqual(patch().entries.map(entry => entry.guild_ids), [[B, C], [D], [A]]);
});

test("a bar that cannot be changed safely is left alone", async () => {
    barIs();
    await assert.rejects(result("discord_reorder_server_folder", { folder_id: "77", guild_ids: [B] }), /exactly the folder's servers/);
    await assert.rejects(result("discord_rename_server_folder", { folder_id: "78", name: "x" }), /no folder 78/);
    await assert.rejects(result("discord_move_servers", { guild_ids: ["100000000000000009"], folder_id: "77" }), /not in server/);
    assert.equal(apiCalls().some(call => call.method === "PATCH"), false);
    // Stored another way than this code writes it: read, never written.
    const odd = server.protoWrite([wrap(1, [{ field: 1, wire: 1, value: fixed([A]) }, { field: 9, wire: 0, value: 1n }]), wrap(1, [{ field: 1, wire: 2, value: fixed([B]) }, wrap(2, [{ field: 1, wire: 0, value: 5n }])])]);
    barIs(odd);
    const listed = await result("discord_list_server_folders");
    assert.equal(listed.can_change, false);
    assert.equal(listed.server_bar.length, 4);
    await assert.rejects(result("discord_rename_server_folder", { folder_id: "5", name: "x" }), /does not recognise/);
    assert.equal(apiCalls().some(call => call.method === "PATCH"), false);
    assert.throws(() => server.protoRead(Buffer.from([0x0a, 0x05, 0x01])), /cut short/);
});

test("events are waited for through a subscription", async () => {
    asked = [];
    answer = (tool, args) => {
        if (tool === "subscribe") return { subscription: "4", events: args.events };
        if (tool === "unsubscribe") return { removed: 1 };
        if (tool === "wait") return { timed_out: false, dropped: 2, more: 0, events: [
            { event: "message_create", channel: "5", user: "7", message: "9", text: "hi", data: { id: "9", channel_id: "5", type: 0, content: "hi", author: { id: "7", username: "ann" } } },
            { event: "message_delete", channel: "5", message: "8", previous: "gone", data: { id: "8" } },
            { event: "typing_start", channel: "5", user: "7", data: { user_id: "7" } },
        ] };
        throw new Error(`unexpected ${tool}`);
    };
    const heard = await result("discord_wait_for_message", { channel_id: "5", timeout_seconds: 5 });
    assert.deepEqual(asked.map(request => request.tool), ["subscribe", "wait", "unsubscribe"]);
    assert.deepEqual(asked[0].arguments, { events: ["message_create"], channels: ["5"] });
    assert.deepEqual(asked[1].arguments, { subscription: "4", timeout_ms: 5000, limit: 50 });
    assert.equal(heard.timed_out, false);
    assert.equal(heard.missed, 2);
    assert.equal(heard.events[0].message.content, "hi");
    assert.deepEqual(heard.events[1], { event: "message_delete", channel_id: "5", message_id: "8", previous: "gone" });
    assert.deepEqual(heard.events[2].data, { user_id: "7" });
});

test("an answer too large to return says so", async () => {
    discordIs({ "GET /channels/5/messages": () => Array.from({ length: 100 }, (_, index) => ({ id: String(index + 1), channel_id: "5", content: "x".repeat(12000) })) });
    await assert.rejects(server.callTool("discord_read_messages", { channel_id: "5", limit: 100 }), /too much to return/);
});

test("the server speaks MCP over stdio", async () => {
    answer = tool => (tool === "status" ? { plugin: "0.4.0", signed_in: false, allowed: { read: false } } : (() => { throw new Error("no"); })());
    const child = spawn(process.execPath, [fileURLToPath(new URL("./server.mjs", import.meta.url))], { env: { ...process.env, PROTONNCORD_DISCORD_MCP_DIR: folder }, stdio: ["pipe", "pipe", "inherit"] });
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const ask = async message => { child.stdin.write(`${JSON.stringify(message)}\n`); return JSON.parse((await lines.next()).value); };
    try {
        const hello = await ask({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18" } });
        assert.equal(hello.result.serverInfo.name, "discord-mcp");
        assert.equal(hello.result.protocolVersion, "2025-06-18");
        assert.ok(hello.result.instructions.length > 100);
        child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
        assert.equal((await ask({ jsonrpc: "2.0", id: 2, method: "tools/list" })).result.tools.length, server.TOOLS.length);
        const status = await ask({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "discord_connection_status", arguments: {} } });
        assert.equal(status.result.structuredContent.signed_in, false);
        assert.equal(status.result.structuredContent.server, server.SERVER_VERSION);
        const failed = await ask({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "discord_notify", arguments: { title: "x" } } });
        assert.equal(failed.result.isError, true);
        assert.equal((await ask({ jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "nope" } })).error.code, -32602);
        assert.equal((await ask({ jsonrpc: "2.0", id: 6, method: "nope" })).error.code, -32601);
        child.stdin.write("{not json\n");
        assert.equal(JSON.parse((await lines.next()).value).error.code, -32700);
        assert.deepEqual((await ask({ jsonrpc: "2.0", id: 7, method: "ping" })).result, {});
    } finally {
        child.kill();
    }
});
