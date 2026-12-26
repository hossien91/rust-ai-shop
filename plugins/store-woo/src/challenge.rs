//! Solves the hosting anti-bot challenge used by some WooCommerce shops.
//!
//! Some shared hosts (for example kesug) front the site with a JavaScript
//! challenge: clients without JavaScript receive an HTML page that loads
//! `/aes.js` (the `slowAES` library) and sets a `__test` cookie computed as an
//! AES-128-CBC decryption. The plugin reproduces that computation so it can
//! reach the REST API without a real browser.
//!
//! The challenge page contains three hex values passed to `toNumbers(...)`:
//! the AES key, the CBC initialization vector, and the ciphertext. The cookie
//! value is the hex encoding of the decrypted ciphertext.

/// Decode a hex string into bytes.
fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
        out.push(u8::from_str_radix(pair, 16).ok()?);
        i += 2;
    }
    Some(out)
}

/// Encode bytes as lowercase hex.
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Extract the three `toNumbers("<hex>")` challenge values: key, IV, ciphertext.
fn extract_challenge_values(html: &str) -> Option<[String; 3]> {
    const MARKER: &str = "toNumbers(\"";
    let mut values: [String; 3] = [String::new(), String::new(), String::new()];
    let mut rest = html;
    for slot in values.iter_mut() {
        let pos = rest.find(MARKER)?;
        let after = &rest[pos + MARKER.len()..];
        let end = after.find('"')?;
        *slot = after[..end].to_string();
        rest = &after[end..];
    }
    Some(values)
}

/// AES-128-CBC decryption without padding removal (the challenge uses raw bytes).
fn aes_cbc_decrypt(ciphertext: &[u8], key: &[u8], iv: &[u8]) -> Option<Vec<u8>> {
    use aes::Aes128;
    use cipher::{BlockDecrypt, KeyInit};

    if key.len() != 16
        || iv.len() != 16
        || ciphertext.is_empty()
        || !ciphertext.len().is_multiple_of(16)
    {
        return None;
    }
    let cipher = Aes128::new_from_slice(key).ok()?;
    let mut plaintext = Vec::with_capacity(ciphertext.len());
    let mut prev = iv;
    for chunk in ciphertext.chunks(16) {
        let mut block = cipher::generic_array::GenericArray::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        for i in 0..16 {
            block[i] ^= prev[i];
        }
        plaintext.extend_from_slice(&block);
        prev = chunk;
    }
    Some(plaintext)
}

/// Detect the anti-bot challenge page by the `slowAES` marker it loads.
pub fn is_anti_bot_challenge(body: &[u8]) -> bool {
    body.windows(7).any(|window| window == b"slowAES")
}

/// Solve the challenge: compute the `__test` cookie value.
pub fn solve_anti_bot_challenge(html: &str) -> Option<String> {
    let [a, b, c] = extract_challenge_values(html)?;
    let key = hex_decode(&a)?;
    let iv = hex_decode(&b)?;
    let ciphertext = hex_decode(&c)?;
    let decrypted = aes_cbc_decrypt(&ciphertext, &key, &iv)?;
    Some(hex_encode(&decrypted))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHALLENGE_HTML: &str = r#"<html><head><script type="text/javascript" src="/aes.js"></script></head><body><script>function toNumbers(d){var e=[];d.replace(/(..)/g,function(d){e.push(parseInt(d,16))});return e}var a=toNumbers("f655ba9d09a112d4968c63579db590b4"),b=toNumbers("98344c2eee86c3994890592585b49f80"),c=toNumbers("617f3afe4d752b18a9c9705f98f57dec");document.cookie="__test="+toHex(slowAES.decrypt(c,2,a,b))+"; path=/";location.href="/products?i=1";</script><noscript>This site requires Javascript</noscript></body></html>"#;

    #[test]
    fn detects_the_challenge_page() {
        assert!(is_anti_bot_challenge(CHALLENGE_HTML.as_bytes()));
        assert!(!is_anti_bot_challenge(b"[{\"id\":1}]"));
    }

    #[test]
    fn extracts_the_three_challenge_values() {
        let values = extract_challenge_values(CHALLENGE_HTML).unwrap();
        assert_eq!(values[0], "f655ba9d09a112d4968c63579db590b4");
        assert_eq!(values[1], "98344c2eee86c3994890592585b49f80");
        assert_eq!(values[2], "617f3afe4d752b18a9c9705f98f57dec");
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex_decode("4bca").unwrap(), vec![0x4b, 0xca]);
        assert_eq!(hex_encode(&[0x4b, 0xca]), "4bca");
        assert!(hex_decode("abc").is_none());
    }

    #[test]
    fn solves_the_anti_bot_challenge() {
        // Verified against the live shop: the solved cookie unlocks the REST API.
        assert_eq!(
            solve_anti_bot_challenge(CHALLENGE_HTML).as_deref(),
            Some("4ebacb996fa86036eb0ddd03f031ff8e")
        );
    }

    #[test]
    fn rejects_malformed_challenge_values() {
        let html = r#"var a=toNumbers("zz"),b=toNumbers("98344c2eee86c3994890592585b49f80"),c=toNumbers("617f3afe4d752b18a9c9705f98f57dec");"#;
        assert!(solve_anti_bot_challenge(html).is_none());
    }
}
