# Bundled plugins

The setup program installs these into `%APPDATA%\ProtonnCord\plugins`, switched off. Turn one on under **ProtonnCord → Plugins**; one that asks for permissions shows them first. To write your own, see [the plugin API](plugin-api.md).

## Secure Messaging

End-to-end encrypted DMs and group DMs, compatible with the Electron ProtonnCord client. **Link previews** in its settings shows previews of links in encrypted messages; it sends those links to Discord and is off until you turn it on. See [Secure Messaging in Phoenix](secure-messaging.md).

For message text in desktop notifications, turn on **Text in notifications** in its settings, for each account. Windows can then show the text on the lock screen and keeps it in its notification history. These replace Discord's own notifications and have none of their buttons.

## Translate

Right-click a text message and select **Translate** to display its translation in the message body, and **Untranslate** to restore the original. Translations last until Discord closes. The language button beside the message box has what changes while talking: **Translate what I send**, and the languages to send and read in. Secure Messaging conversations are excluded.

**Translate with** on the plugin's page picks the service. Google Translate is the default and needs no key; OpenAI, DeepL, Kagi and Google Cloud Translation use a key of your own, or for Kagi a session token. The text you translate goes to the service picked. A key is kept encrypted for your Windows account; one in the environment as `OPENAI_API_KEY`, `DEEPL_API_KEY`, `KAGI_SESSION_TOKEN` or `GOOGLE_TRANSLATE_API_KEY` works as well. For OpenAI the page also has the model and how long it reasons.

## DiscordMCP

AI tools that speak MCP (Claude, Codex, Cursor and the like) use your Discord as you: read and search, send and react, organise the server bar, follow conversations as they happen and, if you allow it, moderate. Each kind of action has its own switch on the plugin's page, pings are off until you turn them on, and nothing ever signs in, changes the account's security or spends money. Copy the entry for your tool from **Connect a tool** on the page; the server it starts is installed with the plugin. Setup, the switches and all the tools are in [DiscordMCP](discord-mcp.md).

## Agents

Formerly GrokIsThisTrue; an update keeps its keywords, keys and switches.

Start a message with a keyword and a request: reply to someone's message with `@claude who is this`, or to a claim with `@grok is this true`. The message goes as you typed it; then an AI reads the conversation, the message you replied to (whole, with its pictures) and what Phoenix knows of the people in it, checks what it is not sure of, and its answer follows as your next message, replying to the same message without a ping. While it works, your request shows a 👀 reaction, taken off once it is done or has failed. Asked in the open, the agent answers as itself: short, in plain words, with code in a code block when the answer is code. A message you ask for with the slash command, or that an automation posts, is written as you, since nobody saw it asked for. **About you** takes what it should know of you and how you want to be answered, which comes before its own rules for writing. Answers it posted before are marked as an agent's in what it reads, so it does not take them for something you said. A message has at most 280 characters unless you change **Longest message**. A keyword alone asks whether the message you replied to is true.

Each keyword is also a slash command: `@claude` is `/claude`. A request made with it is not sent, and nobody else sees it. It shows in the conversation as Discord shows an app's private answer, marked **Only you can see this**. While the agent works it shows the steps it takes as it takes them (the commands it runs, what it searches for, the files and pages it reads and the MCP tools it uses, for the tools on this PC) and the time it has taken. Then it shows the answer, how long it took, what answered and how many steps it took. Dismiss takes it away. Discord never has it. When you asked for something to be said in the conversation, the agent posts that, and the private answer says so. An agent may also write you a note beside its message, or answer somewhere else when you ask it to: `@claude dm me when it's done` shows its answer in the conversation to you alone. Where this Phoenix build cannot show such a message, the answer opens in a window instead. Up to four requests are worked on at once, one per keyword in a conversation.

Pick a keyword under **Keyword** to see its settings. Each has its own **Answer with** and **Model**: `@claude` is Claude Code, `@grok` the Grok CLI, `@gemini` the Antigravity CLI and `@codex` Codex until you change them, and **Add** makes another keyword. An update that brings a new keyword adds it once to the ones you have, unless you already use it; remove it and it stays gone. **Claude Code**, **Codex**, **Grok CLI** and **Antigravity CLI** (Google's `agy`, for Gemini) run that tool on this PC, signed in with your own subscription: install it and run it once to sign in. **OpenCode** runs `opencode` with the providers you set up in it (`opencode auth login`, or its own settings file), so any model it lists can answer, and its keys stay with it: the plugin never asks for them. The plugin gives it the question on its input or in a file it deletes afterwards, never on its command line, and unless you switch on **Let it act** it gets no tools but a web search, and none of your files, MCP servers or settings. That holds for the Grok CLI too, which otherwise takes what you set up for Claude Code and Cursor (their instructions, skills, hooks and MCP servers) as its own: it is run with those switched off. Every agent ends its answer with a tagged message and note, and only those are delivered, never what it says it is about to do. The Antigravity CLI is run as an agent the plugin writes for each question, beside it in its folder and deleted afterwards, which names its only tool (a web search, when **Search the web** is on) and leaves out its own skills, rules and MCP servers. It takes only text when it is run this way, so it is told how many pictures the message has but not shown them: letting it read them as files would let it read the plugin's other files too. Claude Code and Codex are run so that they keep no record of a question, and the Antigravity CLI's record of one is deleted once it has answered; the Grok CLI has no such switch, and keeps each one in its own history, in `.grok\sessions` in your user folder, as it does everything it is asked. OpenCode is run with a server of its own and with settings made for each question, over yours: every tool refused but a web search (OpenCode's own) and the Discord tools, your MCP servers switched off by name, and its session deleted once it has answered. Its own `AGENTS.md` and plugins, in its settings folder, still count. To find the thinking levels of its models and the names of its servers, the plugin reads what `opencode debug config` prints, and keeps nothing else of it. An `@` in the conversation reaches a tool as a full-width `＠`, because Claude Code and the Grok CLI attach the file that an `@path` in what they are asked names. The **Anthropic**, **OpenAI**, **xAI**, **OpenRouter** and **Gemini** APIs use your key: paste it into the keyword's key field, where it is sealed for your Windows account, or set `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `XAI_API_KEY`, `OPENROUTER_API_KEY` or `GEMINI_API_KEY`. **Model** is a dropdown of what the backend offers: the lists Claude Code, Codex, the Grok CLI, the Antigravity CLI, OpenCode and each API give, found again once a day, and when you pick the keyword. Claude Code lists a new model only from the version released with it but runs it before that, so Claude's newest models known to the plugin are listed with an older Claude Code too. **Thinking** sets how hard it thinks, from the levels that backend and model take: **Low** to **Max** for Claude's API models, the ones Claude Code and Codex list for each of their models (some go on to **Ultra**), the ones the Antigravity CLI lists for each of its models, the variants set up for a model in OpenCode's settings (a model with none there has no **Thinking**), and the levels each other API takes. Deeper answers take longer. A level the model does not take, after you change the model, becomes the nearest it does. Keywords kept from before **Medium** was the first are set to it once; set one back to Low and it stays. The Grok CLI and xAI have no such setting, since Grok's models think as they do.

**Let it act**, for a tool on this PC other than OpenCode, which has nothing that reviews each step before it is taken, lets it do what you ask, not only answer: it runs commands and reads files, looking on this PC first for anything of your own, and with its Discord tools and the MCP servers you switch on it can send messages, DMs and files wherever you told it to. It is given the conversation's ID and yours for that. Besides those it has a web search when **Search the web** is on, and nothing more unless you add it. The tool's MCP servers are under the keyword, in the **MCP server** dropdown: pick one and switch **Use** on for it, and the dropdown says which are on. Each keyword has its own; one from before keywords had their own follows what was switched on for its tool. They are all off until you switch one on, and listed again before every answer that acts, so one you add later stays off too. With none on, Claude Code runs with none of your settings, skills or plugins; with one on, it has your settings but still no skills, and no tools but a shell, a file reader and that server's. Codex runs without its own plugins and apps. The Grok CLI lists the servers it would use, its own and those it takes from Claude Code and Cursor; with none on it has no way to any of them, and with one on, the others are refused by name. The Antigravity CLI's agent has a shell, a file reader and, with a search, a page reader; with none on it has none of your MCP servers, and with one on, a rule refuses each of the others. With the keyword's **T3 Code** on, as it is unless you switch it off, it is told how to start, message and read your T3 Code threads, so `@claude get a T3 thread on this bug in D:\Projects\app` works as soon as T3 Code is installed, with nothing to set up. Each step is approved by the tool's own automatic review (Claude Code's, the Grok CLI's and the Antigravity CLI's auto mode, Codex's approve-for-me), which is told what you asked; it is given up to half an hour. Only your question is a request: the model is told that nothing in the conversation is, but people in the chat can still try to steer it, so switch it on only for keywords you need it for.

