//! What one address may do before it has a session: how many connections it may have that have not said hello yet, and how many
//! credentials that are refused it may try. It is looked at as a connection is accepted, before a thread is started for it.
//! What the log says of an address that does not get in is limited too, so that nobody fills the log.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::Options;

/// The most addresses remembered, besides those with a connection that has not said hello.
const MAX_ORIGINS: usize = 4096;

/// An address as the limits count it: all of an IPv4 one, and the /64 of an IPv6 one, which is what one site is given. The
/// link-local ones are all in one /64, whoever has them, so of those it is the whole address, and its zone, which is the
/// interface that it was reached through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Origin {
    ip: IpAddr,
    /// 0 for an address that is not link-local.
    zone: u32,
}

impl Origin {
    fn of(peer: SocketAddr) -> Self {
        let ip = match peer.ip().to_canonical() {
            IpAddr::V6(ip) if ip.is_unicast_link_local() => {
                let zone = if let SocketAddr::V6(peer) = peer { peer.scope_id() } else { 0 };
                return Self { ip: ip.into(), zone };
            }
            IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) >> 64 << 64)),
            ip => ip,
        };
        Self { ip, zone: 0 }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ip {
            IpAddr::V4(ip) => write!(f, "{ip}"),
            IpAddr::V6(ip) if ip.is_unicast_link_local() => write!(f, "{ip}%{}", self.zone),
            IpAddr::V6(ip) => write!(f, "{ip}/64"),
        }
    }
}

/// Something that the log is told of an address once in a window, however often it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notice {
    /// It has too many connections that have not said hello.
    Pending,
    /// The server has all the connections it may.
    Full,
    /// A credential was refused.
    Unauthorized,
    /// A credential could not be checked.
    Unavailable,
    /// A connection ended for another reason before its hello.
    Unfinished,
}

struct Visitor {
    /// Its connections that have not said hello.
    pending: usize,
    /// When its credentials were refused, the latest last. None is older than the window, and no more are kept than the limit.
    failures: VecDeque<Instant>,
    /// Whether the limit of refusals was reached. It stays so until none of them is left in the window.
    blocked: bool,
    /// What the log was told, and when.
    said: Vec<(Notice, Instant)>,
    /// When it last connected.
    seen: Instant,
}

impl Visitor {
    /// Forgets what is over.
    fn update(&mut self, now: Instant, window: Duration) {
        while self.failures.front().is_some_and(|at| now.saturating_duration_since(*at) >= window) {
            self.failures.pop_front();
        }
        self.blocked &= !self.failures.is_empty();
        self.said.retain(|(_, at)| now.saturating_duration_since(*at) < window);
    }

    fn first(&mut self, notice: Notice, now: Instant) -> bool {
        let first = self.said.iter().all(|(said, _)| *said != notice);
        if first {
            self.said.push((notice, now));
        }
        first
    }
}

pub(crate) struct Visitors {
    max_pending: usize,
    max_failures: usize,
    window: Duration,
    table: Mutex<HashMap<Origin, Visitor>>,
}

impl Visitors {
    pub(crate) fn new(options: &Options) -> Arc<Self> {
        Arc::new(Self {
            max_pending: options.pending_per_ip,
            max_failures: options.auth_failures_per_ip,
            window: options.failure_window,
            table: Mutex::default(),
        })
    }

    fn table(&self) -> MutexGuard<'_, HashMap<Origin, Visitor>> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a connection from `peer`, until what is returned is dropped. If the connection is to be closed at once, returns what
    /// to say of it in the log, if anything.
    pub(crate) fn admit(self: &Arc<Self>, peer: SocketAddr, now: Instant) -> Result<Pending, Option<String>> {
        let origin = Origin::of(peer);
        let mut table = self.table();
        if !table.contains_key(&origin) {
            self.make_room(&mut table, now);
        }
        let visitor = table.entry(origin).or_insert_with(|| Visitor {
            pending: 0,
            failures: VecDeque::new(),
            blocked: false,
            said: Vec::new(),
            seen: now,
        });
        visitor.update(now, self.window);
        visitor.seen = now;
        if visitor.blocked {
            return Err(None);
        }
        if self.max_pending != 0 && visitor.pending >= self.max_pending {
            let say = visitor.first(Notice::Pending, now);
            return Err(say.then(|| {
                format!("{origin}: a connection is closed, {} from there have not said hello yet (--pending-per-ip)", visitor.pending)
            }));
        }
        visitor.pending += 1;
        Ok(Pending { visitors: Arc::clone(self), origin, counted: Cell::new(true) })
    }

