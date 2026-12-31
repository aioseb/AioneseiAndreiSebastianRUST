use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use rustyline_async::{Readline, ReadlineEvent, SharedWriter};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Read, Write};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc;

enum State {
    Status,
    Login,
}

const STYLES: [&str; 6] = [
    "color",
    "bold",
    "italic",
    "underlined",
    "strikethrough",
    "obfuscated",
];

struct Connection {
    stream: TcpStream,
    threshold: Option<usize>,
}

// Writes into buffer a value as VarInt
fn write_var_int(buf: &mut Vec<u8>, value: u32) {
    let mut v: u32 = value;
    while (v & !0x7F) != 0 {
        buf.push(((v & 0x7F) | 0x80) as u8);
        v >>= 7;
    }
    buf.push(v as u8);
}

// Writes into buffer some string
fn write_string(buf: &mut Vec<u8>, text: &str) {
    write_var_int(buf, text.len() as u32);
    buf.extend_from_slice(text.as_bytes());
}

// Reads a VarInt from a slice
fn read_var_int(stream: &mut impl Read) -> std::io::Result<u32> {
    let mut v: u32 = 0;

    for pos in (0..32).step_by(7) {
        let mut b: [u8; 1] = [0u8];
        stream.read_exact(&mut b)?;

        v |= ((b[0] & 0x7F) as u32) << pos;

        if (b[0] & 0x80) == 0 {
            return Ok(v);
        }
    }

    Err(std::io::ErrorKind::InvalidData.into())
}

// Reads a VarInt asynchronously
async fn read_var_int_async(stream: &mut (impl AsyncReadExt + Unpin)) -> std::io::Result<u32> {
    let mut v: u32 = 0;

    for pos in (0..32).step_by(7) {
        let mut b: [u8; 1] = [0u8];
        stream.read_exact(&mut b).await?;

        v |= ((b[0] & 0x7F) as u32) << pos;

        if (b[0] & 0x80) == 0 {
            return Ok(v);
        }
    }

    Err(std::io::ErrorKind::InvalidData.into())
}

// Reads String from a slice
fn read_string(stream: &mut impl Read) -> std::io::Result<String> {
    let len = read_var_int(stream)? as usize;
    let mut text: Vec<u8> = vec![0u8; len];
    stream.read_exact(&mut text)?;

    String::from_utf8(text).map_err(std::io::Error::other)
}

