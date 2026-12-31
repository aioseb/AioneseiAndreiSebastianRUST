use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::io::{Read, Write};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub enum State {
    Status,
    Login,
}

// Writes into buffer a value as VarInt
pub fn write_var_int(buf: &mut Vec<u8>, value: u32) {
    let mut v: u32 = value;
    while (v & !0x7F) != 0 {
        buf.push(((v & 0x7F) | 0x80) as u8);
        v >>= 7;
    }
    buf.push(v as u8);
}

// Writes into buffer some string
pub fn write_string(buf: &mut Vec<u8>, text: &str) {
    write_var_int(buf, text.len() as u32);
    buf.extend_from_slice(text.as_bytes());
}

// Reads a VarInt from a slice
pub fn read_var_int(stream: &mut impl Read) -> std::io::Result<u32> {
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
pub fn read_string(stream: &mut impl Read) -> std::io::Result<String> {
    let len = read_var_int(stream)? as usize;
    let mut text: Vec<u8> = vec![0u8; len];
    stream.read_exact(&mut text)?;

    String::from_utf8(text).map_err(std::io::Error::other)
}

// Reads a buffer of size 'len' from a Read
pub fn read_bytes(stream: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

// Build a packet to be sent over TCP (it is just prefixed with its length)
fn build_packet(payload: Vec<u8>) -> Vec<u8> {
    let mut packet: Vec<u8> = Vec::new();
    write_var_int(&mut packet, payload.len() as u32);
    packet.extend(payload);

    packet
}

// Read payload from a packet
pub async fn read_packet(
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
pub async fn send_packet(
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
pub fn read_payload_data(payload: &Vec<u8>) -> std::io::Result<Vec<u8>> {
    let mut temp_payload: &[u8] = payload.as_slice();
    read_var_int(&mut temp_payload)?; // Skip packet ID
    let payload_len = read_var_int(&mut temp_payload)?;
    let payload_bytes = read_bytes(&mut temp_payload, payload_len as usize)?;

    Ok(payload_bytes)
}

// Builds Handshake buffer with given intent (Status, Login)
pub fn build_handshake(ip: &str, port: &str, state: State) -> std::io::Result<Vec<u8>> {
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