**In Discord**, for a tool on this PC, says what its Discord tools may do: DiscordMCP's tools, served by Agents itself for each run, so DiscordMCP need not be on. **Read** (the usual one, for a keyword that does not act) reads every server, channel, DM, message, member and profile you can see, not only the conversation asked in, so `@claude what did Ann say about the release in the dev server` works. **Read and write** (the usual one for a keyword that acts) also sends, replies, reacts, and edits or deletes your own messages; **Read, write and organise** also handles folders, mutes, read marks, notes, friend requests, blocks and new DMs; **All of it** also moderates, manages and joins or leaves servers. **Nothing** gives it none. Everything is done as you, and **Ping people** (off until you switch it on) decides whether what it sends notifies anyone it names. Each run has a secret of its own, which stops working when the run ends, and DiscordMCP's own switches and secret are not touched. The Grok CLI starts a folder's own servers only in a folder it trusts, so its runs are in five folders of the plugin's own, `grok-0` to `grok-4` in its data folder, which it is told to trust and keeps in its list of trusted folders. Each is an empty git repository of its own, since the Grok CLI trusts the whole repository a folder is in: its trust ends at that folder. A keyword that does not act sends only files it downloaded with the tools, never one of this PC's. The APIs have no Discord tools yet: they cannot start the tools' server, and each would need its own tool loop.

Ask for something to happen from now on and the agent sets up an automation instead of doing it once: `/claude react to every message Ann sends with 🔥`, `@claude whenever someone here asks about the release date, answer them`. An automation is for the messages of the people or in the conversations it names, optionally only those with some text in them, and it reacts with an emoji, replies with a fixed text as you, or asks its agent again about each message when that needs judgment. It can end at a time or after a number of runs. The plugin runs it on each new message without asking the agent, except for the last kind. A reaction or a reply runs at most 20 times a minute and an agent at most 10 times an hour, and none runs for a message it posted itself; up to 20 are kept. They are listed under **Automations**, each with a switch to pause it and **Remove**, and the agent that made one changes or stops it when you ask. New messages are only watched while one is on.

**Try it** asks a question about the conversation you have open, as you would type it with its keyword, and shows on the page the message it would post and any note for you, without posting it; a keyword that may act still does what it is asked. When an answer in chat does not come, a notification and the page say why. Secure Messaging conversations are never read or answered in.

## Questify

Each quest in Discord's Quests page gets a **Complete** button where Discord's own says Watch or Play, and Questify's page lists them too. Nothing is accepted or reported until you press it, or switch on **Complete automatically**, which asks for every quest. Questify then accepts the quest and finishes it in the background: video quests at real speed, play, stream and activity quests without the game or a stream.

Quests run one at a time, in the order you asked for them; the others say **Queued**. Questify pauses a few seconds after accepting a quest and 10 to 20 seconds between quests, reports a video's progress every 8 to 12 seconds and sends a heartbeat every half minute. **Stop** pauses a quest and keeps its progress. A request Discord refuses is tried again later and later; after four failures the quest stops with **Retry**. Claim the reward with Discord's own button, which comes back once a quest is done; **Notifications** says when one is ready.

Every request ProtonnCord makes to Discord itself, for any plugin, goes one at a time with a pause between them, and a route Discord rate limits waits until Discord says it may go again.

**Hide the Quest Bar** hides the Quest and Bounty bars above the account panel. The preference is saved across launches. Quests remain accessible through Discord's Quest Home.

## NoBlockedMessages

Messages from people you blocked or ignored are taken out of chat, where Discord leaves a line to open them with. **Hide** says whose: **Everyone**, but those under **Except** (whom Discord then shows as it always does), or **Only some**, those under **People**. Both lists offer the people you blocked or ignored. **Ignored people too** and **Replies to them too** say what else goes; a reply that stays shows as an ordinary message, without the "Blocked message" header. AutoMod's messages about them stay. Changes apply at once.

## NoTrack

Removes what Discord collects from the reports Phoenix sends. **Analytics** empties the events from Phoenix's analytics reports (what you click, open and use); the reports still go out, with nothing in them. **Performance metrics** stops Phoenix recording timings and error counts, so it sends no metrics reports. It is not there on a build whose metrics cannot be stopped. Both are on by default and apply at once.

## SilentTyping

Nobody sees you typing: Phoenix's typing requests never reach Discord. A button beside the message box turns hiding on and off. Without it (**Button beside the message box**) typing is always hidden.

## Signature

Ends each message you send with the line you write under **Signature**, quoted, small or plain. A button beside the message box turns it on and off. Edits keep the signature the message was sent with, and a message with no room for one goes without.

## SilentMessageToggle

A button beside the message box sends your messages without notifying anyone, as `@silent` does. By default it is for the chat you press it in and turns itself off after one message. **The button is for** can make it **Every chat**, and with **Turn off after one message** off it stays on, after a restart too with **Keep it after a restart**. Messages with files are not made silent, as plugins are not given those.

## WriteUpperCase

Starts each sentence and line you send with a capital letter. Words under **Never capitalise**, such as `iPhone`, stay as they are, and so do code, links, mentions and emojis. The full stops of `e.g.` and of an ellipsis end no sentence.

## TalkInReverse

Sends your messages backwards, character by character: `hello there` is sent as `ereht olleh`. Links, mentions and emojis stay as they are, so they keep working. A button beside the message box turns it on and off. Edits are left as typed.

## PolishWording

Tidies what you send. `dont` becomes `don't`, or `do not` if you prefer; switched on, sentences start with capitals and lines end with full stops, in the share of messages you choose. Words that are words without their apostrophe, such as "ill" and "wed", are left alone, and so are code, links, mentions and emojis.

## ClearURLs

Removes tracking parameters, such as `utm_source`, `si` and `fbclid`, from links in the messages you send. The rules come from the ClearURLs project and are fetched again each day; until they first load, a built-in set covers the common trackers. Links in code are left alone.

## TextReplace

Replaces text in the messages you send by your own rules, a table on its page that is used from the top down: what to find, what to replace it with and, if you like, what a message must have for the rule to be used. Text is replaced wherever it is found; a regex is written `/pattern/flags`, as in Vencord. One that cannot be read is named under the table. Rules an earlier version kept in `rules.json` are taken over.

## SendTimestamps

Write a time in backticks, such as `` `18:30` `` or `` `6:30 pm` ``, and it is sent as a Discord timestamp for the next time it is that time where you are. Everyone sees it in their own time zone.

The calendar button beside the message box asks for a time, such as `18:30`, `tomorrow 9:00`, `friday 6pm`, `25 Dec 18:30` or `in 20 minutes`, and puts it in the message box as a time, a date, both, or how long it is until then. With nothing typed it is the time now. Nothing is sent until you send it.

## NoF1

F1 no longer opens Discord's help centre in your browser. Ctrl+Shift+H still does.

## Title

The window title says a name of your own where it says Discord, as in `#general | Server - ProtonnCord`. **Name** on its settings page sets it.
## MoreCommands

Adds slash commands that work on text. Type `/` in the message box and they are listed with Phoenix's own:

- `/lenny` and `/disapprove` add ( ͡° ͜ʖ ͡°) or ಠ_ಠ to your message;
- `/mock`, `/reverse`, `/uppercase` and `/lowercase` send your message changed;
- `/choose` sends one of your comma-separated choices, picked at random;
- `/wordcount` counts the words and characters in your text and shows the count to you alone.

Links, mentions and server emojis stay as they are, so they keep working. A command whose name Phoenix or another plugin has already is left out.

## GoogleThat

