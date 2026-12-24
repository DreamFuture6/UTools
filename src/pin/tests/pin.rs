use super::*;

#[test]
fn history_keeps_newest_records_and_images() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pins = Manager::load(dir.path().into())?;
    for i in 0..16 {
        let id = i.to_string();
        fs::write(pin_path(&pins.dir, &id), [])?;
        pins.closed.borrow_mut().push(Record {
            id,
            width: 20,
            height: 20,
            zoom: Cell::new(100),
            opacity: Cell::new(100),
        });
    }
    let index = dir.path().join("pins.json");
    // 用目录阻止索引替换，失败时不得提前丢弃记录或 PNG。
    fs::create_dir(&index)?;
    assert!(pins.clear_history().is_err());
    let limit = pins.history_limit.get();
    assert!(pins.set_history_limit(10).is_err());
    assert_eq!(pins.history_limit.get(), limit);
    assert!(pins.delete_record("7").is_err());
    assert_eq!(pins.closed.borrow()[7].id, "7");
    assert!(pin_path(&pins.dir, "7").exists());
    assert_eq!(pins.closed.borrow().len(), 16);
    assert!(pin_path(&pins.dir, "0").exists());
    fs::remove_dir(&index)?;
    pins.set_history_limit(15)?;
    pins.set_history_limit(10)?;
    let expected: Index = Index {
        closed: pins.closed.borrow().clone(),
        active: vec![],
    };
    assert_eq!(fs::read(&index)?, serde_json::to_vec(&expected)?);
    assert!(!pin_path(&pins.dir, "5").exists());
    assert!(pin_path(&pins.dir, "6").exists());
    // 模拟退出前仍有贴图，活动记录应接在已关闭的记录之后。
    let (closed, active) = expected.closed.split_at(8);
    pins.write_index(closed, active.iter().collect())?;
    let saved: Index = serde_json::from_slice(&fs::read(index)?)?;
    assert_eq!(saved.active.len(), 2);
    let restored = Manager::load(dir.path().into())?;
    let records = restored.closed.borrow();
    assert_eq!(records.len(), 10);
    assert_eq!(records[0].zoom.get(), 150);
    assert_eq!(records.last().unwrap().id, "15");
    Ok(())
}
