//! 局域网直连、设备认证和键鼠传输。套接字读写只在工作线程执行。
use super::{
    Packet, clipboard,
    identity::{Code, Computer, Key, LOCAL, RATES},
    input,
    layout::{self, Desktop},
};
use crate::{Result, settings::data::Data};
use socket2::{Domain, Socket, Type};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpStream},
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
    Networking::WinSock::{AF_INET, IpDadStatePreferred},
};

const PORT: u16 = 39421;
const HEARTBEAT: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub ip: Ipv4Addr,
    pub expected: Option<Key>,
    pub pair_only: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Lan {
    ip: Ipv4Addr,
    prefix: u8,
    index: u32,
}

impl Lan {
    fn allows(self, peer: Ipv4Addr) -> bool {
        if !peer.is_private() || peer == self.ip || !(1..=30).contains(&self.prefix) {
            return false;
        }
        let mask = u32::MAX << (32 - self.prefix);
        let addr = peer.to_bits();
        addr & mask == self.ip.to_bits() & mask && addr & !mask != 0 && addr & !mask != !mask
    }
}

fn interfaces() -> Vec<Lan> {
    let mut table = null_mut();
    let mut lans = vec![];
    unsafe {
        if GetUnicastIpAddressTable(AF_INET, &mut table) != 0 {
            return lans;
        }
        let rows = std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        );
        for row in rows {
            let ip = Ipv4Addr::from(row.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
            if !ip.is_private() || row.SkipAsSource || row.DadState != IpDadStatePreferred {
                continue;
            }
            let mut nic = MIB_IF_ROW2 {
                InterfaceIndex: row.InterfaceIndex,
                ..Default::default()
            };
            // InterfaceAndOperStatusFlags 的最低位是 HardwareInterface。
            if GetIfEntry2(&mut nic) == 0
                && nic.OperStatus == IfOperStatusUp
                && matches!(nic.Type, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
                && nic.InterfaceAndOperStatusFlags._bitfield & 1 != 0
            {
                lans.push(Lan {
                    ip,
                    prefix: row.OnLinkPrefixLength,
                    index: row.InterfaceIndex,
                });
            }
        }
        FreeMibTable(table.cast());
    }
    lans
}

fn route(peer: Ipv4Addr) -> Result<Lan> {
    let lans = interfaces();
    if lans.iter().any(|l| l.ip == peer) || !lans.iter().any(|l| l.allows(peer)) {
        return Err("请输入同一局域网内另一台电脑的私有 IPv4 地址".into());
    }
    let mut best = MIB_IPFORWARDROW::default();
    unsafe {
        if GetBestRoute(u32::from_ne_bytes(peer.octets()), 0, &mut best) == 0
            && best.Anonymous1.ForwardType == MIB_IPROUTE_TYPE_DIRECT
            && let Some(lan) = lans
                .into_iter()
                .find(|l| l.index == best.dwForwardIfIndex && l.allows(peer))
        {
            return Ok(lan);
        }
    }
    Err("只允许同一以太网或 Wi-Fi 直连网段，不能经过网关或隧道".into())
}

fn connect(
    peer: Option<Ipv4Addr>,
    rx: &Receiver<Packet>,
    post: &mpsc::Sender<Notice>,
) -> Result<TcpStream> {
    let bind = |ip, port| -> Result<Socket> {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        socket.set_ttl_v4(1)?;
        socket.bind(&SocketAddrV4::new(ip, port).into())?;
        Ok(socket)
    };
    if let Some(ip) = peer {
        let socket = bind(route(ip)?.ip, 0)?;
        socket.connect_timeout(&SocketAddrV4::new(ip, PORT).into(), Duration::from_secs(3))?;
        return Ok(socket.into());
    }
    // 逐个绑定物理接口上的私网地址，绝不监听通配地址。
    // 软件随系统启动时，网卡可能尚未就绪。接收开关关闭会唤醒等待。
    let mut listeners = Vec::new();
    let mut refresh = Instant::now();
    loop {
        if Instant::now() >= refresh {
            let lans = interfaces();
            if !lans.iter().eq(listeners.iter().map(|(lan, _)| lan)) {
                listeners.clear();
                for lan in lans {
                    let socket = bind(lan.ip, PORT)?;
                    socket.listen(2)?;
                    socket.set_nonblocking(true)?;
                    listeners.push((lan, socket));
                }
                post.send(Notice::Listening(
                    listeners
                        .iter()
                        .map(|(lan, _)| lan.ip.to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ))?;
            }
            refresh = Instant::now() + Duration::from_secs(3);
        }
        for (lan, socket) in &listeners {
            match socket.accept() {
                Ok((client, addr))
                    if addr.as_socket_ipv4().is_some_and(|a| {
                        lan.allows(*a.ip()) && route(*a.ip()).ok() == Some(*lan)
                    }) =>
                {
                    client.set_nonblocking(false)?;
                    client.set_ttl_v4(1)?;
                    return Ok(client.into());
                }
                Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e.into()),
                _ => {}
            }
        }
        if !matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ) {
            return Err("已关闭接收".into());
        }
    }
}

