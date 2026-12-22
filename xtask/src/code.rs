//! TabComplete's check (`plugin-check tab-complete`): in the test DM's
//! message box, a Luau block typed with Tab, Shift+Tab and Enter comes out
//! indented as an editor does it, a suggestion is picked from the list
//! with Tab, and a call's arguments are filled in one by one, Tab going
//! from each to the next. The text is read back through UI Automation
//! (see uia.rs).
//! Nothing is sent: Enter is only pressed inside the block, and the box is
//! emptied at the end.
//!
//! `plugin-check tab-complete:servers` finds lua-language-server in Mason's
//! registry from the plugin's page, installs it once the host's question is
//! allowed, has it complete `io.write` in a lua block (Luau, which the
//! plugin's own lists are for, has no `io`), and removes it.
//!
//! `plugin-check tab-complete:installs` does so with a server of each kind
//! that is installed in another way ([`INSTALLED`]).

use crate::{
    e2e::{Ui, loose},
    files::Result,
    phoenix::Phoenix,
    screen, uia,
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: usize = 0x11;
const VK_BACK: usize = 0x08;
const VK_END: usize = 0x23;

/// Waits for the box to hold `wanted`, with the caret at its `|`, or what
/// is between its `«` and `»` selected.
fn expect(message_box: &uia::MessageBox, wanted: &str, step: &str) -> Result {
    let units = |text: &str, mark: char| text.find(mark).map(|at| text[..at].replace(['«', '»', '|'], "").encode_utf16().count());
    let caret = units(wanted, '|').map(|caret| (caret, caret)).or_else(|| units(wanted, '«').zip(units(wanted, '»')));
    let wanted = wanted.replace(['|', '«', '»'], "");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let contents = message_box.contents()?;
        let caret_right = caret.is_none_or(|(start, end)| contents.start == start && contents.end == end);
        if contents.text.replace('\r', "") == wanted && caret_right {
            println!("[{step}] {:?}", contents.text);
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("{step}: the message box holds {contents:?}, not {wanted:?} with the caret at {caret:?}"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Waits for the log to show `line` after `after` bytes of it.
fn logged(phoenix: &Phoenix, after: usize, line: &str) -> Result {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if phoenix.log().get(after..).is_some_and(|log| log.contains(line)) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(format!("the log never showed {line:?}"))
}

/// Clicks the message box where UI Automation says it is, and empties it.
fn empty_the_box(window: HWND, message_box: &uia::MessageBox) -> Result {
    let (left, top, right, bottom) = message_box.rect().ok_or("the message box has no place")?;
    let mut frame = windows::Win32::Foundation::RECT::default();
    // SAFETY: a query of a live window.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut frame).map_err(|error| error.to_string())? };
    screen::click(window, (left + right) / 2 - frame.left, (top + bottom) / 2 - frame.top);
    thread::sleep(Duration::from_secs(1));
    screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E)?;
    screen::press_key(window, VK_BACK, 0x0E);
    expect(message_box, "|", "emptied")
}

pub fn tab_complete(phoenix: &Phoenix, captures: &Path) -> Result {
    let (window, _) = crate::live::open_conversation(phoenix, captures, "tab-complete")?;
    let message_box = uia::MessageBox::find(window)?;
    empty_the_box(window, &message_box)?;
    let result = type_a_block(phoenix, window, &message_box, captures);
    // Whatever happened, nothing is left to send, nor kept as a draft:
    // Phoenix saves the draft a moment after the box changes.
    let _ = screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E);
    screen::press_key(window, VK_BACK, 0x0E);
    let emptied = expect(&message_box, "|", "emptied again");
    thread::sleep(Duration::from_secs(3));
    result?;
    emptied
}

fn type_a_block(phoenix: &Phoenix, window: HWND, message_box: &uia::MessageBox, captures: &Path) -> Result {
    screen::type_text(window, "```lua");
    screen::press_with_key_state(window, &[VK_SHIFT], VK_RETURN, 0x1C)?;
    screen::type_text(window, "if x then");
    expect(message_box, "```lua\nif x then|", "typed")?;
    // Enter opens a level and closes the block with its end.
    screen::press_key(window, VK_RETURN, 0x1C);
    expect(message_box, "```lua\nif x then\n    |\nend", "enter")?;
    // A suggestion, picked with Tab.
    let before = phoenix.log().len();
    screen::type_text(window, "pri");
    logged(phoenix, before, "showed the surface \"suggestions\"")?;
    thread::sleep(Duration::from_millis(400));
    screen::capture(window)?.save(&captures.join("tab-complete-suggestions.bmp"));
    // `print` takes any number of values: the caret goes between its
    // brackets.
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, "```lua\nif x then\n    print(|)\nend", "suggestion")?;
    screen::type_text(window, "x");
    screen::press_key(window, VK_END, 0x4F);
    expect(message_box, "```lua\nif x then\n    print(x)|\nend", "call")?;
    // Enter keeps the depth; Tab goes a level in, Shift+Tab back.
    screen::press_key(window, VK_RETURN, 0x1C);
    expect(message_box, "```lua\nif x then\n    print(x)\n    |\nend", "enter again")?;
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, "```lua\nif x then\n    print(x)\n        |\nend", "tab")?;
    screen::press_with_key_state(window, &[VK_SHIFT], VK_TAB, 0x0F)?;
    expect(message_box, "```lua\nif x then\n    print(x)\n    |\nend", "shift+tab")?;
    // A call with its arguments to fill in: each is selected in turn, to
    // type over, and Tab goes on to the next, then past the brackets.
    let before = phoenix.log().len();
    screen::type_text(window, "math.cla");
    logged(phoenix, before, "showed the surface \"suggestions\"")?;
    thread::sleep(Duration::from_millis(400));
    screen::capture(window)?.save(&captures.join("tab-complete-signature.bmp"));
    screen::press_key(window, VK_TAB, 0x0F);
    let call = "```lua\nif x then\n    print(x)\n    math.clamp";
    expect(message_box, &format!("{call}(«x», min, max)\nend"), "arguments")?;
    screen::type_text(window, "1");
    expect(message_box, &format!("{call}(1|, min, max)\nend"), "first argument")?;
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, &format!("{call}(1, «min», max)\nend"), "second argument")?;
    screen::type_text(window, "2");
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, &format!("{call}(1, 2, «max»)\nend"), "third argument")?;
    screen::press_with_key_state(window, &[VK_SHIFT], VK_TAB, 0x0F)?;
    expect(message_box, &format!("{call}(1, «2», max)\nend"), "back an argument")?;
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, &format!("{call}(1, 2, «max»)\nend"), "on again")?;
    screen::type_text(window, "3");
    screen::press_key(window, VK_TAB, 0x0F);
    expect(message_box, &format!("{call}(1, 2, 3)|\nend"), "arguments filled in")?;
    // A table's brace opens a level too, with no end.
    screen::press_key(window, VK_RETURN, 0x1C);
    expect(message_box, "```lua\nif x then\n    print(x)\n    math.clamp(1, 2, 3)\n    |\nend", "next line")?;
    screen::type_text(window, "local t = {");
    screen::press_key(window, VK_RETURN, 0x1C);
    expect(message_box, "```lua\nif x then\n    print(x)\n    math.clamp(1, 2, 3)\n    local t = {\n        |\nend", "brace")?;
    screen::capture(window)?.save(&captures.join("tab-complete-block.bmp"));
    Ok(())
}

