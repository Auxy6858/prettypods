use crate::bluetooth::aacp::{BatteryComponent, BatteryInfo, BatteryStatus};
use crate::devices::enums::{DeviceData, DeviceInformation, DeviceType};
use crate::events::BackendEvent;
use crate::utils::{ah, get_devices_path, get_preferences_path, load_devices};
use aes::Aes128;
use aes::cipher::Array;
use aes::cipher::{BlockCipherDecrypt, KeyInit};
use bluer::monitor::{Monitor, MonitorEvent, Pattern};
use bluer::{Adapter, AdapterEvent, Address, DiscoveryFilter, DiscoveryTransport, Session};
use futures::StreamExt;
use hex;
use log::{debug, info};
use serde_json;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{Mutex, RwLock, broadcast};

fn decrypt(key: &[u8; 16], data: &[u8; 16]) -> [u8; 16] {
    let cipher = Aes128::new(&Array::from(*key));
    let mut block = Array::from(*data);
    cipher.decrypt_block(&mut block);
    block.into()
}

fn verify_rpa(addr: &str, irk: &[u8; 16]) -> bool {
    let rpa: Vec<u8> = addr
        .split(':')
        .filter_map(|s| u8::from_str_radix(s, 16).ok())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if rpa.len() != 6 {
        return false;
    }
    let prand: [u8; 3] = rpa[3..6].try_into().unwrap();
    let hash: [u8; 3] = rpa[0..3].try_into().unwrap();
    let computed_hash = ah(irk, &prand);
    debug!(
        "Verifying RPA: addr={}, hash={:?}, computed_hash={:?}",
        addr, hash, computed_hash
    );
    hash == computed_hash
}

fn le_battery_info(component: BatteryComponent, raw_byte: u8) -> BatteryInfo {
    let level = raw_byte & 0x7F;
    if raw_byte == 0xFF || level > 100 {
        BatteryInfo {
            component,
            level: 0,
            status: BatteryStatus::Disconnected,
        }
    } else {
        let charging = (raw_byte & 0x80) != 0;
        BatteryInfo {
            component,
            level,
            status: if charging {
                BatteryStatus::Charging
            } else {
                BatteryStatus::NotCharging
            },
        }
    }
}

fn nibble_battery_info(component: BatteryComponent, nibble: u8, charging: bool) -> BatteryInfo {
    if nibble > 10 {
        BatteryInfo {
            component,
            level: 0,
            status: BatteryStatus::Disconnected,
        }
    } else {
        BatteryInfo {
            component,
            level: nibble * 10,
            status: if charging {
                BatteryStatus::Charging
            } else {
                BatteryStatus::NotCharging
            },
        }
    }
}

/// Finds an Apple Continuity Proximity Pairing (type `0x07`) TLV record inside manufacturer data (`0x004C`).
fn find_proximity_pairing(apple_data: &[u8]) -> Option<&[u8]> {
    let mut offset = 0;
    while offset + 2 <= apple_data.len() {
        let msg_type = apple_data[offset];
        let msg_len = (apple_data[offset + 1] & 0x1F) as usize;
        let end = offset + 2 + msg_len;
        if end > apple_data.len() {
            break;
        }
        if msg_type == 0x07 && msg_len >= 9 && apple_data[offset + 2] != 0x06 {
            return Some(&apple_data[offset..end]);
        }
        offset = end;
    }
    None
}

/// Finds a standalone AirPods charging-case broadcast TLV (`0x07`, len >= 17, subtype `0x06`)
/// inside Apple Continuity manufacturer data (`0x004C`), returning the 16-byte AES-ECB ciphertext.
fn find_case_broadcast(apple_data: &[u8]) -> Option<[u8; 16]> {
    let mut offset = 0;
    while offset + 2 <= apple_data.len() {
        let msg_type = apple_data[offset];
        let msg_len = (apple_data[offset + 1] & 0x1F) as usize;
        let payload_start = offset + 2;
        let payload_end = payload_start + msg_len;
        if payload_end > apple_data.len() {
            break;
        }
        if msg_type == 0x07 && msg_len >= 17 && apple_data[payload_start] == 0x06 {
            return apple_data[payload_start + 1..payload_start + 17]
                .try_into()
                .ok();
        }
        offset = payload_end;
    }
    None
}

