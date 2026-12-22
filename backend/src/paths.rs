//! Checks that keep client-supplied paths inside the library.
use super::*;

pub(crate) fn is_library_path(path: &str) -> bool {
    !path.trim().is_empty()
        && !path.contains('/')
        && !path.contains('\\')
        && path != "."
        && path != ".."
        && !is_private_data_segment(path)
}

/// Application data (sessions, password hashes, cookies, logs) lives inside the
/// library root but is never media. Windows ignores case and trailing dots or
/// spaces, and can also reach the folder through a short `NAME~1` alias.
pub(crate) fn is_private_data_segment(segment: &str) -> bool {
    let name = segment.trim_end_matches(['.', ' ']);
    if name.eq_ignore_ascii_case(".tms-data") {
        return true;
    }
    name.split_once('~').is_some_and(|(stem, index)| {
        stem.trim_start_matches('.').to_ascii_lowercase().starts_with("tms")
            && index.bytes().next().is_some_and(|byte| byte.is_ascii_digit())
    })
}

pub(crate) fn is_private_data_path(path: &str) -> bool {
    path.split(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .is_some_and(is_private_data_segment)
}

/// Windows drops trailing dots and spaces, so `.. ` and `...` act like `..`.
pub(crate) fn dot_segment(segment: &str) -> bool {
    !segment.is_empty() && segment.trim_end_matches(['.', ' ']).is_empty()
}

/// True when a library-relative path could reach outside its root on Windows:
/// absolute or drive-relative (`C:x`), NUL bytes, any dot-only segment, or the
/// private application data folder.
pub(crate) fn escapes_root(path: &str) -> bool {
    path.contains(':')
        || is_private_data_path(path)
        || path.contains('\0')
        || path.starts_with(['/', '\\'])
        || Path::new(path).is_absolute()
        || path.split(['/', '\\']).any(dot_segment)
}

pub(crate) fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !escapes_root(path)
        && path.split('/').all(|segment| !segment.is_empty())
}

pub(crate) fn safe_library_path(root: &Path, relative: &str) -> Result<PathBuf, StatusCode> {
    if relative.is_empty() || escapes_root(relative) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(root.join(relative.replace('/', "\\")))
}
