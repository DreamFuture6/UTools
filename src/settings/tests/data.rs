use super::*;

#[test]
fn machine_binding_rejects_foreign_data_and_preserves_original() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let data = Data::open(&path)?;
    let plain = Zeroizing::new(serde_json::to_vec(&data)?);
    let mut foreign = BOUND.to_vec();
    foreign.extend_from_slice(&protect(&plain, true, b"another-machine")?);
    fs::write(&path, &foreign)?;
    assert!(Data::open(&path).is_err());
    assert_eq!(fs::read(&path)?, foreign);

    fs::write(&path, &*protect(&plain, true, &[])?)?;
    assert_eq!(Data::open(&path)?.uuid, data.uuid);
    let upgraded = fs::read(&path)?;
    let blob = upgraded.strip_prefix(BOUND).unwrap();
    assert!(protect(blob, false, b"another-machine").is_err());
    assert!(protect(blob, false, &[]).is_err());
    assert!(Data::open(&path)?.kvm.secret == data.kvm.secret);
    Ok(())
}

#[test]
fn protected_settings_preserve_groups_and_roles() -> Result<()> {
    use crate::settings::kvm::identity::{Computer, Device};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let mut data = Data::open(&path)?;
    assert_eq!(data.uuid[6] >> 4, 4);
    assert_eq!(data.uuid[8] >> 6, 2);
    assert_ne!(data.uuid, Data::open(&dir.path().join("second.dat"))?.uuid);
    assert!(!data.kvm.sender && !data.kvm.enabled);
    assert_eq!(data.kvm.hz, 500);
    assert_eq!(data.kvm.clipboard_mb, 1024);
    let mut legacy = serde_json::to_value(&data)?;
    legacy["kvm"]
        .as_object_mut()
        .unwrap()
        .remove("clipboard_mb");
    assert_eq!(
        serde_json::from_value::<Data>(legacy)?.kvm.clipboard_mb,
        1024
    );
    data.kvm.clipboard_mb = 10240;
    data.other
        .insert("future".into(), serde_json::json!({"a":5}));
    data.kvm.enabled = true;
    data.kvm.hz = 125;
    data.kvm.devices.push(Device {
        key: [7; 32],
        sender: false,
        last_ip: None,
        computer: Computer {
            name: "测试电脑".into(),
            system: "Windows 11".into(),
        },
        layout: vec![],
    });
    data.write(&path)?;
    let mut loaded = Data::open(&path)?;
    assert_eq!(loaded.uuid, data.uuid);
    assert!(loaded.kvm.secret == data.kvm.secret);
    assert!(loaded.kvm.enabled);
    assert_eq!(loaded.kvm.hz, 125);
    assert_eq!(loaded.kvm.clipboard_mb, 10240);
    assert!(loaded.kvm.device([7; 32], true).is_none());
    assert_eq!(
        loaded.kvm.device([7; 32], false).unwrap().computer.name,
        "测试电脑"
    );
    loaded.kvm.sender = true;
    loaded.kvm.enabled = false;
    let ip = "192.168.1.42".parse()?;
    loaded.kvm.remember(
        [8; 32],
        true,
        loaded.kvm.devices[0].computer.clone(),
        ip,
        true,
    )?;
    loaded.write(&path)?;
    let loaded = Data::open(&path)?;
    assert!(loaded.kvm.sender && !loaded.kvm.enabled);
    assert_eq!(loaded.kvm.paired().next().unwrap().last_ip, Some(ip));
    assert_eq!(loaded.other, data.other);
    assert!(serde_json::from_slice::<Data>(&fs::read(&path)?).is_err());
    fs::write(&path, b"invalid")?;
    assert!(Data::open(&path).is_err());
    Ok(())
}
