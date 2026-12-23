# Plugin catalogue

Every Vencord and Equicord plugin ProtonnCord Phoenix is bringing over, grouped by area, with where each stands. All are authored as ProtonnCord and live in `native/plugins/<name>`; each bundled plugin is described in [plugins.md](plugins.md). Plugins that did the same thing are folded into one entry.

Status: **done** (bundled, with a passing `cargo xtask plugin-check`), **planned**, or **left out** with the reason.

## Privacy and blocking annoyances

Needs: the request hook Phoenix already has, plus small feature flags

| Plugin | What it does | Status |
|---|---|---|
| NoTrack | Block Discord's telemetry requests | done |
| NoRPC | Other programs cannot reach Discord's local RPC | done |
| PlatformSpoofer | Show as mobile, web or console | done |
| ClearURLs | Strip tracking parameters from links you send | done |
| AnonymiseFileNames | The files you send get random names, one name of your choosing or the time they are sent, and keep their extension | done |
| AlwaysTrust | Links open without asking whether you want to leave Discord | done |
| NoNitroUpsell | Removes all of Discord's nitro upsells by tricking the client into thinking you have nitro | planned: Phoenix has a developer override of the account's Nitro type (`premium_type_override`) that could carry it, but faking Nitro also changes what Phoenix lets you send, and which upsells it hides is not mapped yet |
| NoOnboardingDelay | Skips the slow and annoying onboarding delay | planned: Phoenix has the server onboarding cover, but a check would need joining a server with onboarding, which tests may not do |
| NoF1 | F1 no longer opens the help centre | done |
| NoPendingCount | No count of incoming friend requests or message requests in the DM list; the Home button and the Pending tab still count them | done |
| NoSystemBadge | No unread badge on the taskbar button | done |
| UnreadBadgeCount | Unread counts on muted channels | planned: needs the badges of the server and channel lists, which plugins cannot change |
| StopAutoUnread | Stops Discord from automatically bumping a channels notification setting to "All Messages" | planned: no counterpart of the web client's `maybeAutoUpgradeChannel` is found in Phoenix, so it is not known that Phoenix does this |
| ColorSighted | Remove the colorblind status icons | planned: Phoenix picks the status masks (`mana/status-*.svg`) in more than one place, and builds 2208 and 2498 do it differently; all of them must be mapped first |
| Title | A name of your own in the window title for Discord | done |
| UnlimitedAccounts | More than five accounts in the switcher | planned: Phoenix stops at five (`MULTI_ACCOUNT_MAX_ACCOUNTS_ERROR`), and a check would need more than five accounts signed in |
| LoginWithQR | Scan a QR code to log in another device | planned: it signs the account in on another device, which a check cannot do without a second device and a sign-in it approves |
| MiddleClickTweaks | Middle-clicking a link or an image does not open it | done |

## Sending and the composer

Needs: the send hook and composer button Phoenix already has, plus local slash commands (`protoncord.commands`)

| Plugin | What it does | Status |
|---|---|---|
| TextReplace | Find/replace and regex rules | done |
| SendTimestamps | A time written in backticks is sent as a timestamp in everyone's own time zone, and a composer button puts the time now in the message box | done |
| SilentTyping | Toggle functionality of your own typing indicator globally | done |
| SilentMessageToggle | A composer button that sends without notifying anyone | done |
| NoReplyMention | Replies do not ping by default | done |
| QuickReply | Keyboard reply and edit | planned: needs a way to start a reply to, or an edit of, a chosen message from a key; plugins can only add text to the message box. Phoenix already edits your last message with Up |
| ReplyPingControl | Notify you of replies to your messages sent without a ping | done |
| CharacterCounter | Enable yellow/red colouring as you get closer to the character limit | planned: Phoenix builds its count in one function, but the message box decides on its own whether to draw it; answering with a count for short text was tried and nothing is drawn (see phoenix-internals.md) |
| PreviewMessage | Lets you preview your message before sending it | planned: plugins cannot read what is in the message box before it is sent |
| Signature | Ends each message you send with a line of your own | done |
| WriteUpperCase | Starts each sentence you send with a capital letter | done |
| PolishWording | Tidies capitals, apostrophes and punctuation in what you send | done |
| SedEnhanced | `s/a/b` edits your last message | planned: Phoenix does plain `s/old/new` on your last message itself (`search_replace`), so the text never reaches the send hooks; regular expressions need that function's input and output mapped |
| GoogleThat | Send a search link for what you typed | done |
| SplitLargeMessages | Minimum delay between each chunk in seconds | done |
| AutoZipper | Files you send whose type is on your list go inside a ZIP archive of the same name | done |
| FixFileExtensions | Files you send with a rare extension, such as `.jfif` or `.m4b`, get the common one Discord plays or shows | done |
| NoMaskedUrlPaste | Pasting a link while having text selected will not paste as masked URL | done |
| ScheduledMessages | Send a message later, after a while or at a time | done |
| MessageTags | Saved snippets | done |
| CustomCommands | Your own slash commands that send saved text | done |
| MoreCommands | Adds various fun and useful commands | done |
| BetterCommands | Fills in optional arguments too | planned: needs Phoenix's command picker, which plugins cannot change |
| SpotifyShareCommands | `/track`, `/album`, `/artist` | done |
| FriendInvites | Create and manage friend invite links via slash commands (/create friend invite, /view friend invites, /revoke friend invites) | done |
| AtSomeone | Mention someone randomly | done |
| UniversalMention | Mention users from any server | planned: needs Phoenix's mention suggestions to offer people from other servers, which plugins cannot add to |
| FullUserInChatbox | Makes the user mention in the chatbox have more functionalities, like left/right clicking | planned: needs the mentions Phoenix draws in the message box, which plugins cannot reach |
| FakeNitro | Emojis and stickers as links, and stream quality | planned: sending a server emoji or sticker you cannot use as its link needs Phoenix's picker to offer them and to say which the account may use. Stream quality and the rest, which pretend the account has Nitro, are left out |
| InvisibleChat | Hidden messages inside text | done |
| MessageCompression | Compress long messages so they fit, and expand them when shown | done |
| ForwardAnywhere | What should forwarded from be prefaced with | planned: needs Phoenix's forward window, which plugins cannot change |
| SelfForward | Adds the current channel to the forward list popup | planned: needs Phoenix's forward window, which plugins cannot change |
| BetterForwards | Retry failed forwards | planned: needs Phoenix's forward window, which plugins cannot change |
| BypassPinPrompt | Pin and unpin from a message's menu without being asked | done |
| RepeatMessages | Repeat a message, or repeat it as a reply, from its menu | done |
| BetterUploadButton | Upload with a single click, open menu with right click | planned: the + button's click handler and the "Upload a File" item's action are not mapped in Phoenix yet, so a click cannot be sent straight to the file dialog |
| Dragify | Drag users and channels into the composer | planned: plugins cannot take what is dropped on the message box |

