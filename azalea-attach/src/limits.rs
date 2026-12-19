//! Rate limits and bans toward unauthenticated clients.
//! Pure logic: every call takes the time, so tests run without sleeping.

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv6Addr},
    time::{Duration, Instant},
};

/// Pre-auth connections per listener.
pub const PRE_AUTH_PER_LISTENER: usize = 8;
/// Pre-auth connections per source IP.
pub const PRE_AUTH_PER_IP: usize = 4;
/// Handshake to `LoginFinished`: the backstop over every stage below.
pub const LOGIN_DEADLINE: Duration = Duration::from_secs(15);
/// Per-stage read timeouts before the client is authenticated. A real client
/// answers within a round trip; a slow one only holds a pre-auth slot.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// The login `Hello` after the handshake (and each status frame).
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
/// The encryption response after our request (the client may have to join
/// the session server first).
pub const KEY_TIMEOUT: Duration = Duration::from_secs(3);
/// Refused logins per IP within [`REFUSAL_WINDOW`] that start a ban.
pub const REFUSALS_FOR_BAN: usize = 5;
pub const REFUSAL_WINDOW: Duration = Duration::from_secs(600);
pub const BAN: Duration = Duration::from_secs(900);
/// Verified-but-not-allowed attempts per bot within [`PROBE_WINDOW`] that
/// raise the probing alert.
pub const PROBES_FOR_ALERT: usize = 3;
pub const PROBE_WINDOW: Duration = Duration::from_secs(3600);
/// At most this many source IPs are remembered per listener; eviction
/// scans a bounded front segment, preferring non-banned idle entries.
pub const IPS_REMEMBERED: usize = 4096;

/// The key an IP is limited under: IPv4-mapped IPv6 as the IPv4 address, any
/// other IPv6 address as its `/64` (one subscriber holds a whole `/64`, so
/// per-address limits would be free to dodge). Loopback is left as is: it is
/// never banned.
pub fn rate_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None if v6.is_loopback() => ip,
            None => IpAddr::V6(Ipv6Addr::from(
                u128::from(v6) & 0xffff_ffff_ffff_ffff_0000_0000_0000_0000,
            )),
        },
        IpAddr::V4(_) => ip,
    }
}

/// A token bucket: `burst` tokens, one more every `every`.
#[derive(Clone, Debug)]
pub struct Bucket {
    every: Duration,
    burst: u32,
    tokens: u32,
    last: Instant,
}

impl Bucket {
    pub fn new(every: Duration, burst: u32, now: Instant) -> Self {
        Self {
            every,
            burst,
            tokens: burst,
            last: now,
        }
    }

    /// Take a token if there is one.
    pub fn take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last);
        let n = (elapsed.as_nanos() / self.every.as_nanos().max(1)) as u64;
        if n > 0 {
            let n = u32::try_from(n).unwrap_or(u32::MAX);
            self.tokens = self.tokens.saturating_add(n).min(self.burst);
            self.last += self.every * n.min(1 << 20);
            if self.tokens == self.burst {
                self.last = now;
            }
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

/// What to do with a new connection or attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Go,
    /// Close at once without a reply.
    Close,
    /// Close silently: the IP is banned (counted separately).
    Banned,
}

#[derive(Debug)]
struct PerIp {
    pre_auth: usize,
    status: Bucket,
    login: Bucket,
    refusals: VecDeque<Instant>,
    banned_until: Option<Instant>,
}

impl PerIp {
    fn new(now: Instant) -> Self {
        Self {
            pre_auth: 0,
            status: Bucket::new(Duration::from_secs(1), 5, now),
            login: Bucket::new(Duration::from_secs(3), 3, now),
            refusals: VecDeque::new(),
            banned_until: None,
        }
    }
}

/// One listener's limits.
#[derive(Debug, Default)]
pub struct ListenerLimits {
    pre_auth: usize,
    ips: HashMap<IpAddr, PerIp>,
    order: VecDeque<IpAddr>,
    probes: VecDeque<Instant>,
}

