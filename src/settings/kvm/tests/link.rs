use super::*;
use Packet::*;

#[test]
fn private_peers_must_be_on_link() {
    let lan = Lan {
        ip: Ipv4Addr::new(192, 168, 1, 100),
        prefix: 24,
        index: 1,
    };
    assert!(lan.allows(Ipv4Addr::new(192, 168, 1, 42)));
    for ip in [
        "192.168.1.100",
        "192.168.1.0",
        "192.168.1.255",
        "192.168.2.1",
        "10.0.0.1",
        "127.0.0.1",
        "169.254.1.2",
        "0.0.0.0",
        "8.8.8.8",
        "224.0.0.1",
    ] {
        assert!(!lan.allows(ip.parse().unwrap()), "{ip}");
    }
    assert!(route(Ipv4Addr::LOCALHOST).is_err());
}

// 本机回环只用于测试传输，不注入真实输入。
type Side = (Channel, super::Key, super::Key);
fn pair() -> (Side, Side) {
    pair_with(1)
}

fn pair_with(id: u8) -> (Side, Side) {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let receiver = thread::spawn(move || {
        Channel::open(listener.accept().unwrap().0, false, &[id; 32]).unwrap()
    });
    let sender = Channel::open(TcpStream::connect(addr).unwrap(), true, &[2; 32]).unwrap();
    (sender, receiver.join().unwrap())
}

#[test]
fn six_latency_grades_and_fixed_intervals() {
    assert_eq!(
        [4, 10, 20, 40, 80, 81].map(|ms| Latency::default().sample(Duration::from_millis(ms), 0)),
        [1, 2, 3, 4, 5, 6]
    );
    assert_eq!(interval(0), Duration::from_millis(2));
    for hz in RATES {
        let nanos = interval(hz).as_nanos();
        assert!(
            (nanos - 1) * u128::from(hz) < 1_000_000_000 && nanos * u128::from(hz) >= 1_000_000_000
        );
    }
}

#[test]
fn status_ignores_spikes_and_threshold_jitter() {
    let mut latency = Latency::default();
    let mut grade = 0;
    for ms in [4, 5, 3, 110, 4, 3, 5, 4, 4, 5, 100, 111, 112, 106] {
        grade = latency.sample(Duration::from_millis(ms), grade);
        assert_eq!(grade, 1);
    }
    grade = latency.sample(Duration::from_millis(99), grade);
    assert_eq!(grade, 6);
    for _ in 0..5 {
        grade = latency.sample(Duration::from_millis(1), grade);
    }
    assert_eq!(grade, 1);
}

#[test]
fn new_devices_require_code_and_local_consent() {
    let ((mut a, peer, binding), (mut b, client, other)) = pair();
    assert_eq!(binding, other);
    assert_ne!(peer, client);
    let (post, notices) = mpsc::channel();
    let (tx, rx) = mpsc::sync_channel(1);
    let (tx2, rx2) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        assert!(b.authorize(false, false, &other, &rx, &post).unwrap());
        let (remote, only) = b
            .computer(
                &Computer {
                    name: "测试设备".into(),
                    system: "Ubuntu 24.04".into(),
                },
                false,
            )
            .unwrap();
        assert_eq!(remote, *LOCAL);
        assert!(only);
        b.send(Paired).unwrap();
    });
    let (send, steps) = mpsc::channel();
    let caller = thread::spawn(move || {
        assert!(a.authorize(true, true, &binding, &rx2, &send).unwrap());
        let (remote, only) = a.computer(&LOCAL, true).unwrap();
        assert!(only);
        assert_eq!(remote.name, "测试设备");
        assert_eq!(remote.system, "Ubuntu 24.04");
        assert!(a.read().is_err());
    });
    let Notice::Code(code) = steps.recv().unwrap() else {
        panic!()
    };
    code.send(*b"6TEST9").unwrap();
    let Notice::Code(code) = notices.recv().unwrap() else {
        panic!()
    };
    code.send(*b"6TEST9").unwrap();
    let Notice::Waiting = steps.recv().unwrap() else {
        panic!()
    };
    let Notice::Approve(allow) = notices.recv().unwrap() else {
        panic!()
    };
    assert!(!caller.is_finished());
    allow.send(()).unwrap();
    server.join().unwrap();
    caller.join().unwrap();

    // 使用相同设备私钥的新连接，握手每次不同，两端均认可公钥后才免配对。
    let ((mut a, peer2, first), (mut b, client2, second)) = pair();
    assert_eq!((peer, client), (peer2, client2));
    assert_ne!(binding, first);
    let (post, notices) = mpsc::channel();
    drop((tx, tx2));
    let worker = thread::spawn(move || {
        let (_tx, rx) = mpsc::sync_channel(1);
        assert!(!b.authorize(false, true, &second, &rx, &post).unwrap());
        let (_, only) = b
            .computer(
                &Computer {
                    name: "改名".into(),
                    system: "Ubuntu 24.04".into(),
                },
                false,
            )
            .unwrap();
        assert!(!only);
        b.screens(
            &Desktop::new(
                (3840, 1080),
                vec![(0, 0, 1920, 1080), (1920, 0, 1920, 1080)],
            )
            .unwrap(),
        )
        .unwrap()
    });
    let (post, steps) = mpsc::channel();
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(!a.authorize(true, true, &first, &rx, &post).unwrap());
    let (remote, only) = a.computer(&LOCAL, false).unwrap();
    assert!(!only);
    assert_eq!(remote.name, "改名");
    assert!(notices.try_recv().is_err() && steps.try_recv().is_err());
    let local = Desktop::new((65535, 65535), vec![(0, 0, 65535, 65535)]).unwrap();
    assert_eq!(a.screens(&local).unwrap().screens.len(), 2);
    assert_eq!(worker.join().unwrap(), local);
}

