use crate::bluetooth::aacp::{
    AACPManager, BatteryComponent, BatteryInfo, BatteryStatus, ControlCommandIdentifiers,
};
use crate::devices::airpods::AirPodsInformation;
use crate::devices::enums::{AirPodsNoiseControlMode, AirPodsState};
use crate::gnome_ui::{icons, video_cache};
use adw::prelude::*;
use gtk::glib;
use image_webp::{DecodingError, WebPDecoder};
use log::{debug, error};
use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

enum HeroPlayback {
    Webp {
        tick_id: gtk::TickCallbackId,
        active: Rc<Cell<bool>>,
    },
    Media(gtk::MediaFile),
}

impl HeroPlayback {
    fn stop(self, widget_destroying: bool) {
        match self {
            Self::Webp { tick_id, active } => {
                if !widget_destroying && active.replace(false) {
                    tick_id.remove();
                }
            }
            Self::Media(media) => {
                media.pause();
                media.clear();
            }
        }
    }
}

struct AnimatedWebpPlayer {
    decoder: WebPDecoder<Cursor<Vec<u8>>>,
    width: i32,
    height: i32,
    stride: usize,
    format: gtk::gdk::MemoryFormat,
    animated: bool,
    buf: Vec<u8>,
}

impl AnimatedWebpPlayer {
    fn open(path: &Path) -> Result<Self, String> {
        let data = std::fs::read(path).map_err(|e| format!("failed to read {:?}: {e}", path))?;
        let mut decoder =
            WebPDecoder::new(Cursor::new(data)).map_err(|e| format!("invalid webp: {e}"))?;
        let (w, h) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let animated = decoder.is_animated();
        if animated {
            let _ = decoder.set_background_color([0, 0, 0, 0]);
        }
        let buf_size = decoder
            .output_buffer_size()
            .ok_or_else(|| "webp image dimensions overflow".to_string())?;
        let bpp = if has_alpha { 4 } else { 3 };
        let format = if has_alpha {
            gtk::gdk::MemoryFormat::R8g8b8a8
        } else {
            gtk::gdk::MemoryFormat::R8g8b8
        };

        Ok(Self {
            decoder,
            width: w as i32,
            height: h as i32,
            stride: w as usize * bpp,
            format,
            animated,
            buf: vec![0u8; buf_size],
        })
    }

    /// Decodes the next frame into `self.buf`, returning `Ok(Some(delay_ms))`
    /// for each frame and `Ok(None)` once the final frame has been shown.
    fn decode_next_frame(&mut self) -> Result<Option<u32>, String> {
        if self.animated {
            match self.decoder.read_frame(&mut self.buf) {
                Ok(ms) => Ok(Some(ms)),
                Err(DecodingError::NoMoreFrames) => Ok(None),
                Err(e) => Err(format!("failed to decode webp frame: {e}")),
            }
        } else {
            self.decoder
                .read_image(&mut self.buf)
                .map_err(|e| format!("failed to decode static webp: {e}"))?;
            Ok(Some(0))
        }
    }

    fn next_frame(&mut self) -> Result<Option<(gtk::gdk::MemoryTexture, i64)>, String> {
        let Some(delay_ms) = self.decode_next_frame()? else {
            return Ok(None);
        };
        let bytes = glib::Bytes::from(&self.buf);
        let texture =
            gtk::gdk::MemoryTexture::new(self.width, self.height, self.format, &bytes, self.stride);
        let delay_us = (delay_ms.max(16) as i64) * 1000;
        Ok(Some((texture, delay_us)))
    }
}

#[derive(Clone)]
struct BatteryCardWidgets {
    container: gtk::Box,
    level_bar: gtk::LevelBar,
    value_label: gtk::Label,
}

