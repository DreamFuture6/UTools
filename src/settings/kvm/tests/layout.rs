use super::*;
fn two() -> Layout {
    Layout::new(
        &Desktop::new((1920, 1080), vec![(0, 0, 1920, 1080)]).unwrap(),
        &[(
            &Desktop::new((1280, 720), vec![(0, 0, 1280, 720)]).unwrap(),
            &[],
        )],
    )
}
#[test]
fn only_shared_edges_cross_and_offset_round_trips() {
    let mut map = two();
    assert_eq!(map.enter((1919, 50), (1, 0)), Some((1, (0, 50))));
    assert_eq!(map.enter((1919, 750), (1, 0)), None);
    assert!(map.place(1, 0., 100., false));
    assert_eq!(map.enter((1919, 99), (1, 0)), None);
    assert_eq!(map.enter((1919, 100), (1, 0)), Some((1, (0, 0))));
    assert!(!map.place(0, 0., -1., true));
    assert!(map.place(1, 0., 1., true));
    assert_eq!(map.enter((1919, 100), (1, 0)), None);
    assert_eq!(map.enter((1919, 151), (1, 0)), Some((1, (0, 50))));
    assert_eq!(
        map.travel(1, (0, 50), (-1, 0), false),
        Some((0, (1919, 151)))
    );
    assert_eq!(
        map.travel(1, (1279, 50), (1, 0), false),
        Some((1, (1279, 50)))
    );
}
#[test]
fn first_motion_crosses_only_outwards_and_preserves_speed() {
    let map = two();
    assert_eq!(map.enter((1900, 50), (100, 0)), None);
    assert_eq!(map.enter((1919, 50), (0, 20)), None);
    assert_eq!(map.enter((1919, 50), (-2, 0)), None);
    let (desk, remote) = map.enter((1919, 50), (80, 10)).unwrap();
    assert_eq!((desk, remote), (1, (79, 50)));
    assert_eq!(map.travel(1, remote, (-1, 0), false), Some((1, (78, 50))));
    assert_eq!(
        map.travel(1, remote, (-80, 0), false),
        Some((0, (1919, 50)))
    );
}

#[test]
fn snap_to_left_top_and_bottom() {
    for (dx, dy, local, other, delta) in [
        (-3200., 0., (0, 300), (1279, 300), (1, 0)),
        (-1920., -720., (20, 0), (20, 719), (0, 1)),
        (-1920., 1080., (20, 1079), (20, 0), (0, -1)),
    ] {
        let mut map = two();
        assert!(map.place(1, dx, dy, false));
        assert_eq!(map.enter(local, (-delta.0, -delta.1)), Some((1, other)));
        assert_eq!(map.travel(1, other, delta, false), Some((0, local)));
        assert_eq!(map.travel(1, other, delta, true), Some((1, other)));
    }
}
#[test]
fn multiple_monitors_share_their_native_coordinates() {
    let local = Desktop::new((1920, 1080), vec![(0, 0, 1920, 1080)]).unwrap();
    let remote = Desktop::new((2560, 720), vec![(0, 0, 1280, 720), (1280, 0, 1280, 720)]).unwrap();
    let mut map = Layout::new(&local, &[(&remote, &two().panels)]);
    assert_eq!(
        map.travel(1, (1279, 240), (2, 5), true),
        Some((1, (1279, 245)))
    );
    assert_eq!(map.travel(1, (0, 240), (-5, -4), true), Some((1, (0, 236))));
    assert_eq!(
        map.travel(1, (1279, 240), (2, 0), false),
        Some((1, (1281, 240)))
    );
    assert_eq!(
        map.travel(1, (1280, 100), (-1, 0), false),
        Some((1, (1279, 100)))
    );
    assert!(!map.place(1, 1., 0., true));
    let original = map.panels.clone();
    assert!(map.place(1, 0., 35., true));
    assert_eq!(map.panels[0], original[0]);
    assert_eq!(map.panels[1], original[1].shifted((0, 35)));
    assert_eq!(map.panels[2], original[2].shifted((0, 35)));
    assert!(map.place(2, 0., 1., true));
    let restored = Layout::new(&local, &[(&remote, &map.panels)]);
    assert_eq!(restored.panels, map.panels);
    assert!(Desktop::new((100, 100), vec![(90, 0, 20, 20)]).is_err());
}

#[test]
fn moving_a_branch_keeps_ancestors_and_siblings_in_place() -> Result<()> {
    let d = Desktop::new((100, 80), vec![(0, 0, 100, 80)])?;
    let mut map = Layout::new(&d, &[(&d, &[][..]); 4]);
    // 把末端设备移到第一台被控端下方，形成独立分支。
    assert!(map.place(4, -300., 80., false));
    let old = map.panels.clone();
    let tiles = map.tiles();
    let paths: Vec<_> = tiles.iter().map(|t| t.5).collect();
    assert_eq!(paths, [0, 2, 6, 14, 18]);
    assert!(map.place(2, 0., -10. * map.scale, false));
    for i in [0, 1, 4] {
        assert_eq!(map.panels[i], old[i]);
    }
    for i in [2, 3] {
        assert_eq!(map.panels[i], old[i].shifted((0, -10)));
    }
    assert_eq!(map.travel(1, (99, 2), (1, 0), false), Some((2, (0, 12))));
    assert_eq!(map.travel(2, (99, 12), (1, 0), false), Some((3, (0, 12))));
    let saved: Vec<_> = (1..=4).map(|i| map.saved(i)).collect();
    let peers: Vec<_> = saved.iter().map(|p| (&d, p.as_slice())).collect();
    assert_eq!(Layout::new(&d, &peers).panels, map.panels);
    Ok(())
}

