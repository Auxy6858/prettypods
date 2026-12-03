use crate::bluetooth::aacp::{
    AACPEvent, BatteryComponent, BatteryInfo, BatteryStatus, ControlCommandIdentifiers,
};
use crate::bluetooth::managers::DeviceManagers;
use crate::events::BackendEvent;
use crate::gnome_ui::icons;
use crate::utils::load_devices;
use ksni::{Icon, ToolTip, TrayMethods};
use log::{debug, error};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};

pub struct PrettypodsTray {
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
    event_tx: broadcast::Sender<BackendEvent>,
    rt_handle: tokio::runtime::Handle,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
}

impl std::fmt::Debug for PrettypodsTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrettypodsTray")
            .field("active_mac", &self.active_mac)
            .field("device_name", &self.device_name)
            .field("connected", &self.connected)
            .field("listening_mode", &self.listening_mode)
            .field("allow_off_option", &self.allow_off_option)
            .field(
                "conversation_detect_enabled",
                &self.conversation_detect_enabled,
            )
            .finish()
    }
}

fn format_pct(info: &Option<BatteryInfo>) -> Option<String> {
    match info {
        Some(b) if b.status != BatteryStatus::Disconnected => Some(format!("{}%", b.level)),
        _ => None,
    }
}

impl PrettypodsTray {
    fn apply_batteries(&mut self, batteries: &[BatteryInfo]) {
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
            if b.status != BatteryStatus::Disconnected || !existing_valid {
                *slot = Some(b.clone());
            }
        }
    }

    fn display_name(&self) -> String {
        self.device_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("AirPods")
            .to_string()
    }

    fn tooltip_battery_summary(&self) -> Option<String> {
        if let Some(hp) = format_pct(&self.battery_headphone) {
            return Some(format!("Headphones {}", hp));
        }

        let parts: Vec<String> = [
            format_pct(&self.battery_l).map(|p| format!("Left {}", p)),
            format_pct(&self.battery_r).map(|p| format!("Right {}", p)),
            format_pct(&self.battery_c).map(|p| format!("Case {}", p)),
        ]
        .into_iter()
        .flatten()
        .collect();

        if parts.is_empty() {
            None
        } else {
            Some(parts.join("  ·  "))
        }
    }

    fn send_controls(&self, commands: Vec<(ControlCommandIdentifiers, Vec<u8>)>) {
        let Some(mac) = self.active_mac.clone() else {
            return;
        };
        let managers = Arc::clone(&self.device_managers);
        self.rt_handle.spawn(async move {
            let guard = managers.read().await;
            if let Some(aacp) = guard.get(&mac).and_then(|m| m.get_aacp()) {
                for (id, value) in commands {
                    if let Err(e) = aacp.send_control_command(id, &value).await {
                        error!("Tray failed to send {:?}: {}", id, e);
                    }
                }
            }
        });
    }

    fn send_control(&self, id: ControlCommandIdentifiers, value: Vec<u8>) {
        self.send_controls(vec![(id, value)]);
    }
}

/// Escape underscores so DBusMenu doesn't interpret them as keyboard mnemonics.
fn escape_mnemonic(text: &str) -> String {
    text.replace('_', "__")
}

fn lookup_device_name(mac: &str) -> Option<String> {
    load_devices()
        .get(mac)
        .map(|d| d.name.clone())
        .filter(|n| !n.is_empty())
}

