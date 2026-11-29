// Cargo does NOT track include_str!() dependencies: editing assets/styles.css
// never triggered a recompile, so rebuilt binaries kept EMBEDDING THE OLD CSS
// (root cause of "deaktiviert is never grey" despite patched styles.css).
// This makes any change to embedded assets force a rebuild of this crate.
fn main() {
    println!("cargo:rerun-if-changed=assets/styles.css");
    for f in std::fs::read_dir("locales").into_iter().flatten().flatten() {
        println!("cargo:rerun-if-changed={}", f.path().display());
    }
}
