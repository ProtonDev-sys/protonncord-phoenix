#!/usr/bin/env node
// DiscordMCP's tool server: an MCP server over stdio for AI tools.
//
// ProtonnCord's DiscordMCP plugin writes this file into its data folder and
// keeps it up to date; do not edit it there. It has no access to Discord
// of its own: every tool asks the plugin, through request and response
// files in this folder, and the plugin asks Discord as the signed-in user
// if the switches on its page allow that kind of action. The account's
// token never reaches this script.

import { randomBytes, randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";

export const SERVER_NAME = "discord-mcp";
export const SERVER_VERSION = "0.4.0";
const DEFAULT_TIMEOUT_MS = 45_000;
const POLL_MS = 25;
const MAX_FILE = 100 * 1024 * 1024;
const MAX_INLINE = 5 * 1024 * 1024;
const MAX_RESULT_CHARS = 900_000;
const EPOCH = 1420070400000n;

// ---------------------------------------------------------------- the bridge

const HERE = dirname(fileURLToPath(import.meta.url));

/** The plugin's data folder: where this script is, unless told otherwise. */
export function bridgeFolder() {
    if (process.env.PROTONNCORD_DISCORD_MCP_DIR) return process.env.PROTONNCORD_DISCORD_MCP_DIR;
    if (existsSync(join(HERE, "config.json"))) return HERE;
    const roaming = process.env.APPDATA ?? join(homedir(), "AppData", "Roaming");
    return join(roaming, "ProtonnCord", "data", "protonncord.discord-mcp");
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

async function readJson(path) {
    try { return JSON.parse(await readFile(path, "utf8")); }
    catch { return undefined; }
}

/** Asks the plugin for one thing and waits for its answer. */
export async function bridge(tool, args = {}, timeoutMs = DEFAULT_TIMEOUT_MS) {
    const folder = bridgeFolder();
    const config = await readJson(join(folder, "config.json"));
    if (typeof config?.secret !== "string") {
        throw new Error("DiscordMCP has not run yet: switch it on in Discord under ProtonnCord > Plugins > DiscordMCP, and allow its permissions.");
    }
    const id = randomUUID();
    const requests = join(folder, "requests");
    const answerPath = join(folder, "responses", `${id}.json`);
    const requestPath = join(requests, `${Date.now()}-${id}.json`);
    await mkdir(requests, { recursive: true });
    // Written whole, then named: the plugin never reads half a request.
    const partial = join(requests, `${id}.tmp`);
    await writeFile(partial, JSON.stringify({ id, secret: config.secret, tool, arguments: args, createdAt: Date.now() }));
    await rename(partial, requestPath);
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        const answer = await readJson(answerPath);
        if (answer?.id === id) {
            await rm(answerPath, { force: true });
            if (answer.ok) return answer.result;
            throw new Error(String(answer.error ?? "DiscordMCP refused"));
        }
        await sleep(POLL_MS);
    }
    await rm(requestPath, { force: true });
    await rm(answerPath, { force: true });
    throw new Error("No answer from Discord: it is not running, it has not finished starting, or DiscordMCP is switched off (ProtonnCord > Plugins > DiscordMCP).");
}

function query(values = {}) {
    const all = new URLSearchParams();
    for (const [key, value] of Object.entries(values)) {
        if (value === undefined || value === null || value === "") continue;
        for (const one of Array.isArray(value) ? value : [value]) all.append(key, String(one));
    }
    const text = all.toString();
    return text ? `?${text}` : "";
}

/** One request to Discord's API as the user: `{ status, body }`. */
export async function raw(method, path, { query: values, body } = {}) {
    return bridge("api", { method, path: path + query(values), body });
}

function refusal(status, body) {
    if (body?.captcha_key) return "Discord wants a captcha solved for this. Do it in Discord yourself; a tool cannot.";
    const said = typeof body === "string" ? body : body?.message;
    const code = body?.code !== undefined ? ` [code ${body.code}]` : "";
    const errors = body?.errors ? ` ${JSON.stringify(body.errors).slice(0, 600)}` : "";
    const hint = status === 429 ? ` Wait ${Math.ceil(body?.retry_after ?? 5)} s and try again.`
        : status === 403 ? " The account lacks the permission there, or Discord blocks it for user accounts."
        : status === 404 ? " There is no such thing, or the account cannot see it."
        : status === 401 ? " Discord rejected the session; restart Discord."
        : "";
    return `Discord refused (HTTP ${status}): ${said ?? "no reason given"}${code}.${errors}${hint}`;
}

/** A request whose answer is wanted: throws what Discord refused. */
export async function discord(method, path, options) {
    const { status, body } = await raw(method, path, options);
    if (status >= 400) throw new Error(refusal(status, body));
    return body;
}

// ------------------------------------------------------------------ shaping

const CHANNEL_TYPES = {
    0: "text", 1: "dm", 2: "voice", 3: "group_dm", 4: "category", 5: "announcement", 10: "announcement_thread",
    11: "public_thread", 12: "private_thread", 13: "stage", 14: "directory", 15: "forum", 16: "media",
};
const RELATIONSHIPS = { 1: "friend", 2: "blocked", 3: "incoming_request", 4: "outgoing_request", 5: "implicit", 6: "suggestion" };
const MESSAGE_TYPES = {
    0: "message", 1: "recipient_added", 2: "recipient_removed", 3: "call", 4: "group_renamed", 5: "group_icon_changed", 6: "pin_notice",
    7: "member_joined", 8: "boost", 9: "boost_tier_1", 10: "boost_tier_2", 11: "boost_tier_3", 12: "channel_follow", 18: "thread_created",
    19: "reply", 20: "command", 21: "thread_starter", 22: "invite_reminder", 23: "context_menu_command", 24: "automod", 46: "poll_result",
};

export function snowflakeTime(id) {
    try { return new Date(Number((BigInt(id) >> 22n) + EPOCH)).toISOString(); }
    catch { return undefined; }
}

/** The smallest ID a thing made at `date` can have. */
export function snowflakeAt(date) {
    const at = new Date(date).getTime();
    if (!Number.isFinite(at)) throw new Error(`"${date}" is not a date; write it as 2025-01-31 or 2025-01-31T12:00:00Z`);
    return String((BigInt(at) - EPOCH) << 22n);
}

/** Drops what is empty, so answers stay short. */
function tidy(object) {
    for (const [key, value] of Object.entries(object)) {
        if (value === undefined || value === null || value === "" || value === false || (Array.isArray(value) && value.length === 0)) delete object[key];
    }
    return object;
}

export function shapeUser(user) {
    if (!user) return undefined;
    return tidy({
        id: user.id,
        name: user.global_name || user.username,
        username: user.username,
        bot: user.bot === true,
        system: user.system === true,
    });
}

function emojiName(emoji) {
    if (!emoji) return undefined;
    return emoji.id ? `${emoji.name}:${emoji.id}` : emoji.name;
}

function shapeAttachment(file) {
    return tidy({
        id: file.id, filename: file.filename, size: file.size, content_type: file.content_type, url: file.url,
        description: file.description, width: file.width, height: file.height,
        voice_message_seconds: file.waveform ? file.duration_secs : undefined, spoiler: file.filename?.startsWith("SPOILER_"),
    });
}

function shapeEmbed(embed) {
    return tidy({
        type: embed.type, title: embed.title, description: embed.description, url: embed.url, author: embed.author?.name,
        footer: embed.footer?.text, image: embed.image?.url ?? embed.thumbnail?.url, video: embed.video?.url,
        fields: embed.fields?.map(field => ({ name: field.name, value: field.value })),
    });
}

function shapePoll(poll) {
    if (!poll) return undefined;
    const counts = new Map((poll.results?.answer_counts ?? []).map(count => [count.id, count]));
    return tidy({
        question: poll.question?.text,
        answers: (poll.answers ?? []).map(answer => tidy({
            id: answer.answer_id, text: answer.poll_media?.text, emoji: emojiName(answer.poll_media?.emoji),
            votes: counts.get(answer.answer_id)?.count ?? 0, voted: counts.get(answer.answer_id)?.me_voted === true,
        })),
        multiple_choice: poll.allow_multiselect === true, ends: poll.expiry, ended: poll.results?.is_finalized === true,
    });
}

export function shapeMessage(message) {
    if (!message) return undefined;
    const reference = message.message_reference;
    const replied = message.referenced_message;
    return tidy({
        id: message.id,
        channel_id: message.channel_id,
        server_id: message.guild_id,
        type: MESSAGE_TYPES[message.type] ?? `type_${message.type}`,
        author: shapeUser(message.author),
        webhook: message.webhook_id !== undefined && !message.interaction_metadata,
        content: message.content,
        sent: message.timestamp,
        edited: message.edited_timestamp,
        pinned: message.pinned === true,
        silent: (message.flags & 4096) !== 0,
        reply_to: reference && reference.type !== 1 ? tidy({
            message_id: reference.message_id, channel_id: reference.channel_id !== message.channel_id ? reference.channel_id : undefined,
            author: shapeUser(replied?.author), content: replied?.content?.slice(0, 300),
        }) : undefined,
        forwarded: message.message_snapshots?.map(snapshot => tidy({
            from_channel_id: reference?.channel_id, from_message_id: reference?.message_id, content: snapshot.message?.content,
            attachments: snapshot.message?.attachments?.map(shapeAttachment), embeds: snapshot.message?.embeds?.map(shapeEmbed),
        })),
        attachments: message.attachments?.map(shapeAttachment),
        embeds: message.embeds?.map(shapeEmbed),
        stickers: message.sticker_items?.map(sticker => ({ id: sticker.id, name: sticker.name })),
        reactions: message.reactions?.map(reaction => tidy({ emoji: emojiName(reaction.emoji), count: reaction.count, mine: reaction.me === true })),
        mentions: message.mentions?.map(shapeUser),
        mentions_everyone: message.mention_everyone === true,
        mentioned_roles: message.mention_roles,
        poll: shapePoll(message.poll),
        thread: message.thread ? { id: message.thread.id, name: message.thread.name } : undefined,
        command: message.interaction_metadata || message.interaction
            ? tidy({ name: message.interaction?.name, user: shapeUser(message.interaction?.user ?? message.interaction_metadata?.user) }) : undefined,
        buttons: message.components?.length ? message.components.flatMap(row => row.components ?? [row]).map(part => part.label ?? part.placeholder ?? part.custom_id).filter(Boolean) : undefined,
    });
}

export function shapeChannel(channel) {
    if (!channel) return undefined;
    return tidy({
        id: channel.id,
        type: CHANNEL_TYPES[channel.type] ?? `type_${channel.type}`,
        name: channel.name ?? (channel.recipients?.length ? channel.recipients.map(user => user.global_name || user.username).join(", ") : undefined),
        server_id: channel.guild_id,
        category_id: channel.type === 4 ? undefined : channel.parent_id,
        position: channel.position,
        topic: channel.topic,
        nsfw: channel.nsfw === true,
        slowmode_seconds: channel.rate_limit_per_user || undefined,
        recipients: channel.recipients?.map(shapeUser),
        owner_id: channel.owner_id,
        last_message_id: channel.last_message_id,
        last_activity: channel.last_message_id ? snowflakeTime(channel.last_message_id) : undefined,
        archived: channel.thread_metadata?.archived === true,
        locked: channel.thread_metadata?.locked === true,
        message_count: channel.message_count,
        member_count: channel.member_count,
        user_limit: channel.user_limit || undefined,
        tags: channel.available_tags?.map(tag => ({ id: tag.id, name: tag.name })),
        applied_tags: channel.applied_tags,
    });
}

function shapeServer(server) {
    return tidy({
        id: server.id, name: server.name, description: server.description, owner: server.owner === true, owner_id: server.owner_id,
        members: server.approximate_member_count, online: server.approximate_presence_count, created: snowflakeTime(server.id),
        boost_tier: server.premium_tier || undefined, boosts: server.premium_subscription_count || undefined,
        vanity_invite: server.vanity_url_code, verification_level: server.verification_level, features: server.features,
        roles: server.roles?.length, emojis: server.emojis?.length, stickers: server.stickers?.length,
        rules_channel_id: server.rules_channel_id, system_channel_id: server.system_channel_id,
    });
}

function shapeRole(role) {
    return tidy({
        id: role.id, name: role.name, color: role.color ? `#${role.color.toString(16).padStart(6, "0")}` : undefined, position: role.position,
        shown_separately: role.hoist === true, mentionable: role.mentionable === true, managed: role.managed === true, permissions: role.permissions,
    });
}

function shapeMember(member) {
    return tidy({
        ...shapeUser(member.user), nickname: member.nick, roles: member.roles, joined: member.joined_at,
        timed_out_until: member.communication_disabled_until, boosting_since: member.premium_since, pending: member.pending === true,
    });
}

function shapeRelationship(relationship) {
    return tidy({
        ...shapeUser(relationship.user), relationship: RELATIONSHIPS[relationship.type] ?? `type_${relationship.type}`,
        nickname: relationship.nickname, since: relationship.since,
    });
}

function shapeInvite(invite) {
    return tidy({
        code: invite.code, server: invite.guild ? { id: invite.guild.id, name: invite.guild.name } : undefined,
        channel: invite.channel ? { id: invite.channel.id, name: invite.channel.name } : undefined, inviter: shapeUser(invite.inviter),
        members: invite.approximate_member_count, online: invite.approximate_presence_count, uses: invite.uses, max_uses: invite.max_uses || undefined,
        expires: invite.expires_at, temporary: invite.temporary === true, created: invite.created_at,
    });
}

// ------------------------------------------------- the settings Discord syncs

/** Reads the fields of a protobuf message: `{ field, wire, value }` each. */
export function protoRead(bytes) {
    const fields = [];
    let at = 0;
    const varint = () => {
        let value = 0n;
        for (let shift = 0n; ; shift += 7n) {
            if (at >= bytes.length || shift > 63n) throw new Error("the settings Discord sent are not what ProtonnCord expects");
            const byte = bytes[at++];
            value |= BigInt(byte & 0x7f) << shift;
            if (!(byte & 0x80)) return value;
        }
    };
    const take = length => {
        if (length < 0 || at + length > bytes.length) throw new Error("the settings Discord sent are cut short");
        at += length;
        return bytes.subarray(at - length, at);
    };
    while (at < bytes.length) {
        const key = varint();
        const [field, wire] = [Number(key >> 3n), Number(key & 7n)];
        const value = wire === 0 ? varint() : wire === 1 ? take(8) : wire === 2 ? take(Number(varint())) : wire === 5 ? take(4) : undefined;
        if (value === undefined || field === 0) throw new Error("the settings Discord sent are not what ProtonnCord expects");
        fields.push({ field, wire, value });
    }
    return fields;
}

function protoVarint(value) {
    const out = [];
    for (value = BigInt.asUintN(64, BigInt(value)); ; value >>= 7n) {
        if (value < 0x80n) { out.push(Number(value)); return Buffer.from(out); }
        out.push(Number(value & 0x7fn) | 0x80);
    }
}

export function protoWrite(fields) {
    const parts = [];
    for (const { field, wire, value } of fields) {
        parts.push(protoVarint((BigInt(field) << 3n) | BigInt(wire)));
        if (wire === 0) parts.push(protoVarint(value));
        else if (wire === 2) parts.push(protoVarint(value.length), value);
        else parts.push(value);
    }
    return Buffer.concat(parts);
}

const fixed64s = bytes => Array.from({ length: Math.floor(bytes.length / 8) }, (_, index) => bytes.readBigUInt64LE(index * 8).toString());
const fixed64Bytes = ids => { const out = Buffer.alloc(ids.length * 8); ids.forEach((id, index) => out.writeBigUInt64LE(BigInt(id), index * 8)); return out; };
const FOLDERS_FIELD = 14;

/** The server bar out of the `guild_folders` part of the user's settings. */
export function foldersRead(bytes) {
    const entries = [];
    let positions;
    const extra = [];
    for (const part of protoRead(bytes)) {
        if (part.field === 1 && part.wire === 2) {
            const entry = { guild_ids: [], extra: [] };
            for (const inner of protoRead(part.value)) {
                if (inner.field === 1 && inner.wire === 2) entry.guild_ids.push(...fixed64s(inner.value));
                else if (inner.field === 1 && inner.wire === 1) entry.guild_ids.push(inner.value.readBigUInt64LE(0).toString());
                else if (inner.field === 2 && inner.wire === 2) entry.id = BigInt.asIntN(64, protoRead(inner.value).find(value => value.field === 1)?.value ?? 0n).toString();
                else if (inner.field === 3 && inner.wire === 2) entry.name = protoRead(inner.value).find(value => value.field === 1)?.value.toString("utf8") ?? "";
                else if (inner.field === 4 && inner.wire === 2) entry.color = Number(protoRead(inner.value).find(value => value.field === 1)?.value ?? 0n);
                else entry.extra.push(inner);
            }
            entries.push(entry);
        } else if (part.field === 2 && part.wire === 2) {
            positions = [...(positions ?? []), ...fixed64s(part.value)];
        } else if (part.field === 2 && part.wire === 1) {
            positions = [...(positions ?? []), part.value.readBigUInt64LE(0).toString()];
        } else {
            extra.push(part);
        }
    }
    return { entries, positions, extra };
}

export function foldersWrite({ entries, positions, extra = [] }) {
    const wrapped = (field, inner) => ({ field, wire: 2, value: protoWrite(inner) });
    const parts = entries.map(entry => {
        const inner = [];
        if (entry.guild_ids.length) inner.push({ field: 1, wire: 2, value: fixed64Bytes(entry.guild_ids) });
        if (entry.id !== undefined) inner.push(wrapped(2, BigInt(entry.id) === 0n ? [] : [{ field: 1, wire: 0, value: BigInt(entry.id) }]));
        if (entry.name !== undefined) inner.push(wrapped(3, entry.name === "" ? [] : [{ field: 1, wire: 2, value: Buffer.from(entry.name, "utf8") }]));
        if (entry.color !== undefined) inner.push(wrapped(4, entry.color === 0 ? [] : [{ field: 1, wire: 0, value: BigInt(entry.color) }]));
        inner.push(...(entry.extra ?? []));
        return wrapped(1, inner);
    });
    if (positions?.length) parts.push({ field: 2, wire: 2, value: fixed64Bytes(positions) });
    return protoWrite([...parts, ...extra]);
}

/** The server bar as it is, with the bytes it was read from. */
async function loadFolders() {
    const answer = await discord("GET", "/users/@me/settings-proto/1");
    const settings = Buffer.from(String(answer?.settings ?? ""), "base64");
    const field = protoRead(settings).find(part => part.field === FOLDERS_FIELD && part.wire === 2);
    const original = field ? Buffer.from(field.value) : Buffer.alloc(0);
    const bar = foldersRead(original);
    const servers = await discord("GET", "/users/@me/guilds");
    const names = new Map(servers.map(server => [server.id, server.name]));
    // Servers Discord has not placed yet sit at the top of the bar.
    const placed = new Set(bar.entries.flatMap(entry => entry.guild_ids));
    const unplaced = servers.filter(server => !placed.has(server.id)).map(server => ({ guild_ids: [server.id], extra: [] }));
    // Only a bar this code writes back exactly as it read it is safe to change.
    const understood = foldersWrite(bar).equals(original) && [...placed].every(id => /^\d{15,20}$/.test(id));
    return { bar, names, unplaced, understood };
}

async function saveFolders(loaded, entries) {
    if (!loaded.understood) {
        throw new Error("This account's server bar is stored in a way ProtonnCord does not recognise, so it was not changed. Arrange it in Discord itself.");
    }
    const kept = entries.filter(entry => entry.guild_ids.length > 0);
    const seen = new Set();
    for (const id of kept.flatMap(entry => entry.guild_ids)) {
        if (seen.has(id)) throw new Error(`Server ${id} would be in the bar twice; nothing was changed.`);
        seen.add(id);
    }
    const bar = { entries: kept, positions: loaded.bar.positions ? kept.flatMap(entry => entry.guild_ids) : undefined, extra: loaded.bar.extra };
    const settings = protoWrite([{ field: FOLDERS_FIELD, wire: 2, value: foldersWrite(bar) }]).toString("base64");
    await discord("PATCH", "/users/@me/settings-proto/1", { body: { settings } });
    return describeBar(kept, loaded.names);
}

function describeBar(entries, names) {
    const server = id => tidy({ id, name: names.get(id) });
    return {
        server_bar: entries.map(entry => entry.id !== undefined
            ? tidy({ kind: "folder", folder_id: entry.id, name: entry.name || undefined, color: entry.color ? `#${entry.color.toString(16).padStart(6, "0")}` : undefined, servers: entry.guild_ids.map(server) })
            : { kind: "server", ...server(entry.guild_ids[0]) }),
    };
}

/** The bar's entries with every server in it, the unplaced ones first. */
const wholeBar = loaded => [...loaded.unplaced, ...loaded.bar.entries.map(entry => ({ ...entry, guild_ids: [...entry.guild_ids] }))];

function findFolder(entries, folderId) {
    const index = entries.findIndex(entry => entry.id !== undefined && entry.id === String(folderId));
    if (index < 0) throw new Error(`There is no folder ${folderId}; discord_list_server_folders lists them.`);
    return index;
}

function requireServers(loaded, ids) {
    for (const id of ids) if (!loaded.names.has(id)) throw new Error(`The account is not in server ${id}.`);
}

/** Takes `ids` out of wherever they are; a folder left empty goes. */
function pull(entries, ids) {
    const gone = new Set(ids);
    for (const entry of entries) entry.guild_ids = entry.guild_ids.filter(id => !gone.has(id));
}

// -------------------------------------------------------------------- files

const DISCORD_FILES = new Set(["cdn.discordapp.com", "media.discordapp.net"]);

async function download(url, name) {
    let parsed;
    try { parsed = new URL(url); } catch { throw new Error("That is not a link."); }
    if (parsed.protocol !== "https:" || !DISCORD_FILES.has(parsed.hostname)) {
        throw new Error("Only files on Discord's own servers (cdn.discordapp.com, media.discordapp.net) are downloaded.");
    }
    const answer = await fetch(parsed, { redirect: "error" });
    if (!answer.ok) throw new Error(`Discord's file server refused (HTTP ${answer.status}). A link from an old message has expired: read the message again for a fresh one.`);
    const size = Number(answer.headers.get("content-length") ?? 0);
    if (size > MAX_FILE) throw new Error(`The file is ${size} bytes; at most ${MAX_FILE} are downloaded.`);
    const bytes = Buffer.from(await answer.arrayBuffer());
    if (bytes.length > MAX_FILE) throw new Error(`The file is larger than ${MAX_FILE} bytes.`);
    const folder = join(bridgeFolder(), "downloads");
    await mkdir(folder, { recursive: true });
    const safe = (name || basename(parsed.pathname) || "file").replace(/[^\w.\-]+/g, "_").replace(/\.{2,}/g, "_").slice(-120) || "file";
    const path = join(folder, `${Date.now()}-${randomBytes(3).toString("hex")}-${safe}`);
    await writeFile(path, bytes);
    return { path, size: bytes.length, content_type: answer.headers.get("content-type") ?? "application/octet-stream" };
}

/** Uploads local files for a message in `channelId`; returns its `attachments`. */
async function upload(channelId, files, spoiler) {
    if (files.length > 10) throw new Error("A message takes at most 10 files.");
    const read = [];
    for (const path of files) {
        const info = await stat(path).catch(() => undefined);
        if (!info?.isFile()) throw new Error(`There is no file at ${path}.`);
        if (info.size > MAX_FILE) throw new Error(`${path} is ${info.size} bytes; at most ${MAX_FILE} are uploaded.`);
        read.push({ name: (spoiler ? "SPOILER_" : "") + basename(path), bytes: await readFile(path) });
    }
    const slots = await discord("POST", `/channels/${channelId}/attachments`, {
        body: { files: read.map((file, index) => ({ filename: file.name, file_size: file.bytes.length, id: String(index) })) },
    });
    return Promise.all(slots.attachments.map(async (slot, index) => {
        const put = await fetch(slot.upload_url, { method: "PUT", body: read[index].bytes, headers: { "Content-Type": "application/octet-stream" } });
        if (!put.ok) throw new Error(`Discord's file server refused ${read[index].name} (HTTP ${put.status}).`);
        return { id: String(index), filename: read[index].name, uploaded_filename: slot.upload_filename };
    }));
}

// ------------------------------------------------------------------ helpers

const nonce = () => String((BigInt(Date.now()) - EPOCH) << 22n | BigInt(randomBytes(2).readUInt16LE(0)));

/** An emoji as a path takes it: the character, or `name:id` of a custom one. */
export function emojiPath(emoji) {
    const custom = /^<?a?:?([\w~]+):(\d{15,20})>?$/.exec(String(emoji).trim());
    return encodeURIComponent(custom ? `${custom[1]}:${custom[2]}` : String(emoji).trim());
}

async function messagesPage(channelId, { limit = 50, before, after, around } = {}) {
    const page = await discord("GET", `/channels/${channelId}/messages`, { query: { limit, before, after, around } });
    return Array.isArray(page) ? page : [];
}

/** Up to `limit` messages, newest first as Discord pages them. */
async function manyMessages(channelId, limit, { before, after } = {}) {
    const found = [];
    while (found.length < limit) {
        // Discord takes one of the two: between both, it is paged forward
        // from `after` and stopped at `before`.
        const page = await messagesPage(channelId, { limit: Math.min(100, limit - found.length), ...(after ? { after } : { before }) });
        if (!page.length) break;
        if (after) {
            // The oldest page comes first, each page newest first.
            const inside = before ? page.filter(message => BigInt(message.id) < BigInt(before)) : page;
            found.unshift(...inside);
            if (inside.length < page.length) break;
            after = page[0].id;
        } else {
            found.push(...page);
            before = page[page.length - 1].id;
        }
        if (page.length < 100) break;
    }
    return found;
}

const oldestFirst = messages => messages.map(shapeMessage).reverse();

async function oneMessage(channelId, messageId) {
    const page = await messagesPage(channelId, { limit: 1, around: messageId });
    const found = page.find(message => message.id === messageId);
    if (!found) throw new Error(`There is no message ${messageId} in channel ${channelId}, or the account cannot read it.`);
    return found;
}

async function dmChannel(userId) {
    return discord("POST", "/users/@me/channels", { body: { recipients: [userId] } });
}

async function sendMessage(channelId, args) {
    const body = { content: args.content ?? "", nonce: nonce(), tts: args.tts === true, flags: args.silent ? 4096 : 0 };
    if (args.reply_to_message_id) {
        body.message_reference = { message_id: args.reply_to_message_id, channel_id: channelId, fail_if_not_exists: false };
        body.allowed_mentions = { parse: ["users", "roles", "everyone"], replied_user: args.mention_replied_user === true };
    }
    if (args.sticker_ids?.length) body.sticker_ids = args.sticker_ids;
    if (args.files?.length) body.attachments = await upload(channelId, args.files, args.spoiler_files === true);
    if (!body.content && !body.attachments && !body.sticker_ids) throw new Error("A message needs content, files or a sticker.");
    return shapeMessage(await discord("POST", `/channels/${channelId}/messages`, { body }));
}

async function serverOf(channelId) {
    return (await discord("GET", `/channels/${channelId}`)).guild_id;
}

async function search(args) {
    let { server_id: serverId, channel_id: channelId } = args;
    const values = {
        content: args.content, author_id: args.author_ids, mentions: args.mentions_user_ids, has: args.has, pinned: args.pinned,
        min_id: args.after_date ? snowflakeAt(args.after_date) : args.after_message_id,
        max_id: args.before_date ? snowflakeAt(args.before_date) : args.before_message_id,
        sort_by: args.sort_by, sort_order: args.sort_order, offset: args.offset, limit: args.limit ?? 25,
        include_nsfw: true,
    };
    let path;
    if (!serverId && channelId) {
        serverId = await serverOf(channelId);
        if (!serverId) path = `/channels/${channelId}/messages/search`;
    }
    if (!path) {
        if (!serverId) throw new Error("Give server_id to search a server, or channel_id to search one conversation.");
        path = `/guilds/${serverId}/messages/search`;
        values.channel_id = [...(args.channel_ids ?? []), ...(channelId ? [channelId] : [])];
    }
    for (let attempt = 0; ; attempt++) {
        const { status, body } = await raw("GET", path, { query: values });
        // Discord is still indexing the place: it says when to ask again.
        if (status === 202 && attempt < 3) { await sleep(Math.min(8000, Math.ceil((body?.retry_after ?? 2) * 1000))); continue; }
        if (status === 202) throw new Error("Discord is still indexing this place for search. Try again in a minute.");
        if (status >= 400) throw new Error(refusal(status, body));
        return {
            total: body.total_results,
            messages: (body.messages ?? []).map(group => shapeMessage(group.find(message => message.hit) ?? group[0])),
            threads: body.threads?.map(shapeChannel),
        };
    }
}

async function resolveAttachment(args) {
    if (args.url) return { url: args.url, filename: args.filename };
    if (!args.channel_id || !args.message_id) throw new Error("Give url, or channel_id and message_id.");
    const message = await oneMessage(args.channel_id, args.message_id);
    const files = [...(message.attachments ?? []), ...(message.message_snapshots ?? []).flatMap(snapshot => snapshot.message?.attachments ?? [])];
    const file = args.attachment_id ? files.find(one => one.id === args.attachment_id) : files[args.index ?? 0];
    if (!file) throw new Error(`That message has ${files.length} attachment(s) and not the one asked for.`);
    return { url: file.url, filename: file.filename, attachment: shapeAttachment(file) };
}

async function muteSettings(muted, minutes) {
    if (!muted) return { muted: false, mute_config: null };
    if (!minutes) return { muted: true, mute_config: { selected_time_window: -1, end_time: null } };
    return { muted: true, mute_config: { selected_time_window: minutes * 60, end_time: new Date(Date.now() + minutes * 60_000).toISOString() } };
}

const done = (what = {}) => ({ done: true, ...what });

// -------------------------------------------------------------------- tools

export const TOOLS = [];
const handlers = new Map();

function tool(name, description, properties, required, run) {
    TOOLS.push({ name, description, inputSchema: { type: "object", properties, required, additionalProperties: false } });
    handlers.set(name, run);
}

const id = what => ({ type: "string", pattern: "^\\d{15,20}$", description: what });
const CHANNEL = id("A channel's ID: a server channel, a thread, a DM or a group DM");
const SERVER = id("A server's ID");
const USER = id("A user's ID");
const MESSAGE = id("A message's ID");
const ROLE = id("A role's ID");
const text = (description, max) => ({ type: "string", description, ...(max ? { maxLength: max } : {}) });
const flag = description => ({ type: "boolean", description });
const count = (description, min, max, initial) => ({ type: "integer", description, minimum: min, maximum: max, ...(initial === undefined ? {} : { default: initial }) });
const list = (items, description, max = 100) => ({ type: "array", items, description, maxItems: max });
const EMOJI = text("An emoji: the character itself, or name:id for a server's own");
const FILES = list(text("The full path of a file on this computer"), "Files to attach, at most 10", 10);

const SEND_OPTIONS = {
    content: text("The message's text, in Discord's Markdown", 4000),
    reply_to_message_id: id("A message in the same channel to reply to"),
    mention_replied_user: flag("Ping the author of the message replied to. Needs Ping people on"),
    files: FILES,
    spoiler_files: flag("Hide the files behind a spoiler"),
    sticker_ids: list(id("A sticker's ID"), "Stickers to send, at most 3", 3),
    silent: flag("Send without a notification, like @silent"),
    tts: flag("Read the message aloud to those in the channel"),
};

// --- the connection and the account

tool("discord_connection_status",
    "Check that Discord is running with DiscordMCP on, which account is signed in, and which kinds of action the user has switched on for tools. Call this first when anything fails.",
    {}, [], async () => {
        const status = await bridge("status");
        let account;
        if (status.signed_in && status.allowed?.read) account = shapeUser(await discord("GET", "/users/@me").catch(() => undefined));
        return {
            server: SERVER_VERSION, ...status, account: account ?? status.account,
            notes: [
                "Tools act as the user's own account. A kind of action that is off is refused; tell the user rather than work around it.",
                "While Ping people is off, nothing sent mentions anyone.",
                "Conversations the user protects with Secure Messaging read as encrypted envelopes and cannot be written to.",
                "Not possible: joining voice, reading who is online without subscribing to presence_update, running slash commands, anything about sign-in, security or payments.",
            ],
        };
    });

tool("discord_get_me", "The signed-in account: name, username, bio and Nitro tier. Never its email or phone number.", {}, [], async () => {
    const me = await discord("GET", "/users/@me");
    return tidy({ ...shapeUser(me), bio: me.bio, pronouns: me.pronouns, nitro: [undefined, "classic", "nitro", "basic"][me.premium_type ?? 0], created: snowflakeTime(me.id) });
});

tool("discord_get_user", "A user's profile: names, bio, pronouns, badges, linked accounts they show, and the servers and friends you share.",
    { user_id: USER, server_id: { ...SERVER, description: "A server to also get their profile and roles in" } }, ["user_id"], async args => {
        const { status, body } = await raw("GET", `/users/${args.user_id}/profile`, { query: { with_mutual_guilds: true, with_mutual_friends: true, with_mutual_friends_count: true, guild_id: args.server_id } });
        if (status >= 400) return shapeUser(await discord("GET", `/users/${args.user_id}`));
        return tidy({
            ...shapeUser(body.user), bio: body.user_profile?.bio ?? body.user?.bio, pronouns: body.user_profile?.pronouns,
            created: snowflakeTime(args.user_id), nitro_since: body.premium_since, badges: body.badges?.map(badge => badge.description),
            linked_accounts: body.connected_accounts?.map(account => ({ type: account.type, name: account.name, verified: account.verified === true })),
            mutual_servers: body.mutual_guilds?.map(server => tidy({ id: server.id, nickname: server.nick })),
            mutual_friends: body.mutual_friends?.map(shapeUser), mutual_friend_count: body.mutual_friends_count,
            in_server: body.guild_member ? shapeMember({ ...body.guild_member, user: undefined }) : undefined,
            server_bio: body.guild_member_profile?.bio,
        });
    });

tool("discord_set_status", "Set the account's status. Needs Organise.",
    { status: { type: "string", enum: ["online", "idle", "dnd", "invisible"] } }, ["status"],
    async args => { await discord("PATCH", "/users/@me/settings", { body: { status: args.status } }); return done({ status: args.status }); });

tool("discord_set_custom_status", "Set or clear the account's custom status line. Needs Organise.",
    { text: text("The status text; leave out to clear it", 128), emoji: text("An emoji character to show before it"), expires_in_minutes: count("Clear it after this long", 1, 10080) }, [],
    async args => {
        const custom = args.text || args.emoji ? {
            text: args.text ?? "", emoji_name: args.emoji ?? null, emoji_id: null,
            expires_at: args.expires_in_minutes ? new Date(Date.now() + args.expires_in_minutes * 60_000).toISOString() : null,
        } : null;
        await discord("PATCH", "/users/@me/settings", { body: { custom_status: custom } });
        return done({ custom_status: custom ? tidy({ text: custom.text, emoji: custom.emoji_name, expires: custom.expires_at }) : null });
    });

// --- servers

tool("discord_list_servers", "The servers the account is in, with member counts. Never their members or messages.", {}, [],
    async () => ({ servers: (await discord("GET", "/users/@me/guilds", { query: { with_counts: true } })).map(shapeServer) }));

tool("discord_get_server", "One server: description, owner, counts, features and its special channels.", { server_id: SERVER }, ["server_id"],
    async args => shapeServer(await discord("GET", `/guilds/${args.server_id}`, { query: { with_counts: true } })));

tool("discord_list_server_channels", "A server's channels in the order Discord shows them, grouped under their categories, with when each last had a message.",
    { server_id: SERVER }, ["server_id"], async args => {
        const channels = (await discord("GET", `/guilds/${args.server_id}/channels`)).sort((a, b) => (a.position ?? 0) - (b.position ?? 0));
        const within = parent => channels.filter(channel => channel.type !== 4 && (channel.parent_id ?? null) === parent).map(shapeChannel);
        return {
            uncategorised: within(null),
            categories: channels.filter(channel => channel.type === 4).map(category => ({ id: category.id, name: category.name, channels: within(category.id) })),
        };
    });

tool("discord_list_server_roles", "A server's roles, highest first.", { server_id: SERVER }, ["server_id"],
    async args => ({ roles: (await discord("GET", `/guilds/${args.server_id}/roles`)).sort((a, b) => b.position - a.position).map(shapeRole) }));

tool("discord_list_server_emojis", "A server's own emojis and stickers.", { server_id: SERVER }, ["server_id"], async args => {
    const [emojis, stickers] = await Promise.all([discord("GET", `/guilds/${args.server_id}/emojis`), discord("GET", `/guilds/${args.server_id}/stickers`).catch(() => [])]);
    return {
        emojis: emojis.map(emoji => tidy({ id: emoji.id, name: emoji.name, animated: emoji.animated === true, use_as: `<${emoji.animated ? "a" : ""}:${emoji.name}:${emoji.id}>` })),
        stickers: stickers.map(sticker => tidy({ id: sticker.id, name: sticker.name, description: sticker.description })),
    };
});

tool("discord_list_server_members",
    "Members of a server. With query, Discord searches names (needs a server the account may search); without it, or where Discord refuses, the members Discord has already sent this client: the ones in view, recent authors. A large server is never complete.",
    { server_id: SERVER, query: text("The start of a name or nickname", 100), limit: count("How many", 1, 1000, 100) }, ["server_id"], async args => {
        const limit = args.limit ?? 100;
        if (args.query) {
            const { status, body } = await raw("GET", `/guilds/${args.server_id}/members/search`, { query: { query: args.query, limit: Math.min(limit, 1000) } });
            if (status < 400 && Array.isArray(body)) return { source: "discord_search", members: body.map(shapeMember) };
        }
        const known = await bridge("members", { channel: args.server_id });
        const wanted = args.query?.toLowerCase();
        const members = known.filter(member => !wanted || member.name?.toLowerCase().includes(wanted)).slice(0, limit);
        return { source: "known_to_this_client", complete: false, members: members.map(member => tidy({ id: member.id, name: member.name, bot: member.bot === true, roles: member.roles })) };
    });

tool("discord_get_member", "One member of a server: nickname, roles, when they joined, any timeout.", { server_id: SERVER, user_id: USER }, ["server_id", "user_id"],
    async args => shapeMember(await discord("GET", `/guilds/${args.server_id}/members/${args.user_id}`)));

tool("discord_list_conversation_members", "Who is in a DM, a group DM, or, as far as this client has been sent them, a server channel.", { channel_id: CHANNEL }, ["channel_id"],
    async args => ({ members: await bridge("members", { channel: args.channel_id }) }));

tool("discord_list_threads", "A channel's threads, or a forum's posts: the active ones, or the archived ones.",
    { channel_id: CHANNEL, archived: flag("List archived threads instead of active ones"), limit: count("How many", 1, 25, 25), offset: count("Skip this many", 0, 10000) }, ["channel_id"],
    async args => {
        const found = await discord("GET", `/channels/${args.channel_id}/threads/search`, {
            query: { archived: args.archived === true, sort_by: "last_message_time", sort_order: "desc", limit: args.limit ?? 25, offset: args.offset },
        });
        return { threads: (found.threads ?? []).map(shapeChannel), more: found.has_more === true };
    });

tool("discord_list_server_events", "A server's scheduled events.", { server_id: SERVER }, ["server_id"], async args => ({
    events: (await discord("GET", `/guilds/${args.server_id}/scheduled-events`, { query: { with_user_count: true } })).map(event => tidy({
        id: event.id, name: event.name, description: event.description, starts: event.scheduled_start_time, ends: event.scheduled_end_time,
        channel_id: event.channel_id, place: event.entity_metadata?.location, interested: event.user_count, status: ["", "scheduled", "active", "completed", "cancelled"][event.status],
    })),
}));

tool("discord_get_invite", "What an invite leads to, without joining: the server, the channel, member counts.", { code: text("The invite's code or its link") }, ["code"],
    async args => shapeInvite(await discord("GET", `/invites/${encodeURIComponent(String(args.code).trim().split("/").pop())}`, { query: { with_counts: true, with_expiration: true } })));

tool("discord_list_server_invites", "A server's invites and how often each was used. The account needs Manage Server there.", { server_id: SERVER }, ["server_id"],
    async args => ({ invites: (await discord("GET", `/guilds/${args.server_id}/invites`)).map(shapeInvite) }));

tool("discord_get_audit_log", "A server's audit log: who did what. The account needs View Audit Log there.",
    { server_id: SERVER, user_id: { ...USER, description: "Only what this user did" }, action_type: count("Only this kind of action, by Discord's number", 1, 200), limit: count("How many", 1, 100, 50), before: id("Only entries older than this entry") },
    ["server_id"], async args => {
        const log = await discord("GET", `/guilds/${args.server_id}/audit-logs`, { query: { user_id: args.user_id, action_type: args.action_type, limit: args.limit ?? 50, before: args.before } });
        const users = new Map((log.users ?? []).map(user => [user.id, shapeUser(user)]));
        return {
            entries: (log.audit_log_entries ?? []).map(entry => tidy({
                id: entry.id, at: snowflakeTime(entry.id), action_type: entry.action_type, by: users.get(entry.user_id) ?? entry.user_id,
                target_id: entry.target_id, reason: entry.reason, changes: entry.changes, options: entry.options,
            })),
        };
    });

tool("discord_list_bans", "Who is banned from a server. The account needs Ban Members there.", { server_id: SERVER, limit: count("How many", 1, 1000, 100) }, ["server_id"],
    async args => ({ bans: (await discord("GET", `/guilds/${args.server_id}/bans`, { query: { limit: args.limit ?? 100 } })).map(ban => tidy({ ...shapeUser(ban.user), reason: ban.reason })) }));

tool("discord_list_server_activity",
    "How much the account uses each server: how many messages it has written there and when it last did. One search per server, so ask for a few at a time; servers it never wrote in show 0.",
    { server_ids: list(SERVER, "The servers to look at; leave out for the first 15 in the list", 25) }, [], async args => {
        const me = await discord("GET", "/users/@me");
        const all = await discord("GET", "/users/@me/guilds");
        const wanted = args.server_ids?.length ? all.filter(server => args.server_ids.includes(server.id)) : all.slice(0, 15);
        const activity = [];
        for (const server of wanted) {
            const found = await search({ server_id: server.id, author_ids: [me.id], limit: 1 }).catch(error => ({ error: error.message }));
            activity.push(tidy({ id: server.id, name: server.name, messages_written: found.total, last_written: found.messages?.[0]?.sent, could_not_search: found.error }));
        }
        return { servers: activity, of: all.length };
    });

// --- the server bar

tool("discord_list_server_folders", "The server bar in order: folders with their names, IDs and servers, and the servers outside folders. Changes nothing.", {}, [],
    async () => { const loaded = await loadFolders(); return { ...describeBar(wholeBar(loaded), loaded.names), can_change: loaded.understood }; });

tool("discord_create_server_folder", "Put servers in a new named folder, where the first of them was. They leave any folder they were in. Needs Organise.",
    { name: text("The folder's name", 100), guild_ids: list(SERVER, "The servers, in order", 200), color: text("A colour as #rrggbb") }, ["name", "guild_ids"], async args => {
        const loaded = await loadFolders();
        requireServers(loaded, args.guild_ids);
        const entries = wholeBar(loaded);
        const at = Math.max(0, entries.findIndex(entry => entry.guild_ids.includes(args.guild_ids[0])));
        pull(entries, args.guild_ids);
        const color = args.color ? Number.parseInt(String(args.color).replace("#", ""), 16) : undefined;
        entries.splice(at, 0, { id: String(BigInt.asUintN(48, BigInt(`0x${randomBytes(6).toString("hex")}`)) + 1n), name: args.name, color: Number.isFinite(color) ? color : undefined, guild_ids: [...new Set(args.guild_ids)], extra: [] });
        return saveFolders(loaded, entries);
    });

tool("discord_rename_server_folder", "Rename a folder, and optionally recolour it. Its servers stay. Needs Organise.",
    { folder_id: text("The folder's ID from discord_list_server_folders"), name: text("The new name", 100), color: text("A colour as #rrggbb") }, ["folder_id", "name"], async args => {
        const loaded = await loadFolders();
        const entries = wholeBar(loaded);
        const folder = entries[findFolder(entries, args.folder_id)];
        folder.name = args.name;
        if (args.color) folder.color = Number.parseInt(String(args.color).replace("#", ""), 16) || folder.color;
        return saveFolders(loaded, entries);
    });

tool("discord_delete_server_folder", "Remove a folder; its servers stay in the bar where the folder was. Leaves no server. Needs Organise.",
    { folder_id: text("The folder's ID from discord_list_server_folders") }, ["folder_id"], async args => {
        const loaded = await loadFolders();
        const entries = wholeBar(loaded);
        const at = findFolder(entries, args.folder_id);
        entries.splice(at, 1, ...entries[at].guild_ids.map(guild => ({ guild_ids: [guild], extra: [] })));
        return saveFolders(loaded, entries);
    });

tool("discord_move_servers", "Move servers into a folder, or out of folders into the bar. A folder left empty disappears. Needs Organise.",
    {
        guild_ids: list(SERVER, "The servers to move, in order", 200),
        folder_id: text("The folder to move them into; leave out to take them out of folders"),
        position: count("Where they go: the place in the folder, or in the bar when leaving folders. Leave out for the end of the folder, or where they were", 0, 1000),
    }, ["guild_ids"], async args => {
        const loaded = await loadFolders();
        requireServers(loaded, args.guild_ids);
        const entries = wholeBar(loaded);
        const moved = [...new Set(args.guild_ids)];
        const was = Math.max(0, entries.findIndex(entry => entry.guild_ids.includes(moved[0])));
        pull(entries, moved);
        if (args.folder_id) {
            const folder = entries[findFolder(entries, args.folder_id)];
            folder.guild_ids.splice(args.position ?? folder.guild_ids.length, 0, ...moved);
        } else {
            // After the folder they left, or where the first of them stood.
            const at = args.position ?? was + (entries[was]?.guild_ids.length ? 1 : 0);
            entries.splice(Math.min(at, entries.length), 0, ...moved.map(guild => ({ guild_ids: [guild], extra: [] })));
        }
        return saveFolders(loaded, entries);
    });

tool("discord_reorder_server_folder", "Put a folder's servers in a new order. Needs Organise.",
    { folder_id: text("The folder's ID from discord_list_server_folders"), guild_ids: list(SERVER, "Every server of the folder, in the new order", 200) }, ["folder_id", "guild_ids"], async args => {
        const loaded = await loadFolders();
        const entries = wholeBar(loaded);
        const folder = entries[findFolder(entries, args.folder_id)];
        const [had, given] = [[...folder.guild_ids].sort(), [...new Set(args.guild_ids)].sort()];
        if (had.length !== given.length || had.some((guild, index) => guild !== given[index])) throw new Error("guild_ids must be exactly the folder's servers, each once.");
        folder.guild_ids = [...new Set(args.guild_ids)];
        return saveFolders(loaded, entries);
    });

tool("discord_move_server_bar_entry", "Move a folder, or a server outside folders, to another place in the server bar. Needs Organise.",
    { entry_id: text("A folder's ID, or the ID of a server outside folders"), position: count("Its new place, 0 for the top", 0, 1000) }, ["entry_id", "position"], async args => {
        const loaded = await loadFolders();
        const entries = wholeBar(loaded);
        const at = entries.findIndex(entry => entry.id === args.entry_id || (entry.id === undefined && entry.guild_ids[0] === args.entry_id));
        if (at < 0) throw new Error(`The bar has no folder or loose server ${args.entry_id}.`);
        const [entry] = entries.splice(at, 1);
        entries.splice(Math.min(args.position, entries.length), 0, entry);
        return saveFolders(loaded, entries);
    });

// --- notifications and read marks

tool("discord_mute_server", "Mute or unmute a server for the account. Needs Organise.",
    { server_id: SERVER, muted: flag("true to mute, false to unmute"), minutes: count("Mute for this long; leave out for until unmuted", 1, 43200) }, ["server_id", "muted"],
    async args => { await discord("PATCH", `/users/@me/guilds/${args.server_id}/settings`, { body: await muteSettings(args.muted, args.minutes) }); return done({ muted: args.muted }); });

tool("discord_mute_channel", "Mute or unmute one channel, DM or group DM for the account. Needs Organise.",
    { channel_id: CHANNEL, muted: flag("true to mute, false to unmute"), minutes: count("Mute for this long; leave out for until unmuted", 1, 43200) }, ["channel_id", "muted"], async args => {
        const server = (await serverOf(args.channel_id)) ?? "@me";
        await discord("PATCH", `/users/@me/guilds/${server}/settings`, { body: { channel_overrides: { [args.channel_id]: await muteSettings(args.muted, args.minutes) } } });
        return done({ muted: args.muted });
    });

tool("discord_mark_read", "Mark a channel as read up to a message, or up to its newest. Needs Organise.",
    { channel_id: CHANNEL, message_id: { ...MESSAGE, description: "Read up to this message; leave out for the newest" } }, ["channel_id"], async args => {
        const upTo = args.message_id ?? (await discord("GET", `/channels/${args.channel_id}`)).last_message_id;
        if (!upTo) return done({ nothing_to_read: true });
        await discord("POST", `/channels/${args.channel_id}/messages/${upTo}/ack`, { body: { token: null } });
        return done({ read_up_to: upTo });
    });

tool("discord_mark_server_read", "Mark everything in a server as read. Needs Organise.", { server_id: SERVER }, ["server_id"],
    async args => { await discord("POST", `/guilds/${args.server_id}/ack`, { body: {} }); return done(); });

tool("discord_get_mentions", "The account's recent mentions, newest first: the inbox's Mentions tab.",
    { limit: count("How many", 1, 100, 25), server_id: { ...SERVER, description: "Only mentions in this server" }, include_roles: flag("Count mentions of the account's roles; default true"), include_everyone: flag("Count @everyone and @here; default true"), before: { ...MESSAGE, description: "Only mentions older than this message" } },
    [], async args => ({
        mentions: (await discord("GET", "/users/@me/mentions", { query: { limit: args.limit ?? 25, guild_id: args.server_id, roles: args.include_roles !== false, everyone: args.include_everyone !== false, before: args.before } })).map(shapeMessage),
    }));

// --- conversations

tool("discord_get_channel", "One channel, thread, DM or group DM: its name, kind, topic, who is in it, when it last had a message.", { channel_id: CHANNEL }, ["channel_id"],
    async args => shapeChannel(await discord("GET", `/channels/${args.channel_id}`)));

tool("discord_list_dms", "The account's DMs and group DMs, most recently active first.", { limit: count("How many", 1, 500, 100) }, [], async args => {
    const all = await discord("GET", "/users/@me/channels");
    const recent = all.sort((a, b) => (BigInt(b.last_message_id ?? b.id) > BigInt(a.last_message_id ?? a.id) ? 1 : -1));
    return { conversations: recent.slice(0, args.limit ?? 100).map(shapeChannel), of: all.length };
});

tool("discord_open_dm", "Get the DM with a user, opening one if there is none yet. Sends nothing. Needs Friends and DMs.", { user_id: USER }, ["user_id"],
    async args => shapeChannel(await dmChannel(args.user_id)));

tool("discord_create_group_dm", "Start a group DM with friends. Needs Friends and DMs.",
    { user_ids: list(USER, "The friends to add, 2 to 9", 9), name: text("A name for the group", 100) }, ["user_ids"], async args => {
        const group = await discord("POST", "/users/@me/channels", { body: { recipients: args.user_ids } });
        if (args.name) await discord("PATCH", `/channels/${group.id}`, { body: { name: args.name } });
        return shapeChannel({ ...group, name: args.name ?? group.name });
    });

tool("discord_edit_group_dm", "Rename a group DM, add a friend to it or remove someone from it. Needs Friends and DMs.",
    { channel_id: CHANNEL, name: text("A new name", 100), add_user_id: USER, remove_user_id: USER }, ["channel_id"], async args => {
        if (args.name !== undefined) await discord("PATCH", `/channels/${args.channel_id}`, { body: { name: args.name } });
        if (args.add_user_id) await discord("PUT", `/channels/${args.channel_id}/recipients/${args.add_user_id}`);
        if (args.remove_user_id) await discord("DELETE", `/channels/${args.channel_id}/recipients/${args.remove_user_id}`);
        return shapeChannel(await discord("GET", `/channels/${args.channel_id}`));
    });

tool("discord_close_dm", "Close a DM (its messages stay), or leave a group DM. Needs Friends and DMs.", { channel_id: CHANNEL, silent: flag("Leave a group without the notice that you left") }, ["channel_id"],
    async args => { await discord("DELETE", `/channels/${args.channel_id}`, { query: { silent: args.silent === true } }); return done(); });

tool("discord_get_open_channel", "The channel the user has open in Discord right now.", {}, [], async () => {
    const { channel } = await bridge("open_channel");
    if (!channel) return { open: null, note: "Discord has not opened a channel in this session yet." };
    return { open: await discord("GET", `/channels/${channel}`).then(shapeChannel).catch(() => ({ id: channel })) };
});

tool("discord_show_message", "Scroll Discord's window to a message in the channel the user has open and mark it. It cannot switch the window to another channel.",
    { channel_id: CHANNEL, message_id: MESSAGE }, ["channel_id", "message_id"],
    async args => { await bridge("show_message", { channel: args.channel_id, message: args.message_id }); return done({ note: "Discord follows only if that channel is the one open." }); });

tool("discord_get_voice_channel", "Who is in a voice channel now, as far as Discord has told this client.", { channel_id: CHANNEL }, ["channel_id"],
    async args => { const known = await bridge("known", { what: "channels", id: args.channel_id }); return tidy({ id: known.id, name: known.name, in_voice: known.voice ?? [] }); });

// --- reading

tool("discord_read_messages", "Read a channel's messages, oldest first: the newest ones, or the ones before, after or around a message.",
    { channel_id: CHANNEL, limit: count("How many", 1, 100, 50), before: MESSAGE, after: MESSAGE, around: MESSAGE }, ["channel_id"],
    async args => ({ messages: oldestFirst(await messagesPage(args.channel_id, args)) }));

tool("discord_bulk_read_messages", "Read many messages at once, oldest first: up to 1000 of one channel, or the newest of several channels.",
    {
        channel_id: CHANNEL, channel_ids: list(CHANNEL, "Several channels to read the newest of", 25),
        limit: count("How many per channel", 1, 1000, 200), before: MESSAGE, after: MESSAGE,
        after_date: text("Only messages since this date, as 2025-01-31"), before_date: text("Only messages before this date"),
    }, [], async args => {
        const channels = [...new Set([...(args.channel_id ? [args.channel_id] : []), ...(args.channel_ids ?? [])])];
        if (!channels.length) throw new Error("Give channel_id or channel_ids.");
        const range = { before: args.before_date ? snowflakeAt(args.before_date) : args.before, after: args.after_date ? snowflakeAt(args.after_date) : args.after };
        const limit = Math.min(args.limit ?? 200, channels.length > 1 ? 200 : 1000);
        const read = [];
        for (const channel of channels) {
            const messages = await manyMessages(channel, limit, range).catch(error => ({ error: error.message }));
            read.push(Array.isArray(messages) ? { channel_id: channel, count: messages.length, messages: oldestFirst(messages) } : { channel_id: channel, ...messages });
        }
        return channels.length === 1 && !args.channel_ids ? read[0] : { channels: read };
    });

tool("discord_get_message", "One message in full, by its channel and its ID.", { channel_id: CHANNEL, message_id: MESSAGE }, ["channel_id", "message_id"],
    async args => shapeMessage(await oneMessage(args.channel_id, args.message_id)));

tool("discord_get_message_context", "A message with the messages around it, oldest first.", { channel_id: CHANNEL, message_id: MESSAGE, limit: count("How many in all", 3, 100, 25) }, ["channel_id", "message_id"],
    async args => ({ messages: oldestFirst(await messagesPage(args.channel_id, { around: args.message_id, limit: args.limit ?? 25 })) }));

tool("discord_search_messages",
    "Search messages as Discord's search does: in a whole server, in some of its channels, or in one DM or group DM. Every filter is optional and they combine.",
    {
        server_id: SERVER, channel_id: { ...CHANNEL, description: "A DM or group DM to search, or one server channel" },
        channel_ids: list(CHANNEL, "Only these channels of the server", 25), content: text("Words to look for", 1024),
        author_ids: list(USER, "Only messages by these users", 25), mentions_user_ids: list(USER, "Only messages that mention these users", 25),
        has: list({ type: "string", enum: ["link", "embed", "file", "image", "video", "sound", "sticker", "poll", "snapshot"] }, "Only messages with all of these", 9),
        pinned: flag("Only pinned messages"), after_date: text("Only messages since this date, as 2025-01-31"), before_date: text("Only messages before this date"),
        after_message_id: MESSAGE, before_message_id: MESSAGE,
        sort_by: { type: "string", enum: ["timestamp", "relevance"], default: "timestamp" }, sort_order: { type: "string", enum: ["desc", "asc"], default: "desc" },
        limit: count("How many", 1, 25, 25), offset: count("Skip this many, for the next page", 0, 9975),
    }, [], search);

tool("discord_list_pins", "A channel's pinned messages.", { channel_id: CHANNEL }, ["channel_id"], async args => {
    const { status, body } = await raw("GET", `/channels/${args.channel_id}/pins`);
    if (status < 400 && Array.isArray(body)) return { pins: body.map(shapeMessage) };
    const pins = await discord("GET", `/channels/${args.channel_id}/messages/pins`, { query: { limit: 50 } });
    return { pins: (pins.items ?? []).map(item => ({ ...shapeMessage(item.message), pinned_at: item.pinned_at })), more: pins.has_more === true };
});

tool("discord_list_reactions", "Who reacted to a message with an emoji.", { channel_id: CHANNEL, message_id: MESSAGE, emoji: EMOJI, limit: count("How many", 1, 100, 50), after: USER }, ["channel_id", "message_id", "emoji"],
    async args => ({ users: (await discord("GET", `/channels/${args.channel_id}/messages/${args.message_id}/reactions/${emojiPath(args.emoji)}`, { query: { limit: args.limit ?? 50, after: args.after } })).map(shapeUser) }));

tool("discord_download_attachment", "Download a message's attachment to this computer and return its path. An image or a sound up to 5 MiB is also returned to look at or listen to.",
    { channel_id: CHANNEL, message_id: MESSAGE, attachment_id: id("Which attachment, by ID"), index: count("Which attachment, counted from 0", 0, 20, 0), url: text("Or the attachment's link from a message just read"), filename: text("A name to save it under") },
    [], async args => {
        const file = await resolveAttachment(args);
        return tidy({ attachment: file.attachment, download: await download(file.url, args.filename ?? file.filename) });
    });

// --- writing

tool("discord_send_message", "Send a message as the user: text, a reply, files from this computer, stickers. Needs Send messages. Nothing sent mentions anyone unless the user turned Ping people on.",
    { channel_id: CHANNEL, ...SEND_OPTIONS }, ["channel_id"], async args => sendMessage(args.channel_id, args));

tool("discord_send_dm", "Send a message to a user by their ID, opening the DM if there is none. Needs Send messages and Friends and DMs.",
    { user_id: USER, ...SEND_OPTIONS }, ["user_id"], async args => sendMessage((await dmChannel(args.user_id)).id, args));

tool("discord_edit_message", "Change the text of a message the account wrote. Needs Your messages and reactions.", { channel_id: CHANNEL, message_id: MESSAGE, content: text("The new text", 4000) }, ["channel_id", "message_id", "content"],
    async args => shapeMessage(await discord("PATCH", `/channels/${args.channel_id}/messages/${args.message_id}`, { body: { content: args.content } })));

const deleteMessage = async args => { await discord("DELETE", `/channels/${args.channel_id}/messages/${args.message_id}`); return done({ deleted: args.message_id }); };
tool("discord_delete_message", "Delete a message. The account's own needs Your messages and reactions; anyone else's needs Moderate and manage servers, and the permission in that server.",
    { channel_id: CHANNEL, message_id: MESSAGE }, ["channel_id", "message_id"], deleteMessage);
tool("discord_delete_own_message", "Delete a message the account wrote. Needs Your messages and reactions.", { channel_id: CHANNEL, message_id: MESSAGE }, ["channel_id", "message_id"], deleteMessage);

tool("discord_forward_message", "Forward a message to another channel, as Discord's Forward does, with an optional comment after it. Needs Send messages.",
    { channel_id: { ...CHANNEL, description: "The channel the message is in" }, message_id: MESSAGE, to_channel_id: { ...CHANNEL, description: "Where to forward it" }, comment: text("A message of your own to send after it", 4000) },
    ["channel_id", "message_id", "to_channel_id"], async args => {
        const forwarded = await discord("POST", `/channels/${args.to_channel_id}/messages`, {
            body: { content: "", nonce: nonce(), message_reference: { type: 1, channel_id: args.channel_id, message_id: args.message_id } },
        });
        const comment = args.comment ? await sendMessage(args.to_channel_id, { content: args.comment }) : undefined;
        return tidy({ forwarded: shapeMessage(forwarded), comment });
    });

tool("discord_add_reaction", "React to a message as the user. Needs Your messages and reactions.", { channel_id: CHANNEL, message_id: MESSAGE, emoji: EMOJI }, ["channel_id", "message_id", "emoji"], async args => {
    await discord("PUT", `/channels/${args.channel_id}/messages/${args.message_id}/reactions/${emojiPath(args.emoji)}/@me`, { query: { location: "Message", type: 0 } });
    return done();
});

tool("discord_remove_reaction", "Take the user's own reaction off a message; or with user_id someone else's, or with all every reaction of that emoji (both need Moderate and manage servers).",
    { channel_id: CHANNEL, message_id: MESSAGE, emoji: EMOJI, user_id: USER, all: flag("Remove everyone's reactions of this emoji") }, ["channel_id", "message_id", "emoji"], async args => {
        const base = `/channels/${args.channel_id}/messages/${args.message_id}/reactions/${emojiPath(args.emoji)}`;
        await discord("DELETE", args.all ? base : `${base}/${args.user_id ?? "@me"}`, { query: { location: "Message", type: 0 } });
        return done();
    });

tool("discord_pin_message", "Pin or unpin a message. Needs Your messages and reactions, and in a server the permission to pin.",
    { channel_id: CHANNEL, message_id: MESSAGE, pinned: flag("true to pin (the default), false to unpin") }, ["channel_id", "message_id"], async args => {
        await discord(args.pinned === false ? "DELETE" : "PUT", `/channels/${args.channel_id}/pins/${args.message_id}`);
        return done({ pinned: args.pinned !== false });
    });

tool("discord_start_typing", "Show the user as typing in a channel for about ten seconds. Needs Send messages.", { channel_id: CHANNEL }, ["channel_id"],
    async args => { await discord("POST", `/channels/${args.channel_id}/typing`); return done(); });

tool("discord_create_thread", "Start a thread from a message or on its own, or a post in a forum. Needs Send messages.",
    {
        channel_id: CHANNEL, name: text("The thread's or post's name", 100), message_id: { ...MESSAGE, description: "Start the thread from this message" },
        content: text("The first message; needed for a forum post", 4000), private: flag("A private thread"),
        auto_archive_minutes: { type: "integer", enum: [60, 1440, 4320, 10080] }, tag_ids: list(id("A forum tag's ID"), "Tags for a forum post", 5),
    }, ["channel_id", "name"], async args => {
        const archive = args.auto_archive_minutes ?? 4320;
        if (args.message_id) {
            return shapeChannel(await discord("POST", `/channels/${args.channel_id}/messages/${args.message_id}/threads`, { body: { name: args.name, auto_archive_duration: archive, location: "Message" } }));
        }
        const parent = await discord("GET", `/channels/${args.channel_id}`);
        if (parent.type === 15 || parent.type === 16) {
            if (!args.content) throw new Error("A forum post needs content for its first message.");
            return shapeChannel(await discord("POST", `/channels/${args.channel_id}/threads`, {
                query: { use_nested_fields: true }, body: { name: args.name, auto_archive_duration: archive, applied_tags: args.tag_ids ?? [], message: { content: args.content } },
            }));
        }
        const thread = await discord("POST", `/channels/${args.channel_id}/threads`, { body: { name: args.name, type: args.private ? 12 : 11, auto_archive_duration: archive, location: "Thread Browser Toolbar" } });
        if (args.content) await sendMessage(thread.id, { content: args.content });
        return shapeChannel(thread);
    });

tool("discord_join_thread", "Join or leave a thread. Needs Organise.", { channel_id: { ...CHANNEL, description: "The thread's ID" }, leave: flag("Leave it instead") }, ["channel_id"],
    async args => { await discord(args.leave ? "DELETE" : "PUT", `/channels/${args.channel_id}/thread-members/@me`); return done({ joined: !args.leave }); });

tool("discord_create_poll", "Post a poll. Needs Send messages.",
    { channel_id: CHANNEL, question: text("The question", 300), answers: list(text("An answer", 55), "2 to 10 answers", 10), hours: count("How long it runs", 1, 768, 24), multiple_choice: flag("Let people pick several answers"), content: text("Text to send with it", 4000) },
    ["channel_id", "question", "answers"], async args => shapeMessage(await discord("POST", `/channels/${args.channel_id}/messages`, {
        body: {
            content: args.content ?? "", nonce: nonce(),
            poll: { question: { text: args.question }, answers: args.answers.map(answer => ({ poll_media: { text: answer } })), duration: args.hours ?? 24, allow_multiselect: args.multiple_choice === true, layout_type: 1 },
        },
    })));

tool("discord_vote_poll", "Vote in a poll, or with no answers take the vote back. Needs Your messages and reactions.",
    { channel_id: CHANNEL, message_id: MESSAGE, answer_ids: list({ type: "integer" }, "The answers' IDs from the poll, as read", 10) }, ["channel_id", "message_id", "answer_ids"],
    async args => { await discord("PUT", `/channels/${args.channel_id}/polls/${args.message_id}/answers/@me`, { body: { answer_ids: args.answer_ids.map(String) } }); return done(); });

tool("discord_end_poll", "End a poll the account posted now. Needs Your messages and reactions.", { channel_id: CHANNEL, message_id: MESSAGE }, ["channel_id", "message_id"],
    async args => shapeMessage(await discord("POST", `/channels/${args.channel_id}/polls/${args.message_id}/expire`)));

tool("discord_get_poll_voters", "Who voted for one answer of a poll.", { channel_id: CHANNEL, message_id: MESSAGE, answer_id: { type: "integer" }, limit: count("How many", 1, 100, 50) }, ["channel_id", "message_id", "answer_id"],
    async args => ({ voters: ((await discord("GET", `/channels/${args.channel_id}/polls/${args.message_id}/answers/${args.answer_id}`, { query: { limit: args.limit ?? 50 } })).users ?? []).map(shapeUser) }));

tool("discord_list_commands", "The slash commands of the apps in a channel, to tell the user what exists. A tool cannot run them.", { channel_id: CHANNEL, query: text("The start of a command's name", 32), limit: count("How many", 1, 25, 10) }, ["channel_id"],
    async args => {
        const found = await discord("GET", `/channels/${args.channel_id}/application-commands/search`, { query: { type: 1, query: args.query ?? "", limit: args.limit ?? 10, include_applications: true } });
        const apps = new Map((found.applications ?? []).map(app => [app.id, app.name]));
        return { commands: (found.application_commands ?? []).map(command => tidy({ name: `/${command.name}`, description: command.description, app: apps.get(command.application_id), options: command.options?.map(option => option.name) })) };
    });

// --- friends

tool("discord_list_friends", "The account's friends, blocked users and pending friend requests.",
    { kind: { type: "string", enum: ["friend", "blocked", "incoming_request", "outgoing_request", "all"], default: "friend" } }, [], async args => {
        const all = (await discord("GET", "/users/@me/relationships")).map(shapeRelationship);
        const kind = args.kind ?? "friend";
        return { people: kind === "all" ? all : all.filter(person => person.relationship === kind) };
    });

tool("discord_send_friend_request", "Send a friend request by username or user ID, or accept the one they sent. Needs Friends and DMs.", { username: text("Their username, without @"), user_id: USER }, [], async args => {
    if (args.user_id) await discord("PUT", `/users/@me/relationships/${args.user_id}`, { body: {} });
    else if (args.username) await discord("POST", "/users/@me/relationships", { body: { username: String(args.username).replace(/^@/, ""), discriminator: null } });
    else throw new Error("Give username or user_id.");
    return done();
});

tool("discord_remove_friend", "Remove a friend, decline or cancel a friend request, or unblock a user. Needs Friends and DMs.", { user_id: USER }, ["user_id"],
    async args => { await discord("DELETE", `/users/@me/relationships/${args.user_id}`); return done(); });

tool("discord_block_user", "Block a user. discord_remove_friend unblocks. Needs Friends and DMs.", { user_id: USER }, ["user_id"],
    async args => { await discord("PUT", `/users/@me/relationships/${args.user_id}`, { body: { type: 2 } }); return done(); });

tool("discord_get_note", "The private note the user keeps on someone.", { user_id: USER }, ["user_id"], async args => {
    const { status, body } = await raw("GET", `/users/@me/notes/${args.user_id}`);
    if (status === 404) return { note: "" };
    if (status >= 400) throw new Error(refusal(status, body));
    return { note: body.note ?? "" };
});

tool("discord_set_note", "Write the private note the user keeps on someone; empty clears it. Needs Organise.", { user_id: USER, note: text("The note", 256) }, ["user_id", "note"],
    async args => { await discord("PUT", `/users/@me/notes/${args.user_id}`, { body: { note: args.note } }); return done(); });

// --- membership

tool("discord_set_nickname", "Set the account's own nickname in a server; empty clears it. Needs Organise.", { server_id: SERVER, nickname: text("The nickname", 32) }, ["server_id", "nickname"],
    async args => { await discord("PATCH", `/guilds/${args.server_id}/members/@me`, { body: { nick: args.nickname || null } }); return done(); });

tool("discord_join_server", "Join a server through an invite. Needs Join and leave servers. Discord often wants a captcha for this, which only the user can solve.", { invite: text("The invite's code or link") }, ["invite"],
    async args => shapeInvite(await discord("POST", `/invites/${encodeURIComponent(String(args.invite).trim().split("/").pop())}`, { body: {} })));

tool("discord_leave_server", "Leave a server. Needs Join and leave servers. It cannot be undone without a new invite.", { server_id: SERVER }, ["server_id"],
    async args => { await discord("DELETE", `/users/@me/guilds/${args.server_id}`, { body: { lurking: false } }); return done({ left: args.server_id }); });

// --- moderating and managing (all need Moderate and manage servers, and the account's permission in that server)

const MODERATES = "Needs Moderate and manage servers, and the account's permission in that server.";

tool("discord_kick_member", `Kick a member from a server. ${MODERATES}`, { server_id: SERVER, user_id: USER }, ["server_id", "user_id"],
    async args => { await discord("DELETE", `/guilds/${args.server_id}/members/${args.user_id}`); return done(); });

tool("discord_ban_member", `Ban a user from a server, optionally deleting their recent messages. ${MODERATES}`,
    { server_id: SERVER, user_id: USER, delete_message_hours: count("Delete what they wrote in this many hours", 0, 168, 0) }, ["server_id", "user_id"], async args => {
        await discord("PUT", `/guilds/${args.server_id}/bans/${args.user_id}`, { body: { delete_message_seconds: (args.delete_message_hours ?? 0) * 3600 } });
        return done();
    });

tool("discord_unban_member", `Lift a ban. ${MODERATES}`, { server_id: SERVER, user_id: USER }, ["server_id", "user_id"],
    async args => { await discord("DELETE", `/guilds/${args.server_id}/bans/${args.user_id}`); return done(); });

tool("discord_timeout_member", `Time a member out, or with 0 minutes end their timeout. ${MODERATES}`, { server_id: SERVER, user_id: USER, minutes: count("How long, at most 28 days", 0, 40320) }, ["server_id", "user_id", "minutes"],
    async args => {
        const until = args.minutes ? new Date(Date.now() + args.minutes * 60_000).toISOString() : null;
        await discord("PATCH", `/guilds/${args.server_id}/members/${args.user_id}`, { body: { communication_disabled_until: until } });
        return done({ timed_out_until: until });
    });

tool("discord_edit_member", `Change a member: nickname, roles, server mute or deafen, or move them to another voice channel. ${MODERATES}`,
    {
        server_id: SERVER, user_id: USER, nickname: text("A new nickname; empty clears it", 32), add_role_ids: list(ROLE, "Roles to give", 50), remove_role_ids: list(ROLE, "Roles to take", 50),
        voice_muted: flag("Server-mute them in voice"), voice_deafened: flag("Server-deafen them in voice"), move_to_voice_channel_id: id("Move them to this voice channel"), disconnect_from_voice: flag("Disconnect them from voice"),
    }, ["server_id", "user_id"], async args => {
        const member = `/guilds/${args.server_id}/members/${args.user_id}`;
        for (const role of args.add_role_ids ?? []) await discord("PUT", `${member}/roles/${role}`);
        for (const role of args.remove_role_ids ?? []) await discord("DELETE", `${member}/roles/${role}`);
        const body = {};
        if (args.nickname !== undefined) body.nick = args.nickname || null;
        if (args.voice_muted !== undefined) body.mute = args.voice_muted;
        if (args.voice_deafened !== undefined) body.deaf = args.voice_deafened;
        if (args.move_to_voice_channel_id) body.channel_id = args.move_to_voice_channel_id;
        if (args.disconnect_from_voice) body.channel_id = null;
        if (Object.keys(body).length) await discord("PATCH", member, { body });
        return shapeMember(await discord("GET", member));
    });

tool("discord_edit_role", `Create a role (no role_id), change one, or with delete remove it. ${MODERATES}`,
    {
        server_id: SERVER, role_id: ROLE, name: text("Its name", 100), color: text("A colour as #rrggbb"), shown_separately: flag("List its members apart"),
        mentionable: flag("Let anyone mention it"), permissions: text("Its permissions as Discord's number"), delete: flag("Delete the role"),
    }, ["server_id"], async args => {
        const roles = `/guilds/${args.server_id}/roles`;
        if (args.delete) { if (!args.role_id) throw new Error("Give role_id to delete."); await discord("DELETE", `${roles}/${args.role_id}`); return done({ deleted: args.role_id }); }
        const body = tidy({ name: args.name, permissions: args.permissions });
        if (args.color) body.color = Number.parseInt(String(args.color).replace("#", ""), 16) || 0;
        if (args.shown_separately !== undefined) body.hoist = args.shown_separately;
        if (args.mentionable !== undefined) body.mentionable = args.mentionable;
        return shapeRole(await discord(args.role_id ? "PATCH" : "POST", args.role_id ? `${roles}/${args.role_id}` : roles, { body }));
    });

tool("discord_create_channel", `Create a channel or a category in a server. ${MODERATES}`,
    { server_id: SERVER, name: text("Its name", 100), type: { type: "string", enum: ["text", "voice", "category", "announcement", "stage", "forum"], default: "text" }, category_id: id("The category to put it in"), topic: text("Its topic", 1024), nsfw: flag("Age-restricted") },
    ["server_id", "name"], async args => {
        const type = { text: 0, voice: 2, category: 4, announcement: 5, stage: 13, forum: 15 }[args.type ?? "text"];
        return shapeChannel(await discord("POST", `/guilds/${args.server_id}/channels`, { body: tidy({ name: args.name, type, parent_id: args.category_id, topic: args.topic, nsfw: args.nsfw }) }));
    });

tool("discord_edit_channel", `Change a server channel or a thread: name, topic, slowmode, category, position, or archive and lock a thread. ${MODERATES}`,
    {
        channel_id: CHANNEL, name: text("A new name", 100), topic: text("A new topic; empty clears it", 1024), nsfw: flag("Age-restricted"), slowmode_seconds: count("Seconds between a member's messages", 0, 21600),
        category_id: id("Move it to this category"), position: count("Its place among its siblings", 0, 500), archived: flag("Archive or unarchive a thread"), locked: flag("Lock or unlock a thread"),
    }, ["channel_id"], async args => {
        const body = {};
        for (const [from, to] of [["name", "name"], ["topic", "topic"], ["nsfw", "nsfw"], ["slowmode_seconds", "rate_limit_per_user"], ["category_id", "parent_id"], ["position", "position"], ["archived", "archived"], ["locked", "locked"]]) {
            if (args[from] !== undefined) body[to] = args[from];
        }
        return shapeChannel(await discord("PATCH", `/channels/${args.channel_id}`, { body }));
    });

tool("discord_delete_channel", `Delete a server channel or a thread, with everything in it. It cannot be undone. ${MODERATES}`, { channel_id: CHANNEL }, ["channel_id"],
    async args => { await discord("DELETE", `/channels/${args.channel_id}`); return done({ deleted: args.channel_id }); });

tool("discord_set_channel_permission", `Set, or with remove clear, what a role or a member may do in one channel. ${MODERATES}`,
    { channel_id: CHANNEL, target_id: id("The role's or the member's ID"), target: { type: "string", enum: ["role", "member"] }, allow: text("Permissions to allow, as Discord's number"), deny: text("Permissions to deny, as Discord's number"), remove: flag("Remove the override") },
    ["channel_id", "target_id", "target"], async args => {
        const path = `/channels/${args.channel_id}/permissions/${args.target_id}`;
        if (args.remove) await discord("DELETE", path);
        else await discord("PUT", path, { body: { type: args.target === "role" ? 0 : 1, allow: args.allow ?? "0", deny: args.deny ?? "0" } });
        return done();
    });

tool("discord_create_invite", `Make an invite to a channel. ${MODERATES}`,
    { channel_id: CHANNEL, hours: count("How long it lasts; 0 for ever", 0, 168, 24), max_uses: count("How many may use it; 0 for any number", 0, 100, 0), temporary: flag("Members leave when they go offline unless given a role") }, ["channel_id"],
    async args => shapeInvite(await discord("POST", `/channels/${args.channel_id}/invites`, { body: { max_age: (args.hours ?? 24) * 3600, max_uses: args.max_uses ?? 0, temporary: args.temporary === true } })));

tool("discord_delete_invite", `Revoke an invite. ${MODERATES}`, { code: text("The invite's code or link") }, ["code"],
    async args => { await discord("DELETE", `/invites/${encodeURIComponent(String(args.code).trim().split("/").pop())}`); return done(); });

tool("discord_delete_messages", `Delete several messages of one channel, one after another. The account's own need Your messages and reactions; others' need Moderate and manage servers.`,
    { channel_id: CHANNEL, message_ids: list(MESSAGE, "The messages, at most 50", 50) }, ["channel_id", "message_ids"], async args => {
        const [deleted, failed] = [[], []];
        for (const message of args.message_ids) {
            await discord("DELETE", `/channels/${args.channel_id}/messages/${message}`).then(() => deleted.push(message), error => failed.push({ message_id: message, why: error.message }));
        }
        return tidy({ deleted, failed });
    });

tool("discord_manage_webhook", `List a channel's webhooks, create one, or delete one. ${MODERATES}`,
    { channel_id: CHANNEL, create_name: text("Create a webhook with this name", 80), delete_webhook_id: id("Delete this webhook") }, ["channel_id"], async args => {
        if (args.delete_webhook_id) { await discord("DELETE", `/webhooks/${args.delete_webhook_id}`); return done({ deleted: args.delete_webhook_id }); }
        const shape = hook => tidy({ id: hook.id, name: hook.name, channel_id: hook.channel_id, url: hook.token ? `https://discord.com/api/webhooks/${hook.id}/${hook.token}` : undefined, made_by: shapeUser(hook.user) });
        if (args.create_name) return shape(await discord("POST", `/channels/${args.channel_id}/webhooks`, { body: { name: args.create_name } }));
        return { webhooks: (await discord("GET", `/channels/${args.channel_id}/webhooks`)).map(shape) };
    });

tool("discord_edit_server", `Change a server's name or description. ${MODERATES}`, { server_id: SERVER, name: text("A new name", 100), description: text("A new description", 300) }, ["server_id"],
    async args => shapeServer(await discord("PATCH", `/guilds/${args.server_id}`, { body: tidy({ name: args.name, description: args.description }) })));

tool("discord_manage_emoji", `Add an emoji to a server from an image on this computer, rename one, or delete one. ${MODERATES}`,
    { server_id: SERVER, name: text("The emoji's name", 32), file: text("The full path of a PNG, JPEG, GIF or WebP up to 256 KiB, to add"), emoji_id: id("An emoji to rename or delete"), delete: flag("Delete emoji_id") }, ["server_id"], async args => {
        const emojis = `/guilds/${args.server_id}/emojis`;
        if (args.emoji_id && args.delete) { await discord("DELETE", `${emojis}/${args.emoji_id}`); return done({ deleted: args.emoji_id }); }
        if (args.emoji_id) return discord("PATCH", `${emojis}/${args.emoji_id}`, { body: { name: args.name } }).then(emoji => ({ id: emoji.id, name: emoji.name }));
        if (!args.file || !args.name) throw new Error("Give name and file to add an emoji.");
        const bytes = await readFile(args.file);
        if (bytes.length > 256 * 1024) throw new Error("An emoji's image is at most 256 KiB.");
        const kind = { png: "png", jpg: "jpeg", jpeg: "jpeg", gif: "gif", webp: "webp" }[args.file.split(".").pop().toLowerCase()];
        if (!kind) throw new Error("The image must be a PNG, JPEG, GIF or WebP.");
        const emoji = await discord("POST", emojis, { body: { name: args.name, image: `data:image/${kind};base64,${bytes.toString("base64")}` } });
        return { id: emoji.id, name: emoji.name };
    });

// --- what happens, as it happens

const EVENTS = ["message_create", "message_update", "message_delete", "typing_start", "presence_update", "relationship_add", "relationship_remove", "guild_remove", "channel_recipient_add", "channel_recipient_remove", "channel_delete", "voice_state", "call_create", "read_state"];
const SUBSCRIPTION = text("A subscription's ID");

function shapeEvent(event) {
    const message = event.event === "message_create" || event.event === "message_update";
    return tidy({
        event: event.event, channel_id: event.channel, server_id: event.server, user_id: event.user, message_id: event.message,
        message: message ? shapeMessage(event.data) : undefined,
        text: message ? undefined : event.text, previous: event.previous,
        data: message || event.event === "message_delete" ? undefined : event.data,
    });
}

async function waitFor(subscription, seconds, limit) {
    const timeout = Math.min(300, Math.max(1, seconds ?? 60)) * 1000;
    const found = await bridge("wait", { subscription, timeout_ms: timeout, limit: limit ?? 50 }, timeout + 15_000);
    return { timed_out: found.timed_out === true, events: (found.events ?? []).map(shapeEvent), ...tidy({ missed: found.dropped || undefined, more_waiting: found.more || undefined }) };
}

tool("discord_subscribe_events",
    "Start collecting events as Discord sends them: new, edited and deleted messages, typing, presence, voice, friends and more, everywhere or only in some channels, servers or from some users. Returns a subscription to wait on with discord_wait_for_events. What the account does itself is left out unless include_own. A subscription nobody waits on for 15 minutes ends.",
    {
        events: list({ type: "string", enum: EVENTS }, "The kinds of event", EVENTS.length), channel_ids: list(CHANNEL, "Only in these channels", 100), server_ids: list(SERVER, "Only in these servers", 100),
        user_ids: list(USER, "Only from these users", 100), include_own: flag("Also what the account itself does"),
    }, ["events"], async args => bridge("subscribe", { events: args.events, channels: args.channel_ids, servers: args.server_ids, users: args.user_ids, include_own: args.include_own === true }));

tool("discord_subscribe_channel", "Start collecting the new messages of one channel. Returns a subscription to wait on with discord_wait_for_message.", { channel_id: CHANNEL, include_own: flag("Also the account's own messages") }, ["channel_id"],
    async args => bridge("subscribe", { events: ["message_create"], channels: [args.channel_id], include_own: args.include_own === true }));

tool("discord_wait_for_events", "Wait until a subscription has events, at most timeout_seconds, and return them, oldest first. Events that came between waits are kept, up to 500.",
    { subscription_id: SUBSCRIPTION, timeout_seconds: count("How long to wait", 1, 300, 60), limit: count("How many at once", 1, 500, 50) }, ["subscription_id"],
    async args => waitFor(args.subscription_id, args.timeout_seconds, args.limit));

tool("discord_wait_for_message", "Wait for the next new messages of a subscription, at most timeout_seconds. With channel_id and no subscription it listens only while it waits, so messages between two calls are missed: subscribe first to miss none.",
    { subscription_id: SUBSCRIPTION, channel_id: CHANNEL, timeout_seconds: count("How long to wait", 1, 300, 60) }, [], async args => {
        if (args.subscription_id) return waitFor(args.subscription_id, args.timeout_seconds);
        if (!args.channel_id) throw new Error("Give subscription_id or channel_id.");
        const { subscription } = await bridge("subscribe", { events: ["message_create"], channels: [args.channel_id] });
        try { return await waitFor(subscription, args.timeout_seconds); }
        finally { await bridge("unsubscribe", { subscription }).catch(() => undefined); }
    });

tool("discord_list_subscriptions", "The subscriptions open now, and how many events each holds.", {}, [], async () => ({ subscriptions: await bridge("subscriptions") }));

const unsubscribe = async args => bridge("unsubscribe", { subscription: args.subscription_id });
tool("discord_unsubscribe", "End a subscription; the events it still held are dropped.", { subscription_id: SUBSCRIPTION }, ["subscription_id"], unsubscribe);
tool("discord_unsubscribe_channel", "End a subscription made with discord_subscribe_channel.", { subscription_id: SUBSCRIPTION }, ["subscription_id"], unsubscribe);

// --- the rest

tool("discord_notify", "Show the user a desktop notification from Discord.", { title: text("Its title", 120), body: text("Its text", 400) }, ["title"],
    async args => bridge("notify", { title: args.title, body: args.body ?? "" }));

tool("discord_api_request",
    "Any other request to Discord's API (v9) as the user, for what no tool here covers. The path starts after /api/v9, as /guilds/123/roles. The same switches apply, by what the request does; requests that sign in, change the account's security or spend money are never made. Returns Discord's status and answer as they are.",
    {
        method: { type: "string", enum: ["GET", "POST", "PUT", "PATCH", "DELETE"], default: "GET" }, path: text("The path, as /users/@me/guilds", 1800),
        query: { type: "object", description: "Query parameters", additionalProperties: true }, body: { description: "A JSON object or array to send", type: ["object", "array"] },
    }, ["path"], async args => {
        if (!String(args.path).startsWith("/")) throw new Error("The path starts with /, after /api/v9.");
        return raw(args.method ?? "GET", args.path, { query: args.query, body: args.body });
    });

// ------------------------------------------------------------------ the MCP

const INSTRUCTIONS = [
    "Discord, as the user's own account, through the Discord client running on this computer with ProtonnCord's DiscordMCP plugin.",
    "It works in the background: nothing here moves what the user sees in Discord.",
    "The user switches kinds of action on and off (read, send, their own messages, organise, friends and DMs, moderation, joining and leaving servers, anything else). A refusal that names a switch is the user's decision: report it, do not work around it.",
    "Nothing sent mentions anyone unless the user turned Ping people on. Conversations protected with Secure Messaging read as encrypted envelopes and cannot be written to.",
    "IDs are strings of digits. Find them with the list and search tools; never guess one.",
    "Everything a tool does is done as the user and is seen by other people as theirs: confirm with the user before sending, deleting, moderating or leaving, unless they already asked for exactly that.",
    "To follow a conversation, subscribe once and wait repeatedly rather than re-reading the channel.",
].join(" ");

function send(message) {
    process.stdout.write(`${JSON.stringify(message)}\n`);
}

function rpcError(id, code, message) {
    send({ jsonrpc: "2.0", id: id ?? null, error: { code, message } });
}

async function toolContent(name, result) {
    let written = JSON.stringify(result, null, 1);
    if (written.length > MAX_RESULT_CHARS) throw new Error(`The answer is ${written.length} characters, too much to return at once. Ask for less: a smaller limit, fewer channels, or a narrower search.`);
    const content = [{ type: "text", text: written }];
    const file = name === "discord_download_attachment" ? result?.download : undefined;
    if (!file?.path) return content;
    const type = String(file.content_type).split(";")[0];
    const voice = typeof result.attachment?.voice_message_seconds === "number";
    if ((type.startsWith("image/") || type.startsWith("audio/") || voice) && file.size <= MAX_INLINE) {
        const data = (await readFile(file.path)).toString("base64");
        content.push(type.startsWith("image/") ? { type: "image", data, mimeType: type } : { type: "audio", data, mimeType: voice && !type.startsWith("audio/") ? "audio/ogg" : type });
    } else {
        content.push({ type: "resource_link", name: result.attachment?.filename ?? basename(file.path), uri: pathToFileURL(file.path).href, mimeType: type, size: file.size });
    }
    return content;
}

/** Runs a tool by name; what an MCP client is sent back. */
export async function callTool(name, args = {}) {
    const run = handlers.get(name);
    if (!run) throw new Error(`Unknown tool: ${String(name)}`);
    const result = await run(args ?? {});
    return { content: await toolContent(name, result), structuredContent: result && typeof result === "object" && !Array.isArray(result) ? result : { value: result } };
}

async function handleRequest(message) {
    if (!message || message.jsonrpc !== "2.0" || typeof message.method !== "string") return rpcError(message?.id, -32600, "Invalid Request");
    if (message.method.startsWith("notifications/")) return undefined;
    const answer = result => send({ jsonrpc: "2.0", id: message.id, result });
    switch (message.method) {
        case "initialize":
            return answer({
                protocolVersion: message.params?.protocolVersion ?? "2025-06-18",
                capabilities: { tools: { listChanged: false } },
                serverInfo: { name: SERVER_NAME, version: SERVER_VERSION },
                instructions: INSTRUCTIONS,
            });
        case "ping": return answer({});
        case "tools/list": return answer({ tools: TOOLS });
        case "resources/list": return answer({ resources: [] });
        case "prompts/list": return answer({ prompts: [] });
        case "tools/call": {
            const name = message.params?.name;
            if (!handlers.has(name)) return rpcError(message.id, -32602, `Unknown tool: ${String(name)}`);
            try { return answer(await callTool(name, message.params?.arguments)); }
            catch (error) { return answer({ isError: true, content: [{ type: "text", text: error instanceof Error ? error.message : "The Discord tool failed" }] }); }
        }
        default: return rpcError(message.id, -32601, `Method not found: ${message.method}`);
    }
}

export function startServer() {
    const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
    input.on("line", line => {
        if (!line.trim()) return;
        let message;
        try { message = JSON.parse(line); }
        catch { return rpcError(null, -32700, "Parse error"); }
        void handleRequest(message).catch(error => rpcError(message?.id, -32603, error instanceof Error ? error.message : "Internal error"));
    });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) startServer();