// Reads a buffer of size 'len' from a Read
fn read_bytes(stream: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

// Read payload from a packet
async fn read_packet(
    stream: &mut (impl AsyncReadExt + Unpin),
    threshold: Option<usize>,
) -> std::io::Result<Vec<u8>> {
    let len: usize = read_var_int_async(stream).await? as usize;
    let mut frame: Vec<u8> = vec![0u8; len];
    stream.read_exact(&mut frame).await?;

    // Data is already considered uncompressed
    // (uncompressed len is already missing)
    if threshold.is_none() {
        return Ok(frame);
    }

    // Check uncompressed data length (if it is 0, then it is already uncompressed)
    let mut data = frame.as_slice();
    if read_var_int(&mut data)? == 0 {
        return Ok(data.to_vec());
    }

    // If compression is set, both the packet ID and data are both compressed
    let mut payload = Vec::new();
    ZlibDecoder::new(data).read_to_end(&mut payload)?;
    Ok(payload)
}

// Sends a packet over the given stream
async fn send_packet(
    stream: &mut (impl AsyncWriteExt + Unpin),
    payload: &Vec<u8>,
    threshold: Option<usize>,
) -> std::io::Result<()> {
    let mut frame: Vec<u8> = Vec::new();

    match threshold {
        None => frame.extend(payload), // Send uncompressed
        Some(t) if payload.len() < t => {
            write_var_int(&mut frame, 0);
            frame.extend(payload); // Bellow threshold; send uncompressed
        }
        Some(_) => {
            write_var_int(&mut frame, payload.len() as u32);
            let mut encoder = ZlibEncoder::new(frame, Compression::default());
            encoder.write_all(payload)?;
            frame = encoder.finish()?; // Send compressed
        }
    }

    let packet: Vec<u8> = build_packet(frame);
    stream.write_all(&packet).await?;

    Ok(())
}

// Reads payload data into a Vec<u8>
fn read_payload_data(payload: &Vec<u8>) -> std::io::Result<Vec<u8>> {
    let mut temp_payload: &[u8] = payload.as_slice();
    read_var_int(&mut temp_payload)?; // Skip packet ID
    let payload_len = read_var_int(&mut temp_payload)?;
    let payload_bytes = read_bytes(&mut temp_payload, payload_len as usize)?;

    Ok(payload_bytes)
}

// Build a packet to be sent over TCP (it is just prefixed with its length)
fn build_packet(payload: Vec<u8>) -> Vec<u8> {
    let mut packet: Vec<u8> = Vec::new();
    write_var_int(&mut packet, payload.len() as u32);
    packet.extend(payload);

    packet
}

// Builds Handshake buffer with given intent (Status, Login)
fn build_handshake(ip: &str, port: &str, state: State) -> std::io::Result<Vec<u8>> {
    let uport: u16 = port.parse().map_err(std::io::Error::other)?;

    // Set to the given State
    let next_state = match state {
        State::Status => 1,
        State::Login => 2,
    };

    let mut handshake: Vec<u8> = vec![0x00]; // Handshake ID
    write_var_int(&mut handshake, 758); // 1.18.2's protocol version
    write_string(&mut handshake, ip); // IP Address
    handshake.extend_from_slice(&uport.to_be_bytes());
    write_var_int(&mut handshake, next_state as u32); // Set to Status Mode

    Ok(handshake)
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
async fn login(addr: &str, user: &str) -> std::io::Result<Connection> {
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

// Maps legacy codes to ANSI format
// On reset it switches to default format
fn legacy_code_to_ansi(code: char) -> String {
    match code.to_ascii_lowercase() {
        // Color codes (every color code resets format)
        '0' => String::from("\x1b[0;30m"), // Black
        '1' => String::from("\x1b[0;34m"), // Dark blue
        '2' => String::from("\x1b[0;32m"), // Dark green
        '3' => String::from("\x1b[0;36m"), // Dark aqua
        '4' => String::from("\x1b[0;31m"), // Dark red
        '5' => String::from("\x1b[0;35m"), // Dark purple
        '6' => String::from("\x1b[0;33m"), // Gold
        '7' => String::from("\x1b[0;37m"), // Gray
        '8' => String::from("\x1b[0;90m"), // Dark gray
        '9' => String::from("\x1b[0;94m"), // Blue
        'a' => String::from("\x1b[0;92m"), // Green
        'b' => String::from("\x1b[0;96m"), // Aqua
        'c' => String::from("\x1b[0;91m"), // Red
        'd' => String::from("\x1b[0;95m"), // Light purple
        'e' => String::from("\x1b[0;93m"), // Yellow
        'f' => String::from("\x1b[0;97m"), // White

        // Format codes
        'k' => String::from("\x1b[5m"), // Blink
        'l' => String::from("\x1b[1m"), // Bold
        'm' => String::from("\x1b[9m"), // Strikethrough
        'n' => String::from("\x1b[4m"), // Underline
        'o' => String::from("\x1b[3m"), // Italic
        'r' => String::from("\x1b[0m"), // Reset

        // Ignore unknown codes
        _ => String::new(),
    }
}

// Parses #RRGGBB
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

// Maps JSON predefined colors and hex to ANSI
fn color_to_ansi(color: &str) -> String {
    match color {
        "black" => String::from("\x1b[30m"),
        "dark_blue" => String::from("\x1b[34m"),
        "dark_green" => String::from("\x1b[32m"),
        "dark_aqua" => String::from("\x1b[36m"),
        "dark_red" => String::from("\x1b[31m"),
        "dark_purple" => String::from("\x1b[35m"),
        "gold" => String::from("\x1b[33m"),
        "gray" => String::from("\x1b[37m"),
        "dark_gray" => String::from("\x1b[90m"),
        "blue" => String::from("\x1b[94m"),
        "green" => String::from("\x1b[92m"),
        "aqua" => String::from("\x1b[96m"),
        "red" => String::from("\x1b[91m"),
        "light_purple" => String::from("\x1b[95m"),
        "yellow" => String::from("\x1b[93m"),
        "white" => String::from("\x1b[97m"),
        _ => match parse_hex(color) {
            Some((r, g, b)) => format!("\x1b[38;2;{r};{g};{b}m"),
            None => String::new(), // unknown color
        },
    }
}

// Maps JSON styles to ANSI
fn style_to_ansi(style: &str) -> String {
    match style {
        "bold" => String::from("\x1b[1m"),
        "italic" => String::from("\x1b[3m"),
        "underlined" => String::from("\x1b[4m"),
        "strikethrough" => String::from("\x1b[9m"),
        "obfuscated" => String::from("\x1b[5m"),
        "reset" => String::from("\x1b[0m"),
        _ => String::from(""),
    }
}

// Turns legacy color code text into ANSI format
// Default color is also passed
fn legacy_to_ansi(text: &str, base: &str) -> String {
    let mut out: String = String::new();
    let mut parts = text.split('§');

    // Skip the first part, the one without legacy code
    out.push_str(parts.next().unwrap_or(""));

    // In legacy code, every '§' is followed by a character which describes the format.
    // So, every part is preceded by one single character
    for part in parts {
        // If code cannot be retrieved, reset the format
        let code: char = part.chars().next().unwrap_or('r');
        if code.eq_ignore_ascii_case(&'r') {
            out.push_str(base);
        } else {
            out.push_str(&legacy_code_to_ansi(code));
        }
        out.push_str(part.get(code.len_utf8()..).unwrap_or(""));
    }

    // Reset format
    out.push_str(legacy_code_to_ansi('r').as_str());
    out
}

// Handles %s and %N$s
fn fill(mut t: &str, args: &[String], style: &Value, out: &mut String) {
    let mut next = 0;
    while let Some((before, after)) = t.split_once('%') {
        push_styled(before, style, out);
        let index;
        if let Some(rest) = after.strip_prefix('s') {
            (index, t) = (next, rest);
            next += 1;
        } else if let Some((Ok(n), rest)) =
            after.split_once("$s").map(|(n, r)| (n.parse::<usize>(), r))
        {
            (index, t) = (n.saturating_sub(1), rest);
        } else if let Some(rest) = after.strip_prefix('%') {
            push_styled("%", style, out);
            t = rest;
            continue; // no argument for %%
        } else {
            push_styled("%", style, out);
            t = after;
            continue;
        }
        if let Some(arg) = args.get(index) {
            out.push_str(arg);
        }
    }
    push_styled(t, style, out);
}

// Renders received JSON and outputs text in ANSI format
// Supports legacy code format and modern JSON format at the same time
fn render(value: &Value, parent: &Value, out: &mut String) {
    let mut style: Value = parent.clone();
    for key in STYLES {
        if let Some(v) = value.get(key) {
            style[key] = v.clone();
        }
    }

    match value {
        Value::String(text) => push_styled(text, &style, out),
        Value::Array(values) => {
            // The first object in an array is the parent for the other elements in the array
            if let Some((first, rest)) = values.split_first() {
                render(first, parent, out);

                let mut base = parent.clone();
                for key in STYLES {
                    if let Some(v) = first.get(key) {
                        base[key] = v.clone();
                    }
                }

                // Render the rest of the components
                for child in rest {
                    render(child, &base, out);
                }
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                // Found chat text; add it
                push_styled(text, &style, out);
            }
            if let Some(key) = map.get("translate").and_then(Value::as_str) {
                // Extract translation from a JSON file
                // (as of now only English US is supported)
                let text = std::fs::read_to_string("languages/en_US.json").unwrap_or("".into());
                let v: Value = serde_json::from_str(&text).unwrap_or("".into());

                // Extract args from the "with" field
                let mut args = Vec::new();
                if let Some(with) = map.get("with").and_then(Value::as_array) {
                    for a in with {
                        let mut s = String::new();
                        render(a, &style, &mut s);
                        args.push(s);
                    }
                }

                // Translate given key; otherwise print the key explicitly
                match v.get(key).and_then(Value::as_str) {
                    Some(t) => fill(t, &args, &style, out),
                    None => {
                        push_styled(&format!("[{key}] "), &style, out);
                        out.push_str(&args.join(" "));
                    }
                }
            }
            if let Some(extra) = map.get("extra").and_then(Value::as_array) {
                // Text may be in the "extra" : values object
                for child in extra {
                    render(child, &style, out);
                }
            }
        }
        // Ignore the rest of Value types
        _ => {}
    }
}

// Pushes into 'out' ANSI formatted text
fn push_styled(text: &str, style: &Value, out: &mut String) {
    let mut base = String::from("\x1b[0m");
    if let Some(color) = style["color"].as_str() {
        base.push_str(&color_to_ansi(color));
    }

    for key in &STYLES[1..] {
        if style[*key].as_bool() == Some(true) {
            base.push_str(&style_to_ansi(key));
        }
    }

    out.push_str(&base);
    out.push_str(&legacy_to_ansi(text, &base));
    out.push_str("\x1b[0m");
}

// Handles Play State between the client and the server asynchronously
async fn play(conn: Connection, rl: &mut Readline, sw: &mut SharedWriter) -> std::io::Result<bool> {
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
fn address(addr: &str) -> (&str, &str) {
    let (host, port) = addr.split_once(':').unwrap_or((addr, "25565"));
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    (host, port)
}

// Prints server status and download server icon
async fn show_status(addr: &str, sw: &mut SharedWriter) -> std::io::Result<()> {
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

#[tokio::main]
async fn main() -> std::io::Result<()> {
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

    // Chat begin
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
