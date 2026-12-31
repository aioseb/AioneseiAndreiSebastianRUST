use rustyline_async::{Readline, ReadlineEvent};
use std::io::Write;
use std::time::Duration;

mod chat;
mod client;
mod protocol;

use client::{address, login, play, show_status};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    // Display initial message
    let (mut rl, mut sw) = Readline::new(String::from(">> ")).map_err(std::io::Error::other)?;
    rl.should_print_line_on(false, true);
    writeln!(
        sw,
        " \x1b[93;1m* \x1b[38;2;127;255;0m--< Welcome to mclient! >-- \x1b[93m* \x1b[0m "
    )?;
    writeln!(
        sw,
        "\x1b[93;1m#status \x1b[96m[host]\x1b[0m : outputs server status and loads its icon as 'loaded_server_icon.png'"
    )?;
    writeln!(
        sw,
        "\x1b[93;1m#connect \x1b[96m<user> [host]\x1b[0m : connect to a Minecraft server as 'user'"
    )?;
    writeln!(
        sw,
        "\x1b[93;1m#list\x1b[0m : prints currently online players (works while you are in the server only)"
    )?;
    writeln!(
        sw,
        "\x1b[93;1m#disconnect\x1b[0m : disconnect from the server"
    )?;
    writeln!(sw, "\x1b[93;1m#quit\x1b[0m : exits the client")?;
    writeln!(
        sw,
        "\x1b[96;1m[host]\x1b[0m : <ip_addr>:<port> (default is 127.0.0.1:25565)"
    )?;
    writeln!(sw, "\x1b[96;1m<user>\x1b[0m : <player_name>")?;

    // Minecraft CLient CLI Begin
    while let Ok(ReadlineEvent::Line(line)) = rl.readline().await {
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => {}
            ["#status", rest @ ..] => {
                show_status(rest.first().copied().unwrap_or(""), &mut sw).await?
            }
            ["#connect", user, rest @ ..] => {
                let addr = rest.first().copied().unwrap_or("");
                let (ip, port) = address(addr);
                writeln!(
                    sw,
                    "\x1b[94mConnecting as \x1b[96;1m{user}\x1b[0;94m to {ip}:{port} ...\x1b[0m"
                )?;

                match tokio::time::timeout(Duration::from_secs(10), login(addr, user)).await {
                    Ok(Ok(conn)) => {
                        writeln!(
                            sw,
                            "\x1b[92mConnected as \x1b[96;1m{user}\x1b[0;92m to {ip}:{port}!\x1b[0m"
                        )?;
                        match play(conn, &mut rl, &mut sw).await {
                            Ok(true) => break,
                            Ok(false) => writeln!(sw, "\x1b[91;1mDisconnected\x1b[0m")?,
                            Err(e) => writeln!(sw, "\x1b[91;1mDisconnected: {e}\x1b[0m")?,
                        }
                    }
                    Ok(Err(e)) => writeln!(sw, "\x1b[91;1mConnection failed: {e}\x1b[0m")?,
                    Err(_) => writeln!(sw, "\x1b[91;1mConnection timed out\x1b[0m")?,
                }
            }
            ["#quit"] => break,
            _ => writeln!(sw, "\x1b[0;91;1mNot connected or wrong command\x1b[0m")?,
        }
    }

    rl.flush().map_err(std::io::Error::other)?;
    Ok(())
}
