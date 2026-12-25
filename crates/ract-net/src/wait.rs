//! Sleeping until there is something to do: the socket has bytes to read or room to write, another thread woke this one,
//! or a time came. It is what a session's thread waits on in place of looking at the socket on a clock.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crate::Link;

/// What one thread waits on. The threads that give it work hold its `Waker`.
pub struct Waiter {
    system: system::Waiter,
}

/// Ends the wait of the thread it belongs to, or its next one when it is not waiting: a wake is never lost, and several
/// before one wait count as one.
#[derive(Clone)]
pub struct Waker(Arc<system::Wake>);

impl Waker {
    pub fn wake(&self) {
        self.0.wake();
    }
}

impl Waiter {
    pub fn new() -> io::Result<Self> {
        Ok(Self { system: system::Waiter::new()? })
    }

    pub fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.system.wake))
    }

    /// Waits for a wake, for `timeout`, or for `link`: until it has something to read, when `read` is set, or room for
    /// what is still to be written. It may return early with nothing to do. Call it only after `Link::recv` gave nothing
    /// (when `read` is set) and after `Link::service`: a link that has not been read to its end returns at once.
    pub fn wait(&self, link: Option<(&Link, bool)>, timeout: Duration) {
        if timeout.is_zero() || link.is_some_and(|(link, read)| read && !link.drained) {
            return;
        }
        let socket = link.map(|(link, read)| (link.ws.get_ref().socket(), read, link.blocked)).filter(|(_, read, write)| *read || *write);
        self.system.wait(socket, timeout);
    }
}

#[cfg(windows)]
mod system {
    use std::io;
    use std::net::TcpStream;
    use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle};
    use std::sync::Arc;
    use std::time::Duration;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Networking::WinSock::{WSAEventSelect, FD_CLOSE, FD_READ, FD_WRITE, SOCKET, WSAEVENT};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateWaitableTimerExW, ResetEvent, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
    };

    pub struct Wake(OwnedHandle);

    pub struct Waiter {
        pub wake: Arc<Wake>,
        socket: OwnedHandle,
        /// A wait's own timeout is as coarse as the system's clock tick (up to 16 ms). This timer is not.
        timer: OwnedHandle,
    }

    fn handle(of: &OwnedHandle) -> HANDLE {
        HANDLE(of.as_raw_handle())
    }

    fn owned(handle: HANDLE) -> OwnedHandle {
        // SAFETY: the handle was just made, and nothing else owns it.
        unsafe { OwnedHandle::from_raw_handle(handle.0) }
    }

    impl Wake {
        pub fn wake(&self) {
            // SAFETY: the event is open for as long as `self`. Setting an open event does not fail.
            let _ = unsafe { SetEvent(handle(&self.0)) };
        }
    }

    impl Waiter {
        pub fn new() -> io::Result<Self> {
            // SAFETY: plain calls that make unnamed objects of this process.
            unsafe {
                let wake = owned(CreateEventW(None, false, false, PCWSTR::null())?);
                let socket = owned(CreateEventW(None, true, false, PCWSTR::null())?);
                // Windows before 10 1803 has no such timer, and gets one that is as coarse as the wait.
                let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                    .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))?;
                Ok(Self { wake: Arc::new(Wake(wake)), socket, timer: owned(timer) })
            }
        }

        pub fn wait(&self, socket: Option<(&TcpStream, bool, bool)>, timeout: Duration) {
            let handles = [handle(&self.wake.0), handle(&self.timer), handle(&self.socket)];
            // SAFETY: the handles and the socket are open for the whole call, and `due` outlives the call that reads it.
            unsafe {
                // Relative, in units of 100 ns.
                let due = -(i64::try_from(timeout.as_nanos() / 100).unwrap_or(i64::MAX).max(1));
                let timed = SetWaitableTimer(handles[1], &due, 0, None, None, false).is_ok();
                let mut count = 2;
                if let Some((stream, read, write)) = socket {
                    // Asked anew each time, which sets the event at once for what is already there: the socket's own
                    // memory of what it reported does not matter.
                    let _ = ResetEvent(handles[2]);
                    let events = if read { FD_READ | FD_CLOSE } else { 0 } | if write { FD_WRITE } else { 0 };
                    let raw = SOCKET(stream.as_raw_socket() as usize);
                    if WSAEventSelect(raw, WSAEVENT(handles[2].0 as isize), events as i32) != 0 {
                        // The socket's next read or write says what is wrong with it.
                        std::thread::sleep(Duration::from_millis(1));
                        return;
                    }
                    count = 3;
                }
                let limit = if timed { INFINITE } else { u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1).max(1) };
                WaitForMultipleObjects(&handles[..count], false, limit);
            }
        }
    }
}

#[cfg(unix)]
mod system {
    use std::io::{self, Read, Write};
    use std::net::TcpStream;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::time::Duration;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    type Count = std::ffi::c_ulong;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    type Count = std::ffi::c_uint;

    extern "C" {
        fn poll(fds: *mut PollFd, count: Count, timeout: i32) -> i32;
    }

