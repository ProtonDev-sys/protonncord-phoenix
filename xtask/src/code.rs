//! TabComplete's check (`plugin-check tab-complete`): in the test DM's
//! message box, a Luau block typed with Tab, Shift+Tab and Enter comes out
//! indented as an editor does it, a suggestion is picked from the list
//! with Tab, and a call's arguments are filled in one by one, Tab going
//! from each to the next. The text is read back through UI Automation
//! (see uia.rs).
//! Nothing is sent: Enter is only pressed inside the block, and the box is
//! emptied at the end.

use crate::{files::Result, phoenix::Phoenix, screen, uia};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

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

pub fn tab_complete(phoenix: &Phoenix, captures: &Path) -> Result {
    let (window, _) = crate::live::open_conversation(phoenix, captures, "tab-complete")?;
    let message_box = uia::MessageBox::find(window)?;
    // Click the box where UI Automation says it is, and empty it.
    let (left, top, right, bottom) = message_box.rect().ok_or("the message box has no place")?;
    let mut frame = windows::Win32::Foundation::RECT::default();
    // SAFETY: a query of a live window.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut frame).map_err(|error| error.to_string())? };
    screen::click(window, (left + right) / 2 - frame.left, (top + bottom) / 2 - frame.top);
    thread::sleep(Duration::from_secs(1));
    screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E)?;
    screen::press_key(window, VK_BACK, 0x0E);
    expect(&message_box, "|", "emptied")?;
    let result = type_a_block(phoenix, window, &message_box, captures);
    // Whatever happened, nothing is left to send.
    let _ = screen::press_with_key_state(window, &[VK_CONTROL], 0x41, 0x1E);
    screen::press_key(window, VK_BACK, 0x0E);
    result?;
    expect(&message_box, "|", "emptied again")
}

fn type_a_block(phoenix: &Phoenix, window: windows::Win32::Foundation::HWND, message_box: &uia::MessageBox, captures: &Path) -> Result {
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
