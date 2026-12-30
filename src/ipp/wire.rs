use std::io::{self, Read};

pub const OPERATION: u8 = 0x01;
pub const JOB: u8 = 0x02;
pub const PRINTER: u8 = 0x04;
pub const UNSUPPORTED: u8 = 0x05;

pub const UNSUPPORTED_VALUE: u32 = 0x10;
pub const UNKNOWN: u32 = 0x12;
pub const NO_VALUE: u32 = 0x13;
pub const INTEGER: u32 = 0x21;
pub const BOOLEAN: u32 = 0x22;
pub const ENUM: u32 = 0x23;
pub const OCTET_STRING: u32 = 0x30;
pub const DATE_TIME: u32 = 0x31;
pub const RESOLUTION: u32 = 0x32;
pub const RANGE: u32 = 0x33;
pub const COLLECTION: u32 = 0x34;
pub const TEXT: u32 = 0x41;
pub const NAME: u32 = 0x42;
pub const KEYWORD: u32 = 0x44;
pub const URI: u32 = 0x45;
pub const CHARSET: u32 = 0x47;
pub const LANGUAGE: u32 = 0x48;
pub const MIME: u32 = 0x49;

const END_ATTRIBUTES: u8 = 0x03;
const END_COLLECTION: u32 = 0x37;
const MEMBER_NAME: u32 = 0x4a;
const EXTENSION: u8 = 0x7f;
const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Header {
    pub version: [u8; 2],
    pub code: u16,
    pub id: i32,
}

