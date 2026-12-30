//! The Mac's network card, and behind it a small router that turns the Mac's connections into ordinary
//! connections of this program. The Mac is 10.0.2.15, this PC 10.0.2.2, the name server 10.0.2.3.
use crate::virtio::{gather, scatter, Kind, Queue, Request};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Networking::WinSock::*;

const MAC_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const PC: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const NAMES: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// The router's own hardware address.
const ROUTER: [u8; 6] = [0x52, 0x55, 10, 0, 2, 2];
const TCP: u8 = 6;
const UDP: u8 = 17;
/// Virtio's header before each packet.
const HEADER: usize = 12;

struct Shared { queues: Vec<Arc<Queue>>, bell: UdpSocket, rung: AtomicBool, asleep: AtomicBool, end: AtomicBool }

pub struct Net { shared: Arc<Shared>, mac: [u8; 6], thread: Mutex<Option<std::thread::JoinHandle<()>>> }

impl Net {
    /// `ssh`: connections to it reach the Mac's port 22.
    pub fn new(queues: Vec<Arc<Queue>>, mac: [u8; 6], ssh: TcpListener) -> Result<Arc<Net>, String> {
        let bell = UdpSocket::bind("127.0.0.1:0").and_then(|s| { s.connect(s.local_addr()?)?; s.set_nonblocking(true)?; Ok(s) }).map_err(|e| format!("Windows' network can't be used: {e}"))?;
        let shared = Arc::new(Shared { queues, bell, rung: Default::default(), asleep: Default::default(), end: Default::default() });
        let mut router = Router { shared: shared.clone(), mac, ssh, tcp: HashMap::new(), udp: HashMap::new(), received: Vec::new(), frame: Vec::new(), next_port: 49152, servers: None };
        let thread = std::thread::spawn(move || router.run());
        Ok(Arc::new(Net { shared, mac, thread: Mutex::new(Some(thread)) }))
    }

    pub fn end(&self) {
        self.shared.end.store(true, SeqCst);
        self.shared.ring();
        if let Some(t) = self.thread.lock().unwrap().take() { let _ = t.join(); }
    }
}

impl Shared {
    fn ring(&self) { self.rung.store(true, SeqCst); if self.asleep.swap(false, SeqCst) { let _ = self.bell.send(&[0]); } }
}

impl Kind for Net {
    fn about(&self) -> (u16, u32, usize) { (1, 0x020000, 2) }
    fn features(&self) -> u64 {
        const CHECKSUM: u64 = 1;       // checksums the Mac leaves out: nothing here looks at them
        const MAC: u64 = 1 << 5;
        const LONG_TCP: u64 = 1 << 11;  // TCP packets of up to 64 KB from the Mac
        const STATUS: u64 = 1 << 16;
        CHECKSUM | MAC | LONG_TCP | STATUS
    }
    fn config(&self) -> Vec<u8> { [&self.mac[..], &[1, 0]].concat() }   // the cable is in
    fn kick(&self, _: usize) { self.shared.ring(); }
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Stage {
    /// Windows is connecting; the Mac waits.
    Connecting,
    /// The Mac has been told that it is connected (a connection of its own) or asked to connect (one to it).
    Answered, Asked,
    Open,
}

/// The Mac's side of a connection: its port, and the other end's address and port as the Mac sees them.
type Ends = (u16, Ipv4Addr, u16);

struct Tcp {
    socket: TcpStream, stage: Stage, since: Instant, tries: u32,
    /// Bytes for the Mac from number `unconfirmed` on; those before `next` have been sent.
    to_mac: VecDeque<u8>, unconfirmed: u32, next: u32, window: u32, scale: u8, longest: usize,
    /// Bytes for the other end; `expected` is the number of the Mac's next one.
    to_host: VecDeque<u8>, expected: u32, offered: u32, confirm: bool,
    host_ended: bool, end_sent: bool, end_confirmed: bool, mac_ended: bool, shut: bool, can_read: bool, can_write: bool,
}

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const PSH: u8 = 8;
const ACK: u8 = 16;
/// The most that waits for a slower side, in each direction.
const BUFFER: usize = 1 << 20;
/// Windows are told in units of 32 bytes.
const SCALE: u8 = 5;

struct Udp { socket: UdpSocket, last: Instant, can_read: bool }

struct Router {
    shared: Arc<Shared>, mac: [u8; 6], ssh: TcpListener,
    tcp: HashMap<Ends, Tcp>,
    /// By the Mac's port, and whether it asks the name server.
    udp: HashMap<(u16, bool), Udp>,
    received: Vec<(Request, u32)>, frame: Vec<u8>, next_port: u16,
    servers: Option<(Instant, SocketAddr)>,
}

fn sum(mut total: u64, bytes: &[u8]) -> u64 {
    let mut words = bytes.chunks_exact(4);
    for w in &mut words { total += u32::from_be_bytes(w.try_into().unwrap()) as u64; }
    let mut last = [0; 4];
    last[..words.remainder().len()].copy_from_slice(words.remainder());
    total + u32::from_be_bytes(last) as u64
}
fn checksum(mut total: u64) -> [u8; 2] { while total >> 16 != 0 { total = (total & 0xffff) + (total >> 16); } (!(total as u16)).to_be_bytes() }

fn word(b: &[u8], at: usize) -> u16 { u16::from_be_bytes([b[at], b[at + 1]]) }
fn long(b: &[u8], at: usize) -> u32 { u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) }