## Emojis, stickers and GIFs

Needs: picker and composer sites (`protoncord.expressions` has the emoji autocomplete)

| Plugin | What it does | Status |
|---|---|---|
| FavEmojiFirst | Typing `:name` in the message box lists your favourite emojis that match first; the rest follow in Phoenix's order | done |
| DragFavoriteEmotes | Reorder your favourite emojis by dragging | planned: the emoji picker's favourites row takes no drag that is found, and the host only reads the account's favourites; it does not write them |
| NoServerEmojis | Typing `:name` in the message box offers only standard emojis; server emojis stay in the picker | done |
| WhitelistedEmojis | Only show emojis you allowed in the picker | planned: the emoji picker's grid and search do not go through the autocomplete's search and are not found yet |
| CopyEmojiMarkdown | Copy Emoji Markdown on a server emoji's menu in a message copies `<:name:id>`. The emoji picker's menu is not done yet | done |
| ExpressionCloner | Copy emojis and stickers to your own server | planned: a message's emoji menu gives the emoji (`protoncord.menus`); adding it to a server as the user is not done |
| GuildPickerDumper | Download Emojis and Stickers on a server's menu saves the server's own emojis and stickers in one ZIP archive | done |
| MoreStickers | Sticker packs from LINE and elsewhere | planned: the packs would need a place in the sticker picker, whose grid is not found, and sending a picked one as an image needs attaching a file to the message box |
| StickerPaste | Picking a sticker puts its link in the message box instead of sending it | done |
| SekaiStickers | Make Project Sekai stickers with your own text | planned: it draws text on a character picture and sends the result as an image; plugins have no drawing surface and cannot attach a file to the message box |
| GreetStickerPicker | Choose the sticker sent when you wave at a new member | planned: where Phoenix's welcome Wave button picks its sticker is not found, and a check would need a new member to join a server |
| StickerBlocker | Block Sticker on the menu of a message with a sticker; messages are drawn without a blocked sticker, with a line naming it | done |
| GifPaste | Picking a GIF puts its link in the message box instead of sending it | done |
| BetterGifPicker | Open the GIF picker on your favourites | planned: the picker opens on its tiles (Favourites, Trending GIFs, searches); where it keeps which view is shown is not found yet |
| BetterGifAltText | GIF alt text from its tags or file name | planned: a picked GIF is sent as a link and drawn as an embed; where Phoenix labels an embed's picture for screen readers is not found |
| TenorGifSearch | Restore Tenor GIF search | planned: Phoenix searches Klipy through Discord's API; showing Tenor's results needs the picker's results replaced, and where it takes them is not found |
| FavGifSearch | Search your favourite GIFs | left out: Phoenix's GIF picker has this itself, **Search Favourites** above the favourites |
| GifCollections | Allows you to create collections of gifs | planned: the collections would be drawn in the GIF picker as tiles of their own, and its tiles are not found yet |
| SaveFavoriteGIFs | Save All on its page saves every favourite GIF in one ZIP archive, with a list of their links | done |
| GifMaker | Turn an image or video into a GIF | planned: it needs a file chosen from the PC and video decoding in the plugin; plugins can read only the files their permissions name, and no decoder is bundled |
| FavouriteAnything | Favourite any image, video or file | planned: Discord keeps it in the account's favourite GIFs, which the host only reads; writing them is not done |
| MoreQuickReactions | More emojis in the quick reaction bar | done |
| BetterPlusReacts | `+:emoji:` reacts | planned: Phoenix itself turns `+:emoji:` into a reaction to the last message; more pluses for older messages need Phoenix's message box submit, which is not found yet |
| SuperReactionTweaks | Super reactions by default, and no limit on how many play | planned: a check would spend the account's super reactions, and where Phoenix limits how many play is not found |
| Husk | Husk in each message's menu reacts with the husk emoji, or the emoji set on its page | done |

## Messages in chat

Needs: message rendering (`protoncord.render`), message menus (`protoncord.menus`) and events (`protoncord.events`)