impl BatteryCardWidgets {
    fn new(title: &str, svg_icon: Option<&[u8]>) -> Self {
        let container = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .hexpand(true)
            .css_classes(["card"])
            .build();

        let inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(14)
            .margin_end(14)
            .build();

        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();

        if let Some(svg_bytes) = svg_icon
            && let Some(texture) = icons::render_svg_texture_themed(svg_bytes, 20)
        {
            let icon = gtk::Image::builder()
                .paintable(&texture)
                .pixel_size(20)
                .valign(gtk::Align::Center)
                .build();
            header.append(&icon);
        }

        let title_label = gtk::Label::builder()
            .label(title)
            .css_classes(["dim-label", "caption-heading"])
            .xalign(0.0)
            .hexpand(true)
            .build();

        let value_label = gtk::Label::builder()
            .label("—")
            .css_classes(["title-4", "numeric"])
            .xalign(1.0)
            .build();

        header.append(&title_label);
        header.append(&value_label);

        let level_bar = gtk::LevelBar::builder()
            .min_value(0.0)
            .max_value(100.0)
            .value(0.0)
            .build();
        level_bar.add_offset_value("low", 20.0);
        level_bar.add_offset_value("high", 60.0);
        level_bar.add_offset_value("full", 100.0);

        inner.append(&header);
        inner.append(&level_bar);
        container.append(&inner);

        Self {
            container,
            level_bar,
            value_label,
        }
    }

    fn update(&self, info: Option<&BatteryInfo>) {
        match info {
            Some(b) if b.status != BatteryStatus::Disconnected => {
                self.value_label.set_label(&format!("{}%", b.level));
                self.level_bar.set_value(b.level as f64);
                self.container.set_visible(true);
            }
            _ => {
                self.value_label.set_label("—");
                self.level_bar.set_value(0.0);
            }
        }
    }
}

pub struct AirPodsView {
    pub widget: adw::PreferencesPage,
    updating: Rc<Cell<bool>>,
    modes: Vec<AirPodsNoiseControlMode>,
    hero_picture: gtk::Picture,
    hero_playback: Rc<RefCell<Option<HeroPlayback>>>,
    loaded_video_model: Rc<RefCell<Option<String>>>,
    rt_handle: tokio::runtime::Handle,
    title_label: gtk::Label,
    headphone_card: BatteryCardWidgets,
    left_card: BatteryCardWidgets,
    right_card: BatteryCardWidgets,
    case_card: BatteryCardWidgets,
    rename_row: adw::EntryRow,
    listening_mode_row: adw::ComboRow,
    personalized_volume_row: adw::SwitchRow,
    conversation_awareness_row: adw::SwitchRow,
    allow_off_row: adw::SwitchRow,
    info_group: adw::PreferencesGroup,
    info_rows: RefCell<Vec<adw::ActionRow>>,
    toast_overlay: adw::ToastOverlay,
}

impl AirPodsView {
    pub fn new(
        state: &AirPodsState,
        info: Option<&AirPodsInformation>,
        aacp_manager: Arc<AACPManager>,
        rt_handle: tokio::runtime::Handle,
        toast_overlay: adw::ToastOverlay,
    ) -> Self {
        let page = adw::PreferencesPage::new();
        let updating = Rc::new(Cell::new(true));

        // Hero & Battery section
        let hero_group = adw::PreferencesGroup::new();

        let hero_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();

        let title_label = gtk::Label::builder()
            .label(&state.device_name)
            .css_classes(["title-2"])
            .xalign(0.5)
            .halign(gtk::Align::Center)
            .build();
        hero_box.append(&title_label);

        let hero_picture = gtk::Picture::builder()
            .height_request(200)
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Contain)
            .halign(gtk::Align::Center)
            .visible(false)
            .build();
        let hero_playback: Rc<RefCell<Option<HeroPlayback>>> = Rc::new(RefCell::new(None));
        let loaded_video_model: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        {
            let playback_ref = Rc::clone(&hero_playback);
            hero_picture.connect_map(move |_| {
                if let Some(HeroPlayback::Media(media)) = playback_ref.borrow().as_ref() {
                    media.play();
                }
            });
        }
        {
            let playback_ref = Rc::clone(&hero_playback);
            hero_picture.connect_unmap(move |_| {
                if let Some(HeroPlayback::Media(media)) = playback_ref.borrow().as_ref() {
                    media.pause();
                }
            });
        }
        {
            let playback_ref = Rc::clone(&hero_playback);
            hero_picture.connect_destroy(move |_| {
                if let Some(playback) = playback_ref.borrow_mut().take() {
                    playback.stop(true);
                }
            });
        }

        hero_box.append(&hero_picture);

        let battery_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .homogeneous(true)
            .build();

