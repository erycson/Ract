//! Runs each test against sessions on threads of the server and against sessions in processes of their own.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use ract_remote::PointerMode;
use ract_server::{Isolation, Options, WorkerCommand};

thread_local! {
    /// Where the sessions of the test on this thread run.
    pub static ISOLATION: Cell<Option<Isolation>> = const { Cell::new(None) };
}

/// The default options, for the isolation of the running test, but in events mode: the tests that use these read the frames
/// the server sends. A test of the tree mode sets `pointer` itself. Called on the test's own thread.
pub fn options() -> Options {
    Options {
        pointer: PointerMode::Events,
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
    example("session-worker")
}

/// An example of the package under test. Cargo does not build the examples when it is told which tests to build, so one that
/// is missing, or older than a source it was built from, fails the test rather than stand for the code as it is now.
pub fn example(name: &str) -> PathBuf {
    let test = std::env::current_exe().expect("the path of this test");
    // Cargo puts a test some folders below its profile's, which has the examples.
    let file = format!("examples/{name}{}", std::env::consts::EXE_SUFFIX);
    let built = test.ancestors().map(|folder| folder.join(&file)).find(|built| built.is_file());
    let rebuild = "run `cargo test` without choosing tests, or `cargo build --examples`, for this package";
    let built = built.unwrap_or_else(|| panic!("the example {name} is not built: {rebuild}"));
    let changed = |path: &Path| std::fs::metadata(path).and_then(|file| file.modified()).ok();
    let made = changed(&built).expect("the time the example was built");
    // What Cargo itself looks at: the sources listed beside the program, as `program: source source`.
    let listed = std::fs::read_to_string(built.with_extension("d")).expect("the list of the example's sources");
    let (_, sources) = listed.split_once(": ").expect("a list of sources");
    let sources = sources.trim().replace("\\ ", "\0");
    for source in sources.split(' ').map(|source| source.replace('\0', " ")) {
        let newer = changed(Path::new(&source)).is_some_and(|changed| changed > made);
        assert!(!newer, "the example {name} is older than {source}: {rebuild}");
    }
    built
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
