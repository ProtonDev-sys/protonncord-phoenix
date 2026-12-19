# DiscordMCP

DiscordMCP lets AI tools that speak the [Model Context Protocol](https://modelcontextprotocol.io) use your Discord: Claude, Codex, Cursor and the like. They read, search, send, react, organise your server bar, follow conversations as they happen and, if you allow it, moderate. 100 tools, one of which makes any other request Discord's API takes.

Everything a tool does, it does as you, through the Discord running on your computer. A tool never sees your account's token.

## Set it up

1. In Discord, open **ProtonnCord > Plugins > DiscordMCP**, switch it on and allow its permissions.
2. Under **Connect a tool** on that page, copy the entry for your tool and add it to the tool's MCP configuration. It runs `protonncord-discord-mcp.exe`, a small program installed beside the plugin; nothing else needs installing.

The entries look like this, with your own path:

```json
{ "mcpServers": { "discord": { "command": "C:\\Users\\you\\AppData\\Roaming\\ProtonnCord\\plugins\\protonncord.discord-mcp\\protonncord-discord-mcp.exe", "args": [] } } }
```

```toml
[mcp_servers.discord]
command = 'C:\Users\you\AppData\Roaming\ProtonnCord\plugins\protonncord.discord-mcp\protonncord-discord-mcp.exe'
```

Discord must be running for the tools to work. The page says whether a tool is connected.

## What tools may do

Each kind of action has a switch on the plugin's page. A tool that asks for something whose switch is off is told which switch, and that it is your decision.

| Switch | Covers | At first |
|---|---|---|
| Read | Servers, channels, messages, members, profiles, search, events | on |
| Send messages | Messages, replies, files, threads, forum posts, polls, typing | on |
| Ping people | While off, nothing a tool sends mentions anyone, whatever it writes | off |
| Your messages and reactions | Edit, delete and pin; your reactions; votes in polls | on |
| Organise | Server folders, mutes, read marks, notes, your nickname and status | on |
| Friends and DMs | Friend requests, blocks, opening DMs, group DMs | off |
| Moderate and manage servers | Members, roles, channels, invites, webhooks, emojis, other people's messages | off |
| Join and leave servers | Invites and leaving | off |
| Anything else | Every other request, such as changing your profile or deleting a server you own | off |

Deleting a message is yours under *Your messages and reactions* when you wrote it, and moderation when someone else did. Closing a DM is under *Friends and DMs*; deleting a server's channel is moderation.

## What is never done

Whatever the switches say, ProtonnCord makes no request for a plugin that signs in or out, changes your password, email, phone number or two-factor settings, deletes or disables the account, authorises another program to use it, or touches billing, purchases, gifts or boosts. See [`actions.request`](plugin-api.md#protoncordactions-v1-actions-since-19).

Conversations you protect with Secure Messaging read as the encrypted envelopes Discord stores, and nothing can be written to them: it would leave unencrypted.

Your email address and phone number are taken out of what a tool is told about your account.

Requests are paced: about five reads a second and one change a second after a short burst, so a tool that loops cannot get your account limited.

## What it cannot do

- Join or speak in voice. It can say who is in a voice channel.
- Run slash commands or press a message's buttons. It can list the commands a channel has.
- Move Discord's window to another channel. It can scroll the open channel to a message.
- Say who is online without waiting for it: subscribe to `presence_update`.
- Set a reason for the audit log on moderation actions.
- Joining a server usually needs a captcha, which only you can solve.

## How it works

A plugin runs in a sandbox with no sockets, so it cannot be a server. The MCP server is `protonncord-discord-mcp.exe` (`native/plugins/discord-mcp/server`), a program your AI tool starts and talks to over standard input and output. ProtonnCord installs it beside the plugin and updates it with it. The two pass files in the plugin's data folder (`%APPDATA%\ProtonnCord\data\protonncord.discord-mcp`): the server writes a request into `requests`, the plugin answers in `responses`. Each request carries the secret in `config.json`, and one older than 30 seconds is never acted on, so nothing asked while Discord was closed happens later.

The plugin sorts each request by what it does (`native/plugins/discord-mcp/service/src/rules.rs`), checks the switch, and hands it to the host's `actions.request`, which makes it with the session it borrows from Discord. Events come from `protoncord.events`. Files are uploaded and downloaded by the server itself, straight to and from Discord's file servers with the links Discord hands out; downloads go to `downloads` in the same folder. Those are the only requests it makes, and neither carries anything of your account.

What a tool sends is checked against the tool's schema before anything is asked: an ID is 15 to 20 digits, a number is within its range, and an argument the tool does not have is refused, with the reason for the tool to read.

Set `PROTONNCORD_DISCORD_MCP_DIR` to point the server at another folder. `PROTONNCORD_DISCORD_MCP_SECRET` gives it the secret to ask with in place of `config.json`'s, and `PROTONNCORD_DISCORD_MCP_FILES=downloads` lets it send only files it downloaded. The answering side is a crate of its own (`native/plugins/discord-mcp/service`), which tells each secret what it may do: DiscordMCP has one, from its switches, and [Agents](plugins.md#agents) serves the same tools to each run of its agents with a secret of the run's own, from that keyword's **In Discord**.

## Tools

### Connection and account

| Tool | Does |
|---|---|
| `discord_connection_status` | Check that Discord is running with DiscordMCP on, which account is signed in, and which kinds of action the user has switched on for tools. Call this first when anything fails. |
| `discord_get_me` | The signed-in account: name, username, bio and Nitro tier. Never its email or phone number. |
| `discord_get_user` | A user's profile: names, bio, pronouns, badges, linked accounts they show, and the servers and friends you share. |
| `discord_set_status` | Set the account's status. Needs Organise. |
| `discord_set_custom_status` | Set or clear the account's custom status line. Needs Organise. |

### Servers

| Tool | Does |
|---|---|
| `discord_list_servers` | The servers the account is in, with member counts. Never their members or messages. |
| `discord_get_server` | One server: description, owner, counts, features and its special channels. |
| `discord_list_server_channels` | A server's channels in the order Discord shows them, grouped under their categories, with when each last had a message. |
| `discord_list_server_roles` | A server's roles, highest first. |
| `discord_list_server_emojis` | A server's own emojis and stickers. |
| `discord_list_server_members` | Members of a server. With query, Discord searches names (needs a server the account may search); without it, or where Discord refuses, the members Discord has already sent this client: the ones in view, recent authors. A large server is never complete. |
| `discord_get_member` | One member of a server: nickname, roles, when they joined, any timeout. |
| `discord_list_conversation_members` | Who is in a DM, a group DM, or, as far as this client has been sent them, a server channel. |
| `discord_list_threads` | A channel's threads, or a forum's posts: the active ones, or the archived ones. |
| `discord_list_server_events` | A server's scheduled events. |
| `discord_get_invite` | What an invite leads to, without joining: the server, the channel, member counts. |
| `discord_list_server_invites` | A server's invites and how often each was used. The account needs Manage Server there. |
| `discord_get_audit_log` | A server's audit log: who did what. The account needs View Audit Log there. |
| `discord_list_bans` | Who is banned from a server. The account needs Ban Members there. |
| `discord_list_server_activity` | How much the account uses each server: how many messages it has written there and when it last did. One search per server, so ask for a few at a time; servers it never wrote in show 0. |

### The server bar

| Tool | Does |
|---|---|
| `discord_list_server_folders` | The server bar in order: folders with their names, IDs and servers, and the servers outside folders. Changes nothing. |
| `discord_create_server_folder` | Put servers in a new named folder, where the first of them was. They leave any folder they were in. Needs Organise. |
| `discord_rename_server_folder` | Rename a folder, and optionally recolour it. Its servers stay. Needs Organise. |
| `discord_delete_server_folder` | Remove a folder; its servers stay in the bar where the folder was. Leaves no server. Needs Organise. |
| `discord_move_servers` | Move servers into a folder, or out of folders into the bar. A folder left empty disappears. Needs Organise. |
| `discord_reorder_server_folder` | Put a folder's servers in a new order. Needs Organise. |
| `discord_move_server_bar_entry` | Move a folder, or a server outside folders, to another place in the server bar. Needs Organise. |

### Notifications and read marks

| Tool | Does |
|---|---|
| `discord_mute_server` | Mute or unmute a server for the account. Needs Organise. |
| `discord_mute_channel` | Mute or unmute one channel, DM or group DM for the account. Needs Organise. |
| `discord_mark_read` | Mark a channel as read up to a message, or up to its newest. Needs Organise. |
| `discord_mark_server_read` | Mark everything in a server as read. Needs Organise. |
| `discord_get_mentions` | The account's recent mentions, newest first: the inbox's Mentions tab. |

### Conversations

| Tool | Does |
|---|---|
| `discord_get_channel` | One channel, thread, DM or group DM: its name, kind, topic, who is in it, when it last had a message. |
| `discord_list_dms` | The account's DMs and group DMs, most recently active first. |
| `discord_open_dm` | Get the DM with a user, opening one if there is none yet. Sends nothing. Needs Friends and DMs. |
| `discord_create_group_dm` | Start a group DM with friends. Needs Friends and DMs. |
| `discord_edit_group_dm` | Rename a group DM, add a friend to it or remove someone from it. Needs Friends and DMs. |
| `discord_close_dm` | Close a DM (its messages stay), or leave a group DM. Needs Friends and DMs. |
| `discord_get_open_channel` | The channel the user has open in Discord right now. |
| `discord_show_message` | Scroll Discord's window to a message in the channel the user has open and mark it. It cannot switch the window to another channel. |
| `discord_get_voice_channel` | Who is in a voice channel now, as far as Discord has told this client. |

### Reading

| Tool | Does |
|---|---|
| `discord_read_messages` | Read a channel's messages, oldest first: the newest ones, or the ones before, after or around a message. |
| `discord_bulk_read_messages` | Read many messages at once, oldest first: up to 1000 of one channel, or the newest of several channels. |
| `discord_get_message` | One message in full, by its channel and its ID. |
| `discord_get_message_context` | A message with the messages around it, oldest first. |
| `discord_search_messages` | Search messages as Discord's search does: in a whole server, in some of its channels, or in one DM or group DM. Every filter is optional and they combine. |
| `discord_list_pins` | A channel's pinned messages. |
| `discord_list_reactions` | Who reacted to a message with an emoji. |
| `discord_download_attachment` | Download a message's attachment to this computer and return its path. An image or a sound up to 5 MiB is also returned to look at or listen to. |

### Writing

| Tool | Does |
|---|---|
| `discord_send_message` | Send a message as the user: text, a reply, files from this computer, stickers. Needs Send messages. Nothing sent mentions anyone unless the user turned Ping people on. |
| `discord_send_dm` | Send a message to a user by their ID, opening the DM if there is none. Needs Send messages and Friends and DMs. |
| `discord_edit_message` | Change the text of a message the account wrote. Needs Your messages and reactions. |
| `discord_delete_message` | Delete a message. The account's own needs Your messages and reactions; anyone else's needs Moderate and manage servers, and the permission in that server. |
| `discord_delete_own_message` | Delete a message the account wrote. Needs Your messages and reactions. |
| `discord_forward_message` | Forward a message to another channel, as Discord's Forward does, with an optional comment after it. Needs Send messages. |
| `discord_add_reaction` | React to a message as the user. Needs Your messages and reactions. |
| `discord_remove_reaction` | Take the user's own reaction off a message; or with user_id someone else's, or with all every reaction of that emoji (both need Moderate and manage servers). |
| `discord_pin_message` | Pin or unpin a message. Needs Your messages and reactions, and in a server the permission to pin. |
| `discord_start_typing` | Show the user as typing in a channel for about ten seconds. Needs Send messages. |
| `discord_create_thread` | Start a thread from a message or on its own, or a post in a forum. Needs Send messages. |
| `discord_join_thread` | Join or leave a thread. Needs Organise. |
| `discord_create_poll` | Post a poll. Needs Send messages. |
| `discord_vote_poll` | Vote in a poll, or with no answers take the vote back. Needs Your messages and reactions. |
| `discord_end_poll` | End a poll the account posted now. Needs Your messages and reactions. |
| `discord_get_poll_voters` | Who voted for one answer of a poll. |
| `discord_list_commands` | The slash commands of the apps in a channel, to tell the user what exists. A tool cannot run them. |

### Friends

| Tool | Does |
|---|---|
| `discord_list_friends` | The account's friends, blocked users and pending friend requests. |
| `discord_send_friend_request` | Send a friend request by username or user ID, or accept the one they sent. Needs Friends and DMs. |
| `discord_remove_friend` | Remove a friend, decline or cancel a friend request, or unblock a user. Needs Friends and DMs. |
| `discord_block_user` | Block a user. discord_remove_friend unblocks. Needs Friends and DMs. |
| `discord_get_note` | The private note the user keeps on someone. |
| `discord_set_note` | Write the private note the user keeps on someone; empty clears it. Needs Organise. |

### Membership

| Tool | Does |
|---|---|
| `discord_set_nickname` | Set the account's own nickname in a server; empty clears it. Needs Organise. |
| `discord_join_server` | Join a server through an invite. Needs Join and leave servers. Discord often wants a captcha for this, which only the user can solve. |
| `discord_leave_server` | Leave a server. Needs Join and leave servers. It cannot be undone without a new invite. |

### Moderating and managing

| Tool | Does |
|---|---|
| `discord_kick_member` | Kick a member from a server. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_ban_member` | Ban a user from a server, optionally deleting their recent messages. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_unban_member` | Lift a ban. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_timeout_member` | Time a member out, or with 0 minutes end their timeout. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_edit_member` | Change a member: nickname, roles, server mute or deafen, or move them to another voice channel. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_edit_role` | Create a role (no role_id), change one, or with delete remove it. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_create_channel` | Create a channel or a category in a server. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_edit_channel` | Change a server channel or a thread: name, topic, slowmode, category, position, or archive and lock a thread. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_delete_channel` | Delete a server channel or a thread, with everything in it. It cannot be undone. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_set_channel_permission` | Set, or with remove clear, what a role or a member may do in one channel. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_create_invite` | Make an invite to a channel. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_delete_invite` | Revoke an invite. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_delete_messages` | Delete several messages of one channel, one after another. The account's own need Your messages and reactions; others' need Moderate and manage servers. |
| `discord_manage_webhook` | List a channel's webhooks, create one, or delete one. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_edit_server` | Change a server's name or description. Needs Moderate and manage servers, and the account's permission in that server. |
| `discord_manage_emoji` | Add an emoji to a server from an image on this computer, rename one, or delete one. Needs Moderate and manage servers, and the account's permission in that server. |

### Events

| Tool | Does |
|---|---|
| `discord_subscribe_events` | Start collecting events as Discord sends them: new, edited and deleted messages, typing, presence, voice, friends and more, everywhere or only in some channels, servers or from some users. Returns a subscription to wait on with discord_wait_for_events. What the account does itself is left out unless include_own. A subscription nobody waits on for 15 minutes ends. |
| `discord_subscribe_channel` | Start collecting the new messages of one channel. Returns a subscription to wait on with discord_wait_for_message. |
| `discord_wait_for_events` | Wait until a subscription has events, at most timeout_seconds, and return them, oldest first. Events that came between waits are kept, up to 500. |
| `discord_wait_for_message` | Wait for the next new messages of a subscription, at most timeout_seconds. With channel_id and no subscription it listens only while it waits, so messages between two calls are missed: subscribe first to miss none. |
| `discord_list_subscriptions` | The subscriptions open now, and how many events each holds. |
| `discord_unsubscribe` | End a subscription; the events it still held are dropped. |
| `discord_unsubscribe_channel` | End a subscription made with discord_subscribe_channel. |

### The rest

| Tool | Does |
|---|---|
| `discord_notify` | Show the user a desktop notification from Discord. |
| `discord_api_request` | Any other request to Discord's API (v9) as the user, for what no tool here covers. The path starts after /api/v9, as /guilds/123/roles. The same switches apply, by what the request does; requests that sign in, change the account's security or spend money are never made. Returns Discord's status and answer as they are. |
