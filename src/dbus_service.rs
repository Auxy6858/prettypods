use crate::bluetooth::aacp::{
    AACPEvent, BatteryComponent, BatteryInfo, BatteryStatus, ControlCommandIdentifiers,
    EarDetectionStatus,
};
use crate::bluetooth::managers::DeviceManagers;
use crate::devices::enums::DeviceInformation;
use crate::events::BackendEvent;
use crate::gnome_ui::video_cache;
use crate::utils::load_devices;
use log::{debug, error, info};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};
use tokio::time::{Duration, timeout};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

pub const SERVICE_NAME: &str = "dev.auxy.prettypods.Service";
pub const OBJECT_PATH: &str = "/dev/auxy/prettypods/Service";
pub const GNOME_EXTENSION_BUS_NAME: &str = "dev.auxy.prettypods.GnomeExtension";

#[derive(Debug, Clone, Serialize)]
struct BatteryEntryJson {
    level: u8,
    charging: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
struct BatteryStateJson {
    headphone: Option<BatteryEntryJson>,
    left: Option<BatteryEntryJson>,
    right: Option<BatteryEntryJson>,
    case: Option<BatteryEntryJson>,
}

#[derive(Debug, Clone, Serialize)]
struct DbusStatePayload {
    connected: bool,
    mac: Option<String>,
    device_name: String,
    battery: BatteryStateJson,
    listening_mode: Option<u8>,
    allow_off_option: bool,
    conversation_awareness: bool,
    conversation_awareness_supported: bool,
}

#[derive(Debug, Clone, Serialize)]
struct EarInsertedPayload {
    device_name: String,
    battery_level: Option<u8>,
    left_icon_path: Option<String>,
    right_icon_path: Option<String>,
}

#[derive(Debug, Default)]
struct ServiceState {
    active_mac: Option<String>,
    device_name: Option<String>,
    connected: bool,
    battery_headphone: Option<BatteryInfo>,
    battery_l: Option<BatteryInfo>,
    battery_r: Option<BatteryInfo>,
    battery_c: Option<BatteryInfo>,
    listening_mode: Option<u8>,
    allow_off_option: Option<u8>,
    conversation_detect_enabled: Option<bool>,
}

impl ServiceState {
    fn apply_batteries(&mut self, batteries: &[BatteryInfo]) -> bool {
        let mut changed = false;
        for b in batteries {
            let slot = match b.component {
                BatteryComponent::Headphone => &mut self.battery_headphone,
                BatteryComponent::Left => &mut self.battery_l,
                BatteryComponent::Right => &mut self.battery_r,
                BatteryComponent::Case => &mut self.battery_c,
            };
            let existing_valid = matches!(
                slot,
                Some(prev) if prev.status != BatteryStatus::Disconnected
            );
            if (b.status != BatteryStatus::Disconnected || !existing_valid)
                && slot.as_ref() != Some(b)
            {
                *slot = Some(b.clone());
                changed = true;
            }
        }
        changed
    }

    fn display_name(&self) -> String {
        self.device_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("AirPods")
            .to_string()
    }

    /// Picks the battery percentage to show on the macOS-style connected pill:
    /// prefers headphone level (AirPods Max), otherwise the lowest non-charging
    /// (out-of-case / worn) bud level, falling back to any connected bud level.
    fn worn_battery_level(&self) -> Option<u8> {
        if let Some(hp) = &self.battery_headphone
            && hp.status != BatteryStatus::Disconnected
        {
            return Some(hp.level);
        }

        let buds = [self.battery_l.as_ref(), self.battery_r.as_ref()];
        let active_not_charging = buds
            .into_iter()
            .flatten()
            .filter(|b| b.status == BatteryStatus::NotCharging)
            .map(|b| b.level)
            .min();

        if active_not_charging.is_some() {
            return active_not_charging;
        }

        buds.into_iter()
            .flatten()
            .filter(|b| b.status != BatteryStatus::Disconnected)
            .map(|b| b.level)
            .min()
    }

