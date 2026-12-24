use super::*;

#[test]
fn system_keys_use_supported_physical_codes() {
    for vk in (VK_F1..=VK_F24).chain(SHORTCUT_KEYS.map(|(vk, _)| vk)) {
        let scan = system_scan(vk).unwrap();
        assert!(supported(scan));
        let down = event(Packet::Key(scan, true)).unwrap();
        let up = event(Packet::Key(scan, false)).unwrap();
        unsafe {
            if !(VK_F1..=VK_F24).contains(&vk) {
                assert_eq!(down.Anonymous.ki.wVk, vk);
                assert_eq!(down.Anonymous.ki.dwFlags & KEYEVENTF_SCANCODE, 0);
            }
            assert_eq!(down.Anonymous.ki.wScan, scan & 255);
            assert_eq!(
                down.Anonymous.ki.dwFlags & KEYEVENTF_EXTENDEDKEY != 0,
                scan > 255
            );
            assert_eq!(
                down.Anonymous.ki.dwFlags | KEYEVENTF_KEYUP,
                up.Anonymous.ki.dwFlags
            );
        }
    }
    assert_eq!(system_scan(VK_F12), Some(0x58));
    assert_eq!(system_scan(VK_LWIN), Some(0xe05b));
    assert_eq!(system_scan(VK_TAB), Some(0x0f));
    assert_eq!(system_scan(VK_MENU), system_scan(VK_LMENU));
    assert!(supported(1));
    assert!(system_scan(VK_Q).is_none());
}

#[test]
fn system_chords_use_one_ordered_path() -> Result<()> {
    use Packet::*;
    let mut held = Held::default();
    held.handle(Enter, |_| unreachable!())?;
    let (tx, rx) = mpsc::sync_channel(1);
    let route = Route {
        bar: 2,
        tx,
        live: Arc::default(),
        held: Cell::default(),
    };
    for (modifier, key) in [
        (VK_LMENU, VK_TAB),
        (VK_RMENU, VK_TAB),
        (VK_LCONTROL, VK_SPACE),
        (VK_RCONTROL, VK_SPACE),
        (VK_LWIN, VK_TAB),
        (VK_RWIN, VK_SPACE),
    ] {
        let mut emitted = Vec::new();
        let chord = [
            (modifier, true),
            (key, true),
            (key, false),
            (modifier, false),
        ];
        for (vk, down) in chord {
            let mut event = KBDLLHOOKSTRUCT {
                vkCode: vk.into(),
                flags: if down { 0 } else { LLKHF_UP },
                ..Default::default()
            };
            route.handle(&event);
            held.handle(rx.try_recv()?, |e| {
                let k = unsafe { e.Anonymous.ki };
                emitted.push((k.wVk, k.dwFlags & KEYEVENTF_KEYUP == 0));
                true
            })?;
            event.flags |= LLKHF_INJECTED;
            route.handle(&event);
            assert!(rx.try_recv().is_err());
        }
        assert_eq!(emitted, chord);
        assert_eq!(route.held.get(), 0);
        assert!(held.releases.is_empty());
    }
    held.handle(Leave, |_| unreachable!())
}