/// Whether trying again later is all there is to do.
fn later(e: &std::io::Error) -> bool { matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) }

/// Starts a connection. It is there once the socket can be written.
fn connect_to(to: SocketAddr) -> std::io::Result<TcpStream> {
    unsafe {
        let family = if to.is_ipv4() { AF_INET } else { AF_INET6 };
        let s = WSASocketW(family as i32, SOCK_STREAM, 0, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if s == INVALID_SOCKET { return Err(std::io::Error::last_os_error()); }
        let stream = TcpStream::from_raw_socket(s as _);
        stream.set_nonblocking(true)?;
        let _ = stream.set_nodelay(true);
        let mut address = [0u8; 28];
        address[..2].copy_from_slice(&family.to_le_bytes());
        address[2..4].copy_from_slice(&to.port().to_be_bytes());
        let len = match to { SocketAddr::V4(a) => { address[4..8].copy_from_slice(&a.ip().octets()); 16 } SocketAddr::V6(a) => { address[8..24].copy_from_slice(&a.ip().octets()); address[24..28].copy_from_slice(&a.scope_id().to_le_bytes()); 28 } };
        if connect(s, address.as_ptr().cast(), len) != 0 { let e = std::io::Error::last_os_error(); if !later(&e) { return Err(e); } }
        Ok(stream)
    }
}

/// The name server Windows uses for the internet at the moment.
fn name_server() -> Option<SocketAddr> {
    let mut best = 0;
    unsafe { GetBestInterface(u32::from_ne_bytes([1, 1, 1, 1]), &mut best); }
    let mut buffer = vec![0u64; 8 << 10];
    let mut len = 0;
    for _ in 0..3 {
        len = (buffer.len() * 8) as u32;
        match unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_FRIENDLY_NAME, std::ptr::null(), buffer.as_mut_ptr().cast(), &mut len) } { 0 => break, 111 => buffer.resize(len as usize / 8 + 1024, 0), _ => return None }
    }
    if len == 0 { return None; }
    let mut found: Vec<(bool, u32, bool, SocketAddr)> = Vec::new();
    let mut adapter: *const IP_ADAPTER_ADDRESSES_LH = buffer.as_ptr().cast();
    while let Some(a) = unsafe { adapter.as_ref() } {
        let index = unsafe { a.Anonymous1.Anonymous.IfIndex };
        let mut server = a.FirstDnsServerAddress;
        while let Some(s) = unsafe { server.as_ref() }.filter(|_| a.OperStatus == 1) {
            let raw = unsafe { std::slice::from_raw_parts(s.Address.lpSockaddr.cast::<u8>(), s.Address.iSockaddrLength as usize) };
            let address = match (u16::from_le_bytes([raw[0], raw[1]]), raw.len()) {
                (AF_INET, 16..) => Some(IpAddr::V4(Ipv4Addr::new(raw[4], raw[5], raw[6], raw[7])).into()),
                (AF_INET6, 28..) => Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&raw[8..24]).unwrap()))),
                _ => None,
            };
            // fec0:0:0:ffff::1 to 3 are Windows' stand-ins where there is none.
            if let Some(ip) = address.filter(|ip| !ip.is_unspecified() && !matches!(ip, IpAddr::V6(v) if v.segments()[0] == 0xfec0 || v.segments()[0] & 0xffc0 == 0xfe80)) { found.push((index != best, a.Ipv4Metric, ip.is_ipv6(), SocketAddr::new(ip, 53))); }
            server = s.Next;
        }
        adapter = a.Next;
    }
    found.sort_by_key(|f| (f.0, f.1, f.2));
    found.first().map(|f| f.3)
}

