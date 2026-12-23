use super::{
    PluginContext,
    generation::{catch_host_status, catch_plugin_status},
    pc_str,
};
use crate::{blocked_messages, quests, requests, spotify, translation};
use protoncord_phoenix_api::{
    BLOCKED_KNOWN_FLAGS, DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, OK, PcId, PcOp, PcStr,
    Status, TextSinkV1, TranslateFn, RequestRuleV1, MAX_REQUEST_RULES, NOT_FOUND, UNSUPPORTED,
};
use std::{ffi::c_void, slice, sync::Arc};

pub(super) fn revoke(owner: u64) {
    translation::revoke(owner);
    quests::set_hidden(owner, false);
    quests::revoke(owner);
    spotify::revoke(owner);
    blocked_messages::revoke(owner);
    requests::revoke(owner);
    super::theme::revoke(owner);
    crate::send::set_send_hook(owner, None);
    crate::render::revoke(owner);
    crate::header::revoke(owner);
    crate::member_rows::revoke(owner);
    crate::metrics::revoke(owner);
    crate::net::revoke(owner);
    crate::programs::revoke(owner);
    crate::sealed::revoke(owner);
    crate::devices::revoke(owner);
    crate::client::revoke(owner);
    crate::menus::revoke(owner);
    crate::events::revoke(owner);
    crate::notifications::revoke(owner);
    crate::commands::revoke(owner);
    crate::expressions::revoke(owner);
    crate::reactions::revoke(owner);
    crate::profiles::revoke(owner);
    crate::navigation::revoke(owner);
    crate::presence::revoke(owner);
    crate::sounds::revoke(owner);
    crate::sound::revoke(owner);
    crate::lists::revoke(owner);
    crate::overlay::revoke(owner);
    crate::shortcuts::revoke(owner);
    crate::fields::revoke(owner);
    crate::uploads::revoke(owner);
}

