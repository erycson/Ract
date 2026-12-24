//! Runs each test against sessions on threads of the server and against sessions in processes of their own.

use std::cell::Cell;
use std::path::PathBuf;

use ract_server::{Isolation, Options, WorkerCommand};

thread_local! {
    /// Where the sessions of the test on this thread run.
    pub static ISOLATION: Cell<Option<Isolation>> = const { Cell::new(None) };
}

/// The default options, for the isolation of the running test. Called on the test's own thread.
pub fn options() -> Options {
    Options {
        isolation: ISOLATION.get().expect("the thread of a test that `in_both_isolations` runs"),
        worker: WorkerCommand { program: worker(), args: vec!["--worker".into()] },
        profile_root: PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("profiles"),
        ..Options::default()
    }
}

/// The program that runs a session. Cargo builds `ract-server` for its own tests only; the tests of another package have an
/// example that does the same, which `cargo test` builds with them.
fn worker() -> PathBuf {
    if let Some(server) = option_env!("CARGO_BIN_EXE_ract-server") {
        return PathBuf::from(server);
    }
    let test = std::env::current_exe().expect("the path of this test");
    // Cargo puts a test some folders below its profile's, which has the examples.
    let example = format!("examples/session-worker{}", std::env::consts::EXE_SUFFIX);
    let built = test.ancestors().map(|folder| folder.join(&example)).find(|worker| worker.is_file());
    built.expect("the example session-worker, which `cargo test` builds unless it is told which tests to build")
}

/// Makes a test of each function in each isolation: `in_threads::name` and `in_processes::name`.
#[macro_export]
macro_rules! in_both_isolations {
    ($($(#[$attribute:meta])* $test:ident),+ $(,)?) => {
        mod in_threads {
            $($(#[$attribute])* #[test] fn $test() {
                super::common::ISOLATION.set(Some(ract_server::Isolation::Thread));
                super::$test();
            })+
        }
        mod in_processes {
            $($(#[$attribute])* #[test] fn $test() {
                super::common::ISOLATION.set(Some(ract_server::Isolation::Process));
                super::$test();
            })+
        }
    };
}
