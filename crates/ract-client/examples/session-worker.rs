//! The process of a session, for the tests of this package: Cargo builds the program of another package for that package's own
//! tests only.

fn main() {
    if let Err(message) = ract_server::run_worker() {
        eprintln!("session-worker: {message}");
        std::process::exit(1);
    }
}
