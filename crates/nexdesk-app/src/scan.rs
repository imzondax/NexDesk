// NexDesk, ZNDX Software
//! The dialog that finds devices in the network, and adds them as connections.
use crate::ui::{App, Device, Form, MainWindow, Popup, View};
use crate::worker::Command;
use crate::{
    KINDS, STATE, State, edit, from_form, send, sessions, set_rows, shown_kind, to_form,
    with_window,
};
use nexdesk_core::{Connection, Defaults, Kind, mac_text};
use nexdesk_rdp::{Found, addresses, look, own_network};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cmp::Ordering;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// What NexDesk can connect to. Not Raw, whose port may be that of a printer.
const KINDS_TO_FIND: [Kind; 3] = [Kind::Rdp, Kind::Ssh, Kind::Telnet];
/// How many addresses are tried at once.
const AT_ONCE: usize = 64;

/// The connection that goes to this device.
fn saved_as<'a>(state: &'a State, ip: &str, name: &str) -> Option<&'a Connection> {
    let short = name.split('.').next().unwrap_or_default();
    state.connections.iter().find(|c| {
        // Behind a gateway, the same address may belong to another computer.
        let direct = || state.resolved(c).gateway.is_none_or(|g| g.is_empty());
        let same = |name: &str| !name.is_empty() && c.host.eq_ignore_ascii_case(name);
        (same(ip) || same(name) || same(short)) && c.kind != Kind::Serial && direct()
    })
}

/// Shows which devices are saved, and which are favourites.
pub fn refresh(window: &MainWindow) {
    let devices = window.global::<App>().get_devices();
    STATE.with_borrow(|s| {
        for (i, mut device) in devices.iter().enumerate() {
            let saved = saved_as(s, &device.ip, &device.name);
            device.saved = saved.map_or("", |c| &c.name).into();
            device.favourite = saved.is_some_and(|c| c.favourite);
            devices.set_row_data(i, device);
        }
    });
}

/// Opens the dialog, with what the last scan found.
pub fn open(window: &MainWindow) {
    // A session on screen would cover the dialog.
    sessions::show(window, View::Home);
    let app = window.global::<App>();
    if app.get_scan_range().is_empty() {
        app.set_scan_range(own_network().unwrap_or_default().into());
    }
    refresh(window);
    app.set_scan_invalid(false);
    app.set_popup(Popup::Scan);
}

pub fn start(window: &MainWindow) {
    stop(window);
    let app = window.global::<App>();
    let all = addresses(&app.get_scan_range());
    app.set_scan_invalid(all.is_none());
    let Some(all) = all else { return };
    app.set_devices(ModelRc::new(VecModel::default()));
    app.set_scan_checked(0);
    app.set_scan_total(all.len() as i32);
    app.set_scanning(true);
    let stop = Arc::new(AtomicBool::new(false));
    STATE.with_borrow_mut(|s| s.scan = Some(stop.clone()));
    std::thread::spawn(move || {
        let ports = KINDS_TO_FIND.map(Kind::default_port);
        let next = AtomicUsize::new(0);
        let work = || {
            while !stop.load(Relaxed)
                && let Some(ip) = all.get(next.fetch_add(1, Relaxed)).copied()
            {
                let found = look(ip, &ports);
                let stop = stop.clone();
                // Fails only while the app is closing.
                let _ = slint::invoke_from_event_loop(move || {
                    if !stop.load(Relaxed) {
                        with_window(|w| checked(w, ip, found));
                    }
                });
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..AT_ONCE.min(all.len()) {
                scope.spawn(work);
            }
        });
    });
}

/// The order of two devices in the list. Those without a name are last in the order of names.
fn compare(a: &Device, b: &Device, by_name: bool, reversed: bool) -> Ordering {
    let ip = |d: &Device| d.ip.parse::<Ipv4Addr>().ok();
    let turn = |order: Ordering| if reversed { order.reverse() } else { order };
    let by_ip = ip(a).cmp(&ip(b));
    if !by_name {
        return turn(by_ip);
    }
    let names = a.name.to_lowercase().cmp(&b.name.to_lowercase());
    (a.name.is_empty().cmp(&b.name.is_empty()))
        .then(turn(names))
        .then(by_ip)
}

/// Sorts by name or by address, and the other way around the second time.
pub fn sort(window: &MainWindow, by_name: bool) {
    let app = window.global::<App>();
    let reversed = app.get_scan_by_name() == by_name && !app.get_scan_reversed();
    app.set_scan_by_name(by_name);
    app.set_scan_reversed(reversed);
    let devices = app.get_devices();
    if let Some(model) = devices.as_any().downcast_ref::<VecModel<Device>>() {
        let mut rows: Vec<Device> = devices.iter().collect();
        rows.sort_by(|a, b| compare(a, b, by_name, reversed));
        set_rows(model, rows);
    }
}

