//! A loopback proxy that a test can shut (T10.8g): a relay that stops answering, as a weak
//! network does, without a sleep. Connections that arrive while it is shut wait, and can be
//! dropped; once open, it copies bytes both ways to the address behind it. Loopback only, std
//! only, never shipped.

use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

#[derive(Default)]
struct State {
    shut: bool,
    /// Moved on by [`GateProxy::drop_waiting`]: a connection waiting from before is closed.
    dropped: u64,
    waiting: usize,
    /// The first bytes of each connection's first request, in arrival order.
    starts: Vec<String>,
}

/// A proxy on `127.0.0.1` in front of one address. Its threads end with the test process.
pub struct GateProxy {
    addr: SocketAddr,
    state: Arc<(Mutex<State>, Condvar)>,
}

/// Copies `from` into `to` until either ends, then ends `to`'s writing side.
fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let _ = std::io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
}

/// One connection: waits while the proxy is shut, then copies both ways (or closes it when the
/// waiting connections are dropped).
fn serve(conn: TcpStream, upstream: SocketAddr, state: &(Mutex<State>, Condvar)) {
    let (lock, cv) = state;
    // The request's method, read without taking it from the stream.
    let mut first = [0u8; 4];
    let read = conn.peek(&mut first).unwrap_or(0);
    let start = String::from_utf8_lossy(&first[..read]).into_owned();
    let mut s = lock.lock().unwrap_or_else(PoisonError::into_inner);
    s.starts.push(start);
    let era = s.dropped;
    s.waiting += 1;
    while s.shut && s.dropped == era {
        s = cv.wait(s).unwrap_or_else(PoisonError::into_inner);
    }
    s.waiting -= 1;
    let dropped = s.dropped != era;
    drop(s);
    if dropped {
        return;
    }
    let Ok(up) = TcpStream::connect(upstream) else {
        return;
    };
    let (Ok(conn_in), Ok(up_out)) = (conn.try_clone(), up.try_clone()) else {
        return;
    };
    std::thread::spawn(move || pipe(conn_in, up_out));
    pipe(up, conn);
}

impl GateProxy {
    /// A proxy in front of `upstream`, open.
    ///
    /// # Panics
    /// When no loopback port can be bound (a test's setup failing).
    #[must_use]
    pub fn new(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().expect("the bound address");
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                let state = Arc::clone(&shared);
                std::thread::spawn(move || serve(conn, upstream, &state));
            }
        });
        Self { addr, state }
    }

    /// Its address as a client is given it: `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shuts the proxy (new connections wait) or opens it (waiting ones go through).
    pub fn shut(&self, shut: bool) {
        self.state().shut = shut;
        self.state.1.notify_all();
    }

    /// How many connections wait now.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.state().waiting
    }

    /// The first bytes (up to 4, the method) of each connection's first request so far.
    #[must_use]
    pub fn starts(&self) -> Vec<String> {
        self.state().starts.clone()
    }

    /// Closes every connection waiting now, unanswered.
    pub fn drop_waiting(&self) {
        self.state().dropped += 1;
        self.state.1.notify_all();
    }
}
