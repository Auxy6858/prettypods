import Cairo from 'cairo';
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const SERVICE_NAME = 'dev.auxy.prettypods.Service';
const OBJECT_PATH = '/dev/auxy/prettypods/Service';
const EXTENSION_BUS_NAME = 'dev.auxy.prettypods.GnomeExtension';

const POPUP_TIMEOUT_MS = 3500;

const PRETTYPODS_IFACE = `
<node>
  <interface name="dev.auxy.prettypods.Service">
    <method name="GetState">
      <arg type="s" direction="out" name="state_json"/>
    </method>
    <method name="SetListeningMode">
      <arg type="y" direction="in" name="mode"/>
    </method>
    <method name="SetConversationAwareness">
      <arg type="b" direction="in" name="enabled"/>
    </method>
    <method name="OpenWindow"/>
    <method name="Quit"/>
    <signal name="StateChanged">
      <arg type="s" name="state_json"/>
    </signal>
    <signal name="EarInserted">
      <arg type="s" name="payload_json"/>
    </signal>
  </interface>
</node>
`;

const PrettypodsProxy = Gio.DBusProxy.makeProxyWrapper(PRETTYPODS_IFACE);

function boxOrientation(orientation) {
    if (GObject.Object.find_property.call(St.BoxLayout, 'orientation'))
        return {orientation};
    return {vertical: orientation === Clutter.Orientation.VERTICAL};
}

function loadSvgIcon(extPath, filename) {
    const filePath = GLib.build_filenamev([extPath, 'icons', filename]);
    return new Gio.FileIcon({file: Gio.File.new_for_path(filePath)});
}

/**
 * Floating macOS-style pill banner displayed below the Prettypods top-bar icon
 * when an AirPod is inserted into the ear.
 */
