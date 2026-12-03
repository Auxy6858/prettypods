mod bluetooth;
mod dbus_service;
mod devices;
mod events;
mod gnome_ui;
mod media_controller;
mod utils;

use crate::bluetooth::discovery::find_connected_airpods;
use crate::bluetooth::le::start_le_monitor;
use crate::bluetooth::managers::DeviceManagers;
use crate::devices::airpods::AirPodsDevice;
use crate::events::BackendEvent;
use bluer::Address;
use clap::Parser;
use dbus::arg::{RefArg, Variant};
use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::message::MatchRule;
use gtk::glib;
use log::{info, warn};
use std::collections::HashMap;
use std::env;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};

#[derive(Parser)]
struct Args {
    #[arg(long, short = 'd', help = "Enable debug logging")]
    debug: bool,
    #[arg(
        long,
        help = "Disable system tray, useful if your environment doesn't support AppIndicator or StatusNotifier"
    )]
    no_tray: bool,
    #[arg(
        long,
        help = "Use the legacy ksni system tray menu even when the GNOME Shell extension is active"
    )]
    use_old_tray: bool,
    #[arg(long, help = "Start the application minimized to tray")]
    start_minimized: bool,
    #[arg(
        long,
        help = "Enable Bluetooth LE debug logging. Only use when absolutely necessary; this produces a lot of logs."
    )]
    le_debug: bool,
    #[arg(long, short = 'v', help = "Show application version and exit")]
    version: bool,
}

fn main() -> glib::ExitCode {
    let args = Args::parse();

    if args.version {
        println!(
            "You are running Prettypods version {}",
            env!("CARGO_PKG_VERSION")
        );
        return glib::ExitCode::SUCCESS;
    }

    let log_level = if args.debug { "debug" } else { "info" };
    if env::var("RUST_LOG").is_err() {
        unsafe {
            env::set_var(
                "RUST_LOG",
                log_level.to_owned()
                    + &format!(
                        ",zbus=warn,tracing=warn,{}::bluetooth::le={}",
                        env!("CARGO_CRATE_NAME"),
                        if args.le_debug { "debug" } else { "info" }
                    ),
            )
        };
    }
    env_logger::init();

    let (event_tx, ui_rx) = broadcast::channel::<BackendEvent>(256);
    let device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>> =
        Arc::new(RwLock::new(HashMap::new()));

    let rt = tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");
    let rt_handle = rt.handle().clone();

    let enable_tray = !args.no_tray;
    let use_old_tray = args.use_old_tray;
    let backend_tx = event_tx.clone();
    let backend_managers = Arc::clone(&device_managers);
    let backend_rt_handle = rt_handle.clone();

    std::thread::spawn(move || {
        rt.block_on(async move {
            dbus_service::spawn_dbus_service(backend_tx.clone(), Arc::clone(&backend_managers))
                .await;

            if enable_tray {
                let gnome_ext_active =
                    !use_old_tray && dbus_service::is_gnome_extension_active().await;
                if gnome_ext_active {
                    info!(
                        "GNOME Shell extension detected; skipping legacy ksni tray (use --use-old-tray to force it)."
                    );
                } else {
                    gnome_ui::tray::spawn_tray(
                        backend_tx.clone(),
                        backend_rt_handle.clone(),
                        Arc::clone(&backend_managers),
                    )
                    .await;
                }
            }
            if let Err(e) = async_main(backend_tx, backend_managers).await {
                log::error!("Backend error: {}", e);
            }
        });
    });

    gnome_ui::start_ui(
        ui_rx,
        rt_handle,
        device_managers,
        args.start_minimized && enable_tray,
        enable_tray,
    )
}

