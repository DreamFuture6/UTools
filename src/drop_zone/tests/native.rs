use super::*;

#[test]
fn drag_data_round_trip() -> Result<()> {
    unsafe {
        OleInitialize(None)?;
    }
    for (kind, entry) in [
        (CF_UNICODETEXT, Entry::Text("中文 📝\r\nsecond line".into())),
        (CF_HDROP, Entry::Files(vec![r"C:\资料\表格 1.xlsx".into()])),
        (
            CF_HDROP,
            Entry::Files(vec![r"C:\a b.txt".into(), r"D:\图片\示例.png".into()]),
        ),
    ] {
        let data = data_object(encode(&entry))?;
        let format = format(kind.0);
        unsafe {
            assert_eq!(data.QueryGetData(&format), S_OK);
            let mut medium = data.GetData(&format)?;
            let decoded = read_memory(medium.u.hGlobal, kind.0);
            ReleaseStgMedium(&mut medium);
            assert_eq!(decoded, Some(entry));
        }
    }
    unsafe {
        OleUninitialize();
    }
    Ok(())
}