| Plugin | What it does | Status |
|---|---|---|
| MessageLogger | Keeps what deleted and edited messages said, listed on its settings page. Showing them in chat is not done yet. Folds in MessageLoggerEnhanced | done |
| ViewRaw | View Raw on a message's menu shows its text as written and its data as JSON, with buttons that copy either | done |
| BaseDecoder | Decode Base64 on a message's menu shows the Base64 in it decoded, with a button that copies it | done |
| MessageLinkEmbeds | Background color for messages in rich embeds | planned: needs the linked message read in any channel; plugins can read only DMs' messages |
| MessageLinkTooltip | Show tooltip when hovering over message links | planned: `protoncord.overlay` can draw a tooltip at the mouse, but the host does not tell a plugin which link, reply or forward the mouse is over |
| NormalizeMessageLinks | Turns Canary and PTB links into discord.com links, in what you send and what chat shows | done |
| ReplyTimestamp | Shows a timestamp on replied-message previews | planned: left to the work on timestamps |
| ValidReply | Fixes "Message could not be loaded" upon hovering over the reply | planned: needs the reply line redrawn from a fetched message; the reply line is drawn outside the message text and no interface reaches it |
| ValidUser | Active Developer | planned: needs a mention of a user Phoenix has not loaded filled in; renderers could rewrite the mention but plugins have no call to look up a user by ID |
| FindReply | Jump to the first reply to a message from its menu | done |
| RevealAllSpoilers | Reveal Spoilers on a message's menu reveals its text spoilers, and Reveal Spoilers in Chat every one in the conversation | done |
| ContentWarning | Draws messages holding your trigger words as a spoiler, with the words named under them | done |
| HideAttachments | Hide Media on a message's menu draws it without its attachments and embeds until Show Media. Upstream HideMedia | done |
| HideMessages | Hide Message on a message's menu takes it out of chat until Phoenix restarts, or for good. Hiding DMs from the list is not done yet | done |
| ShowMessageEmbeds | Adds a context menu option to show embeds for links that don't have one | planned: needs Discord asked to embed a link; no interface asks for embeds |
| UnsuppressEmbeds | Allows you to unsuppress embeds in messages | done |
| ImageLink | A message that is only an image link shows the link as well as the image | done |
| MessageColors | Show hex codes as colour swatches | done |
| MarkdownTables | Hide the Table/Raw toggle and always show rendered tables | planned: Phoenix's table drawing and its Table/Raw toggle are not found; renderers can restyle text in a message but not lay it out as a table |
| Unindent | Trims the indentation code blocks share, in what you send and what chat shows | done |
| AutoCodeblockLanguage | Code blocks sent without a language are drawn highlighted as the one they look like | done |
| TabComplete | Tab, Shift+Tab and Enter indent code blocks in the message box as an editor does, and a list completes code from built-in lists or a language server (luau-lsp, clangd, rust-analyzer, pyright, TypeScript) installed from its settings. ProtonnCord's own | done |
| Code highlighting | Replaces ShikiCodeblocks | planned: Phoenix highlights code blocks with a language itself; colours of its own need its highlighter found |
| CopyFileContents | Copy File Contents on a message's menu copies what its text files say, up to 1 MB. Upstream puts a button on the file | done |
| ZipPreview | Show ZIP Contents on a message's menu lists the files in its ZIP archives and their sizes, up to 64 MB. Upstream shows them in the file's card | done |
| RichMagnetLinks | Renders magnet links like message links | planned: needs a card drawn for a link; renderers can colour a link's text and background but not add a card or other element |
| UrlHighlighter | URL patterns to highlight using glob patterns | done |
| UnitConverter | Converts metric and imperial amounts into your own units, under the message | done |
| ToneIndicators | Spells out tone indicators such as /j under the message | done |
| PinIcon | Puts a pin on the author line of pinned messages | done |
| MessageLatency | Displays an indicator for messages that took ≥n seconds to send | planned: Phoenix keeps the nonce of only a few messages, so the delay can rarely be worked out |
| MessageFetchTimer | Show fetch time icon in message bar | planned: needs how long a channel's messages took to load; no interface reports it |
| MessageClickActions | Double-click to edit or reply | planned: needs double-clicks on messages; no interface reports clicks in chat |
| ShowAllMessageButtons | Remove requirement to hold shift for deleting a message | done: the hover bar shows the buttons it shows with Shift; Delete still asks first, as without Shift |
| QuickMention | Adds a quick mention button to the message actions bar | planned: the hover bar draws only its own button kinds (0 to 7, see phoenix-internals.md), each with Phoenix's icon, label and action; a plugin's button needs an element the host builds, which nothing does yet |
| JumpTo | Jump to the start or the end of a conversation from a message's menu | done |
| LastActive | Jump to someone's newest message in a conversation | done |
| AutoJumpToMessage | Only automatically jump to messages when Discord's window is unfocused | planned: needs Phoenix's jump to new messages found |
| NoUnblockToJump | Allows you to jump to messages of blocked or ignored users and likely spammers without unblocking them | planned: a check needs a message from a blocked user, and tests may not block anyone |
| ILoveSpam | Show messages from likely spammers | planned: a check needs a message Discord flagged as spam |
| SeeSummaries | Show conversation summaries | planned: needs Discord's conversation summaries, which no interface reads |
| WhoReacted | Toggle clicking avatars in reactions | planned: needs reactions drawn with avatars; no interface reaches reactions |
| TypingIndicator | Show who is typing beside each channel | planned: a check needs someone else typing in the test conversation; the test account never sees its own typing |
| TypingTweaks | Show avatars in the typing indicator | planned: a check needs someone else typing in the test conversation; the test account never sees its own typing |
| HomeTyping | Changes the home button to a typing indicator if someone in your dms is typing | planned: a check needs someone else typing in the test conversation; the test account never sees its own typing |
| NoTypingAnimation | Disables the CPU-intensive typing dots animation | planned: a check needs someone else typing in the test conversation; the test account never sees its own typing |
| Declutter | Remove avatar decorations. This is/will be disabled if Decor is enabled | planned: needs avatar decorations found in Phoenix |
| BlockKeywords | Hides messages holding words or patterns you block | done |
| MessageBurst | Merge quick follow-up messages into the one before | planned: plugins can edit the last message now (`protoncord.chat`), but the follow-up must then not be sent, and the send path can only empty a message, which Phoenix shows as failed; it needs Phoenix's pending message dropped without a trace |
| Streaks | Shows a streak next to a user when you exchange DMs with them on consecutive days | planned: needs a mark beside names; left to the author-line work |
| ExportMessages | Export Message on a message's menu saves it as text, or as JSON, where you choose | done |
| MessageImage | Copy a message as a PNG | planned: needs a message drawn to a picture; no interface draws off screen |
| Quoter | Font for quote text (author/username always use M PLUS Rounded 1c) | planned: needs a message drawn to a picture; no interface draws off screen |
| CopyMessageTimestamp | Items on a message's menu copy when it was sent as Discord timestamp markdown | done |
| CopyAttachmentLinks | Copy Attachment Links and Copy as Markdown Links on the menu of a message with files | done |
| DownloadAllAttachments | Download All Attachments on a message's menu saves its one file, or all of them in a ZIP archive, up to 192 MB. Upstream uses a button on the message | done |
| ReverseImageSearch | Adds ImageSearch to image context menus | done |
| ReplaceGoogleSearch | Name of the custom search engine | planned: `desktop: links` opens the search now; needs the selected text in a message menu's target |

## Names, roles and tags in chat

Needs: author-line decorations from `header` (live), and `profiles`