    fn to_json(&self) -> String {
        let to_entry = |info: &Option<BatteryInfo>| -> Option<BatteryEntryJson> {
            match info {
                Some(b) if b.status != BatteryStatus::Disconnected => Some(BatteryEntryJson {
                    level: b.level,
                    charging: b.status == BatteryStatus::Charging,
                }),
                _ => None,
            }
        };

        let payload = DbusStatePayload {
            connected: self.connected,
            mac: self.active_mac.clone(),
            device_name: self.display_name(),
            battery: BatteryStateJson {
                headphone: to_entry(&self.battery_headphone),
                left: to_entry(&self.battery_l),
                right: to_entry(&self.battery_r),
                case: to_entry(&self.battery_c),
            },
            listening_mode: self.listening_mode,
            allow_off_option: self.allow_off_option == Some(0x01),
            conversation_awareness: self.conversation_detect_enabled.unwrap_or(false),
            conversation_awareness_supported: self.conversation_detect_enabled.is_some(),
        };

        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
    }
}

fn any_bud_entered_ear(
    old_statuses: &[EarDetectionStatus],
    new_statuses: &[EarDetectionStatus],
) -> bool {
    if old_statuses.is_empty() {
        return false;
    }
    old_statuses
        .iter()
        .zip(new_statuses.iter())
        .any(|(old, new)| *old != EarDetectionStatus::InEar && *new == EarDetectionStatus::InEar)
}

fn lookup_device_name(mac: &str) -> Option<String> {
    load_devices()
        .get(mac)
        .map(|d| d.name.clone())
        .filter(|n| !n.is_empty())
}

fn lookup_device_model(mac: &str) -> Option<String> {
    load_devices().get(mac).and_then(|d| match &d.information {
        Some(DeviceInformation::AirPods(info)) if !info.model_number.trim().is_empty() => {
            Some(info.model_number.clone())
        }
        _ => None,
    })
}

struct PrettypodsDbusInterface {
    state: Arc<RwLock<ServiceState>>,
    event_tx: broadcast::Sender<BackendEvent>,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
}

#[interface(name = "dev.auxy.prettypods.Service")]
impl PrettypodsDbusInterface {
    async fn get_state(&self) -> String {
        self.state.read().await.to_json()
    }

    async fn set_listening_mode(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode: u8,
    ) {
        let (mac, need_enable_off, json) = {
            let mut st = self.state.write().await;
            st.listening_mode = Some(mode);
            let need_off = mode == 0x01 && st.allow_off_option != Some(0x01);
            if need_off {
                st.allow_off_option = Some(0x01);
            }
            (st.active_mac.clone(), need_off, st.to_json())
        };

        let _ = Self::state_changed(&emitter, &json).await;

        let Some(mac) = mac else {
            return;
        };

        let guard = self.device_managers.read().await;
        if let Some(aacp) = guard.get(&mac).and_then(|m| m.get_aacp()) {
            if need_enable_off
                && let Err(e) = aacp
                    .send_control_command(ControlCommandIdentifiers::AllowOffOption, &[0x01])
                    .await
            {
                error!("D-Bus service failed to enable AllowOffOption: {}", e);
            }
            if let Err(e) = aacp
                .send_control_command(ControlCommandIdentifiers::ListeningMode, &[mode])
                .await
            {
                error!("D-Bus service failed to send ListeningMode: {}", e);
            }
        }
    }

    async fn set_conversation_awareness(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        enabled: bool,
    ) {
        let (mac, json) = {
            let mut st = self.state.write().await;
            st.conversation_detect_enabled = Some(enabled);
            (st.active_mac.clone(), st.to_json())
        };

        let _ = Self::state_changed(&emitter, &json).await;

        let Some(mac) = mac else {
            return;
        };

        let val = if enabled { 0x01 } else { 0x02 };
        let guard = self.device_managers.read().await;
        if let Some(aacp) = guard.get(&mac).and_then(|m| m.get_aacp())
            && let Err(e) = aacp
                .send_control_command(ControlCommandIdentifiers::ConversationDetectConfig, &[val])
                .await
        {
            error!(
                "D-Bus service failed to send ConversationDetectConfig: {}",
                e
            );
        }
    }

