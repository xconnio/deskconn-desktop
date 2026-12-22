//! The icon and color of each kind of file, as DeskConn's web app has them, for a dark window.

use gpui::{Hsla, ImageFormat, Rgba, rgb};

use crate::source::Entry;

/// How an entry looks: its icon, on a tile.
pub struct Look {
    pub icon: &'static str,
    pub color: Rgba,
    pub tile: Hsla,
}

pub fn look(entry: &Entry) -> Look {
    if entry.is_dir {
        return Look {
            icon: "icons/folder-fill.svg",
            color: rgb(0xcbd5e1),
            tile: rgb(0x334155).into(),
        };
    }
    let (icon, color) = match extension(&entry.name).as_str() {
        _ if entry.is_symlink => ("icons/link.svg", 0xa78bfa),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => ("icons/file-image.svg", 0xf472b6),
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" | "bz2" => ("icons/file-archive.svg", 0xfb923c),
        "mp3" | "ogg" | "wav" | "flac" | "aac" | "m4a" | "opus" => ("icons/file-audio.svg", 0x60a5fa),
        "mp4" | "webm" | "mov" | "ogv" | "avi" | "mkv" => ("icons/file-video.svg", 0x818cf8),
        "pdf" => ("icons/file-pdf.svg", 0xf87171),
        "json" | "yaml" | "yml" | "toml" | "xml" | "ini" | "conf" | "env" => ("icons/file-config.svg", 0x34d399),
        "md" | "txt" | "log" => ("icons/file-text.svg", 0x94a3b8),
        "sh" | "bash" | "zsh" | "py" | "js" | "ts" | "jsx" | "tsx" | "go" | "rs" | "c" | "cpp" | "h" | "hpp"
        | "java" | "rb" | "php" | "vue" | "svelte" | "sql" | "css" | "html" | "htm" => {
            ("icons/file-code.svg", 0xa855f7)
        }
        _ => ("icons/file.svg", 0x94a3b8),
    };
    let color = rgb(color);
    Look {
        icon,
        color,
        tile: Hsla::from(color).opacity(0.15),
    }
}

/// Whether the machine makes a thumbnail of a file: of images but SVGs, videos and PDFs.
pub fn has_thumbnail(entry: &Entry) -> bool {
    let is_image = image_format(&entry.name).is_some_and(|format| format != ImageFormat::Svg);
    let is_other = matches!(extension(&entry.name).as_str(), "heic" | "heif" | "pdf");
    !entry.is_dir && (is_image || is_video(&entry.name) || is_other)
}

pub fn is_video(name: &str) -> bool {
    media_type(name).is_some_and(|kind| kind.starts_with("video/"))
}

/// The format of an image that can be shown, by its name.
pub fn image_format(name: &str) -> Option<ImageFormat> {
    Some(match extension(name).as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

/// The type of a video, or of audio, to be played, by its name.
pub fn media_type(name: &str) -> Option<&'static str> {
    Some(match extension(name).as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ogv" => "video/ogg",
        "avi" => "video/x-msvideo",
        "mkv" => "video/x-matroska",
        "flv" => "video/x-flv",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "m4a" => "audio/mp4",
        _ => return None,
    })
}

fn extension(name: &str) -> String {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    extension.unwrap_or_default().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_look_like_their_kind() {
        let entry = |name: &str, is_dir: bool| -> Entry {
            serde_json::from_value(serde_json::json!({ "name": name, "path": name, "is_dir": is_dir })).unwrap()
        };
        let icon = |name| look(&entry(name, false)).icon;
        assert_eq!(icon("a.b.JPG"), "icons/file-image.svg");
        assert_eq!(icon("main.rs"), "icons/file-code.svg");
        assert_eq!(icon("Makefile"), "icons/file.svg");
        assert_eq!(look(&entry("photos.png", true)).icon, "icons/folder-fill.svg");
        assert!(has_thumbnail(&entry("a.pdf", false)));
        assert!(has_thumbnail(&entry("a.tiff", false)) && has_thumbnail(&entry("a.3gp", false)));
        assert!(!has_thumbnail(&entry("photos.png", true)));
        assert!(!has_thumbnail(&entry("a.svg", false)) && !has_thumbnail(&entry("a.mp3", false)));
        assert_eq!(image_format("a.JPEG"), Some(ImageFormat::Jpeg));
        assert_eq!(media_type("a.MKV"), Some("video/x-matroska"));
        assert!(image_format("jpeg").is_none() && media_type("a.png").is_none());
        // Every icon is one there is.
        for name in [
            "a.png", "a.zip", "a.mp3", "a.mp4", "a.pdf", "a.json", "a.md", "a.go", "a",
        ] {
            let icon = gpui::AssetSource::load(&deskconn_ui::Assets, icon(name)).unwrap();
            assert!(icon.is_some(), "{name}");
        }
    }
}
