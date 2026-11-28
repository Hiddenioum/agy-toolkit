use base64::{engine::general_purpose::STANDARD, Engine};
use url::Url;

pub struct DecodedStatus {
    pub email: String,
    pub name: Option<String>,
    pub picture: Option<Url>,
    pub plan: Option<String>,
}

pub fn decode_status(encoded: &str) -> Option<DecodedStatus> {
    let envelope = STANDARD.decode(encoded).ok()?;
    let topic = Message::parse(&envelope)?;
    let row = topic
        .messages(1)
        .find(|entry| entry.bytes(1) == Some(b"userStatusSentinelKey"))?
        .message(2)?;
    let decoded = STANDARD.decode(row.bytes(1)?).ok()?;
    let status = Message::parse(&decoded)?;
    let email = email_key(std::str::from_utf8(status.bytes(7)?).ok()?)?;
    let plan = status
        .message(36)
        .and_then(|tier| tier.text(2))
        .or_else(|| status.text(35))
        .or_else(|| status.message(12).and_then(|info| info.text(2)))
        .or_else(|| status.message(13)?.message(1)?.text(2));
    Some(DecodedStatus {
        email,
        name: status.text(3),
        picture: status.text(38).as_deref().and_then(avatar_url),
        plan,
    })
}

pub fn decode_oauth_token(encoded: &str) -> Option<(Option<String>, Option<String>)> {
    let envelope = STANDARD.decode(encoded).ok()?;
    let topic = Message::parse(&envelope)?;
    let row = topic
        .messages(1)
        .find(|entry| entry.bytes(1) == Some(b"oauthTokenInfoSentinelKey"))?
        .message(2)?;
    let decoded = STANDARD.decode(row.bytes(1)?).ok()?;
    let token_msg = Message::parse(&decoded)?;
    let mut access = None;
    let mut refresh = None;
    for (_, field) in &token_msg.0 {
        let Field::Bytes(bytes) = field;
        if let Ok(text) = std::str::from_utf8(bytes) {
            if text.starts_with("ya29.") && access.is_none() {
                access = Some(text.to_owned());
            } else if text.starts_with("1//") && refresh.is_none() {
                refresh = Some(text.to_owned());
            }
        }
    }
    (access.is_some() || refresh.is_some()).then_some((access, refresh))
}

pub fn email_key(value: &str) -> Option<String> {
    let value = value.trim();
    let (local, domain) = value.split_once('@')?;
    (value.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && !domain.contains('@')
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains("..")
        && value.bytes().all(|byte| byte.is_ascii_graphic()))
    .then(|| value.to_ascii_lowercase())
}

pub fn avatar_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str()?.ends_with(".googleusercontent.com"))
    .then_some(url)
}

enum Field<'a> {
    Bytes(&'a [u8]),
}

pub struct Message<'a>(Vec<(u64, Field<'a>)>);

impl<'a> Message<'a> {
    pub fn parse(mut data: &'a [u8]) -> Option<Self> {
        let mut fields = Vec::new();
        while !data.is_empty() {
            let tag = take_varint(&mut data)?;
            let number = tag >> 3;
            if number == 0 || fields.len() >= 8192 {
                return None;
            }
            let field = match tag & 7 {
                0 => {
                    take_varint(&mut data)?;
                    continue;
                }
                1 => {
                    data = data.get(8..)?;
                    continue;
                }
                2 => {
                    let length = usize::try_from(take_varint(&mut data)?).ok()?;
                    let (value, rest) = data.split_at_checked(length)?;
                    data = rest;
                    Field::Bytes(value)
                }
                5 => {
                    data = data.get(4..)?;
                    continue;
                }
                _ => return None,
            };
            fields.push((number, field));
        }
        Some(Self(fields))
    }

    pub fn bytes(&self, number: u64) -> Option<&'a [u8]> {
        self.0.iter().rev().find_map(|(key, value)| match value {
            Field::Bytes(bytes) if *key == number => Some(*bytes),
            _ => None,
        })
    }

    pub fn text(&self, number: u64) -> Option<String> {
        let value = std::str::from_utf8(self.bytes(number)?).ok()?.trim();
        (!value.is_empty() && value.len() <= 2048 && !value.chars().any(char::is_control))
            .then(|| value.to_owned())
    }

    pub fn message(&self, number: u64) -> Option<Self> {
        Self::parse(self.bytes(number)?)
    }

    pub fn messages(&self, number: u64) -> impl Iterator<Item = Self> + '_ {
        self.0.iter().filter_map(move |(key, value)| match value {
            Field::Bytes(bytes) if *key == number => Self::parse(bytes),
            _ => None,
        })
    }
}

fn take_varint(data: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod test_fixtures {
    use base64::{engine::general_purpose::STANDARD, Engine};

    fn push_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn put_bytes(out: &mut Vec<u8>, field: u64, value: &[u8]) {
        push_varint(out, field << 3 | 2);
        push_varint(out, value.len() as u64);
        out.extend_from_slice(value);
    }

    pub fn status_fixture(row_key: &[u8]) -> String {
        let mut tier = Vec::new();
        put_bytes(&mut tier, 2, b"Google AI Pro");
        let mut status = Vec::new();
        put_bytes(&mut status, 3, b"Example Name");
        put_bytes(&mut status, 7, b"EXAMPLE@example.test");
        put_bytes(&mut status, 33, b"Legacy model quota data");
        put_bytes(&mut status, 36, &tier);
        put_bytes(&mut status, 38, b"https://lh3.googleusercontent.com/example");
        let mut row = Vec::new();
        put_bytes(&mut row, 1, STANDARD.encode(status).as_bytes());
        let mut entry = Vec::new();
        put_bytes(&mut entry, 1, row_key);
        put_bytes(&mut entry, 2, &row);
        let mut topic = Vec::new();
        put_bytes(&mut topic, 1, &entry);
        STANDARD.encode(topic)
    }

    pub fn oauth_fixture() -> String {
        let mut token = Vec::new();
        put_bytes(&mut token, 1, b"ya29.example_access_token");
        put_bytes(&mut token, 3, b"1//example_refresh_token");
        let mut row = Vec::new();
        put_bytes(&mut row, 1, STANDARD.encode(token).as_bytes());
        let mut entry = Vec::new();
        put_bytes(&mut entry, 1, b"oauthTokenInfoSentinelKey");
        put_bytes(&mut entry, 2, &row);
        let mut topic = Vec::new();
        put_bytes(&mut topic, 1, &entry);
        STANDARD.encode(topic)
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::status_fixture;
    use super::*;

    #[test]
    fn rejects_malformed_or_unrelated_data() {
        assert!(decode_status(&status_fixture(b"otherKey")).is_none());
        assert!(Message::parse(&[10, 255]).is_none());
        assert!(avatar_url("https://googleusercontent.com.evil.test/pic").is_none());
        assert!(avatar_url("http://lh3.googleusercontent.com/pic").is_none());
        assert!(email_key("../escape@example.test").is_none());
    }
}
