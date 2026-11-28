//! The desktop around the app folder, while Seelen runs:
//!
//! - Icon positions are remembered and put back. At sign-in Explorer lays the icons out before
//!   the top bar reserves its band, then pushes the icons out of that band; the saved layout
//!   (taken while the band is reserved) undoes that once the work area has settled.
//! - The folders on the desktop get a white minimal folder icon through their `desktop.ini`,
//!   backed up first and restored exactly when Seelen stops, so plain Windows keeps its own.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{store_dir, windows_desktop};
use crate::error::ResultLogExt;

/// Icon position of every desktop item, by its shell parsing name (path, or `::{CLSID}`).
pub type Layout = BTreeMap<String, (i32, i32)>;

const LAYOUT_FILE: &str = "desktop-layout.json";
const FOLDER_ICONS_FILE: &str = "folder-icons.json";
const ICON_FILE: &str = "folder-white.ico";
static ICON_BYTES: &[u8] = include_bytes!("folder-white.ico");

pub fn load_layout() -> Option<Layout> {
    let text = std::fs::read_to_string(store_dir().join(LAYOUT_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_layout(layout: &Layout) {
    if let Ok(json) = serde_json::to_string_pretty(layout) {
        std::fs::create_dir_all(store_dir()).log_error();
        std::fs::write(store_dir().join(LAYOUT_FILE), json).log_error();
    }
}

/// The saved positions that differ from the current ones, for items still on the desktop.
pub fn moves(saved: &Layout, current: &Layout) -> Vec<(String, (i32, i32))> {
    current
        .iter()
        .filter_map(|(name, now)| {
            let want = saved.get(name)?;
            (want != now).then(|| (name.clone(), *want))
        })
        .collect()
}

// ------------------------------ folder icons ------------------------------

/// What a desktop folder (or folder shortcut) was like before it turned white.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Original {
    attributes: u32,
    /// Exact bytes of its `desktop.ini`, `None` when it had none (folders only).
    ini: Option<Vec<u8>>,
    /// Last write time (ms since the Unix epoch). Changing it is what makes Explorer drop the
    /// cached content-preview icon of the folder; it is put back on restore.
    #[serde(default)]
    modified_ms: Option<i64>,
    /// Icon location (path, index) of a folder shortcut; `Some` only for shortcuts.
    #[serde(default)]
    shortcut_icon: Option<(String, i32)>,
}

type Originals = BTreeMap<PathBuf, Original>;

fn load_originals() -> Originals {
    std::fs::read_to_string(store_dir().join(FOLDER_ICONS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_originals(originals: &Originals) {
    let path = store_dir().join(FOLDER_ICONS_FILE);
    if originals.is_empty() {
        let _ = std::fs::remove_file(path);
    } else if let Ok(json) = serde_json::to_string(originals) {
        std::fs::write(path, json).log_error();
    }
}

fn modified_ms(path: &Path) -> Option<i64> {
    let time = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// Gives every folder and folder shortcut on the desktop (but the hidden app vault) the white
/// icon. The original of each is saved before it is touched, and only the first time, so a
/// crash never loses it nor turns our own icon into the "original". Returns the folders that
/// changed now, to be refreshed once more a moment later (see `windows_desktop`).
pub fn apply_folder_icons(desktop: &Path, vault: &Path) -> Vec<PathBuf> {
    let icon = store_dir().join(ICON_FILE);
    if !icon.exists() {
        std::fs::create_dir_all(store_dir()).log_error();
        std::fs::write(&icon, ICON_BYTES).log_error();
    }
    let icon_path = icon.display().to_string();
    let icon_ref = format!("{icon_path},0");

    let mut originals = load_originals();
    let mut changed = Vec::new();
    let entries = std::fs::read_dir(desktop)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for path in entries {
        if path == vault || windows_desktop::is_hidden_or_system(&path) {
            continue;
        }
        if path.is_dir() {
            if whiten_folder(&path, &icon_path, &icon_ref, &mut originals) {
                changed.push(path);
            }
        } else if windows_desktop::is_folder_shortcut(&path) {
            whiten_shortcut(&path, &icon_path, &mut originals);
        }
    }
    changed
}

/// True when the folder's `desktop.ini` was (re)written now.
fn whiten_folder(
    folder: &Path,
    icon_path: &str,
    icon_ref: &str,
    originals: &mut Originals,
) -> bool {
    let current = std::fs::read(folder.join("desktop.ini")).ok();
    if !originals.contains_key(folder) {
        let Some(attributes) = windows_desktop::attributes(folder) else {
            return false;
        };
        let original = Original {
            attributes,
            ini: current.clone(),
            modified_ms: modified_ms(folder),
            shortcut_icon: None,
        };
        originals.insert(folder.to_path_buf(), original);
        save_originals(originals);
    }
    if current
        .as_deref()
        .is_some_and(|ini| is_white_already(ini, icon_ref))
    {
        return false;
    }
    let wanted = with_folder_icon(current.as_deref(), icon_ref, windows_desktop::decode_ansi);
    let written = windows_desktop::write_desktop_ini(folder, &wanted).and_then(|()| {
        // through the shell too: Explorer keeps each folder's desktop.ini in memory and only
        // re-reads it when told by this call (a plain file write left folders yellow)
        windows_desktop::announce_folder_icon(folder, Some(icon_path))
    });
    match written {
        Ok(()) => true,
        Err(err) => {
            log::warn!("App folder: can't make {folder:?} white: {err:?}");
            false
        }
    }
}

/// A UTF-16 `desktop.ini` that already has our icon: nothing to rewrite (the shell may format
/// it slightly differently from us, which must not make us rewrite it on every check).
fn is_white_already(ini: &[u8], icon_ref: &str) -> bool {
    let Some(units) = ini.strip_prefix(&[0xFF, 0xFE]) else {
        return false;
    };
    let units: Vec<u16> = units
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let ours = format!("IconResource={icon_ref}");
    String::from_utf16_lossy(&units)
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(&ours))
}

fn whiten_shortcut(lnk: &Path, icon_path: &str, originals: &mut Originals) {
    let (current, index) = match windows_desktop::shortcut_icon(lnk) {
        Ok(location) => location,
        Err(err) => {
            log::warn!("App folder: can't read the icon of {lnk:?}: {err:?}");
            return;
        }
    };
    let is_ours = current.eq_ignore_ascii_case(icon_path);
    if !originals.contains_key(lnk) {
        if is_ours {
            return; // ours without a record: nothing known to restore it to
        }
        let original = Original {
            attributes: windows_desktop::attributes(lnk).unwrap_or(0),
            ini: None,
            modified_ms: None,
            shortcut_icon: Some((current.clone(), index)),
        };
        originals.insert(lnk.to_path_buf(), original);
        save_originals(originals);
    }
    if !is_ours && let Err(err) = windows_desktop::set_shortcut_icon(lnk, icon_path, 0) {
        log::warn!("App folder: can't make {lnk:?} white: {err:?}");
    }
}

/// Puts back every folder's own `desktop.ini`, attributes and date, and every folder shortcut's
/// own icon (Seelen is stopping).
pub fn restore_folder_icons() {
    let originals = load_originals();
    if originals.is_empty() {
        return;
    }
    let mut left = Originals::new();
    for (path, original) in originals {
        if !path.exists() {
            continue; // deleted or moved away meanwhile: nothing to put back
        }
        let restored = match &original.shortcut_icon {
            Some((icon, index)) => windows_desktop::set_shortcut_icon(&path, icon, *index),
            None => windows_desktop::restore_folder(
                &path,
                original.attributes,
                original.ini.as_deref(),
                original.modified_ms,
            ),
        };
        if let Err(err) = restored {
            log::warn!("App folder: can't restore the icon of {path:?}: {err:?}");
            left.insert(path, original);
        }
    }
    save_originals(&left);
    // the desktop keeps the pictures it drew: have it draw the folders' own icons again
    windows_desktop::icons_changed();
}

/// `desktop.ini` content with our icon, keeping everything else (localized names, ...), always
/// written as UTF-16: Windows ignores the icon of an ANSI `desktop.ini` (seen on a Korean one
/// holding localized file names: the folder kept its content preview), while the same text in
/// UTF-16 works. `ansi` decodes a file in the system code page (it is neither UTF-16 nor UTF-8).
pub fn with_folder_icon(
    ini: Option<&[u8]>,
    icon_ref: &str,
    ansi: impl Fn(&[u8]) -> String,
) -> Vec<u8> {
    let text = match ini {
        None => String::new(),
        Some(bytes) => match bytes.strip_prefix(&[0xFF, 0xFE]) {
            Some(units) => {
                let units: Vec<u16> = units
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            }
            None => {
                let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                match std::str::from_utf8(body) {
                    Ok(text) => text.to_owned(),
                    Err(_) => ansi(bytes),
                }
            }
        },
    };
    encode_utf16(&set_icon_resource(&text, icon_ref))
}

fn encode_utf16(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn set_icon_resource(text: &str, icon_ref: &str) -> String {
    String::from_utf8_lossy(&set_icon_resource_bytes(text.as_bytes(), icon_ref)).into_owned()
}

/// Sets `IconResource` in `[.ShellClassInfo]` (adding the section if needed) and drops the older
/// `IconFile`/`IconIndex` keys there, leaving the other sections and keys untouched.
fn set_icon_resource_bytes(bytes: &[u8], icon_ref: &str) -> Vec<u8> {
    let ours = format!("IconResource={icon_ref}").into_bytes();
    let mut lines: Vec<&[u8]> = bytes
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop(); // after the last line break
    }

    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut in_class_info = false;
    let mut placed = false;
    for line in lines {
        let trimmed = line.trim_ascii();
        if trimmed.starts_with(b"[") {
            if in_class_info && !placed {
                out.push(ours.clone());
                placed = true;
            }
            in_class_info = trimmed.eq_ignore_ascii_case(b"[.ShellClassInfo]");
            out.push(line.to_vec());
            continue;
        }
        if in_class_info {
            let key = trimmed
                .split(|b| *b == b'=')
                .next()
                .unwrap_or(b"")
                .trim_ascii();
            if [b"IconResource".as_slice(), b"IconFile", b"IconIndex"]
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k))
            {
                continue;
            }
        }
        out.push(line.to_vec());
    }
    if in_class_info && !placed {
        out.push(ours.clone());
        placed = true;
    }
    if !placed {
        out.push(b"[.ShellClassInfo]".to_vec());
        out.push(ours);
    }
    let mut joined = out.join(&b"\r\n"[..]);
    joined.extend_from_slice(b"\r\n");
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICON: &str = r"C:\Users\u\.desktop-box\folder-white.ico,0";

    fn utf16(text: &str) -> Vec<u8> {
        encode_utf16(text)
    }

    fn decode(bytes: &[u8]) -> String {
        assert_eq!(&bytes[..2], &[0xFF, 0xFE], "always written as UTF-16");
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    /// Stands in for the system code page in tests: the two bytes 0xC7 0xD1 are "한".
    fn fake_ansi(bytes: &[u8]) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i..].starts_with(&[0xC7, 0xD1]) {
                out.push('한');
                i += 2;
            } else {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
        out
    }

    fn whiten(ini: Option<&[u8]>) -> String {
        decode(&with_folder_icon(ini, ICON, fake_ansi))
    }

    #[test]
    fn new_desktop_ini_has_only_our_icon() {
        assert_eq!(
            whiten(None),
            format!("[.ShellClassInfo]\r\nIconResource={ICON}\r\n")
        );
    }

    #[test]
    fn keeps_localized_names_and_adds_the_icon() {
        let ini = "[LocalizedFileNames]\r\n녹화.mp4=@녹화.mp4,0\r\n";
        let out = whiten(Some(&utf16(ini)));
        assert!(out.starts_with("[LocalizedFileNames]\r\n녹화.mp4=@녹화.mp4,0\r\n"));
        assert!(out.ends_with(&format!("[.ShellClassInfo]\r\nIconResource={ICON}\r\n")));
    }

    #[test]
    fn replaces_an_existing_icon_only() {
        let ini = "[.ShellClassInfo]\r\nIconFile=x.ico\r\nIconIndex=2\r\nInfoTip=hi\r\n[Other]\r\na=b\r\n";
        let out = whiten(Some(ini.as_bytes()));
        assert_eq!(
            out,
            format!("[.ShellClassInfo]\r\nInfoTip=hi\r\nIconResource={ICON}\r\n[Other]\r\na=b\r\n")
        );
        // applying again to what was written changes nothing
        let written = with_folder_icon(Some(ini.as_bytes()), ICON, fake_ansi);
        assert_eq!(with_folder_icon(Some(&written), ICON, fake_ansi), written);
    }

    #[test]
    fn ansi_files_become_utf16_with_their_text() {
        // "[A]\r\nk=" + a Korean code page character, then an icon of their own
        let mut ansi = vec![
            b'[', b'A', b']', b'\r', b'\n', b'k', b'=', 0xC7, 0xD1, b'\r', b'\n',
        ];
        ansi.extend_from_slice(b"[.ShellClassInfo]\r\nIconFile=a\r\n");
        assert_eq!(
            whiten(Some(&ansi)),
            format!("[A]\r\nk=한\r\n[.ShellClassInfo]\r\nIconResource={ICON}\r\n")
        );
    }

    #[test]
    fn white_already_only_for_our_utf16_icon() {
        let ours = with_folder_icon(None, ICON, fake_ansi);
        assert!(is_white_already(&ours, ICON));
        // the shell's own formatting of the same entry counts too
        let shell = utf16(&format!("[.ShellClassInfo]\r\n  IconResource={ICON}  \r\n"));
        assert!(is_white_already(&shell, ICON));
        // another icon, or our line in an ANSI file (which Windows ignores), does not
        assert!(!is_white_already(
            &utf16("[.ShellClassInfo]\r\nIconResource=x.ico,0\r\n"),
            ICON
        ));
        assert!(!is_white_already(
            format!("IconResource={ICON}\r\n").as_bytes(),
            ICON
        ));
    }

    #[test]
    fn utf8_files_are_read_as_utf8() {
        let ini = "\u{feff}[LocalizedFileNames]\r\n녹화.mp4=@녹화,0\r\n";
        let out = whiten(Some(ini.as_bytes()));
        assert!(out.starts_with("[LocalizedFileNames]\r\n녹화.mp4=@녹화,0\r\n"));
    }

    #[test]
    fn moves_only_changed_items_still_present() {
        let saved: Layout = [
            ("a".into(), (0, 0)),
            ("b".into(), (0, 100)),
            ("gone".into(), (5, 5)),
        ]
        .into();
        let current: Layout = [
            ("a".into(), (0, 0)),
            ("b".into(), (0, 160)),
            ("new".into(), (9, 9)),
        ]
        .into();
        assert_eq!(moves(&saved, &current), vec![("b".to_owned(), (0, 100))]);
    }
}
