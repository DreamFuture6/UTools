use super::*;

// 用合成波形验证单独的音轨、峰值和编码时长，不访问用户的音频设备。
#[test]
fn audio_only_m4a() -> Result<()> {
    let _runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
    let _platform = MfPlatform::new()?;
    let (path, writer) = create_writer()?;
    let mut track = Track {
        stream: add_stream(&writer, 16_000)?,
        inputs: vec![],
        running: false,
        frames: 0,
    };
    unsafe { writer.BeginWriting()? };
    let peak = AtomicU16::default();
    let pcm: Vec<i16> = (0..9600)
        .map(|i| if i % 96 < 48 { 8192 } else { -16384 })
        .collect();
    for _ in 0..5 {
        track.write(&writer, &pcm, Some(&peak))?;
    }
    assert_eq!(peak.load(Relaxed), 16384);
    unsafe { writer.Finalize()? };
    drop(writer);
    let (reader, duration) = crate::record_native::open_video(&path)?;
    assert!((4_500_000..6_000_000).contains(&duration), "{duration}");
    let audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let media = unsafe { reader.GetNativeMediaType(audio, 0)? };
    assert_eq!(unsafe { media.GetGUID(&MF_MT_SUBTYPE)? }, MFAudioFormat_AAC);
    Ok(())
}
