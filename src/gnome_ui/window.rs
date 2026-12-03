use crate::bluetooth::aacp::{
    AACPEvent, AACPManager, BatteryComponent, BatteryInfo, BatteryStatus,
    ControlCommandIdentifiers, merge_battery_info,
};
use crate::bluetooth::managers::DeviceManagers;
use crate::devices::enums::{AirPodsNoiseControlMode, AirPodsState, DeviceData, DeviceInformation};
use crate::events::BackendEvent;
use crate::gnome_ui::airpods::AirPodsView;
use crate::gnome_ui::extension;
use crate::gnome_ui::settings::present_settings_dialog;
use crate::utils::load_devices;
use adw::prelude::*;
use async_channel::Receiver;
use log::{debug, error};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::RwLock;

struct ActiveAirPodsView {
    mac: String,
    view: AirPodsView,
}

struct ConnectedSnapshot {
    state: AirPodsState,
    aacp: Arc<AACPManager>,
}

struct WindowState {
    devices_list: HashMap<String, DeviceData>,
    connected_devices: HashSet<String>,
    device_states: HashMap<String, AirPodsState>,
    aacp_managers: HashMap<String, Arc<AACPManager>>,
    le_batteries: HashMap<String, Vec<BatteryInfo>>,
    active_mac: Option<String>,
    active_view: Option<ActiveAirPodsView>,
}

impl WindowState {
    fn new() -> Self {
        let devices_list = load_devices();
        let active_mac = devices_list.keys().next().cloned();
        Self {
            devices_list,
            connected_devices: HashSet::new(),
            device_states: HashMap::new(),
            aacp_managers: HashMap::new(),
            le_batteries: HashMap::new(),
            active_mac,
            active_view: None,
        }
    }
}

pub struct PrettypodsWindow {
    pub window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    content_bin: adw::Bin,
    content_title: adw::WindowTitle,
    state: RefCell<WindowState>,
    rt_handle: tokio::runtime::Handle,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
}

impl PrettypodsWindow {
    pub fn new(
        app: &adw::Application,
        event_receiver: Receiver<BackendEvent>,
        rt_handle: tokio::runtime::Handle,
        device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
        hide_on_close: bool,
    ) -> Rc<Self> {
        let toast_overlay = adw::ToastOverlay::new();

        let content_title = adw::WindowTitle::new("Prettypods", "");
        let header = adw::HeaderBar::builder()
            .title_widget(&content_title)
            .build();

        let menu_btn = gtk::Button::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Preferences")
            .build();
        header.pack_end(&menu_btn);

        let show_ext_prompt = extension::is_gnome_desktop() && !extension::is_extension_installed();
        let ext_banner = adw::Banner::builder()
            .title("GNOME Shell extension is not installed")
            .button_label("Install")
            .revealed(show_ext_prompt)
            .build();
        let ext_banner_installed = Rc::new(Cell::new(false));
        {
            let installed = Rc::clone(&ext_banner_installed);
            let toast_overlay = toast_overlay.clone();
            ext_banner.connect_button_clicked(move |banner| {
                if installed.get() {
                    banner.set_revealed(false);
                    return;
                }
                match extension::install_extension() {
                    Ok(_) => {
                        installed.set(true);
                        banner.set_title("Extension installed. Log out and back in to load it.");
                        banner.set_button_label(Some("Dismiss"));
                    }
                    Err(e) => {
                        error!("Failed to install GNOME Shell extension: {}", e);
                        toast_overlay.add_toast(adw::Toast::new(&format!(
                            "Failed to install extension: {}",
                            e
                        )));
                    }
                }
            });
        }

        let content_bin = adw::Bin::new();
        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header);
        toolbar_view.add_top_bar(&ext_banner);
        toolbar_view.set_content(Some(&content_bin));

        toast_overlay.set_child(Some(&toolbar_view));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Prettypods")
            .default_width(560)
            .default_height(600)
            .width_request(360)
            .height_request(400)
            .content(&toast_overlay)
            .build();

