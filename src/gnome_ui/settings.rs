use crate::gnome_ui::extension;
use crate::utils::{load_app_settings, save_app_settings};
use adw::prelude::*;
use log::error;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub fn present_settings_dialog<F>(parent: &adw::ApplicationWindow, on_extension_changed: F)
where
    F: Fn(bool) + 'static,
{
    let settings = Rc::new(RefCell::new(load_app_settings()));

    let dialog = adw::PreferencesDialog::builder()
        .title("Preferences")
        .build();

    let page = adw::PreferencesPage::builder()
        .title("General")
        .icon_name("preferences-system-symbolic")
        .build();

    let controls_group = adw::PreferencesGroup::builder().title("Controls").build();

    let stem_row = adw::SwitchRow::builder()
        .title("Stem Press Track Control")
        .subtitle("Double press = next track, triple press = previous track. Disable if your environment handles AirPods AVRCP commands natively.")
        .active(settings.borrow().stem_control)
        .build();

    {
        let settings = Rc::clone(&settings);
        stem_row.connect_active_notify(move |row| {
            let mut s = settings.borrow_mut();
            s.stem_control = row.is_active();
            save_app_settings(&s);
        });
    }

    controls_group.add(&stem_row);
    page.add(&controls_group);

    if extension::is_gnome_desktop() || extension::is_extension_installed() {
        let ext_group = adw::PreferencesGroup::builder()
            .title("GNOME Shell Extension")
            .build();

        let user_installed = extension::is_user_extension_installed();
        let system_only = !user_installed && extension::is_system_extension_installed();

        let ext_row = adw::ActionRow::builder()
            .title("Top Bar Extension")
            .subtitle(if user_installed {
                "Installed for the current user."
            } else if system_only {
                "Installed system-wide."
            } else {
                "Not installed."
            })
            .build();

        if !system_only {
            let action_btn = gtk::Button::builder()
                .label(if user_installed {
                    "Uninstall"
                } else {
                    "Install"
                })
                .valign(gtk::Align::Center)
                .build();
            if user_installed {
                action_btn.add_css_class("destructive-action");
            }

            let is_installed = Rc::new(Cell::new(user_installed));
            let row_ref = ext_row.clone();
            let dialog_ref = dialog.clone();
            action_btn.connect_clicked(move |btn| {
                if is_installed.get() {
                    match extension::uninstall_extension() {
                        Ok(()) => {
                            is_installed.set(false);
                            row_ref.set_subtitle("Not installed.");
                            btn.set_label("Install");
                            btn.remove_css_class("destructive-action");
                            dialog_ref
                                .add_toast(adw::Toast::new("GNOME Shell extension uninstalled"));
                            on_extension_changed(false);
                        }
                        Err(e) => {
                            error!("Failed to uninstall GNOME Shell extension: {}", e);
                            dialog_ref.add_toast(adw::Toast::new(&format!(
                                "Failed to uninstall extension: {}",
                                e
                            )));
                        }
                    }
                } else {
                    match extension::install_extension() {
                        Ok(_) => {
                            is_installed.set(true);
                            row_ref.set_subtitle("Installed. Log out and back in to load it.");
                            btn.set_label("Uninstall");
                            btn.add_css_class("destructive-action");
                            dialog_ref.add_toast(adw::Toast::new(
                                "Extension installed. Log out and back in to load it.",
                            ));
                            on_extension_changed(true);
                        }
                        Err(e) => {
                            error!("Failed to install GNOME Shell extension: {}", e);
                            dialog_ref.add_toast(adw::Toast::new(&format!(
                                "Failed to install extension: {}",
                                e
                            )));
                        }
                    }
                }
            });

            ext_row.add_suffix(&action_btn);
        }

        ext_group.add(&ext_row);
        page.add(&ext_group);
    }

    dialog.add(&page);
    dialog.present(Some(parent));
}