| Plugin | What it does | Status |
|---|---|---|
| RoleColorEverywhere | Show role colors in chat mentions (including in the message box) | done for author lines: names Phoenix draws plain get their top role's colour. Mentions, member list headings, voice users, reactors, polls and message text are not coloured: none of them can be changed by a plugin yet (a heading of the member list has a title but no colour of its own) |
| IrcColors | Gives every user's name a colour of its own, from their user ID | done |
| BetterRoleDot | Show both role dot and coloured names | planned: Phoenix builds the role dot with the name on author lines, but where it picks the dot or the coloured name is not found |
| CustomUserColors | Draws the names of users you list in colours you pick | done |
| MentionAvatars | Avatars beside user mentions | planned: needs an image beside each mention; renderers can change and colour message text but not put images in it |
| ShowMeYourName | Shows the username beside the display name or nickname on author lines | done |
| UserMessagesPronouns | Shows the author's pronouns after their name on the author line | done: from the profile once Phoenix has loaded it, which it does when the profile is opened |
| ShowBadgesInChat | Shows the message author's badges beside their name in chat | done: as short text names, at most three, not icons; from the profile once Phoenix has loaded it |
| ShowRolesInChat | Show people's highest role in chat | done: the role is a plain text tag, without Equicord's icon or colour, and roles are hidden from a setting rather than a role's menu |
| MoreUserTags | Adds tags for webhooks and moderative roles (owner, admin, etc.) | done for author lines and the member list: server-wide permissions, without channel overwrites; profiles are not tagged |
| FriendshipRanks | Shows the rank of a friendship, by how long it has lasted, on a friend's profile | done: a line under the bio rather than a badge |
| FriendTags | Tag friends and filter the friends list by tag | planned: needs the friends list's rows and search, which plugins cannot change |
| Timezones | Shows what time it was for a message's author on its author line | done |
| CustomTimestamps | Writes the time on author lines in a format you choose | done |
| DontRoundMyTimestamps | Always rounds relative timestamps down, so 7.6y becomes 7y instead of 8y | planned: Phoenix rounds a `<t:…:R>` timestamp as it draws it; a renderer could only swap it for fixed text that would not count on, so the rounding itself must be found |
| ForceOwnerCrown | Force the owner crown next to usernames even if the server is large | planned: the member list decides the crown deep in its row builder, and whether Phoenix leaves it out in large servers is not found; MoreUserTags already tags the owner on author lines |

## Notifications

Needs: `events`, which has notifications

| Plugin | What it does | Status |
|---|---|---|
| KeywordNotify | A notification and an inbox for messages that match your keywords | done |
| MessageNotifier | Comma separated list of user ids to get message toasts for | done |
| PingNotifications | Notify when friends send messages in servers | done |
| RelationshipNotifier | Notifies you when a friend, group chat, or server removes you | done |
| BetterSessions | New sign-in alerts | done: a notification for each device that signs in, read every ten minutes; renaming devices is not ported |
| BypassStatus | Pings through Do Not Disturb | planned: needs Phoenix to notify during Do Not Disturb; the hook Phoenix asks can stop a notification, but it says no for muted and focused conversations too, so saying yes there is not sound |
| OnePingPerDM | Select the type of DM for the plugin to affect | done |
| SilenceUsers | Comma-separated Discord user IDs to silence pings and server badges | done |
| NotificationTitle | Makes desktop notifications more informative | planned: Phoenix builds the Windows notification from the message's text lines and a header title in one function, now found; a check cannot make a notification arrive, which needs another account to message the test account |
| NotificationVolume | Plays notification sounds, and their previews in settings, at a volume you set | done |
| ToastNotifications | Show notifications as toasts inside the client | done |
| ReadAllNotificationsButton | Read all server notifications with a single button click! | planned: needs a button in the server list and a way to mark servers read, which plugins do not have |
| Ghosted | Count the DMs you have left unanswered | done |
| VoiceJoinMessages | Notify when friends join or leave voice | done |
| IgnoreCalls | Calls from the people, DMs and group chats you list do not ring | done |
| MessagePeek | Hide message previews and timestamps for muted DMs and group chats | planned: needs the DM list's previews, which plugins cannot change |
| IRememberYou | Keeps a local record of everyone you've talked to | done |

## Servers, channels and navigation

Needs: `protoncord.navigation` and `protoncord.channels`