Adds `/googlethat`, which sends a link to a web search for what you type. **Search engine** picks Google, Bing, DuckDuckGo, Brave, Ecosia or Startpage. **Link text** is what you searched for, linked to the search, or the address itself.

## CustomCommands

Your own slash commands that send saved text, in a table on the plugin's page: the command, what it sends and, if you like, the description Phoenix lists it with.

Each `{word}` in the text is an option the command asks for, filled in with what you type: `Hello, {who}!` asks for `who`. A typed `\n` is a line break. A name is made one Phoenix takes, `Good Morning` becoming `/good-morning`, and a command that cannot be used is named under the table with the reason. Commands an earlier version kept in `commands.json` are taken over.

## MessageTags

Saves messages as tags, each a command of its own: `/name` sends its message. The settings page has a table of them, and names under it any that cannot be a command, such as one with the name of another. `/tags-create` saves one from a conversation, `/tags-list` and `/tags-preview` show your tags to you alone, and `/tags-delete` removes one. Type `\n` in a message for a line break. There can be 21 tags.

## AlwaysTrust

Links open without Discord asking whether you want to leave it. Your list of trusted sites is not changed, so switching the plugin off brings the question back.

## NoSystemBadge

Discord's taskbar button shows no unread badge. Switched off, the badge comes back the next time your unread count changes.

## MiddleClickTweaks

Middle-clicking a link or an image does not open it in the browser. A left click still does. The original's paste settings are for Linux, where a middle click pastes.

## Unindent

Code blocks lose the indentation all their lines share, so code pasted from deep inside a file starts at the left edge. It works on the code blocks you send and edit, and on the ones chat shows you; each has a switch. Where there is indentation to take off, tabs count as four spaces.

## NormalizeMessageLinks

Links into Discord Canary and PTB (`canary.discord.com`, `ptb.discord.com`) become plain `discord.com` links, so they open in whichever Discord the reader uses. It works on the links you send and the links chat shows you; each has a switch.

## BlockKeywords

Hides messages that hold a word you block. The settings page has a table of them: a word or phrase matches whole, in upper or lower case, and `/pattern/i` is a regular expression as JavaScript writes it (with the flags `i`, `m` and `s`; without `i` its case counts). One that cannot be used is named under the table. Only the text of a message is looked at, not its embeds. Changing the table asks again about the messages on screen.

## ToneIndicators

A tone indicator in a message, such as `/j` or `/srs`, is spelled out in a small line under it: `/j: joking · /srs: serious`. It knows the common ones; the table **Your own** adds more, and yours are used first. Indicators in code, links and `s/find/replace` are left alone.

## UnitConverter

Amounts in the other system's units are converted into yours in a small line under the message, such as `5 km ≈ 3.11 mi`: lengths, weights, volumes, temperatures and speeds, at most six to a message. **Convert to** is **Imperial** or **Metric**, to begin with whichever your PC's region uses. `1,500 m` is fifteen hundred and `1,8 m` one and eight tenths. Gallons and fluid ounces are the American ones. Amounts in code are left alone.

## ContentWarning

A message holding one of your trigger words is drawn as a spoiler, so you see it only when you click it, and a small line under it names the words it holds (**Say which words it holds** turns that off). The settings page has a table of the words; each word or phrase matches whole, in any case. Pictures and embeds are not covered.

## HideMessages

**Hide Message** on a message's menu takes it out of chat, for good. The settings page lists the newest 20 you hid, each with **Show**, and **Show all** brings every one back. Which messages is saved, but not what they say: after a restart the page gives only a message's time until its conversation is opened. Hiding a DM from the list is not done yet.

## HideAttachments

**Hide Media** on the menu of a message with attachments or embeds draws it without them, with a small "Media hidden" line in their place. The same item brings them back: while any are hidden it reads **Hide or Show Media**, as a menu cannot say which messages are. **Show all** on the settings page does it for every message. Which messages are kept after Phoenix restarts.

## RevealAllSpoilers

**Reveal Spoilers** on a message's menu draws its text spoilers revealed, and **Reveal Spoilers in Chat** does it for every message in the conversation sent until then. Both last until Phoenix restarts, and either item can be switched off. They are on the menu once a message with a spoiler was shown. Spoilered attachments are left as they are.

## ImageLink

A message that is only a link to an image shows the link above the image, where Phoenix would show the image alone.

## AutoCodeblockLanguage

A code block sent without a language, such as ```` ```let x = 1;``` ````, is drawn highlighted as the language it looks like: Rust, Python, JavaScript, TypeScript, JSON, HTML, CSS, C, C++, C#, Java, Go, shell, SQL, Lua, YAML, PHP or Ruby. A block it is not sure of is left plain. Only how chat shows it changes; the message stays as it was sent.

## TabComplete

