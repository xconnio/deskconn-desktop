//! What the DeskConn apps' windows share: their frame and title bar, their buttons, tooltips and
//! theme, and their registration with a Linux desktop.

pub mod confirm;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod desktop;
pub mod field;
pub mod scrollbar;
pub mod theme;
pub mod widgets;
pub mod window;
pub mod zoom;

gpui::actions!(
    app,
    [
        /// Closes the window, and so quits the app.
        Quit
    ]
);

/// The icons the apps' buttons show, built in: `icons/<name>.svg`.
pub struct Assets;

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let icon: &'static [u8] = match path {
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg"),
            "icons/minus.svg" => include_bytes!("../assets/icons/minus.svg"),
            "icons/chevron-down.svg" => include_bytes!("../assets/icons/chevron-down.svg"),
            "icons/chevron-right.svg" => include_bytes!("../assets/icons/chevron-right.svg"),
            "icons/chevron-left.svg" => include_bytes!("../assets/icons/chevron-left.svg"),
            "icons/close.svg" => include_bytes!("../assets/icons/close.svg"),
            "icons/terminal.svg" => include_bytes!("../assets/icons/terminal.svg"),
            "icons/settings.svg" => include_bytes!("../assets/icons/settings.svg"),
            "icons/user.svg" => include_bytes!("../assets/icons/user.svg"),
            "icons/sidebar.svg" => include_bytes!("../assets/icons/sidebar.svg"),
            "icons/deskconn.svg" => include_bytes!("../assets/icons/deskconn.svg"),
            "icons/machines.svg" => include_bytes!("../assets/icons/machines.svg"),
            "icons/review.svg" => include_bytes!("../assets/icons/review.svg"),
            "icons/refresh.svg" => include_bytes!("../assets/icons/refresh.svg"),
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg"),
            "icons/arrow-up.svg" => include_bytes!("../assets/icons/arrow-up.svg"),
            "icons/arrow-left.svg" => include_bytes!("../assets/icons/arrow-left.svg"),
            "icons/arrow-right.svg" => include_bytes!("../assets/icons/arrow-right.svg"),
            "icons/file.svg" => include_bytes!("../assets/icons/file.svg"),
            "icons/folder-plus.svg" => include_bytes!("../assets/icons/folder-plus.svg"),
            "icons/upload.svg" => include_bytes!("../assets/icons/upload.svg"),
            // Of Bootstrap Icons, as DeskConn's web app has them.
            "icons/folder-fill.svg" => include_bytes!("../assets/icons/folder-fill.svg"),
            "icons/link.svg" => include_bytes!("../assets/icons/link.svg"),
            "icons/file-image.svg" => include_bytes!("../assets/icons/file-image.svg"),
            "icons/file-archive.svg" => include_bytes!("../assets/icons/file-archive.svg"),
            "icons/file-audio.svg" => include_bytes!("../assets/icons/file-audio.svg"),
            "icons/file-video.svg" => include_bytes!("../assets/icons/file-video.svg"),
            "icons/file-pdf.svg" => include_bytes!("../assets/icons/file-pdf.svg"),
            "icons/file-config.svg" => include_bytes!("../assets/icons/file-config.svg"),
            "icons/file-text.svg" => include_bytes!("../assets/icons/file-text.svg"),
            "icons/file-code.svg" => include_bytes!("../assets/icons/file-code.svg"),
            "icons/house.svg" => include_bytes!("../assets/icons/house.svg"),
            "icons/folder-open.svg" => include_bytes!("../assets/icons/folder-open.svg"),
            "icons/new-tab.svg" => include_bytes!("../assets/icons/new-tab.svg"),
            "icons/download.svg" => include_bytes!("../assets/icons/download.svg"),
            "icons/clipboard.svg" => include_bytes!("../assets/icons/clipboard.svg"),
            "icons/scissors.svg" => include_bytes!("../assets/icons/scissors.svg"),
            "icons/paste.svg" => include_bytes!("../assets/icons/paste.svg"),
            "icons/pencil.svg" => include_bytes!("../assets/icons/pencil.svg"),
            "icons/trash.svg" => include_bytes!("../assets/icons/trash.svg"),
            "icons/eye.svg" => include_bytes!("../assets/icons/eye.svg"),
            "icons/save.svg" => include_bytes!("../assets/icons/save.svg"),
            "icons/search.svg" => include_bytes!("../assets/icons/search.svg"),
            "icons/split.svg" => include_bytes!("../assets/icons/split.svg"),
            "icons/file-plus.svg" => include_bytes!("../assets/icons/file-plus.svg"),
            "icons/file-diff.svg" => include_bytes!("../assets/icons/file-diff.svg"),
            "icons/save-as.svg" => include_bytes!("../assets/icons/save-as.svg"),
            "icons/folder-x.svg" => include_bytes!("../assets/icons/folder-x.svg"),
            "icons/house-fill.svg" => include_bytes!("../assets/icons/house-fill.svg"),
            "icons/chevron-up.svg" => include_bytes!("../assets/icons/chevron-up.svg"),
            "icons/arrow-down.svg" => include_bytes!("../assets/icons/arrow-down.svg"),
            "icons/file-open.svg" => include_bytes!("../assets/icons/file-open.svg"),
            _ => return Ok(None),
        };
        Ok(Some(icon.into()))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}
