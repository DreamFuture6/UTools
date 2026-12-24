use super::*;

#[test]
fn duplicate_text_moves_on_drop_but_not_on_edit() {
    let mut grid = Grid::default();
    grid.resize(4);
    let original = "相同标题\n正文";
    assert!(grid.insert(2, Entry::Text(original.into())));
    assert!(grid.insert(0, Entry::Text(original.into())));
    assert!(grid.0[2].is_none());
    assert_eq!(grid.0[0], Some(Entry::Text(original.into())));
    assert!(grid.insert(1, Entry::Text("相同标题\n另一段".into())));
    assert!(grid.0[1].is_some());
    grid.set_text(1, original.into());
    grid.set_text(0, original.into());
    assert!(grid.0[1].is_none());
    assert_eq!(grid.0[0], Some(Entry::Text(original.into())));
    let title = "文".repeat(80);
    let text = Entry::Text(format!("{title}尾"));
    assert_eq!(text.view().caption, title.as_str());
}

#[test]
fn only_identical_entries_move_to_the_drop_target() {
    let mut grid = Grid::default();
    grid.resize(9);
    let files = |names: &[&str]| Entry::Files(names.iter().map(PathBuf::from).collect());
    grid.insert(3, files(&["a/x", "a/x", "b/x"]));
    grid.insert(1, files(&["a/x"]));
    grid.insert(2, files(&["b/x", "c"]));
    grid.insert(4, files(&["a/x", "b/x", "c"]));
    grid.insert(0, files(&["b/x", "a/x"]));
    assert!(grid.0[3].is_none());
    assert_eq!(grid.0[0], Some(files(&["a/x", "b/x"])));
    assert_eq!(grid.0[1], Some(files(&["a/x"])));
    assert_eq!(grid.0[2], Some(files(&["b/x", "c"])));
    assert_eq!(grid.0[4], Some(files(&["a/x", "b/x", "c"])));
    #[cfg(windows)]
    {
        grid.insert(5, files(&[r"A\X"]));
        assert!(grid.0[1].is_none());
        assert_eq!(grid.0[5], Some(files(&["a/x"])));
    }
    grid.place(2, 0, 0);
    assert_eq!(grid.0[0], Some(files(&["a/x", "b/x", "c"])));
    assert!(grid.0[2].is_none() && grid.0[4].is_none());
    grid.insert(0, files(&["c", "d"]));
    assert_eq!(grid.0[0], Some(files(&["a/x", "b/x", "c", "d"])));
    assert_eq!(grid.0.iter().flatten().count(), 2);
}

#[test]
fn group_preview_limits_names_and_marks_overflow() {
    for n in [2, 10, 11, 20] {
        let paths = (1..=n)
            .map(|i| PathBuf::from(format!("folder/{i}.txt")))
            .collect();
        let grid = Grid(vec![Some(Entry::Files(paths))]);
        let preview = grid.preview(0);
        assert_eq!(preview.lines().count(), n.min(11));
        assert_eq!(preview.lines().next(), Some("1.txt"));
        assert_eq!(preview.ends_with('…'), n > 10);
        assert_eq!(preview.contains("10.txt"), n >= 10);
        assert!(!preview.contains("11.txt"));
    }
}

#[test]
fn merge_move_and_remove_only_paths() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let other = tempfile::NamedTempFile::new()?;
    let path = file.path().to_path_buf();
    let mut grid = Grid::default();
    grid.resize(9);
    assert!(grid.insert(0, Entry::Files(vec![path.clone()])));
    grid.insert(1, Entry::Files(vec![path.clone()]));
    assert!(grid.0[0].is_none());
    assert_eq!(grid.0[1], Some(Entry::Files(vec![path.clone()])));
    assert!(grid.insert(0, Entry::Files(vec![other.path().into()])));
    grid.place(0, 1, 0);
    assert!(grid.0[0].is_none());
    assert_eq!(
        grid.0[1],
        Some(Entry::Files(vec![path.clone(), other.path().into()]))
    );
    drop(other);
    grid.prune();
    assert_eq!(grid.0[1], Some(Entry::Files(vec![path.clone()])));
    grid.place(1, 5, 0);
    grid.place(5, -1, 0);
    assert!(grid.0.iter().all(Option::is_none));
    assert!(path.exists());
    grid.insert(3, Entry::Files(vec![path]));
    drop(file);
    grid.prune();
    assert!(grid.0[3].is_none());
    assert_eq!(file_icon(Path::new("photo.JpG")), 5);
    assert_eq!(file_icon(Path::new("other.unknown")), 3);
    Ok(())
}

#[test]
fn resize_keeps_order_and_discards_overflow() {
    let mut grid = Grid::default();
    grid.resize(9);
    for i in 0..5 {
        assert!(grid.insert(i * 2, Entry::Text(i.to_string())));
    }
    grid.place(8, 0, -1);
    grid.place(1, 3, 1);
    grid.resize(4);
    grid.resize(9);
    let mut entries = grid.0.into_iter().flatten();
    for i in [4, 1, 0, 2] {
        assert_eq!(entries.next(), Some(Entry::Text(i.to_string())));
    }
    assert_eq!(entries.next(), None);
}