#[test]
fn a_child_can_dock_the_group_without_overlapping_the_root() -> Result<()> {
    let d = Desktop::new((100, 80), vec![(0, 0, 100, 80)])?;
    let mut map = Layout::new(&d, &[(&d, &[][..]); 2]);
    let old = map.panels.clone();
    assert!(map.place(1, -300., 0., false));
    assert_eq!(map.panels[0], old[0]);
    assert_eq!(map.panels[1], old[1].shifted((-300, 0)));
    assert_eq!(map.panels[2], old[2].shifted((-300, 0)));
    assert_eq!(map.paths(), [0, 6, 4]);
    assert!(map.place(2, 0., 1., true));
    assert_eq!(map.panels[1].y, 1);
    Ok(())
}

#[test]
fn all_local_screens_stay_native_through_restore_placement_and_disconnect() -> Result<()> {
    // 本机两屏只有角点相接，不能把副屏当作断开的被控屏补位。
    let local = Desktop::new((200, 160), vec![(0, 0, 100, 80), (100, 80, 100, 80)])?;
    let d = Desktop::new((100, 80), vec![(0, 0, 100, 80)])?;
    let original = Layout::new(&local, &[(&d, &[])]);
    let mut saved = original.saved(1);
    saved[0].y += 10;
    saved[1].x -= 30;
    saved[2].y += 10;
    let mut map = Layout::new(&local, &[(&d, &saved), (&d, &[])]);
    assert_eq!(&map.panels[..3], &original.panels);
    for i in 0..2 {
        assert!(!map.place(i, 0., 20., false));
        assert!(!map.place(i, 1., 0., true));
    }
    assert!(map.place(2, 0., 1., true));
    assert_eq!(map.enter((199, 100), (1, 0)), Some((1, (0, 19))));
    map.remove(1);
    for (i, &(x, y, ..)) in local.screens.iter().enumerate() {
        let p = map.panels[i];
        assert_eq!((p.x, p.y), (i32::from(x), i32::from(y)));
    }
    Ok(())
}

#[test]
fn nearest_local_screen_wins_even_with_a_cycle() -> Result<()> {
    let local = Desktop::new((200, 80), vec![(0, 0, 100, 80), (100, 0, 100, 80)])?;
    let d = Desktop::new((100, 80), vec![(0, 0, 100, 80)])?;
    let mut map = Layout::new(&local, &[(&d, &[][..]); 2]);
    assert!(map.place(2, -200., 80., false));
    assert_eq!(map.paths(), [0, 0, 4, 8]);
    let old = map.panels.clone();
    // 向左微调会撞上相邻屏幕，不可跳到其它吸附边。
    assert!(!map.place(3, -1., 0., true));
    assert_eq!(map.panels, old);
    assert!(map.place(3, 1., 0., true));
    assert_eq!(&map.panels[..3], &old[..3]);
    Ok(())
}

#[test]
fn four_peers_share_edges_and_survive_a_middle_disconnect() -> Result<()> {
    let d = Desktop::new((100, 80), vec![(0, 0, 100, 80)])?;
    let mut map = Layout::new(&d, &[(&d, &[][..]); 4]);
    let mut saved = vec![];
    for i in 1..=4 {
        let bytes = serde_json::to_vec(&map.saved(i))?;
        let pair: Vec<Panel> = serde_json::from_slice(&bytes)?;
        assert_eq!((pair.len(), pair[0].desk, pair[1].desk), (2, 0, 1));
        saved.push(pair);
        assert_eq!(
            map.travel(i - 1, (99, 30), (2, 0), false),
            Some((i, (1, 30)))
        );
        assert_eq!(
            map.travel(i, (0, 30), (-1, 1), false),
            Some((i - 1, (99, 31)))
        );
        assert_eq!(map.travel(i, (0, 30), (-1, 1), true), Some((i, (0, 31))));
    }
    let mut devices: Vec<_> = saved.iter().map(|pair| (&d, pair.as_slice())).collect();
    assert_eq!(Layout::new(&d, &devices).panels, map.panels);
    devices.reverse();
    let reversed = Layout::new(&d, &devices);
    assert_eq!(reversed.enter((99, 40), (1, 0)), Some((4, (0, 40))));
    assert_eq!(
        reversed.travel(4, (99, 40), (1, 0), false),
        Some((3, (0, 40)))
    );
    assert_eq!(map.tiles().len(), 5);
    map.remove(2);
    assert_eq!(map.travel(1, (99, 40), (1, 0), false), Some((2, (0, 40))));
    assert_eq!(map.travel(3, (0, 40), (-1, 0), false), Some((2, (99, 40))));
    map.remove(1);
    assert_eq!(map.enter((99, 40), (1, 0)), Some((1, (0, 40))));
    Ok(())
}

#[test]
fn all_five_desktops_fit_the_connectivity_check() -> Result<()> {
    let d = Desktop::new((1600, 80), (0..16).map(|i| (100 * i, 0, 100, 80)).collect())?;
    let mut map = Layout::new(&d, &[(&d, &[][..]); 4]);
    assert_eq!(map.reachable().count_ones(), 80);
    let tiles = map.tiles();
    let wire = serde_json::to_vec(&tiles)?;
    assert_eq!(serde_json::from_slice::<Vec<Tile>>(&wire)?, tiles);
    assert_eq!(tiles[79].5.count_ones(), 64);
    assert!(map.place(79, 0., 1., true));
    assert_eq!(map.travel(3, (1599, 1), (1, 0), false), Some((4, (0, 1))));
    Ok(())
}
