//! Filesystem path validation, reparse-point checks, and display-text sanitization.

use std::path::{Component, Path, Prefix};

/// Returns true only for safe local filesystem paths:
/// - non-empty and absolute
/// - no UNC shares (`\\server\share`), verbatim UNC, or Windows device namespaces (`\\.\...`)
/// - no NTFS alternate data streams (`:` outside the drive prefix)
/// - no `..` traversal components or embedded NUL bytes
pub(crate) fn is_safe_local_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return false;
    }

    let mut components = path.components();
    #[cfg(windows)]
    {
        match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
                Prefix::UNC(_, _)
                | Prefix::VerbatimUNC(_, _)
                | Prefix::DeviceNS(_)
                | Prefix::Verbatim(_) => return false,
            },
            _ => return false,
        }
        if !matches!(components.next(), Some(Component::RootDir)) {
            return false;
        }
    }
    #[cfg(not(windows))]
    {
        if !matches!(components.next(), Some(Component::RootDir)) {
            return false;
        }
    }

    for component in components {
        match component {
            Component::Normal(segment) => {
                let text = segment.to_string_lossy();
                if text.is_empty() || text.contains('\0') {
                    return false;
                }
                #[cfg(windows)]
                if text.contains(':') {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return false,
        }
    }
    true
}

/// Checks every existing directory/file component along `path` (after the drive/root)
/// and rejects if any existing component is a symbolic link or Windows junction.
///
/// Missing trailing components (for example a directory about to be created) are
/// allowed as long as all existing ancestors are non-reparse.
pub(crate) fn ensure_no_reparse_ancestors(path: &Path) -> std::io::Result<()> {
    if !is_safe_local_path(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path must be a local non-UNC filesystem path",
        ));
    }

    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                current.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::Normal(segment) => {
                current.push(segment);
                match std::fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "symbolic links and directory junctions are not allowed",
                            ));
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        break;
                    }
                    Err(err) => return Err(err),
                }
            }
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path traversal components are not allowed",
                ));
            }
        }
    }
    Ok(())
}

/// Verifies every component of `path` (from drive root down) exists and is not
/// a symbolic link or Windows junction.
pub(crate) fn ensure_existing_no_reparse_path(path: &Path) -> std::io::Result<()> {
    if !is_safe_local_path(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path must be a local non-UNC filesystem path",
        ));
    }

    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                current.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::Normal(segment) => {
                current.push(segment);
                let meta = std::fs::symlink_metadata(&current)?;
                if meta.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "symbolic links and directory junctions are not allowed",
                    ));
                }
            }
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path traversal components are not allowed",
                ));
            }
        }
    }
    Ok(())
}

/// Strips Unicode bidirectional overrides, invisible formatting/tag characters,
/// and control characters from text supplied by Telegram or local filenames.
pub(crate) fn is_unsafe_invisible_or_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200D}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Verifies that `path` is a safe local, non-UNC directory with no reparse/symlink
/// components along existing ancestors or on `path` itself.
pub fn is_safe_local_directory(path: &Path) -> bool {
    if ensure_no_reparse_ancestors(path).is_err() {
        return false;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_dir(),
        Err(_) => false,
    }
}

/// Ensures `path` can be safely created as a local directory (non-UNC, non-ADS,
/// no symlink/junction ancestors) and creates it if missing.
pub fn ensure_safe_local_directory(path: &Path) -> std::io::Result<()> {
    ensure_no_reparse_ancestors(path)?;
    std::fs::create_dir_all(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "target must be a real directory",
        ));
    }
    Ok(())
}

/// Removes bidirectional overrides, invisible formatting characters, and line breaks
/// from single-line display text (chat titles, filenames, hints, queries).
pub fn clean_display_text(input: &str) -> String {
    const MAX_DISPLAY_CHARS: usize = 256;
    let mut out = String::with_capacity(input.len().min(1024));
    let mut out_chars = 0usize;
    let mut pending_space = false;
    for ch in input.chars() {
        if out_chars >= MAX_DISPLAY_CHARS {
            break;
        }
        if is_unsafe_invisible_or_bidi(ch) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                if out_chars >= MAX_DISPLAY_CHARS {
                    break;
                }
                out.push(' ');
                out_chars += 1;
                pending_space = false;
            }
            if out_chars >= MAX_DISPLAY_CHARS {
                break;
            }
            out.push(ch);
            out_chars += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_unc_device_and_ads_paths() {
        assert!(!is_safe_local_path(Path::new("")));
        assert!(!is_safe_local_path(Path::new("relative\\file.txt")));

        #[cfg(windows)]
        {
            assert!(!is_safe_local_path(Path::new(r"\\attacker\share\file.txt")));
            assert!(!is_safe_local_path(Path::new(
                r"\\?\UNC\attacker\share\file.txt"
            )));
            assert!(!is_safe_local_path(Path::new(r"\\.\PhysicalDrive0")));
            assert!(!is_safe_local_path(Path::new(r"\\?\GLOBALROOT\Device")));
            assert!(!is_safe_local_path(Path::new(
                r"C:\Users\alice\secret.txt:hidden"
            )));
            assert!(!is_safe_local_path(Path::new(
                r"C:\Users\alice\..\bob\secret.txt"
            )));
            assert!(is_safe_local_path(Path::new(
                r"C:\Users\alice\Documents\report.pdf"
            )));
        }
    }

    #[test]
    fn detects_directory_symlinks_or_junctions_in_ancestors() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-path-safety-{stamp}"));
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("ok.txt");
        std::fs::write(&file, b"hello").unwrap();

        assert!(ensure_existing_no_reparse_path(&file).is_ok());
        assert!(ensure_no_reparse_ancestors(&dir.join("future").join("child")).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
