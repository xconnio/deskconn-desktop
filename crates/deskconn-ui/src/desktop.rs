//! Registers an app with a Linux desktop: an entry and an icon in the user's data directory,
//! as the desktop finds the window's icon by its app ID. This also lists the app among the others,
//! to start from there.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// What the desktop is told of an app.
pub struct Entry {
    /// The app ID its windows have, which the entry and the icon are named after.
    pub app_id: &'static str,
    /// The name the desktop shows it by.
    pub name: &'static str,
    /// What kind of app it is, as "Terminal", for a search to find it by; empty for none.
    pub generic_name: &'static str,
    pub comment: &'static str,
    /// More words for a search to find it by, each followed by a semicolon; empty for none.
    pub keywords: &'static str,
    /// Its icon, a 512px PNG.
    pub icon: &'static [u8],
    /// Its categories, each followed by a semicolon.
    pub categories: &'static str,
    /// The scheme of the links it opens, given it as its argument; empty for none.
    pub scheme: &'static str,
}

/// Writes the desktop entry and the icon, unless they're there or the app is a snap. The entry
/// starts the executable it already does while that's still there, else this one: rewriting it
/// has GNOME Shell load the app again, and lose track of the windows open, when another copy of
/// the app is started.
pub fn register(app: &Entry) -> Result<()> {
    let Entry { app_id, icon, .. } = app;
    // A snap comes with its own.
    if std::env::var_os("SNAP").is_some() {
        return Ok(());
    }
    let data = dirs::data_dir().context("no data directory")?;
    let path = data.join("applications").join(format!("{app_id}.desktop"));
    let registered = std::fs::read_to_string(&path)
        .ok()
        .and_then(|entry| registered_exe(&entry))
        .filter(|exe| is_executable(exe));
    let exe = match registered {
        Some(exe) => exe,
        None => {
            let exe = std::env::current_exe().context("find the executable")?;
            // Not one deleted while it runs, as when it's rebuilt, which no entry can start.
            if !is_executable(&exe) {
                return Ok(());
            }
            exe
        }
    };
    write_if_changed(&path, entry_text(app, &exe).as_bytes())?;
    if !app.scheme.is_empty() {
        // For the desktop to find it by its scheme.
        let _ = std::process::Command::new("update-desktop-database")
            .arg(data.join("applications"))
            .status();
    }
    write_if_changed(
        &data.join("icons/hicolor/512x512/apps").join(format!("{app_id}.png")),
        icon,
    )
}

/// The desktop entry for the app, started by exe.
fn entry_text(app: &Entry, exe: &Path) -> String {
    let Entry {
        app_id,
        name,
        generic_name,
        comment,
        keywords,
        categories,
        scheme,
        ..
    } = app;
    // A key that's empty is left out.
    let optional = |key: &str, value: &str| {
        if value.is_empty() {
            String::new()
        } else {
            format!("{key}={value}\n")
        }
    };
    let (link, mime_type) = match *scheme {
        "" => ("", String::new()),
        scheme => (" %u", format!("x-scheme-handler/{scheme};")),
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         {}\
         Comment={comment}\n\
         {}\
         Exec={}{link}\n\
         Icon={app_id}\n\
         StartupWMClass={app_id}\n\
         Categories={categories}\n\
         {}",
        optional("GenericName", generic_name),
        optional("Keywords", keywords),
        exec_quote(&exe.to_string_lossy()),
        optional("MimeType", &mime_type)
    )
}

/// Quotes path for a desktop entry's Exec key: in double quotes, with the characters special
/// there escaped, and the backslashes of those escapes escaped again, as the key's a string.
/// A percent sign doubles, as it starts a field code.
fn exec_quote(path: &str) -> String {
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.push_str("\\\\"),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// The executable an entry's Exec key starts, as `exec_quote` has it.
fn registered_exe(entry: &str) -> Option<PathBuf> {
    let exec = entry.lines().find_map(|line| line.strip_prefix("Exec="))?;
    let exec = exec.strip_suffix(" %u").unwrap_or(exec);
    let quoted = exec.strip_prefix('"')?.strip_suffix('"')?;
    let mut path = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            // An escape, of two backslashes, and the character escaped.
            '\\' => {
                if chars.next() != Some('\\') {
                    return None;
                }
                path.push(chars.next()?);
            }
            '%' => {
                if chars.next() != Some('%') {
                    return None;
                }
                path.push('%');
            }
            _ => path.push(c),
        }
    }
    Some(path.into())
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Writes contents to path, unless they're there already. The file is replaced whole, so that
/// the desktop, which watches it, never reads it half written; one that's a link has its target
/// replaced, keeping the link.
fn write_if_changed(path: &Path, contents: &[u8]) -> Result<()> {
    if std::fs::read(path).is_ok_and(|current| current == contents) {
        return Ok(());
    }
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).with_context(|| format!("follow {}", path.display()))?
        }
        _ => path.to_owned(),
    };
    let dir = target.parent().expect("the file is in a directory");
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // A name of this process's own, as another copy of the app may be writing the same file.
    let name = target.file_name().expect("the file has a name").to_string_lossy();
    let temporary = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = std::fs::write(&temporary, contents)
        .with_context(|| format!("write {}", temporary.display()))
        .and_then(|()| {
            std::fs::rename(&temporary, &target)
                .with_context(|| format!("rename {} to {}", temporary.display(), target.display()))
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(
            exec_quote("/home/me/deskconn-terminal"),
            r#""/home/me/deskconn-terminal""#
        );
        assert_eq!(exec_quote("/home/me/my $apps/x"), r#""/home/me/my \\$apps/x""#);
        assert_eq!(exec_quote("/home/me/100%/x"), r#""/home/me/100%%/x""#);
    }

    #[test]
    fn the_registered_executable_is_read_back() {
        for path in ["/home/me/deskconn-terminal", "/home/me/my $apps/\"x`\\/100%"] {
            let entry = format!("[Desktop Entry]\nExec={}\nIcon=x\n", exec_quote(path));
            assert_eq!(registered_exe(&entry), Some(PathBuf::from(path)));
            let entry = entry.replace("\nIcon", " %u\nIcon");
            assert_eq!(registered_exe(&entry), Some(PathBuf::from(path)));
        }
        assert_eq!(registered_exe("[Desktop Entry]\nExec=deskconn-terminal\n"), None);
    }

    #[test]
    fn the_entry_leaves_out_empty_keys() {
        let app = Entry {
            app_id: "io.example.app",
            name: "App",
            generic_name: "",
            comment: "An app",
            keywords: "",
            icon: &[],
            categories: "Utility;",
            scheme: "",
        };
        let exe = Path::new("/home/me/app");
        assert_eq!(
            entry_text(&app, exe),
            "[Desktop Entry]\nType=Application\nName=App\nComment=An app\nExec=\"/home/me/app\"\n\
             Icon=io.example.app\nStartupWMClass=io.example.app\nCategories=Utility;\n"
        );
        let app = Entry {
            generic_name: "Thing",
            keywords: "a;b;",
            scheme: "thing",
            ..app
        };
        assert_eq!(
            entry_text(&app, exe),
            "[Desktop Entry]\nType=Application\nName=App\nGenericName=Thing\nComment=An app\n\
             Keywords=a;b;\nExec=\"/home/me/app\" %u\nIcon=io.example.app\n\
             StartupWMClass=io.example.app\nCategories=Utility;\nMimeType=x-scheme-handler/thing;\n"
        );
    }
}
