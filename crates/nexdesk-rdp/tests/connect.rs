// NexDesk, KG Tech
//! Opens two sessions at once against a fake server that records their first bytes and hangs up.
use nexdesk_rdp::{Bounds, Event, MstscaxEngine, RdpEngine, Target};
use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;
use zeroize::Zeroizing;

const TLS_HANDSHAKE: u8 = 0x16;

#[test]
fn parallel_sessions_start_nla_without_offering_anything_weaker() {
    // Not 127.0.0.1, which the control refuses as a connection to itself.
    let listener = TcpListener::bind("127.0.0.2:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, first_bytes) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut first = [0];
            let _ = stream.read_exact(&mut first);
            let _ = seen.send(first[0]);
        }
    });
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
    let open = || {
        let events = events.clone();
        let target = Target {
            host: "127.0.0.2".into(),
            port,
            username: "nobody".into(),
            password: Zeroizing::new("x".encode_utf16().collect()),
            resolution: None,
            require_nla: true,
            share_drives: true,
            share_clipboard: false,
        };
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
    let _sessions = [open(), open()];

    let mut closed = Vec::new();
    let end = Instant::now() + Duration::from_secs(20);
    while closed.len() < 2 && Instant::now() < end {
        let mut message = MSG::default();
        // SAFETY: standard message pump; the sessions need their parent window to respond.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        closed.extend(received.recv_timeout(Duration::from_millis(10)));
    }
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
