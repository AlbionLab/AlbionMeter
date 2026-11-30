//! The meter's icon in the notification area (Windows) or the StatusNotifierItem tray (Linux): it keeps the meter
//! reachable while its window is hidden. A click opens the window; the menu opens it, shows or hides the overlay, and
//! quits. Its actions reach the controller on the UI thread.

use crate::controller;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Open,
    ToggleOverlay,
    Quit,
}

/// The menu's labels, already translated.
#[derive(Clone)]
pub struct Labels {
    pub open: String,
    pub overlay: String,
    pub quit: String,
}

fn act(action: Action) {
    let _ = slint::invoke_from_event_loop(move || controller::with_controller(|controller| controller.tray_action(action)));
}

/// The AlbionLab logo at `size` × `size`, RGBA.
fn logo(size: u32) -> Vec<u8> {
    let decoded = image::load_from_memory_with_format(include_bytes!("../assets/icon.png"), image::ImageFormat::Png).map(|image| image.to_rgba8());
    match decoded {
        Ok(rgba) => image::imageops::resize(&rgba, size, size, image::imageops::FilterType::Triangle).into_raw(),
        Err(_) => vec![0; (size * size * 4) as usize],
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Action, Labels, act, logo};
    use ksni::blocking::TrayMethods;

    struct Item {
        labels: Labels,
        icons: Vec<ksni::Icon>,
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "albion-meter".into()
        }

        fn title(&self) -> String {
            "Albion Meter".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icons.clone()
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            act(Action::Open);
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            let item = |label: &str, action: Action| {
                ksni::menu::StandardItem { label: label.into(), activate: Box::new(move |_: &mut Self| act(action)), ..Default::default() }.into()
            };
            vec![item(&self.labels.open, Action::Open), item(&self.labels.overlay, Action::ToggleOverlay), ksni::MenuItem::Separator, item(&self.labels.quit, Action::Quit)]
        }
    }

    pub struct Tray(ksni::blocking::Handle<Item>);

    /// None where no tray host runs (some GNOME setups without the AppIndicator extension).
    pub fn start(labels: Labels) -> Option<Tray> {
        // ARGB in network order, as StatusNotifierItem wants it.
        let icons = [32, 64]
            .into_iter()
            .map(|size| {
                let data = logo(size).as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [a, r, g, b]).collect();
                ksni::Icon { width: size as i32, height: size as i32, data }
            })
            .collect();
        match (Item { labels, icons }).spawn() {
            Ok(handle) => Some(Tray(handle)),
            Err(error) => {
                eprintln!("tray: unavailable ({error})");
                None
            }
        }
    }

    impl Tray {
        pub fn set_labels(&self, labels: Labels) {
            self.0.update(|item| item.labels = labels);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{Action, Labels, act, logo};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    pub struct Tray {
        _icon: tray_icon::TrayIcon,
        open: MenuItem,
        overlay: MenuItem,
        quit: MenuItem,
    }

    /// Created on the UI thread, whose message loop (winit's) the icon's hidden window needs.
    pub fn start(labels: Labels) -> Option<Tray> {
        let (open, overlay, quit) = (MenuItem::with_id("open", &labels.open, true, None), MenuItem::with_id("overlay", &labels.overlay, true, None), MenuItem::with_id("quit", &labels.quit, true, None));
        let menu = Menu::new();
        menu.append_items(&[&open, &overlay, &PredefinedMenuItem::separator(), &quit]).ok()?;
        let icon = tray_icon::Icon::from_rgba(logo(32), 32, 32).ok()?;
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| match event.id.as_ref() {
            "open" => act(Action::Open),
            "overlay" => act(Action::ToggleOverlay),
            "quit" => act(Action::Quit),
            _ => {}
        })));
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                act(Action::Open);
            }
        }));
        let built = TrayIconBuilder::new().with_icon(icon).with_tooltip("Albion Meter").with_menu(Box::new(menu)).with_menu_on_left_click(false).build();
        match built {
            Ok(icon) => Some(Tray { _icon: icon, open, overlay, quit }),
            Err(error) => {
                eprintln!("tray: unavailable ({error})");
                None
            }
        }
    }

    impl Tray {
        pub fn set_labels(&self, labels: Labels) {
            self.open.set_text(&labels.open);
            self.overlay.set_text(&labels.overlay);
            self.quit.set_text(&labels.quit);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::Labels;

    pub struct Tray;

    pub fn start(_labels: Labels) -> Option<Tray> {
        None
    }

    impl Tray {
        pub fn set_labels(&self, _labels: Labels) {}
    }
}

pub use platform::{Tray, start};