| Plugin | What it does | Status |
|---|---|---|
| ShowHiddenChannels | List channels you cannot view | planned: `protoncord.lists` renames the rows Phoenix makes, but channels without View Channel are left out before any row is made, in a step not found yet |
| ShowHiddenThings | Displays various hidden & moderator-only things regardless of permissions | planned: each moderator-only view is its own place in Phoenix, and none is mapped yet |
| ShowResourceChannels | Shows the channels hidden behind the server resources in the channel list | planned: `protoncord.lists` renames the rows Phoenix makes, but the channels behind the server's resources are left out before any row is made, in a step not found yet |
| PermissionsViewer | See which roles grant someone each permission | done: **View Server Permissions** on a server's menu lists each role and what it allows; **View Permissions** on someone's menu lists, for the server open, the roles that give them each permission (channel overwrites not counted) |
| AdvancedPermissions | Every permission on a role's card, not Discord's simplified view | planned: Phoenix's role editor is not mapped yet, and a check needs a server where the test account manages roles |
| PermissionFreeWill | Change permissions that lock you out, without the warning | planned: a check would change a server's permissions, which tests may not do |
| BetterRoleContext | Copy a role's colour, icon or ID from its menu | done: Copy Role Color on a role's menu, and Phoenix's own menu has Copy Role ID; viewing the role's icon is not done, as the host does not read it yet |
| ClickableRoles | Click on roles in user profiles and the member list to see which members have them | planned: a profile's role pill has only a right-click handler (Phoenix's role menu). Catching a left click on it, and opening Phoenix's own role popout (`nav\role_popout.rs`) from the host, are not mapped (see phoenix-internals.md, Profiles). The member list's role headings take no clicks from plugins either |
| InRole | See who has a role from its menu | done: View Members in Role lists the members Phoenix knows of; the `/inrole` command is not done, as command options cannot be a role yet |
| AlwaysExpandRoles | Show all of someone's roles in their profile | done: the client tweak `expand-roles`; Phoenix draws no arrow, so the hide-arrow option is not needed |
| NoRoleHeaders | Member list without role headings | planned: the role groups and their headings come from Discord in `GUILD_MEMBER_LIST_UPDATE`, whose later updates name rows by their place in the list; leaving the headings out means rewriting that dispatch and every later update's places, which the host does not do yet |
| ServerInfo | A server's details from its menu | done: **View Server Info** on a server's menu shows its ID, age, owner, members, roles, boosts, verification and invite link, with **Copy** |
| MemberCount | Show member count on the server tooltip | planned: the server tooltip (`features_ui\guild_tooltip_activity.rs`) is not mapped yet; a server's member count is in `protoncord.channels` once Phoenix has shown its member list |
| BetterFolders | Display servers from folder on dedicated sidebar | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then |
| PlainFolderIcon | Dont show the small guild icons in folders | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then; a folder's icon is drawn by the rail's item renderer, not mapped further |
| CustomFolderIcons | Customize folder icons with any png | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then; a folder's icon is drawn by the rail's item renderer, not mapped further |
| ClientsideGuildIcons | Change server icons locally from the server right-click menu | planned: a server's tile (`rail-guild`, 0.1.0.2208 only) is found, but not where it takes the icon; its item can go on the server menu in `protoncord.menus` |
| HideServers | Allows you to hide servers from the guild list and quick switcher by right clicking them | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then; leaving a server out of a folder that then has none would also need Phoenix's allocator to free the folder |
| ServerReview | Review unused servers, keep favourites, and group servers you use for emojis, stickers, or sounds | planned: needs each server's last use, which no interface gives plugins yet, and Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then |
| ServerSearch | Navigate your servers better with a quick search button | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then; Phoenix's quick switcher (Ctrl+K) already finds servers |
| ServerListIndicators | Online friends and server counts above the server list | planned: Phoenix's server list rows (`RailRows`, see Server and channel lists in phoenix-internals.md) are found on 0.1.0.2208 only, and Phoenix builds them again only when servers or folders change, so a plugin's change would not show until then, and friends' presence, which no interface gives plugins yet |
| PinDMs | Pin DMs to the top of the list, in categories | left out: Phoenix pins DMs itself, from a DM's menu (`nav::menus::pin_dm_item`), above the others |
| ChannelTabs | Group your commonly visited channels in tabs, like a browser | planned: Phoenix has its own tabs behind the experiment `2026-07-desktop-channel-tabs`, but decides once at startup, before plugins start, whether to set them up, so a plugin could switch them on only with a restart |
| SidebarChat | Open a second conversation beside the current one | planned: `chat.jump` opens a channel in the main view, but showing a second one beside it needs a pane of Phoenix's that is not mapped yet |
| CollapsibleUi | Native collapsible channel, member, chat button, and user area surfaces | planned: the layout of the channel list, member list and account panel is not mapped yet |
| CleanChannelName | Remove emoji and decoration from channel names | done: a server's channel list shows channel names without emoji, bars and decoration, with **Keep Original Name** on a channel's menu to leave one as it is |
| CleanerChannelGroups | Hides all channels in collapsed categories, even if they have unread messages | planned: `protoncord.lists` changes the rows Phoenix makes, one at a time; leaving rows out of the list needs the step that puts them together, not found yet |
| ChannelBadges | Adds badges to channels based on their type | planned: `protoncord.lists` changes a channel's name in the list, not what `ChannelRowView` draws beside it; badges need that view, not mapped further |
| CopyChannelMention | Adds a context menu item to copy a channel or thread mention | done |
| CopyRoleMention | Adds context menu items to copy role mentions | done |
| FastDeleteChannels | Delete channels and categories without confirming | planned: a check would delete channels, which tests may not do |
| NewGuildSettings | Settings applied to servers you join: mute, hide events and more | planned: it acts on servers you join, and a check would join one, which tests may not do |
| OverrideForumDefaults | Your own default layout and sort for forums | planned: Phoenix's forum view (`nav::ForumLoading`) is not mapped yet |
| InviteDefaults | Your own defaults for new invites | planned: Phoenix's invite dialog is not mapped yet, and a check would create an invite on a server |
| PauseInvitesForever | Brings back the option to pause invites indefinitely that Discord removed | planned: pausing invites changes a server's settings, which tests may not do |
| BetterInvites | See invites expiration date, view inviter profile and preview servers before joining by clicking the name | planned: Phoenix's invite embeds are not mapped yet, and previewing a server needs Discord's invite request from a plugin |
| BetterBanReasons | Your own ban reasons to pick from | planned: a check would open the ban dialog on a member of a server the test account moderates; tests do not ban |
| ShowTimeoutDuration | Show how long a timeout lasts | done for the member list: the time left after the name; messages do not show it, as Phoenix tells plugins of timeouts only there |
| KeepCurrentChannel | Attempt to navigate to the channel you were in before switching accounts or loading Discord | done |
| FrequentQuickSwitcher | Rewrites and filters the quick switcher results to be your most frequent channels | planned: Phoenix keeps its own history (`quick_switcher.channel_history`); the switcher's results are not mapped yet |
| RecentDMSwitcher | Switch between recent DMs with a shortcut | planned: `protoncord.shortcuts` tells a plugin of Ctrl+Tab and of Ctrl let go, and a surface can show the DMs, but `chat.jump` does not move Phoenix's window to another conversation (it stays on the one it shows) |
| CommandPalette | Raycast style command palette for running actions anywhere in Discord | done: the open channel's newest or first message, copying its ID or link, and themes; not opening another conversation, which `chat.jump` cannot do yet |
| KeyboardNavigation | A command palette for moving around by keyboard | planned: the palette and its shortcut are there (CommandPalette), but `chat.jump` does not move Phoenix's window to another channel (it stays on the one it shows) |
| MutualGroupDMs | Shows mutual group dms in profiles | done: a profile lists the group DMs you share with them under the bio |
| ImplicitRelationships | List people you talk to who are not friends | done: its page lists the people you have a DM with who are not friends; Phoenix's Friends page has no place for plugins yet |
| AccountPanelServerProfile | Prioritize Server Profile when left clicking your account panel | planned: the account panel's click is not mapped yet |

## Users and profiles

Needs: `protoncord.users` and `protoncord.profiles`