pub(super) unsafe extern "C" fn configure_blocked_messages(
    context: *mut c_void,
    flags: u32,
    override_users: *const PcId,
    override_count: usize,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "blocked_messages", &["messages:hide"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if flags & !BLOCKED_KNOWN_FLAGS != 0 {
            return INVALID_ARGUMENT;
        }
        if override_count > blocked_messages::MAX_OVERRIDE_USERS {
            return INVALID_ARGUMENT;
        }
        if override_count > 0 && (override_users.is_null() || !override_users.is_aligned()) {
            return INVALID_ARGUMENT;
        }
        let overrides = if override_count == 0 {
            &[][..]
        } else {
            // SAFETY: caller provides a readable slice of `override_count` snowflakes for this call.
            unsafe { slice::from_raw_parts(override_users, override_count) }
        };
        let owner = context.generation.id();
        blocked_messages::configure(owner, flags, overrides);
        if !context.generation.is_active() {
            blocked_messages::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn set_request_rules(
    context: *mut c_void,
    rules: *const RequestRuleV1,
    count: usize,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "requests", &["discord:requests"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if count > MAX_REQUEST_RULES || (count > 0 && (rules.is_null() || !rules.is_aligned())) {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the caller lends `count` rules for this call.
        let rules = if count == 0 { &[][..] } else { unsafe { slice::from_raw_parts(rules, count) } };
        let mut parsed = Vec::with_capacity(rules.len());
        for rule in rules {
            if (rule.struct_size as usize) < size_of::<RequestRuleV1>() {
                return INVALID_ARGUMENT;
            }
            // SAFETY: the caller lends each route for this call.
            let Ok(route) = pc_str(rule.route, "route") else { return INVALID_ARGUMENT };
            let Some(rule) = requests::Rule::new(route, rule.action) else { return INVALID_ARGUMENT };
            parsed.push(rule);
        }
        let owner = context.generation.id();
        requests::set(owner, parsed);
        if !context.generation.is_active() {
            requests::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn set_menu_items(
    context: *mut c_void,
    items: *const protoncord_phoenix_api::MenuItemV1,
    count: usize,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "menus", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if count > protoncord_phoenix_api::MAX_MENU_ITEMS || (count > 0 && (items.is_null() || !items.is_aligned())) {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the caller lends `count` items for this call.
        let items = if count == 0 { &[][..] } else { unsafe { slice::from_raw_parts(items, count) } };
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            if (item.struct_size as usize) < size_of::<protoncord_phoenix_api::MenuItemV1>() {
                return INVALID_ARGUMENT;
            }
            let (Ok(id), Ok(label)) = (pc_str(item.id, "menu item ID"), pc_str(item.label, "menu item label")) else {
                return INVALID_ARGUMENT;
            };
            let Some(shown) = crate::menus::Item::new(item.menu, item.flags, id, label) else {
                return INVALID_ARGUMENT;
            };
            parsed.push(shown.with_icon(item.icon));
        }
        // Items for a kind of menu this build has no place for are kept, and
        // show nowhere until a build has one.
        for item in parsed.iter().filter(|item| !crate::menus::supported(item.menu)) {
            let reason = crate::translation::menu_status(item.menu)
                .err()
                .unwrap_or_else(|| "its hook was not installed".to_owned());
            context.runs_without(crate::menus::name(item.menu), &reason);
        }
        let owner = context.generation.id();
        crate::menus::set_items(owner, parsed);
        if !context.generation.is_active() {
            crate::menus::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn set_menu_handler(
    context: *mut c_void,
    handler: Option<protoncord_phoenix_api::MenuClickFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "menus", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            crate::menus::set_handler(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let clicked = Arc::clone(&context.clicked);
        let read_selected = context.granted().scopes.holds("messages:read_selected");
        let user = user as usize;
        let call: crate::menus::Handler = Arc::new(move |menu, item: &str, target: &crate::menus::Target| {
            // A draining or faulted plugin is told nothing.
            let Some(_guard) = generation.try_enter() else { return };
            // The click is what lets the plugin use the clipboard for the
            // next few seconds.
            clicked.store(super::now_ms(), std::sync::atomic::Ordering::Relaxed);
            let target = target.json(read_selected);
            // SAFETY: the plugin registered `handler` with `user`; the text
            // outlives the call.
            let _ = catch_plugin_status(|| unsafe {
                handler(user as *mut c_void, menu, PcStr::from_borrowed(item), PcStr::from_borrowed(&target));
                OK
            });
        });
        crate::menus::set_handler(owner, Some(call));
        if !context.generation.is_active() {
            crate::menus::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

/// Types one line into the message box of the conversation Phoenix shows,
/// within a few seconds of the user clicking something of the plugin's.
pub(super) unsafe extern "C" fn insert_text(context: *mut c_void, channel: u64, text: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "send", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(text) = pc_str(text, "text") else {
            return INVALID_ARGUMENT;
        };
        if !crate::composer::typable(text) {
            return INVALID_ARGUMENT;
        }
        if !super::system::clicked(context) {
            return DENIED;
        }
        match crate::composer::type_text(channel, text) {
            Ok(()) => OK,
            Err(crate::composer::TypeError::Text) => INVALID_ARGUMENT,
            Err(crate::composer::TypeError::NotOpen) => NOT_FOUND,
            Err(crate::composer::TypeError::Unavailable) => UNSUPPORTED,
            Err(crate::composer::TypeError::PhoenixThread) => INVALID_STATE,
        }
    })
}

pub(super) unsafe extern "C" fn set_send_hook(
    context: *mut c_void,
    hook: Option<protoncord_phoenix_api::SendHookFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "send", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(hook) = hook else {
            crate::send::set_send_hook(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::send::SendHook = Box::new(move |account, channel, message, body| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_text };
            // SAFETY: the plugin registered `hook` with `user`; the body and
            // sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(hook(user as *mut c_void, account, channel, message, PcStr::from_borrowed(body), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::SEND_REPLACE)).then_some(output)
        });
        crate::send::set_send_hook(owner, Some(call));
        if !context.generation.is_active() {
            crate::send::set_send_hook(owner, None);
            return INVALID_STATE;
        }
        OK
    })
}

/// Whether the plugin's send hook is called ahead of each new message too.
pub(super) unsafe extern "C" fn set_send_ahead(context: *mut c_void, ahead: u8) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "send", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if ahead > 1 {
            return INVALID_ARGUMENT;
        }
        crate::send::set_send_ahead(context.generation.id(), ahead == 1);
        if !context.generation.is_active() {
            crate::send::set_send_ahead(context.generation.id(), false);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn set_renderer(
    context: *mut c_void,
    renderer: Option<protoncord_phoenix_api::RenderFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "render", &["messages:read", "messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(renderer) = renderer else {
            crate::render::set_renderer(owner, false, None);
            return OK;
        };
        let may_hide = context.granted().scopes.holds("messages:hide");
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::render::Renderer = Box::new(move |channel, message, guild, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_render };
            // SAFETY: the plugin registered `renderer` with `user`; the text
            // and sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(renderer(user as *mut c_void, channel, message, guild, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::RENDER_CHANGE)).then_some(output)
        });
        crate::render::set_renderer(owner, may_hide, Some(call));
        if !context.generation.is_active() {
            crate::render::set_renderer(owner, false, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn refresh_render(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "render", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::render::refresh(context.generation.id());
        OK
    })
}

pub(super) unsafe extern "C" fn set_decorator(
    context: *mut c_void,
    decorator: Option<protoncord_phoenix_api::HeaderFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "header", &["messages:read", "messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(decorator) = decorator else {
            crate::header::set_decorator(owner, &context.id, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::header::Decorator = Box::new(move |channel, message, guild, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_header };
            // SAFETY: the plugin registered `decorator` with `user`; the
            // text and sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(decorator(user as *mut c_void, channel, message, guild, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::HEADER_CHANGE)).then_some(output)
        });
        crate::header::set_decorator(owner, &context.id, Some(call));
        if !context.generation.is_active() {
            crate::header::set_decorator(owner, &context.id, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn refresh_header(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "header", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::header::refresh(context.generation.id());
        OK
    })
}

pub(super) unsafe extern "C" fn set_channel_namer(
    context: *mut c_void,
    namer: Option<protoncord_phoenix_api::ChannelNameFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "lists", &["discord:interface", "account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(namer) = namer else {
            crate::lists::set_namer(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::lists::Namer = Box::new(move |channel, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_channel_name };
            // SAFETY: the plugin registered `namer` with `user`; the text
            // and sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(namer(user as *mut c_void, channel, 0, 0, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::LISTS_CHANGE)).then_some(output)
        });
        crate::lists::set_namer(owner, Some(call));
        if !context.generation.is_active() {
            crate::lists::set_namer(owner, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn refresh_lists(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "lists", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::lists::refresh(context.generation.id());
        OK
    })
}

/// Collects a channel namer's answer into the `String` at `context`. An
/// answer longer than a name may be is refused whole.
unsafe extern "C" fn write_channel_name(context: *mut c_void, part: PcStr) {
    // SAFETY: the sink's context is the `String` the host lent with it;
    // the part is lent for the call.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part {
        if output.len() + part.len() <= protoncord_phoenix_api::MAX_CHANNEL_NAME {
            output.push_str(part);
        } else {
            // Longer than a name may be: never shown.
            output.clear();
            output.push('\n');
        }
    }
}

pub(super) unsafe extern "C" fn navigation_current(context: *mut c_void, channel: *mut u64) -> Status {
    catch_host_status(|| {
        if channel.is_null() || !channel.is_aligned() {
            return INVALID_ARGUMENT;
        }
        let (_context, _guard) = match permitted(context, "navigation", &["account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (status, open) = match crate::navigation::current() {
            Ok(open) => (OK, open),
            Err(status) => (status, 0),
        };
        // SAFETY: checked above; the plugin lends it for the call.
        unsafe { *channel = open };
        status
    })
}

pub(super) unsafe extern "C" fn navigation_watch(
    context: *mut c_void,
    handler: Option<protoncord_phoenix_api::NavigationFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "navigation", &["account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            crate::navigation::revoke(owner);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let deliver: crate::navigation::Deliver = Box::new(move |channel| {
            // A draining or faulted plugin is told no more.
            let _guard = generation.try_enter()?;
            // SAFETY: the plugin registered `handler` with `user`.
            catch_plugin_status(|| unsafe { handler(user as *mut c_void, channel) });
            Some(())
        });
        let status = crate::navigation::watch(owner, deliver);
        if status == OK && !context.generation.is_active() {
            crate::navigation::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn navigation_set_start_channel(context: *mut c_void, channel: u64) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "navigation", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        // Only the hook reads the file, as Phoenix starts: without it the
        // request waits for a build that has it.
        let Ok(home) = crate::home_directory() else { return ERROR };
        crate::navigation::set_start_channel(&home.join("data"), &context.id, channel)
    })
}

pub(super) unsafe extern "C" fn set_member_decorator(
    context: *mut c_void,
    decorator: Option<protoncord_phoenix_api::MemberListFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "member_list", &["account:conversations", "discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(decorator) = decorator else {
            crate::member_rows::set_decorator(owner, &context.id, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::member_rows::Decorator = Box::new(move |guild, member, channel, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_member_row };
            // SAFETY: the plugin registered `decorator` with `user`; the
            // text and sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(decorator(user as *mut c_void, guild, member, channel, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::MEMBER_LIST_CHANGE)).then_some(output)
        });
        crate::member_rows::set_decorator(owner, &context.id, Some(call));
        if !context.generation.is_active() {
            crate::member_rows::set_decorator(owner, &context.id, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn refresh_member_list(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "member_list", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::member_rows::refresh(context.generation.id());
        OK
    })
}

/// Collects a member row decorator's answer, refusing one longer than a
/// decorator may write.
unsafe extern "C" fn write_member_row(context: *mut c_void, part: PcStr) {
    // SAFETY: the sink's context is the `String` the host lent with it;
    // the part is lent for the call.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part {
        if output.len() + part.len() <= protoncord_phoenix_api::MAX_MEMBER_LIST_OUTPUT {
            output.push_str(part);
        } else {
            output.clear();
            output.push('!');
        }
    }
}

/// Collects a decorator's answer into the `String` at `context`, refusing
/// one longer than a decorator may write.
unsafe extern "C" fn write_header(context: *mut c_void, part: PcStr) {
    // SAFETY: the sink's context is the `String` the host lent with it;
    // the part is lent for the call.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part {
        if output.len() + part.len() <= protoncord_phoenix_api::MAX_HEADER_OUTPUT {
            output.push_str(part);
        } else {
            output.clear();
            output.push('!');
        }
    }
}

/// Collects a renderer's answer into the `String` at `context`. An answer
/// longer than a renderer may write is refused whole.
unsafe extern "C" fn write_render(context: *mut c_void, part: PcStr) {
    // SAFETY: the sink's context is the `String` the host lent with it;
    // the part is lent for the call.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part {
        if output.len() + part.len() <= protoncord_phoenix_api::MAX_RENDER_OUTPUT {
            output.push_str(part);
        } else {
            // Not JSON once cut, so it is never drawn.
            output.clear();
            output.push('!');
        }
    }
}

pub(super) unsafe extern "C" fn set_commands(
    context: *mut c_void,
    commands: *const protoncord_phoenix_api::CommandV1,
    count: usize,
    run: Option<protoncord_phoenix_api::CommandFn>,
    user: *mut c_void,
) -> Status {
    use crate::commands::{self, OptionSpec, Reply, SetError, Spec};
    use protoncord_phoenix_api::{COMMAND_NOTICE, COMMAND_SEND, CommandOptionV1, CommandV1, MAX_COMMAND_REPLY};
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "commands", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(run) = run.filter(|_| count != 0) else {
            commands::revoke(owner);
            return OK;
        };
        if commands.is_null() || count > protoncord_phoenix_api::MAX_COMMANDS {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin lends `count` commands, and what they point
        // to, for this call; each one's size is checked before the rest.
        let records = unsafe { slice::from_raw_parts(commands, count) };
        let mut specs = Vec::with_capacity(count);
        for record in records {
            if (record.struct_size as usize) < size_of::<CommandV1>()
                || (record.options.is_null() && record.option_count != 0)
                || record.option_count > protoncord_phoenix_api::MAX_COMMAND_OPTIONS
            {
                return INVALID_ARGUMENT;
            }
            let options = if record.option_count == 0 {
                &[]
            } else {
                // SAFETY: as above.
                unsafe { slice::from_raw_parts(record.options, record.option_count) }
            };
            let mut kept = Vec::with_capacity(options.len());
            for option in options {
                if (option.struct_size as usize) < size_of::<CommandOptionV1>() || option.required > 1 {
                    return INVALID_ARGUMENT;
                }
                let (Ok(name), Ok(description)) =
                    (pc_str(option.name, "option name"), pc_str(option.description, "option description"))
                else {
                    return INVALID_ARGUMENT;
                };
                kept.push(OptionSpec {
                    name: name.to_owned(),
                    description: description.to_owned(),
                    kind: option.kind,
                    required: option.required == 1,
                });
            }
            let (Ok(name), Ok(description)) =
                (pc_str(record.name, "command name"), pc_str(record.description, "command description"))
            else {
                return INVALID_ARGUMENT;
            };
            specs.push(Spec { name: name.to_owned(), description: description.to_owned(), options: kept });
        }
        let generation = context.generation.clone();
        let user = user as usize;
        let handler: commands::Handler = Arc::new(move |channel, name, options| {
            // A draining or faulted plugin runs nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_reply };
            // SAFETY: the plugin registered `run` with `user`; the texts and
            // the sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(run(
                    user as *mut c_void,
                    channel,
                    PcStr::from_borrowed(name),
                    PcStr::from_borrowed(options),
                    &sink,
                ))
            });
            Some(match u8::try_from(answer) {
                Ok(COMMAND_SEND) if output.len() <= MAX_COMMAND_REPLY => Reply::Send(output),
                Ok(COMMAND_NOTICE) if output.len() <= MAX_COMMAND_REPLY => Reply::Notice(output),
                _ => Reply::Nothing,
            })
        });
        let may_send = context.granted().scopes.holds("messages:send");
        let status = match commands::set(owner, &context.id, &context.granted().name, specs, handler, may_send) {
            Ok(()) => OK,
            Err(SetError::Invalid(why)) => {
                context.logger.line("commands", "WARN", &format!("{}: its commands were refused: {why}", context.id));
                INVALID_ARGUMENT
            }
            Err(SetError::Taken(name)) => {
                context.logger.line("commands", "WARN", &format!("{}: /{name} is already a command", context.id));
                protoncord_phoenix_api::CONFLICT
            }
            Err(SetError::Full) => ERROR,
        };
        if status == OK && !context.generation.is_active() {
            commands::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

/// Collects a command's answer, up to one byte past the longest it may be
/// so a longer one is noticed.
unsafe extern "C" fn write_reply(context: *mut c_void, part: PcStr) {
    // SAFETY: as for `write_text`.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part {
        let room = (protoncord_phoenix_api::MAX_COMMAND_REPLY + 1).saturating_sub(output.len());
        let mut end = part.len().min(room);
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        output.push_str(&part[..end]);
    }
}

/// Collects what a plugin writes to a text sink into the `String` at
/// `context`.
unsafe extern "C" fn write_text(context: *mut c_void, part: PcStr) {
    // SAFETY: the sink's context is the `String` the host lent with it;
    // the part is lent for the call.
    let (output, part) = unsafe { (&mut *context.cast::<String>(), part.as_str()) };
    if let Ok(part) = part
        && output.len() + part.len() <= protoncord_phoenix_api::MAX_SEND_BODY
    {
        output.push_str(part);
    }
}

pub(super) unsafe extern "C" fn client_set(context: *mut c_void, tweak: PcStr, value: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "client") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (Ok(name), Ok(value)) = (pc_str(tweak, "tweak"), pc_str(value, "tweak value")) else {
            return INVALID_ARGUMENT;
        };
        let Some(tweak) = crate::client::find(name) else { return NOT_FOUND };
        if !context.granted().scopes.holds(tweak.permission) {
            return DENIED;
        }
        if value.len() > protoncord_phoenix_api::MAX_TWEAK_VALUE || !(tweak.accepts)(value) {
            return INVALID_ARGUMENT;
        }
        // A tweak is all a plugin asks of it, so this answers honestly and
        // the plugin decides whether to run without it.
        if let Err(why) = crate::client::status(tweak) {
            context.runs_without(tweak.tweak.title, &why);
            return UNSUPPORTED;
        }
        let owner = context.generation.id();
        crate::client::set(owner, tweak, value);
        if !context.generation.is_active() {
            crate::client::clear(owner, tweak);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn client_clear(context: *mut c_void, tweak: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "client") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(name) = pc_str(tweak, "tweak") else { return INVALID_ARGUMENT };
        let Some(tweak) = crate::client::find(name) else { return NOT_FOUND };
        crate::client::clear(context.generation.id(), tweak);
        OK
    })
}

pub(super) unsafe extern "C" fn set_request_flags(context: *mut c_void, flags: u32) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "requests", &["discord:requests"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if flags & !protoncord_phoenix_api::REQUESTS_NO_METRICS != 0 {
            return INVALID_ARGUMENT;
        }
        let no_metrics = flags & protoncord_phoenix_api::REQUESTS_NO_METRICS != 0;
        if no_metrics && let Err(why) = crate::tweaks::status(crate::metrics::TWEAK.title) {
            context.runs_without(crate::metrics::TWEAK.title, &why);
            return UNSUPPORTED;
        }
        let owner = context.generation.id();
        crate::metrics::set(owner, no_metrics);
        if !context.generation.is_active() {
            crate::metrics::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn configure_spotify(context: *mut c_void, flags: u32) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "spotify", &["discord:connections"]) { Ok(values) => values, Err(status) => return status };
        let known = protoncord_phoenix_api::SPOTIFY_PREMIUM | protoncord_phoenix_api::SPOTIFY_NO_AUTO_PAUSE;
        if flags & !known != 0 { return INVALID_ARGUMENT; }
        let owner = context.generation.id();
        spotify::configure(owner, flags);
        if !context.generation.is_active() { spotify::revoke(owner); return INVALID_STATE; }
        OK
    })
}

