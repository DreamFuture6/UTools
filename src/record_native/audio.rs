// 录屏与独立录音共用 WASAPI 采集、混音和 AAC 编码。
use super::{
    CANCELLED, MfPlatform, PAUSED, RO_INIT_MULTITHREADED, RUNNING, Result, STOPPED, WinRt,
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU8, AtomicU16, AtomicU64, Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::{Audio::*, MediaFoundation::*},
    System::Com::{CLSCTX_ALL, CoCreateInstance},
};
use windows::core::{HSTRING, PCWSTR};

pub(super) const RATE: u32 = 48_000;
const FORMAT: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_PCM as u16,
    nChannels: 2,
    nSamplesPerSec: RATE,
    nAvgBytesPerSec: RATE * 4,
    nBlockAlign: 4,
    wBitsPerSample: 16,
    cbSize: 0,
};

pub(super) fn pcm_type(rate: u32) -> Result<IMFMediaType> {
    let format = WAVEFORMATEX {
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 4,
        ..FORMAT
    };
    unsafe {
        let input = MFCreateMediaType()?;
        MFInitMediaTypeFromWaveFormatEx(&input, &format, size_of::<WAVEFORMATEX>() as u32)?;
        Ok(input)
    }
}

pub(super) fn add_stream(writer: &IMFSinkWriter, bytes_per_second: u32) -> Result<u32> {
    unsafe {
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
        let stream = writer.AddStream(&output)?;

        writer.SetInputMediaType(stream, &pcm_type(RATE)?, None)?;
        Ok(stream)
    }
}

struct Input {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    samples: VecDeque<i16>,
}

impl Input {
    fn new(devices: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<Self> {
        unsafe {
            let device = devices.GetDefaultAudioEndpoint(flow, eMultimedia)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if flow == eRender {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }

            // 两路都交给系统转换为 48 kHz 立体声，缓冲区覆盖 5 FPS 下的采集间隔。
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                10_000_000,
                0,
                &FORMAT,
                None,
            )?;

            Ok(Self {
                capture: client.GetService()?,
                client,
                samples: VecDeque::new(),
            })
        }
    }

    fn read(&mut self) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0;
                let mut flags = 0;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;

                let count = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.samples.resize(self.samples.len() + count, 0);
                } else {
                    // WASAPI 的缓冲区只在 ReleaseBuffer 前有效。
                    let pcm = std::slice::from_raw_parts(data.cast::<i16>(), count);
                    self.samples.extend(pcm);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Track {
    inputs: Vec<Input>,
    stream: u32,
    running: bool,
    frames: i64,
}

impl Track {
    pub fn new(
        writer: &IMFSinkWriter,
        system_audio: bool,
        microphone: bool,
    ) -> Result<Option<Self>> {
        if !system_audio && !microphone {
            return Ok(None);
        }

        unsafe {
            let devices = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let mut inputs = Vec::new();
            if system_audio {
                inputs.push(
                    Input::new(&devices, eRender).map_err(|e| format!("无法采集电脑音频：{e}"))?,
                );
            }
            if microphone {
                inputs.push(
                    Input::new(&devices, eCapture).map_err(|e| format!("无法采集麦克风：{e}"))?,
                );
            }

            let stream = add_stream(writer, 16_000)?;

            Ok(Some(Self {
                inputs,
                stream,
                running: false,
                frames: 0,
            }))
        }
    }

    // 以有效录制时间为准，暂停时排空并停止设备，恢复时重新开始采集。
    pub fn sync(
        &mut self,
        writer: &IMFSinkWriter,
        pts: i64,
        running: bool,
        peak: Option<&AtomicU16>,
    ) -> Result<()> {
        for input in &mut self.inputs {
            if self.running {
                input.read()?;
            }
            if running != self.running {
                unsafe {
                    if running {
                        input.client.Start()?;
                    } else {
                        input.client.Stop()?;
                        input.client.Reset()?;
                    }
                }
            }
        }
        self.running = running;

        // 留出 30 ms 等待设备送出完整的音频包，暂停或结束时写到末尾。
        let until = if running { (pts - 300_000).max(0) } else { pts };
        let end = until * i64::from(RATE) / 10_000_000;

        while self.frames < end {
            let count = (end - self.frames).min(i64::from(RATE) / 10);
            let mut pcm = vec![0i16; count as usize * 2];
            let sources = self.inputs.len() as i16;

            // 回环设备在电脑静音时可能不返回数据，缺少的样本保留为静音。
            for input in &mut self.inputs {
                let n = pcm.len().min(input.samples.len());
                for (dst, sample) in pcm.iter_mut().zip(input.samples.drain(..n)) {
                    *dst += sample / sources;
                }
            }

            self.write(writer, &pcm, peak)?;
        }

        if !running {
            for input in &mut self.inputs {
                input.samples.clear();
            }
        }
        Ok(())
    }

    fn write(
        &mut self,
        writer: &IMFSinkWriter,
        pcm: &[i16],
        peak: Option<&AtomicU16>,
    ) -> Result<()> {
        if let Some(peak) = peak {
            peak.fetch_max(
                pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0),
                Relaxed,
            );
        }
        let count = (pcm.len() / 2) as i64;
        let timestamp = |frame: i64| frame * 10_000_000 / i64::from(RATE);
        let start = timestamp(self.frames);
        let duration = timestamp(self.frames + count) - start;
        unsafe {
            let bytes = size_of_val(pcm) as u32;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), data, bytes as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;

            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(duration)?;
            writer.WriteSample(self.stream, &sample)?;
        }
        self.frames += count;
        Ok(())
    }
}