async fn async_main(
    event_tx: broadcast::Sender<BackendEvent>,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
) -> bluer::Result<()> {
    let session = bluer::Session::new().await?;
    let adapter = session.default_adapter().await?;
    adapter.set_powered(true).await?;

    let le_event_tx = event_tx.clone();
    tokio::spawn(async move {
        info!("Starting LE monitor...");
        if let Err(e) = start_le_monitor(le_event_tx).await {
            log::error!("LE monitor error: {}", e);
        }
    });

    info!("Listening for new connections.");
    info!("Checking for connected devices...");

    match find_connected_airpods(&adapter).await {
        Ok(device) => {
            let name = device
                .name()
                .await?
                .unwrap_or_else(|| "Unknown".to_string());
            info!("Found connected AirPods: {}, initializing.", name);
            let airpods_device = AirPodsDevice::new(device.address(), event_tx.clone()).await;

            let mut managers = device_managers.write().await;
            let dev_managers = DeviceManagers::with_aacp(airpods_device.aacp_manager.clone());
            managers
                .entry(device.address().to_string())
                .or_insert(dev_managers)
                .set_aacp(airpods_device.aacp_manager);
            drop(managers);
            let _ = event_tx.send(BackendEvent::DeviceConnected(device.address().to_string()));
        }
        Err(_) => {
            info!("No connected AirPods found.");
        }
    }

    let rt_handle = tokio::runtime::Handle::current();
    let _ = tokio::task::spawn_blocking(move || -> Result<(), dbus::Error> {
        let conn = Connection::new_system()?;
        let rule = MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged");
        conn.add_match(rule, move |_: (), conn, msg| {
            let Some(path) = msg.path() else {
                return true;
            };
            if !path.contains("/org/bluez/hci") || !path.contains("/dev_") {
                return true;
            }
            let Ok((iface, changed, _)) =
                msg.read3::<String, HashMap<String, Variant<Box<dyn RefArg>>>, Vec<String>>()
            else {
                return true;
            };
            if iface != "org.bluez.Device1" {
                return true;
            }
            let Some(connected_var) = changed.get("Connected") else {
                return true;
            };
            let Some(is_connected) = connected_var.0.as_ref().as_u64() else {
                return true;
            };
            let proxy = conn.with_proxy("org.bluez", path, std::time::Duration::from_millis(5000));
            let Ok(uuids) = proxy.get::<Vec<String>>("org.bluez.Device1", "UUIDs") else {
                return true;
            };
            let target_uuid = "74ec2172-0bad-4d01-8f77-997b2be0722a";

            let Ok(addr_str) = proxy.get::<String>("org.bluez.Device1", "Address") else {
                return true;
            };
            let Ok(addr) = addr_str.parse::<Address>() else {
                return true;
            };
            if is_connected == 0 {
                if let Err(e) = event_tx.send(BackendEvent::DeviceDisconnected(addr_str.clone())) {
                    warn!("Failed to send DeviceDisconnected event: {:?}", e);
                }
                return true;
            }

            if !uuids.iter().any(|u| u.to_lowercase() == target_uuid) {
                return true;
            }
            let name = proxy
                .get::<String>("org.bluez.Device1", "Name")
                .unwrap_or_else(|_| "Unknown".to_string());
            info!("AirPods connected: {}, initializing", name);
            let event_tx_clone = event_tx.clone();
            let device_managers = Arc::clone(&device_managers);
            rt_handle.spawn(async move {
                let airpods_device = AirPodsDevice::new(addr, event_tx_clone.clone()).await;
                let mut managers = device_managers.write().await;
                let dev_managers = DeviceManagers::with_aacp(airpods_device.aacp_manager.clone());
                managers
                    .entry(addr_str.clone())
                    .or_insert(dev_managers)
                    .set_aacp(airpods_device.aacp_manager);
                drop(managers);
                let _ = event_tx_clone.send(BackendEvent::DeviceConnected(addr_str));
            });
            true
        })?;

        info!("Listening for Bluetooth connections via D-Bus...");
        loop {
            conn.process(std::time::Duration::from_millis(1000))?;
        }
    })
    .await;

    Ok(())
}
