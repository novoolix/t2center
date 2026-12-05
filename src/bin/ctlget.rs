//! Dev-only client probe: sends one ctl request (cmd + args from argv)
//! over the socket the T2CENTER_TEST_SOCKET hook names and prints the
//! raw reply. Debugging the daemon route from a shell without the GUI.
fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first() else {
        eprintln!("usage: ctlget <cmd> [args...]");
        std::process::exit(2);
    };
    let req = t2center::ctl::CtlReq { cmd: cmd.clone(), args: argv[1..].to_vec() };
    match t2center::ctl::request(&req, std::time::Duration::from_secs(20)) {
        Ok(r) => {
            println!("ok={} stdout={:?} stderr={:?}", r.ok, r.stdout, r.stderr);
            if !r.ok {
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("transport error: {e:?}");
            std::process::exit(1);
        }
    }
}