impl ksni::Tray for PrettypodsTray {
    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }

    fn title(&self) -> String {
        if self.connected {
            self.display_name()
        } else {
            "Prettypods".into()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        icons::tray_icons()
    }

    fn tool_tip(&self) -> ToolTip {
        let title = if self.connected {
            self.display_name()
        } else {
            "Prettypods".to_string()
        };

        let description = self.tooltip_battery_summary().unwrap_or_else(|| {
            if self.connected {
                "Connected"
            } else {
                "Not connected"
            }
            .into()
        });

        ToolTip {
            icon_name: String::new(),
            icon_pixmap: vec![],
            title,
            description,
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.event_tx.send(BackendEvent::OpenWindow);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;

        let mut items: Vec<ksni::MenuItem<Self>> = Vec::new();

        if self.connected {
            items.push(
                StandardItem {
                    label: escape_mnemonic(&self.display_name()),
                    icon_data: icons::menu_badge_png(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.event_tx.send(BackendEvent::OpenWindow);
                    }),
                    ..Default::default()
                }
                .into(),
            );

            if let Some(hp) = format_pct(&self.battery_headphone) {
                items.push(
                    StandardItem {
                        label: hp,
                        icon_name: "audio-headphones-symbolic".into(),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            } else {
                if let Some(left) = format_pct(&self.battery_l) {
                    items.push(
                        StandardItem {
                            label: left,
                            icon_data: icons::airpod_l_menu_png(),
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
                if let Some(right) = format_pct(&self.battery_r) {
                    items.push(
                        StandardItem {
                            label: right,
                            icon_data: icons::airpod_r_menu_png(),
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
                if let Some(case) = format_pct(&self.battery_c) {
                    items.push(
                        StandardItem {
                            label: case,
                            icon_data: icons::case_menu_png(),
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
            }

            let options: [(&str, u8, Vec<u8>); 4] = [
                ("Off", 0x01, icons::mode_off_menu_png()),
                ("Noise Cancellation", 0x02, icons::mode_anc_menu_png()),
                ("Transparency", 0x03, icons::mode_transparency_menu_png()),
                ("Adaptive", 0x04, icons::mode_adaptive_menu_png()),
            ];

            items.push(MenuItem::Separator);
            for (label, value, icon_data) in options {
                items.push(
                    CheckmarkItem {
                        label: label.into(),
                        checked: self.listening_mode == Some(value),
                        icon_data,
                        activate: Box::new(move |this: &mut Self| {
                            this.listening_mode = Some(value);
                            if value == 0x01 && this.allow_off_option != Some(0x01) {
                                this.allow_off_option = Some(0x01);
                                this.send_controls(vec![
                                    (ControlCommandIdentifiers::AllowOffOption, vec![0x01]),
                                    (ControlCommandIdentifiers::ListeningMode, vec![0x01]),
                                ]);
                            } else {
                                this.send_control(
                                    ControlCommandIdentifiers::ListeningMode,
                                    vec![value],
                                );
                            }
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }

            items.push(MenuItem::Separator);
            items.push(
                CheckmarkItem {
                    label: "Conversation Awareness".into(),
                    checked: self.conversation_detect_enabled.unwrap_or(false),
                    enabled: self.conversation_detect_enabled.is_some(),
                    activate: Box::new(|this: &mut Self| {
                        if let Some(is_enabled) = this.conversation_detect_enabled {
                            let new_state = !is_enabled;
                            let value = if new_state { 0x01 } else { 0x02 };
                            this.conversation_detect_enabled = Some(new_state);
                            this.send_control(
                                ControlCommandIdentifiers::ConversationDetectConfig,
                                vec![value],
                            );
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            items.push(
                StandardItem {
                    label: "No AirPods Connected".into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Open Prettypods".into(),
                icon_data: icons::go_menu_png(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.event_tx.send(BackendEvent::OpenWindow);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "Quit Prettypods".into(),
                icon_data: icons::cross_menu_png(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.event_tx.send(BackendEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );

        items
    }
}

pub async fn spawn_tray(
    event_tx: broadcast::Sender<BackendEvent>,
    rt_handle: tokio::runtime::Handle,
    device_managers: Arc<RwLock<HashMap<String, DeviceManagers>>>,
) {
    let tray = PrettypodsTray {
        active_mac: None,
        device_name: None,
        connected: false,
        battery_headphone: None,
        battery_l: None,
        battery_r: None,
        battery_c: None,
        listening_mode: None,
        allow_off_option: None,
        conversation_detect_enabled: None,
        event_tx: event_tx.clone(),
        rt_handle,
        device_managers: Arc::clone(&device_managers),
    };

    let handle = match tray.spawn().await {
        Ok(h) => h,
        Err(e) => {
            error!("Failed to spawn system tray: {}", e);
            return;
        }
    };

    let mut rx = event_tx.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(BackendEvent::DeviceConnected(mac)) => {
                    let name = lookup_device_name(&mac);
                    let snapshot = {
                        let managers = device_managers.read().await;
                        if let Some(aacp) = managers.get(&mac).and_then(|m| m.get_aacp()) {
                            let state = aacp.state.lock().await;
                            let batteries = state.battery_info.clone();
                            let mut listening_mode = None;
                            let mut allow_off = None;
                            let mut conv_detect = None;
                            for status in &state.control_command_status_list {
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
                        handle
                            .update(|t: &mut PrettypodsTray| {
                                let switching_device =
                                    t.active_mac.as_deref() != Some(mac.as_str());
                                t.active_mac = Some(mac.clone());
                                t.device_name = name.clone();
                                t.connected = true;
                                if switching_device {
                                    t.battery_headphone = None;
                                    t.battery_l = None;
                                    t.battery_r = None;
                                    t.battery_c = None;
                                }
                                t.apply_batteries(&batteries);
                                t.listening_mode = listening_mode;
                                t.allow_off_option = allow_off;
                                t.conversation_detect_enabled = conv_detect;
                            })
                            .await;
                    }
                }
                Ok(BackendEvent::DeviceDisconnected(mac)) => {
                    handle
                        .update(|t: &mut PrettypodsTray| {
                            if t.active_mac.as_deref() == Some(mac.as_str()) {
                                t.connected = false;
                                t.active_mac = None;
                                t.device_name = None;
                                t.battery_headphone = None;
                                t.battery_l = None;
                                t.battery_r = None;
                                t.battery_c = None;
                                t.listening_mode = None;
                                t.allow_off_option = None;
                                t.conversation_detect_enabled = None;
                            }
                        })
                        .await;
                }
                Ok(BackendEvent::AacpEvent(mac, aacp_event)) => {
                    let latest_name = lookup_device_name(&mac);
                    match aacp_event {
                        AACPEvent::BatteryInfo(batteries) => {
                            handle
                                .update(|t: &mut PrettypodsTray| {
                                    t.active_mac = Some(mac.clone());
                                    if latest_name.is_some() {
                                        t.device_name = latest_name.clone();
                                    }
                                    t.connected = true;
                                    t.apply_batteries(&batteries);
                                })
                                .await;
                        }
                        AACPEvent::ControlCommand(status) => match status.identifier {
                            ControlCommandIdentifiers::ListeningMode => {
                                if let Some(&val) = status.value.first() {
                                    handle
                                        .update(|t: &mut PrettypodsTray| {
                                            if latest_name.is_some() {
                                                t.device_name = latest_name.clone();
                                            }
                                            t.listening_mode = Some(val);
                                        })
                                        .await;
                                }
                            }
                            ControlCommandIdentifiers::AllowOffOption => {
                                if let Some(&val) = status.value.first() {
                                    handle
                                        .update(|t: &mut PrettypodsTray| {
                                            t.allow_off_option = Some(val);
                                        })
                                        .await;
                                }
                            }
                            ControlCommandIdentifiers::ConversationDetectConfig => {
                                if let Some(&val) = status.value.first() {
                                    handle
                                        .update(|t: &mut PrettypodsTray| {
                                            t.conversation_detect_enabled = Some(val == 0x01);
                                        })
                                        .await;
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                Ok(BackendEvent::LeBatteryUpdate { mac, batteries }) => {
                    let latest_name = lookup_device_name(&mac);
                    handle
                        .update(|t: &mut PrettypodsTray| {
                            if t.active_mac.is_none()
                                || t.active_mac.as_deref() == Some(mac.as_str())
                            {
                                if t.active_mac.is_none() {
                                    t.active_mac = Some(mac.clone());
                                }
                                if t.device_name.is_none() && latest_name.is_some() {
                                    t.device_name = latest_name.clone();
                                }
                                t.apply_batteries(&batteries);
                            }
                        })
                        .await;
                }
                Ok(BackendEvent::Quit) => break,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!("Tray event receiver lagged by {} messages", n);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}
