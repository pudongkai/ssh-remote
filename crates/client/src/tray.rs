//! Notification area (tray) icon of the Windows home window. Closing the
//! home window only hides it while the icon is there: a left click or
//! double click shows it again, and the icon's menu has "打开 SSHRemote" and
//! "退出", which quits the app. tray-icon puts the icon back when Explorer
//! restarts (`TaskbarCreated`). macOS has no tray icon; the Dock brings the
//! window back there.

#[cfg_attr(not(windows), allow(dead_code))]
const TOOLTIP: &str = "SSHRemote";
#[cfg_attr(not(windows), allow(dead_code))]
const SHOW_ID: &str = "tray.show";
#[cfg_attr(not(windows), allow(dead_code))]
const QUIT_ID: &str = "tray.quit";

/// What a tray click or menu item asks for.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show and activate the home window.
    Show,
    /// Quit the app, ending the session first.
    Quit,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn action_for_id(id: &str) -> Option<TrayAction> {
    match id {
        SHOW_ID => Some(TrayAction::Show),
        QUIT_ID => Some(TrayAction::Quit),
        _ => None,
    }
}

/// What closing the home window does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Hide,
    Quit,
}

/// Hides the home window, unless nothing could show it again: on Windows
/// that takes the tray icon, so without one closing quits.
pub fn home_close_action(tray_shown: bool) -> CloseAction {
    close_action(cfg!(windows), tray_shown)
}

fn close_action(windows: bool, tray_shown: bool) -> CloseAction {
    match windows && !tray_shown {
        true => CloseAction::Quit,
        false => CloseAction::Hide,
    }
}

#[cfg(windows)]
pub use native::Tray;

#[cfg(windows)]
mod native {
    use std::sync::Arc;

    use anyhow::{Context, Result};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON, SM_CYSMICON};

    use super::{action_for_id, TrayAction, QUIT_ID, SHOW_ID, TOOLTIP};

    /// The application icon group in `packaging/windows/sshr.rc`.
    const ICON_RESOURCE: u16 = 1;

    /// Keeps the icon in the notification area while alive.
    pub struct Tray {
        _icon: TrayIcon,
    }

    impl Tray {
        /// Shows the icon; `on_action` runs on the event loop thread, from
        /// inside its message handling, so it should only post an event.
        /// Only the first call's click handler is kept.
        pub fn install(on_action: impl Fn(TrayAction) + Send + Sync + 'static) -> Result<Tray> {
            let on_action = Arc::new(on_action);
            let on_menu = on_action.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                if let Some(action) = action_for_id(event.id().as_ref()) {
                    on_menu(action);
                }
            })));
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                if shows_home(&event) {
                    on_action(TrayAction::Show);
                }
            }));
            let icon = TrayIconBuilder::new()
                .with_tooltip(TOOLTIP)
                .with_icon(load_icon()?)
                .with_menu(Box::new(context_menu()?))
                .with_menu_on_left_click(false)
                .build()
                .context("cannot add the tray icon")?;
            Ok(Tray { _icon: icon })
        }
    }

    fn context_menu() -> Result<Menu> {
        let menu = Menu::new();
        let show = MenuItem::with_id(SHOW_ID, "打开 SSHRemote", true, None);
        let quit = MenuItem::with_id(QUIT_ID, "退出", true, None);
        menu.append_items(&[&show, &PredefinedMenuItem::separator(), &quit]).context("cannot build the tray menu")?;
        Ok(menu)
    }

    /// The executable's own icon at the small icon size, so no file ships with it.
    fn load_icon() -> Result<Icon> {
        // SAFETY: plain calls.
        let size = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
        let size = match size {
            (w, h) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        };
        Icon::from_resource(ICON_RESOURCE, size).context("cannot load the application icon")
    }

    /// A left click (on release) or left double click; the right button opens the menu.
    fn shows_home(event: &TrayIconEvent) -> bool {
        match event {
            TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => true,
            TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => true,
            _ => false,
        }
    }
}

/// No tray icon outside Windows.
#[cfg(not(windows))]
pub enum Tray {}

#[cfg(not(windows))]
impl Tray {
    pub fn install(_on_action: impl Fn(TrayAction) + Send + Sync + 'static) -> anyhow::Result<Tray> {
        anyhow::bail!("no tray icon on this system")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for_id(SHOW_ID), Some(TrayAction::Show));
        assert_eq!(action_for_id(QUIT_ID), Some(TrayAction::Quit));
        assert_eq!(action_for_id("quit"), None);
        assert_eq!(action_for_id(""), None);
    }

    #[test]
    fn windows_hides_only_with_a_tray_icon() {
        assert_eq!(close_action(true, true), CloseAction::Hide);
        assert_eq!(close_action(true, false), CloseAction::Quit);
    }

    #[test]
    fn macos_always_hides() {
        assert_eq!(close_action(false, false), CloseAction::Hide);
        assert_eq!(close_action(false, true), CloseAction::Hide);
    }
}
