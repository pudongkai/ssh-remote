//! Menu bar "设置" menu: video quality and frame rate, applied while connected.
//! macOS only; elsewhere the home window changes them (a window menu bar on
//! Windows would take the Alt key from the remote), so the item ids and
//! actions go unused there.

use sshr_proto::Quality;

use crate::cli::quality_name;

/// Frame rates offered in the menu; `--fps` may still pick another one.
pub const FPS_CHOICES: [u32; 3] = [15, 30, 60];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const QUIT_ID: &str = "quit";

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Quality(Quality),
    Fps(u32),
    Quit,
}

/// Display name of each quality.
pub fn quality_label(quality: Quality) -> &'static str {
    match quality {
        Quality::Standard => "标准",
        Quality::High => "高清",
        Quality::Original => "原画",
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn quality_id(quality: Quality) -> String {
    format!("quality.{}", quality_name(quality))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn fps_id(fps: u32) -> String {
    format!("fps.{fps}")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The action of the menu item with this id.
pub fn action_for_id(id: &str) -> Option<MenuAction> {
    if id == QUIT_ID {
        return Some(MenuAction::Quit);
    }
    if let Some(name) = id.strip_prefix("quality.") {
        return Quality::ALL.into_iter().find(|q| quality_name(*q) == name).map(MenuAction::Quality);
    }
    let fps = id.strip_prefix("fps.")?.parse().ok()?;
    FPS_CHOICES.contains(&fps).then_some(MenuAction::Fps(fps))
}

#[cfg(target_os = "macos")]
pub use native::SettingsMenu;

#[cfg(target_os = "macos")]
mod native {
    use anyhow::Result;
    use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use sshr_proto::Quality;

    use super::*;

    pub struct SettingsMenu {
        _menu: Menu,
        quality: Vec<(Quality, CheckMenuItem)>,
        fps: Vec<(u32, CheckMenuItem)>,
    }

    impl SettingsMenu {
        /// Sets the app's menu bar and passes clicks to `on_action`. Needs a
        /// running event loop, since the menu bar belongs to NSApp.
        pub fn install(on_action: impl Fn(MenuAction) + Send + Sync + 'static) -> Result<Self> {
            let app = Submenu::new("SSH Remote", true);
            app.append(&MenuItem::new(concat!("版本 ", env!("CARGO_PKG_VERSION")), false, None))?;
            app.append(&PredefinedMenuItem::separator())?;
            // No key equivalents anywhere: shortcuts such as Cmd+Q go to the remote.
            app.append(&MenuItem::with_id(QUIT_ID, "退出 SSH Remote", true, None))?;
            let quality: Vec<_> = Quality::ALL
                .into_iter()
                .map(|q| (q, CheckMenuItem::with_id(quality_id(q), quality_label(q), true, false, None)))
                .collect();
            let fps: Vec<_> = FPS_CHOICES
                .into_iter()
                .map(|f| (f, CheckMenuItem::with_id(fps_id(f), format!("{f} fps"), true, false, None)))
                .collect();
            let settings = Submenu::new("设置", true);
            settings.append(&MenuItem::new("画质", false, None))?;
            for (_, item) in &quality {
                settings.append(item)?;
            }
            settings.append(&PredefinedMenuItem::separator())?;
            settings.append(&MenuItem::new("帧率", false, None))?;
            for (_, item) in &fps {
                settings.append(item)?;
            }
            let menu = Menu::new();
            menu.append_items(&[&app, &settings])?;
            menu.init_for_nsapp();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                if let Some(action) = action_for_id(event.id().as_ref()) {
                    on_action(action);
                }
            })));
            Ok(SettingsMenu { _menu: menu, quality, fps })
        }

        /// Checks the items matching the settings in effect.
        pub fn show(&self, quality: Quality, fps: u32) {
            for (q, item) in &self.quality {
                item.set_checked(*q == quality);
            }
            for (f, item) in &self.fps {
                item.set_checked(*f == fps);
            }
        }
    }
}

/// No menu bar outside macOS.
#[cfg(not(target_os = "macos"))]
pub struct SettingsMenu;

#[cfg(not(target_os = "macos"))]
impl SettingsMenu {
    pub fn install(_on_action: impl Fn(MenuAction) + Send + Sync + 'static) -> anyhow::Result<Self> {
        Ok(SettingsMenu)
    }

    pub fn show(&self, _quality: Quality, _fps: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_map_back_to_actions() {
        for quality in Quality::ALL {
            assert_eq!(action_for_id(&quality_id(quality)), Some(MenuAction::Quality(quality)));
        }
        for fps in FPS_CHOICES {
            assert_eq!(action_for_id(&fps_id(fps)), Some(MenuAction::Fps(fps)));
        }
        assert_eq!(action_for_id(QUIT_ID), Some(MenuAction::Quit));
        assert_eq!(action_for_id("fps.7"), None);
        assert_eq!(action_for_id("quality.ultra"), None);
        assert_eq!(action_for_id("other"), None);
    }
}