pub(super) unsafe extern "C" fn quest_account(context: *mut c_void, output: *mut u64) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "quests", &["account:identity"]) { Ok(values) => values, Err(status) => return status };
        if output.is_null() { return INVALID_ARGUMENT; }
        match crate::send::account() {
            Some(account) => { unsafe { output.write(account) }; OK }
            None => crate::session::absent(),
        }
    })
}

pub(super) unsafe extern "C" fn quest_request(context: *mut c_void, account: u64, method: PcStr, path: PcStr, body: PcStr, status: *mut u32, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "quests", &["api:quests"]) { Ok(values) => values, Err(status) => return status };
        if status.is_null() || sink.is_null() { return INVALID_ARGUMENT; }
        let (Ok(method), Ok(path), Ok(body)) = (pc_str(method, "method"), pc_str(path, "path"), pc_str(body, "quest body")) else { return INVALID_ARGUMENT; };
        match quests::request(account, method, path, body, || context.generation.is_active()) {
            Ok((code, response)) => {
                unsafe {
                    status.write(code);
                    let sink = &*sink;
                    (sink.write)(sink.context, PcStr::from_borrowed(&response));
                }
                OK
            }
            Err(error) => { context.logger.line("quests", "WARN", &error); ERROR }
        }
    })
}

pub(super) unsafe extern "C" fn configure_quests(context: *mut c_void, json: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "quests", &["discord:interface"]) { Ok(values) => values, Err(status) => return status };
        let Ok(json) = pc_str(json, "quest settings") else { return INVALID_ARGUMENT; };
        if quests::configure(context.generation.id(), &context.id, json).is_err() { return INVALID_ARGUMENT; }
        if !context.generation.is_active() { quests::revoke(context.generation.id()); return INVALID_STATE; }
        OK
    })
}