        if hide_on_close {
            window.connect_close_request(|win| {
                win.set_visible(false);
                gtk::glib::Propagation::Stop
            });
        }

        {
            let win_ref = window.clone();
            let banner_ref = ext_banner.clone();
            let installed_ref = Rc::clone(&ext_banner_installed);
            menu_btn.connect_clicked(move |_| {
                let banner = banner_ref.clone();
                let installed = Rc::clone(&installed_ref);
                present_settings_dialog(&win_ref, move |now_installed| {
                    if now_installed {
                        installed.set(true);
                        banner.set_title("Extension installed. Log out and back in to load it.");
                        banner.set_button_label(Some("Dismiss"));
                        banner.set_revealed(true);
                    } else {
                        installed.set(false);
                        banner.set_title("GNOME Shell extension is not installed");
                        banner.set_button_label(Some("Install"));
                        banner.set_revealed(extension::is_gnome_desktop());
                    }
                });
            });
        }

        let this = Rc::new(Self {
            window,
            toast_overlay,
            content_bin,
            content_title,
            state: RefCell::new(WindowState::new()),
            rt_handle,
            device_managers,
        });

        this.render_content(true);

        // Bridge backend events into the GTK main loop
        {
            let this_clone = Rc::clone(&this);
            let app_clone = app.clone();
            gtk::glib::MainContext::default().spawn_local(async move {
                while let Ok(event) = event_receiver.recv().await {
                    this_clone.handle_event(&app_clone, event).await;
                }
                debug!("Backend event stream closed");
            });
        }