#[test]
fn first_win_and_mixed_chords_follow_enter_and_position() -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(3);
    let route = Route {
        bar: 0,
        tx,
        live: Arc::default(),
        held: Cell::default(),
    };
    let first = Packet::Move(65535, 320);
    route.start(first)?;
    for (vk, code, flags, expected) in [
        (VK_LWIN, 0x5b, LLKHF_EXTENDED, 0xe05b),
        (VK_LWIN, 0x5b, LLKHF_EXTENDED | LLKHF_UP, 0xe05b),
        (VK_LCONTROL, 0x1d, 0, 0x1d),
        (VK_C, 0x2e, 0, 0x2e),
        (VK_C, 0x2e, LLKHF_UP, 0x2e),
        (VK_LCONTROL, 0x1d, LLKHF_UP, 0x1d),
        (VK_LEFT, 0x4b, LLKHF_EXTENDED, 0xe04b),
        (VK_LEFT, 0x4b, LLKHF_EXTENDED | LLKHF_UP, 0xe04b),
    ] {
        let event = KBDLLHOOKSTRUCT {
            vkCode: vk.into(),
            scanCode: code,
            flags,
            ..Default::default()
        };
        route.handle(&event);
        if vk == VK_LWIN && flags == LLKHF_EXTENDED {
            assert_eq!(route.live.pending.load(Ordering::Relaxed), 0);
            assert_eq!(rx.try_recv()?, Packet::Enter);
            assert_eq!(rx.try_recv()?, first);
        }
        assert_eq!(rx.try_recv()?, Packet::Key(expected, flags & LLKHF_UP == 0));
    }
    assert_eq!(route.held.get(), 0);
    assert_eq!(route.live.pending.load(Ordering::Relaxed), 2); // 仅 C 和方向键的按下。
    Ok(())
}

#[test]
fn shell_switch_releases_keys_without_disconnecting_or_replaying_input() -> Result<()> {
    use Packet::*;
    for vk in [VK_LWIN, VK_LMENU] {
        let scan = system_scan(vk).unwrap();
        let mut held = Held::default();
        held.handle(Enter, |_| unreachable!())?;
        held.handle(Key(scan, true), |_| true)?;
        if vk == VK_LMENU {
            held.handle(Key(0x0f, true), |_| true)?;
        }
        let up = if vk == VK_LMENU { 0x0f } else { scan };
        held.handle(Key(up, false), |_| false)?;
        held.handle(Move(40, 45), |_| false)?;
        held.handle(Button(0, true), |_| false)?;
        let mut released = vec![];
        held.handle(Ping(3), |input| {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let k = unsafe { input.Anonymous.ki };
            assert_ne!(k.dwFlags & KEYEVENTF_KEYUP, 0);
            released.push(k.wVk);
            true
        })?;
        assert_eq!(held.heartbeat(3, false), Ping(3));
        assert_eq!(
            released,
            if vk == VK_LMENU {
                vec![VK_TAB, VK_LMENU]
            } else {
                vec![VK_LWIN]
            }
        );
        held.handle(Button(0, false), |_| unreachable!())?;
        held.handle(Key(scan, false), |_| unreachable!())?;
        let mut moved = false;
        held.handle(Move(80, 90), |_| {
            moved = true;
            true
        })?;
        assert!(moved);
        held.handle(Leave, |_| unreachable!())?;
        held.handle(Enter, |_| unreachable!())?;
        held.handle(Move(1, 1), |_| true)?;
    }
    Ok(())
}

#[test]
fn rejected_input_prevents_stale_clicks_until_reentry() -> Result<()> {
    use Packet::*;
    for rejected in [Move(1, 2), Button(0, true), Key(0xe05b, true)] {
        let mut held = Held::default();
        held.handle(Enter, |_| unreachable!())?;
        held.handle(rejected, |_| false)?;
        for p in [Button(0, true), Key(0x1d, true), Move(3, 4), Ping(1)] {
            held.handle(p, |_| unreachable!())?;
            assert_eq!(held.heartbeat(1, true), Leave);
        }
        held.handle(Leave, |_| unreachable!())?;
        assert_eq!(held.heartbeat(1, true), Ping(1));
        held.handle(Enter, |_| unreachable!())?;
        let mut count = 0;
        for p in [Move(1, 2), Button(0, true), Button(0, false)] {
            held.handle(p, |_| {
                count += 1;
                true
            })?;
        }
        assert_eq!(count, 3);
    }
    Ok(())
}