fn decode_case_broadcast(encrypted: &[u8; 16], key: &[u8; 16]) -> Option<Vec<BatteryInfo>> {
    let pt = decrypt(key, encrypted);
    if pt[1] != 0x20 || pt[15] != 0x00 {
        return None;
    }
    let valid_raw = |b: u8| b == 0xFF || (b & 0x7F) <= 100;
    if !valid_raw(pt[3]) || !valid_raw(pt[4]) || !valid_raw(pt[5]) {
        return None;
    }

    let batteries = vec![
        le_battery_info(BatteryComponent::Case, pt[3]),
        le_battery_info(BatteryComponent::Left, pt[4]),
        le_battery_info(BatteryComponent::Right, pt[5]),
    ];
    if batteries
        .iter()
        .any(|b| b.status != BatteryStatus::Disconnected)
    {
        Some(batteries)
    } else {
        None
    }
}

fn decode_proximity_batteries(
    pp: &[u8],
    enc_key: Option<&[u8; 16]>,
) -> Option<(Vec<BatteryInfo>, bool, bool)> {
    if pp.len() < 11 {
        return None;
    }

    let status = pp[5] as usize;
    let primary_left = (status >> 5) & 0x01 == 1;
    let this_in_case = (status >> 6) & 0x01 == 1;
    let xor_factor = primary_left ^ this_in_case;
    let is_left_in_ear = if xor_factor {
        (status & 0x02) != 0
    } else {
        (status & 0x08) != 0
    };
    let is_right_in_ear = if xor_factor {
        (status & 0x08) != 0
    } else {
        (status & 0x02) != 0
    };
    let is_flipped = !primary_left;

    // Prefer exact 1%-step AES-128 decrypted battery bytes when available.
    if let Some(key) = enc_key
        && pp.len() >= 27
    {
        let last_16: [u8; 16] = pp[pp.len() - 16..].try_into().ok()?;
        let decrypted = decrypt(key, &last_16);
        let left_byte = decrypted[if is_flipped { 2 } else { 1 }];
        let right_byte = decrypted[if is_flipped { 1 } else { 2 }];
        let case_byte = decrypted[3];

        let batteries = vec![
            le_battery_info(BatteryComponent::Left, left_byte),
            le_battery_info(BatteryComponent::Right, right_byte),
            le_battery_info(BatteryComponent::Case, case_byte),
        ];

        // Only accept decrypted payload if at least one component decoded to a valid level or 0xFF.
        let valid_raw = |b: u8| b == 0xFF || (b & 0x7F) <= 100;
        if valid_raw(left_byte) && valid_raw(right_byte) && valid_raw(case_byte) {
            return Some((batteries, is_left_in_ear, is_right_in_ear));
        }
    }

    // Fallback: unencrypted 10%-step battery nibbles in pp[6..=7].
    let left_nibble = if is_flipped {
        (pp[6] >> 4) & 0x0F
    } else {
        pp[6] & 0x0F
    };
    let right_nibble = if is_flipped {
        pp[6] & 0x0F
    } else {
        (pp[6] >> 4) & 0x0F
    };
    let case_nibble = pp[7] & 0x0F;
    let charge_flags = (pp[7] >> 4) & 0x0F;
    let left_charging = if is_flipped {
        (charge_flags & 0x02) != 0
    } else {
        (charge_flags & 0x01) != 0
    };
    let right_charging = if is_flipped {
        (charge_flags & 0x01) != 0
    } else {
        (charge_flags & 0x02) != 0
    };
    let case_charging = (charge_flags & 0x04) != 0;

    let batteries = vec![
        nibble_battery_info(BatteryComponent::Left, left_nibble, left_charging),
        nibble_battery_info(BatteryComponent::Right, right_nibble, right_charging),
        nibble_battery_info(BatteryComponent::Case, case_nibble, case_charging),
    ];
    Some((batteries, is_left_in_ear, is_right_in_ear))
}

fn devices_mtime() -> Option<SystemTime> {
    std::fs::metadata(get_devices_path())
        .and_then(|m| m.modified())
        .ok()
}