#[derive(Default)]
pub struct Recording {
    pub mode: AtomicU8,
    pub elapsed_ms: AtomicU64,
    pub peak: AtomicU16,
}

impl Recording {
    pub fn record(&self, system: bool, mic: bool) -> Result<Option<tempfile::TempPath>> {
        let _runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
        let _platform = MfPlatform::new()?;
        let (path, writer) = create_writer()?;
        let mut track = Track::new(&writer, system, mic)?.ok_or("请至少选择一个音源")?;
        unsafe { writer.BeginWriting()? };

        let mut elapsed = Duration::ZERO;
        let mut last = Instant::now();
        loop {
            let now = Instant::now();
            if track.running {
                elapsed += now - last;
            }
            last = now;
            let mode = self.mode.load(Relaxed);
            if mode == CANCELLED {
                let _ = unsafe { writer.Finalize() };
                return Ok(None);
            }
            let pts = (elapsed.as_nanos() / 100) as i64;
            track.sync(&writer, pts, mode == RUNNING, Some(&self.peak))?;
            self.elapsed_ms.store(elapsed.as_millis() as u64, Relaxed);
            match mode {
                STOPPED => {
                    unsafe { writer.Finalize()? };
                    if track.frames == 0 {
                        return Err("没有录到有效音频".into());
                    }
                    return Ok(Some(path));
                }
                PAUSED => thread::park(),
                _ => thread::park_timeout(Duration::from_millis(50)),
            }
        }
    }
}

fn create_writer() -> Result<(tempfile::TempPath, IMFSinkWriter)> {
    let path = tempfile::Builder::new()
        .suffix(".m4a")
        .tempfile()?
        .into_temp_path();
    let name = HSTRING::from(path.as_os_str());
    let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(name.as_ptr()), None, None)? };
    Ok((path, writer))
}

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
    let (reader, duration) = super::open_video(&path)?;
    assert!((4_500_000..6_000_000).contains(&duration), "{duration}");
    let audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let media = unsafe { reader.GetNativeMediaType(audio, 0)? };
    assert_eq!(unsafe { media.GetGUID(&MF_MT_SUBTYPE)? }, MFAudioFormat_AAC);
    Ok(())
}
