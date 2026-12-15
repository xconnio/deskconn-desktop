//! What the DeskConn apps' windows share: their frame and title bar, their buttons, tooltips and
//! theme, and their registration with a Linux desktop.

pub mod confirm;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod desktop;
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
            "icons/close.svg" => include_bytes!("../assets/icons/close.svg"),
            "icons/terminal.svg" => include_bytes!("../assets/icons/terminal.svg"),
            "icons/settings.svg" => include_bytes!("../assets/icons/settings.svg"),
            "icons/user.svg" => include_bytes!("../assets/icons/user.svg"),
            "icons/sidebar.svg" => include_bytes!("../assets/icons/sidebar.svg"),
            "icons/deskconn.svg" => include_bytes!("../assets/icons/deskconn.svg"),
            "icons/review.svg" => include_bytes!("../assets/icons/review.svg"),
            "icons/refresh.svg" => include_bytes!("../assets/icons/refresh.svg"),
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg"),
            "icons/arrow-up.svg" => include_bytes!("../assets/icons/arrow-up.svg"),
            _ => return Ok(None),
        };
        Ok(Some(icon.into()))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}