        this
    }

    async fn handle_event(&self, app: &adw::Application, event: BackendEvent) {
        match event {
            BackendEvent::OpenWindow => {
                debug!("Presenting Prettypods window");
                self.window.present();
            }
            BackendEvent::Quit => {
                debug!("Quitting Prettypods");
                app.quit();
            }
            BackendEvent::DeviceConnected(mac) => {
                debug!("UI received DeviceConnected: {}", mac);
                let snapshot = self.fetch_connected_snapshot(&mac).await;

                {
                    let mut st = self.state.borrow_mut();
                    st.devices_list = load_devices();
                    st.connected_devices.insert(mac.clone());
                    st.active_mac = Some(mac.clone());

                    if let Some(ConnectedSnapshot { mut state, aacp }) = snapshot {
                        if let Some(le_bat) = st.le_batteries.get(&mac) {
                            merge_battery_info(&mut state.battery, le_bat);
                        }
                        st.device_states.insert(mac.clone(), state);
                        st.aacp_managers.insert(mac, aacp);
                    }
                }

                self.render_content(true);
            }
            BackendEvent::DeviceDisconnected(mac) => {
                debug!("UI received DeviceDisconnected: {}", mac);
                {
                    let mut st = self.state.borrow_mut();
                    st.connected_devices.remove(&mac);
                    st.device_states.remove(&mac);
                    st.aacp_managers.remove(&mac);
                }
                self.render_content(true);
            }
            BackendEvent::AacpEvent(mac, aacp_event) => {
                debug!("UI received AacpEvent for {}: {:?}", mac, aacp_event);
                let mut need_rebuild_content = false;

                {
                    let mut st = self.state.borrow_mut();
                    // Refresh devices_list if metadata was missing (e.g. first connection)
                    let missing_info = st
                        .devices_list
                        .get(&mac)
                        .and_then(|d| d.information.as_ref())
                        .is_none();
                    if missing_info {
                        st.devices_list = load_devices();
                    }

                    if let Some(ap_state) = st.device_states.get_mut(&mac) {
                        match aacp_event {
                            AACPEvent::ControlCommand(status) => match status.identifier {
                                ControlCommandIdentifiers::ListeningMode => {
                                    if let Some(byte) = status.value.first() {
                                        ap_state.noise_control_mode =
                                            AirPodsNoiseControlMode::from_byte(byte);
                                    }
                                }
                                ControlCommandIdentifiers::ConversationDetectConfig => {
                                    match status.value.as_slice() {
                                        [0x01] => ap_state.conversation_awareness_enabled = true,
                                        [0x02] => ap_state.conversation_awareness_enabled = false,
                                        other => error!(
                                            "Unknown Conversation Detect Config value: {:?}",
                                            other
                                        ),
                                    }
                                }
                                ControlCommandIdentifiers::AdaptiveVolumeConfig => {
                                    match status.value.as_slice() {
                                        [0x01] => ap_state.personalized_volume_enabled = true,
                                        [0x02] => ap_state.personalized_volume_enabled = false,
                                        other => error!(
                                            "Unknown Adaptive Volume Config value: {:?}",
                                            other
                                        ),
                                    }
                                }
                                ControlCommandIdentifiers::AllowOffOption => {
                                    match status.value.as_slice() {
                                        [0x01] => ap_state.allow_off_mode = true,
                                        [0x02] => ap_state.allow_off_mode = false,
                                        other => {
                                            error!("Unknown Allow Off Option value: {:?}", other)
                                        }
                                    }
                                }
                                _ => {}
                            },
                            AACPEvent::BatteryInfo(battery_info) => {
                                merge_battery_info(&mut ap_state.battery, &battery_info);
                            }
                            _ => {}
                        }
                    } else if matches!(
                        aacp_event,
                        AACPEvent::BatteryInfo(_) | AACPEvent::ControlCommand(_)
                    ) {
                        need_rebuild_content = true;
                    }
                }

                self.render_content(need_rebuild_content);
            }
            BackendEvent::LeBatteryUpdate { mac, batteries } => {
                let mut changed = false;
                {
                    let mut st = self.state.borrow_mut();
                    if st.active_mac.is_none() {
                        st.active_mac = Some(mac.clone());
                        changed = true;
                    }
                    let entry = st.le_batteries.entry(mac.clone()).or_default();
                    let prev_le = entry.clone();
                    merge_battery_info(entry, &batteries);
                    if *entry != prev_le {
                        changed = true;
                    }
                    if let Some(ap_state) = st.device_states.get_mut(&mac) {
                        let prev_ap = ap_state.battery.clone();
                        merge_battery_info(&mut ap_state.battery, &batteries);
                        if ap_state.battery != prev_ap {
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.render_content(false);
                }
            }
        }
    }

    async fn fetch_connected_snapshot(&self, mac: &str) -> Option<ConnectedSnapshot> {
        let (tx, rx) = async_channel::bounded(1);
        let managers = Arc::clone(&self.device_managers);
        let mac_owned = mac.to_string();

        self.rt_handle.spawn(async move {
            let devices = load_devices();
            let device_name = devices
                .get(&mac_owned)
                .map(|d| d.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "AirPods".to_string());

            let guard = managers.read().await;
            let snapshot = if let Some(aacp) = guard.get(&mac_owned).and_then(|m| m.get_aacp()) {
                let state_guard = aacp.state.lock().await;
                let allow_off_mode = state_guard.control_command_status_list.iter().any(|s| {
                    s.identifier == ControlCommandIdentifiers::AllowOffOption
                        && matches!(s.value.as_slice(), [0x01])
                });
                let noise_control_mode = state_guard
                    .control_command_status_list
                    .iter()
                    .find_map(|s| {
                        if s.identifier == ControlCommandIdentifiers::ListeningMode {
                            s.value.first().map(AirPodsNoiseControlMode::from_byte)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(AirPodsNoiseControlMode::Transparency);
                let conversation_awareness_enabled =
                    state_guard.control_command_status_list.iter().any(|s| {
                        s.identifier == ControlCommandIdentifiers::ConversationDetectConfig
                            && matches!(s.value.as_slice(), [0x01])
                    });
                let personalized_volume_enabled =
                    state_guard.control_command_status_list.iter().any(|s| {
                        s.identifier == ControlCommandIdentifiers::AdaptiveVolumeConfig
                            && matches!(s.value.as_slice(), [0x01])
                    });
                let battery = state_guard.battery_info.clone();
                drop(state_guard);

                Some(ConnectedSnapshot {
                    state: AirPodsState {
                        device_name,
                        noise_control_mode,
                        conversation_awareness_enabled,
                        personalized_volume_enabled,
                        allow_off_mode,
                        battery,
                    },
                    aacp,
                })
            } else {
                None
            };

            let _ = tx.send(snapshot).await;
        });

        rx.recv().await.ok().flatten()
    }

    fn render_content(&self, force_rebuild: bool) {
        let mut st = self.state.borrow_mut();

        let Some(active_mac) = st.active_mac.clone() else {
            st.active_view = None;
            self.content_title.set_title("Prettypods");
            self.content_title.set_subtitle("");
            let status = adw::StatusPage::builder()
                .icon_name("audio-headphones-symbolic")
                .title("No AirPods Connected")
                .description("Connect your AirPods via Bluetooth to manage settings.")
                .build();
            self.content_bin.set_child(Some(&status));
            return;
        };

        let device_data = st.devices_list.get(&active_mac).cloned();
        let display_name = device_data
            .as_ref()
            .map(|d| d.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "AirPods".to_string());
        let connected = st.connected_devices.contains(&active_mac);

        self.content_title.set_title(&display_name);
        self.content_title.set_subtitle(if connected {
            "Connected"
        } else {
            "Disconnected"
        });

        // Fast path: update existing view in-place without recreating widgets
        if !force_rebuild
            && let (Some(ActiveAirPodsView { mac, view }), Some(ap_state)) =
                (&st.active_view, st.device_states.get(&active_mac))
            && mac == &active_mac
        {
            let info = device_data.as_ref().and_then(|d| match &d.information {
                Some(DeviceInformation::AirPods(i)) => Some(i),
                None => None,
            });
            view.update_state(ap_state, info);
            return;
        }

        // Build full AirPods view when connected & manager available
        if let Some(ap_state) = st.device_states.get(&active_mac).cloned()
            && let Some(aacp) = st.aacp_managers.get(&active_mac).cloned()
        {
            let info = device_data.as_ref().and_then(|d| match &d.information {
                Some(DeviceInformation::AirPods(i)) => Some(i),
                None => None,
            });
            let view = AirPodsView::new(
                &ap_state,
                info,
                aacp,
                self.rt_handle.clone(),
                self.toast_overlay.clone(),
            );
            self.content_bin.set_child(Some(&view.widget));
            st.active_view = Some(ActiveAirPodsView {
                mac: active_mac,
                view,
            });
            return;
        }

        // Disconnected or not yet initialized fallback
        st.active_view = None;
        let desc = if let Some(le_bat) = st.le_batteries.get(&active_mac)
            && !le_bat.is_empty()
        {
            format!("{} • {}", active_mac, format_battery_summary(le_bat))
        } else {
            format!(
                "{} • Connect your AirPods via Bluetooth to manage settings.",
                active_mac
            )
        };

        let status = adw::StatusPage::builder()
            .icon_name("bluetooth-disabled-symbolic")
            .title(&display_name)
            .description(&desc)
            .build();
        self.content_bin.set_child(Some(&status));
    }
}

fn format_battery_summary(battery: &[BatteryInfo]) -> String {
    if let Some(hp) = battery.iter().find(|b| {
        b.component == BatteryComponent::Headphone && b.status != BatteryStatus::Disconnected
    }) {
        return format!("Headphones {}%", hp.level);
    }

    let fmt = |label: &str, comp: BatteryComponent| -> Option<String> {
        battery
            .iter()
            .find(|b| b.component == comp && b.status != BatteryStatus::Disconnected)
            .map(|b| format!("{} {}%", label, b.level))
    };

    let parts: Vec<String> = [
        fmt("L", BatteryComponent::Left),
        fmt("R", BatteryComponent::Right),
        fmt("C", BatteryComponent::Case),
    ]
    .into_iter()
    .flatten()
    .collect();

    if parts.is_empty() {
        "Connected".to_string()
    } else {
        parts.join(" · ")
    }
}
