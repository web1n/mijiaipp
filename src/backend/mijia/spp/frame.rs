use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

pub(crate) const HEAD: u8 = 0x7e;
pub(crate) const TAIL: u8 = 0x7e;
const VERSION: u8 = 0x64;
const HEADER_LEN: usize = 20;
const OVERHEAD: usize = 22;
const AES_ATTRIBUTE_OFFSET: u16 = 5120;
const MULTI_PACKET_ATTRIBUTE_OFFSET: u16 = 8192;

pub(crate) const CHANNEL_DATA_ENCRYPT: u8 = 3;
pub(crate) const CHANNEL_FILE_ENCRYPT: u8 = 4;
pub(crate) const CHANNEL_AUTH: u8 = 0xff;

pub(crate) const INTERACTIVE_REQUEST: u8 = 6;
pub(crate) const INTERACTIVE_RESPONSE: u8 = 7;
pub(crate) const INTERACTIVE_CLIENT_HELLO_DH: u8 = 16;
pub(crate) const INTERACTIVE_SERVER_HELLO_DH: u8 = 17;
pub(crate) const INTERACTIVE_CLIENT_CONFIRM_DH: u8 = 18;
pub(crate) const INTERACTIVE_SERVER_CONFIRM_DH: u8 = 19;

pub(crate) const ENCODING_HEX: u8 = 2;
pub(crate) const ENCODING_JSON: u8 = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Frame {
    pub channel_id: u8,
    pub interactive: u8,
    pub encoding: u8,
    pub arc_msg_sn: u32,
    pub msg_sn: u32,
    pub package_total: u16,
    pub package_num: u16,
    pub body: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(crate) struct FrameParams {
    pub channel_id: u8,
    pub interactive: u8,
    pub encoding: u8,
    pub arc_msg_sn: u32,
    pub msg_sn: u32,
    pub encrypted_attribute: bool,
    pub package_total: u16,
    pub package_num: u16,
}

pub(crate) fn encode(params: FrameParams, body: &[u8]) -> io::Result<Vec<u8>> {
    if body.len() >= 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Printer frame body exceeds 1023 bytes",
        ));
    }
    let mut attribute = body.len() as u16;
    if params.encrypted_attribute {
        attribute = attribute.checked_add(AES_ATTRIBUTE_OFFSET).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Frame attribute overflow")
        })?;
    }
    if params.package_total > 1 {
        attribute = attribute
            .checked_add(MULTI_PACKET_ATTRIBUTE_OFFSET)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Frame attribute overflow")
            })?;
    }

    let mut frame = Vec::with_capacity(OVERHEAD + body.len());
    frame.push(HEAD);
    frame.push(VERSION);
    frame.push(0);
    frame.push(params.channel_id);
    frame.push(params.interactive);
    frame.push(params.encoding);
    frame.extend_from_slice(&params.arc_msg_sn.to_le_bytes());
    frame.extend_from_slice(&params.msg_sn.to_le_bytes());
    frame.extend_from_slice(&params.package_total.to_le_bytes());
    frame.extend_from_slice(&params.package_num.to_le_bytes());
    frame.extend_from_slice(&attribute.to_le_bytes());
    frame.extend_from_slice(body);
    let csum = checksum(&frame);
    frame.push(csum);
    frame.push(TAIL);
    Ok(frame)
}

pub(crate) fn decode(bytes: &[u8]) -> io::Result<Frame> {
    if bytes.len() < OVERHEAD || bytes[0] != HEAD || *bytes.last().unwrap() != TAIL {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid printer frame boundaries",
        ));
    }
    let body_len = body_length(&bytes[..HEADER_LEN]);
    if bytes.len() != OVERHEAD + body_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid printer frame length",
        ));
    }
    let expected = checksum(&bytes[..bytes.len() - 2]);
    if bytes[bytes.len() - 2] != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Printer frame checksum mismatch",
        ));
    }
    Ok(Frame {
        channel_id: bytes[3],
        interactive: bytes[4],
        encoding: bytes[5],
        arc_msg_sn: u32::from_le_bytes(bytes[6..10].try_into().unwrap()),
        msg_sn: u32::from_le_bytes(bytes[10..14].try_into().unwrap()),
        package_total: u16::from_le_bytes(bytes[14..16].try_into().unwrap()),
        package_num: u16::from_le_bytes(bytes[16..18].try_into().unwrap()),
        body: bytes[HEADER_LEN..HEADER_LEN + body_len].to_vec(),
    })
}

pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    timeout: Duration,
) -> io::Result<Frame> {
    tokio::time::timeout(timeout, read_frame_inner(reader))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for printer frame",
            )
        })?
}

async fn read_frame_inner<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Frame> {
    let mut byte = [0u8; 1];
    loop {
        reader.read_exact(&mut byte).await?;
        if byte[0] == HEAD {
            break;
        }
    }
    let mut header = [0u8; HEADER_LEN];
    header[0] = HEAD;
    reader.read_exact(&mut header[1..]).await?;
    let body_len = body_length(&header);
    let mut full = vec![0u8; OVERHEAD + body_len];
    full[..HEADER_LEN].copy_from_slice(&header);
    reader.read_exact(&mut full[HEADER_LEN..]).await?;
    decode(&full)
}

fn body_length(header: &[u8]) -> usize {
    let attr = u16::from_le_bytes([header[18], header[19]]);
    usize::from(attr % 1024)
}

fn checksum(payload_with_head: &[u8]) -> u8 {
    let sum: u32 = payload_with_head.iter().map(|&b| u32::from(b)).sum();
    sum.wrapping_sub(u32::from(HEAD)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_client_hello_frame() {
        let encoded = encode(
            FrameParams {
                channel_id: CHANNEL_AUTH,
                interactive: INTERACTIVE_CLIENT_HELLO_DH,
                encoding: ENCODING_JSON,
                arc_msg_sn: 1,
                msg_sn: 1,
                encrypted_attribute: true,
                package_total: 0,
                package_num: 0,
            },
            b"hello",
        )
        .unwrap();
        assert_eq!(encoded.len(), 27);
        assert_eq!(encoded[0], HEAD);
        assert_eq!(encoded[25], 0xa5);
        assert_eq!(encoded[26], TAIL);

        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded.channel_id, CHANNEL_AUTH);
        assert_eq!(decoded.interactive, INTERACTIVE_CLIENT_HELLO_DH);
        assert_eq!(decoded.body, b"hello");
    }

    #[tokio::test]
    async fn read_frame_skips_leading_noise_and_respects_timeout() {
        let encoded = encode(
            FrameParams {
                channel_id: CHANNEL_AUTH,
                interactive: INTERACTIVE_SERVER_CONFIRM_DH,
                encoding: ENCODING_HEX,
                arc_msg_sn: 2,
                msg_sn: 1,
                encrypted_attribute: false,
                package_total: 0,
                package_num: 0,
            },
            b"ok\0",
        )
        .unwrap();
        let mut noisy = vec![0x00, 0x11, 0x22];
        noisy.extend_from_slice(&encoded);
        let mut cursor = io::Cursor::new(noisy);
        let frame = read_frame(&mut cursor, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(frame.body, b"ok\0");

        let (_tx, mut rx) = tokio::io::duplex(16);
        let err = read_frame(&mut rx, Duration::from_millis(30))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