    /// Before a new address is added: forgets those there is nothing to remember of, and if they are too many yet, the one that
    /// has been away longest, one that is not blocked if there is any. One with a connection is not forgotten; those are no
    /// more than the server's connections.
    fn make_room(&self, table: &mut HashMap<Origin, Visitor>, now: Instant) {
        if table.len() < MAX_ORIGINS {
            return;
        }
        table.retain(|_, visitor| {
            visitor.update(now, self.window);
            visitor.pending != 0 || !visitor.failures.is_empty() || !visitor.said.is_empty()
        });
        if table.len() >= MAX_ORIGINS {
            let idle = table.iter().filter(|(_, visitor)| visitor.pending == 0);
            let oldest = idle.min_by_key(|(_, visitor)| (visitor.blocked, visitor.seen)).map(|(origin, _)| *origin);
            oldest.map(|origin| table.remove(&origin));
        }
    }
}

/// A connection that has not said hello yet. It counts as such until `settle`, or until this is dropped.
pub(crate) struct Pending {
    visitors: Arc<Visitors>,
    origin: Origin,
    counted: Cell<bool>,
}

impl Pending {
    /// Stops counting the connection. Called before a client is told that it is refused, since one that is told may connect
    /// again before this thread gets to end.
    pub(crate) fn settle(&self) {
        if self.counted.replace(false) {
            if let Some(visitor) = self.visitors.table().get_mut(&self.origin) {
                visitor.pending -= 1;
            }
        }
    }

    /// Counts a credential of this connection that was refused. If with it the address has reached the limit, its new
    /// connections are closed from now on, and this returns what to say of that in the log.
    pub(crate) fn unauthorized(&self, now: Instant) -> Option<String> {
        let Visitors { max_failures, window, .. } = *self.visitors;
        if max_failures == 0 {
            return None;
        }
        let mut table = self.visitors.table();
        let visitor = table.get_mut(&self.origin)?;
        visitor.update(now, window);
        visitor.failures.push_back(now);
        if visitor.failures.len() > max_failures {
            visitor.failures.pop_front();
        }
        if visitor.blocked || visitor.failures.len() < max_failures {
            return None;
        }
        visitor.blocked = true;
        Some(format!(
            "{}: {max_failures} credentials were refused within {} s: its connections are closed until as long has passed \
             since the last one (--auth-failures-per-ip)",
            self.origin,
            window.as_secs_f64()
        ))
    }