pub(super) unsafe extern "C" fn publish_quests(context: *mut c_void, json: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "quests", &["discord:interface"]) { Ok(values) => values, Err(status) => return status };
        let Ok(json) = pc_str(json, "quest view") else { return INVALID_ARGUMENT; };
        if quests::publish(context.generation.id(), &context.id, json).is_err() { return INVALID_ARGUMENT; }
        if !context.generation.is_active() { quests::revoke(context.generation.id()); return INVALID_STATE; }
        OK
    })
}

pub(super) unsafe extern "C" fn notify_quests(context: *mut c_void, title: PcStr, body: PcStr, sound: PcStr, volume: u32) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "quests", &["discord:notifications"]) { Ok(values) => values, Err(status) => return status };
        let (Ok(title), Ok(body), Ok(sound)) = (pc_str(title, "title"), pc_str(body, "notification"), pc_str(sound, "sound")) else { return INVALID_ARGUMENT; };
        quests::notify(title, body, sound, volume).map_or(ERROR, |()| OK)
    })
}

pub(super) unsafe extern "C" fn subscribe_events(
    context: *mut c_void,
    kinds: u64,
    handler: Option<protoncord_phoenix_api::EventFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "events") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler.filter(|_| kinds != 0) else {
            crate::events::revoke(owner);
            return OK;
        };
        if kinds & !protoncord_phoenix_api::EVENTS_ALL != 0 {
            return INVALID_ARGUMENT;
        }
        // Each kind needs the general permission that covers what it tells.
        let scopes = &context.granted().scopes;
        if !crate::events::kinds(kinds).all(|kind| scopes.holds(crate::events::permission(kind))) {
            return DENIED;
        }
        // Without the hooks no event comes: the subscription is kept all
        // the same, and the lookup said what the plugin runs without.
        let generation = context.generation.clone();
        let user = user as usize;
        let deliver: crate::events::Deliver = Box::new(move |event| {
            // A draining or faulted plugin takes no more events.
            let _guard = generation.try_enter()?;
            // SAFETY: the plugin registered `handler` with `user`; the event
            // and its strings outlive the call.
            catch_plugin_status(|| unsafe { handler(user as *mut c_void, event) });
            Some(())
        });
        crate::events::subscribe(owner, kinds, deliver);
        if !context.generation.is_active() {
            crate::events::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn notify(context: *mut c_void, title: PcStr, body: PcStr, sound: PcStr, volume: u32) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "events", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (Ok(title), Ok(body), Ok(sound)) = (pc_str(title, "title"), pc_str(body, "notification"), pc_str(sound, "sound")) else {
            return INVALID_ARGUMENT;
        };
        let plugin = context.granted().name.clone();
        crate::events::notify(context.generation.id(), &plugin, title, body, sound, volume).map_or_else(|status| status, |()| OK)
    })
}

