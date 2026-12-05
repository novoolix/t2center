//! Dev-only accept loop: binds a test socket and answers connections
//! through the real daemon code path (ctld::handle_conn), the same way
//! tests/ctl_e2e.rs does. Lets a dev GUI pointed at T2CENTER_TEST_SOCKET
//! exercise the daemon verbs without touching /run or the installed
//! daemon. Run under sudo so the helper reads (root-only STATE file)
//! answer correctly; the peer gates still judge the GUI's real uid.
use std::os::unix::net::UnixListener;

fn main() {
    let sock = std::env::args().nth(1).expect("usage: ctlsrvprobe <socket-path>");
    let _ = std::fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ctlsrvprobe: bind {sock}: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("ctlsrvprobe: listening on {sock}");
    for stream in listener.incoming().flatten() {
        t2center::ctld::handle_conn(stream);
    }
}
