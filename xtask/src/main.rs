//! `cargo xtask <command>`: builds, installs and tests ProtonCord.

mod drag;
mod backdrop;
mod catalogue;
mod clipboard;
mod code;
mod e2e;
mod files;
mod headless;
mod install;
mod live;
mod looks;
mod mcp;
mod pages;
mod phoenix;
mod release;
mod screen;
mod setup;
mod smoke;
mod theme_editor;
mod themes;
mod uia;

use std::process::ExitCode;

const USAGE: &str = "\
Usage: cargo xtask <command>

  test                 Run every unit and protocol test
  install              Install this build: the runtime, the bundled plugins and
                       the route that starts it with Discord
  uninstall            Remove the route and the runtime; plugins and themes stay
  package              Make target\\dist\\ProtonnCord-Setup.exe, the setup program
                       users run
  plugin <name>        Build native/plugins/<name> into the plugins folder; a
                       running ProtonnCord reloads it
  plugin-state <id> <on|off>  Change an installed plugin switch
  release-key          Make the key releases are signed with, once, and write its
                       public half to release.pub
  release              Package the setup program and sign update.json for it
  setup-check          Package the setup program and check it in a folder of its
                       own: its dialogs, and that it changes nothing unasked
  smoke                Start a separate Phoenix and check startup and hot swaps
  e2e                  Drive a separate Phoenix's settings UI and check it
  update-check         Offer a separate Phoenix a newer release of the test's own
                       and check that it is fetched and offered in settings
  shots                Capture the ProtonnCord settings pages of a separate Phoenix
  pages [plugin...]    Capture the page of every bundled plugin, or of those, on
                       a separate Phoenix, for looking at; sends nothing
  without [feature...] Start every bundled plugin on a separate Phoenix that lacks
                       those features of the host's, or all of them, and check
                       that each still runs
  backdrop             Check theme background images and GIFs on a separate Phoenix
  looks                Check theme colours, bases and saturation on a separate Phoenix
  themes [theme...]    Capture every kind of surface under each bundled theme on a
                       separate Phoenix, for looking at; sends nothing
  themes keys          Check radius, shadows and text-size on a separate Phoenix
  theme-editor         Make, change, copy, remove and import themes with the
                       Themes page and its editor on a separate Phoenix
  live-messaging       Send, read back and decrypt an encrypted text and file
                       in the @Protonn test DM only
  live-image           Click a decrypted image in the @Protonn test DM and check
                       that the media viewer opens; sends nothing
  live-edit            Edit an encrypted message in the @Protonn test DM with
                       Phoenix's own editor and check what was saved
  live-attach          Send a line, a text file and an image in the protected
                       @Protonn test DM from Phoenix's composer and check each
                       arrived sealed
  live-forward         Forward a message and a message with a file into the
                       protected @Protonn test DM and check each arrived as an
                       encrypted copy
  live-reply           Reply to an encrypted message in the @Protonn test DM and
                       check the reply's header and Copy Text show its text
                       once it is opened, and only then
  live-menu           Open Secure Messaging's menu from the lock in the @Protonn
                       test DM: a dialog over the dimmed window that keeps the
                       mouse from what is under it, and scrolls; sends nothing
  live-translate       Pick languages in Translate's menu, send and translate in the @Protonn test DM
  live-mcp             Drive DiscordMCP's tool server as an AI tool would, in the @Protonn test DM
  live-open [plugin..] Open the @Protonn test DM with only those bundled plugins on, and
                       say whether its messages loaded; sends nothing
  live-soak [lines]    Send lines (12) in the @Protonn test DM with no plugin on; fails
                       if Discord answered any request 401
  startup-time [runs]  Compare Phoenix's window time with and without ProtonnCord
  memory [plugin...]   Compare Phoenix's memory with and without ProtonnCord and
                       those bundled plugins (`all` for every one), and list
                       what each plugin's own process uses
  plugin-check <name>  Run native/plugins/<name> alone, approved and on, in a
                       separate Phoenix and check its log (<name>:<check> for
                       a further check of it)
  test-sign-in         Open the Discord the tests use, to sign in to it once
  run <seconds> [plugin=<name> ...] [NAME=value ...]
                       Start a separate Phoenix with those bundled plugins on and
                       that environment for a while

Tests run a separate Phoenix on a desktop of its own that is never shown:
nothing appears on your screen, and your mouse and keyboard are never used.
Set PROTONCORD_TEST_VISIBLE=1 to watch a test on your own desktop instead.
They never use your Discord's sign-in, but one of their own: see test-sign-in.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // These start a Phoenix: they run where the user never sees it.
    let starts_phoenix = matches!(
        args.first().copied(),
        Some(
            "smoke" | "setup-check" | "e2e" | "update-check" | "shots" | "pages" | "without" | "backdrop" | "looks" | "themes" | "theme-editor" | "live-messaging" | "live-image" | "live-edit" | "live-attach" | "live-forward" | "live-reply" | "live-menu" | "live-translate" | "live-mcp" | "live-open" | "live-drop" | "live-soak" | "startup-time" | "memory" | "plugin-check" | "run"
        )
    );
    if starts_phoenix && let Some(result) = headless::rerun() {
        return match result {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let result = match args.as_slice() {
        ["test"] => files::test(),
        ["install"] => install::install(),
        ["uninstall"] => install::uninstall(),
        ["package"] => install::package().map(drop),
        ["release-key"] => release::key(),
        ["release"] => release::release(),
        ["plugin", name] => install::plugin(name),
        ["plugin-state", id, "on"] => files::home()
            .and_then(|home| phoenix::set_enabled(&home.join("plugins").join(id), true)),
        ["plugin-state", id, "off"] => files::home()
            .and_then(|home| phoenix::set_enabled(&home.join("plugins").join(id), false)),
        ["setup-check"] => setup::check(),
        ["smoke"] => smoke::run(),
        ["live-messaging"] => live::run(),
        ["live-image"] => live::image(),
        ["live-edit"] => live::edit(),
        ["live-attach"] => live::attach(),
        ["live-forward"] => live::forward(),
        ["live-reply"] => live::reply(),
        ["live-menu"] => live::menu(),
        ["live-translate"] => live::translate(),
        ["live-mcp"] => live::mcp(),
        ["live-open", plugins @ ..] => live::open(plugins),
        ["live-drop", plugins @ ..] => live::drop_file(plugins),
        ["live-soak"] => live::soak(12),
        ["live-soak", count] => count.parse().map_err(|_| "live-soak takes a number of lines".to_owned()).and_then(live::soak),
        ["e2e"] => e2e::run(),
        ["update-check"] => e2e::update(),
        ["shots"] => e2e::shots(),
        ["pages", only @ ..] => pages::run(only),
        ["without", features @ ..] => pages::without(features),
        ["backdrop"] => backdrop::run(),
        ["looks"] => looks::run(),
        ["themes", only @ ..] => themes::run(only),
        ["theme-editor"] => theme_editor::run(),
        ["plugin-check", name] => catalogue::plugin_check(name),
        ["test-sign-in"] => phoenix::sign_in(),
        ["run", seconds, environment @ ..] => catalogue::run(seconds, environment),
        ["memory", plugins @ ..] => smoke::memory(plugins),
        ["startup-time"] => smoke::startup_time(5),
        ["startup-time", runs] => runs
            .parse()
            .map_err(|_| format!("not a number of runs: {runs}"))
            .and_then(smoke::startup_time),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
