//! Magnet link parsing.
use super::*;

pub(crate) fn decode_base32_info_hash(value: &str) -> Option<String> {
    let mut accumulator = 0_u32;
    let mut bit_count = 0_u8;
    let mut bytes = Vec::with_capacity(20);
    for character in value.chars() {
        let digit = match character.to_ascii_uppercase() {
            'A'..='Z' => character.to_ascii_uppercase() as u8 - b'A',
            '2'..='7' => character as u8 - b'2' + 26,
            _ => return None,
        };
        accumulator = (accumulator << 5) | u32::from(digit);
        bit_count += 5;
        while bit_count >= 8 {
            bit_count -= 8;
            bytes.push(((accumulator >> bit_count) & 0xff) as u8);
        }
    }
    (bytes.len() == 20).then(|| bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn magnet_info_hash(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 8192 || !value.to_ascii_lowercase().starts_with("magnet:?") {
        return None;
    }
    let query = value.split_once('?')?.1;
    for parameter in query.split('&') {
        let decoded = urlencoding::decode(parameter).ok()?;
        let lower = decoded.to_ascii_lowercase();
        let Some(hash) = lower.strip_prefix("xt=urn:btih:") else {
            continue;
        };
        if hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some(hash.to_owned());
        }
        if hash.len() == 32 {
            return decode_base32_info_hash(hash);
        }
    }
    None
}

/// The `dn` parameter is the torrent's advertised name.  It is available as
/// soon as a magnet is submitted, unlike qBittorrent's file list.
pub(crate) fn magnet_display_name(value: &str) -> Option<String> {
    let query = value.trim().split_once('?')?.1;
    query.split('&').find_map(|parameter| {
        let parameter = parameter.replace('+', " ");
        let decoded = urlencoding::decode(&parameter).ok()?;
        decoded
            .split_once('=')
            .filter(|(key, _)| key.eq_ignore_ascii_case("dn"))
            .map(|(_, name)| name)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
    })
}

pub(crate) fn allocation_files_after_moves(
    state: &AppState,
    files: Vec<(PathBuf, u64)>,
    moves: &[(PathBuf, PathBuf)],
) -> Vec<(String, u64)> {
    files
        .into_iter()
        .filter_map(|(path, bytes)| {
            let final_path = moves
                .iter()
                .find(|(source, _)| source == &path)
                .map(|(_, destination)| destination)
                .unwrap_or(&path);
            final_path
                .strip_prefix(&state.library_root)
                .ok()
                .map(|relative| (relative.to_string_lossy().replace('\\', "/"), bytes))
        })
        .collect()
}