/// Waits for the host's question over Phoenix's window, checks that it
/// names `asked`, and answers it with the button `answer`. Phoenix can take
/// input while it closes, as it can for a person, and so has the keyboard
/// again after it.
fn answer_question(window: HWND, captures: &Path, asked: &str, answer: &str, name: &str) -> Result {
    let deadline = Instant::now() + Duration::from_secs(15);
    let (capture, lines) = loop {
        let capture = screen::capture(window)?;
        // In the window's middle, enlarged: its few words are lost among
        // the rest in a reading of it all now and then.
        let (x, y) = (capture.width / 2, capture.height / 2);
        let lines = screen::read_text_in(&capture, (x - 244, y - 220, x + 244, y + 240), 2)?;
        if lines.iter().any(|line| line.text.starts_with("Let TabComplete")) && lines.iter().any(|line| line.text == "Allow") {
            break (capture, lines);
        }
        if Instant::now() > deadline {
            capture.save(&captures.join(format!("{name}.bmp")));
            return Err(format!("the host asked nothing; see {name}.bmp"));
        }
        thread::sleep(Duration::from_millis(250));
    };
    capture.save(&captures.join(format!("{name}.bmp")));
    if !lines.iter().any(|line| line.text.contains(asked)) {
        return Err(format!("the host's question does not name {asked}; see {name}.bmp"));
    }
    // It takes no answer in its first moment.
    thread::sleep(Duration::from_millis(700));
    let button = lines.iter().filter(|line| loose(&line.text) == loose(answer)).max_by_key(|line| line.y);
    let (x, y) = button.ok_or_else(|| format!("the host's question has no {answer} button; see {name}.bmp"))?.center();
    screen::enable(window, true);
    let answered = screen::click_surface(window, x, y);
    let deadline = Instant::now() + Duration::from_secs(5);
    while answered && !screen::overlays(window).is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(200));
    screen::enable(window, false);
    if !answered {
        return Err(format!("the host's question is not a surface of its own; see {name}.bmp"));
    }
    if !screen::overlays(window).is_empty() {
        return Err(format!("the host's question stayed after {answer}"));
    }
    Ok(())
}