| Plugin | What it does | Status |
|---|---|---|
| PlatformIndicators | Show indicators in the member list | done for the member list: symbols or words after the name, not coloured by status; the DM list and profiles are not covered |
| ShowConnections | Show someone's connected accounts in their profile | left out: Phoenix's popout and full profile already show connected accounts (seen live) |
| UserVoiceShow | Show a user's Voice Channel indicator in their profile next to the name | planned: the profile part is Phoenix's own: a voice card with a join button (`nav/profile/voice_card.rs`), drawn by `card_body.rs` in both the popout and the full profile. It was not seen live, as tests may not join voice. The member list and message indicators need voice states, which no interface gives plugins yet |
| BetterActivities | Shows activity icons in the member list and allows showing all activities | done: in the member list, a symbol after the name for each kind of activity and every activity on the line under it; the activities' own pictures are not drawn (rows take no images from plugins), and the profile popout is not changed |
| IgnoreActivities | Hide chosen games and activities from your status | done |
| ShowSongName | Shows song name instead of artist for Spotify activity | done: in the member list; the profile's activity card is not changed, as it is not found |
| ViewIcons | View Avatar, View Banner and View Icon on user and server menus show the image large, with its full-size link | done |
| UnlockedAvatarZoom | Zoom avatars further | planned: the zoom limit of Phoenix's avatar crop is not found yet, and a check would open the account's profile editor |
| AlwaysExpandProfiles | Always expands profile popouts to the full modal | planned: the popout's own way into the full profile is found (`fn(popout, section, cx)`, used by **View Full Profile**), but where a click on a name makes the popout is not: it is reached only through GPUI's entity vtables (see phoenix-internals.md, Profiles) |
| BannersEverywhere | Profile banners in the member list | planned: the member list's rows are found (`protoncord.member_list`), but they draw no images a plugin gives, and a member's banner is only in the profile Phoenix fetches when it is opened |
| FakeProfileThemes | Profile theme colours without Nitro, hidden in your bio | done |
| NoProfileThemes | Completely removes Nitro profile themes from everyone but yourself | done |
| CopyUserURLs | Adds a 'Copy User URL' option to the user context menu | done |
| CopyUserMention | Adds a button to copy user's mention on the user context menu, works best with ValidUser | done |
| CopyUserMediaUrls | Adds user context menu items to copy avatar and profile banner URLs | done |
| CopyProfileColors | Copy Profile Colors on a user's menu copies their profile's two theme colours | done |
| CopyStatusUrls | Right-click a button on someone's activity to copy its link | planned: the buttons' links come from Discord's activity metadata request, which no interface makes, and Phoenix's activity buttons are not mapped yet |
| FriendsSince | Shows when you became friends with someone in the user popout | left out: Phoenix's full profile already shows Friends Since (seen live) |
| FriendCodes | Make, copy and revoke your friend codes from the plugin's page | done |
| SortFriendRequests | Sort friend requests by date | planned: the Pending tab of Phoenix's Friends page is not mapped yet |
| PendingFriendRequest | Cancel a friend request you sent, from the user's profile | planned: a check would cancel a friend request, which tests may not do |
| BetterNotes | Notes on users that are easier to edit | planned: Phoenix's full profile has a Note box (seen live); how it edits and saves notes is not mapped yet |
| BetterBlockedUsers | Allows you to search in blocked users list and makes names selectable in settings | planned: Phoenix's blocked users page is not mapped yet |
| VoiceStats | Shows how long you've spent in voice with each user in their profile | planned: it counts time in voice with each user, which a check could only make by joining voice, and tests may not |
| CustomStatusTimeouts | More choices for when a custom status clears | planned: Phoenix's custom status dialog is not mapped yet |
| StatusPresets | Save custom statuses and switch between them | planned: Phoenix's custom status dialog is not mapped yet |
| ProfileSets | Save sets of avatar, banner and bio and switch between them | planned: it changes the account's real profile; a check would have to change and restore it, and Phoenix's profile editor is not mapped yet |
| SongSpotlight | Show off songs on your profile | planned: songs are kept by a service of its own, which you sign in to through Discord's OAuth, and shown in a profile section of their own |
| GithubRepos | A profile's GitHub repositories and their stars, under its bio | done |
| Decor | Avatar decorations from the Decor community | planned: decorations are images from another host, which Phoenix's avatars cannot draw yet, and making your own needs a sign-in to Decor through Discord's OAuth |
| USRBG | Profile banners from the USRBG community | planned: banners are images from another host; `protoncord.profiles` v1 changes text and colours, not images |
| UserPFP | Animated avatars from the UserPFP community | planned: avatars are images from another host, and avatars are drawn in many places besides profiles |
| GlobalBadges | Adds global badges from other client mods | planned: badges are images from other mods' hosts; `protoncord.profiles` v1 has no badges of its own |
| ReviewDB | Review other users (Adds a new settings to profiles) | planned: writing reviews needs a sign-in to ReviewDB through Discord's OAuth, and reviews need a section of their own in profiles |

## Voice, video and streaming

Needs: voice and screenshare controls from `protoncord.media`, plus voice events

