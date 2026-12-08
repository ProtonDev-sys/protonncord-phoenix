//! `protonncord-discord-mcp`: DiscordMCP's tool server, the program an AI
//! tool starts and talks MCP to over its standard input and output.

fn main() {
    let context = protonncord_discord_mcp::Context::standard();
    let output = std::sync::Mutex::new(std::io::stdout());
    protonncord_discord_mcp::serve(std::io::stdin().lock(), &context, &|line| {
        use std::io::Write;
        let mut output = output.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A tool that closed its end has stopped listening: nothing to do.
        let _ = writeln!(output, "{line}");
        let _ = output.flush();
    });
}
