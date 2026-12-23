//! Rows of a plugin's page set by hand: a slider, a colour, a list of
//! people, conversations or servers, and a table. What they do is in
//! [`super::super::shaped`]; here is what they look like.

use super::super::shaped::{self, Shape, Who};
use super::editor::Track;
use super::*;

/// How wide what a slider is at is written, between it and the row's end.
const VALUE: f32 = 60.0;
const HEX: f32 = 110.0;
/// How much of a name is shown on a list.
const NAME: usize = 32;

/// A field that is set by hand, `key` among the fields, beside its words.
/// `None` where it is to be typed in after all.
pub(super) fn row(ui: &Builders, key: &'static str, channel: u64, title: &str, subtitle: &str, look: &super::super::Look) -> Option<Div> {
    let words = || {
        let words = ui.words(title, subtitle);
        ui.fill(&words);
        words
    };
    match &look.shape {
        Shape::Line => None,
        Shape::Slider { low, high, step, unit } => {
            const GAP: f32 = 12.0;
            // One the host draws says where it is through this.
            super::super::slider::watch(super::super::slid);
            let at = shaped::slider_at(key, *low, *high);
            let width = control_width(channel) - VALUE - GAP;
            let slider = ui.scale(key, at, (*low, *high, *step), width, &Track::Level, shaped::slid_to);
            let row = ui.child(ui.child(ui.row(GAP), words()), slider);
            Some(ui.child(row, ui.value(&shaped::with_unit(at, *step, unit), VALUE)))
        }
        Shape::Colour { .. } => {
            // Taffy's JustifyContent::FlexEnd.
            const END: u8 = 3;
            let shown = shaped::colour_at(key);
            let open = shaped::picking(key);
            let row = ui.child(ui.child(ui.row(10.0), words()), ui.swatch(key, shown, open, Action::PickField { key }));
            let hint = if look.hint.is_empty() { "#rrggbb" } else { &look.hint };
            let field = ui.field_with(key, hint, false, HEX, Action::Focus { key, input: true, secret: false, search: false });
            ui.fixed(&field, HEX);
            let row = ui.child(row, field);
            let picker = open.then(|| ui.colour_picker(&format!("{}{key}", shaped::PICKED), shown.unwrap_or(0x8080_80ff), shaped::picked)).flatten();
            Some(match picker {
                Some(picker) => {
                    let line = ui.map(ui.flex, ui.div());
                    ui.set_style(&line, ui.found.justify_content, END);
                    ui.child(ui.child(ui.column(12.0), row), ui.child(line, picker))
                }
                None => row,
            })
        }
        Shape::Font => font(ui, key, channel, words(), &look.hint),
        Shape::Who(who) => list(ui, key, channel, *who, words()),
        Shape::Table(columns) => Some(table(ui, key, channel, columns, (title, subtitle))),
    }
}

/// A dropdown of the fonts Windows has, with `none` for no font of the
/// user's.
fn font(ui: &Builders, key: &'static str, channel: u64, words: Div, none: &str) -> Option<Div> {
    let none = if none.is_empty() { "Default" } else { none };
    let (names, options, chosen) = editor::fonts_from(&editor::families(), &super::super::field::text(key), none);
    let select = Select {
        key: intern(&format!("font-{key}")),
        options: &options,
        chosen: Some(chosen),
        width: control_width(channel),
        floats: channel == 0,
    };
    let take = |index: usize| Action::TakeFont { key, name: names.get(index).cloned().unwrap_or_default() };
    let (button, options) = ui.select(&select, &take)?;
    let row = ui.child(ui.child(ui.row(16.0), words), button);
    Some(match options {
        Some(options) => ui.child(ui.child(ui.column(8.0), row), options),
        None => row,
    })
}