        let headphone_card = BatteryCardWidgets::new("Headphones", Some(icons::AIRPODS_SVG));
        let left_card = BatteryCardWidgets::new("Left", Some(icons::AIRPOD_L_SVG));
        let right_card = BatteryCardWidgets::new("Right", Some(icons::AIRPOD_R_SVG));
        let case_card = BatteryCardWidgets::new("Case", Some(icons::CASE_SVG));

        headphone_card.container.set_visible(false);
        battery_row.append(&headphone_card.container);
        battery_row.append(&left_card.container);
        battery_row.append(&right_card.container);
        battery_row.append(&case_card.container);
        hero_box.append(&battery_row);

        hero_group.add(&hero_box);
        page.add(&hero_group);

        // General group (Name + Listening Mode)
        let general_group = adw::PreferencesGroup::builder().title("General").build();

        let rename_row = adw::EntryRow::builder()
            .title("Name")
            .text(&state.device_name)
            .show_apply_button(true)
            .build();

        {
            let aacp = Arc::clone(&aacp_manager);
            let rt = rt_handle.clone();
            let toast_overlay = toast_overlay.clone();
            let title_label = title_label.clone();
            rename_row.connect_apply(move |row| {
                let new_name = row.text().to_string();
                if new_name.trim().is_empty() {
                    return;
                }
                title_label.set_label(&new_name);
                let aacp = Arc::clone(&aacp);
                let name_for_task = new_name.clone();
                rt.spawn(async move {
                    if let Err(e) = aacp.send_rename_packet(&name_for_task).await {
                        error!("Failed to send rename packet: {}", e);
                    }
                });
                toast_overlay.add_toast(adw::Toast::new(&format!("Renamed to {}", new_name)));
            });
        }
        general_group.add(&rename_row);

        let modes = AirPodsNoiseControlMode::all();
        let mode_labels: Vec<String> = modes.iter().map(|m| m.to_string()).collect();
        let mode_str_refs: Vec<&str> = mode_labels.iter().map(|s| s.as_str()).collect();
        let mode_model = gtk::StringList::new(&mode_str_refs);

        let selected_idx = modes
            .iter()
            .position(|&m| m == state.noise_control_mode)
            .unwrap_or(0) as u32;

        let listening_mode_row = adw::ComboRow::builder()
            .title("Listening Mode")
            .model(&mode_model)
            .selected(selected_idx)
            .build();

        // Audio Settings group
        let audio_group = adw::PreferencesGroup::builder()
            .title("Audio Settings")
            .build();

        let personalized_volume_row = adw::SwitchRow::builder()
            .title("Personalized Volume")
            .subtitle("Adjusts the volume in response to your environment.")
            .active(state.personalized_volume_enabled)
            .build();

        {
            let aacp = Arc::clone(&aacp_manager);
            let rt = rt_handle.clone();
            let updating = Rc::clone(&updating);
            personalized_volume_row.connect_active_notify(move |row| {
                if updating.get() {
                    return;
                }
                let val = if row.is_active() { 0x01 } else { 0x02 };
                let aacp = Arc::clone(&aacp);
                rt.spawn(async move {
                    if let Err(e) = aacp
                        .send_control_command(
                            ControlCommandIdentifiers::AdaptiveVolumeConfig,
                            &[val],
                        )
                        .await
                    {
                        error!("Failed to send Personalized Volume command: {}", e);
                    }
                });
            });
        }
        audio_group.add(&personalized_volume_row);

        let conversation_awareness_row = adw::SwitchRow::builder()
            .title("Conversation Awareness")
            .subtitle("Lowers the volume of your audio when it detects that you are speaking.")
            .active(state.conversation_awareness_enabled)
            .build();

        {
            let aacp = Arc::clone(&aacp_manager);
            let rt = rt_handle.clone();
            let updating = Rc::clone(&updating);
            conversation_awareness_row.connect_active_notify(move |row| {
                if updating.get() {
                    return;
                }
                let val = if row.is_active() { 0x01 } else { 0x02 };
                let aacp = Arc::clone(&aacp);
                rt.spawn(async move {
                    if let Err(e) = aacp
                        .send_control_command(
                            ControlCommandIdentifiers::ConversationDetectConfig,
                            &[val],
                        )
                        .await
                    {
                        error!("Failed to send Conversation Awareness command: {}", e);
                    }
                });
            });
        }
        audio_group.add(&conversation_awareness_row);

