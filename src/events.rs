use crate::bluetooth::aacp::{AACPEvent, BatteryInfo};

#[derive(Debug, Clone)]
pub enum BackendEvent {
    OpenWindow,
    Quit,
    DeviceConnected(String),      // mac
    DeviceDisconnected(String),   // mac
    AacpEvent(String, AACPEvent), // mac, event
    LeBatteryUpdate {
        mac: String,
        batteries: Vec<BatteryInfo>,
    },
}