    const POLLIN: i16 = 1;
    const POLLOUT: i16 = 4;

    pub struct Wake(UnixStream);

    pub struct Waiter {
        pub wake: Arc<Wake>,
        woken: UnixStream,
    }

    impl Wake {
        pub fn wake(&self) {
            // A full pipe has a wake in it already.
            let _ = (&self.0).write(&[1]);
        }
    }

    impl Waiter {
        pub fn new() -> io::Result<Self> {
            let (wake, woken) = UnixStream::pair()?;
            wake.set_nonblocking(true)?;
            woken.set_nonblocking(true)?;
            Ok(Self { wake: Arc::new(Wake(wake)), woken })
        }

        pub fn wait(&self, socket: Option<(&TcpStream, bool, bool)>, timeout: Duration) {
            let mut fds = [
                PollFd { fd: self.woken.as_raw_fd(), events: POLLIN, revents: 0 },
                PollFd { fd: -1, events: 0, revents: 0 },
            ];
            if let Some((stream, read, write)) = socket {
                fds[1].fd = stream.as_raw_fd();
                fds[1].events = if read { POLLIN } else { 0 } | if write { POLLOUT } else { 0 };
            }
            let millis = i32::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
            // SAFETY: the array outlives the call, and a negative descriptor is passed over.
            unsafe { poll(fds.as_mut_ptr(), fds.len() as Count, millis) };
            let mut taken = [0; 64];
            while matches!((&self.woken).read(&mut taken), Ok(read) if read > 0) {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Instant;

    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn pair() -> (Link, Link) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let (stream, _): (TcpStream, _) = listener.accept().unwrap();
        let server = Link::accept(stream).unwrap();
        (server, client.join().unwrap())
    }

    #[test]
    fn a_wait_ends_at_its_time_and_a_wake_before_it_is_not_lost() {
        let waiter = Waiter::new().unwrap();
        let began = Instant::now();
        waiter.wait(None, Duration::from_millis(30));
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(29) && took < Duration::from_secs(5), "{took:?}");

        waiter.waker().wake();
        waiter.waker().wake();
        let began = Instant::now();
        waiter.wait(None, LONG);
        assert!(began.elapsed() < LONG / 2, "the wake was lost");
        let began = Instant::now();
        waiter.wait(None, Duration::from_millis(30));
        assert!(began.elapsed() >= Duration::from_millis(29), "two wakes counted twice");

        let waker = waiter.waker();
        let other = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            waker.wake();
        });
        let began = Instant::now();
        waiter.wait(None, LONG);
        assert!(began.elapsed() < LONG / 2, "another thread did not end the wait");
        other.join().unwrap();
    }

    #[test]
    fn a_link_ends_the_wait_with_a_message_and_with_its_close() {
        let (mut server, mut client) = pair();
        let waiter = Waiter::new().unwrap();
        // Every round waits for a message sent before the wait and one sent during it.
        for round in 0..20u8 {
            client.queue(vec![round]);
            client.service().unwrap();
            let began = Instant::now();
            loop {
                match server.recv().unwrap() {
                    Some(bytes) => break assert_eq!(bytes, [round]),
                    None => waiter.wait(Some((&server, true)), LONG),
                }
                assert!(began.elapsed() < LONG / 2, "the message did not end the wait");
            }
        }
        assert!(server.recv().unwrap().is_none());
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            drop(client);
        });
        let began = Instant::now();
        while server.recv().is_ok() {
            assert!(began.elapsed() < LONG / 2, "the close did not end the wait");
            waiter.wait(Some((&server, true)), LONG);
        }
        sender.join().unwrap();
    }

    #[test]
    fn a_link_that_is_left_unread_does_not_end_the_wait() {
        let (server, mut client) = pair();
        client.queue(vec![1]);
        client.service().unwrap();
        let waiter = Waiter::new().unwrap();
        let began = Instant::now();
        waiter.wait(Some((&server, false)), Duration::from_millis(100));
        assert!(began.elapsed() >= Duration::from_millis(99));
    }

    #[test]
    fn a_slow_reader_ends_the_wait_when_it_takes_more() {
        let (mut server, mut client) = pair();
        let mut sent = 0;
        while server.is_idle() {
            server.queue(vec![7; 1 << 20]);
            sent += 1;
            server.service().unwrap();
        }
        let reader = thread::spawn(move || {
            let mut got = 0;
            thread::sleep(Duration::from_millis(50));
            while got < sent {
                match client.recv().unwrap() {
                    Some(_) => got += 1,
                    None => thread::sleep(Duration::from_millis(1)),
                }
            }
        });
        let waiter = Waiter::new().unwrap();
        let began = Instant::now();
        let mut waits = 0;
        assert!(server.recv().unwrap().is_none());
        while !server.is_idle() {
            waiter.wait(Some((&server, true)), LONG);
            waits += 1;
            server.service().unwrap();
            assert!(began.elapsed() < LONG / 2, "room in the socket did not end the wait");
        }
        assert!(waits < 10_000, "{waits} waits: a full socket is spun on");
        reader.join().unwrap();
    }
}