struct Channel {
    tcp: TcpStream,
    noise: snow::TransportState,
    screen_lock: bool,
    clipboard: bool,
}

// 套接字超时只约束一次 read。分段到达的消息也须在同一限时内收齐。
fn read_frame(tcp: &mut TcpStream, mut buf: &mut [u8], timeout: Duration) -> Result<()> {
    let start = Instant::now();
    while !buf.is_empty() {
        let n = tcp.read(buf)?;
        if n == 0 {
            return Err("对方已断开连接".into());
        }
        if start.elapsed() > timeout {
            return Err("连接超时".into());
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

impl Channel {
    fn handshake(
        tcp: &mut TcpStream,
        sender: bool,
        builder: snow::Builder<'_>,
        sizes: &[usize],
    ) -> Result<(snow::TransportState, Key)> {
        let mut hs = if sender {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut buf = [0; 96];
        for &size in sizes {
            if hs.is_my_turn() {
                let n = hs.write_message(&[], &mut buf)?;
                tcp.write_all(&buf[..n])?;
            } else {
                read_frame(tcp, &mut buf[..size], Duration::from_secs(3))?;
                hs.read_message(&buf[..size], &mut [])?;
            }
        }
        let binding = hs.get_handshake_hash().try_into()?;
        Ok((hs.into_transport_mode()?, binding))
    }

    fn open(mut tcp: TcpStream, sender: bool, secret: &Key) -> Result<(Self, Key, Key)> {
        tcp.set_nodelay(true)?;
        tcp.set_write_timeout(Some(TIMEOUT))?;
        tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        let builder = snow::Builder::new("Noise_XX_25519_ChaChaPoly_SHA256".parse()?)
            .prologue(b"ZhuoQue KVM 3")?
            .local_private_key(secret)?;
        let (noise, binding) = Self::handshake(&mut tcp, sender, builder, &[32, 96, 64])?;
        let key = noise
            .get_remote_static()
            .ok_or("缺少对端公钥")?
            .try_into()?;
        Ok((
            Self {
                tcp,
                noise,
                screen_lock: false,
                clipboard: false,
            },
            key,
            binding,
        ))
    }

    // 初次连接用 SPAKE2 协商一次性密钥，再由 Noise 双向确认并绑定刚才的 XX 握手。
    // 临时码不进入网络报文。任何一次失败都必须使用另一枚新码。
    fn pair(&mut self, sender: bool, code: Code, binding: &Key) -> Result<()> {
        use spake2::{Ed25519Group, Identity, Password, Spake2};
        let password = Password::new(code);
        let a = Identity::new(binding);
        let b = Identity::new(b"ZhuoQue KVM receiver");
        let (state, msg) = if sender {
            Spake2::<Ed25519Group>::start_a(&password, &a, &b)
        } else {
            Spake2::<Ed25519Group>::start_b(&password, &a, &b)
        };
        let mut frame = [0; 49];
        let mut peer = [0; 33];
        self.noise.write_message(&msg, &mut frame)?;
        self.tcp.write_all(&frame)?;
        read_frame(&mut self.tcp, &mut frame, Duration::from_secs(3))?;
        self.noise.read_message(&frame, &mut peer)?;
        let shared = zeroize::Zeroizing::new(state.finish(&peer).map_err(|_| "密钥验证失败")?);
        let builder = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse()?)
            .prologue(binding)?
            .psk(0, shared.as_slice().try_into()?)?;
        self.noise = Self::handshake(&mut self.tcp, sender, builder, &[48, 48])?.0;
        Ok(())
    }

    fn authorize(
        &mut self,
        sender: bool,
        trusted: bool,
        binding: &Key,
        rx: &Receiver<Packet>,
        post: &mpsc::Sender<Notice>,
    ) -> Result<bool> {
        self.send(Packet::Known(trusted))?;
        let reply = self.read()?;
        let other = match reply {
            Packet::Known(known) => known,
            Packet::Confirm if sender => true,
            _ => return Err("身份验证失败".into()),
        };
        let new = !other || !trusted;
        if new {
            if !sender && self.wait()? != Packet::Pair {
                return Err("已取消配对".into());
            }
            let code = prompt(&self.tcp, Notice::Code, rx, post)?;
            if sender {
                self.send(Packet::Pair)?;
            }
            self.pair(sender, code, binding)
                .map_err(|_| "配对密钥验证失败，请使用新密钥重试")?;
        } else if reply != Packet::Confirm {
            return Ok(false);
        }
        if sender {
            post.send(Notice::Waiting)?;
            if self.wait()? != Packet::Approved {
                return Err("对方未授权".into());
            }
        } else {
            prompt(&self.tcp, Notice::Approve, rx, post)?;
            self.send(Packet::Approved)?;
        }
        Ok(new)
    }

    fn wait(&mut self) -> Result<Packet> {
        let timeout = Duration::from_secs(65);
        self.tcp.set_read_timeout(Some(timeout))?;
        let p = self.read_block::<64, Packet>(timeout)?;
        self.tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        Ok(p)
    }

    fn screens(&mut self, local: &Desktop) -> Result<Desktop> {
        for &(x, y, w, h) in &local.screens {
            self.send(Packet::Screen(x, y, w, h))?;
        }
        self.send(Packet::Ready(local.size.0, local.size.1))?;
        let mut screens = vec![];
        loop {
            match self.read()? {
                Packet::Screen(x, y, w, h) if screens.len() < layout::LIMIT => {
                    screens.push((x, y, w, h))
                }
                Packet::Ready(w, h) => return Desktop::new((w, h), screens),
                _ => return Err("对端屏幕布局无效".into()),
            }
        }
    }

    // 设备信息只在认证完成后交换一次，沿用同样的定长加密帧。热路径仍使用 64 字节。
    fn computer(&mut self, local: &Computer, pair_only: bool) -> Result<(Computer, bool)> {
        // 能力只随设备信息交换，不写入配对记录。旧控制端只接受原样的心跳应答。
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Info<T> {
            #[serde(flatten)]
            computer: T,
            #[serde(default)]
            screen_lock: bool,
            #[serde(default)]
            clipboard: bool,
            #[serde(default)]
            pair_only: bool,
        }
        local.validate()?;
        self.send_block::<512>(&Info {
            computer: local,
            screen_lock: true,
            clipboard: true,
            pair_only,
        })?;
        let remote: Info<Computer> = self.read_block::<512, _>(Duration::from_secs(3))?;
        remote.computer.validate()?;
        self.screen_lock = remote.screen_lock;
        self.clipboard = remote.clipboard;
        // 仅添加需等被控端保存授权，旧版本发来的屏幕信息不能视为确认。
        if pair_only && self.read()? != Packet::Paired {
            return Err("被控端不支持仅添加，请更新后重试".into());
        }
        Ok((remote.computer, pair_only || remote.pair_only))
    }

    // 只在双方都支持时开启独立数据通道。一次性凭据只在已授权的主通道内交换。
    fn open_clipboard(&mut self, sender: bool) -> Result<Arc<clipboard::Peer>> {
        let local = self.tcp.local_addr()?.ip();
        let peer = self.tcp.peer_addr()?.ip();
        let timeout = Duration::from_millis(1200);
        let mut secret = zeroize::Zeroizing::new([0u8; 32]);
        let mut tcp = if sender {
            let (port, key): (u16, Key) = self.read_block::<256, _>(Duration::from_secs(3))?;
            *secret = key;
            if port == 0 {
                return Err("剪贴板端口不可用".into());
            }
            let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
            socket.set_ttl_v4(1)?;
            socket.bind(&std::net::SocketAddr::new(local, 0).into())?;
            socket.connect_timeout(&std::net::SocketAddr::new(peer, port).into(), timeout)?;
            TcpStream::from(socket)
        } else {
            let listener = std::net::TcpListener::bind((local, 0)).and_then(|l| {
                l.set_nonblocking(true)?;
                Ok(l)
            });
            getrandom::fill(secret.as_mut())?;
            let port = listener
                .as_ref()
                .ok()
                .and_then(|l| l.local_addr().ok())
                .map_or(0, |a| a.port());
            self.send_block::<256>(&(port, &*secret))?;
            let listener = listener?;
            let start = Instant::now();
            loop {
                if start.elapsed() > timeout {
                    return Err("剪贴板连接超时".into());
                }
                match listener.accept() {
                    Ok((socket, address)) if address.ip() == peer => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => return Err(e.into()),
                    _ => {}
                }
            }
        };
        tcp.set_nonblocking(false)?;
        tcp.set_ttl(1)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(timeout))?;
        tcp.set_write_timeout(Some(timeout))?;
        let builder = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse()?)
            .prologue(b"ZhuoQue KVM clipboard 1")?
            .psk(0, &secret)?;
        let (noise, _) = Self::handshake(&mut tcp, sender, builder, &[48, 48])?;
        tcp.set_read_timeout(None)?;
        Ok(clipboard::Peer::new(tcp, noise))
    }

    fn send_block<const N: usize>(&mut self, value: &impl serde::Serialize) -> Result<()> {
        let mut data = [b' '; N];
        serde_json::to_writer(&mut data[..N - 16], value)?;
        let mut frame = [0; N];
        self.noise.write_message(&data[..N - 16], &mut frame)?;
        self.tcp.write_all(&frame)?;
        Ok(())
    }

    fn read_block<const N: usize, T: serde::de::DeserializeOwned>(
        &mut self,
        timeout: Duration,
    ) -> Result<T> {
        let mut frame = [0; N];
        read_frame(&mut self.tcp, &mut frame, timeout)?;
        let mut data = [0; N];
        let n = self.noise.read_message(&frame, &mut data)?;
        serde_json::from_slice(&data[..n]).map_err(|_| "收到无效的连接数据".into())
    }

    fn send(&mut self, packet: Packet) -> Result<()> {
        self.send_block::<64>(&packet)
    }

    fn read(&mut self) -> Result<Packet> {
        self.read_block::<64, _>(TIMEOUT)
    }

    fn forward(
        &mut self,
        rx: &Receiver<Packet>,
        live: &Live,
        post: &mpsc::Sender<Notice>,
        interval: Duration,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut latency = Latency::default();
        let mut ping = Instant::now();
        let mut next = ping;
        let mut motion = None;
        let mut sent_keys = 0;
        loop {
            let now = Instant::now();
            if now >= ping {
                check()?;
                let current = live.grade.load(Ordering::Relaxed);
                let pulse = Packet::Ping(current);
                let sent = Instant::now();
                self.send(pulse)?;
                match self.read()? {
                    Packet::Leave => post.send(Notice::Blocked)?,
                    Packet::Hold if self.screen_lock => live.locked.store(true, Ordering::Relaxed),
                    p if p == pulse => live.locked.store(false, Ordering::Relaxed),
                    _ => return Err("应答无效".into()),
                }
                // 只确认本次心跳之前已发出的按键，不能放行仍在队列中的新快捷键。
                if sent_keys != 0 {
                    live.pending.fetch_sub(sent_keys, Ordering::Release);
                    sent_keys = 0;
                }
                live.grade
                    .store(latency.sample(sent.elapsed(), current), Ordering::Relaxed);
                ping = now + HEARTBEAT;
            }
            // 位置是绝对坐标，只保留最新位置。按钮和按键之前必须先送达指针。
            let until = if motion.is_some() {
                next.min(ping)
            } else {
                ping
            };
            let event = match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Packet::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Ok(p @ Packet::Move(..)) => {
                    motion = Some(p);
                    None
                }
                Ok(p) => Some(p),
                Err(RecvTimeoutError::Timeout) => None,
            };
            if (event.is_some() || Instant::now() >= next)
                && let Some(p) = motion.take()
            {
                self.send(p)?;
                next = Instant::now() + interval;
            }
            if let Some(p) = event {
                if input::shortcut_press(p) {
                    // 首次按下后提前确认，普通输入无需等待整次心跳。连续按键共用一次确认。
                    if sent_keys == 0 && !live.locked.load(Ordering::Relaxed) {
                        ping = Instant::now() + super::TICK;
                    }
                    sent_keys += 1;
                }
                self.send(p)?;
            }
        }
    }

    fn receive(
        &mut self,
        rx: &Receiver<Packet>,
        live: &Live,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut held = input::Held::default();
        let mut last = Instant::now();
        loop {
            let p = self.read()?;
            if !matches!(rx.try_recv(), Err(TryRecvError::Empty)) {
                return Ok(());
            }
            if last.elapsed() > TIMEOUT || !input::desktop_active() {
                return Err("输入超时或桌面已锁定".into());
            }
            held.apply(p)?;
            if matches!(p, Packet::Enter | Packet::Leave) {
                live.away.store(p == Packet::Leave, Ordering::Relaxed);
            }
            if let Packet::Ping(q @ 0..=6) = p {
                check()?;
                live.grade.store(q, Ordering::Relaxed);
                self.send(held.heartbeat(q, self.screen_lock))?;
                last = Instant::now();
            }
        }
    }
}

