// SPDX-License-Identifier: Apache-2.0
//! The text of a page cursor: `ol1.<base64url of [state, next]>.<checksum>`. The checksum is of the listing's
//! identity and of the text before it, so a cursor of another listing, and a cut or changed text, is none. It is
//! a guard against mistakes, not a signature. The other clients write the same form.

use serde_json::json;

const MARK: &str = "ol1.";
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// What a cursor is bound to.
pub(crate) type Identity<'a> = [Option<&'a str>; 7];

/// FNV-1a, 64 bits: one changed byte always changes it.
fn checksum(listing: &Identity, body: &str) -> String {
    let text = format!("{}\n{body}", json!(listing));
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

fn encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
        }
    }
    out
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let (mut bits, mut have, mut out) = (0u32, 0, vec![]);
    for c in text.bytes() {
        bits = (bits << 6) | ALPHABET.iter().position(|a| *a == c)? as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    Some(out)
}

/// The text of the cursor of `listing`, behind `next` of the state `state` (or "").
pub(crate) fn write(listing: &Identity, state: &str, next: &str) -> String {
    let body = format!("{MARK}{}", encode(json!([state, next]).to_string().as_bytes()));
    let sum = checksum(listing, &body);
    format!("{body}.{sum}")
}

/// `(state, next)`, or `None` when the text is not a cursor of `listing`.
pub(crate) fn read(listing: &Identity, text: &str) -> Option<(String, String)> {
    let (body, sum) = text.rsplit_once('.')?;
    let data = body.strip_prefix(MARK)?;
    if sum != checksum(listing, body) {
        return None;
    }
    let [state, next]: [String; 2] = serde_json::from_slice(&decode(data)?).ok()?;
    Some((state, next))
}