impl Router {
    fn run(&mut self) {
        let _ = self.ssh.set_nonblocking(true);
        let shared = self.shared.clone();
        let mut frame = Vec::new();
        while !shared.end.load(SeqCst) {
            let mut sent = Vec::new();
            while let Some(r) = shared.queues[1].next() {
                frame.resize(crate::virtio::length(&r.read).min(128 << 10), 0);
                let n = gather(&r.read, 0, &mut frame);
                if n > HEADER { self.from_mac(&frame[HEADER..n]); }
                sent.push((r, 0));
                if sent.len() == 64 { shared.queues[1].done(sent.drain(..)); }
            }
            shared.queues[1].done(sent);
            self.accept();
            let ends: Vec<Ends> = self.tcp.keys().copied().collect();
            for e in ends {
                let mut t = self.tcp.remove(&e).unwrap();
                if self.pump(e, &mut t) { self.tcp.insert(e, t); }
            }
            self.replies();
            shared.queues[0].done(self.received.drain(..));
            self.wait();
        }
    }

    /// Waits until the Mac, a connection or a timer wants something.
    fn wait(&mut self) {
        let poll = |s: u64, events: i16| WSAPOLLFD { fd: s as usize, events, revents: 0 };
        let mut fds = vec![poll(self.shared.bell.as_raw_socket(), POLLRDNORM), poll(self.ssh.as_raw_socket(), POLLRDNORM)];
        let tcp: Vec<Ends> = self.tcp.keys().copied().collect();
        let mut timeout = 5000;
        for e in &tcp {
            let t = &self.tcp[e];
            let read = !t.can_read && !t.host_ended && t.stage != Stage::Connecting;
            let write = !t.can_write && (t.stage == Stage::Connecting || !t.to_host.is_empty());
            fds.push(poll(t.socket.as_raw_socket(), if read { POLLRDNORM } else { 0 } | if write { POLLWRNORM } else { 0 }));
            // A socket that nothing is wanted of would report its end again and again.
            if !read && !write { fds.last_mut().unwrap().fd = INVALID_SOCKET; }
            if t.next != t.unconfirmed || !t.to_mac.is_empty() || t.stage != Stage::Open { timeout = 100; }
        }
        let udp: Vec<_> = self.udp.keys().copied().collect();
        for u in &udp { fds.push(poll(self.udp[u].socket.as_raw_socket(), POLLRDNORM)); }
        self.shared.asleep.store(true, SeqCst);
        if self.shared.rung.swap(false, SeqCst) { timeout = 0; }
        unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout); }
        self.shared.asleep.store(false, SeqCst);
        if fds[0].revents != 0 { while self.shared.bell.recv(&mut [0; 8]).is_ok() {} }
        for (e, f) in tcp.iter().zip(&fds[2..]) {
            let t = self.tcp.get_mut(e).unwrap();
            let failed = f.revents & (POLLERR | POLLHUP) != 0;
            t.can_read |= f.revents & POLLRDNORM != 0 || failed && f.fd != INVALID_SOCKET;
            t.can_write |= f.revents & POLLWRNORM != 0 || failed && f.fd != INVALID_SOCKET;
        }
        for (u, f) in udp.iter().zip(&fds[2 + tcp.len()..]) { self.udp.get_mut(u).unwrap().can_read |= f.revents != 0; }
    }

    /// Where the Mac's address for it really is.
    fn real(&mut self, ip: Ipv4Addr, port: u16) -> Option<SocketAddr> {
        if ip == NAMES {
            if self.servers.is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(5)) { self.servers = name_server().map(|s| (Instant::now(), s)); }
            return self.servers.map(|(_, s)| s).filter(|_| port == 53);
        }
        let ip = if ip == PC { Ipv4Addr::LOCALHOST } else { ip };
        (ip != MAC_IP && !ip.is_multicast() && !ip.is_broadcast() && !ip.is_unspecified() && !(ip.octets()[..3] == [10, 0, 2])).then(|| SocketAddr::new(ip.into(), port))
    }

    fn from_mac(&mut self, f: &[u8]) {
        if f.len() < 34 { return; }
        if word(f, 12) == 0x0806 {   // ARP: everything in this network is the router, except the Mac
            if f.len() < 42 || word(f, 20) != 1 || f[38..41] != [10, 0, 2] || f[41] == MAC_IP.octets()[3] { return; }
            let mut a = [&f[6..12], &ROUTER, &f[12..20], &[0, 2], &ROUTER, &f[38..42], &f[22..32]].concat();
            a.resize(60, 0);
            self.deliver(&a);
            return;
        }
        if word(f, 12) != 0x0800 { return; }
        let ip = &f[14..];
        let (head, total) = ((ip[0] & 15) as usize * 4, word(ip, 2) as usize);
        // shortcut: packets in pieces are dropped, so UDP is limited to 1472 bytes; put them together when an app needs more.
        if ip[0] >> 4 != 4 || head < 20 || total < head || word(ip, 6) & 0x3fff != 0 { return; }
        // A long TCP packet's length may be left to the network card.
        let data = &ip[head..if total > ip.len() || total == 0 { ip.len() } else { total }];
        let to = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        match ip[9] {
            1 if to == PC && data.len() >= 8 && data[0] == 8 => {   // a ping of this PC
                let mut reply = data.to_vec();
                reply[0] = 0;
                reply[2..4].fill(0);
                let c = checksum(sum(0, &reply));
                reply[2..4].copy_from_slice(&c);
                self.packet(1, to, &[&reply]);
            }
            UDP if data.len() >= 8 => {
                let (from, port) = (word(data, 0), word(data, 2));
                if port == 67 { return self.dhcp(&data[8..]); }
                let Some(real) = self.real(to, port) else { return };
                let key = (from, to == NAMES);
                if !self.udp.contains_key(&key) {
                    let Ok(socket) = UdpSocket::bind(if real.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).and_then(|s| { s.set_nonblocking(true)?; Ok(s) }) else { return };
                    self.udp.insert(key, Udp { socket, last: Instant::now(), can_read: false });
                }
                let u = self.udp.get_mut(&key).unwrap();
                u.last = Instant::now();
                let _ = u.socket.send_to(&data[8..], real);
            }
            TCP if data.len() >= 20 => self.segment(to, data),
            _ => {}
        }
    }

    /// Gives the Mac its address.
    fn dhcp(&mut self, m: &[u8]) {
        if m.len() < 240 || m[0] != 1 { return; }
        let (mut at, mut kind, mut wants) = (240, 0, None);
        while at + 1 < m.len() && m[at] != 255 {
            if m[at] == 0 { at += 1; continue; }
            let value = m.get(at + 2..at + 2 + m[at + 1] as usize).unwrap_or(&[]);
            match (m[at], value) { (53, &[k]) => kind = k, (50, v) if v.len() == 4 => wants = Some(v), _ => {} }
            at += 2 + m[at + 1] as usize;
        }
        let answer = match kind { 1 => 2, 3 if wants.is_none_or(|w| w == MAC_IP.octets()) => 5, 3 => 6, _ => return };
        let mut r = vec![2, 1, 6, 0];
        r.extend(&m[4..8]);
        r.extend([0; 8]);
        r.extend(if answer == 6 { [0; 4] } else { MAC_IP.octets() });
        r.extend(PC.octets());
        r.extend([0; 4]);
        r.extend(&m[28..44]);
        r.resize(236, 0);
        r.extend([99, 130, 83, 99, 53, 1, answer, 54, 4]);
        r.extend(PC.octets());
        if answer != 6 { for (option, value) in [(1, [255, 255, 255, 0]), (3, PC.octets()), (6, NAMES.octets()), (51, 86400u32.to_be_bytes())] { r.extend([option, 4]); r.extend(value); } }
        r.push(255);
        r.resize(300, 0);
        self.datagram(PC, 67, Ipv4Addr::BROADCAST, 68, &r);
    }

    /// What came back over UDP.
    fn replies(&mut self) {
        let mut buffer = [0u8; 65536];
        let mut found = Vec::new();
        self.udp.retain(|&(port, names), u| {
            while u.can_read {
                match u.socket.recv_from(&mut buffer) {
                    Ok((n, from)) if n <= 1472 => { u.last = Instant::now(); found.push((port, names, from, buffer[..n].to_vec())); }
                    Err(e) if later(&e) => u.can_read = false,
                    _ => {}   // too long, or an earlier one couldn't be delivered
                }
            }
            u.last.elapsed() < Duration::from_secs(if names { 15 } else { 120 })
        });
        for (port, names, from, data) in found {
            let ip = match from.ip() { _ if names => NAMES, ip if ip.is_loopback() => PC, IpAddr::V4(ip) => ip, _ => continue };
            self.datagram(ip, from.port(), MAC_IP, port, &data);
        }
    }

    fn datagram(&mut self, from: Ipv4Addr, port: u16, to: Ipv4Addr, to_port: u16, data: &[u8]) {
        let mut h = [port.to_be_bytes(), to_port.to_be_bytes(), (data.len() as u16 + 8).to_be_bytes(), [0, 0]].concat();
        let pseudo = sum(sum(UDP as u64 + data.len() as u64 + 8, &from.octets()), &to.octets());
        let c = checksum(sum(sum(pseudo, &h), data));
        h[6..8].copy_from_slice(&if c == [0, 0] { [0xff, 0xff] } else { c });
        self.packet_to(UDP, from, to, &[&h, data]);
    }

    fn packet(&mut self, protocol: u8, from: Ipv4Addr, parts: &[&[u8]]) -> bool { self.packet_to(protocol, from, MAC_IP, parts) }

    fn packet_to(&mut self, protocol: u8, from: Ipv4Addr, to: Ipv4Addr, parts: &[&[u8]]) -> bool {
        let mut f = std::mem::take(&mut self.frame);
        f.clear();
        f.extend(self.mac);
        f.extend(ROUTER);
        f.extend([8, 0, 0x45, 0]);
        f.extend((20 + parts.iter().map(|p| p.len()).sum::<usize>() as u16).to_be_bytes());
        f.extend([0, 0, 0x40, 0, 64, protocol, 0, 0]);
        f.extend(from.octets());
        f.extend(to.octets());
        let c = checksum(sum(0, &f[14..34]));
        f[24..26].copy_from_slice(&c);
        for p in parts { f.extend(*p); }
        let done = self.deliver(&f);
        self.frame = f;
        done
    }

    /// Puts a frame into the Mac's memory. False: it has no room at the moment, and rings when it has.
    fn deliver(&mut self, frame: &[u8]) -> bool {
        let Some(r) = self.shared.queues[0].next() else { return false };
        let mut header = [0; HEADER];
        header[10] = 1;   // buffers this packet takes
        scatter(&r.write, 0, &header);
        let n = scatter(&r.write, HEADER, frame);
        self.received.push((r, (HEADER + n) as u32));
        if self.received.len() == 64 { self.shared.queues[0].done(self.received.drain(..)); }
        true
    }

    /// Connections to the Mac's port 22.
    fn accept(&mut self) {
        while let Ok((socket, _)) = self.ssh.accept() {
            let _ = socket.set_nonblocking(true);
            let _ = socket.set_nodelay(true);
            while self.tcp.contains_key(&(22, PC, self.next_port)) { self.next_port = self.next_port.max(49151).wrapping_add(1).max(49152); }
            let ends = (22, PC, self.next_port);
            self.next_port = self.next_port.wrapping_add(1).max(49152);
            self.tcp.insert(ends, Tcp::new(socket, Stage::Asked));
        }
    }

    /// A TCP packet from the Mac.
    fn segment(&mut self, to: Ipv4Addr, s: &[u8]) {
        let ends = (word(s, 0), to, word(s, 2));
        let (number, confirms, flags, head) = (long(s, 4), long(s, 8), s[13], (s[12] >> 4) as usize * 4);
        if head < 20 || head > s.len() { return; }
        let (options, data) = (&s[20..head], &s[head..]);
        let Some(t) = self.tcp.get_mut(&ends) else {
            if flags & (SYN | ACK | RST) == SYN && self.tcp.len() < 4096 {
                if let Some(Ok(socket)) = self.real(to, ends.2).map(connect_to) {
                    let mut t = Tcp::new(socket, Stage::Connecting);
                    t.expected = number.wrapping_add(1);
                    t.window = word(s, 14) as u32;
                    t.options(options);
                    self.tcp.insert(ends, t);
                    return;
                }
            }
            if flags & RST == 0 { self.refuse(ends, if flags & ACK != 0 { confirms } else { 0 }, number.wrapping_add(data.len() as u32 + (flags & SYN != 0) as u32 + (flags & FIN != 0) as u32)); }
            return;
        };
        if flags & RST != 0 { self.tcp.remove(&ends); return; }
        match t.stage {
            Stage::Connecting => return,
            Stage::Asked => {
                if flags & (SYN | ACK) != SYN | ACK || confirms != t.unconfirmed.wrapping_add(1) { return; }
                t.expected = number.wrapping_add(1);
                t.window = word(s, 14) as u32;
                t.options(options);
                t.opened(confirms);
                t.confirm = true;
                return;
            }
            Stage::Answered => {
                if flags & SYN != 0 { t.next = t.unconfirmed; return; }   // our answer was lost
                if flags & ACK == 0 || confirms != t.unconfirmed.wrapping_add(1) { return; }
                t.opened(confirms);
            }
            Stage::Open => {}
        }
        if flags & ACK != 0 {
            let news = confirms.wrapping_sub(t.unconfirmed);
            if news <= t.next.wrapping_sub(t.unconfirmed) {
                if news > 0 {
                    let bytes = (news as usize).min(t.to_mac.len());
                    t.to_mac.drain(..bytes);
                    if news as usize > bytes { t.end_confirmed = true; }
                    (t.unconfirmed, t.since, t.tries) = (confirms, Instant::now(), 0);
                }
                t.window = (word(s, 14) as u32) << t.scale;
            }
        }
        let known = t.expected.wrapping_sub(number) as usize;
        if !data.is_empty() || known != 0 { t.confirm = true; }
        let mut whole = known <= data.len();
        if known < data.len() && !t.mac_ended {
            let part = &data[known..];
            let part = &part[..part.len().min(BUFFER - t.to_host.len())];
            whole = known + part.len() == data.len();
            t.to_host.extend(part);
            t.expected = t.expected.wrapping_add(part.len() as u32);
        }
        if flags & FIN != 0 && whole && !t.mac_ended { (t.mac_ended, t.confirm, t.expected) = (true, true, t.expected.wrapping_add(1)); }
    }

    fn refuse(&mut self, ends: Ends, number: u32, confirms: u32) { self.send(ends, number, confirms, RST | ACK, 0, &[], &[], &[]); }

    #[allow(clippy::too_many_arguments)]
    fn send(&mut self, (port, ip, from): Ends, number: u32, confirms: u32, flags: u8, window: u16, options: &[u8], a: &[u8], b: &[u8]) -> bool {
        let mut h = [0u8; 32];
        let head = 20 + options.len();
        h[0..2].copy_from_slice(&from.to_be_bytes());
        h[2..4].copy_from_slice(&port.to_be_bytes());
        h[4..8].copy_from_slice(&number.to_be_bytes());
        h[8..12].copy_from_slice(&confirms.to_be_bytes());
        h[12..14].copy_from_slice(&[(head as u8 / 4) << 4, flags]);
        h[14..16].copy_from_slice(&window.to_be_bytes());
        h[20..head].copy_from_slice(options);
        let pseudo = sum(sum(sum(TCP as u64 + (head + a.len() + b.len()) as u64, &ip.octets()), &MAC_IP.octets()), &h[..head]);
        // The second part continues where the first ends, which may be in the middle of a word.
        let rest = sum(0, b);
        let mut folded = rest;
        while folded >> 16 != 0 { folded = (folded & 0xffff) + (folded >> 16); }
        let c = checksum(sum(pseudo, a) + if a.len() % 2 == 1 { (folded as u16).swap_bytes() as u64 } else { folded });
        h[16..18].copy_from_slice(&c);
        self.packet(TCP, ip, &[&h[..head], a, b])
    }

    /// Moves a connection's data on. False: it is over.
    fn pump(&mut self, ends: Ends, t: &mut Tcp) -> bool {
        const LONGEST: [u8; 8] = [2, 4, 0x05, 0xb4, 3, 3, SCALE, 0];   // 1460 bytes a packet
        let waited = t.since.elapsed();
        let patience = Duration::from_millis(300 << t.tries.min(5));
        if t.stage == Stage::Connecting {
            if t.can_write {
                if let Ok(Some(_)) | Err(_) = t.socket.take_error() { self.refuse(ends, 0, t.expected); return false; }
                (t.stage, t.since) = (Stage::Answered, Instant::now());
            } else if waited > Duration::from_secs(60) { self.refuse(ends, 0, t.expected); return false; } else { return true; }
        }
        if t.stage != Stage::Open {
            // Twice as patient each time; SSH's own patience is shorter than all of it.
            if t.next != t.unconfirmed && waited > patience { (t.next, t.since, t.tries) = (t.unconfirmed, Instant::now(), t.tries + 1); }
            if t.tries > 8 { return false; }
            if t.next == t.unconfirmed {
                let (flags, confirms) = if t.stage == Stage::Asked { (SYN, 0) } else { (SYN | ACK, t.expected) };
                if self.send(ends, t.unconfirmed, confirms, flags, 0xffff, &LONGEST, &[], &[]) { t.next = t.unconfirmed.wrapping_add(1); }
            }
            return true;
        }

        // To the other end.
        while t.can_write && !t.to_host.is_empty() {
            match t.socket.write(t.to_host.as_slices().0) {
                Ok(n) => { t.to_host.drain(..n); }
                Err(e) if later(&e) => t.can_write = false,
                Err(_) => { self.refuse(ends, t.next, t.expected); return false; }
            }
        }
        if t.mac_ended && t.to_host.is_empty() && !t.shut { let _ = t.socket.shutdown(Shutdown::Write); t.shut = true; }

        // From it.
        let mut buffer = [0u8; 65536];
        while t.can_read && !t.host_ended && t.to_mac.len() < BUFFER {
            match t.socket.read(&mut buffer) {
                Ok(0) => t.host_ended = true,
                Ok(n) => t.to_mac.extend(&buffer[..n]),
                Err(e) if later(&e) => t.can_read = false,
                Err(_) => { self.refuse(ends, t.next, t.expected); return false; }
            }
        }

        let window = ((BUFFER - t.to_host.len()) >> SCALE).min(0xffff) as u32;
        // The Mac hears of new room only when there is much more of it.
        if t.offered < 0x4000 && window >= t.offered + 0x4000 { t.confirm = true; }
        let mut flying = t.next.wrapping_sub(t.unconfirmed);
        if flying > 0 && waited > patience {
            if t.tries > 10 { return false; }
            (t.next, t.since, t.tries, t.end_sent, flying) = (t.unconfirmed, Instant::now(), t.tries + 1, t.end_confirmed, 0);
        }
        loop {
            let waiting = t.to_mac.len() - (flying as usize).min(t.to_mac.len());
            let mut n = waiting.min(t.longest).min(t.window.saturating_sub(flying) as usize);
            // A full Mac is asked now and then whether it has room.
            if n == 0 && waiting > 0 && flying == 0 && waited > patience { (n, t.tries) = (1, t.tries.min(4) + 1); }
            if n == 0 || n < waiting.min(t.longest) && flying > 0 { break; }
            let (a, b) = t.to_mac.as_slices();
            let from = flying as usize;
            let (a, b) = if from >= a.len() { (&b[from - a.len()..from - a.len() + n], &[][..]) } else { let first = n.min(a.len() - from); (&a[from..from + first], &b[..n - first]) };
            if !self.send(ends, t.next, t.expected, if n == waiting { ACK | PSH } else { ACK }, window as u16, &[], a, b) { return true; }
            if flying == 0 { t.since = Instant::now(); }
            t.next = t.next.wrapping_add(n as u32);
            flying += n as u32;
            (t.confirm, t.offered) = (false, window);
        }
        if t.host_ended && !t.end_sent && flying as usize == t.to_mac.len() {
            if !self.send(ends, t.next, t.expected, FIN | ACK, window as u16, &[], &[], &[]) { return true; }
            if flying == 0 { t.since = Instant::now(); }
            t.next = t.next.wrapping_add(1);
            (t.end_sent, t.confirm, t.offered) = (true, false, window);
        }
        if t.confirm && self.send(ends, t.next, t.expected, ACK, window as u16, &[], &[], &[]) { (t.confirm, t.offered) = (false, window); }
        !(t.end_confirmed && t.shut && !t.confirm)
    }
}

