use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use rustyline_async::{Readline, ReadlineEvent, SharedWriter};
use serde_json::Value;
use std::io::{Error, ErrorKind, Read, Write};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc;

enum State {
    Status,
    Login,
}

struct Connection {
    stream: TcpStream,
    threshold: Option<usize>,
}

// Writes into buffer a value as VarInt
fn write_var_int(buf: &mut Vec<u8>, value: u32) {
    let mut v: u32 = value as u32;
    while (v & !0x7F) != 0 {
        buf.push(((v & 0x7F) | 0x80) as u8);
        v = v >> 7;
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

        v = v | (((b[0] & 0x7F) as u32) << pos);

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

        v = v | (((b[0] & 0x7F) as u32) << pos);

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
async fn login(ip: &str, port: &str, user: &str) -> std::io::Result<Connection> {
    // Treat constraints
    if user.len() > 16 {
        return Err(Error::new(ErrorKind::InvalidData, "Username is too long!"));
    }

    let mut stream = handshake(ip, port, State::Login).await?;

    // Send "Login Start" packet with the player Username
    let mut login_start_packet: Vec<u8> = vec![0x00];
    write_string(&mut login_start_packet, &user);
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
            0x02 => return Ok(Connection { stream, threshold }),
            0x01 => {
                return Err(Error::other(
                    "Online Mode / Cracked Accounts are not supported!",
                ));
            }
            0x00 => {
                let reason = String::from_utf8_lossy(data);
                return Err(Error::other(format!("kicked: {reason}")));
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
) -> std::io::Result<()> {
    let mut data = payload.as_slice();

    match read_var_int(&mut data)? {
        // Handle keep-alive packets
        // Send back to the server the received ID
        0x21 => {
            let mut answer = vec![0x0F as u8];
            answer.extend_from_slice(data);
            send_packet(wr, &answer, threshold).await?;
        }

        // Client is disconnected by the server
        0x1A => {
            let reason = read_string(&mut data)?;
            return Err(Error::other(format!("kicked: {reason}")));
        }

        // Client receives and prints chat from server
        0x0F => {
            let chat = read_string(&mut data)?;
            let mut out: String = String::new();
            render_chat(&serde_json::from_str(chat.as_str())?, &mut out);
            out.push('\n');
            sw.write_all(out.as_bytes())?;
        }

        _ => {}
    }

    Ok(())
}

// Renders chat recursively received as a JSON
fn render_chat(chat: &Value, out: &mut String) {
    match chat {
        Value::String(str) => out.push_str(str),
        Value::Array(values) => {
            for value in values {
                render_chat(value, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                // Found chat text; add it
                out.push_str(text);
            }
            if let Some(translation) = map.get("translate").and_then(Value::as_str) {
                print!("[{translation}]");
                if let Some(args) = map.get("with").and_then(Value::as_array) {
                    for arg in args {
                        out.push(' ');
                        render_chat(arg, out);
                    }
                }
            }
            if let Some(extra) = map.get("extra") {
                // Text may be in the "extra" : values object
                render_chat(extra, out);
            }
        }
        // Ignore the rest of Value types
        _ => {}
    }
}

// Handles Play State between the client and the server asynchronously
async fn play(conn: Connection) -> std::io::Result<()> {
    println!("Entered play state!");

    let Connection { stream, threshold } = conn;
    let (mut rd, mut wr) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<std::io::Result<Vec<u8>>>(64);

    let (mut rl, mut sw) = Readline::new(String::from(">> ")).map_err(std::io::Error::other)?;
    rl.should_print_line_on(false, true);

    // Create another Task that receives packets from the server (so it is cancel-safe)
    tokio::spawn(async move {
        loop {
            let packet = read_packet(&mut rd, threshold).await;
            let failed = packet.is_err();

            if tx.send(packet).await.is_err() || failed {
                break;
            }
        }
    });

    // Handle received packets and serverbound chat message input
    loop {
        tokio::select! {
            packet = rx.recv() => match packet {
                Some(p) => handle_packet(p?, &mut wr, threshold, &mut sw).await?,
                None => return Ok(()),
            },
            event = rl.readline() => match event {
                Ok(ReadlineEvent::Line(line)) => {
                    let mut payload: Vec<u8> = vec![0x03];
                    write_string(&mut payload, line.as_str());
                    send_packet(&mut wr, &payload, threshold).await?;
                }
                _ => break, // Eof, Interrupt (Ctrl + C) or error
            }
        }
    }

    drop(rl);
    println!("Exited play state!");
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

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let ip = "mc.gamster.org";
    let port = "25565";
    let status = status_request(ip, port).await?;

    let img_path = "loaded_server_icon.png";
    get_icon(&status, img_path)?;

    println!("Version: {}", status["version"]["name"]);
    println!(
        "Players: {}/{}",
        status["players"]["online"], status["players"]["max"]
    );

    //print_chat(&status);
    println!("MOTD: {}", status["description"]);

    let connection: Connection = login(ip, port, "absafds").await?;

    play(connection).await?;

    Ok(())
}
