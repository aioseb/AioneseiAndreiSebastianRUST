use base64::{Engine, engine::general_purpose::STANDARD};
use rustyline_async::{Readline, ReadlineEvent, SharedWriter};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Read, Write};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc;

use crate::chat::render;
use crate::protocol::*;

pub struct Connection {
    stream: TcpStream,
    threshold: Option<usize>,
}

// Initiates a Handshake with a Minecraft server
// Returns TCP Connection Stream upon success
async fn handshake(ip: &str, port: &str, state: State) -> std::io::Result<TcpStream> {
    let handshake: Vec<u8> = build_handshake(ip, port, state)?;

    // Establish connection and handshake with the given Status
    let mut stream = TcpStream::connect(format!("{ip}:{port}")).await?;
    send_packet(&mut stream, &handshake, None).await?;

    Ok(stream)
}

// Request status from a Minecraft Server
// Returns a JSON with server status
async fn status_request(ip: &str, port: &str) -> std::io::Result<serde_json::Value> {
    let mut stream = handshake(ip, port, State::Status).await?;

    // Request server status
    let status_packet: Vec<u8> = vec![0x00];
    send_packet(&mut stream, &status_packet, None).await?;
    let response_payload: Vec<u8> = read_packet(&mut stream, None).await?;
    let response_data: Vec<u8> = read_payload_data(&response_payload)?;

    // Read response
    let json_string: String = String::from_utf8(response_data).map_err(std::io::Error::other)?;
    let json: serde_json::Value = serde_json::from_str(&json_string)?;

    Ok(json)
}

// Login to a Minecraft server with an Username
// If succesful, returns a Connection struct

// Since this client works only for "offline-mode" servers (i.e. local and cracked)
// we may skip the Encryption Protocol and jump straight to the last few steps
pub async fn login(addr: &str, user: &str) -> std::io::Result<Connection> {
    // Treat constraints
    if user.len() > 16 {
        return Err(Error::new(ErrorKind::InvalidData, "Username is too long!"));
    }

    let (ip, port) = address(addr);
    let mut stream = handshake(ip, port, State::Login).await?;

    // Send "Login Start" packet with the player Username
    let mut login_start_packet: Vec<u8> = vec![0x00];
    write_string(&mut login_start_packet, user);
    send_packet(&mut stream, &login_start_packet, None).await?;

    // Receive (optional) "Set Compression" packet from server
    let mut threshold = None;

    // Handle incoming packets
    loop {
        let payload = read_packet(&mut stream, threshold).await?;
        let mut data = payload.as_slice();
        match read_var_int(&mut data)? {
            0x03 => {
                let value = read_var_int(&mut data)? as i32;
                threshold = usize::try_from(value).ok(); // negative = off
            }
            // Loginc succesful
            0x02 => return Ok(Connection { stream, threshold }),
            0x01 => {
                return Err(Error::other(
                    "Online Mode / Cracked Accounts are not supported!",
                ));
            }
            0x00 => {
                let reason = read_string(&mut data)?;
                let value = serde_json::from_str(&reason)?;
                let mut out = String::new();
                render(&value, &json!({}), &mut out);
                return Err(Error::other(format!("kicked:\n {out}")));
            }
            id => return Err(Error::other(format!("unexpected packet {id:#04x}"))),
        }
    }
}

// Handles clientbound packets
async fn handle_packet(
    payload: Vec<u8>,
    wr: &mut OwnedWriteHalf,
    threshold: Option<usize>,
    sw: &mut SharedWriter,
    players: &mut HashMap<[u8; 16], String>,
) -> std::io::Result<()> {
    let mut data = payload.as_slice();

    match read_var_int(&mut data)? {
        // Handle keep-alive packets
        // Send back to the server the received ID
        0x21 => {
            let mut answer = vec![0x0F_u8];
            answer.extend_from_slice(data);
            send_packet(wr, &answer, threshold).await?;
        }

        // Client is disconnected by the server
        0x1A => {
            let reason = read_string(&mut data)?;
            let value = serde_json::from_str(&reason)?;
            let mut out = String::new();
            render(&value, &json!({}), &mut out);
            return Err(Error::other(format!("kicked:\n {out}")));
        }

        // Client receives and prints chat from server
        0x0F => {
            let chat = read_string(&mut data)?;
            let mut out: String = String::new();
            render(&serde_json::from_str(chat.as_str())?, &json!({}), &mut out);
            out.push('\n');
            sw.write_all(out.as_bytes())?;
        }

        // Client receives a Player Info packet
        0x36 => handle_player_info(data, players)?,
        _ => {}
    }

    Ok(())
}