#[test]
fn add_rejects_a_control_handshake_without_pairing_receipt() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    b.send_block::<512>(&*LOCAL).unwrap();
    b.send(Screen(0, 0, 800, 600)).unwrap();
    assert!(a.computer(&LOCAL, true).is_err());
}

#[test]
fn legacy_receiver_can_still_request_confirmation() {
    let ((mut a, _, first), (mut b, _, _)) = pair();
    let (post, notices) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (_tx, rx) = mpsc::sync_channel(1);
        a.authorize(true, true, &first, &rx, &post).unwrap()
    });
    assert_eq!(b.read().unwrap(), Packet::Known(true));
    b.send(Packet::Confirm).unwrap();
    assert!(matches!(notices.recv(), Ok(Notice::Waiting)));
    b.send(Packet::Approved).unwrap();
    assert!(!worker.join().unwrap());
}

#[test]
fn disconnect_invalidates_pending_consent() {
    let ((a, _, _), (b, _, _)) = pair();
    let (post, notices) = mpsc::channel();
    let (_tx, rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || prompt(&b.tcp, Notice::Approve, &rx, &post).is_err());
    let Notice::Approve(allow) = notices.recv().unwrap() else {
        panic!()
    };
    drop(a);
    assert!(worker.join().unwrap());
    assert!(allow.send(()).is_err());
}

#[test]
fn incorrect_code_never_reaches_consent() {
    let ((mut a, _, binding), (mut b, _, other)) = pair();
    let server = thread::spawn(move || b.pair(false, *b"TEST88", &other).is_err());
    assert!(a.pair(true, *b"TEST99", &binding).is_err());
    assert!(server.join().unwrap());
}

#[test]
fn cannot_enter_before_authentication() {
    let ((mut a, _, _), (mut b, _, other)) = pair();
    let (_tx, rx) = mpsc::sync_channel(1);
    let (post, notices) = mpsc::channel();
    a.send(Enter).unwrap();
    assert!(b.authorize(false, true, &other, &rx, &post).is_err());
    assert!(notices.try_recv().is_err());
}

#[test]
fn screen_lock_follows_nested_actions_and_falls_back_for_legacy_peers() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    let receiver = thread::spawn(move || b.computer(&LOCAL, false).unwrap());
    a.computer(&LOCAL, false).unwrap();
    receiver.join().unwrap();
    assert!(a.screen_lock && a.clipboard);
    let mut held = input::Held::default();
    use super::super::{RECEIVING, ScreenLock};
    assert!(ScreenLock::acquire().is_none());
    RECEIVING.set(true);
    use crate::settings::input::Selection;
    let capture = Selection::begin();
    assert_eq!(held.heartbeat(2, a.screen_lock), Ping(2));
    held.apply(Enter).unwrap();
    assert_eq!(held.heartbeat(3, a.screen_lock), Hold);
    assert_eq!(held.heartbeat(3, false), Ping(3));
    let ocr = Selection::begin();
    drop(capture);
    assert_eq!(held.heartbeat(3, a.screen_lock), Hold);
    drop(ocr);
    assert_eq!(held.heartbeat(4, a.screen_lock), Ping(4));
    RECEIVING.set(false);

    let ((mut a, _, _), (mut b, _, _)) = pair();
    b.send_block::<512>(&*LOCAL).unwrap();
    a.computer(&LOCAL, false).unwrap();
    assert!(!a.screen_lock && !a.clipboard);
    let info: Computer = b.read_block::<512, _>(TIMEOUT).unwrap();
    assert_eq!(info, *LOCAL);
}

