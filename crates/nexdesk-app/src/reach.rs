// NexDesk, KG Tech
//! Finds out which servers answer. Tries the remote desktop port, because many servers ignore ping.
use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

/// Host and port.
pub type Server = (String, u16);

const PATIENCE: Duration = Duration::from_secs(3);

fn answers((host, port): &Server) -> bool {
    (host.as_str(), *port)
        .to_socket_addrs()
        .is_ok_and(|mut all| all.any(|a| TcpStream::connect_timeout(&a, PATIENCE).is_ok()))
}

/// Checks each list of servers it is sent, on threads of its own.
pub fn start(on_result: impl Fn(HashMap<Server, bool>) + Send + 'static) -> Sender<Vec<Server>> {
    let (sender, receiver) = channel::<Vec<Server>>();
    std::thread::spawn(move || {
        while let Ok(first) = receiver.recv() {
            // Only the newest list counts if several came in while checking.
            let servers = receiver.try_iter().last().unwrap_or(first);
            let mut results = HashMap::new();
            for some in servers.chunks(32) {
                std::thread::scope(|scope| {
                    let checks: Vec<_> = some
                        .iter()
                        .map(|server| (server, scope.spawn(|| answers(server))))
                        .collect();
                    for (server, check) in checks {
                        results.insert(server.clone(), check.join().unwrap_or(false));
                    }
                });
            }
            on_result(results);
        }
    });
    sender
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tells_servers_that_answer_from_those_that_do_not() {
        let open = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = |l: &TcpListener| ("127.0.0.1".to_owned(), l.local_addr().unwrap().port());
        let (up, down) = (server(&open), server(&closed));
        drop(closed);
        let (results, received) = channel();
        let checks = start(move |r| results.send(r).unwrap());
        checks.send(vec![up.clone(), down.clone()]).unwrap();
        let found = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(found, HashMap::from([(up, true), (down, false)]));
    }
}