// Handles Play State between the client and the server asynchronously
pub async fn play(
    conn: Connection,
    rl: &mut Readline,
    sw: &mut SharedWriter,
) -> std::io::Result<bool> {
    let Connection { stream, threshold } = conn;
    let (mut rd, mut wr) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<std::io::Result<Vec<u8>>>(64);
    let mut players = HashMap::<[u8; 16], String>::new();
    let mut quit = false;

    // Create another Task that receives packets from the server (so it is cancel-safe)
    let reader = tokio::spawn(async move {
        loop {
            let packet = read_packet(&mut rd, threshold).await;
            let failed = packet.is_err();

            if tx.send(packet).await.is_err() || failed {
                break;
            }
        }
    });

    writeln!(sw, "\x1b[92;1mEntered play state!\x1b[0m")?;

    // Handle received packets and serverbound chat message input
    loop {
        tokio::select! {
            packet = rx.recv() => match packet {
                Some(p) => handle_packet(p?, &mut wr, threshold, sw, &mut players).await?,
                None => break,
            },
            event = rl.readline() => {
                let Ok(ReadlineEvent::Line(line)) = event else { quit = true; break };
                match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                    [] => {}
                    ["#list"] => {
                        let names: Vec<&str> = players.values().map(String::as_str).collect();
                        writeln!(sw, "[Local] Players Online ({}): {}", names.len(), names.join(", "))?;
                    }
                    ["#status", rest @ ..] => show_status(rest.first().copied().unwrap_or(""), sw).await?,
                    ["#disconnect"] => break,
                    ["#quit"] => { quit = true; break }
                    [cmd, ..] if cmd.starts_with('#') => writeln!(sw, "\x1b[91;1mUnknown command: {cmd}\x1b[0m")?,
                    // For things that are not commands, send them as chat messages
                    _ => {
                        if line.chars().count() > 256 {
                            writeln!(sw, "\x1b[91;1mMessage is too long!\x1b[0m")?
                        }
                        else {
                            let mut payload = vec![0x03];
                            write_string(&mut payload, &line);
                            send_packet(&mut wr, &payload, threshold).await?;
                        }
                    }
                }
            }
        }
    }

    writeln!(sw, "\x1b[91;1mExited play state!\x1b[0m")?;
    reader.abort();
    Ok(quit)
}

// Adds/Removes currently online players from a list
fn handle_player_info(
    mut data: &[u8],
    players: &mut HashMap<[u8; 16], String>,
) -> std::io::Result<()> {
    let action = read_var_int(&mut data)?;
    let player_count = read_var_int(&mut data)?;

    for _ in 0..player_count {
        let mut uuid = [0u8; 16];
        Read::read_exact(&mut data, &mut uuid)?; // UUID

        match action {
            // Add players
            0 => {
                let player_name = read_string(&mut data)?; // Name

                let prop_count = read_var_int(&mut data)?; // Number of properties (Skin)  
                for _ in 0..prop_count {
                    read_string(&mut data)?; // Name
                    read_string(&mut data)?; // Value

                    if read_bytes(&mut data, 1)? == [0x01] {
                        read_string(&mut data)?; // Signature (read if Is Signed is true)
                    }
                }

                read_var_int(&mut data)?; // Gamemode
                read_var_int(&mut data)?; // Ping

                if read_bytes(&mut data, 1)? == [0x01] {
                    read_string(&mut data)?; // Display name (read if Has Display Name is)
                }

                players.insert(uuid, player_name);
            }

            // Remove players
            4 => {
                players.remove(&uuid);
            }

            // Other actions do not affect player list
            _ => return Ok(()),
        }
    }

    Ok(())
}

// Extract minecraft server icon from its JSON status
// and save it to the given path
fn get_icon(status: &serde_json::Value, path: &str) -> std::io::Result<()> {
    if let Some(icon) = status["favicon"].as_str() {
        let b64 = icon.trim_start_matches("data:image/png;base64,");
        let png = STANDARD.decode(b64).map_err(std::io::Error::other)?;
        std::fs::write(path, png)?;
    }

    Ok(())
}

// Extracts IP and PORT from a string with the following format: <ip_addr>:<port>
// Default address and port are: 127.0.0.1 and 25565
pub fn address(addr: &str) -> (&str, &str) {
    let (host, port) = addr.split_once(':').unwrap_or((addr, "25565"));
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    (host, port)
}

// Prints server status and download server icon
pub async fn show_status(addr: &str, sw: &mut SharedWriter) -> std::io::Result<()> {
    let (ip, port) = address(addr);

    match tokio::time::timeout(Duration::from_secs(5), status_request(ip, port)).await {
        Ok(Ok(status)) => {
            let img_path = "loaded_server_icon.png";

            if let Err(e) = get_icon(&status, img_path) {
                writeln!(sw, "\x1b[91mCould not save icon: {e}\x1b[0m")?;
            }

            writeln!(
                sw,
                "Version: {}",
                status["version"]["name"].as_str().unwrap_or("Unknown")
            )?;
            writeln!(
                sw,
                "Players: {}/{}",
                status["players"]["online"], status["players"]["max"]
            )?;

            let motd = status["description"].clone();
            let mut out: String = String::new();
            render(&motd, &json!({}), &mut out);
            writeln!(sw, "Description:\n{}", out)?;
        }

        Ok(Err(e)) => writeln!(sw, "status failed: {}", e)?,
        Err(_) => writeln!(sw, "status request timed out")?,
    }

    Ok(())
}