#[test]
fn movement_is_flushed_before_clicks_and_link_loss_stops_forwarding() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    a.screen_lock = true;
    let actions = [
        Enter,
        Move(1, 2),
        Move(3, 4),
        Button(0, true),
        Button(0, false),
        Key(0xe05b, true),
        Key(0xe05b, false),
        Key(0x38, true),
        Key(0x0f, true),
        Key(0x0f, false),
        Key(0x38, false),
        Key(0x1d, true),
        Key(0x39, true),
        Key(0x39, false),
        Key(0x1d, false),
        Leave,
        Enter,
        Move(5, 6),
        Leave,
    ];
    let (tx, rx) = mpsc::sync_channel(actions.len());
    let live = Arc::new(Live::default());
    for p in actions {
        if input::shortcut_press(p) {
            live.pending.fetch_add(1, Ordering::Relaxed);
        }
        tx.send(p).unwrap();
    }
    let (post, notices) = mpsc::channel();
    let status = live.clone();
    let worker = thread::spawn(move || {
        a.forward(&rx, &status, &post, interval(500), || Ok(()))
            .is_err()
    });
    assert_eq!(b.read().unwrap(), Ping(0));
    b.send(Ping(0)).unwrap();
    for p in actions {
        assert_eq!(b.read().unwrap(), p);
    }
    assert!(matches!(b.read().unwrap(), Ping(1..=6)));
    assert_ne!(live.pending.load(Ordering::Acquire), 0);
    b.send(Hold).unwrap();
    let pulse = b.read().unwrap();
    assert_eq!(live.pending.load(Ordering::Acquire), 0);
    assert!(live.locked.load(Ordering::Relaxed));
    b.send(pulse).unwrap();
    assert!(matches!(b.read().unwrap(), Ping(1..=6)));
    assert!(!live.locked.load(Ordering::Relaxed));
    b.send(Leave).unwrap();
    assert!(matches!(notices.recv_timeout(TIMEOUT), Ok(Notice::Blocked)));
    drop(b);
    assert!(worker.join().unwrap());
}

// 在回环端只回送心跳，记录各自解密后的输入，避免注册全局钩子或操作真实桌面。
pub(in crate::settings::kvm) fn loopback(id: u8) -> (Link, Receiver<Packet>) {
    let ((mut a, key, _), (mut b, _, _)) = pair_with(id);
    let w = 100 * u16::from(id);
    let (tx, rx) = mpsc::sync_channel(16);
    let (post, notices) = mpsc::channel();
    let (send, events) = mpsc::channel();
    let live = Arc::new(Live::default());
    live.socket.set(a.tcp.try_clone().unwrap()).unwrap();
    let shared = live.clone();
    let worker = thread::spawn(move || {
        let _ = a.forward(&rx, &shared, &post, interval(500), || Ok(()));
    });
    thread::spawn(move || {
        while let Ok(p) = b.read() {
            if matches!(p, Ping(_)) {
                if b.send(p).is_err() {
                    break;
                }
            } else if send.send(p).is_err() {
                break;
            }
        }
    });
    (
        Link {
            tx,
            notices,
            live,
            worker: Some(worker),
            ip: Some(Ipv4Addr::new(127, 0, 0, id)),
            remote: Some((key, Desktop::new((w, 100), vec![(0, 0, w, 100)]).unwrap())),
        },
        events,
    )
}

pub(in crate::settings::kvm) fn clipboard_pair() -> (Arc<clipboard::Peer>, Arc<clipboard::Peer>) {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    let receiver = thread::spawn(move || {
        let peer = b.open_clipboard(false).unwrap();
        b.send(Ping(2)).unwrap();
        peer
    });
    let peer = a.open_clipboard(true).unwrap();
    assert_eq!(a.read().unwrap(), Ping(2));
    (peer, receiver.join().unwrap())
}