pub(super) enum Notice {
    Listening(String),
    Peer(Ipv4Addr, Ipv4Addr),
    Code(SyncSender<Code>),
    Waiting,
    Blocked,
    Approve(SyncSender<()>),
    Authorized(Option<(Desktop, Desktop)>, Key, Computer, Ipv4Addr, bool),
    End(String),
}

fn prompt<T>(
    tcp: &TcpStream,
    message: impl FnOnce(SyncSender<T>) -> Notice,
    rx: &Receiver<Packet>,
    post: &mpsc::Sender<Notice>,
) -> Result<T> {
    let (send, reply) = mpsc::sync_channel(1);
    post.send(message(send))?;
    tcp.set_nonblocking(true)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60)
        && matches!(rx.try_recv(), Err(TryRecvError::Empty))
    {
        match reply.recv_timeout(Duration::from_millis(100)) {
            Ok(value) => {
                tcp.set_nonblocking(false)?;
                return Ok(value);
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => match tcp.peek(&mut [0]) {
                Ok(0) => break,
                Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e.into()),
                _ => {}
            },
        }
    }
    Err("配对超时或已取消".into())
}

// 复用现有心跳，控制端测量往返延迟，下一次心跳将档位带给被控端。
#[derive(Default)]
pub(super) struct Live {
    socket: std::sync::OnceLock<TcpStream>,
    pub clipboard: std::sync::OnceLock<Arc<clipboard::Peer>>,
    responsive: AtomicBool,
    away: AtomicBool,
    locked: AtomicBool,
    pub pending: AtomicUsize,
    grade: AtomicU8,
}