pub(super) unsafe extern "C" fn lookup_named(context: *mut c_void, kind: u32, id: u64, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "events", &["account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() || !(protoncord_phoenix_api::NAMED_USER..=protoncord_phoenix_api::NAMED_GUILD).contains(&kind) {
            return INVALID_ARGUMENT;
        }
        let Some(found) = crate::events::lookup(kind, id) else { return NOT_FOUND };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn list_named(context: *mut c_void, kind: u32, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "events", &["account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() || !(protoncord_phoenix_api::NAMED_USER..=protoncord_phoenix_api::NAMED_GUILD).contains(&kind) {
            return INVALID_ARGUMENT;
        }
        let found = crate::events::list(kind);
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn set_notification_rules(context: *mut c_void, rules: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "events", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(rules) = pc_str(rules, "notification rules") else { return INVALID_ARGUMENT };
        let Some(rules) = crate::notifications::Rules::parse(rules) else { return INVALID_ARGUMENT };
        // The rules are asked from the hooks that keep blocked users quiet.
        // Plugins tell the user when they are missing, so this says so.
        if !blocked_messages::installed() {
            let why = crate::startup::site_status(crate::startup::SiteKind::BlockedMessages)
                .err()
                .unwrap_or_else(|| "its hooks were not installed".to_owned());
            context.runs_without("notification rules", &why);
            return UNSUPPORTED;
        }
        crate::notifications::set(context.generation.id(), rules);
        OK
    })
}

/// The calling plugin's context, if it has the interface and every one of
/// the permissions in `needs`, each written as `grants::Scopes::holds`
/// takes them. An interface by itself allows nothing of the user's.
pub(super) fn permitted(
    context: *mut c_void,
    capability: &str,
    needs: &[&str],
) -> Result<(&'static PluginContext, super::generation::InFlightGuard), Status> {
    let (context, guard) = enter(context, capability)?;
    if !needs.iter().all(|permission| context.granted().scopes.holds(permission)) {
        return Err(DENIED);
    }
    Ok((context, guard))
}

/// The calling plugin's context, if it has the interface.
pub(super) fn enter(
    context: *mut c_void,
    capability: &str,
) -> Result<(&'static PluginContext, super::generation::InFlightGuard), Status> {
    // SAFETY: context is the owner of this host interface table.
    let context = unsafe { context.cast::<PluginContext>().as_ref() }.ok_or(INVALID_ARGUMENT)?;
    if !context.capabilities.contains(capability) {
        return Err(DENIED);
    }
    let guard = context.generation.try_enter().ok_or(INVALID_STATE)?;
    Ok((context, guard))
}

pub(super) unsafe extern "C" fn set_translator(
    context: *mut c_void,
    handler: Option<TranslateFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "translation", &["messages:read_selected"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            translation::revoke(owner);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let callback = Arc::new(move |request, text: &str| {
            let _guard = generation.try_enter().ok_or(INVALID_STATE)?;
            let status = catch_plugin_status(|| unsafe {
                handler(user as *mut c_void, request, PcStr::from_borrowed(text))
            });
            if status == OK { Ok(()) } else { Err(status) }
        });
        if let Err(status) = translation::set_handler(owner, callback) {
            return status;
        }
        if !context.generation.is_active() {
            translation::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn translation_active(context: *mut c_void, request: PcOp) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "translation", &[]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if translation::active(context.generation.id(), request) {
            OK
        } else {
            INVALID_STATE
        }
    })
}