impl Header {
    pub fn read(input: &mut &[u8]) -> io::Result<Self> {
        Ok(Self {
            version: read(input)?,
            code: u16::from_be_bytes(read(input)?),
            id: i32::from_be_bytes(read(input)?),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Group {
    pub tag: u8,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub values: Vec<Value>,
}

impl Attribute {
    pub fn new(name: &str, value: Value) -> Self {
        Self::many(name, [value])
    }

    pub fn many(name: &str, values: impl IntoIterator<Item = Value>) -> Self {
        Self {
            name: name.into(),
            values: values.into_iter().collect(),
        }
    }

    pub fn single(&self) -> Option<&Value> {
        match self.values.as_slice() {
            [value] => Some(value),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    Scalar { tag: u32, bytes: Vec<u8> },
    Collection(Vec<Attribute>),
}

impl Value {
    pub fn scalar(tag: u32, bytes: impl Into<Vec<u8>>) -> Self {
        Self::Scalar {
            tag,
            bytes: bytes.into(),
        }
    }

    pub fn string(tag: u32, text: &str) -> Self {
        Self::scalar(tag, text.as_bytes())
    }

    pub fn number(tag: u32, number: i32) -> Self {
        Self::scalar(tag, number.to_be_bytes())
    }

    pub fn boolean(value: bool) -> Self {
        Self::scalar(BOOLEAN, [u8::from(value)])
    }

    pub fn bytes(&self, expected: u32) -> Option<&[u8]> {
        match self {
            Self::Scalar { tag, bytes } if *tag == expected => Some(bytes),
            _ => None,
        }
    }

    pub fn as_str(&self, tag: u32) -> Option<&str> {
        std::str::from_utf8(self.bytes(tag)?).ok()
    }

    pub fn as_number(&self, tag: u32) -> Option<i32> {
        Some(i32::from_be_bytes(self.bytes(tag)?.try_into().ok()?))
    }
}

pub fn decode_groups(input: &mut &[u8]) -> io::Result<Vec<Group>> {
    let mut groups: Vec<Group> = Vec::new();
    loop {
        let [tag] = read(input)?;
        match tag {
            END_ATTRIBUTES => return Ok(groups),
            0x01..=0x0f => groups.push(Group {
                tag,
                attributes: Vec::new(),
            }),
            0 => return Err(invalid("Invalid IPP group delimiter")),
            _ => {
                let tag = read_tag(tag, input)?;
                let name = field(input)?;
                let attributes = &mut groups
                    .last_mut()
                    .ok_or_else(|| invalid("Missing IPP group delimiter"))?
                    .attributes;
                let value = decode_value(tag, input, 0)?;
                if name.is_empty() {
                    attributes
                        .last_mut()
                        .ok_or_else(|| invalid("Missing IPP attribute name"))?
                        .values
                        .push(value);
                } else {
                    attributes.push(Attribute::new(parse_name(name)?, value));
                }
            }
        }
    }
}

fn decode_value(tag: u32, input: &mut &[u8], depth: usize) -> io::Result<Value> {
    let bytes = field(input)?;
    match tag {
        COLLECTION if bytes.is_empty() && depth < MAX_DEPTH => {
            Ok(Value::Collection(decode_collection(input, depth + 1)?))
        }
        COLLECTION | END_COLLECTION | MEMBER_NAME => Err(invalid("Invalid IPP collection value")),
        _ => Ok(Value::scalar(tag, bytes)),
    }
}

fn decode_collection(input: &mut &[u8], depth: usize) -> io::Result<Vec<Attribute>> {
    let mut members: Vec<Attribute> = Vec::new();
    loop {
        let [tag] = read(input)?;
        let tag = read_tag(tag, input)?;
        if tag < 0x10 || !field(input)?.is_empty() {
            return Err(invalid("Invalid IPP collection member"));
        }
        match tag {
            MEMBER_NAME => {
                require_member_value(&members)?;
                members.push(Attribute {
                    name: parse_name(field(input)?)?.into(),
                    values: Vec::new(),
                });
            }
            END_COLLECTION => {
                if !field(input)?.is_empty() {
                    return Err(invalid("Invalid IPP collection terminator"));
                }
                require_member_value(&members)?;
                return Ok(members);
            }
            _ => {
                let member = members
                    .last_mut()
                    .ok_or_else(|| invalid("Missing IPP collection member name"))?;
                member.values.push(decode_value(tag, input, depth)?);
            }
        }
    }
}

fn require_member_value(members: &[Attribute]) -> io::Result<()> {
    if members
        .last()
        .is_some_and(|member| member.values.is_empty())
    {
        return Err(invalid("Missing IPP collection member value"));
    }
    Ok(())
}

fn parse_name(name: &[u8]) -> io::Result<&str> {
    if name.is_empty() || name.len() > 255 || !name.iter().all(u8::is_ascii_graphic) {
        return Err(invalid("Invalid IPP attribute name"));
    }
    std::str::from_utf8(name).map_err(|_| invalid("Invalid IPP attribute name"))
}

fn read_tag(tag: u8, input: &mut &[u8]) -> io::Result<u32> {
    if tag == EXTENSION {
        Ok(u32::from_be_bytes(read(input)?))
    } else {
        Ok(u32::from(tag))
    }
}

fn read<const N: usize>(input: &mut &[u8]) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn field<'a>(input: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let length = usize::from(u16::from_be_bytes(read(input)?));
    let (field, rest) = input
        .split_at_checked(length)
        .ok_or_else(|| invalid("Truncated IPP field"))?;
    *input = rest;
    Ok(field)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn encode(header: Header, groups: &[Group]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(header.version);
    bytes.extend(header.code.to_be_bytes());
    bytes.extend(header.id.to_be_bytes());

    for group in groups {
        bytes.push(group.tag);
        for attr in &group.attributes {
            for (index, value) in attr.values.iter().enumerate() {
                let name = if index == 0 {
                    attr.name.as_bytes()
                } else {
                    &[]
                };
                encode_value(&mut bytes, name, value);
            }
        }
    }
    bytes.push(END_ATTRIBUTES);
    bytes
}

fn encode_value(bytes: &mut Vec<u8>, name: &[u8], value: &Value) {
    match value {
        Value::Scalar { tag, bytes: data } => encode_field(bytes, *tag, name, data),
        Value::Collection(members) => {
            encode_field(bytes, COLLECTION, name, &[]);
            for member in members {
                encode_field(bytes, MEMBER_NAME, &[], member.name.as_bytes());
                for value in &member.values {
                    encode_value(bytes, &[], value);
                }
            }
            encode_field(bytes, END_COLLECTION, &[], &[]);
        }
    }
}

fn encode_field(bytes: &mut Vec<u8>, tag: u32, name: &[u8], value: &[u8]) {
    if tag < u32::from(EXTENSION) {
        bytes.push(tag as u8);
    } else {
        bytes.push(EXTENSION);
        bytes.extend(tag.to_be_bytes());
    }
    for field in [name, value] {
        bytes.extend(
            u16::try_from(field.len())
                .expect("IPP field exceeds wire limit")
                .to_be_bytes(),
        );
        bytes.extend(field);
    }
}

pub async fn read_message(reader: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const MAX_ATTRIBUTES: usize = 64 * 1024;

    let mut message = vec![0; 8];
    reader.read_exact(&mut message).await?;
    loop {
        let tag = reader.read_u8().await?;
        if message.len() == MAX_ATTRIBUTES {
            return Err(invalid("IPP attributes exceed the request limit"));
        }
        message.push(tag);
        if tag == END_ATTRIBUTES {
            return Ok(message);
        }
        if tag < 0x10 {
            continue;
        }
        if tag == EXTENSION {
            let extension = reader.read_u32().await?;
            message.extend(extension.to_be_bytes());
        }
        for _ in 0..2 {
            let size = reader.read_u16().await?;
            if message.len() + 2 + usize::from(size) > MAX_ATTRIBUTES {
                return Err(invalid("IPP attributes exceed the request limit"));
            }
            message.extend(size.to_be_bytes());
            let start = message.len();
            message.resize(start + usize::from(size), 0);
            reader.read_exact(&mut message[start..]).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_group_boundaries_collections_and_document_boundary() {
        let header = Header {
            version: [2, 0],
            code: 0,
            id: 47,
        };
        let groups = vec![
            Group {
                tag: OPERATION,
                attributes: vec![Attribute::new(
                    "attributes-charset",
                    Value::string(CHARSET, "utf-8"),
                )],
            },
            Group {
                tag: JOB,
                attributes: vec![Attribute::many(
                    "media-col",
                    [
                        Value::Collection(vec![Attribute::new(
                            "media-size",
                            Value::Collection(vec![
                                Attribute::new("x-dimension", Value::number(INTEGER, 5080)),
                                Attribute::new("y-dimension", Value::number(INTEGER, 7620)),
                            ]),
                        )]),
                        Value::Collection(vec![Attribute::new(
                            "media-key",
                            Value::string(KEYWORD, "iso_a4_210x297mm"),
                        )]),
                    ],
                )],
            },
            Group {
                tag: JOB,
                attributes: vec![Attribute::new("extension", Value::scalar(0x100, b"test"))],
            },
        ];
        let mut encoded = encode(header, &groups);
        let document = b"\x03data begins after the attributes";
        encoded.extend(document);

        let mut input = encoded.as_slice();
        assert_eq!(Header::read(&mut input).unwrap(), header);
        assert_eq!(decode_groups(&mut input).unwrap(), groups);
        assert_eq!(input, document);
    }

    #[test]
    fn rejects_a_truncated_value_and_continuations_without_names() {
        let mut truncated = b"\x01\x44\x00\x04name\x00\x04xy".as_slice();
        let mut unnamed = b"\x01\x44\x00\x00\x00\x03abc\x03".as_slice();
        assert!(decode_groups(&mut truncated).is_err());
        assert!(decode_groups(&mut unnamed).is_err());
    }
}