        let allow_off_row = adw::SwitchRow::builder()
            .title("Off Listening Mode")
            .subtitle("When on, listening modes include an Off option. Loud sound levels are not reduced when Off.")
            .active(state.allow_off_mode)
            .build();

        {
            let aacp = Arc::clone(&aacp_manager);
            let rt = rt_handle.clone();
            let updating = Rc::clone(&updating);
            let modes = modes.clone();
            let allow_off_row = allow_off_row.clone();
            listening_mode_row.connect_selected_notify(move |row| {
                if updating.get() {
                    return;
                }
                let idx = row.selected() as usize;
                if let Some(&mode) = modes.get(idx) {
                    let need_enable_off =
                        mode == AirPodsNoiseControlMode::Off && !allow_off_row.is_active();
                    if need_enable_off {
                        updating.set(true);
                        allow_off_row.set_active(true);
                        updating.set(false);
                    }
                    let aacp = Arc::clone(&aacp);
                    rt.spawn(async move {
                        if need_enable_off
                            && let Err(e) = aacp
                                .send_control_command(
                                    ControlCommandIdentifiers::AllowOffOption,
                                    &[0x01],
                                )
                                .await
                        {
                            error!("Failed to enable AllowOffOption before Off mode: {}", e);
                        }
                        if let Err(e) = aacp
                            .send_control_command(
                                ControlCommandIdentifiers::ListeningMode,
                                &[mode.to_byte()],
                            )
                            .await
                        {
                            error!("Failed to send ListeningMode command: {}", e);
                        }
                    });
                }
            });
        }
        general_group.add(&listening_mode_row);
        page.add(&general_group);

        {
            let aacp = Arc::clone(&aacp_manager);
            let rt = rt_handle.clone();
            let updating = Rc::clone(&updating);
            allow_off_row.connect_active_notify(move |row| {
                if updating.get() {
                    return;
                }
                let val = if row.is_active() { 0x01 } else { 0x02 };
                let aacp = Arc::clone(&aacp);
                rt.spawn(async move {
                    if let Err(e) = aacp
                        .send_control_command(ControlCommandIdentifiers::AllowOffOption, &[val])
                        .await
                    {
                        error!("Failed to send AllowOffOption command: {}", e);
                    }
                });
            });
        }
        audio_group.add(&allow_off_row);
        page.add(&audio_group);

        // Device Information group
        let info_group = adw::PreferencesGroup::builder()
            .title("Device Information")
            .build();
        page.add(&info_group);

        let view = Self {
            widget: page,
            updating,
            modes,
            hero_picture,
            hero_playback,
            loaded_video_model,
            rt_handle,
            title_label,
            headphone_card,
            left_card,
            right_card,
            case_card,
            rename_row,
            listening_mode_row,
            personalized_volume_row,
            conversation_awareness_row,
            allow_off_row,
            info_group,
            info_rows: RefCell::new(Vec::new()),
            toast_overlay,
        };

