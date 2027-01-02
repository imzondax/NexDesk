// NexDesk, ZNDX Software
//! Opens two sessions at once against a fake server that records their first bytes and hangs up.
// The lint only leaves out functions that are tests themselves.
#![allow(clippy::unwrap_used)]
use nexdesk_rdp::{Bounds, Event, Gateway, MstscaxEngine, RdpEngine, SignIn, Target};
use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;
use zeroize::Zeroizing;

const TLS_HANDSHAKE: u8 = 0x16;

/// A server that hangs up, and the first byte that each connection sent it. Not at 127.0.0.1, which
/// the control refuses as a connection to itself.
fn server(address: &str) -> (u16, Receiver<u8>) {
    let listener = TcpListener::bind((address, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, first_bytes) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut first = [0];
            let _ = stream.read_exact(&mut first);
            let _ = seen.send(first[0]);
        }
    });
    (port, first_bytes)
}

fn target(port: u16) -> Target {
    Target {
        host: "127.0.0.2".into(),
        port,
        username: "nobody".into(),
        password: Zeroizing::new("x".encode_utf16().collect()),
        gateway: None,
        resolution: None,
        require_nla: true,
        share_drives: true,
        share_clipboard: false,
        share_printers: false,
        share_smart_cards: false,
        sound: false,
        admin: false,
        sign_in: SignIn::Password,
    }
}

/// Opens the sessions at once and waits until they have ended.
fn outcomes(targets: Vec<Target>) -> Vec<Event> {
    // SAFETY: a hidden window of a built-in class, owned by this thread.
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("Static"),
            None,
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            800,
            600,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let (events, received) = channel();
    let count = targets.len();
    let open = |target| {
        let events = events.clone();
        let bounds = Bounds {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        MstscaxEngine.open(
            parent.0 as isize,
            bounds,
            target,
            Box::new(move |e| events.send(e).unwrap()),
        )
    };
    let _sessions: Vec<_> = targets.into_iter().map(open).collect();

    let mut closed = Vec::new();
    let end = Instant::now() + Duration::from_secs(20);
    while closed.len() < count && Instant::now() < end {
        let mut message = MSG::default();
        // SAFETY: standard message pump; the sessions need their parent window to respond.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        closed.extend(received.recv_timeout(Duration::from_millis(10)));
    }
    closed
}

#[test]
fn a_gateway_gets_the_connection_instead_of_the_server() {
    let (port, at_server) = server("127.0.0.2");
    let (gateway_port, at_gateway) = server("127.0.0.3");
    let closed = outcomes(vec![Target {
        gateway: Some(Gateway {
            host: "127.0.0.3".into(),
            port: gateway_port,
            username: r"KG\nobody".into(),
            password: Zeroizing::new("y".encode_utf16().collect()),
        }),
        ..target(port)
    }]);
    assert_eq!(
        at_gateway.try_iter().next(),
        Some(TLS_HANDSHAKE),
        "{closed:?}"
    );
    assert!(at_server.try_iter().next().is_none());
    assert!(
        matches!(&closed[..], [Event::Closed(Some(f))] if f.gateway && !f.bad_login),
        "{closed:?}"
    );
}

#[test]
fn parallel_sessions_start_nla_without_offering_anything_weaker() {
    let (port, first_bytes) = server("127.0.0.2");
    let closed = outcomes(vec![target(port), target(port)]);
    let first_bytes: Vec<u8> = first_bytes.try_iter().collect();
    assert!(
        first_bytes.len() >= 2,
        "a session never connected: {closed:?}"
    );
    assert!(
        first_bytes.iter().all(|&b| b == TLS_HANDSHAKE),
        "negotiated: {first_bytes:02x?}"
    );
    assert_eq!(closed.len(), 2);
    assert!(
        closed
            .iter()
            .all(|e| matches!(e, Event::Closed(Some(f)) if !f.text.is_empty())),
        "{closed:?}"
    );
}
