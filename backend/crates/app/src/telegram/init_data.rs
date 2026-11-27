use std::collections::BTreeMap;

use ring::hmac;
use serde::Deserialize;

pub(crate) const MAX_INIT_DATA: usize = 8192;
pub(crate) const MAX_AGE: u64 = 300;
const FUTURE_SKEW: u64 = 30;

pub(crate) struct Verified {
    pub(crate) telegram_id: u64,
    pub(crate) auth_date: u64,
    pub(crate) hash: [u8; 32],
    pub(crate) start_param: Option<String>,
}

pub(crate) fn key(token: &str) -> hmac::Key {
    let label = hmac::Key::new(hmac::HMAC_SHA256, b"WebAppData");
    hmac::Key::new(
        hmac::HMAC_SHA256,
        hmac::sign(&label, token.as_bytes()).as_ref(),
    )
}

pub(crate) fn verify(key: &hmac::Key, raw: &str, now: u64) -> Option<Verified> {
    if raw.is_empty() || raw.len() > MAX_INIT_DATA {
        return None;
    }
    let mut fields = BTreeMap::new();
    for pair in raw.split('&') {
        let (name, value) = pair.split_once('=')?;
        let name = decode(name)?;
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        if fields.len() >= 32 || fields.insert(name, decode(value)?).is_some() {
            return None;
        }
    }
    let hash = parse_hash(&fields.remove("hash")?)?;
    // Bot-token verification removes only hash; signature (when present) is
    // signed as an ordinary field. The third-party Ed25519 algorithm differs.
    let check = fields
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    hmac::verify(key, check.as_bytes(), &hash).ok()?;
    let date = fields.get("auth_date")?;
    let auth_date = positive_decimal(date)?;
    if now.saturating_sub(auth_date) > MAX_AGE || auth_date.saturating_sub(now) > FUTURE_SKEW {
        return None;
    }
    #[derive(Deserialize)]
    struct User {
        id: u64,
    }
    let User { id: telegram_id } = serde_json::from_str(fields.get("user")?).ok()?;
    if telegram_id == 0 || telegram_id > i64::MAX as u64 {
        return None;
    }
    let start_param = fields
        .remove("start_param")
        .filter(|s| navigation_target(s));
    Some(Verified {
        telegram_id,
        auth_date,
        hash,
        start_param,
    })
}

pub(crate) fn positive_decimal(raw: &str) -> Option<u64> {
    let parsed: u64 = raw.parse().ok()?;
    (parsed > 0 && parsed.to_string() == raw).then_some(parsed)
}

fn navigation_target(param: &str) -> bool {
    let is_id = |id: &str| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit());
    param
        .strip_prefix("m_")
        .is_some_and(|tail| match tail.split_once("_p_") {
            Some((message, page)) => is_id(message) && is_id(page),
            None => is_id(tail),
        })
}

fn parse_hash(s: &str) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    if s.len() != 64 {
        return None;
    }
    for (out, hex) in hash.iter_mut().zip(s.as_bytes().chunks_exact(2)) {
        *out = hex_byte(hex[0], hex[1])?;
    }
    Some(hash)
}

fn hex_byte(a: u8, b: u8) -> Option<u8> {
    Some(((a as char).to_digit(16)? as u8) * 16 + (b as char).to_digit(16)? as u8)
}

fn decode(raw: &str) -> Option<String> {
    let mut bytes = raw.bytes();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(c) = bytes.next() {
        decoded.push(match c {
            b'%' => hex_byte(bytes.next()?, bytes.next()?)?,
            b'+' => b' ',
            b'!'..=b'~' => c,
            _ => return None,
        });
    }
    let decoded = String::from_utf8(decoded).ok()?;
    // No literal control characters, especially LF (the HMAC field separator).
    (!decoded.chars().any(char::is_control)).then_some(decoded)
}