impl ListenerLimits {
    fn ip(&mut self, ip: IpAddr, now: Instant) -> &mut PerIp {
        if !self.ips.contains_key(&ip) && self.ips.len() >= IPS_REMEMBERED {
            let scan = self.order.len().min(64);
            let mut victim = None;
            let mut fallback = None;
            for i in 0..scan {
                let cand = self.order[i];
                let Some(p) = self.ips.get(&cand) else {
                    continue;
                };
                if p.pre_auth == 0 {
                    if fallback.is_none() {
                        fallback = Some(i);
                    }
                    if !p.banned_until.is_some_and(|u| u > now) {
                        victim = Some(i);
                        break;
                    }
                }
            }
            if let Some(i) = victim.or(fallback) {
                let cand = self.order[i];
                self.ips.remove(&cand);
                let _ = self.order.remove(i);
            }
        }
        if !self.ips.contains_key(&ip) {
            self.order.push_back(ip);
        }
        self.ips.entry(ip).or_insert_with(|| PerIp::new(now))
    }

    fn banned(p: &PerIp, ip: IpAddr, now: Instant) -> bool {
        !ip.is_loopback() && p.banned_until.is_some_and(|u| u > now)
    }

    /// A new TCP connection: counted as pre-auth until [`Self::leave`].
    pub fn accept(&mut self, ip: IpAddr, now: Instant) -> Verdict {
        let ip = rate_key(ip);
        if self.pre_auth >= PRE_AUTH_PER_LISTENER {
            return Verdict::Close;
        }
        let p = self.ip(ip, now);
        if Self::banned(p, ip, now) {
            return Verdict::Banned;
        }
        if p.pre_auth >= PRE_AUTH_PER_IP {
            return Verdict::Close;
        }
        p.pre_auth += 1;
        self.pre_auth += 1;
        Verdict::Go
    }

    /// The connection accepted by [`Self::accept`] left pre-auth (closed or
    /// handed over).
    pub fn leave(&mut self, ip: IpAddr) {
        let ip = rate_key(ip);
        self.pre_auth = self.pre_auth.saturating_sub(1);
        if let Some(p) = self.ips.get_mut(&ip) {
            p.pre_auth = p.pre_auth.saturating_sub(1);
        }
    }

    pub fn status(&mut self, ip: IpAddr, now: Instant) -> Verdict {
        let ip = rate_key(ip);
        let p = self.ip(ip, now);
        if p.status.take(now) {
            Verdict::Go
        } else {
            Verdict::Close
        }
    }

    pub fn login(&mut self, ip: IpAddr, now: Instant) -> Verdict {
        let ip = rate_key(ip);
        let p = self.ip(ip, now);
        if Self::banned(p, ip, now) {
            return Verdict::Banned;
        }
        if p.login.take(now) {
            Verdict::Go
        } else {
            Verdict::Close
        }
    }

    /// A refused login or pre-auth fault (a timeout, a malformed frame, a
    /// failed decryption). Returns `true` if the IP is banned by
    /// it. Loopback is never banned (an SSH tunnel makes every attempt come
    /// from 127.0.0.1).
    pub fn refused(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = rate_key(ip);
        let p = self.ip(ip, now);
        while p
            .refusals
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= REFUSAL_WINDOW)
        {
            p.refusals.pop_front();
        }
        p.refusals.push_back(now);
        if p.refusals.len() >= REFUSALS_FOR_BAN && !ip.is_loopback() {
            p.banned_until = Some(now + BAN);
            p.refusals.clear();
            return true;
        }
        false
    }

    /// A verified Minecraft account that isn't on the allow list. Returns
    /// `true` when it raises the probing alert (the third within an hour).
    pub fn probe(&mut self, now: Instant) -> bool {
        while self
            .probes
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= PROBE_WINDOW)
        {
            self.probes.pop_front();
        }
        self.probes.push_back(now);
        self.probes.len() == PROBES_FOR_ALERT
    }

    pub fn ips_remembered(&self) -> usize {
        self.ips.len()
    }
}