/// A table under its words: a row of fields for each entry with a press
/// that takes it out, and an empty one that adds another.
fn table(ui: &Builders, key: &'static str, channel: u64, columns: &[String], (title, subtitle): (&str, &str)) -> Div {
    const GAP: f32 = 8.0;
    /// The press at a row's end: Discord's small button at its narrowest.
    const DROP: f32 = 60.0;
    let rows = shaped::rows(&super::super::field::text(key), columns.len());
    let (page, pages) = shaped::page(key, rows.len() + 1);
    let width = (page_width(channel) - DROP - GAP * columns.len() as f32) / columns.len() as f32;
    let words = ui.words(title, subtitle);
    ui.fill(&words);
    let head = ui.child(ui.row(GAP), words);
    let head = if pages < 2 {
        head
    } else {
        let turn = |to: usize| Action::TurnTable { key, page: to };
        let step = |mark: &str, name: &str, to: usize| ui.chip(&format!("protonncord-{name}-{key}"), mark, false, turn(to));
        let head = ui.child(head, step("‹", "back", page.saturating_sub(1)));
        let head = ui.child(head, ui.value(&format!("{} / {pages}", page + 1), VALUE));
        ui.child(head, step("›", "on", (page + 1).min(pages - 1)))
    };
    let bare = title.is_empty() && subtitle.is_empty() && pages < 2;
    let mut block = if bare { ui.column(GAP) } else { ui.child(ui.column(GAP), head) };
    for row in (page * shaped::SHOWN..=rows.len()).take(shaped::SHOWN) {
        let mut line = ui.row(GAP);
        for (column, hint) in columns.iter().enumerate() {
            let cell = intern(&shaped::cell(key, row, column));
            let field = ui.field_with(cell, hint, false, width, Action::Focus { key: cell, input: true, secret: false, search: false });
            // As wide as each other, and all of the row together.
            ui.fixed(&field, width);
            ui.fill(&field);
            line = ui.child(line, field);
        }
        // The empty row has nothing to take out, but its fields line up.
        let end = ui.div();
        ui.fixed(&end, DROP);
        let end = match rows.get(row) {
            Some(_) => ui.child(end, ui.chip(&format!("protonncord-drop-{key}-{row}"), "✕", false, Action::DropRow { key, row })),
            None => end,
        };
        block = ui.child(block, ui.child(line, end));
    }
    block
}

/// Who is on a list, each with a press that takes them off, under the
/// words and the dropdown that puts another on.
fn list(ui: &Builders, key: &'static str, channel: u64, who: Who, words: Div) -> Option<Div> {
    let text = super::super::field::text(key);
    let listed = shaped::listed(who, &text);
    let offered = shaped::offered(who, &text);
    // Nobody is known yet, and there is nobody to show: an ID can be typed.
    if offered.is_empty() && listed.is_empty() {
        return who.blocked.then(|| ui.child(ui.child(ui.row(16.0), words), ui.small("Nobody blocked")));
    }
    let names: Vec<String> = offered.iter().map(|(_, name)| name.clone()).collect();
    let add = |index: usize| Action::List { key, id: offered.get(index).map_or(0, |(id, _)| *id), on: true };
    let select = Select { key: intern(&format!("add-{key}")), options: &names, chosen: None, width: control_width(channel), floats: channel == 0 };
    let dropdown = if names.is_empty() { None } else { ui.select(&select, &add) };
    let row = ui.child(ui.row(16.0), words);
    let (row, options) = match dropdown {
        Some((button, options)) => (ui.child(row, button), options),
        None => (row, None),
    };
    let mut block = ui.child(ui.column(10.0), row);
    if let Some(options) = options {
        block = ui.child(block, options);
    }
    if listed.is_empty() {
        return Some(block);
    }
    let chips = listed
        .into_iter()
        .map(|(id, name)| {
            let label = format!("{}  ✕", shortened(&name, NAME));
            let chip = ui.chip(&format!("protonncord-listed-{key}-{id}"), &label, false, Action::List { key, id, on: false });
            (label, chip)
        })
        .collect();
    Some(ui.child(block, ui.chip_lines(chips, page_width(channel))))
}

/// What a field set by hand holds, in words: for a plugin that is not
/// running, whose fields cannot be set.
pub(super) fn said(value: &str, look: &super::super::Look) -> String {
    match &look.shape {
        Shape::Slider { step, unit, .. } => value.trim().parse().map_or_else(|_| value.to_owned(), |number| shaped::with_unit(number, *step, unit)),
        Shape::Who(who) => shaped::listed(*who, value).into_iter().map(|(_, name)| name).collect::<Vec<_>>().join(", "),
        Shape::Table(columns) => match shaped::rows(value, columns.len()).iter().filter(|cells| cells.iter().any(|cell| !cell.is_empty())).count() {
            0 => String::new(),
            1 => "1 row".to_owned(),
            count => format!("{count} rows"),
        },
        _ => value.to_owned(),
    }
}
