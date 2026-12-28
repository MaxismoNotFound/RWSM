//! Text that goes into macOS commands.

/// App Store apps are already installed in one of these locations. The path is macOS's, never a Windows one.
pub fn is_app_path(path: &str) -> bool {
    (path.starts_with("/Applications/") || path.starts_with("/System/Applications/") || path == "/System/Library/CoreServices/Finder.app")
        && path.ends_with(".app")
        && !path.bytes().any(|c| c < 32 || c == 127)
        && path[1..].split('/').all(|part| !["", ".", ".."].contains(&part))
}

/// "/Applications/Some App.app" -> "Some App".
pub fn app_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".app").unwrap_or(name)
}

pub fn shell_quote(text: &str) -> String { format!("'{}'", text.replace('\'', "'\\''")) }

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, &b| n << 8 | b as u32) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// The bytes of base64 text, up to where it ends or isn't any.
pub fn from_base64(text: &str) -> Vec<u8> {
    let digits: Vec<u32> = text.bytes().map_while(|c| ALPHABET.iter().position(|&a| a == c)).map(|i| i as u32).collect();
    digits.chunks(4).flat_map(|chunk| {
        let n = chunk.iter().fold(0, |n, d| n << 6 | d) << (6 * (4 - chunk.len()));
        n.to_be_bytes().into_iter().skip(1).take(chunk.len() - 1)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64() {
        for (text, code) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("\u{ff}?>", "w78/Pg==")] {
            assert_eq!(base64(text.as_bytes()), code);
            assert_eq!(from_base64(code), text.as_bytes());
        }
    }
}