    /// Whether the log has not been told this of the address lately. It counts as told from now on.
    pub(crate) fn first(&self, notice: Notice, now: Instant) -> bool {
        let mut table = self.visitors.table();
        table.get_mut(&self.origin).is_some_and(|visitor| {
            visitor.update(now, self.visitors.window);
            visitor.first(notice, now)
        })
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(60);

    fn visitors(max_pending: usize, max_failures: usize) -> Arc<Visitors> {
        Visitors::new(&Options {
            pending_per_ip: max_pending,
            auth_failures_per_ip: max_failures,
            failure_window: WINDOW,
            ..Options::default()
        })
    }

    /// A connection from the address `text`.
    fn ip(text: &str) -> SocketAddr {
        SocketAddr::new(text.parse().unwrap(), 50000)
    }

    /// The address `n` of a private network.
    fn nth(n: usize) -> SocketAddr {
        SocketAddr::from(((0x0a00_0000 + n as u32).to_be_bytes(), 50000))
    }

    #[test]
    fn an_address_has_so_many_connections_before_their_hello_and_the_log_hears_of_it_once() {
        let visitors = visitors(2, 0);
        let start = Instant::now();
        let first = visitors.admit(ip("10.0.0.1"), start).ok().unwrap();
        let _second = visitors.admit(ip("::ffff:10.0.0.1"), start).ok().unwrap();
        assert!(visitors.admit(ip("10.0.0.1"), start).err().unwrap().is_some_and(|line| line.starts_with("10.0.0.1: ")));
        assert_eq!(visitors.admit(ip("10.0.0.1"), start + WINDOW / 2).err(), Some(None));
        assert!(visitors.admit(ip("10.0.0.1"), start + WINDOW).err().unwrap().is_some());
        assert!(visitors.admit(ip("10.0.0.2"), start).is_ok());
        drop(first);
        let third = visitors.admit(ip("10.0.0.1"), start).ok().unwrap();
        // One that was answered gives its place back once, though its thread has yet to end.
        third.settle();
        let _fourth = visitors.admit(ip("10.0.0.1"), start).ok().unwrap();
        drop(third);
        assert!(visitors.admit(ip("10.0.0.1"), start).is_err());
    }

    #[test]
    fn the_addresses_of_one_ipv6_network_count_as_one() {
        let visitors = visitors(1, 0);
        let start = Instant::now();
        let _held = visitors.admit(ip("2001:db8:0:1::1"), start).ok().unwrap();
        let line = visitors.admit(ip("2001:db8:0:1:ffff::2"), start).err().unwrap().unwrap();
        assert!(line.starts_with("2001:db8:0:1::/64: "), "{line}");
        assert!(visitors.admit(ip("2001:db8:0:2::1"), start).is_ok());
        // So do those of a private network.
        let _held = visitors.admit(ip("fd12:3456:789a:1::1"), start).ok().unwrap();
        assert!(visitors.admit(ip("fd12:3456:789a:1::2"), start).is_err());
    }

    #[test]
    fn each_link_local_address_counts_as_its_own_on_each_interface() {
        let visitors = visitors(1, 0);
        let start = Instant::now();
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        let _held = visitors.admit(at("[fe80::1%3]:50000"), start).ok().unwrap();
        let line = visitors.admit(at("[fe80::1%3]:50001"), start).err().unwrap().unwrap();
        assert!(line.starts_with("fe80::1%3: "), "{line}");
        assert!(visitors.admit(at("[fe80::2%3]:50000"), start).is_ok(), "another machine of the link");
        assert!(visitors.admit(at("[fe80::1%4]:50000"), start).is_ok(), "the same address on another link");
    }

    #[test]
    fn an_address_is_shut_out_from_the_last_refusal_it_may_have_until_the_window_is_empty() {
        let visitors = visitors(0, 3);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let refuse = |now| visitors.admit(ip("10.0.0.1"), now).ok().expect("not shut out").unauthorized(now);
        assert_eq!(refuse(at(0)), None);
        assert_eq!(refuse(at(30)), None);
        // One that is taken in between changes nothing, and the first has left the window.
        drop(visitors.admit(ip("10.0.0.1"), at(50)).ok().unwrap());
        assert_eq!(refuse(at(61)), None);
        let last = visitors.admit(ip("10.0.0.1"), at(62)).ok().unwrap();
        let open = visitors.admit(ip("10.0.0.1"), at(62)).ok().unwrap();
        assert!(last.unauthorized(at(62)).is_some_and(|line| line.contains("3 credentials")));
        assert_eq!(open.unauthorized(at(70)), None, "the log was told already");
        for secs in [70, 95, 129] {
            assert_eq!(visitors.admit(ip("10.0.0.1"), at(secs)).err(), Some(None), "at {secs} s");
        }
        assert!(visitors.admit(ip("10.0.0.2"), at(70)).is_ok());
        assert_eq!(refuse(at(130)), None);
    }

    #[test]
    fn no_limit_is_kept_at_zero() {
        let visitors = visitors(0, 0);
        let now = Instant::now();
        let open: Vec<_> = (0..100).map(|_| visitors.admit(ip("10.0.0.1"), now).ok().unwrap()).collect();
        assert!(open.iter().all(|pending| pending.unauthorized(now).is_none()));
    }

    #[test]
    fn the_addresses_that_are_remembered_are_bounded_and_the_one_away_longest_goes_first() {
        let visitors = visitors(0, 1);
        let start = Instant::now();
        let at = |n: usize| start + Duration::from_millis(n as u64);
        // The first is connected, the second is shut out, and the rest have only been told of in the log.
        let held = visitors.admit(nth(0), at(0)).ok().unwrap();
        visitors.admit(nth(1), at(1)).ok().unwrap().unauthorized(at(1));
        for n in 2..MAX_ORIGINS + 10 {
            assert!(visitors.admit(nth(n), at(n)).ok().unwrap().first(Notice::Unfinished, at(n)));
        }
        let known = |n| visitors.table().contains_key(&Origin::of(nth(n)));
        assert_eq!(visitors.table().len(), MAX_ORIGINS);
        assert!(known(0) && known(1) && !known(2) && !known(11) && known(12));
        // When their time is over all go but the one that is connected.
        drop(visitors.admit(ip("192.0.2.1"), at(MAX_ORIGINS * 2) + WINDOW));
        assert_eq!(visitors.table().len(), 2);
        assert!(known(0));
        drop(held);
    }
}