#[derive(Default)]
struct Latency {
    samples: [Duration; 5],
    index: usize,
}

impl Latency {
    // 首次立即显示，此后每五次心跳取中位数。换档需跨过阈值附近的缓冲区。
    fn sample(&mut self, rtt: Duration, current: u8) -> u8 {
        let grade = |d: Duration| {
            1 + [4, 10, 20, 40, 80].partition_point(|&ms| d > Duration::from_millis(ms)) as u8
        };
        self.samples[self.index] = rtt;
        self.index = (self.index + 1) % self.samples.len();
        if current == 0 {
            return grade(rtt);
        }
        if self.index != 0 {
            return current;
        }
        self.samples.sort_unstable();
        let median = self.samples[2];
        current.clamp(grade(median - median / 6), grade(median + median / 6))
    }
}

impl Live {
    pub fn shutdown(&self) {
        if let Some(peer) = self.clipboard.get() {
            peer.close();
        }
        if let Some(socket) = self.socket.get() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn locked(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0 || self.locked.load(Ordering::Relaxed)
    }
}

fn interval(hz: u16) -> Duration {
    let hz = if RATES.contains(&hz) { hz } else { RATES[3] };
    Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(hz)))
}

pub(super) struct Link {
    pub tx: SyncSender<Packet>,
    notices: Receiver<Notice>,
    pub live: Arc<Live>,
    pub ip: Option<Ipv4Addr>,
    pub remote: Option<(Key, Desktop)>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Link {
    pub fn key(&self) -> Option<Key> {
        self.remote.as_ref().map(|r| r.0)
    }
    pub fn send(&self, packet: Packet) -> Result<()> {
        self.tx
            .try_send(packet)
            .map_err(|_| "连接中断或输入队列已满".into())
    }
    pub fn position(&self, pos: layout::Point) -> Packet {
        let (w, h) = self.remote.as_ref().unwrap().1.size;
        Packet::Move(
            super::scale(pos.0, w.into(), 65536) as u16,
            super::scale(pos.1, h.into(), 65536) as u16,
        )
    }
    pub fn grade(&self) -> i32 {
        self.live.grade.load(Ordering::Relaxed).into()
    }
    pub fn cursor_away(&self) -> bool {
        self.live.away.load(Ordering::Relaxed)
    }
    pub fn cancel_cursor_hide(&self) {
        self.live.away.store(false, Ordering::Relaxed);
    }
    pub fn poll(&self) -> Result<Option<Notice>> {
        self.live.responsive.store(true, Ordering::Relaxed);
        match self.notices.try_recv() {
            Ok(n) => Ok(Some(n)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("连接已断开".into()),
        }
    }

    pub fn start(target: Option<Target>, existing: &[Self]) -> Result<Self> {
        let pair_only = target.is_some_and(|t| t.pair_only);
        if !pair_only && existing.len() >= super::MAX_RECEIVERS {
            return Err("最多连接 4 台被控端".into());
        }
        if let Some(t) = target
            && existing
                .iter()
                .any(|l| l.ip == Some(t.ip) || t.expected.is_some() && l.key() == t.expected)
        {
            return Err("该设备已连接".into());
        }
        let sender = target.is_some();
        let (tx, rx) = mpsc::sync_channel(256);
        let (post, notices) = mpsc::channel();
        let live = Arc::new(Live::default());
        let shared = live.clone();
        let worker = thread::Builder::new().name("kvm".into()).spawn(move || {
            let run = || -> Result<()> {
                let tcp = connect(target.map(|t| t.ip), &rx, &post)?;
                let std::net::IpAddr::V4(peer) = tcp.peer_addr()?.ip() else {
                    return Err("仅支持局域网 IPv4".into());
                };
                let lan = route(peer)?;
                if target.is_some_and(|p| p.ip != peer) || tcp.local_addr()?.ip() != lan.ip {
                    return Err("局域网连接已变化".into());
                }
                // 界面还没处理首条通知时取消，也能中断正在等待授权的读操作。
                let _ = shared.socket.set(tcp.try_clone()?);
                if !matches!(rx.try_recv(), Err(TryRecvError::Empty)) {
                    return Ok(());
                }
                post.send(Notice::Peer(peer, lan.ip))?;
                let mut id = Data::load()?.kvm;
                let (mut channel, key, binding) = Channel::open(tcp, sender, &id.secret)?;
                let trusted = id.trusted(key, sender, target.and_then(|t| t.expected))?;
                let interval = interval(id.hz);
                drop(id);
                let new = channel.authorize(sender, trusted, &binding, &rx, &post)?;
                let (computer, pair_only) = channel.computer(&LOCAL, pair_only)?;
                let authorized = |desktops| -> Result<Notice> {
                    if route(peer)? != lan {
                        return Err("网络已变化，请重新连接".into());
                    }
                    Ok(Notice::Authorized(desktops, key, computer, peer, new))
                };
                if pair_only {
                    post.send(authorized(None)?)?;
                    if !sender && rx.recv_timeout(Duration::from_secs(3))? == Packet::Paired {
                        channel.send(Packet::Paired)?;
                        post.send(Notice::End("已配对".into()))?;
                    }
                    return Ok(());
                }
                let local = Desktop::local()?;
                let remote = channel.screens(&local)?;
                if channel.clipboard {
                    match channel.open_clipboard(sender) {
                        Ok(peer) => {
                            let _ = shared.clipboard.set(peer);
                        }
                        Err(_e) => debug_log!("无法建立剪贴板通道：{_e}"),
                    }
                }
                let notice = authorized(Some((local.clone(), remote)))?;
                channel.send(Packet::Start)?;
                if channel.read()? != Packet::Start {
                    return Err("对端未就绪".into());
                }
                post.send(notice)?;
                if rx.recv_timeout(Duration::from_secs(3))? != Packet::Start {
                    return Ok(());
                }
                channel.tcp.set_read_timeout(Some(TIMEOUT))?;
                // 两端都必须能随时从界面断开。路由复查放在工作线程，避开鼠标移动路径。
                let mut checked = Instant::now();
                let check = || -> Result<()> {
                    if checked.elapsed() >= TIMEOUT {
                        if !shared.responsive.swap(false, Ordering::Relaxed) || route(peer)? != lan
                        {
                            return Err("界面无响应或网络已变化，请重新配对".into());
                        }
                        if Desktop::local()? != local {
                            return Err("显示器布局已变化，请重新连接".into());
                        }
                        checked = Instant::now();
                    }
                    Ok(())
                };
                if sender {
                    channel.forward(&rx, &shared, &post, interval, check)
                } else {
                    channel.receive(&rx, &shared, check)
                }
            };
            if let Err(e) = run() {
                let _ = post.send(Notice::End(e.to_string()));
            }
            shared.shutdown();
        })?;
        Ok(Self {
            tx,
            notices,
            live,
            ip: target.map(|t| t.ip),
            remote: None,
            worker: Some(worker),
        })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.tx.try_send(Packet::Stop);
        self.live.shutdown();
        if self.ip.is_some() && self.live.socket.get().is_none() {
            // 尚在建立的 TCP 连接最多等待 3 秒，返回后即检查 Stop，避免阻塞界面。
            return;
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "tests/link.rs"]
pub(super) mod tests;