const ConnectedBannerPopup = GObject.registerClass(
class ConnectedBannerPopup extends St.BoxLayout {
    _init(extPath) {
        super._init({
            style_class: 'prettypods-popup',
            reactive: true,
            can_focus: false,
            visible: false,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._extPath = extPath;
        this._batteryLevel = null;
        this._hideTimeoutId = null;

        this._iconBin = new St.Bin({
            y_align: Clutter.ActorAlign.CENTER,
        });

        const textCol = new St.BoxLayout({
            ...boxOrientation(Clutter.Orientation.VERTICAL),
            style_class: 'prettypods-popup-text',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._titleLabel = new St.Label({
            text: 'AirPods',
            style_class: 'prettypods-popup-title',
            x_align: Clutter.ActorAlign.CENTER,
        });

        this._subtitleLabel = new St.Label({
            text: 'Connected',
            style_class: 'prettypods-popup-subtitle',
            x_align: Clutter.ActorAlign.CENTER,
        });

        textCol.add_child(this._titleLabel);
        textCol.add_child(this._subtitleLabel);

        this._ringBin = new St.Widget({
            layout_manager: new Clutter.BinLayout(),
            style_class: 'prettypods-popup-ring',
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._ringArea = new St.DrawingArea({
            x_expand: true,
            y_expand: true,
        });
        this._ringArea.connect('repaint', area => this._drawBatteryRing(area));

        this._ringLabel = new St.Label({
            text: '',
            style_class: 'prettypods-popup-ring-label',
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._ringBin.add_child(this._ringArea);
        this._ringBin.add_child(this._ringLabel);

        this.add_child(this._iconBin);
        this.add_child(textCol);
        this.add_child(this._ringBin);

        this.connect('button-press-event', () => {
            this.hideAnimated();
            return Clutter.EVENT_STOP;
        });
    }

    _updateIcon(leftPath, rightPath) {
        if (leftPath && rightPath
            && GLib.file_test(leftPath, GLib.FileTest.EXISTS)
            && GLib.file_test(rightPath, GLib.FileTest.EXISTS)) {
            const pairBox = new St.BoxLayout({
                style_class: 'prettypods-popup-buds',
                y_align: Clutter.ActorAlign.CENTER,
            });
            const leftUri = Gio.File.new_for_path(leftPath).get_uri();
            const rightUri = Gio.File.new_for_path(rightPath).get_uri();

            pairBox.add_child(new St.Widget({
                style_class: 'prettypods-popup-bud',
                style: `background-image: url("${leftUri}");`,
                y_align: Clutter.ActorAlign.CENTER,
            }));
            pairBox.add_child(new St.Widget({
                style_class: 'prettypods-popup-bud',
                style: `background-image: url("${rightUri}");`,
                y_align: Clutter.ActorAlign.CENTER,
            }));
            this._iconBin.set_child(pairBox);
        } else {
            this._iconBin.set_child(new St.Icon({
                gicon: loadSvgIcon(this._extPath, 'AirPods.svg'),
                icon_size: 32,
                y_align: Clutter.ActorAlign.CENTER,
            }));
        }
    }

    _drawBatteryRing(area) {
        const cr = area.get_context();
        const [w, h] = area.get_surface_size();
        const cx = w / 2;
        const cy = h / 2;
        const lineWidth = Math.min(w, h) * 0.11;
        const radius = Math.min(w, h) / 2 - lineWidth / 2 - 1;

        // Track ring
        cr.setLineWidth(lineWidth);
        cr.setSourceRGBA(1, 1, 1, 0.25);
        cr.arc(cx, cy, radius, 0, 2 * Math.PI);
        cr.stroke();

        // Active battery arc starting at 12 o'clock
        const level = this._batteryLevel;
        if (typeof level === 'number' && level > 0) {
            const frac = Math.max(0, Math.min(1, level / 100));
            const start = -Math.PI / 2;
            const end = start + frac * 2 * Math.PI;
            if (level <= 15)
                cr.setSourceRGBA(1.0, 0.27, 0.23, 1.0);
            else if (level <= 20)
                cr.setSourceRGBA(1.0, 0.62, 0.04, 1.0);
            else
                cr.setSourceRGBA(0.19, 0.82, 0.35, 1.0);

            cr.setLineCap(Cairo.LineCap.ROUND);
            cr.arc(cx, cy, radius, start, end);
            cr.stroke();
        }

        cr.$dispose();
    }

    _clearTimeout() {
        if (this._hideTimeoutId !== null) {
            GLib.Source.remove(this._hideTimeoutId);
            this._hideTimeoutId = null;
        }
    }

    showForIndicator(indicator, payload) {
        this._clearTimeout();
        this.remove_all_transitions();

        this._titleLabel.text = payload.device_name || 'AirPods';
        this._subtitleLabel.text = 'Connected';
        this._updateIcon(payload.left_icon_path, payload.right_icon_path);

        if (typeof payload.battery_level === 'number') {
            this._batteryLevel = Math.max(0, Math.min(100, Math.round(payload.battery_level)));
            this._ringLabel.text = `${this._batteryLevel}`;
            this._ringBin.visible = true;
            this._ringArea.queue_repaint();
        } else {
            this._batteryLevel = null;
            this._ringBin.visible = false;
        }

        const wasVisible = this.visible && this.opacity > 0;
        this.visible = true;

        const [, , natW] = this.get_preferred_size();
        const monitor = Main.layoutManager.findMonitorForActor(indicator)
            ?? Main.layoutManager.primaryMonitor;
        const margin = 12;

        let x = margin;
        let y = Main.panel.height + 8;

        if (indicator && indicator.visible) {
            const [ix, iy] = indicator.get_transformed_position();
            const [iw, ih] = indicator.get_transformed_size();
            if (iw > 0) {
                x = Math.round(ix + iw / 2 - natW / 2);
                y = Math.round(iy + ih + 8);
            } else if (monitor) {
                x = Math.round(monitor.x + monitor.width - natW - margin);
                y = Math.round(monitor.y + Main.panel.height + 8);
            }
        } else if (monitor) {
            x = Math.round(monitor.x + monitor.width - natW - margin);
            y = Math.round(monitor.y + Main.panel.height + 8);
        }

        if (monitor) {
            x = Math.max(
                monitor.x + margin,
                Math.min(x, monitor.x + monitor.width - natW - margin),
            );
        }

        this.set_position(x, y);

        if (!wasVisible) {
            this.opacity = 0;
            this.translation_y = -10;
            this.ease({
                opacity: 255,
                translation_y: 0,
                duration: 220,
                mode: Clutter.AnimationMode.EASE_OUT_QUAD,
            });
        } else {
            this.opacity = 255;
            this.translation_y = 0;
        }

        this._hideTimeoutId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, POPUP_TIMEOUT_MS, () => {
            this._hideTimeoutId = null;
            this.hideAnimated();
            return GLib.SOURCE_REMOVE;
        });
    }

    hideAnimated() {
        this._clearTimeout();
        if (!this.visible)
            return;

        this.remove_all_transitions();
        this.ease({
            opacity: 0,
            translation_y: -8,
            duration: 200,
            mode: Clutter.AnimationMode.EASE_IN_QUAD,
            onComplete: () => {
                this.visible = false;
                this.translation_y = 0;
            },
        });
    }

    destroy() {
        this._clearTimeout();
        this.remove_all_transitions();
        super.destroy();
    }
});

/**
 * Menu row with a left tick, label, and large right SVG icon that stays open when clicked.
 */
const ModeMenuItem = GObject.registerClass(
class ModeMenuItem extends PopupMenu.PopupBaseMenuItem {
    _init(labelText, gicon, onSelect) {
        super._init({style_class: 'prettypods-mode-item'});
        this._onSelect = onSelect;

        this._checkIcon = new St.Icon({
            icon_name: 'object-select-symbolic',
            icon_size: 16,
            style_class: 'prettypods-mode-check',
            y_align: Clutter.ActorAlign.CENTER,
            opacity: 0,
        });

        this._label = new St.Label({
            text: labelText,
            style_class: 'prettypods-mode-label',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._modeIcon = new St.Icon({
            gicon,
            icon_size: 22,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this.add_child(this._checkIcon);
        this.add_child(this._label);
        this.add_child(this._modeIcon);
    }

    setChecked(checked) {
        this._checkIcon.opacity = checked ? 255 : 0;
    }

    // Override activate without calling super.activate() so clicking does NOT close the popover.
    activate(_event) {
        if (this._onSelect)
            this._onSelect();
    }
});

/**
 * Standard menu row with a label on the left and a custom SVG icon on the right.
 */
const ActionMenuItem = GObject.registerClass(
class ActionMenuItem extends PopupMenu.PopupBaseMenuItem {
    _init(labelText, gicon, onActivate) {
        super._init({style_class: 'prettypods-action-item'});

        const label = new St.Label({
            text: labelText,
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });

        const icon = new St.Icon({
            gicon,
            icon_size: 16,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this.add_child(label);
        this.add_child(icon);
        this.connect('activate', () => onActivate());
    }
});

const PrettypodsIndicator = GObject.registerClass(
class PrettypodsIndicator extends PanelMenu.Button {
    _init(extPath) {
        super._init(0.5, 'Prettypods', false);
        this._extPath = extPath;
        this._proxy = null;
        this._updating = false;

        // Top-bar icon
        this._panelIcon = new St.Icon({
            gicon: loadSvgIcon(extPath, 'AirPods.svg'),
            style_class: 'system-status-icon',
        });
        this.add_child(this._panelIcon);

        this.menu.box.add_style_class_name('prettypods-popover');

        this._buildMenu();
        // Stay hidden until the Prettypods D-Bus service appears
        this.visible = false;
    }

    _makeBatteryChip(svgFilename, iconSize = 15) {
        const box = new St.BoxLayout({
            style_class: 'prettypods-battery-chip',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });
        const icon = new St.Icon({
            gicon: loadSvgIcon(this._extPath, svgFilename),
            icon_size: iconSize,
            style_class: 'prettypods-battery-icon',
            y_align: Clutter.ActorAlign.CENTER,
        });
        const label = new St.Label({
            text: '',
            style_class: 'prettypods-battery-label',
            y_align: Clutter.ActorAlign.CENTER,
        });
        box.add_child(icon);
        box.add_child(label);
        return {box, label};
    }

    _updateChip(chip, entry) {
        if (entry && typeof entry.level === 'number') {
            chip.label.text = `${entry.level}%`;
            chip.box.visible = true;
            return true;
        }
        chip.box.visible = false;
        return false;
    }

    _buildMenu() {
        // Header row: [44x44 Blue Circle Badge]  Device Name
        //                                        [L] 100%  [R] 79%  [Case] 35%
        this._headerItem = new PopupMenu.PopupBaseMenuItem({
            reactive: false,
            can_focus: false,
            style_class: 'prettypods-header-item',
        });

        const headerBox = new St.BoxLayout({
            style_class: 'prettypods-header-box',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });

        const badge = new St.Bin({
            style_class: 'prettypods-badge',
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
            child: new St.Icon({
                gicon: loadSvgIcon(this._extPath, 'AirPods.svg'),
                icon_size: 26,
            }),
        });

        const titleCol = new St.BoxLayout({
            ...boxOrientation(Clutter.Orientation.VERTICAL),
            style_class: 'prettypods-title-col',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._nameLabel = new St.Label({
            text: 'No AirPods Connected',
            style_class: 'prettypods-device-name',
            x_align: Clutter.ActorAlign.START,
        });

        const batteryRow = new St.BoxLayout({
            style_class: 'prettypods-battery-row',
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._statusLabel = new St.Label({
            text: 'Not connected',
            style_class: 'prettypods-status-label',
            y_align: Clutter.ActorAlign.CENTER,
        });

        this._hpChip = this._makeBatteryChip('AirPods.svg', 15);
        this._leftChip = this._makeBatteryChip('AirPod L.svg', 16);
        this._rightChip = this._makeBatteryChip('AirPod R.svg', 16);
        this._caseChip = this._makeBatteryChip('Case.svg', 15);

        batteryRow.add_child(this._statusLabel);
        batteryRow.add_child(this._hpChip.box);
        batteryRow.add_child(this._leftChip.box);
        batteryRow.add_child(this._rightChip.box);
        batteryRow.add_child(this._caseChip.box);

        titleCol.add_child(this._nameLabel);
        titleCol.add_child(batteryRow);

        headerBox.add_child(badge);
        headerBox.add_child(titleCol);
        this._headerItem.add_child(headerBox);
        this.menu.addMenuItem(this._headerItem);

        // Connected-only controls section
        this._controlsSection = new PopupMenu.PopupMenuSection();
        this._controlsSection.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        const modeSpecs = [
            {mode: 1, label: 'Off', svg: 'Regular.svg'},
            {mode: 2, label: 'Noise Cancellation', svg: 'Noise Cancelling.svg'},
            {mode: 3, label: 'Transparency', svg: 'Transparency.svg'},
            {mode: 4, label: 'Adaptive', svg: 'Adaptive.svg'},
        ];

        this._modeItems = new Map();
        for (const spec of modeSpecs) {
            const item = new ModeMenuItem(
                spec.label,
                loadSvgIcon(this._extPath, spec.svg),
                () => this._selectMode(spec.mode),
            );
            this._modeItems.set(spec.mode, item);
            this._controlsSection.addMenuItem(item);
        }

        this._controlsSection.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        this._convItem = new PopupMenu.PopupSwitchMenuItem('Conversation Awareness', false);
        this._convItem.connect('toggled', (_item, state) => {
            if (this._updating || !this._proxy)
                return;
            this._proxy.SetConversationAwarenessRemote(state, (_res, err) => {
                if (err)
                    logError(err, 'Prettypods: SetConversationAwareness failed');
            });
        });
        this._controlsSection.addMenuItem(this._convItem);

        this._controlsSection.actor.visible = false;
        this.menu.addMenuItem(this._controlsSection);

        // Footer actions
        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        this.menu.addMenuItem(new ActionMenuItem(
            'Open Prettypods',
            loadSvgIcon(this._extPath, 'Go.svg'),
            () => {
                if (this._proxy) {
                    this._proxy.OpenWindowRemote((_res, err) => {
                        if (err)
                            logError(err, 'Prettypods: OpenWindow failed');
                    });
                }
            },
        ));
        this.menu.addMenuItem(new ActionMenuItem(
            'Quit Prettypods',
            loadSvgIcon(this._extPath, 'Cross.svg'),
            () => {
                if (this._proxy) {
                    this._proxy.QuitRemote((_res, err) => {
                        if (err)
                            logError(err, 'Prettypods: Quit failed');
                    });
                }
            },
        ));
    }

    _selectMode(mode) {
        // Optimistic tick update so feedback is instantaneous
        for (const [m, item] of this._modeItems.entries())
            item.setChecked(m === mode);

        if (this._proxy) {
            this._proxy.SetListeningModeRemote(mode, (_res, err) => {
                if (err)
                    logError(err, 'Prettypods: SetListeningMode failed');
            });
        }
    }

    setProxy(proxy) {
        this._proxy = proxy;
    }

    applyStateJson(jsonStr) {
        let state;
        try {
            state = JSON.parse(jsonStr);
        } catch (e) {
            logError(e, 'Prettypods: invalid state JSON');
            return;
        }

        this._updating = true;
        try {
            if (state.connected) {
                this._nameLabel.text = state.device_name || 'AirPods';
                const bat = state.battery || {};

                let anyShown = false;
                if (this._updateChip(this._hpChip, bat.headphone)) {
                    this._updateChip(this._leftChip, null);
                    this._updateChip(this._rightChip, null);
                    this._updateChip(this._caseChip, null);
                    anyShown = true;
                } else {
                    const l = this._updateChip(this._leftChip, bat.left);
                    const r = this._updateChip(this._rightChip, bat.right);
                    const c = this._updateChip(this._caseChip, bat.case);
                    anyShown = l || r || c;
                }

                this._statusLabel.text = 'Connected';
                this._statusLabel.visible = !anyShown;

                for (const [mode, item] of this._modeItems.entries())
                    item.setChecked(state.listening_mode === mode);

                this._convItem.setToggleState(Boolean(state.conversation_awareness));
                this._convItem.setSensitive(Boolean(state.conversation_awareness_supported));
                this._controlsSection.actor.visible = true;
            } else {
                this._nameLabel.text = 'No AirPods Connected';
                this._statusLabel.text = 'Not connected';
                this._statusLabel.visible = true;
                this._updateChip(this._hpChip, null);
                this._updateChip(this._leftChip, null);
                this._updateChip(this._rightChip, null);
                this._updateChip(this._caseChip, null);
                this._controlsSection.actor.visible = false;
            }
        } finally {
            this._updating = false;
        }
    }
});

export default class PrettypodsExtension extends Extension {
    enable() {
        this._indicator = new PrettypodsIndicator(this.path);
        Main.panel.addToStatusArea(this.uuid, this._indicator);

        this._popup = new ConnectedBannerPopup(this.path);
        Main.uiGroup.add_child(this._popup);

        this._menuOpenSignalId = this._indicator.menu.connect(
            'open-state-changed',
            (_menu, isOpen) => {
                if (isOpen && this._popup)
                    this._popup.hideAnimated();
            },
        );

        this._proxy = null;
        this._signalId = null;
        this._earSignalId = null;

        // Advertise presence on the session bus so Prettypods skips the legacy ksni tray
        this._ownNameId = Gio.bus_own_name(
            Gio.BusType.SESSION,
            EXTENSION_BUS_NAME,
            Gio.BusNameOwnerFlags.NONE,
            null,
            null,
            null,
        );

        this._watchId = Gio.bus_watch_name(
            Gio.BusType.SESSION,
            SERVICE_NAME,
            Gio.BusNameWatcherFlags.NONE,
            () => this._onServiceAppeared(),
            () => this._onServiceVanished(),
        );
    }

    _onServiceAppeared() {
        this._disconnectProxy();

        new PrettypodsProxy(
            Gio.DBus.session,
            SERVICE_NAME,
            OBJECT_PATH,
            (proxy, err) => {
                if (err || !this._indicator) {
                    if (err)
                        logError(err, 'Prettypods: failed to connect D-Bus proxy');
                    return;
                }

                this._proxy = proxy;
                this._indicator.setProxy(proxy);
                this._indicator.visible = true;

                this._signalId = proxy.connectSignal('StateChanged', (_p, _sender, [json]) => {
                    if (this._indicator)
                        this._indicator.applyStateJson(json);
                });

                this._earSignalId = proxy.connectSignal('EarInserted', (_p, _sender, [json]) => {
                    if (!this._indicator || !this._popup)
                        return;
                    try {
                        const payload = JSON.parse(json);
                        if (!this._indicator.menu.isOpen)
                            this._popup.showForIndicator(this._indicator, payload);
                    } catch (e) {
                        logError(e, 'Prettypods: invalid EarInserted payload JSON');
                    }
                });

                proxy.GetStateRemote(([json], getErr) => {
                    if (getErr) {
                        logError(getErr, 'Prettypods: GetState failed');
                        return;
                    }
                    if (this._indicator)
                        this._indicator.applyStateJson(json);
                });
            },
        );
    }

    _onServiceVanished() {
        this._disconnectProxy();
        if (this._popup)
            this._popup.hideAnimated();
        if (this._indicator) {
            this._indicator.menu.close();
            this._indicator.visible = false;
        }
    }

    _disconnectProxy() {
        if (this._proxy && this._signalId !== null) {
            this._proxy.disconnectSignal(this._signalId);
            this._signalId = null;
        }
        if (this._proxy && this._earSignalId !== null) {
            this._proxy.disconnectSignal(this._earSignalId);
            this._earSignalId = null;
        }
        this._proxy = null;
        if (this._indicator)
            this._indicator.setProxy(null);
    }

    disable() {
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = null;
        }
        if (this._ownNameId) {
            Gio.bus_unown_name(this._ownNameId);
            this._ownNameId = null;
        }
        this._disconnectProxy();
        if (this._indicator && this._menuOpenSignalId) {
            this._indicator.menu.disconnect(this._menuOpenSignalId);
            this._menuOpenSignalId = null;
        }
        if (this._popup) {
            this._popup.destroy();
            this._popup = null;
        }
        if (this._indicator) {
            this._indicator.destroy();
            this._indicator = null;
        }
    }
}
