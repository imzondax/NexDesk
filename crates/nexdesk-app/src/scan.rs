// NexDesk, KG Tech
//! The dialog that finds devices in the network, and adds them as connections.
use crate::ui::{App, Device, Form, MainWindow, Popup, View};
use crate::{KINDS, STATE, State, edit, sessions, shown_kind, with_window};
use nexdesk_core::{Kind, mac_text};
use nexdesk_rdp::{Found, addresses, look, own_network};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// What NexDesk can connect to. Not Raw, whose port may be that of a printer.
const KINDS_TO_FIND: [Kind; 3] = [Kind::Rdp, Kind::Ssh, Kind::Telnet];
/// How many addresses are tried at once.
const AT_ONCE: usize = 64;

/// The connection that goes to this device, or nothing.
fn saved_as(state: &State, ip: &str, name: &str) -> String {
    let short = name.split('.').next().unwrap_or_default();
    let found = state.connections.iter().find(|c| {
        // Behind a gateway, the same address may belong to another computer.
        let direct = || state.resolved(c).gateway.is_none_or(|g| g.is_empty());
        let same = |name: &str| !name.is_empty() && c.host.eq_ignore_ascii_case(name);
        (same(ip) || same(name) || same(short)) && c.kind != Kind::Serial && direct()
    });
    found.map(|c| c.name.clone()).unwrap_or_default()
}

/// Opens the dialog, with what the last scan found.
pub fn open(window: &MainWindow) {
    // A session on screen would cover the dialog.
    sessions::show(window, View::Home);
    let app = window.global::<App>();
    if app.get_scan_range().is_empty() {
        app.set_scan_range(own_network().unwrap_or_default().into());
    }
    let devices = app.get_devices();
    STATE.with_borrow(|s| {
        for (i, mut device) in devices.iter().enumerate() {
            device.saved = saved_as(s, &device.ip, &device.name).into();
            devices.set_row_data(i, device);
        }
    });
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

/// Shows the device, if there was one, in the order of the addresses.
fn checked(window: &MainWindow, ip: Ipv4Addr, found: Option<Found>) {
    let app = window.global::<App>();
    app.set_scan_checked(app.get_scan_checked() + 1);
    app.set_scanning(app.get_scan_checked() < app.get_scan_total());
    let devices = app.get_devices();
    let devices = devices.as_any().downcast_ref::<VecModel<Device>>();
    let (Some(found), Some(devices)) = (found, devices) else {
        return;
    };
    let text = ip.to_string();
    let kinds = KINDS_TO_FIND.into_iter();
    let kinds = kinds.filter(|kind| found.open.contains(&kind.default_port()));
    let device = Device {
        saved: STATE
            .with_borrow(|s| saved_as(s, &text, &found.name))
            .into(),
        ip: text.into(),
        name: found.name.into(),
        mac: found.mac.map(mac_text).unwrap_or_default().into(),
        kinds: ModelRc::new(VecModel::from_iter(kinds.map(shown_kind))),
    };
    let after = |d: Device| d.ip.parse::<Ipv4Addr>().is_ok_and(|other| other > ip);
    let place = devices.iter().position(after);
    devices.insert(place.unwrap_or(devices.row_count()), device);
}

pub fn stop(window: &MainWindow) {
    if let Some(stop) = STATE.with_borrow_mut(|s| s.scan.take()) {
        stop.store(true, Relaxed);
    }
    window.global::<App>().set_scanning(false);
}

/// Opens the editor for a new connection to the device.
pub fn add(window: &MainWindow, device: &Device, kind: crate::ui::Kind) {
    let Some((core, _)) = KINDS.iter().find(|k| k.1 == kind) else {
        return;
    };
    edit(window, None);
    let app = window.global::<App>();
    app.set_form(Form {
        kind,
        port: slint::format!("{}", core.default_port()),
        host: device.ip.clone(),
        name: device.name.split('.').next().unwrap_or_default().into(),
        mac: device.mac.clone(),
        ..app.get_form()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexdesk_core::Connection;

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
        assert_eq!(saved_as(&state, "10.0.0.1", ""), "");
        assert_eq!(saved_as(&state, "10.0.0.2", "web.lan"), "to 10.0.0.2");
        assert_eq!(saved_as(&state, "10.0.0.3", "nas.lan"), "to NAS");
        assert_eq!(saved_as(&state, "10.0.0.4", ""), "");
    }
}
