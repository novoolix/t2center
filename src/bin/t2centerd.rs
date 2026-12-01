fn main() {
    if let Err(e) = t2center::ctld::run() {
        eprintln!("t2centerd: fatal: {e}");
        std::process::exit(1);
    }
}