/// Process-wide `hasJoined` limits: 1 call per 2 s, 2 in flight.
#[derive(Debug)]
pub struct HasJoinedLimits {
    bucket: Bucket,
    in_flight: usize,
}

pub const HAS_JOINED_IN_FLIGHT: usize = 2;

impl HasJoinedLimits {
    pub fn new(now: Instant) -> Self {
        Self {
            bucket: Bucket::new(Duration::from_secs(2), 1, now),
            in_flight: 0,
        }
    }

    /// Start a call if the limits allow it; end it with [`Self::done`].
    pub fn start(&mut self, now: Instant) -> bool {
        if self.in_flight >= HAS_JOINED_IN_FLIGHT || !self.bucket.take(now) {
            return false;
        }
        self.in_flight += 1;
        true
    }

    pub fn done(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMOTE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(172, 17, 0, 1));
    const LOOP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    #[test]
    fn bucket_refills_one_per_interval_up_to_burst() {
        let t = Instant::now();
        let mut b = Bucket::new(Duration::from_secs(3), 3, t);
        assert!(b.take(t) && b.take(t) && b.take(t));
        assert!(!b.take(t));
        assert!(!b.take(t + Duration::from_millis(2999)));
        assert!(b.take(t + Duration::from_secs(3)));
        assert!(!b.take(t + Duration::from_secs(3)));
        // a long pause refills to the burst only
        let later = t + Duration::from_secs(3600);
        assert!(b.take(later) && b.take(later) && b.take(later));
        assert!(!b.take(later));
    }

