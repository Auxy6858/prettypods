use gtk::gio;
use gtk::gio::prelude::*;
use log::{debug, info, warn};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const EXTENSION_UUID: &str = "prettypods@auxy";

const EXTENSION_FILES: &[(&str, &[u8])] = &[
    (
        "extension.js",
        include_bytes!("../../gnome-extension/prettypods@auxy/extension.js"),
    ),
    (
        "metadata.json",
        include_bytes!("../../gnome-extension/prettypods@auxy/metadata.json"),
    ),
    (
        "stylesheet.css",
        include_bytes!("../../gnome-extension/prettypods@auxy/stylesheet.css"),
    ),
    (
        "LICENSE",
        include_bytes!("../../gnome-extension/prettypods@auxy/LICENSE"),
    ),
    (
        "icons/Adaptive.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Adaptive.svg"),
    ),
    (
        "icons/AirPod L.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/AirPod L.svg"),
    ),
    (
        "icons/AirPod R.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/AirPod R.svg"),
    ),
    (
        "icons/AirPods.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/AirPods.svg"),
    ),
    (
        "icons/Case.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Case.svg"),
    ),
    (
        "icons/Cross.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Cross.svg"),
    ),
    (
        "icons/Go.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Go.svg"),
    ),
    (
        "icons/Noise Cancelling.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Noise Cancelling.svg"),
    ),
    (
        "icons/Regular.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Regular.svg"),
    ),
    (
        "icons/Transparency.svg",
        include_bytes!("../../gnome-extension/prettypods@auxy/icons/Transparency.svg"),
    ),
];

pub fn is_gnome_desktop() -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .filter_map(|key| env::var(key).ok())
    .any(|val| val.to_ascii_lowercase().contains("gnome"))
}

pub fn user_extension_dir() -> Option<PathBuf> {
    let data_home = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/share"))
        })?;
    Some(
        data_home
            .join("gnome-shell")
            .join("extensions")
            .join(EXTENSION_UUID),
    )
}

pub fn is_user_extension_installed() -> bool {
    user_extension_dir()
        .map(|dir| dir.join("metadata.json").exists())
        .unwrap_or(false)
}

pub fn is_system_extension_installed() -> bool {
    Path::new("/usr/share/gnome-shell/extensions")
        .join(EXTENSION_UUID)
        .join("metadata.json")
        .exists()
}

pub fn is_extension_installed() -> bool {
    is_user_extension_installed() || is_system_extension_installed()
}

pub fn install_extension_to(dest_dir: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(dest_dir)
        && meta.file_type().is_symlink()
    {
        fs::remove_file(dest_dir)
            .map_err(|e| format!("failed to replace existing symlink: {e}"))?;
    }

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("failed to create {}: {e}", dest_dir.display()))?;

    for (rel_path, contents) in EXTENSION_FILES {
        let target = dest_dir.join(rel_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        fs::write(&target, contents)
            .map_err(|e| format!("failed to write {}: {e}", target.display()))?;
    }

    Ok(())
}

pub fn uninstall_extension_from(dest_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dest_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.is_file() {
                fs::remove_file(dest_dir)
                    .map_err(|e| format!("failed to remove {}: {e}", dest_dir.display()))?;
            } else {
                fs::remove_dir_all(dest_dir)
                    .map_err(|e| format!("failed to remove {}: {e}", dest_dir.display()))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to inspect {}: {e}", dest_dir.display())),
    }
}

fn gnome_shell_settings() -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup("org.gnome.shell", true)?;
    Some(gio::Settings::new("org.gnome.shell"))
}

fn remove_from_strv_key(settings: &gio::Settings, key: &str, value: &str) {
    let current: Vec<String> = settings
        .strv(key)
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if current.iter().any(|item| item == value) {
        let filtered: Vec<&str> = current
            .iter()
            .map(String::as_str)
            .filter(|&item| item != value)
            .collect();
        if let Err(e) = settings.set_strv(key, filtered) {
            warn!("Failed to update GNOME Shell {}: {}", key, e);
        }
    }
}

fn enable_extension_in_gsettings() {
    let Some(settings) = gnome_shell_settings() else {
        debug!("org.gnome.shell GSettings schema not found; skipping auto-enable");
        return;
    };

    remove_from_strv_key(&settings, "disabled-extensions", EXTENSION_UUID);

    let mut enabled: Vec<String> = settings
        .strv("enabled-extensions")
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if !enabled.iter().any(|uuid| uuid == EXTENSION_UUID) {
        enabled.push(EXTENSION_UUID.to_string());
        let refs: Vec<&str> = enabled.iter().map(String::as_str).collect();
        if let Err(e) = settings.set_strv("enabled-extensions", refs) {
            warn!("Failed to update GNOME Shell enabled-extensions: {}", e);
        }
    }
}

fn disable_extension_in_gsettings() {
    let Some(settings) = gnome_shell_settings() else {
        debug!("org.gnome.shell GSettings schema not found; skipping disable");
        return;
    };

    remove_from_strv_key(&settings, "enabled-extensions", EXTENSION_UUID);
    remove_from_strv_key(&settings, "disabled-extensions", EXTENSION_UUID);
}

pub fn install_extension() -> Result<PathBuf, String> {
    let dest_dir = user_extension_dir()
        .ok_or_else(|| "could not determine user data directory".to_string())?;
    install_extension_to(&dest_dir)?;
    enable_extension_in_gsettings();
    info!("Installed GNOME Shell extension to {}", dest_dir.display());
    Ok(dest_dir)
}

pub fn uninstall_extension() -> Result<(), String> {
    let dest_dir = user_extension_dir()
        .ok_or_else(|| "could not determine user data directory".to_string())?;
    disable_extension_in_gsettings();
    uninstall_extension_from(&dest_dir)?;
    info!(
        "Uninstalled GNOME Shell extension from {}",
        dest_dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_uninstall_extension_round_trip() {
        let tmp = env::temp_dir().join(format!("prettypods-ext-test-{}", uuid::Uuid::new_v4()));
        install_extension_to(&tmp).expect("install extension files");

        assert!(tmp.join("extension.js").exists());
        assert!(tmp.join("metadata.json").exists());
        assert!(tmp.join("stylesheet.css").exists());
        assert!(tmp.join("LICENSE").exists());
        assert!(tmp.join("icons/AirPods.svg").exists());
        assert!(tmp.join("icons/Noise Cancelling.svg").exists());

        let metadata = fs::read_to_string(tmp.join("metadata.json")).expect("read metadata");
        assert!(metadata.contains(EXTENSION_UUID));

        uninstall_extension_from(&tmp).expect("uninstall extension dir");
        assert!(!tmp.exists());

        // Calling uninstall again when already absent should succeed cleanly.
        uninstall_extension_from(&tmp).expect("uninstall idempotent");
    }

    #[test]
    fn uninstall_extension_removes_symlink_without_touching_target() {
        let root = env::temp_dir().join(format!(
            "prettypods-ext-symlink-test-{}",
            uuid::Uuid::new_v4()
        ));
        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir_all(&target).expect("create target dir");
        fs::write(target.join("marker"), b"keep").expect("write marker");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        uninstall_extension_from(&link).expect("uninstall symlink");
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(target.join("marker").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