    async fn open_window(&self) {
        let _ = self.event_tx.send(BackendEvent::OpenWindow);
    }

    async fn quit(&self) {
        let _ = self.event_tx.send(BackendEvent::Quit);
    }

    #[zbus(signal)]
    async fn state_changed(emitter: &SignalEmitter<'_>, state_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn ear_inserted(emitter: &SignalEmitter<'_>, payload_json: &str) -> zbus::Result<()>;
}

/// Returns true if the companion GNOME Shell extension is enabled and owns its D-Bus name.
pub async fn is_gnome_extension_active() -> bool {
    let Ok(conn) = Connection::session().await else {
        return false;
    };
    let Ok(dbus) = zbus::fdo::DBusProxy::new(&conn).await else {
        return false;
    };
    let Ok(name) = zbus::names::BusName::try_from(GNOME_EXTENSION_BUS_NAME) else {
        return false;
    };
    dbus.name_has_owner(name).await.unwrap_or(false)
}

pub async fn spawn_dbus_service(
    event_tx: broadcast::Sender<BackendEvent>,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
) {
    let state = Arc::new(RwLock::new(ServiceState::default()));
    let iface = PrettypodsDbusInterface {
        state: Arc::clone(&state),
        event_tx: event_tx.clone(),
        device_managers: Arc::clone(&device_managers),
    };

    let conn = match zbus::connection::Builder::session()
        .and_then(|b| b.name(SERVICE_NAME))
        .and_then(|b| b.serve_at(OBJECT_PATH, iface))
    {
        Ok(builder) => match builder.build().await {
            Ok(c) => c,
            Err(e) => {
                error!("Failed to start Prettypods D-Bus service: {}", e);
                return;
            }
        },
        Err(e) => {
            error!("Failed to configure Prettypods D-Bus service: {}", e);
            return;
        }
    };

    info!("Prettypods D-Bus service ready at {}", SERVICE_NAME);

    let mut rx = event_tx.subscribe();
    tokio::spawn(async move {
        let iface_ref = match conn
            .object_server()
            .interface::<_, PrettypodsDbusInterface>(OBJECT_PATH)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                error!("Failed to look up Prettypods D-Bus interface: {}", e);
                return;
            }
        };

        let emit_state = |json: String| {
            let iface_ref = iface_ref.clone();
            async move {
                if let Err(e) =
                    PrettypodsDbusInterface::state_changed(iface_ref.signal_emitter(), &json).await
                {
                    debug!("Failed to emit D-Bus StateChanged signal: {}", e);
                }
            }
        };

        loop {
            match rx.recv().await {
                Ok(BackendEvent::DeviceConnected(mac)) => {
                    let name = lookup_device_name(&mac);
                    if let Some(model) = lookup_device_model(&mac) {
                        tokio::spawn(async move {
                            if is_gnome_extension_active().await
                                && let Err(e) = video_cache::ensure_airpods_bud_icons(&model).await
                            {
                                debug!("Could not prefetch bud icons for {}: {}", model, e);
                            }
                        });
                    }
                    let snapshot = {
                        let managers = device_managers.read().await;
                        if let Some(aacp) = managers.get(&mac).and_then(|m| m.get_aacp()) {
                            let st = aacp.state.lock().await;
                            let batteries = st.battery_info.clone();
                            let mut listening_mode = None;
                            let mut allow_off = None;
                            let mut conv_detect = None;
                            for status in &st.control_command_status_list {
                                match status.identifier {
                                    ControlCommandIdentifiers::ListeningMode => {
                                        listening_mode = status.value.first().copied();
                                    }
                                    ControlCommandIdentifiers::AllowOffOption => {
                                        allow_off = status.value.first().copied();
                                    }
                                    ControlCommandIdentifiers::ConversationDetectConfig => {
                                        conv_detect = status.value.first().map(|&v| v == 0x01);
                                    }
                                    _ => {}
                                }
                            }
                            Some((batteries, listening_mode, allow_off, conv_detect))
                        } else {
                            None
                        }
                    };

                    if let Some((batteries, listening_mode, allow_off, conv_detect)) = snapshot {
                        let json = {
                            let mut st = state.write().await;
                            let switching = st.active_mac.as_deref() != Some(mac.as_str());
                            st.active_mac = Some(mac.clone());
                            st.device_name = name;
                            st.connected = true;
                            if switching {
                                st.battery_headphone = None;
                                st.battery_l = None;
                                st.battery_r = None;
                                st.battery_c = None;
                            }
                            st.apply_batteries(&batteries);
                            st.listening_mode = listening_mode;
                            st.allow_off_option = allow_off;
                            st.conversation_detect_enabled = conv_detect;
                            st.to_json()
                        };
                        emit_state(json).await;
                    }
                }
                Ok(BackendEvent::DeviceDisconnected(mac)) => {
                    let json = {
                        let mut st = state.write().await;
                        if st.active_mac.as_deref() == Some(mac.as_str()) {
                            st.connected = false;
                            st.active_mac = None;
                            st.device_name = None;
                            st.battery_headphone = None;
                            st.battery_l = None;
                            st.battery_r = None;
                            st.battery_c = None;
                            st.listening_mode = None;
                            st.allow_off_option = None;
                            st.conversation_detect_enabled = None;
                            Some(st.to_json())
                        } else {
                            None
                        }
                    };
                    if let Some(json) = json {
                        emit_state(json).await;
                    }
                }
                Ok(BackendEvent::AacpEvent(mac, aacp_event)) => {
                    let latest_name = lookup_device_name(&mac);
                    let json = match aacp_event {
                        AACPEvent::EarDetection(old_statuses, new_statuses) => {
                            if any_bud_entered_ear(&old_statuses, &new_statuses) {
                                let iface_clone = iface_ref.clone();
                                let state_clone = Arc::clone(&state);
                                let mac_clone = mac.clone();
                                let name_override = latest_name.clone();
                                tokio::spawn(async move {
                                    if !is_gnome_extension_active().await {
                                        return;
                                    }

                                    let icons = if let Some(model) = lookup_device_model(&mac_clone)
                                    {
                                        if let Some(cached) =
                                            video_cache::cached_bud_icon_paths_for_model(&model)
                                        {
                                            Some(cached)
                                        } else {
                                            timeout(
                                                Duration::from_secs(2),
                                                video_cache::ensure_airpods_bud_icons(&model),
                                            )
                                            .await
                                            .ok()
                                            .and_then(Result::ok)
                                        }
                                    } else {
                                        None
                                    };

                                    let (device_name, battery_level) = {
                                        let mut st = state_clone.write().await;
                                        if name_override.is_some() {
                                            st.device_name = name_override;
                                        }
                                        (st.display_name(), st.worn_battery_level())
                                    };

                                    let (left_icon_path, right_icon_path) = match icons {
                                        Some((l, r)) => (
                                            Some(l.to_string_lossy().into_owned()),
                                            Some(r.to_string_lossy().into_owned()),
                                        ),
                                        None => (None, None),
                                    };

                                    let payload = EarInsertedPayload {
                                        device_name,
                                        battery_level,
                                        left_icon_path,
                                        right_icon_path,
                                    };
                                    if let Ok(payload_json) = serde_json::to_string(&payload)
                                        && let Err(e) = PrettypodsDbusInterface::ear_inserted(
                                            iface_clone.signal_emitter(),
                                            &payload_json,
                                        )
                                        .await
                                    {
                                        debug!("Failed to emit D-Bus EarInserted signal: {}", e);
                                    }
                                });
                            }
                            None
                        }
                        AACPEvent::BatteryInfo(batteries) => {
                            let mut st = state.write().await;
                            st.active_mac = Some(mac.clone());
                            if latest_name.is_some() {
                                st.device_name = latest_name;
                            }
                            st.connected = true;
                            st.apply_batteries(&batteries);
                            Some(st.to_json())
                        }
                        AACPEvent::ControlCommand(status) => match status.identifier {
                            ControlCommandIdentifiers::ListeningMode => {
                                if let Some(&val) = status.value.first() {
                                    let mut st = state.write().await;
                                    if latest_name.is_some() {
                                        st.device_name = latest_name;
                                    }
                                    st.listening_mode = Some(val);
                                    Some(st.to_json())
                                } else {
                                    None
                                }
                            }
                            ControlCommandIdentifiers::AllowOffOption => {
                                if let Some(&val) = status.value.first() {
                                    let mut st = state.write().await;
                                    st.allow_off_option = Some(val);
                                    Some(st.to_json())
                                } else {
                                    None
                                }
                            }
                            ControlCommandIdentifiers::ConversationDetectConfig => {
                                if let Some(&val) = status.value.first() {
                                    let mut st = state.write().await;
                                    st.conversation_detect_enabled = Some(val == 0x01);
                                    Some(st.to_json())
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(json) = json {
                        emit_state(json).await;
                    }
                }
                Ok(BackendEvent::LeBatteryUpdate { mac, batteries }) => {
                    let latest_name = lookup_device_name(&mac);
                    let json = {
                        let mut st = state.write().await;
                        if st.active_mac.is_none() || st.active_mac.as_deref() == Some(mac.as_str())
                        {
                            let mut changed = false;
                            if st.active_mac.is_none() {
                                st.active_mac = Some(mac.clone());
                                changed = true;
                            }
                            if st.device_name.is_none() && latest_name.is_some() {
                                st.device_name = latest_name;
                                changed = true;
                            }
                            if st.apply_batteries(&batteries) {
                                changed = true;
                            }
                            if changed { Some(st.to_json()) } else { None }
                        } else {
                            None
                        }
                    };
                    if let Some(json) = json {
                        emit_state(json).await;
                    }
                }
                Ok(BackendEvent::Quit) => break,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!("D-Bus service event receiver lagged by {} messages", n);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }

        drop(conn);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ear_entered_detects_false_to_true_on_either_bud() {
        use EarDetectionStatus::{InCase, InEar, OutOfEar};

        assert!(any_bud_entered_ear(
            &[OutOfEar, OutOfEar],
            &[InEar, OutOfEar]
        ));
        assert!(any_bud_entered_ear(&[OutOfEar, InCase], &[OutOfEar, InEar]));
        assert!(any_bud_entered_ear(&[InEar, OutOfEar], &[InEar, InEar]));
        assert!(!any_bud_entered_ear(
            &[InEar, OutOfEar],
            &[OutOfEar, OutOfEar]
        ));
        assert!(!any_bud_entered_ear(&[InEar, InEar], &[InEar, InEar]));
        assert!(!any_bud_entered_ear(&[], &[InEar, OutOfEar]));
    }

    #[test]
    fn worn_battery_prefers_not_charging_bud_over_in_case_charging_bud() {
        let mut st = ServiceState::default();
        st.apply_batteries(&[
            BatteryInfo {
                component: BatteryComponent::Left,
                level: 79,
                status: BatteryStatus::NotCharging,
            },
            BatteryInfo {
                component: BatteryComponent::Right,
                level: 100,
                status: BatteryStatus::Charging,
            },
            BatteryInfo {
                component: BatteryComponent::Case,
                level: 55,
                status: BatteryStatus::NotCharging,
            },
        ]);
        assert_eq!(st.worn_battery_level(), Some(79));

        st.apply_batteries(&[BatteryInfo {
            component: BatteryComponent::Right,
            level: 68,
            status: BatteryStatus::NotCharging,
        }]);
        assert_eq!(st.worn_battery_level(), Some(68));
    }
}