impl Tcp {
    fn new(socket: TcpStream, stage: Stage) -> Tcp {
        let first = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u32);
        Tcp { socket, stage, since: Instant::now(), tries: 0, to_mac: VecDeque::new(), unconfirmed: first, next: first, window: 0, scale: 0, longest: 536, to_host: VecDeque::new(), expected: 0, offered: 0, confirm: false,
            host_ended: false, end_sent: false, end_confirmed: false, mac_ended: false, shut: false, can_read: false, can_write: false }
    }

    fn opened(&mut self, confirms: u32) { (self.stage, self.unconfirmed, self.next, self.since, self.tries, self.can_read, self.can_write) = (Stage::Open, confirms, confirms, Instant::now(), 0, true, true); }

    /// What the Mac says when it connects.
    fn options(&mut self, mut o: &[u8]) {
        while let [kind, rest @ ..] = o {
            if *kind == 0 { break; }
            if *kind == 1 { o = rest; continue; }
            let Some(&len) = rest.first() else { break };
            if len < 2 || len as usize > o.len() { break; }
            match (*kind, len) { (2, 4) => self.longest = (word(o, 2) as usize).clamp(64, 1460), (3, 3) => self.scale = o[2].min(14), _ => {} }
            o = &o[len as usize..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_like_the_internet() {
        // The example of RFC 1071, and a packet in two parts of odd length.
        assert_eq!(checksum(sum(0, &[0, 1, 0xf2, 3, 0xf4, 0xf5, 0xf6, 0xf7])), [0x22, 0x0d]);
        let whole = checksum(sum(0, b"abcdefg"));
        let mut rest = sum(0, b"defg");
        while rest >> 16 != 0 { rest = (rest & 0xffff) + (rest >> 16); }
        assert_eq!(checksum(sum(0, b"abc") + (rest as u16).swap_bytes() as u64), whole);
    }

    #[test]
    fn reads_what_the_mac_wants() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut t = Tcp::new(connect_to(listener.local_addr().unwrap()).unwrap(), Stage::Connecting);
        t.options(&[2, 4, 5, 0xb4, 1, 3, 3, 6, 4, 2, 0, 0]);
        assert_eq!((t.longest, t.scale), (1460, 6));
        t.options(&[2, 40]);
        assert!(name_server().is_none_or(|s| s.port() == 53));
    }
}