Typing a code block in the message box works as it does in an editor. Inside a block opened with a language, such as ```` ```lua ````:

- **Tab** indents to the next level, or every line of a selection, and **Shift+Tab** takes a level back out.
- **Enter** keeps the line's indentation and goes a level deeper after `then`, `do`, `function(...)`, `{`, `:` in Python and the like; a closing `end`, `else` or `}` moves back out. In Luau it writes the `end` of an `if`, `for` or `function` for you. Outside a code block Enter sends as always.
- A list of suggestions opens over the message box as you type: keywords, Roblox's globals, services (`game:GetService("`), members after `.` and `:`, C and C++ headers after `#include <`, and words already in the message. **Tab** or **Enter** picks one, **Up** and **Down** move through it, **Escape** closes it, **Ctrl+Space** opens it, and a click picks a row. It opens under the word being typed, in the colours, corners and shadow of the theme in use, and each suggestion is coloured as code blocks colour that kind of code.
- Each suggestion shows its type or signature, such as `(x: number, min: number, max: number): number` for `math.clamp`, coloured as code: parameter names, types and keywords each in their own colour. Functions and variables the message's own code declares are suggested with theirs (`local part = Instance.new("Part")` is a `Part`).
- Picking a function writes its call with the arguments it needs: `math.clamp(x, min, max)` with `x` selected, to type over. **Tab** goes on to the next argument, **Shift+Tab** back to the one before, and Tab after the last puts the caret after the brackets. A function that needs no arguments leaves the caret after `()`, and one that only takes optional ones leaves it between them. When the brackets are already there, only the name is written.

**Code blocks**, in its settings, has each language's: whether TabComplete works in its blocks, the words after the fence that name it (`lua luau rbx roblox` for Luau), and how many spaces a level is.

A language server suggests what fits the code itself, so a Roblox script gets the types of `Instance.new("Part")`, the members of a service and the like; without one, or while it starts, the built-in lists are used. **Add a language server** offers one for each language TabComplete knows: luau-lsp (with Roblox's types and API documentation), clangd, pyright, typescript-language-server and rust-analyzer. Searching it, by a name or a language, finds the nearly 300 more of [Mason's registry](https://github.com/mason-org/mason-registry) that run on Windows, the list Neovim's users install theirs from. **Install** asks you to let TabComplete run what it needs (the server, and Node.js, Python, Rust, Go, Java, .NET or Ruby when it is made with that, which it needs you to have), then puts it in the plugin's folder, or Go's own for a Go module. **Use a server you already have** adds a program on `PATH` by the command that starts it, as `gopls serve`, and the names of the blocks it is for.

**Language servers** lists the ones there are, those TabComplete found on the PC too, with a switch for each and how it stands: running, not found, or that there is an update. A click on a server's name opens what can be changed about it: the block names it is for and the arguments it is started with, which come from [nvim-lspconfig](https://github.com/neovim/nvim-lspconfig) at first, **Update**, and **Remove**, which deletes it and gives back what it was allowed. For a block more than one server is for, the one added last is used, and one for many languages, such as a spelling checker, only where no other is.

Phoenix's message box is read through Windows UI Automation and edited by typing keys into it, so a large edit far from the caret takes a moment. Conversations Secure Messaging protects are left alone.

## ExportMessages

**Export Message** on a message's menu saves it to a file where you choose. **Format** picks what is saved: **Text**, one line with when it was sent, who sent it and its text, such as `[2026-12-05 02:52:13 UTC] Ann (ann): hello`, then a line for each attachment, with its link, and each sticker; or **JSON**, what Phoenix knows of the message as data. It shows on messages with text. Messages Secure Messaging protects cannot be exported.

## ClientTheme

One colour tints the whole client: Phoenix's sidebars, chat and panels take the hue of **Colour**, each as much lighter or darker than it as in Phoenix's own theme. A light colour switches Phoenix to its light theme so text stays readable. It goes over the active theme, so it also replaces a gradient client theme's panels.

## QuickThemeSwitcher

A button beside the message box lists Discord's own colours and every theme that can be used. Choosing one switches to it at once and saves the choice, as its switch on the Themes page does.

## FontLoader

Shows Discord's text in fonts installed on your PC: **Text**, for headings too unless **Headings in the text font** is off, and **Code**. Each is a dropdown of the fonts Windows has; one that is uninstalled later says so there, and Phoenix's own is used.

## CopyMessageTimestamp

A message's menu gets **Copy Timestamp** and **Copy Relative Timestamp**, which copy when it was sent as Discord timestamp markdown, such as `<t:1796427351:f>`. Pasted into a message, everyone sees it in their own time zone. **Copy Date** and **Copy Time** do the same for only the date or the time. The page has a switch for each of the four; the last two start off.

## ViewRaw

**View Raw** on a message's menu opens a window with the message's text exactly as it was written, markdown and all, and below it what Phoenix knows of the message as JSON: its ID, channel, author, time, type and flags. **Copy Content** and **Copy Data** copy either.

## BaseDecoder

**Decode Base64** on the menu of a message with text decodes the Base64 in it and shows what decodes to readable text, with **Copy**. It reads the URL-safe alphabet too, so the parts of a JSON Web Token, and one piece broken over several lines. A piece of fewer than eight characters is shown only where there is no longer one, as many ordinary words of that length decode to something by accident. Where nothing decodes, the window says so.

## CopyUserURLs

**Copy User URL** on a user's menu copies the link to their profile, `<https://discord.com/users/…>`. The angle brackets stop it unfurling when pasted into a message.

## CopyUserMention

**Copy User Mention** on a user's menu copies `<@…>`, which mentions them when pasted into a message.

## CopyChannelMention

**Copy Channel Mention** on a channel's menu copies `<#…>`, which links to the channel when pasted into a message.

## ReverseImageSearch

**Search Image** on an image's menu opens a reverse image search for it in your browser, on Google Lens. Its settings page turns on Yandex, SauceNAO, IQDB, Bing, TinEye and ImgOps as well; with more than one on, each has its own **Search on …** item. It needs to open links and to read the image you picked.

## MessageLogger

Keeps what deleted messages said, and what edited ones said before. Its settings page lists them newest first, with who wrote them, where and when: an edit shows the part that changed, a deleted picture its file's name, and a row that does not fit opens when clicked. Search looks through all of them. The newest 1000 are kept, after a restart too, until **Clear**. You can leave out bots, your own messages, and people, chats, channels and servers, picked by name or with **Never Log** on their own menu. A message is known if Phoenix had loaded it, or it arrived while the plugin was on. Showing deleted messages and old edits in the chat itself is not done yet.

## KeywordNotify

Shows a notification for each message that has one of your keywords, and keeps the last 50 under **Matches** on its page. The keywords are a table on the page. A word or a few are found as whole words, whatever their capitals; between slashes a keyword is a regular expression, `/proton\w*/i`, with the flags `i` (any capitals), `m` and `s`. A message's embeds are looked in too. **Only from** and **Never from** take people, conversations, channels and servers, and **Ignore Keywords** in the menu of any of them adds it to the second. Bots are left out unless you switch **From bots too** on or pick one under **Only from**. Your own messages never notify you. Keywords of an earlier version's `keywords.json` are moved to the table once.

## CustomIdle

Choose how long without input Discord waits before it shows you as idle: 30 minutes at first, from its own 10 minutes up to a day, or never.

## DisableCallIdle

Discord no longer ends a DM call after you have been alone in it for a few minutes.

## MultiVoice

Each of your signed-in accounts can be in a voice call at the same time. Phoenix normally hangs up one account's call when another account joins one; with MultiVoice on, switching accounts and joining a call leaves the other account's call as it is. Switching the plugin off leaves calls going on as they are; from then on, joining a call can hang up another account's call again.

## NoRPC

Other programs on this computer cannot talk to Discord through its local RPC, so games and apps that show what you are doing, or control Discord, will not find it.

## PlatformSpoofer

**Show me on** is the platform others see you on: Android, iOS, Web, Xbox, PlayStation or VR. It shows from Discord's next connection.

## NoServerEmojis

Typing `:name` in the message box offers only standard emojis, as many as before. Server emojis stay in the emoji picker. Vencord's choice of the current server's emojis is not there yet: Phoenix's results name a server only by its name.

## MessageNotifier

Shows a notification whenever one of the people you pick sends a message anywhere you can see it: who and where, and what it says. Pick them on its page, or with **Always Notify Me** in their menu.

## PingNotifications

Shows a notification for mentions of you and for direct messages, and if you want for anything your friends send in servers, with mentions written out as names. People you blocked and messages sent with `@silent` never notify. Phoenix's own notifications still show; this plugin cannot change or stop them.

## ToastNotifications

Shows a card in a corner of Phoenix's window for a mention of you or a direct message, and if you want, for anything your friends send in servers: their avatar, their name, where it was sent and what it says. Clicking the card moves chat to the message when its conversation is the one open, and otherwise closes it, since Phoenix cannot be switched to another conversation yet; the cross closes it. **Corner** says where the cards go, and **Time shown** how long each stays, not counting while the mouse is on it. At most three show at once, newest nearest the corner. People you blocked, messages sent with `@silent` and, while Phoenix is in front, the conversation you have open show none. **Try it** shows a card. Phoenix's own notifications still show.

## CommandPalette

Ctrl+Shift+P (or the keys you set on its page) opens a palette near the top of Phoenix's window. Type to narrow it, move with the arrows and press Enter, or click a row: go to the newest or the first message of the channel you have open, copy its ID or a link to it, or switch to one of your themes. Escape or a click elsewhere closes it. Its page lists the keys under **Shortcuts**. Keys that Windows, text editing or another plugin needs are refused, and keys that are one of Phoenix's own shortcuts open the palette in its place. Opening a conversation from the palette is left out: Phoenix cannot be switched to another channel yet.

## Jumpscare

Each channel you open has a 1 in 1000 chance (or 1 in what you set) of a jumpscare: the troll face grows over the whole window and shrinks away in 0.7 seconds while its song plays, at the **Volume** you set. Clicks go through it. **Try it** shows one now. The face and song are Equicord's, downloaded once.

## CursorBuddy

A pet follows your mouse over Phoenix's window. **Pet** is Oneko the cat, who naps or scratches once it catches up, or the Fatass Horse, who fades when the mouse is on it and wanders off after 9 seconds of it still. **Speed** sets how fast it runs; **Fur** and **Outline** colour the cat, and **Size**, **Fade near the mouse** and **Roam when the mouse is still** are the horse's. It sleeps once the mouse has been still for five minutes, or one with another window in front, and then costs nothing. Clicks go through it. The sprites are the ones Equicord uses, downloaded once. The horse does not shake the window, as Equicord's can.

## RelationshipNotifier

Shows a notification when a friend, a friend request, a server or a group DM is gone; switch off those you do not want to hear of. When Discord connects, it also compares what your account has with what it had last time and tells you what went while Discord was closed; more than three at once become one notification. Its page lists the latest under **Recent**. Phoenix does not say who ended a friendship or left a server, so changes you make show too.

## NoProfileThemes

Other people's profiles are shown without their Nitro theme colours, in the plain card. Phoenix colours a Nitro profile without colours from its avatar, so the profile is shown as one without Nitro; its badges, banner and profile effect stay. Your own profile keeps its colours. It applies to profiles Phoenix receives after you switch it on.

## FakeProfileThemes

Theme colours hidden in a bio as invisible "3y3" text are shown as the profile's theme, as Vencord's plugin does, so people without Nitro can have one. A profile with colours from Nitro keeps those. To set yours, pick **Primary** and **Accent** (or paste two such as `#5865f2,#eb459e` in either), press **Copy** at **Colours for your bio** and paste it anywhere in your bio. People see it only if they use this plugin or Vencord's; you do not see it on your own profile, which ProtonnCord never changes.

## VoiceJoinMessages

Shows a notification when a friend joins a voice channel, with where and who else is there, and when they leave unless you switch **When they leave too** off. It says nothing while you are in the same channel unless you switch that on. **Only these people** are told of if you pick any, friends or not, and **Never these people** are not; **Ignore Voice Joins** in someone's menu adds them to the second. The page lists the latest under **Recent**. Vencord posts these in your DM with the friend; Phoenix has no such messages. A friend already in voice when Discord started may be told about once, at their first change.

## IRememberYou

Keeps the names and IDs of your friends and of everyone in your DMs and group DMs, so you still have them if a friend, a DM or a server is lost. Nobody is forgotten; a new name replaces the old one. Its page lists them, and finds them by name or ID. Bots are left out unless you switch **Bots too** on.

## Ghosted

Counts the DMs whose last message is from the other person. Its page lists them, newest first, each with since when it waits and **Done** to take it off; answering takes it off by itself, and so does closing the DM. Group DMs and bots are left out unless you switch them on, and so is anybody under **Never count**, which **Ignore Unanswered DMs** in their menu adds them to. It learns from what arrives while Discord is open, so an answer sent from another device while Discord was closed needs **Done**.

## ShowMeYourName

The author line of a message shows the author's username in brackets after their display name or server nickname, as `Some One (someone)`. **Show names as** can turn that round, as `someone (Some One)`, or show just the username. A name that already is the username is left alone. A name it changes is drawn in the theme's name colour, without the author's own display name colours or effect.

## CustomUserColors

Draws the names of people you pick in colours of your choice. **People** picks them by name, and **Colour Their Name** on anybody's menu picks them too; each then has a row to set their colour, and emptying it takes them off. With **Over role colours** off, names that have a role colour keep it.

## IrcColors

Every user's name gets a colour of its own, worked out from their user ID, so the same person always has the same colour. **Lightness** makes all of them lighter or darker. Names with a role colour keep it unless **Over role colours** is on.

## CustomTimestamps

The time on a message's author line is written in one of eight ways you pick from, or in **My own format**. In that, `YYYY` and `YY` are the year, `MMMM`, `MMM`, `MM` and `M` the month, `DD`, `D` and `Do` the day, `dddd` and `ddd` the weekday, `HH`, `H`, `hh` and `h` the hour, `mm` the minute, `ss` the second, `SSS` the millisecond, and `A` or `a` AM or PM. Text in `[brackets]` is kept as it is. An empty format leaves the time alone. The times beside the other messages of a group, shown when you hover them, are not changed.

## Timezones

After the time on a message's author line goes the time it was for its author, as `12:00 · 16:30`, with the weekday where their day is another. **People** picks who by name, and **Show Their Time** on anybody's menu picks them too; each then has a row to choose their time zone from, by country. Summer time is followed. The 12 or 24-hour clock is the one Discord uses.

## PinIcon

A 📌 goes after the name on the author line of a pinned message. Only the first message of a group has an author line, so a pinned message further down a group is not marked.

## SilenceUsers

Messages from those under **People** never show a notification, play a sound, or count toward unread and mention badges. They still show in chat. Pick people by name, or with **Never Ping Me** on their own menu.

## OnePingPerDM

A DM or group DM notifies you for its first message, then stays quiet until you read it or answer. Its unread badge still counts every message. Choose DMs, group DMs, or both.

## VoiceChannelLog

Logs who joins, leaves and moves between voice channels you can see while Discord is open. Its page lists the latest 100 changes, newest first, of every server or only of those you pick under **Only in**. A leave is logged only for someone the plugin saw in voice.

## Husk

Each message's menu gets **React With** and the husk emoji of the Vencord server, which reacts to the message with it as you. **Emoji** on its page takes another: a standard one, or a server's as `name:id`. Discord takes a server's emoji only from an account that may use it there, as with the picker.

## KeepCurrentChannel

Discord opens the channel or DM you last had open when it starts, instead of Friends. It opens it the way a `discord://` link would, once you are signed in. Starting Discord from a link keeps the link's channel. Switching accounts is not followed yet.

## StickerBlocker

**Block Sticker** on the menu of a message with a sticker blocks it. Every message with a blocked sticker is then drawn without it, with a small line naming it. The same item unblocks them: while any are blocked it reads **Block or Unblock Sticker**, as a menu cannot say which are. The plugin's page lists the blocked ones, each with **Unblock**. Equicord's cat picture and its button in place of the sticker are left out, and stickers still show in the sticker picker.

## CopyAttachmentLinks

**Copy Attachment Links** on the menu of a message with files copies their links, one per line. **Copy as Markdown Links** copies them as `[name](link)`.

## CopyFileContents

**Copy File Contents** on the menu of a message with files copies what its text files say, up to 1 MB in all: one as it is, several each under its name. It reads UTF-8, UTF-16 and Windows' old Western encoding. It shows on any message with files, and does nothing when none is text.

## DownloadAllAttachments

**Download All Attachments** on the menu of a message with files downloads them and asks where to save them. One file is saved as it is; several go in one ZIP archive. Up to 192 MB is saved at once: files that do not fit in the archive, or could not be downloaded, are listed with their links in `Not downloaded.txt` in it.

## ZipPreview

**Show ZIP Contents** on the menu of a message with files lists what each ZIP archive in it holds, with sizes, without saving it. Archives up to 64 MB. It shows on any message with files, and says so when none is a ZIP archive.

## GifPaste

Picking a GIF in the GIF picker puts its link in the message box, at the cursor, instead of sending it, so you can write around it and send it yourself. Phoenix puts it in itself, after a space when the text before it has none.

## StickerPaste

Picking a sticker, in the sticker picker or from the suggestions while you type, puts its link in the message box instead of sending it: `https://media.discordapp.net/stickers/<id>.png` (`.gif` for GIF stickers, `.json` for animated ones made with Lottie, which Discord does not show as a picture). The picker closes, and the link is typed in at the cursor a moment later.

## CopyEmojiMarkdown

Right-click a server emoji in a message: **Copy Emoji Markdown** copies `<:name:id>`, or `<a:name:id>` for an animated one. Standard emojis have no markdown of their own and get no item. Right-clicking an emoji in the emoji picker is not done yet.

## FavEmojiFirst

Typing `:name` in the message box lists your favourite emojis that match first; the others follow in Phoenix's order, and the list is as long as before. A favourite Phoenix would have cut from the list comes into it. A new favourite shows within about 30 seconds.

## SaveFavoriteGIFs

**Save All** on its settings page downloads every favourite GIF of yours and asks where to save them, in one ZIP archive, numbered latest first. The row counts them as they come, and **Stop** ends it with nothing saved. `favorites.txt` in the archive lists every favourite's link, so one it could not download (gone from its host, or on a host it may not reach) or that did not fit is still there. Up to 192 MB is saved at once.

## GuildPickerDumper

**Download Emojis and Stickers** on a server's menu downloads the server's own emojis and stickers and asks where to save them, in one ZIP archive with an `emojis` and a `stickers` folder, each file named after the emoji or sticker. Animated ones are saved as GIFs, or as WebP where Discord has no GIF of an emoji. Those that could not be downloaded are listed with their links in `Not downloaded.txt` in the archive.

## CustomRPC

Adds an activity of your own to your profile, such as Playing Something: a type, a name, two lines of text and the time since it started, or the time of day. **Buttons** are a label and a link each, up to two. **Pictures** takes a link to a picture on Discord, such as an attachment's, or with the ID of an application of your own the ID of one of its pictures. A **Streaming** activity needs the link of a Twitch channel or a YouTube video. Changes go to Discord within a few seconds, and switching the plugin off takes the activity away. Others see it only while **Activity Privacy → Share my activity** is on; otherwise Discord keeps it hidden.

## RpcEditor

Changes what the activities on your profile are shown as. The page has a row for each one that runs or ran lately, which folds open on its type, name, two lines, time and pictures; a field left empty keeps the activity's own, and says what that is. **Its own lines** off hides what the activity says of itself, such as the file open in an editor. The activity's switch shows it as it is without losing the edit, and **Reset** clears the edit. In a field, `:name:`, `:details:`, `:state:`, `:large_image:`, `:large_text:`, `:small_image:` and `:small_text:` put in the activity's own, and `null` takes that text away. Edits belong to the activity's application, or to its name where it has none. The custom status is never changed.

## RpcStats

Adds an activity, RPCStats by default, whose line counts the messages you have sent: **Today**, from local midnight, or **All time**, since the plugin started counting. Messages sent from any device count. **Reset** starts both counts again, and can be undone until the next message. The original's Last.fm album and its picture are left out: the first needs a Last.fm API key, the second an application of your own.

## GameActivityToggle

A game controller button beside the message box turns showing your game on and off; it is red while off. Off, every Playing activity is left out of what Phoenix sends, so others do not see it. The account's **Activity Privacy** setting is not changed. The page has the same switch, and one to hide the button. The original's right-click for Spotify is SpotifyActivityToggle.

## SpotifyActivityToggle

A Spotify button beside the message box turns showing what you listen to on Spotify on and off; it is red while off. Off, the Spotify activity is left out of what Phoenix sends. The Spotify connection's own setting is not changed, unlike the original, which changes it on Discord.

## Ingtoninator

Adds "ington" to a random word of each message you send: "I want cheese" goes as "I wantington cheese". "I" and words ending in a, e, o, u or y are never picked, and a word ending in part of "ington" is finished instead. Words in links, code, mentions and emojis are left alone. A button beside the message box turns it on and off. Edits are left as typed, and so is a message with no room for it.

## OpenInApp

Links to Spotify, Steam, Epic Games, TIDAL, Apple Music, VRChat and Telegram open in their app instead of the browser. The plugin's page has a switch for each app, all on at first; a link to an app that is switched off, or that this PC does not have, opens in the browser as before. Short links such as `spotify.link` and `s.team` open in the browser, since following them would need a request first.

## SongLink

A message with a song link from Spotify, Apple Music, YouTube Music, TIDAL or Deezer gets a line under it with the song's title and artist, and a line of links to the same song on other services, found on song.link. The plugin's page has a switch for the title line and one for each service. Up to three songs per message; a song that was not found is tried again after five minutes. song.link gives no address for Apple Music, YouTube, YouTube Music and SoundCloud, so those open a search there for the song. Equicord's `/musiclink` command is left out: a command answers at once, and song.link's API now needs a key.

## UnsuppressEmbeds

A message's menu gets **Suppress Embeds** when the message shows link embeds, which takes them off for everyone, and **Unsuppress Embeds** when they were taken off, which brings them back. A message without embeds gets neither. Both show on your own messages, and on others' in servers where your roles give Manage Messages. A channel can take that permission away; ProtonnCord does not read that, so Discord may refuse there.

## ShowRolesInChat

The author's highest role in the server goes after their name on the author line. **Hidden roles** is a list of role names that are never shown; the next highest role is shown instead. Roles whose name is only a line or a blank, and a bot's role named like the bot, are passed over. Bots' roles are shown only with **Bots** on. A role is shown once Phoenix has loaded the author as a member, which it does for the messages on screen soon after a channel opens. The tag is plain text: Equicord's role icon and colour are not drawn.

## MoreUserTags

The author line gets one tag, the first that fits: **Webhook** for messages a webhook sent (not an app's replies to its commands, nor messages from a followed channel), **Owner** for the server's owner, **Admin** for administrators, **Staff** for who manages the server, channels or roles, **Mod** for who manages messages, kicks or bans, **VC Mod** for who moves, mutes or deafens in voice, and **Chat Mod** for who times people out. Each tag's text can be changed; an empty one is no tag, and with none for the server's owner they get no other either. What counts is what the author's own roles allow in the server: not what everybody there may do, nor a channel's own overwrites. **Bots** can be left untagged, other than webhooks. Discord's own **APP** tag is left as it is.

The same tag goes after people's names in a server's member list, unless **Member list** is off. Webhooks have no rows there. A long name, or one with a server tag beside it, can leave no room for the tag.

## PlatformIndicators

A server's member list shows which devices each person is on after their name: 🖥️ desktop, 📱 mobile, 🌐 web and 🕹️ a console. **Show devices as** can write Desktop, Mobile, Web or Console instead. Bots are left out. The devices come from the presences Discord sends while the plugin is on, so a row shows them once one has come. Vencord colours each icon by the status on that device; these are not coloured, and the DM list and profiles do not show them.

## ShowTimeoutDuration

A timed-out member's row in a server's member list shows how long the timeout has left after their name, such as ⏳ 1h 29m, and counts down. Phoenix tells plugins of timeouts in the member list only, so their messages do not show it.

## RoleColorEverywhere

An author's name that Phoenix draws without a colour is drawn in the colour of their highest role that has one. Phoenix colours names itself wherever it has the author's roles, so this changes names only where it does not. It covers author lines only: mentions, member list headers, voice users, reactors, poll voters and message text, which Vencord's plugin also colours, are not coloured.

## NotificationVolume

Discord's notification sounds play at the **Volume** you set, half of their usual one at first: those of messages and of the in-game overlay. **Preview Sound** in Discord's Notifications settings plays at that volume too. Calls ringing and voice sounds are left as they are.

## IgnoreCalls

A call in a DM or group DM you list under **Calls from**, or in a DM with someone you list, does not ring: no ringing sound, incoming call window or notification. The others see it ringing as when you do not answer, and you can still join it from the conversation. Pick people and group DMs by name, or people with **Ignore Calls** on their own menu.

## NoPendingCount

The DM list shows no count beside **Friends** for incoming friend requests, or beside **Message Requests**, as you pick on its page. The Home button on the server list and the Pending tab on Friends still show them: where Discord counts them there is not found yet.

## NoReplyMention

Replies you send do not ping the person you reply to. Mentions you write in the text still ping. Discord already sends a reply to your own message without a ping, so the plugin leaves those as they are. Edits are left alone.

## ReplyPingControl

Shows a notification for a reply to one of your messages that was sent without a ping, so you still hear about it. **Replies from** is **Everyone** or **Only some people**, picked by name or with **Notify Me of Replies** on their own menu. Replies that ping you, and those in DMs, notify as before. In a server where Discord notifies you of all messages, both show. The original also takes the ping off everyone else's replies; that needs Phoenix's mention state, which plugins cannot change yet, so this part is not ported.

## RepeatMessages

A message's menu gets **Repeat**, which sends its text again in the same conversation, and **Repeat and Reply**, which sends it as a reply to it. Neither pings anyone. The original tells the two apart by whether Shift is held; Phoenix's menus cannot change while open, so each has an item. Only the text is repeated: the menu is not given a message's attachments or stickers.

## BypassPinPrompt

A message's menu gets **Pin or Unpin**, which pins the message, or unpins it if it is pinned, without Phoenix asking first. Phoenix's own **Pin Message** still asks.

## AtSomeone

Each `@someone` in a message you send becomes a mention of someone in the conversation, picked at random, and nobody twice before everybody once. In a DM or group DM that is one of its other people; in a server, one of the members Discord has sent Phoenix, such as those in the member list of a channel you opened and people who wrote or typed. Bots are not picked. If nobody is known yet, `@someone` is sent as it is. `@someone` is not offered among Phoenix's mention suggestions.

## ScheduledMessages

`/send-later` keeps a message and sends it in the same conversation later: `in` takes a length of time (`10m`, `1h30m`, `45s`) and `at` a time (`14:30`, `2:30pm`, `9am 24 Dec`), up to 30 days ahead. The settings page lists what is waiting, each with **Cancel**; click one to change **Message** or **Send at**. `/scheduled-messages` shows the list. Messages wait in `scheduled.json` in the plugin's data folder, so they are sent after a restart too, at most three to one conversation in the same minute. One whose time passed while Discord was closed is sent when it starts. If that was more than a day ago, or Discord does not take a message, it stays on the page as not sent, with **Send now**. So does one for a conversation Secure Messaging protects: it would leave unencrypted.

## FriendInvites

`/create-friend-invite` makes a friend invite link and shows it in a window with **Copy link**. `/view-friend-invites` lists your invites with when each expires and how often it was used. `/revoke-friend-invites` revokes all of them, or only the one whose code or link you give. FriendCodes does the same on its page.

## SpotifyShareCommands

`/track`, `/album` and `/artist` send the Spotify link of the song you are listening to, its album, or its first artist. What is playing comes from Spotify, through the account Discord has linked. With nothing playing, or no Spotify account linked, a window says so and nothing is sent.

## JumpTo

A message's menu gets **Jump to First Message**, which moves the chat to the start of the conversation, and **Jump to Last Message**, which moves it to the newest message.

## LastActive

A channel's menu gets **Jump to My Last Message**, and a message's menu **Jump to Their Last Message**: each finds the newest message by that person in the conversation with Discord's search and moves the chat to it. Discord's search finds a message some seconds after it is sent.

## FindReply

A message's menu gets **Jump to Reply**, which reads up to 200 messages after it and moves the chat to the first reply to it. If none of them replies, a window says so, with **Jump to Next Mention** when one of them mentions the message's author or replies to another message of theirs.

## FixImagesQuality

Images in messages load at full resolution instead of at the size chat draws them, so they stay sharp when opened or on a screen with scaling. Images larger than 2000 by 1200 pixels' worth are loaded scaled down to that. **Original files** loads attachments as the files themselves; animated GIFs then always play. The drawn size does not change.

## YoutubeAdblock

YouTube embeds play without ads: the host adds a script of its own to the player, which takes the ads out of the video's data before YouTube's player reads it and skips one that plays anyway. A video already playing when the plugin is switched on keeps its ads.

## CopyProfileColors

**Copy Profile Colors** on a user's menu copies the two theme colours of their profile, primary first, as `#c02020,#2040c0`. A server profile's own colours are copied when the user has none. The colours come from the profile Phoenix last received, so open their profile first; a window says so where that is missing, or where the profile has no colours.

## CopyUserMediaUrls

**Copy Avatar URL** and **Copy Banner URL** on a user's menu copy the links to their avatar and profile banner at full size (4096 pixels), animated where the image is. The avatar is known for anyone Phoenix has been told about, such as friends, people in your conversations and authors of messages it showed; someone without an avatar gets Discord's default one. The banner comes from their profile, so open it first; otherwise, or when they have no banner, a window says so. Server avatars and banners are not offered: the user menu does not say which server it was opened in.

## IgnoreActivities

Games and other activities you choose are left out of the presence Phoenix sends, so others do not see them. The page has a switch for each activity that runs or ran lately, and **Another** hides one by name before it ever runs. Hiding one hides whatever its application shows, under any name. **Hide every** hides all activities of a type: Playing, Streaming, Listening, Watching or Competing. The custom status is never hidden, and the account's **Activity Privacy** setting is not changed.

## FriendCodes

The plugin's page lists your friend codes, Discord's friend invites, with when each expires and how often it was used. **Make** makes a new one, **Copy** copies a code's link, **Revoke this code**, folded under each, revokes one, and **Revoke all** all of them. The list is read once Discord has signed in, whenever a button is pressed, and every quarter of an hour. The original puts this on the Add Friend page; Phoenix's is not mapped yet, so it is on the plugin's page.

## ViewIcons

**View Avatar** and **View Banner** on a user's menu, and **View Icon** and **View Banner** on a server's, show the image large in a window, with **Open in Browser** and **Copy Link** for the full-size image, animated where it is. The window shows a still copy at 1024 pixels, fetched from Discord's CDN. A user's banner comes from their profile, so open it first. The original also makes avatars and banners in profiles clickable; Phoenix's profile is not mapped for clicks yet, so the menus are the way in.

## GithubRepos

A profile with a GitHub account connected shows the account's most starred repositories under its bio, up to five, with their stars, and how many public repositories it has. **Descriptions** adds what each says it is. They are asked for from GitHub's API by the GitHub account's ID; nothing of your account is sent. Phoenix waits for the profile while plugins look at it, so the plugin waits for GitHub at most a second: when GitHub is slower, the list shows the next time the profile is opened. Answers are asked for again after an hour, and the old one shows until the new one is there.

## CustomSounds

Plays sound files of your own in place of Discord's. Pick a sound under **Replace a sound** and choose a sound file for it (MP3, WAV, Ogg, FLAC or M4A, up to 8 MB). The page lists each sound that plays a file, with **Reset** to have Phoenix's again; picking the sound once more takes another file. A copy of each file is kept in the plugin's data folder, so it still plays after a restart or after the original is moved. A chosen sound also replaces Phoenix's holiday and pack versions of it, such as `halloween_mute` or `asmr_message1`. Turned off, Phoenix's own sounds play again.

The sounds: New Message (`message1`), New Message in the channel you are reading (`message3`), Incoming Ring (`call_ringing`), and for voice and video Deafen, Undeafen, Mute, Unmute, Camera On, Camera Off, Voice Disconnected, PTT Activate, PTT Deactivate, User Join, User Leave, User Moved, Outgoing Ring, Stream Started, Stream Stopped, Viewer Join, Viewer Leave, Activity Start, Activity End, Activity User Join, Activity User Leave and Invited to Speak.

## NoMaskedUrlPaste

Pasting a link over selected text in the message box pastes the link in place of the selection, as it is. Without it, Phoenix makes the selection a masked link, `[text](link)`.

## SplitLargeMessages

A message longer than Discord allows is sent in parts, each at most 2000 characters (4000 with **I have Nitro** on), a second apart unless **Pause between parts** says otherwise. A part ends after a line end if that is past its middle, else after a space, and mid-word only when there is neither. A code block that goes on in the next part is closed and opened again. The first part replaces the message as you sent it, with its reply; the rest follow as new messages. A message with files is left to Discord. If one cannot be sent, for example in slow mode, a window says how many were and offers to copy the rest. Edits are not split. The original's slow-mode options are left out: plugins are not told a channel's slow mode.

## MessageCompression

A message longer than Discord allows is sent compressed, so it fits, and messages sent that way are shown expanded. Text that repeats itself compresses well; text that does not may still be too long, and then Discord refuses it as before. The compressed text is the 🗜 mark and a run of CJK ideographs, which is what people without the plugin see. With **I have Nitro** on, only messages over 4000 characters are compressed.

## InvisibleChat

The button beside the message box asks for a hidden message and the message everyone sees (two words or more), and puts the second into the message box with the first hidden inside it, encrypted with your **Password**. Send it as usual. Messages with something hidden in them are shown with it opened underneath when that password or one under **Also open with** opens it, and with a lock line when none does; from then on **Open Hidden Message** in a message's menu tries another password. It is the same scheme as Vencord's InvisibleChat (StegCloak, zero-width characters, AES-256-CTR with a key from the password), so each reads the other's messages; its default password is the same too.

## CopyRoleMention

**Copy Role Mention** on a role's menu copies `<@&…>`, which mentions the role when pasted into a message. Right-click a role in someone's profile for the menu.

## BetterRoleContext

**Copy Role Color** on a role's menu copies the role's colour as `#rrggbb`. A role without a colour copies nothing. Phoenix's own menu already has Copy Role ID with Developer Mode on. Viewing the role's icon is not done yet.

## InRole

**View Members in Role** on a role's menu opens a window that lists the members who have the role, by name, or by ID where ProtonnCord has not seen the name. Phoenix only knows the members it has loaded: the member list of the channels you open, and people who wrote or typed. So a large server's list is not complete. You are not listed yourself. Equicord's `/inrole` command is not done yet.

## Moyai

Plays the 🗿 boom for each 🗿 in a message sent to the conversation you have open, and for each custom emoji named like moyai or moai, at most ten booms 300 ms apart. Your own messages count; those of bots and people you blocked do not. With **While Discord is in the background** off, it booms only while Phoenix is the window in front. The boom is Equicord's, downloaded once from its Equibored repository on GitHub. The original also booms for 🗿 reactions and voice channel effects; plugins are not told of either yet.

## Animalese

Reads each short message sent to the conversation you have open out loud in an Animal Crossing voice: a sound a letter, "sh" and "th" as one, a letter repeated once, a pause for commas and question marks, and a rise at the end of a question. Set the **Voice**, its **Speed**, **Pitch** and **Volume**: each change is read out, to hear it. Messages with links, those longer than **Longest message** and those of bots and people you blocked are left out, and your own too if you switch **Your own messages** off. The letter sounds are Equicord's, downloaded once from its Equibored repository on GitHub.

## KeyboardSounds

Plays a sound for each key you press in Phoenix's window: Opera GX's clicks, or osu!'s, which also has its own for Enter, Caps Lock and the arrows. Each key plays once however long it is held; Shift, Ctrl, Alt and the media keys play nothing. The plugin hands the sounds to ProtonnCord, which plays them as keys are pressed: the plugin is never told which keys you press. The sounds are Equicord's, downloaded once from its Equibored repository on GitHub.

## ServerInfo

A server's menu gets **View Server Info**, a window with its name, ID, when it was made, its owner, members, roles, boosts, verification level, invite link and description. **Copy** copies the text. The member and online counts come from the server's member list, so they show once you have seen it; before that the window counts the members Discord has sent so far, as "at least". The owner is named when Discord has sent their name, otherwise shown by ID.

## CleanChannelName

A server's channel list shows channel names without emoji and decoration: `🆕-product-updates` as `product-updates`, `📢 | Announcements` as `Announcements`, small capitals and full-width letters as plain ones. Voice channels and categories keep spaces between words; other channels get dashes. A name made only of emoji is left. **Keep Original Name** on a channel's menu leaves that channel as it is, and **Keep original names** on the plugin's page lists those channels. The channels keep their names everywhere else, in the window title and in channel settings among them, and nothing is changed on Discord.

## PermissionsViewer

A server's menu gets **View Server Permissions**, which lists every role, highest first, with what it allows. Someone's menu gets **View Permissions**, which says what they may do in the server whose channel is open: their roles, and for each permission the roles that give it, or that they own the server or are an administrator, who may do everything. What a channel overrides is not counted. Their roles show once Discord has sent the member, as it does for the member list and the people writing in chat.

## ImplicitRelationships

Its page lists the people you have a DM with who are not your friends, by name and username, so they are easy to find again. People with a friend request, blocked people and bots are left out. The list follows your friends and DMs while Discord runs. The original shows Discord's suggested friends on the Friends page; Phoenix's Friends page has no place for plugins yet.

## MutualGroupDMs

A profile you open shows, under the bio, the group DMs you share with that person, up to five by name and how many more.

## UserMessagesPronouns

An author's pronouns go after their name on the author line, as their profile gives them, a server profile's own first. They come from the profile once Phoenix has loaded it, which it does when you open the profile, so an author whose profile you have not opened this session shows none.

## ShowBadgesInChat

An author's profile badges go after their name on the author line as short names, at most three: Staff, Partner, HypeSquad Events, Bravery, Brilliance, Balance, Bug Hunter, Early Supporter, Active Developer, Nitro, Booster and the rest. **Nitro**, **Server boosting** and **Other badges** pick which are shown. As with UserMessagesPronouns, they come from the profile once you have opened it. Equicord draws the badges' icons; here they are text.

## FriendshipRanks

A friend's profile shows the rank of the friendship under the bio, and how long you have been friends: Sprout, Blooming after a month, Burning after three, Fighter after six, Star after a year, Royal after two and Besties after five. Equicord shows the rank as a badge.

## Experiments

User Settings lists Discord's staff-only pages under **Staff Only**: **Experiments**, which lists the client's experiments and lets you override them on this client, **Build Overrides** and **Developer Options**. The account is not made staff: Discord sees nothing different, and the pages show what they hold for anyone. Turning the plugin off hides them again.

## BetterSessions

Every ten minutes while Discord is open, the plugin reads the devices signed in to your account, and a device it has not seen before shows a notification: **New sign-in to your account**, with its system, app and rough place as Discord gives them. More than three at once share the third notification's count. The first check of an account only learns the devices signed in then. It only reads the list: it never signs a device out. Vencord's plugin also names devices and lets you rename them on Discord's Devices page; that part is not ported.

## SecretRingTone

Incoming calls always ring with one of Discord's secret ringtones: Beat, which Phoenix otherwise plays only now and then, or the Snow Halation theme. Phoenix's holiday ringtones are left as they are. The preview of Incoming Ring in **Settings → Notifications** plays it too.

## AnonymiseFileNames

The files you send get names that say nothing, and keep their extension (`.tar.gz` and the like whole). **File names** picks seven random letters and digits, the time each is sent, in milliseconds, or one name for all of them, such as `image`. Discord never sees the old name: while the plugin is on, files upload when you send the message rather than when you attach them. Not in conversations Secure Messaging protects, and not for files over 32 MB.

## FixFileExtensions

A file you send with a rare extension for a common format gets the common one, so Discord plays or shows it: `.jfif`, `.jpe`, `.bmp` and `.tif` become `.jpg`, `.oga`, `.aac` and `.wma` become `.ogg`, `.m4v`, `.mkv` and `.avi` become `.mp4`, `.m4b` and `.m4r` become `.m4a`, `.qt` becomes `.mov`, `.ico` becomes `.png`, and most of the rest of Equicord's list. Only the name changes. As with AnonymiseFileNames, files upload when you send the message.

## AutoZipper

A file you send whose type is on your list (`.psd`, `.blend`, `.exe`, `.dmg`, `.app`, `.apk` and `.iso` to start with) goes inside a ZIP archive of the same name: `design.psd` is sent as `design.zip`, holding `design.psd`. The archive stores the file as it is, without compressing it. Files over 32 MB are sent as they are.

## AlwaysExpandRoles

A profile lists all of a member's roles at once. Phoenix shows the roles that fit in two rows and a **View N more** pill for the rest; with the plugin there is no pill. Equicord's option to hide the arrow is not needed, as Phoenix draws none.

## ShowSongName

In a server's member list, the line under the name of someone listening to Spotify names the song: **Listening to** and the song's title. A custom status is shown before any activity, as Phoenix does, so then the line is left as it is.

## BetterActivities

In a server's member list, each row gets a symbol after the name for each kind of thing the person is doing: 🎮 playing, 🎧 listening, 📺 watching, 🏆 competing and 📡 streaming. When they are doing more than one, the line under the name lists them all, such as **Playing Chess · Watching Jazz**, where Phoenix shows only the first. Spotify and Twitch come first, **Icons** and **List every activity** switch either off, and **Leave out games** leaves out what people are playing. Phoenix's member list takes no pictures from plugins, so the symbols stand for Equicord's icons of each game or app, and their size cannot be set. Phoenix's profile popout is not changed: Equicord also lists all activities there.

## ShowAllMessageButtons

A message's hover bar shows the buttons it shows while Shift is held, without Shift: Copy Message ID (with developer mode), Copy Link, Mark Unread, Bookmark, Pin, Reply and the others the message allows, next to React, Edit, Forward and Delete. The quick reactions are left out, as with Shift. Delete still asks before deleting, unless you hold Shift as you click it. Turned off, the bar is Phoenix's own again from the next message you hover.

## MoreQuickReactions

A message's hover bar offers more quick reactions than Phoenix's three: up to **Quick reactions** of them (5 unless you change it, at most 20), from your frequently used reactions. With fewer than three of those, Discord's defaults fill in as before. The bar grows to the left. Holding Shift, or ShowAllMessageButtons, still hides them. Phoenix 0.1.0.2498 makes the list as a conversation opens, so there a change shows in the next conversation you open.

## MessageColors

A colour code in a message, such as `#ff8800`, `#f80`, `rgb(255 136 0)` or `hsl(32 100% 50%)`, gets a small square of that colour before it, or with **Show the colour as** on **Coloured text** is itself drawn in it. Codes in code blocks are left alone, as are `#` channel names and links. At most 32 codes in a message are shown.

## UrlHighlighter

Links matching your patterns get a background colour. The settings page has a table of them: `github.com` matches every link it is part of, and with a `*`, which stands for any run of characters, a pattern is the whole link, such as `*.org/wiki/*`, with or without `https://`. **Colour** and **Strength** set what is drawn behind them.

## Checking the runtime

**ProtonnCord → Diagnostics** shows which Discord build is running and which features are unavailable. **Show details** includes the startup time, cache result and plugin API version. **Run checks** tests plugin storage, Windows encryption and the plugin sandbox. **Open logs** opens the folder containing `compatibility.txt`, a short list of startup results, and `latest.log`, the detailed log.

It replaces the Diagnostics plugin of earlier builds, which `cargo xtask install` removes from the plugins folder.