pub fn tab_complete_servers(phoenix: &Phoenix, captures: &Path) -> Result {
    const SERVER: &str = "lua-language-server";
    const OWN: &str = "Use a server you already have";
    // The page first, which needs no conversation. Phoenix replaces its
    // startup window with the main one, and is let settle.
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    crate::e2e::plugin_page(phoenix, window, captures, "TabComplete", |text| text == "Code blocks", "servers-page")?;
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    // A program that is not there, by its command: asked about, looked
    // for, and what was allowed for it given back.
    let (x, y) = ui.scroll_to(OWN, true, "servers-offered")?.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_millis(800));
    let before = phoenix.log().len();
    ui.scroll_to("Add it", true, "servers-own")?;
    ui.type_beside("Command", "no-such-server --stdio", "servers-own-command")?;
    thread::sleep(Duration::from_secs(1));
    ui.press("Add", "servers-own-add")?;
    // It is told what is missing before anybody is asked anything.
    ui.wait_for(|text| text.starts_with("Type the block names"), "that it has no blocks", "servers-own-wordless")?;
    // The command's row has the first of the two fields for block names
    // above it: the one below is the server's.
    ui.press("Try again", "servers-own-again")?;
    let field = ui.wait_for(|text| text == "go golang", "the field for its blocks", "servers-own-blocks")?.center();
    screen::click(window, field.0, field.1);
    thread::sleep(Duration::from_millis(400));
    screen::type_text(window, "nosuch");
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    ui.press("Try again", "servers-own-asks")?;
    answer_question(window, captures, "no-such-server", "Allow", "servers-own-question")?;
    ui.wait_for(|text| text.contains("was not found on this PC"), "that it was not found", "servers-own-missing")?;
    logged(phoenix, before, "[protonncord.tab-complete] gave back: run:no-such-server")?;
    let (x, y) = ui.scroll_to(OWN, false, "servers-own-close")?.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_millis(800));
    // Found by a language, then by its name.
    let (x, y) = ui.scroll_to("Add a language server", false, "servers-search")?.center();
    screen::scroll(window, x, y, -1);
    thread::sleep(Duration::from_millis(700));
    ui.search("Search by name or language", "python", "servers-search-python")?;
    // The first for a language is one named for it.
    ui.wait_for(|text| loose(text) == loose("python-lsp-server"), "what a search found", "servers-python")?;
    ui.search("python", "lua-lang", "servers-search-lua")?;
    ui.wait_for(|text| text == SERVER, SERVER, "servers-found")?;
    let before = phoenix.log().len();
    // No, and it is as it was; then yes.
    crate::catalogue::press_in_row(window, captures, SERVER, "Install", "servers-install-refused")?;
    answer_question(window, captures, SERVER, "Don't allow", "servers-question")?;
    logged(phoenix, before, &format!("[protonncord.tab-complete] not allowed: run:{SERVER}"))?;
    thread::sleep(Duration::from_secs(1));
    crate::catalogue::press_in_row(window, captures, SERVER, "Install", "servers-install")?;
    answer_question(window, captures, SERVER, "Allow", "servers-question-again")?;
    thread::sleep(Duration::from_millis(300));
    ui.read("servers-installing")?;
    logged_within(phoenix, before, &format!("[protonncord.tab-complete] installed {SERVER}"), Duration::from_secs(180))?;
    ui.wait_for(|text| text.contains("Installed"), "that it is installed", "servers-installed")?;
    let (x, y) = ui.scroll_to("Language servers", false, "servers-list")?.center();
    screen::scroll(window, x, y, -1);
    thread::sleep(Duration::from_millis(700));
    ui.press(SERVER, "servers-row")?;
    thread::sleep(Duration::from_millis(800));
    ui.read("servers-row-open")?;
    screen::press_escape(window);
    let (window, _) = crate::live::open_conversation(phoenix, captures, "servers")?;
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    let message_box = uia::MessageBox::find(window)?;
    empty_the_box(window, &message_box)?;
    let result = server_completes(phoenix, window, &message_box, captures, SERVER);
    // Whatever happened, nothing is left in the box, nor kept as a draft:
    // Phoenix saves the draft a moment after the box changes.
    let _ = screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E);
    screen::press_key(window, VK_BACK, 0x0E);
    let emptied = expect(&message_box, "|", "emptied again");
    thread::sleep(Duration::from_secs(3));
    result?;
    emptied?;
    // Removed, it is deleted and what it was allowed is given back.
    let before = phoenix.log().len();
    crate::e2e::plugin_page(phoenix, window, captures, "TabComplete", |text| text == "Code blocks", "servers-page-again")?;
    ui.scroll_to("Remove", true, "servers-running")?;
    crate::catalogue::press_in_row(window, captures, "Remove", "Remove", "servers-remove")?;
    logged(phoenix, before, &format!("[protonncord.tab-complete] gave back: run:{SERVER}"))?;
    logged(phoenix, before, &format!("[protonncord.tab-complete] removed {SERVER}"))?;
    // It can be found again, but none is listed as there.
    ui.gone("Language servers", "the server is still listed", "servers-removed")?;
    screen::press_escape(window);
    Ok(())
}

