use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{Read, Write};
use std::net::TcpStream;

enum State {
    Status,
    Login,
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

// Reads a buffer of size 'len' from a Read
fn read_bytes(stream: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

// Reads packet data into a Vec<u8> (without packet ID)
fn read_packet_data(stream: &mut impl Read) -> std::io::Result<Vec<u8>> {
    // Read response
    let res_len: u32 = read_var_int(&mut *stream)?;
    let binding = read_bytes(&mut *stream, res_len as usize)?;
    let mut res_payload: &[u8] = &binding.as_slice();

    // Skip packet ID
    read_var_int(&mut res_payload)?;

    let payload_len = read_var_int(&mut res_payload)?;
    let payload_bytes = read_bytes(&mut res_payload, payload_len as usize)?;

    Ok(payload_bytes)
}

// Build a packet to be sent over TCP (it is just prefixed with its length)
fn build_packet(payload: Vec<u8>) -> std::io::Result<Vec<u8>> {
    let mut packet: Vec<u8> = Vec::new();
    write_var_int(&mut packet, payload.len() as u32);
    packet.extend(payload);

    Ok(packet)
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

// Request status from a Minecraft Server
// Returns a JSON with server status
fn status_request(ip: &str, port: &str) -> std::io::Result<serde_json::Value> {
    let handshake: Vec<u8> = build_handshake(ip, port, State::Status)?;
    let packet: Vec<u8> = build_packet(handshake)?;

    // Establish connection and request Status
    let mut stream = TcpStream::connect(format!("{ip}:{port}"))?;
    stream.write_all(&packet)?;
    stream.write_all(&[0x01, 0x00])?;

    // Read response
    let json_string: String =
        String::from_utf8(read_packet_data(&mut stream)?).map_err(std::io::Error::other)?;
    let json: serde_json::Value = serde_json::from_str(&json_string)?;

    Ok(json)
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

fn main() -> std::io::Result<()> {
    let ip = "127.0.0.1";
    let port = "25565";
    let status = status_request(ip, port)?;

    let img_path = "loaded_server_icon.png";
    get_icon(&status, img_path)?;

    println!("Version: {}", status["version"]["name"]);
    println!(
        "Players: {}/{}",
        status["players"]["online"], status["players"]["max"]
    );
    println!("MOTD: {}", status["description"]);

    Ok(())
}