    #[test]
    fn pre_auth_caps_per_ip_and_listener() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for _ in 0..PRE_AUTH_PER_IP {
            assert_eq!(l.accept(REMOTE, t), Verdict::Go);
        }
        assert_eq!(l.accept(REMOTE, t), Verdict::Close);
        for i in 0..(PRE_AUTH_PER_LISTENER - PRE_AUTH_PER_IP) {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, i as u8));
            assert_eq!(l.accept(ip, t), Verdict::Go);
        }
        assert_eq!(l.accept(LOOP, t), Verdict::Close, "listener full");
        l.leave(REMOTE);
        assert_eq!(l.accept(LOOP, t), Verdict::Go);
    }

    #[test]
    fn login_rate_then_ban_after_five_refusals() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        // 20 logins in 2 s: at most 3 are answered
        let answered = (0..20)
            .filter(|i| l.login(REMOTE, t + Duration::from_millis(100 * i)) == Verdict::Go)
            .count();
        assert_eq!(answered, 3);
        for i in 0..4 {
            assert!(!l.refused(REMOTE, t + Duration::from_secs(i)));
        }
        assert!(
            l.refused(REMOTE, t + Duration::from_secs(4)),
            "fifth refusal bans"
        );
        let soon = t + Duration::from_secs(60);
        assert_eq!(l.accept(REMOTE, soon), Verdict::Banned);
        assert_eq!(l.login(REMOTE, soon), Verdict::Banned);
        let after = t + Duration::from_secs(4) + BAN;
        assert_eq!(l.accept(REMOTE, after), Verdict::Go);
    }

    #[test]
    fn loopback_is_rate_limited_never_banned() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for i in 0..20 {
            assert!(!l.refused(LOOP, t + Duration::from_millis(i)));
        }
        assert_eq!(l.accept(LOOP, t), Verdict::Go);
        let answered = (0..20)
            .filter(|i| l.login(LOOP, t + Duration::from_millis(100 * i)) == Verdict::Go)
            .count();
        assert_eq!(answered, 3);
    }

    #[test]
    fn refusals_outside_the_window_dont_ban() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for i in 0..10 {
            assert!(!l.refused(REMOTE, t + REFUSAL_WINDOW / 4 * i), "{i}");
        }
    }

    #[test]
    fn status_one_per_second_burst_five() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        let n = (0..10)
            .filter(|_| l.status(REMOTE, t) == Verdict::Go)
            .count();
        assert_eq!(n, 5);
        assert_eq!(l.status(REMOTE, t + Duration::from_secs(1)), Verdict::Go);
    }

    #[test]
    fn probing_alert_on_the_third_within_an_hour() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        assert!(!l.probe(t));
        assert!(!l.probe(t + Duration::from_secs(10)));
        assert!(l.probe(t + Duration::from_secs(20)));
        let mut l = ListenerLimits::default();
        assert!(!l.probe(t));
        assert!(!l.probe(t + Duration::from_secs(10)));
        assert!(
            !l.probe(t + PROBE_WINDOW + Duration::from_secs(1)),
            "first one aged out"
        );
    }

    #[test]
    fn has_joined_rate_and_in_flight() {
        let t = Instant::now();
        let mut h = HasJoinedLimits::new(t);
        assert!(h.start(t));
        assert!(!h.start(t), "1 per 2 s");
        assert!(h.start(t + Duration::from_secs(2)));
        assert!(!h.start(t + Duration::from_secs(4)), "2 in flight");
        h.done();
        assert!(h.start(t + Duration::from_secs(4)));
    }

    #[test]
    fn ipv6_is_limited_per_64() {
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:dead:beef:0:9".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(rate_key(a), rate_key(b));
        assert_ne!(rate_key(a), rate_key(other));
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        // four connections from four addresses of one /64 fill its per-IP cap
        for i in 0..PRE_AUTH_PER_IP as u16 {
            let ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, i, 0, 0, 1));
            assert_eq!(l.accept(ip, t), Verdict::Go);
        }
        assert_eq!(l.accept(b, t), Verdict::Close);
        assert_eq!(l.accept(other, t), Verdict::Go);
        // refusals add up across the /64 and ban all of it
        let mut l = ListenerLimits::default();
        for i in 0..REFUSALS_FOR_BAN as u16 {
            let ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, i, 0, 0, 1));
            l.refused(ip, t);
        }
        assert_eq!(l.accept(a, t), Verdict::Banned);
        // loopback (and its mapped form) stays loopback
        assert_eq!(
            rate_key(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        );
        assert_eq!(
            rate_key("::ffff:127.0.0.1".parse().unwrap()),
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        );
        assert!(!l.refused(IpAddr::V6(Ipv6Addr::LOCALHOST), t));
    }

    #[test]
    fn ip_map_is_bounded() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for i in 0..(IPS_REMEMBERED as u32 + 100) {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x0b00_0000 + i));
            l.status(ip, t);
        }
        assert!(l.ips_remembered() <= IPS_REMEMBERED);
    }

    #[test]
    fn a_ban_survives_an_ip_spray() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for i in 0..REFUSALS_FOR_BAN {
            l.refused(REMOTE, t + Duration::from_secs(i as u64));
        }
        for i in 0..(IPS_REMEMBERED as u32 + 100) {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x0b00_0000 + i));
            l.status(ip, t);
        }
        assert_eq!(l.accept(REMOTE, t), Verdict::Banned);
        assert!(l.ips_remembered() <= IPS_REMEMBERED);
    }

    #[test]
    fn banned_ips_do_not_grow_the_map_past_the_bound() {
        let t = Instant::now();
        let mut l = ListenerLimits::default();
        for i in 0..20_000u32 {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x0b00_0000 + i));
            for _ in 0..REFUSALS_FOR_BAN {
                l.refused(ip, t);
            }
        }
        assert!(l.ips_remembered() <= IPS_REMEMBERED);
    }
}