fn enc_key_for_mac(devices: &HashMap<String, DeviceData>, mac: &str) -> Option<[u8; 16]> {
    let device_data = devices.get(mac)?;
    let Some(DeviceInformation::AirPods(info)) = &device_data.information else {
        return None;
    };
    let bytes = hex::decode(&info.le_keys.enc_key).ok()?;
    bytes.as_slice().try_into().ok()
}

async fn process_manufacturer_data(
    data: &HashMap<u16, Vec<u8>>,
    airpods_mac: &str,
    addr_str: &str,
    devices_cache: &Arc<RwLock<HashMap<String, DeviceData>>>,
    connecting_macs: &Arc<Mutex<HashSet<Address>>>,
    event_tx: &broadcast::Sender<BackendEvent>,
) {
    let Some(apple_data) = data.get(&76) else {
        return;
    };
    let Some(pp) = find_proximity_pairing(apple_data) else {
        return;
    };

    let enc_key = {
        let guard = devices_cache.read().await;
        enc_key_for_mac(&guard, airpods_mac)
    };

    let connection_state = pp[10] as usize;
    debug!("Connection state for {}: {}", airpods_mac, connection_state);
    if connection_state == 0x00 {
        let pref_path = get_preferences_path();
        let preferences: HashMap<String, HashMap<String, bool>> =
            std::fs::read_to_string(&pref_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
        let auto_connect = preferences
            .get(airpods_mac)
            .and_then(|prefs| prefs.get("autoConnect"))
            .copied()
            .unwrap_or(true);
        debug!(
            "Auto-connect preference for {}: {}",
            airpods_mac, auto_connect
        );
        if auto_connect && let Ok(real_address) = Address::from_str(addr_str) {
            let mut cm = connecting_macs.lock().await;
            if !cm.contains(&real_address) {
                cm.insert(real_address);
                drop(cm);
                info!(
                    "AirPods are disconnected, attempting to connect to {}",
                    airpods_mac
                );
                let output = tokio::process::Command::new("bluetoothctl")
                    .arg("connect")
                    .arg(airpods_mac)
                    .output()
                    .await;
                match output {
                    Ok(output) => {
                        if output.status.success() {
                            info!("Successfully connected to AirPods {}", airpods_mac);
                            connecting_macs.lock().await.remove(&real_address);
                        } else {
                            let stderr = String::from_utf8_lossy(&output.stderr);
                            info!("Failed to connect to AirPods {}: {}", airpods_mac, stderr);
                        }
                    }
                    Err(e) => {
                        info!(
                            "Failed to execute bluetoothctl to connect to AirPods {}: {}",
                            airpods_mac, e
                        );
                    }
                }
            } else {
                debug!(
                    "Already connecting to {}, skipping duplicate attempt.",
                    airpods_mac
                );
            }
        }
    }

    if let Some((batteries, is_left_in_ear, is_right_in_ear)) =
        decode_proximity_batteries(pp, enc_key.as_ref())
    {
        let has_any_valid = batteries
            .iter()
            .any(|b| b.status != BatteryStatus::Disconnected);
        if has_any_valid {
            debug!(
                "LE Battery status for {}: {:?}, InEar: L:{} R:{}",
                airpods_mac, batteries, is_left_in_ear, is_right_in_ear
            );
            let _ = event_tx.send(BackendEvent::LeBatteryUpdate {
                mac: airpods_mac.to_string(),
                batteries,
            });
        }
    }
}

async fn process_case_manufacturer_data(
    data: &HashMap<u16, Vec<u8>>,
    airpods_mac: &str,
    devices_cache: &Arc<RwLock<HashMap<String, DeviceData>>>,
    event_tx: &broadcast::Sender<BackendEvent>,
) {
    let Some(apple_data) = data.get(&76) else {
        return;
    };
    let Some(encrypted) = find_case_broadcast(apple_data) else {
        return;
    };
    let enc_key = {
        let guard = devices_cache.read().await;
        enc_key_for_mac(&guard, airpods_mac)
    };
    let Some(enc_key) = enc_key else {
        return;
    };
    if let Some(batteries) = decode_case_broadcast(&encrypted, &enc_key) {
        debug!("LE Case Battery status for {}: {:?}", airpods_mac, batteries);
        let _ = event_tx.send(BackendEvent::LeBatteryUpdate {
            mac: airpods_mac.to_string(),
            batteries,
        });
    }
}

struct LeDeviceTracker {
    devices_cache: Arc<RwLock<HashMap<String, DeviceData>>>,
    last_mtime: Option<SystemTime>,
    verified_macs: HashMap<Address, String>,
    verified_case_macs: HashMap<Address, String>,
    failed_macs: HashSet<Address>,
    watched_addrs: Arc<Mutex<HashSet<Address>>>,
    connecting_macs: Arc<Mutex<HashSet<Address>>>,
    event_tx: broadcast::Sender<BackendEvent>,
}

impl LeDeviceTracker {
    fn new(event_tx: broadcast::Sender<BackendEvent>) -> Self {
        Self {
            devices_cache: Arc::new(RwLock::new(load_devices())),
            last_mtime: devices_mtime(),
            verified_macs: HashMap::new(),
            verified_case_macs: HashMap::new(),
            failed_macs: HashSet::new(),
            watched_addrs: Arc::new(Mutex::new(HashSet::new())),
            connecting_macs: Arc::new(Mutex::new(HashSet::new())),
            event_tx,
        }
    }

    async fn reload_devices_if_changed(&mut self) -> bool {
        let current_mtime = devices_mtime();
        if current_mtime != self.last_mtime {
            self.last_mtime = current_mtime;
            let reloaded = load_devices();
            *self.devices_cache.write().await = reloaded;
            self.failed_macs.clear();
            debug!("Reloaded devices.json in LE monitor");
            true
        } else {
            false
        }
    }

    fn handle_device_lost(&mut self, addr: Address) {
        self.verified_macs.remove(&addr);
        self.verified_case_macs.remove(&addr);
        self.failed_macs.remove(&addr);
    }

    async fn handle_device_found(&mut self, adapter: &Adapter, addr: Address) {
        if self.reload_devices_if_changed().await
            && let Ok(existing_addrs) = adapter.device_addresses().await
        {
            for existing in existing_addrs {
                if existing != addr {
                    self.process_device(adapter, existing).await;
                }
            }
        }
        self.process_device(adapter, addr).await;
    }

    async fn try_handle_case_advertisement(
        &mut self,
        dev: &bluer::Device,
        addr: Address,
        data: &HashMap<u16, Vec<u8>>,
    ) -> bool {
        let Some(apple_data) = data.get(&76) else {
            return false;
        };
        let Some(encrypted) = find_case_broadcast(apple_data) else {
            return false;
        };

        let matched = if let Some(airpods_mac) = self.verified_case_macs.get(&addr).cloned() {
            let guard = self.devices_cache.read().await;
            enc_key_for_mac(&guard, &airpods_mac)
                .and_then(|key| decode_case_broadcast(&encrypted, &key))
                .map(|batteries| (airpods_mac, batteries))
        } else {
            let guard = self.devices_cache.read().await;
            let mut found = None;
            for (airpods_mac, device_data) in guard.iter() {
                if device_data.type_ == DeviceType::AirPods
                    && let Some(key) = enc_key_for_mac(&guard, airpods_mac)
                    && let Some(batteries) = decode_case_broadcast(&encrypted, &key)
                {
                    found = Some((airpods_mac.clone(), batteries));
                    break;
                }
            }
            drop(guard);
            if let Some((ref airpods_mac, _)) = found {
                info!(
                    "Matched charging case broadcast ({}) for {}",
                    addr, airpods_mac
                );
                self.verified_case_macs.insert(addr, airpods_mac.clone());
                self.failed_macs.remove(&addr);
            }
            found
        };

        let Some((airpods_mac, batteries)) = matched else {
            return false;
        };

        debug!("LE Case Battery status for {}: {:?}", airpods_mac, batteries);
        let _ = self.event_tx.send(BackendEvent::LeBatteryUpdate {
            mac: airpods_mac.clone(),
            batteries,
        });

        let should_watch = self.watched_addrs.lock().await.insert(addr);
        if should_watch {
            if let Ok(mut events) = dev.events().await {
                let event_tx_clone = self.event_tx.clone();
                let devices_cache_clone = Arc::clone(&self.devices_cache);
                let watched_addrs_clone = Arc::clone(&self.watched_addrs);
                tokio::spawn(async move {
                    while let Some(ev) = events.next().await {
                        if let bluer::DeviceEvent::PropertyChanged(
                            bluer::DeviceProperty::ManufacturerData(data),
                        ) = ev
                        {
                            process_case_manufacturer_data(
                                &data,
                                &airpods_mac,
                                &devices_cache_clone,
                                &event_tx_clone,
                            )
                            .await;
                        }
                    }
                    watched_addrs_clone.lock().await.remove(&addr);
                });
            } else {
                self.watched_addrs.lock().await.remove(&addr);
            }
        }

        true
    }

    async fn process_device(&mut self, adapter: &Adapter, addr: Address) {
        let Ok(dev) = adapter.device(addr) else {
            return;
        };

        let initial_data = dev.manufacturer_data().await.ok().flatten();

        // Charging cases (AirPods Pro 2, AirPods 4 ANC, etc.) broadcast under their own rotating
        // address that does not resolve against the earbuds' IRK, using a 0x07/0x06 TLV encrypted
        // with the same ENC_KEY. Check for case broadcasts before applying IRK filtering.
        if let Some(ref data) = initial_data
            && self.try_handle_case_advertisement(&dev, addr, data).await
        {
            return;
        }

        let addr_str = addr.to_string();

        let matched_airpods_mac = if let Some(airpods_mac) = self.verified_macs.get(&addr) {
            Some(airpods_mac.clone())
        } else if self.failed_macs.contains(&addr) {
            None
        } else {
            debug!("Checking RPA for device: {}", addr_str);
            let guard = self.devices_cache.read().await;
            let mut found_mac = None;
            for (airpods_mac, device_data) in guard.iter() {
                if device_data.type_ == DeviceType::AirPods
                    && let Some(DeviceInformation::AirPods(info)) = &device_data.information
                    && let Ok(irk_bytes) = hex::decode(&info.le_keys.irk)
                    && irk_bytes.len() == 16
                {
                    let irk: [u8; 16] = irk_bytes.as_slice().try_into().unwrap();
                    if verify_rpa(&addr_str, &irk) {
                        info!(
                            "Matched our device ({}) with the irk for {}",
                            addr, airpods_mac
                        );
                        self.verified_macs.insert(addr, airpods_mac.clone());
                        found_mac = Some(airpods_mac.clone());
                        break;
                    }
                }
            }
            drop(guard);

            if found_mac.is_none() {
                if self.failed_macs.len() > 2048 {
                    self.failed_macs.clear();
                }
                self.failed_macs.insert(addr);
                debug!("Device {} did not match any of our irks", addr);
            }
            found_mac
        };

        let Some(airpods_mac) = matched_airpods_mac else {
            return;
        };

        // Immediately process the advertisement data that triggered DeviceFound
        // (critical for brief closed-case beacons whose ManufacturerData may not change again).
        if let Some(ref initial_data) = initial_data {
            process_manufacturer_data(
                initial_data,
                &airpods_mac,
                &addr_str,
                &self.devices_cache,
                &self.connecting_macs,
                &self.event_tx,
            )
            .await;
        }

        // Spawn at most one property-change watcher per active RPA.
        let should_watch = self.watched_addrs.lock().await.insert(addr);
        if !should_watch {
            return;
        }

        let Ok(mut events) = dev.events().await else {
            self.watched_addrs.lock().await.remove(&addr);
            return;
        };
        let event_tx_clone = self.event_tx.clone();
        let devices_cache_clone = Arc::clone(&self.devices_cache);
        let connecting_macs_clone = Arc::clone(&self.connecting_macs);
        let watched_addrs_clone = Arc::clone(&self.watched_addrs);
        tokio::spawn(async move {
            while let Some(ev) = events.next().await {
                if let bluer::DeviceEvent::PropertyChanged(
                    bluer::DeviceProperty::ManufacturerData(data),
                ) = ev
                {
                    process_manufacturer_data(
                        &data,
                        &airpods_mac,
                        &addr_str,
                        &devices_cache_clone,
                        &connecting_macs_clone,
                        &event_tx_clone,
                    )
                    .await;
                }
            }
            watched_addrs_clone.lock().await.remove(&addr);
        });
    }
}

async fn run_le_discovery_fallback(adapter: &Adapter, tracker: &mut LeDeviceTracker) {
    loop {
        if !adapter.is_powered().await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }

        let filter = DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            duplicate_data: true,
            ..Default::default()
        };
        if let Err(e) = adapter.set_discovery_filter(filter).await {
            debug!("Failed to set LE discovery filter: {}", e);
        }

        match adapter.discover_devices().await {
            Ok(mut stream) => {
                debug!("Started fallback LE discovery");
                while let Some(evt) = stream.next().await {
                    match evt {
                        AdapterEvent::DeviceAdded(addr) => {
                            tracker.handle_device_found(adapter, addr).await;
                        }
                        AdapterEvent::DeviceRemoved(addr) => {
                            tracker.handle_device_lost(addr);
                        }
                        _ => {}
                    }
                }
                debug!("Fallback LE discovery stream ended, restarting shortly");
            }
            Err(e) => {
                debug!("Fallback LE discovery error: {}, retrying shortly", e);
            }
        }

        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub async fn start_le_monitor(event_tx: broadcast::Sender<BackendEvent>) -> bluer::Result<()> {
    let session = Session::new().await?;
    let adapter = session.default_adapter().await?;
    adapter.set_powered(true).await?;

    let mut tracker = LeDeviceTracker::new(event_tx);

    let pattern = Pattern {
        data_type: 0xFF, // Manufacturer specific data
        start_position: 0,
        content: vec![0x4C, 0x00], // Apple manufacturer ID (76) in LE
    };

    let monitor_handle = match adapter.monitor().await {
        Ok(mm) => mm
            .register(Monitor {
                monitor_type: bluer::monitor::Type::OrPatterns,
                rssi_low_threshold: None,
                rssi_high_threshold: None,
                rssi_low_timeout: None,
                rssi_high_timeout: None,
                rssi_sampling_period: None,
                patterns: Some(vec![pattern]),
                ..Default::default()
            })
            .await,
        Err(e) => Err(e),
    };

    match monitor_handle {
        Ok(mut monitor_handle) => {
            debug!("Started LE monitor");
            while let Some(mevt) = monitor_handle.next().await {
                match mevt {
                    MonitorEvent::DeviceLost(devid) => {
                        tracker.handle_device_lost(devid.device);
                    }
                    MonitorEvent::DeviceFound(devid) => {
                        tracker.handle_device_found(&adapter, devid.device).await;
                    }
                    _ => {}
                }
            }
        }
        Err(e) => {
            info!(
                "BlueZ AdvertisementMonitorManager1 unavailable ({}); falling back to LE discovery",
                e
            );
            run_le_discovery_fallback(&adapter, &mut tracker).await;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_proximity_pairing_skips_other_continuity_tlvs() {
        // Nearby Info (0x10, len 3) followed by Proximity Pairing (0x07, len 0x19 = 25)
        let mut payload = vec![0x10, 0x03, 0xAA, 0xBB, 0xCC, 0x07, 0x19];
        payload.extend_from_slice(&[0u8; 25]);
        let found = find_proximity_pairing(&payload).expect("should find 0x07 TLV");
        assert_eq!(found.len(), 27);
        assert_eq!(found[0], 0x07);
        assert_eq!(found[1], 0x19);
    }

    #[test]
    fn find_proximity_pairing_rejects_find_my_only() {
        let mut payload = vec![0x12, 0x19];
        payload.extend_from_slice(&[0u8; 25]);
        assert!(find_proximity_pairing(&payload).is_none());
    }

    #[test]
    fn le_battery_info_handles_charging_disconnected_and_out_of_range() {
        let charging = le_battery_info(BatteryComponent::Case, 0x80 | 64);
        assert_eq!(charging.level, 64);
        assert_eq!(charging.status, BatteryStatus::Charging);

        let not_charging = le_battery_info(BatteryComponent::Left, 85);
        assert_eq!(not_charging.level, 85);
        assert_eq!(not_charging.status, BatteryStatus::NotCharging);

        let disconnected = le_battery_info(BatteryComponent::Right, 0xFF);
        assert_eq!(disconnected.status, BatteryStatus::Disconnected);

        let bogus = le_battery_info(BatteryComponent::Case, 120);
        assert_eq!(bogus.status, BatteryStatus::Disconnected);
    }

    #[test]
    fn merge_battery_info_preserves_known_values_on_disconnected() {
        use crate::bluetooth::aacp::merge_battery_info;

        let mut state = vec![
            BatteryInfo {
                component: BatteryComponent::Left,
                level: 100,
                status: BatteryStatus::NotCharging,
            },
            BatteryInfo {
                component: BatteryComponent::Right,
                level: 79,
                status: BatteryStatus::Charging,
            },
            BatteryInfo {
                component: BatteryComponent::Case,
                level: 35,
                status: BatteryStatus::NotCharging,
            },
        ];

        // Simulated AACP update when case closes with right bud inside:
        // Left drops to 99%, Right & Case report Disconnected.
        let closed_case_aacp = vec![
            BatteryInfo {
                component: BatteryComponent::Left,
                level: 99,
                status: BatteryStatus::NotCharging,
            },
            BatteryInfo {
                component: BatteryComponent::Right,
                level: 0,
                status: BatteryStatus::Disconnected,
            },
            BatteryInfo {
                component: BatteryComponent::Case,
                level: 0,
                status: BatteryStatus::Disconnected,
            },
        ];
        merge_battery_info(&mut state, &closed_case_aacp);

        assert_eq!(state.len(), 3);
        assert_eq!(state[0].level, 99);
        assert_eq!(state[1].level, 79);
        assert_eq!(state[1].status, BatteryStatus::Charging);
        assert_eq!(state[2].level, 35);
        assert_eq!(state[2].status, BatteryStatus::NotCharging);

        // Fresh closed-case BLE beacon updates Case to 34% and Right to 82%.
        let ble_beacon = vec![
            BatteryInfo {
                component: BatteryComponent::Left,
                level: 0,
                status: BatteryStatus::Disconnected,
            },
            BatteryInfo {
                component: BatteryComponent::Right,
                level: 82,
                status: BatteryStatus::Charging,
            },
            BatteryInfo {
                component: BatteryComponent::Case,
                level: 34,
                status: BatteryStatus::NotCharging,
            },
        ];
        merge_battery_info(&mut state, &ble_beacon);

        assert_eq!(state[0].level, 99);
        assert_eq!(state[1].level, 82);
        assert_eq!(state[2].level, 34);
    }

    #[test]
    fn find_and_decode_case_broadcast_parses_case_and_in_case_bud() {
        use aes::cipher::BlockCipherEncrypt;

        let key = [0x11u8; 16];
        // Model 0x201C (AirPods 4 ANC case), Case 33% not charging, Left 100% charging, Right disconnected
        let plaintext: [u8; 16] = [
            0x1C, 0x20, 0x0C, 33, 0x80 | 100, 0xFF, 0x5B, 0x02, 0, 0, 0, 0, 0xD4, 0x1D, 0, 0,
        ];
        let cipher = Aes128::new(&Array::from(key));
        let mut encrypted = Array::from(plaintext);
        cipher.encrypt_block(&mut encrypted);

        // Preceded by Find My 0x12 TLV (4 bytes)
        let mut apple_data = vec![0x12, 0x02, 0xA6, 0x02, 0x07, 0x11, 0x06];
        apple_data.extend_from_slice(&encrypted);

        assert!(find_proximity_pairing(&apple_data).is_none());
        let extracted = find_case_broadcast(&apple_data).expect("should find 0x07/0x06 TLV");
        let batteries =
            decode_case_broadcast(&extracted, &key).expect("should decode case batteries");

        assert_eq!(batteries.len(), 3);
        assert_eq!(batteries[0].component, BatteryComponent::Case);
        assert_eq!(batteries[0].level, 33);
        assert_eq!(batteries[0].status, BatteryStatus::NotCharging);
        assert_eq!(batteries[1].component, BatteryComponent::Left);
        assert_eq!(batteries[1].level, 100);
        assert_eq!(batteries[1].status, BatteryStatus::Charging);
        assert_eq!(batteries[2].component, BatteryComponent::Right);
        assert_eq!(batteries[2].status, BatteryStatus::Disconnected);
    }
}