/// Servers of the registry that are each installed another way, and a block
/// each starts in: its name and what is typed in it.
const INSTALLED: [(&str, &str, &str); 6] = [
    // A program on its own, and as large as they come.
    ("helm-ls", "helm", "a"),
    // A program in a Python environment.
    ("basedpyright", "py", "import o"),
    // Started by a batch file, with Java.
    ("kotlin-language-server", "kotlin", "va"),
    // An extension from Open VSX, whose script Node.js runs.
    ("motoko-lsp", "motoko", "a"),
    // TabComplete's own, with Roblox's types.
    ("luau-lsp", "luau", "ga"),
    // From npm.
    ("yaml-language-server", "yaml", "a"),
];

pub fn tab_complete_installs(phoenix: &Phoenix, captures: &Path) -> Result {
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    crate::e2e::plugin_page(phoenix, window, captures, "TabComplete", |text| text == "Code blocks", "installs-page")?;
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    for (name, _, _) in INSTALLED {
        let (x, y) = ui.scroll_to("Add a language server", true, "installs-search")?.center();
        screen::scroll(window, x, y, -1);
        thread::sleep(Duration::from_millis(700));
        // The search bar is under the heading's second line: what it holds
        // is said by rows around it as well, and is read badly underlined.
        let heading = ui.scroll_to("They suggest what fits your code, from its types", true, "installs-search")?;
        screen::click(window, heading.x + 200, heading.center().1 + 50);
        thread::sleep(Duration::from_millis(400));
        screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E)?;
        screen::type_text(window, name);
        thread::sleep(Duration::from_secs(4));
        let before = phoenix.log().len();
        let started = Instant::now();
        ui.press("Install", &format!("installs-{name}"))?;
        // What the manifest asks for already is not asked for again.
        if name != "luau-lsp" {
            answer_question(window, captures, "", "Allow", &format!("installs-{name}-question"))?;
        }
        logged_within(phoenix, before, &format!("[protonncord.tab-complete] installed {name}"), Duration::from_secs(400))?;
        println!("[installed] {name} in {:.1} s", started.elapsed().as_secs_f32());
        thread::sleep(Duration::from_millis(700));
        ui.read(&format!("installs-{name}-done"))?;
    }
    ui.scroll_to("Language servers", false, "installs-list")?;
    screen::press_escape(window);
    let (window, _) = crate::live::open_conversation(phoenix, captures, "installs")?;
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    let message_box = uia::MessageBox::find(window)?;
    empty_the_box(window, &message_box)?;
    let mut failed = Vec::new();
    for (name, word, code) in INSTALLED {
        let before = phoenix.log().len();
        screen::type_text(window, &format!("```{word}"));
        screen::press_with_key_state(window, &[VK_SHIFT], VK_RETURN, 0x1C)?;
        screen::type_text(window, code);
        let ready = logged_within(phoenix, before, &format!("[protonncord.tab-complete] {name} is ready"), Duration::from_secs(60));
        println!("[{}] {name}", if ready.is_ok() { "ready" } else { "not ready" });
        thread::sleep(Duration::from_secs(1));
        screen::capture(window)?.save(&captures.join(format!("installs-{name}-block.bmp")));
        failed.extend(ready.is_err().then_some(name));
        screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E)?;
        screen::press_key(window, VK_BACK, 0x0E);
        expect(&message_box, "|", "emptied for the next")?;
    }
    thread::sleep(Duration::from_secs(3));
    // The list with some of them running, and the last installed, whose
    // files Node.js has in use, removed.
    crate::e2e::plugin_page(phoenix, window, captures, "TabComplete", |text| text == "Code blocks", "installs-page-again")?;
    ui.scroll_to("Language servers", true, "installs-running")?;
    let (name, _, _) = INSTALLED[INSTALLED.len() - 1];
    let before = phoenix.log().len();
    ui.press(name, "installs-row")?;
    thread::sleep(Duration::from_millis(800));
    crate::catalogue::press_in_row(window, captures, "Remove", "Remove", "installs-remove")?;
    // One that says it is older than it is, while it runs, is updated.
    let version = phoenix.home.join("data").join("protonncord.tab-complete").join("programs").join("luau-lsp").join("version.txt");
    let newest = std::fs::read_to_string(&version).map_err(|error| format!("{}: {error}", version.display()))?;
    std::fs::write(&version, "1.0.0").map_err(|error| error.to_string())?;
    logged_within(phoenix, before, &format!("[protonncord.tab-complete] removed {name}"), Duration::from_secs(30))?;
    ui.read("installs-removed")?;
    ui.press("luau-lsp", "installs-old")?;
    let offered = ui.wait_for(|text| loose(text).replace('i', "1").starts_with("to1"), "what it can be updated to", "installs-old-open")?;
    let (_, lines) = ui.read("installs-old-open")?;
    let button = lines.iter().filter(|line| line.text == "Update" && (line.y - offered.y).abs() < 40).max_by_key(|line| line.x);
    let (x, y) = button.ok_or("the older luau-lsp has no Update button; see installs-old-open.bmp")?.center();
    let before = phoenix.log().len();
    screen::click(window, x, y);
    logged_within(phoenix, before, "[protonncord.tab-complete] installed luau-lsp", Duration::from_secs(60))?;
    if std::fs::read_to_string(&version).ok().as_deref() != Some(newest.as_str()) {
        return Err("luau-lsp was updated, but not to the newest".into());
    }
    println!("[updated] luau-lsp, while it ran");
    thread::sleep(Duration::from_secs(1));
    ui.read("installs-updated")?;
    if failed.is_empty() { Ok(()) } else { Err(format!("installed, but never ready: {failed:?}")) }
}