        view.update_battery(&state.battery);
        view.update_device_info(info);
        view.ensure_hero_video(info);
        view.updating.set(false);
        view
    }

    pub fn update_state(&self, state: &AirPodsState, info: Option<&AirPodsInformation>) {
        self.updating.set(true);

        if self.title_label.label() != state.device_name {
            self.title_label.set_label(&state.device_name);
        }
        if !self.rename_row.has_focus() && self.rename_row.text() != state.device_name {
            self.rename_row.set_text(&state.device_name);
        }

        if let Some(idx) = self
            .modes
            .iter()
            .position(|&m| m == state.noise_control_mode)
        {
            self.listening_mode_row.set_selected(idx as u32);
        }

        self.personalized_volume_row
            .set_active(state.personalized_volume_enabled);
        self.conversation_awareness_row
            .set_active(state.conversation_awareness_enabled);
        self.allow_off_row.set_active(state.allow_off_mode);

        self.update_battery(&state.battery);
        if info.is_some() && self.info_rows.borrow().is_empty() {
            self.update_device_info(info);
        }

        self.updating.set(false);
    }

    pub fn update_battery(&self, battery: &[BatteryInfo]) {
        let hp = battery
            .iter()
            .find(|b| b.component == BatteryComponent::Headphone);
        if let Some(hp_info) = hp
            && hp_info.status != BatteryStatus::Disconnected
        {
            self.headphone_card.update(Some(hp_info));
            self.headphone_card.container.set_visible(true);
            self.left_card.container.set_visible(false);
            self.right_card.container.set_visible(false);
            self.case_card.container.set_visible(false);
        } else {
            self.headphone_card.container.set_visible(false);
            self.left_card.container.set_visible(true);
            self.right_card.container.set_visible(true);
            self.case_card.container.set_visible(true);

            let left = battery
                .iter()
                .find(|b| b.component == BatteryComponent::Left);
            let right = battery
                .iter()
                .find(|b| b.component == BatteryComponent::Right);
            let case = battery
                .iter()
                .find(|b| b.component == BatteryComponent::Case);

            self.left_card.update(left);
            self.right_card.update(right);
            self.case_card.update(case);
        }
    }

    pub fn update_device_info(&self, info: Option<&AirPodsInformation>) {
        for row in self.info_rows.borrow_mut().drain(..) {
            self.info_group.remove(&row);
        }

        let Some(info) = info else {
            self.info_group.set_visible(false);
            return;
        };

        self.ensure_hero_video(Some(info));
        self.info_group.set_visible(true);

        let entries: [(&str, &str, bool); 8] = [
            ("Model Number", &info.model_number, false),
            ("Manufacturer", &info.manufacturer, false),
            ("Serial Number", &info.serial_number, true),
            ("Left Serial Number", &info.left_serial_number, true),
            ("Right Serial Number", &info.right_serial_number, true),
            ("Version 1", &info.version1, false),
            ("Version 2", &info.version2, false),
            ("Version 3", &info.version3, false),
        ];

        let mut rows = self.info_rows.borrow_mut();
        for (label, value, copyable) in entries {
            if value.is_empty() {
                continue;
            }
            let row = adw::ActionRow::builder()
                .title(label)
                .subtitle(value)
                .css_classes(["property"])
                .build();

            if copyable {
                let copy_btn = gtk::Button::builder()
                    .icon_name("edit-copy-symbolic")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .tooltip_text("Copy to clipboard")
                    .build();
                let value_owned = value.to_string();
                let label_owned = label.to_string();
                let toast_overlay = self.toast_overlay.clone();
                copy_btn.connect_clicked(move |_| {
                    if let Some(display) = gtk::gdk::Display::default() {
                        display.clipboard().set_text(&value_owned);
                        toast_overlay
                            .add_toast(adw::Toast::new(&format!("Copied {}", label_owned)));
                    }
                });
                row.add_suffix(&copy_btn);
            }

            self.info_group.add(&row);
            rows.push(row);
        }
    }

    fn attach_hero_video(
        picture: &gtk::Picture,
        playback_slot: &Rc<RefCell<Option<HeroPlayback>>>,
        path: &Path,
    ) {
        if let Some(prev) = playback_slot.borrow_mut().take() {
            prev.stop(false);
        }

        if path.extension().and_then(|e| e.to_str()) == Some("webp") {
            match AnimatedWebpPlayer::open(path) {
                Ok(mut player) => match player.next_frame() {
                    Ok(Some((first_tex, first_delay_us))) => {
                        picture.set_paintable(Some(&first_tex));
                        picture.set_visible(true);
                        if player.animated {
                            let state = RefCell::new((player, None::<i64>, first_delay_us));
                            let active = Rc::new(Cell::new(true));
                            let active_cb = Rc::clone(&active);
                            let tick_id = picture.add_tick_callback(move |pic, clock| {
                                let now = clock.frame_time();
                                let mut guard = state.borrow_mut();
                                let due = match guard.1 {
                                    Some(t) => t,
                                    None => {
                                        guard.1 = Some(now + guard.2);
                                        return glib::ControlFlow::Continue;
                                    }
                                };
                                if now < due {
                                    return glib::ControlFlow::Continue;
                                }
                                match guard.0.next_frame() {
                                    Ok(Some((tex, delay_us))) => {
                                        pic.set_paintable(Some(&tex));
                                        guard.2 = delay_us;
                                        let next = if now - due > 250_000 {
                                            now + delay_us
                                        } else {
                                            due + delay_us
                                        };
                                        guard.1 = Some(next);
                                        glib::ControlFlow::Continue
                                    }
                                    Ok(None) => {
                                        active_cb.set(false);
                                        glib::ControlFlow::Break
                                    }
                                    Err(e) => {
                                        debug!("Stopping hero animation after decode error: {}", e);
                                        active_cb.set(false);
                                        glib::ControlFlow::Break
                                    }
                                }
                            });
                            *playback_slot.borrow_mut() =
                                Some(HeroPlayback::Webp { tick_id, active });
                        }
                        return;
                    }
                    Ok(None) => {
                        debug!("WebP file {:?} contained no frames", path);
                    }
                    Err(e) => {
                        debug!("Failed to decode initial WebP frame from {:?}: {}", path, e);
                    }
                },
                Err(e) => {
                    debug!("Failed to open animated WebP {:?}: {}", path, e);
                }
            }
        }

        // Fallback for raw .mov when ffmpeg isn't installed
        let media = gtk::MediaFile::for_filename(path);
        media.set_loop(false);
        media.set_muted(true);
        picture.set_paintable(Some(&media));
        picture.set_visible(true);
        if picture.is_mapped() {
            media.play();
        }
        *playback_slot.borrow_mut() = Some(HeroPlayback::Media(media));
    }

    fn ensure_hero_video(&self, info: Option<&AirPodsInformation>) {
        let Some(info) = info else {
            return;
        };
        let model = info.model_number.trim();
        if model.is_empty() || video_cache::product_type_for_model(model).is_none() {
            return;
        }
        {
            let mut loaded = self.loaded_video_model.borrow_mut();
            if loaded.as_deref() == Some(model) {
                return;
            }
            *loaded = Some(model.to_string());
        }

        if let Some(cached) = video_cache::cached_video_path_for_model(model) {
            Self::attach_hero_video(&self.hero_picture, &self.hero_playback, &cached);
            return;
        }

        let (tx, rx) = async_channel::bounded::<Result<std::path::PathBuf, String>>(1);
        let model_owned = model.to_string();
        self.rt_handle.spawn(async move {
            let res = video_cache::ensure_airpods_video(&model_owned).await;
            let _ = tx.send(res).await;
        });

        let picture_weak = self.hero_picture.downgrade();
        let playback_slot = Rc::clone(&self.hero_playback);
        let loaded_model_slot = Rc::clone(&self.loaded_video_model);
        let expected_model = model.to_string();
        glib::spawn_future_local(async move {
            if let Ok(res) = rx.recv().await {
                match res {
                    Ok(path) => {
                        if let Some(picture) = picture_weak.upgrade()
                            && loaded_model_slot.borrow().as_deref()
                                == Some(expected_model.as_str())
                        {
                            Self::attach_hero_video(&picture, &playback_slot, &path);
                        }
                    }
                    Err(e) => {
                        debug!(
                            "Could not load AirPods hero video for {}: {}",
                            expected_model, e
                        );
                        let mut loaded = loaded_model_slot.borrow_mut();
                        if loaded.as_deref() == Some(expected_model.as_str()) {
                            *loaded = None;
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animated_webp_player_plays_once_and_holds_final_frame_if_cached() {
        let Some(path) = video_cache::cached_video_path_for_model("A3055") else {
            return;
        };
        if path.extension().and_then(|e| e.to_str()) != Some("webp") {
            return;
        }
        let mut player = AnimatedWebpPlayer::open(&path).expect("open cached webp");
        assert!(player.animated);
        let total = player.decoder.num_frames() as usize;
        assert!(total > 1);

        let mut decoded = 0usize;
        let mut prev_opaque: Option<usize> = None;
        while let Some(ms) = player.decode_next_frame().expect("decode frame") {
            assert!(ms > 0);
            let opaque = player.buf.chunks_exact(4).filter(|p| p[3] > 128).count();
            if let Some(prev) = prev_opaque {
                assert!(
                    opaque.abs_diff(prev) < 2000,
                    "alpha jump at frame {decoded}: {prev} -> {opaque}"
                );
            }
            prev_opaque = Some(opaque);
            decoded += 1;
        }
        assert_eq!(decoded, total);

        let final_frame = player.buf.clone();
        assert_eq!(player.decode_next_frame().expect("past end"), None);
        assert_eq!(player.buf, final_frame);
    }
}