| Plugin | What it does | Status |
|---|---|---|
| VolumeBooster | Turn users up past 200% | planned: Phoenix's User Volume slider is found (`voice/user_volume.rs`, see phoenix-internals.md) but not its range, and a user's volume only plays in a call: needs a call to prove, and checks may not join voice |
| VcNarrator | Read out who joins, leaves, mutes and deafens in your voice channel | planned: the events are there, but plugins have no speech output |
| CallTimer | How long you have been in a call | planned: the events are there, but plugins cannot draw in the call panel |
| FollowVoiceUser | Only follow the user when you are in a voice channel | planned: joins voice by design, which checks may not do |
| VoiceChannelLog | Logs voice channel activity, retaining the latest 1,000 events in each of the 100 most recently active channels | done |
| VoiceButtons | Quickly DM, mute, or deafen any user right from the voice-call panel | planned: the buttons are on the voice call panel: needs a call to prove, and checks may not join voice |
| VoiceChatUtils | Mute, move or disconnect everyone at once | planned: mutes, moves or disconnects others in voice: needs a call to prove, and checks may not join voice |
| VoiceRejoin | Rejoin voice after a disconnect | planned: joins voice by design, which checks may not do |
| WaitForSlot | Join the channel immediately instead of showing a notice | planned: joins voice by design, which checks may not do |
| VcDoubleClick | Join voice channels with a double click | planned: a double click on a voice channel joins it, so a check that went wrong would join voice |
| DisableCallIdle | Disables automatically getting kicked from a DM voice call after 3 minutes and being moved to an AFK voice channel | done |
| DisableCameras | Disables cameras in a call by default | planned: needs a call to prove, and checks may not join voice |
| ToggleVideoBind | A keybind that turns your camera on and off | planned: turns the camera on, which checks may not do |
| InstantScreenshare | Instantly screenshare when joining a voice channel with support for desktop sources, windows, and video input devices (cameras, capture cards) | planned: goes live, which checks may not do |
| LimitlessScreenshare | Adds a slider for screenshare resolution and fps | planned: only shows while going live, which checks may not do |
| StreamingCodecDisabler | Make Discord not consider using AV1 for streaming | planned: the codecs are offered on the voice connection when going live, which checks may not do |
| PrimaryStreamAudio | Only plays audio from the currently focused/big screenshare stream | planned: needs someone's stream in a call to prove, and checks may not join voice |
| WhosWatching | Show spectators under screenshare panel | planned: only shows while going live, which checks may not do |
| NeverPausePreviews | Prevents in-call/PiP previews (screenshare, streams, etc) from pausing even if the client loses focus | planned: needs a stream in a call to prove, and checks may not join voice |
| BiggerStreamPreview | This plugin allows you to enlarge stream previews | planned: needs a stream in a call to prove, and checks may not join voice |
| FullVcPfp | Makes avatars take up the entire vc tile | planned: the tiles are in the call view: needs a call to prove, and checks may not join voice |
| AltKrispSwitch | Makes the Noise Suppression Popout switch between None and Krisp instead of Krisp and Standard | planned: Krisp runs on the microphone, and its switches are on Voice & Video settings, whose input meter opens the microphone, which checks may not do |
| BlockKrisp | Prevent Krisp from loading | planned: Krisp loads with the microphone, which checks may not turn on |
| NoPushToTalk | Bypasses the push-to-talk requirement for voice activity in channels that enforce it | planned: needs a call to prove, and checks may not join voice |
| MicLoopbackTester | Adds mic loopback test icon to the user panel | planned: turns on the microphone by design, which checks may not do |
| RandomVoice | Join a random voice channel | planned: joins voice by design, which checks may not do |
| StreamerModeOnStream | Streamer mode while you stream | planned: needs going live to prove, which checks may not do |
| AutoDndWhilePlaying | Do Not Disturb while you play a game | planned: `protoncord.presence` leaves the status Phoenix's, and a check would change the status others see |
| StatusWhileActive | Change your status while you are in voice | planned: needs a call to prove, and checks may not join voice |
| CustomIdle | Choose when Discord marks you idle (10 minutes or more), or never | done |
| ExitSounds | Play a soundboard sound when you leave voice | planned: plays when you leave voice: needs a call to prove, and checks may not join voice. Its sound choice is ready in `protoncord.audio` (`disconnect`) |
| CustomSounds | Replace Discord's sounds with your own | done |
| ScreenRecorder | Adds an option to record your screen and upload the recording to the channel | planned: records the screen and attaches the recording; plugins cannot capture the screen yet (`protoncord.capture`) |

## Media

Needs: media viewers and audio from `media`, plus `messaging` downloads

| Plugin | What it does | Status |
|---|---|---|
| VoiceMessages | Record and send voice messages | left out: Phoenix records and sends voice messages itself, from **Record Voice Message** in the attach menu (seen live) |
| VoiceDownload | Download voice messages | left out: Phoenix's message menu has **Save File** for a voice message (`save-voice-message-audio`; found in the binary, not seen live, since the test conversation has no voice message) |
| VoiceMessageTranscriber | Automatically transcribe voice messages when they appear in chat | planned: needs speech to text running on the user's PC, since the audio may not be uploaded anywhere, which ProtonnCord does not have; a check needs a voice message in the test conversation, which tests may not send |
| MediaPlaybackSpeed | Playback speed for voice messages, audio and video | planned: voice messages have a speed setting already; videos have Phoenix's speed control behind an experiment, but what makes the player build it is not mapped (see Phoenix internals, Video playback speed) |
| PersistentAudioPlayback | Keep voice messages playing after leaving their channel | planned: where Phoenix stops a voice message on leaving its channel is not mapped, and the test conversation has no voice message |
| BetterAudioPlayer | A waveform and better controls for audio files | planned: Phoenix draws its own audio player; a waveform needs a new drawing interface |
| PictureInPicture | Watch videos in a picture-in-picture window | planned: Phoenix's picture-in-picture is for calls and activities; a pop-out window for a chat video is not mapped |
| NoMosaic | Images in a message one under another instead of a grid | planned: Phoenix lays out a message's attachments in `chat/mosaic.rs`, whose layout is not mapped yet |
| ImageZoom | A lens to zoom into images | planned: needs a lens drawn over Phoenix's image viewer, which no interface draws yet |
| FixImagesQuality | Images in chat load at full resolution, or attachments as their original file | done |
| ImageFilename | Show an image's file name on hover | planned: needs a hover tooltip on an image, which no interface draws yet |
| BlurNsfw | Blur images and videos in age-restricted channels | planned: needs an age-restricted channel to check in, and tests may only use the test DM |
| FileUpload | Upload files to your own Zipline, S3 or WebDAV | planned: `net` takes the exact hosts a plugin declares, so the user's own server cannot be one, and tests have no such server to upload to |
| ClipUpload | Adds a button to upload a local video file as a Discord clip | planned: Phoenix has clips (**Share a Clip** in the attach menu); its clip upload is not mapped, and a check would send a file for a plugin that is not about sending |
| ClipsEnhancements | More clip lengths and frame rates, and tag clips with your activity | planned: Phoenix records clips itself, with **Clip Length** and **Clip Frame Rate** settings (`clips_length`, `CLIPS_SETTINGS_FRAMERATE`); more choices need their lists and the recorder's limits mapped, and a check would record a clip, which needs a game or screen being captured |
| YoutubeAdblock | YouTube embeds play without ads | done |
| Dearrow | Better titles and thumbnails for YouTube embeds, from DeArrow | planned: Phoenix draws a YouTube embed's title and thumbnail in its own card, before the player starts; changing them needs the message's embed changed before it is drawn, which no interface does yet |
| FixYoutubeEmbeds | YouTube embeds that play | planned: the host can script YouTube's player in Phoenix (see YoutubeAdblock), so a blocked player could be reloaded, but no video that fails to play there has been found to check it on |
| FixSpotifyEmbeds | Turn Spotify embeds down to a sane volume | left out: Phoenix draws its own card for Spotify links, with a short preview player, not Spotify's web player whose volume the plugin turned down (seen live) |
| TidalEmbeds | Embeds TIDAL songs to make them playable in Discord | planned: needs a player added to a message, which no interface draws yet |
| SongLink | Under a song link, the same song on other streaming services | done |
| OpenInApp | Links to Spotify, Steam, Epic Games, TIDAL, Apple Music, VRChat and Telegram open in their app | done |

## Rich presence and integrations

Needs: `protoncord.presence`, `net`, and the companion-process bridges in `capture`