/// Waits for the log to show `line` after `after` bytes of it, for up to `wait`.
fn logged_within(phoenix: &Phoenix, after: usize, line: &str, wait: Duration) -> Result {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if phoenix.log().get(after..).is_some_and(|log| log.contains(line)) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Err(format!("the log never showed {line:?}"))
}

/// In a lua block, the server starts and completes `io.wr` to `io.write`:
/// Luau, which the plugin's own lists are for, has no `io`. A server
/// answers nothing while it loads its workspace, a moment after it starts,
/// so the block is typed again until its answer is the one picked.
fn server_completes(
    phoenix: &Phoenix,
    window: HWND,
    message_box: &uia::MessageBox,
    captures: &Path,
    server: &str,
) -> Result {
    let before = phoenix.log().len();
    screen::type_text(window, "```lua");
    screen::press_with_key_state(window, &[VK_SHIFT], VK_RETURN, 0x1C)?;
    screen::type_text(window, "i");
    logged_within(phoenix, before, &format!("[protonncord.tab-complete] {server} is ready"), Duration::from_secs(60))?;
    let mut picked = String::new();
    for attempt in 0..8 {
        screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E)?;
        screen::press_key(window, VK_BACK, 0x0E);
        expect(message_box, "|", "emptied for another try")?;
        screen::type_text(window, "```lua");
        screen::press_with_key_state(window, &[VK_SHIFT], VK_RETURN, 0x1C)?;
        let before = phoenix.log().len();
        screen::type_text(window, "io.wr");
        logged(phoenix, before, "showed the surface \"suggestions\"")?;
        thread::sleep(Duration::from_millis(1500));
        screen::capture(window)?.save(&captures.join(format!("servers-suggestions-{attempt}.bmp")));
        screen::press_key(window, VK_TAB, 0x0F);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            picked = message_box.contents()?.text.replace('\r', "");
            if picked.starts_with("```lua\nio.write") {
                println!("[server's suggestion] {picked:?} (try {attempt})");
                return Ok(());
            }
            if Instant::now() > deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        thread::sleep(Duration::from_secs(2));
    }
    Err(format!("{server} never completed io.wr; the message box holds {picked:?}"))
}