#[test]
fn exit_chord_tracks_left_and_right_modifiers() {
    let mut held = 0;
    for vk in [VK_LSHIFT, VK_RSHIFT, VK_RCONTROL, VK_LMENU] {
        held = modifiers(held, system_scan(vk).unwrap(), true);
    }
    assert!(exit_chord(held));
    held = modifiers(held, 0x2a, false);
    assert!(exit_chord(held));
    held = modifiers(held, 0x38, false);
    assert!(!exit_chord(held));
    assert!(!exit_chord(modifiers(held, 0xe05b, true)));
}

#[test]
fn only_active_and_balanced_input() {
    use Packet::*;
    let mut held = Held::default();
    let mut inputs = Vec::new();
    let mut apply = |p| {
        held.handle(p, |i| {
            inputs.push(i);
            true
        })
    };
    assert!(apply(Key(0x1d, true)).is_err());
    apply(Enter).unwrap();
    for p in [
        Key(0, true),
        Key(0xffff, true),
        Key(0xe07f, true),
        Button(5, true),
        Start,
        Enter,
    ] {
        assert!(apply(p).is_err());
    }
    for p in [
        Key(0x1d, false),
        Key(0xe01d, true),
        Key(0xe01d, true),
        Button(0, true),
        Leave,
        Leave,
    ] {
        apply(p).unwrap();
    }
    assert!(apply(Move(0, 0)).is_err());
    assert_eq!(inputs.len(), 5);
    unsafe {
        assert_eq!(inputs[3].Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTUP);
        let k = inputs[4].Anonymous.ki;
        assert_eq!((k.wVk, k.wScan), (VK_RCONTROL, 0x1d));
        assert_eq!(k.dwFlags, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY);
    }
}

#[test]
fn four_encrypted_links_route_input_to_one_receiver_at_a_time() -> Result<()> {
    use super::super::link::{Target, tests::loopback};
    use std::time::Duration;
    let (mut links, mut events): (Vec<_>, Vec<_>) = (3..=6).map(loopback).unzip();
    let mut target = Target {
        ip: links[0].ip.unwrap(),
        expected: None,
        pair_only: false,
    };
    assert!(Link::start(Some(target), &links[..1]).is_err());
    target.ip = "127.0.0.7".parse()?;
    target.expected = links[0].key();
    assert!(Link::start(Some(target), &links[..1]).is_err());
    target.expected = None;
    assert!(Link::start(Some(target), &links).is_err());

    let mut route = Route {
        bar: 0,
        tx: links[0].tx.clone(),
        live: links[0].live.clone(),
        held: Cell::new(0),
    };
    let first = links[0].position((40, 10));
    route.start(first)?;
    for (i, link) in links.iter().enumerate() {
        let pos = link.position((40, 10));
        if i != 0 {
            route.live.pending.fetch_add(1, Ordering::Relaxed);
            assert!(!route.switch(link, pos)?);
            route.live.pending.fetch_sub(1, Ordering::Relaxed);
            assert!(route.switch(link, pos)?);
        }
        let scan = 0x1d;
        for flags in [0, LLKHF_UP] {
            route.handle(&KBDLLHOOKSTRUCT {
                vkCode: VK_LCONTROL.into(),
                flags,
                ..Default::default()
            });
        }
        for expected in [
            Packet::Enter,
            pos,
            Packet::Key(scan, true),
            Packet::Key(scan, false),
        ] {
            assert_eq!(events[i].recv_timeout(Duration::from_secs(3))?, expected);
        }
    }
    // 关闭非当前链路后，活动设备仍能接收后续输入。
    let middle = events.remove(1);
    assert_eq!(middle.recv_timeout(Duration::from_secs(3))?, Packet::Leave);
    drop(links.remove(1));
    assert_eq!(
        middle.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    let wheel = Packet::Wheel(120, false);
    route.tx.send(wheel)?;
    assert_eq!(events[2].recv_timeout(Duration::from_secs(3))?, wheel);
    route.tx.send(Packet::Leave)?;
    drop(route);
    for rx in &events {
        assert_eq!(rx.recv_timeout(Duration::from_secs(3))?, Packet::Leave);
    }
    drop(links);
    for rx in events {
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
    Ok(())
}