| Plugin | What it does | Status |
|---|---|---|
| MusicControls | Control Spotify and other players, with lyrics | planned: no interface gives plugins the system's media session, what a player is playing or control of it, and plugins have nowhere to draw a player |
| CustomRPC | Add a fully customisable Rich Presence (Game status) to your Discord profile | done |
| RpcEditor | Change the type and text of any activity your profile shows | done |
| RichPresence hub | Activities from AudioBookShelf, osu!, stats.fm, Jellyfin, Plex, Navidrome and Gensokyo Radio; folds in AppleMusic, LastFM and MusicRichPresence | planned: Jellyfin, Plex, Navidrome and AudioBookShelf are servers of your own, which `net` cannot be approved for ahead; osu!'s tosu is a local WebSocket; AppleMusic and MusicRichPresence need the system's media session; LastFM needs an API key; stats.fm and Gensokyo Radio alone would leave most of the hub out |
| SteamStatusSync | Match your Steam status to your Discord status | planned: it tells Steam through `steam://` links on each status change, and a plugin may open only web links, just after a click |
| RpcStats | An activity counting the messages you sent today, or since it started | done |
| SpotifyActivityToggle | A button beside the message box turns showing your Spotify activity on and off | done |
| GameActivityToggle | A button beside the message box turns showing your game on and off | done |
| XSOverlay | Discord notifications in the XSOverlay VR overlay | planned: the events are there, but XSOverlay listens on a local UDP port and `net` only makes HTTPS requests |
| OrbolayBridge | Connect to the Orbolay overlay | planned: Orbolay listens on a local WebSocket, and `net` only makes HTTPS requests to public hosts |
| DiscordMCP | AI tools that speak MCP use your Discord through a tool server the plugin provides: 100 tools to read, search, send, react, organise, follow events and moderate, each kind of action behind its own switch. See [DiscordMCP](discord-mcp.md) | done |
| TriviaAI | A plugin that helps you answer trivia questions using AI | planned: needs an AI service's API key, which a check does not have |

## Appearance

Needs: `protoncord.theme`

| Plugin | What it does | Status |
|---|---|---|
| ClientTheme | One colour tints the client | done |
| ThemeLibrary | A library of themes for Vencord | left out: there is no library of themes made for Phoenix, and Vencord's CSS themes do not apply to it |
| QuickThemeSwitcher | Switch themes from a menu | done |
| FontLoader | Draw the client in installed fonts | done |
| AlwaysAnimate | Always animate server icons, avatars, decor and more | planned: needs the place in Phoenix that pauses animated avatars and icons until hovered, not found yet |
| Snowfall | Change the type of snow displayed (Affects performance) | left out: Phoenix draws a frame only when something changes, so falling snow would keep it drawing every frame |

## Developer

| Plugin | What it does | Status |
|---|---|---|
| Experiments | Discord's experiments and developer settings | done: User Settings lists Experiments, Build Overrides and Developer Options; the account is not made staff |
| DiscordDevBanner | Discord's developer banner with the build number | planned: Phoenix already shows its release channel, build and version at the foot of the settings sidebar; its staff banner is not found yet |
| IconViewer | Browse Phoenix's icons | planned: needs a plugin page that draws images; pages show text rows only |
| StartupTimings | How long each part of startup took | planned: Phoenix keeps its startup timeline for its staff DevTools; the host's own startup marks are not given to plugins yet |

## Fun
Small, but people install them:

| Plugin | What it does | Status |
|---|---|---|
| Moyai | A 🗿 boom for each 🗿 sent in the conversation you have open | done |
| Soggy | A soggy cat that plays a song when clicked | planned: Equicord publishes the cat only as WebP, which the host does not decode (PNG and JPEG, with Windows' built-in codecs only) and the kit cannot read; its song would also be cut to the 30 seconds a clip may be |
| Animalese | Short messages in the conversation you have open read out in Animal Crossing voices | done |
| KeyboardSounds | Opera GX or osu! sounds as you type | done |
| WigglyText | Wiggly text with ~~ marks | planned: a renderer changes a message's text but cannot animate it |
| PartyMode | Everything spins and shakes | planned: it is Discord's party mode, confetti from the message box's caret on each key and the window shaking; a plugin is not told of keys typed or where the caret is, and shaking would move Phoenix's window |
| CursorBuddy | A pet that follows your cursor | done |
| Ingtoninator | Adds -ington to a random word of each message you send | done |
| Jumpscare | A rare jumpscare when you open a channel | done |
| Equissant | Click the Equicord logo enough and something happens | left out: Phoenix has no Equicord logo to click |
| SecretRingTone | Incoming calls always ring with Discord's secret ringtone, or the Snow Halation theme | done |
| HopOn | Replies "hop on" when someone mentions a game | planned: kept for later, as the user asked |
| Petpet | Adds a /petpet slash command to create headpet gifs from any image | left out: a command can only send text, and this needs to fetch an image, draw a GIF and upload it |
| TalkInReverse | Reverses the message content before sending it | done |
| Remix | Edit images before you send them | planned: plugins are given each file as it is sent (`protoncord.uploads`), but Remix is a drawing editor, and neither Phoenix nor the host has a window a plugin can draw an image in |
| LoadingQuotes | Your own quotes on the loading screen | planned: where Phoenix draws its loading screen's quotes is not found yet |

## Built into the host

- **Plugin store and installer** (UserpluginInstaller), **new-plugin notice** (NewPluginsManager) and **toolbox menu** (EquicordToolbox, EquicordHelper) belong to the host, not to plugins.
- Already in Phoenix: Secure Messaging, Translate (to take in MessageTranslate and TranslatePlus), Questify, SpotifyCrack, NoBlockedMessages (to take in ClientSideBlock).

## Left out

- Browser builds and Electron internals: the `.web` and `.browser` plugins (arRPC, NoDeepLinks, WebContextMenus, WebKeybinds, WebPWA, WebScreenShareFixes) and EquibopStreamFixes.
- Electron DevTools and webpack internals: ConsoleJanitor, ConsoleShortcuts, NoDevtoolsWarning, F8Break, ReactErrorDecoder, DevCompanion, ElementHighlighter, WebpackTarball.
- CSS and React fixes for web Discord's layout: ThemeAttributes, FixCodeblockGap, BetterSettings, SearchFix.
- CrashHandler: a native crash ends the process, so there is nothing left to recover.