pub(super) unsafe extern "C" fn finish_translation(
    context: *mut c_void,
    request: PcOp,
    text: PcStr,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "translation", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(text) = pc_str(text, "translated text") else {
            return INVALID_ARGUMENT;
        };
        if text.len() > translation::MAX_TEXT {
            return INVALID_ARGUMENT;
        }
        translation::finish(context.generation.id(), request, text)
            .map_or_else(|status| status, |()| OK)
    })
}

pub(super) unsafe extern "C" fn hide_quest_bar(context: *mut c_void, hidden: u8) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "quests", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if hidden > 1 {
            return INVALID_ARGUMENT;
        }
        let owner = context.generation.id();
        quests::set_hidden(owner, hidden == 1);
        if !context.generation.is_active() {
            quests::set_hidden(owner, false);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn chat_edit_message(context: *mut c_void, channel: u64, message: u64, edit: PcStr) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "chat", &["messages:send"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(edit) = pc_str(edit, "message edit") else { return INVALID_ARGUMENT };
        crate::chat::edit_message(channel, message, edit)
    })
}

pub(super) unsafe extern "C" fn chat_jump(context: *mut c_void, channel: u64, message: u64) -> Status {
    catch_host_status(|| {
        if let Err(status) = permitted(context, "chat", &["discord:interface"]) {
            return status;
        }
        crate::chat::jump(channel, message)
    })
}

/// A chat read: the messages `read` gives for the query, to the sink.
unsafe fn chat_read(
    context: *mut c_void,
    query: PcStr,
    sink: *const TextSinkV1,
    read: impl FnOnce(&str) -> Result<String, Status>,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (_context, _guard) = match permitted(context, "chat", &["messages:read"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(query) = pc_str(query, "chat query") else { return INVALID_ARGUMENT };
        match read(query) {
            Ok(found) => {
                // SAFETY: the plugin keeps the sink alive for the call.
                unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
                OK
            }
            Err(status) => status,
        }
    })
}

pub(super) unsafe extern "C" fn chat_history(
    context: *mut c_void,
    channel: u64,
    query: PcStr,
    sink: *const TextSinkV1,
) -> Status {
    // SAFETY: as the plugin called it.
    unsafe { chat_read(context, query, sink, |query| crate::chat::history(channel, query)) }
}

pub(super) unsafe extern "C" fn chat_search(
    context: *mut c_void,
    channel: u64,
    query: PcStr,
    sink: *const TextSinkV1,
) -> Status {
    // SAFETY: as the plugin called it.
    unsafe { chat_read(context, query, sink, |query| crate::chat::search(channel, query)) }
}

pub(super) unsafe extern "C" fn chat_show_local(context: *mut c_void, channel: u64, local: PcStr, message: *mut u64) -> Status {
    catch_host_status(|| {
        if message.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match permitted(context, "chat", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(local) = pc_str(local, "local message") else { return INVALID_ARGUMENT };
        match crate::local_messages::show(&context.id, &context.granted().name, channel, local) {
            Ok(id) => {
                // SAFETY: checked above; the plugin lends it for the call.
                unsafe { *message = id };
                OK
            }
            Err(status) => status,
        }
    })
}

pub(super) unsafe extern "C" fn chat_update_local(context: *mut c_void, channel: u64, message: u64, local: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "chat", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(local) = pc_str(local, "local message") else { return INVALID_ARGUMENT };
        crate::local_messages::update(&context.id, channel, message, local).map_or_else(|status| status, |()| OK)
    })
}

pub(super) unsafe extern "C" fn chat_hide_local(context: *mut c_void, channel: u64, message: u64) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "chat", &["messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::local_messages::hide(&context.id, channel, message).map_or_else(|status| status, |()| OK)
    })
}