/// Shows the device, if there was one, in its place in the list.
fn checked(window: &MainWindow, ip: Ipv4Addr, found: Option<Found>) {
    let app = window.global::<App>();
    app.set_scan_checked(app.get_scan_checked() + 1);
    app.set_scanning(app.get_scan_checked() < app.get_scan_total());
    let devices = app.get_devices();
    let devices = devices.as_any().downcast_ref::<VecModel<Device>>();
    let (Some(found), Some(devices)) = (found, devices) else {
        return;
    };
    let kinds = KINDS_TO_FIND.into_iter();
    let kinds = kinds.filter(|kind| found.open.contains(&kind.default_port()));
    let device = Device {
        ip: ip.to_string().into(),
        name: found.name.into(),
        mac: found.mac.map(mac_text).unwrap_or_default().into(),
        vendor: found.vendor.into(),
        kinds: ModelRc::new(VecModel::from_iter(kinds.map(shown_kind))),
        ..Default::default()
    };
    let (by_name, reversed) = (app.get_scan_by_name(), app.get_scan_reversed());
    let after = |d: Device| compare(&d, &device, by_name, reversed).is_gt();
    let place = devices.iter().position(after);
    devices.insert(place.unwrap_or(devices.row_count()), device);
    refresh(window);
}

pub fn stop(window: &MainWindow) {
    if let Some(stop) = STATE.with_borrow_mut(|s| s.scan.take()) {
        stop.store(true, Relaxed);
    }
    window.global::<App>().set_scanning(false);
}

/// A new connection to the device, as the editor shows it.
fn form(window: &MainWindow, device: &Device, kind: crate::ui::Kind) -> Form {
    let core = KINDS.iter().find(|k| k.1 == kind);
    let core = core.map_or(Kind::Rdp, |k| k.0);
    let new = Connection {
        kind: core,
        port: core.default_port(),
        host: device.ip.to_string(),
        name: device.name.split('.').next().unwrap_or_default().into(),
        mac: device.mac.to_string(),
        require_nla: window.global::<App>().get_require_nla(),
        ..Default::default()
    };
    to_form(&new, &[])
}

/// Opens the editor for a new connection to the device.
pub fn add(window: &MainWindow, device: &Device, kind: crate::ui::Kind) {
    edit(window, None);
    window.global::<App>().set_form(form(window, device, kind));
}

/// Makes the device a favourite or not. One that is not saved yet is saved with its first service.
pub fn star(window: &MainWindow, index: i32) {
    let app = window.global::<App>();
    let devices = app.get_devices();
    let Some(mut device) = devices.row_data(index as usize) else {
        return;
    };
    let saved = STATE.with_borrow(|s| saved_as(s, &device.ip, &device.name).and_then(|c| c.id));
    if let Some(id) = saved {
        return app.invoke_star(id as i32);
    }
    // A second click may come while the first one is being saved.
    let Some(kind) = device.kinds.row_data(0).filter(|_| !device.favourite) else {
        return;
    };
    let form = Form {
        favourite: true,
        ..form(window, &device, kind)
    };
    if let Ok(connection) = from_form(&form, None, &[], &Defaults::default()) {
        send(Command::Save(connection.into(), None));
        device.favourite = true;
        devices.set_row_data(index as usize, device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_by_address_and_by_name() {
        let device = |ip: &str, name: &str| Device {
            ip: ip.into(),
            name: name.into(),
            ..Default::default()
        };
        let sorted = |by_name, reversed| {
            let mut all = [
                device("10.0.0.10", ""),
                device("10.0.0.9", "web"),
                device("10.0.0.20", "NAS"),
                device("10.0.0.3", ""),
            ];
            all.sort_by(|a, b| compare(a, b, by_name, reversed));
            all.map(|d| d.ip.rsplit('.').next().unwrap().parse::<u8>().unwrap())
        };
        assert_eq!(sorted(false, false), [3, 9, 10, 20]);
        assert_eq!(sorted(false, true), [20, 10, 9, 3]);
        assert_eq!(sorted(true, false), [20, 9, 3, 10]);
        assert_eq!(sorted(true, true), [9, 20, 3, 10]);
    }

    #[test]
    fn knows_the_devices_that_are_saved() {
        let connection = |host: &str, gateway: Option<&str>| Connection {
            name: format!("to {host}"),
            host: host.into(),
            gateway: gateway.map(Into::into),
            ..Default::default()
        };
        let state = State {
            connections: vec![
                connection("10.0.0.1", Some("gw")),
                connection("10.0.0.2", None),
                connection("NAS", None),
            ],
            ..Default::default()
        };
        let saved = |ip, name| saved_as(&state, ip, name).map(|c| c.name.as_str());
        assert_eq!(saved("10.0.0.1", ""), None);
        assert_eq!(saved("10.0.0.2", "web.lan"), Some("to 10.0.0.2"));
        assert_eq!(saved("10.0.0.3", "nas.lan"), Some("to NAS"));
        assert_eq!(saved("10.0.0.4", ""), None);
    }
}
