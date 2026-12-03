mod airpods;
mod extension;
mod icons;
mod settings;
pub mod tray;
pub mod video_cache;
pub mod window;

use crate::bluetooth::managers::DeviceManagers;
use crate::events::BackendEvent;
use crate::gnome_ui::window::PrettypodsWindow;
use adw::prelude::*;
use gtk::glib;
use log::{debug, warn};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};

pub const APP_ID: &str = "dev.auxy.prettypods";
const APP_ICON_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon_256.png"));

fn user_data_home() -> Option<PathBuf> {
    env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
}

/// Ensures the desktop entry and hicolor app icon are installed in the user's
/// XDG data directory so Wayland/GNOME Shell docks match `dev.auxy.prettypods`
/// to `assets/icon.png` even when launched directly without a system install.
fn ensure_desktop_icon() {
    if Path::new("/.flatpak-info").exists() {
        return;
    }
    let Some(data_home) = user_data_home() else {
        return;
    };

    let icon_path = data_home
        .join("icons")
        .join("hicolor")
        .join("256x256")
        .join("apps")
        .join(format!("{APP_ID}.png"));

    let mut icon_updated = false;
    let icon_matches = fs::read(&icon_path)
        .map(|existing| existing == APP_ICON_PNG)
        .unwrap_or(false);
    if !icon_matches {
        if let Some(parent) = icon_path.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            warn!("Failed to create icon directory {:?}: {}", parent, e);
        } else if let Err(e) = fs::write(&icon_path, APP_ICON_PNG) {
            warn!("Failed to install app icon {:?}: {}", icon_path, e);
        } else {
            icon_updated = true;
            debug!("Installed dock icon to {:?}", icon_path);
        }
    }

    let system_desktop = Path::new("/usr/share/applications").join(format!("{APP_ID}.desktop"));
    let user_desktop = data_home
        .join("applications")
        .join(format!("{APP_ID}.desktop"));

    if !system_desktop.exists() && !user_desktop.exists() {
        let exec = env::current_exe()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "prettypods".to_string());
        let desktop_contents = format!(
            "[Desktop Entry]\nName=Prettypods\nExec={exec}\nIcon={APP_ID}\nType=Application\nCategories=Utility;\nStartupWMClass={APP_ID}\n"
        );
        if let Some(parent) = user_desktop.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            warn!(
                "Failed to create applications directory {:?}: {}",
                parent, e
            );
        } else if let Err(e) = fs::write(&user_desktop, desktop_contents) {
            warn!("Failed to install desktop entry {:?}: {}", user_desktop, e);
        } else {
            debug!("Installed desktop entry to {:?}", user_desktop);
        }
    }

    if icon_updated {
        let hicolor_dir = data_home.join("icons").join("hicolor");
        let _ = std::process::Command::new("gtk-update-icon-cache")
            .args(["-f", "-t"])
            .arg(&hicolor_dir)
            .status();
    }
}

pub fn start_ui(
    mut backend_rx: broadcast::Receiver<BackendEvent>,
    rt_handle: tokio::runtime::Handle,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
    start_minimized: bool,
    enable_tray: bool,
) -> glib::ExitCode {
    ensure_desktop_icon();

    let app = adw::Application::builder().application_id(APP_ID).build();

    let (ui_tx, ui_rx) = async_channel::unbounded::<BackendEvent>();
    {
        let ui_tx = ui_tx.clone();
        rt_handle.spawn(async move {
            loop {
                match backend_rx.recv().await {
                    Ok(ev) => {
                        if ui_tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        debug!("UI event forwarder lagged by {} messages", n);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    let main_window: Rc<RefCell<Option<Rc<PrettypodsWindow>>>> = Rc::new(RefCell::new(None));
    let hold_guard: Rc<RefCell<Option<gtk::gio::ApplicationHoldGuard>>> =
        Rc::new(RefCell::new(None));
    let ui_rx_slot = Rc::new(RefCell::new(Some(ui_rx)));
    let first_activate = Rc::new(Cell::new(true));

    {
        let main_window = Rc::clone(&main_window);
        let hold_guard = Rc::clone(&hold_guard);
        let ui_rx_slot = Rc::clone(&ui_rx_slot);
        let first_activate = Rc::clone(&first_activate);

        app.connect_activate(move |app| {
            gtk::Window::set_default_icon_name(APP_ID);

            if enable_tray && hold_guard.borrow().is_none() {
                *hold_guard.borrow_mut() = Some(app.hold());
            }

            if main_window.borrow().is_none() {
                let rx = ui_rx_slot
                    .borrow_mut()
                    .take()
                    .expect("UI event receiver already taken");
                let win = PrettypodsWindow::new(
                    app,
                    rx,
                    rt_handle.clone(),
                    Arc::clone(&device_managers),
                    enable_tray,
                );
                *main_window.borrow_mut() = Some(win);
            }

            let is_initial = first_activate.replace(false);
            if !(is_initial && start_minimized)
                && let Some(win) = main_window.borrow().as_ref()
            {
                win.window.present();
            }
        });
    }

    // Pass empty args so GTK/GApplication doesn't reject clap's CLI flags
    app.run_with_args::<&str>(&[])
}