pub(super) unsafe extern "C" fn expressions_set_rules(context: *mut c_void, rules: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "expressions", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(text) = pc_str(rules, "expression rules") else { return INVALID_ARGUMENT };
        if text.len() > protoncord_phoenix_api::MAX_EXPRESSION_RULES {
            return INVALID_ARGUMENT;
        }
        let owner = context.generation.id();
        let status = match crate::expressions::set(owner, text) {
            Ok(missing) => {
                for (feature, why) in missing {
                    context.runs_without(feature, &why);
                }
                OK
            }
            Err(status) => status,
        };
        if status == OK && !context.generation.is_active() {
            crate::expressions::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn expressions_react(
    context: *mut c_void,
    channel: u64,
    message: u64,
    emoji: PcStr,
    flags: u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "expressions", &["messages:send"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(emoji) = pc_str(emoji, "reaction emoji") else { return INVALID_ARGUMENT };
        if flags & !protoncord_phoenix_api::REACT_REMOVE != 0 {
            return INVALID_ARGUMENT;
        }
        crate::reactions::react(context.generation.id(), channel, message, emoji, flags & protoncord_phoenix_api::REACT_REMOVE == 0)
    })
}

pub(super) unsafe extern "C" fn expressions_favorites(context: *mut c_void, kind: u32, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "expressions", &["account:expressions"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let write: fn(&crate::favorites::Favorites) -> String = match kind {
            protoncord_phoenix_api::FAVORITE_GIFS => crate::favorites::gifs_json,
            protoncord_phoenix_api::FAVORITE_EMOJIS => crate::favorites::emojis_json,
            protoncord_phoenix_api::FAVORITE_STICKERS => crate::favorites::stickers_json,
            _ => return INVALID_ARGUMENT,
        };
        let favorites = match crate::favorites::read() {
            Ok(favorites) => favorites,
            Err(why) if why == crate::send::SESSION_UNAVAILABLE => return crate::session::absent(),
            Err(why) => {
                crate::log("expressions", "WARN", &format!("the account's favourites could not be read: {why}"));
                return INVALID_STATE;
            }
        };
        let found = write(&favorites);
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn expressions_server(context: *mut c_void, guild: u64, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "expressions", &["account:expressions"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() || guild == 0 {
            return INVALID_ARGUMENT;
        }
        let found = match crate::favorites::server(guild) {
            Ok(found) => found,
            Err(why) if why == crate::send::SESSION_UNAVAILABLE => return crate::session::absent(),
            Err(why) if why.contains("HTTP 4") => return NOT_FOUND,
            Err(why) => {
                crate::log("expressions", "WARN", &format!("a server's emojis could not be read: {why}"));
                return INVALID_STATE;
            }
        };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn set_profile_hook(
    context: *mut c_void,
    hook: Option<protoncord_phoenix_api::ProfileHookFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "profiles", &["account:profiles", "discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(hook) = hook else {
            crate::profiles::set_hook(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::profiles::ProfileHook = Box::new(move |account, profile_user, guild, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            // Answers have the same limit as a renderer's.
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_render };
            // SAFETY: the plugin registered `hook` with `user`; the text and
            // sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(hook(user as *mut c_void, account, profile_user, guild, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::PROFILE_CHANGE)).then_some(output)
        });
        crate::profiles::set_hook(owner, Some(call));
        if !context.generation.is_active() {
            crate::profiles::set_hook(owner, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn get_profile(context: *mut c_void, user: u64, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "profiles", &["account:profiles"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        // Profiles are kept as Phoenix receives them, which this build's
        // hook would see.
        if crate::profiles::available().is_err() {
            return UNSUPPORTED;
        }
        let Some(found) = crate::profiles::get(user) else { return NOT_FOUND };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn set_presence_hook(
    context: *mut c_void,
    hook: Option<protoncord_phoenix_api::PresenceHookFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "presence", &["discord:requests"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        // On a build without the places presences are sent the hook is kept
        // and never asked: `presence::refresh` sends nothing there.
        let owner = context.generation.id();
        let Some(hook) = hook else {
            crate::presence::set_hook(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: crate::presence::PresenceHook = Box::new(move |account, json| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let mut output = String::new();
            // Answers have the same limit as a renderer's.
            let sink = TextSinkV1 { context: (&raw mut output).cast(), write: write_render };
            // SAFETY: the plugin registered `hook` with `user`; the text and
            // sink outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(hook(user as *mut c_void, account, PcStr::from_borrowed(json), &sink))
            });
            (answer == i32::from(protoncord_phoenix_api::PRESENCE_CHANGE)).then_some(output)
        });
        crate::presence::set_hook(owner, Some(call));
        if !context.generation.is_active() {
            crate::presence::set_hook(owner, None);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn refresh_presence(context: *mut c_void) -> Status {
    catch_host_status(|| {
        if let Err(status) = permitted(context, "presence", &["discord:requests"]) {
            return status;
        }
        if crate::presence::available().is_err() {
            return UNSUPPORTED;
        }
        crate::presence::refresh();
        OK
    })
}

pub(super) unsafe extern "C" fn get_presence(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        if let Err(status) = permitted(context, "presence", &["discord:requests"]) {
            return status;
        }
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        if crate::presence::available().is_err() {
            return UNSUPPORTED;
        }
        let Some(found) = crate::presence::last_sent() else { return NOT_FOUND };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn play_sound(
    context: *mut c_void,
    clip: protoncord_phoenix_api::PcBytes,
    volume: u32,
    flags: u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "sound", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the clip for this call.
        let Ok(clip) = (unsafe { clip.as_slice() }) else { return INVALID_ARGUMENT };
        if flags & !protoncord_phoenix_api::SOUND_KNOWN_FLAGS != 0 {
            return INVALID_ARGUMENT;
        }
        crate::sound::play(context.generation.id(), clip, volume, flags)
    })
}

pub(super) unsafe extern "C" fn stop_sounds(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "sound", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::sound::stop(context.generation.id());
        OK
    })
}

pub(super) unsafe extern "C" fn add_key_sound(
    context: *mut c_void,
    kind: u32,
    clip: protoncord_phoenix_api::PcBytes,
    volume: u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "sound", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the clip for this call.
        let Ok(clip) = (unsafe { clip.as_slice() }) else { return INVALID_ARGUMENT };
        let owner = context.generation.id();
        let status = crate::sound::add_key_sound(owner, kind, clip, volume);
        if !context.generation.is_active() {
            crate::sound::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn clear_key_sounds(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "sound", &["discord:notifications"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::sound::clear_key_sounds(context.generation.id());
        OK
    })
}

/// Writes what a `protoncord.channels` call found to the plugin's sink, or
/// says it was not found.
fn channels_answer(context: *mut c_void, sink: *const TextSinkV1, find: impl FnOnce() -> Option<String>) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "channels", &["account:conversations"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        if crate::channels::available().is_err() {
            return UNSUPPORTED;
        }
        let Some(found) = find() else { return NOT_FOUND };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&found)) };
        OK
    })
}

pub(super) unsafe extern "C" fn channels_guild(context: *mut c_void, guild: PcId, sink: *const TextSinkV1) -> Status {
    channels_answer(context, sink, || crate::channels::guild(guild))
}

pub(super) unsafe extern "C" fn channels_member(
    context: *mut c_void,
    guild: PcId,
    user: PcId,
    sink: *const TextSinkV1,
) -> Status {
    channels_answer(context, sink, || crate::channels::member(guild, user))
}

pub(super) unsafe extern "C" fn channels_guilds(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    channels_answer(context, sink, || Some(crate::channels::guilds()))
}

pub(super) unsafe extern "C" fn channels_channel(context: *mut c_void, channel: PcId, sink: *const TextSinkV1) -> Status {
    channels_answer(context, sink, || crate::channels::channel(channel))
}

/// A plugin's text that may be longer than the host takes elsewhere, up to
/// `most` bytes.
fn long_text<'a>(value: PcStr, most: usize) -> Result<&'a str, Status> {
    if value.length > most {
        return Err(INVALID_ARGUMENT);
    }
    // SAFETY: the plugin lends the text for this call.
    unsafe { value.as_str() }.map_err(|_| INVALID_ARGUMENT)
}

/// What a plugin's overlay and shortcut handlers are wrapped in: a draining
/// or faulted plugin is told nothing, and what the user did on something
/// of the plugin's lets it use the clipboard for the next few seconds.
fn event_handler(
    context: &'static PluginContext,
    handler: protoncord_phoenix_api::MenuClickFn,
    user: *mut c_void,
    acts: fn(u32) -> bool,
) -> crate::overlay::Handler {
    let generation = context.generation.clone();
    let clicked = Arc::clone(&context.clicked);
    let user = user as usize;
    Arc::new(move |kind, name: &str, json: &str| {
        let Some(_guard) = generation.try_enter() else { return };
        if acts(kind) {
            clicked.store(super::now_ms(), std::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: the plugin registered `handler` with `user`; the text
        // outlives the call.
        let _ = catch_plugin_status(|| unsafe {
            handler(user as *mut c_void, kind, PcStr::from_borrowed(name), PcStr::from_borrowed(json));
            OK
        });
    })
}

pub(super) unsafe extern "C" fn overlay_show(context: *mut c_void, surface: PcStr, placement: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (Ok(surface), Ok(placement)) = (long_text(surface, 4096), long_text(placement, 4096)) else {
            return INVALID_ARGUMENT;
        };
        let owner = context.generation.id();
        let status = crate::overlay::show(owner, surface, placement);
        if !context.generation.is_active() {
            crate::overlay::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn overlay_draw(context: *mut c_void, surface: PcStr, drawing: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (Ok(surface), Ok(drawing)) =
            (long_text(surface, 4096), long_text(drawing, protoncord_phoenix_api::MAX_OVERLAY_DRAWING))
        else {
            return INVALID_ARGUMENT;
        };
        crate::overlay::draw(context.generation.id(), surface, drawing)
    })
}

pub(super) unsafe extern "C" fn overlay_hide(context: *mut c_void, surface: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(surface) = long_text(surface, 4096) else { return INVALID_ARGUMENT };
        crate::overlay::hide(context.generation.id(), surface)
    })
}

pub(super) unsafe extern "C" fn overlay_add_image(
    context: *mut c_void,
    image: protoncord_phoenix_api::PcBytes,
    width: u32,
    height: u32,
    id: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if id.is_null() || !id.is_aligned() || image.length > protoncord_phoenix_api::MAX_OVERLAY_IMAGE_BYTES {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin lends the image for this call.
        let Ok(image) = (unsafe { image.as_slice() }) else { return INVALID_ARGUMENT };
        let owner = context.generation.id();
        match crate::overlay::add_image(owner, image, width, height) {
            Ok(added) => {
                if !context.generation.is_active() {
                    crate::overlay::revoke(owner);
                    return INVALID_STATE;
                }
                // SAFETY: checked above; the plugin lends it for the call.
                unsafe { *id = added };
                OK
            }
            Err(status) => status,
        }
    })
}

pub(super) unsafe extern "C" fn overlay_remove_image(context: *mut c_void, id: u32) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        crate::overlay::remove_image(context.generation.id(), id)
    })
}

pub(super) unsafe extern "C" fn overlay_set_handler(
    context: *mut c_void,
    handler: Option<protoncord_phoenix_api::OverlayEventFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            crate::overlay::set_handler(owner, None);
            return OK;
        };
        fn acts(kind: u32) -> bool {
            use protoncord_phoenix_api::{OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY, OVERLAY_EVENT_TEXT};
            matches!(kind, OVERLAY_EVENT_CLICK | OVERLAY_EVENT_KEY | OVERLAY_EVENT_TEXT)
        }
        crate::overlay::set_handler(owner, Some(event_handler(context, handler, user, acts)));
        if !context.generation.is_active() {
            crate::overlay::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn overlay_window(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "overlay", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Some(json) = crate::overlay::window_json() else { return INVALID_STATE };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&json)) };
        OK
    })
}

