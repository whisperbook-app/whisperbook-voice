//! Whether a JSON artifact's bytes are canonical, and its envelope, read from the bytes
//! without decoding the artifact into a `serde_json::Value`.
//!
//! `envelope` accepts only bytes that `canonical(serde_json::from_slice(bytes))`
//! reproduces exactly: no whitespace, members ordered by their serialized key bytes as
//! `serde_jcs` orders them, and every string and number already in the form `serde_jcs`
//! writes. A string with an escape and a number outside the small-integer form are decided
//! by `serde_json` and `serde_jcs` themselves, one token at a time. Anything else returns
//! `None`, and the caller decodes the artifact as before, so its result and its errors are
//! the decoding path's.
//!
//! Cut down from Voice 1.1.1's `canonical_refs` (commit 6443797), itself ported from
//! whisperbook-conductor 1.4.1 (`src/canonical_refs.rs`, commit 661688f). This line checks
//! no reference closure, so only the canonical check and the envelope remain.
use super::{accepted_versions, ArtifactRef};
use serde_json::Value;

/// Deeper nesting is left to the decoding path; `serde_json` stops at 128.
const MAX_DEPTH: usize = 100;

/// The top-level `schema_id` and `schema_version` members of canonical bytes, decoded.
pub(super) struct Envelope {
    schema_id: Value,
    schema_version: Value,
}
impl Envelope {
    /// The decoding path's envelope check (`Store::read_json`): `schema_id` is the
    /// reference's, and `schema_version` is one this adapter accepts and the reference's.
    pub(super) fn names(&self, artifact: &ArtifactRef) -> bool {
        self.schema_id == artifact.schema_id
            && self.schema_version.as_u64().is_some_and(|n| {
                accepted_versions(&artifact.schema_id).contains(&n)
                    && n == u64::from(artifact.schema_version)
            })
    }
}

pub(super) fn envelope(bytes: &[u8]) -> Option<Envelope> {
    let mut parser = Parser {
        bytes,
        pos: 0,
        schema_id: None,
        schema_version: None,
    };
    if bytes.first() != Some(&b'{') {
        return None;
    }
    parser.object(1)?;
    if parser.pos != bytes.len() {
        return None;
    }
    let decode = |range: Option<(usize, usize)>| match range {
        Some((start, end)) => serde_json::from_slice::<Value>(&bytes[start..end]).ok(),
        None => Some(Value::Null),
    };
    Some(Envelope {
        schema_id: decode(parser.schema_id)?,
        schema_version: decode(parser.schema_version)?,
    })
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    schema_id: Option<(usize, usize)>,
    schema_version: Option<(usize, usize)>,
}
impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn eat(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.pos += 1)
    }
    fn value(&mut self, depth: usize) -> Option<()> {
        match self.peek()? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(|_| ()),
            b't' => self.literal(b"true"),
            b'f' => self.literal(b"false"),
            b'n' => self.literal(b"null"),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }
    fn literal(&mut self, text: &[u8]) -> Option<()> {
        self.bytes[self.pos..]
            .starts_with(text)
            .then(|| self.pos += text.len())
    }
    /// A string token, quotes included, that `serde_jcs` writes exactly so. Returns its range.
    fn string(&mut self) -> Option<(usize, usize)> {
        let start = self.pos;
        self.eat(b'"')?;
        let mut escaped = false;
        loop {
            match *self.bytes.get(self.pos)? {
                b'"' => break,
                b'\\' => {
                    escaped = true;
                    self.pos += 2;
                }
                byte if byte < 0x20 => return None,
                _ => self.pos += 1,
            }
        }
        self.pos += 1;
        let token = &self.bytes[start..self.pos];
        if escaped {
            let text: String = serde_json::from_slice(token).ok()?;
            if serde_jcs::to_vec(&text).ok()? != token {
                return None;
            }
        } else {
            // Without an escape or a control byte the token is canonical
            // exactly when it is UTF-8, as serde_json requires.
            std::str::from_utf8(&token[1..token.len() - 1]).ok()?;
        }
        Some((start, self.pos))
    }
    fn number(&mut self) -> Option<()> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.pos += 1;
        }
        let token = &self.bytes[start..self.pos];
        let digits = token.strip_prefix(b"-").unwrap_or(token);
        // Zero, or an integer of at most 18 digits without a leading zero:
        // serde_json reads it as an i64 or u64 and writes it back unchanged.
        let small_integer = token == b"0"
            || (!digits.is_empty()
                && digits.len() <= 18
                && digits[0] != b'0'
                && digits.iter().all(u8::is_ascii_digit));
        if small_integer {
            return Some(());
        }
        let value: Value = serde_json::from_slice(token).ok()?;
        (value.is_number() && serde_jcs::to_vec(&value).ok()? == token).then_some(())
    }
    fn array(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.eat(b'[')?;
        if self.eat(b']').is_some() {
            return Some(());
        }
        loop {
            self.value(depth)?;
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
    fn object(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.eat(b'{')?;
        let mut previous: Option<(usize, usize)> = None;
        if self.eat(b'}').is_some() {
            return Some(());
        }
        loop {
            let (key_start, key_end) = self.string()?;
            let key = &self.bytes[key_start..key_end];
            // serde_jcs orders members by their serialized key bytes; a
            // repeated key is decoded once and so is never canonical.
            if previous.is_some_and(|(s, e)| self.bytes[s..e] >= *key) {
                return None;
            }
            previous = Some((key_start, key_end));
            self.eat(b':')?;
            let value_start = self.pos;
            self.value(depth)?;
            if depth == 1 {
                let range = Some((value_start, self.pos));
                if key == b"\"schema_id\"" {
                    self.schema_id = range;
                } else if key == b"\"schema_version\"" {
                    self.schema_version = range;
                }
            }
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
#[path = "canonical_check_tests.rs"]
mod tests;