pub(super) unsafe extern "C" fn shortcuts_set(context: *mut c_void, json: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "shortcuts", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(json) = long_text(json, protoncord_phoenix_api::MAX_SHORTCUTS_JSON) else { return INVALID_ARGUMENT };
        let owner = context.generation.id();
        let status = crate::shortcuts::set(owner, &context.id, json);
        if !context.generation.is_active() {
            crate::shortcuts::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn shortcuts_set_handler(
    context: *mut c_void,
    handler: Option<protoncord_phoenix_api::ShortcutFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "shortcuts", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            crate::shortcuts::set_handler(owner, None, false);
            return OK;
        };
        // Which channel is open is told only to a plugin that may see it.
        let sees = context.granted().scopes.holds("account:conversations");
        crate::shortcuts::set_handler(owner, Some(event_handler(context, handler, user, |_| true)), sees);
        if !context.generation.is_active() {
            crate::shortcuts::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn composer_set_handler(
    context: *mut c_void,
    handler: Option<protoncord_phoenix_api::ComposerEventFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "composer", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(handler) = handler else {
            crate::fields::set_handler(owner, None);
            return OK;
        };
        // A key the plugin took lets it edit the field for a few seconds.
        let acts = |kind| kind == protoncord_phoenix_api::COMPOSER_KEY;
        crate::fields::set_handler(owner, Some(event_handler(context, handler, user, acts)));
        if !context.generation.is_active() {
            crate::fields::revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}

pub(super) unsafe extern "C" fn composer_set_keys(context: *mut c_void, json: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "composer", &["discord:interface"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(json) = long_text(json, protoncord_phoenix_api::MAX_COMPOSER_KEYS_JSON) else { return INVALID_ARGUMENT };
        let owner = context.generation.id();
        let status = crate::fields::set_keys(owner, &context.id, json);
        if !context.generation.is_active() {
            crate::fields::revoke(owner);
            return INVALID_STATE;
        }
        status
    })
}

pub(super) unsafe extern "C" fn composer_edit(context: *mut c_void, json: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, "composer", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(json) = long_text(json, protoncord_phoenix_api::MAX_COMPOSER_EDIT) else { return INVALID_ARGUMENT };
        if !super::system::clicked(context) {
            return DENIED;
        }
        crate::fields::edit(json)
    })
}

pub(super) unsafe extern "C" fn composer_read(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_context, _guard) = match permitted(context, "composer", &["messages:rewrite"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let json = crate::fields::state();
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&json)) };
        OK
    })
}
