// 部分 MF 编码器会忽略媒体类型中的色彩属性。只修正本程序生成的
// MP4 末尾的 H.264 解码参数，预览和导出共用，不读取或重编码视频帧。
use crate::Result;
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

pub(super) fn tag_bt709(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    let mut offset = 0;
    while offset + 8 <= len {
        file.seek(SeekFrom::Start(offset))?;
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let mut size = u32::from_be_bytes(header[..4].try_into()?) as u64;
        if size == 1 {
            file.read_exact(&mut header)?;
            size = u64::from_be_bytes(header);
        } else if &header[4..] == b"moov" {
            // 只处理尾部 moov，确保增补色彩信息不会改变任何音视频数据偏移。
            if size != len - offset {
                break;
            }
            file.seek(SeekFrom::Start(offset))?;
            let mut data = Vec::new();
            file.read_to_end(&mut data)?;
            let boxes = [
                b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"avc1", b"avcC",
            ];
            if update_box(&mut data, 0, size as usize, &boxes).is_some() {
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(&data)?;
                file.set_len(offset + data.len() as u64)?;
            }
            break;
        }
        if size < 8 || size > len - offset {
            break;
        }
        offset += size;
    }
    Ok(())
}

// 按层查找视频轨道的 avcC，跳过音轨，返回时同步更新各层长度。
fn update_box(data: &mut Vec<u8>, mut pos: usize, end: usize, path: &[&[u8; 4]]) -> Option<()> {
    let (name, rest) = path.split_first()?;
    while pos + 8 <= end {
        let size = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        if size < 8 || size > end - pos {
            return None;
        }
        if &data[pos + 4..pos + 8] == *name {
            let old = data.len();
            let updated = match *name {
                b"avcC" => {
                    // AVCDecoderConfigurationRecord 中的第一个序列参数集。
                    let config = &data[pos + 8..pos + size];
                    if config.first()? != &1 || config.get(5)? & 31 != 1 {
                        return None;
                    }
                    let n = u16::from_be_bytes(config.get(6..8)?.try_into().ok()?) as usize;
                    let sps = bt709_sps(config.get(8..8 + n)?)?;
                    let length = u16::try_from(sps.len()).ok()?;
                    data[pos + 14..pos + 16].copy_from_slice(&length.to_be_bytes());
                    data.splice(pos + 16..pos + 16 + n, sps);
                    Some(())
                }
                _ => {
                    let skip = match *name {
                        b"stsd" => 16,
                        b"avc1" => 86,
                        _ => 8,
                    };
                    update_box(data, pos + skip, pos + size, rest)
                }
            };
            if updated.is_some() {
                let new_size = (size + data.len() - old) as u32;
                data[pos..pos + 4].copy_from_slice(&new_size.to_be_bytes());
                return Some(());
            }
        }
        pos += size;
    }
    None
}

fn read(bits: &mut &[u8], count: usize) -> Option<usize> {
    let (value, rest) = bits.split_at_checked(count)?;
    *bits = rest;
    Some(value.iter().fold(0, |v, &b| (v << 1) | b as usize))
}

// H.264 无符号 Exp-Golomb 编码。
fn ue(bits: &mut &[u8]) -> Option<usize> {
    let zeros = bits.iter().position(|&b| b == 1)?;
    if zeros > 31 {
        return None;
    }
    read(bits, zeros)?;
    Some(read(bits, zeros + 1)? - 1)
}

fn bt709_sps(nal: &[u8]) -> Option<Vec<u8>> {
    if nal.first()? & 31 != 7 {
        return None;
    }
    // 去掉防竞争字节，按位定位 VUI。仅处理常规的逐行 H.264 录屏。
    let mut bits = Vec::new();
    for (i, &byte) in nal.iter().enumerate() {
        if i >= 2 && nal[i - 2..=i] == [0, 0, 3] {
            continue;
        }
        bits.extend((0..8).rev().map(|n| (byte >> n) & 1));
    }
    let mut p = bits.get(32..)?;
    ue(&mut p)?; // seq_parameter_set_id
    match nal[1] {
        66 | 77 | 88 => {}
        100 => {
            if ue(&mut p)? != 1 || ue(&mut p)? != 0 || ue(&mut p)? != 0 || read(&mut p, 2)? != 0 {
                return None;
            }
        }
        _ => return None,
    }
    ue(&mut p)?; // log2_max_frame_num_minus4
    match ue(&mut p)? {
        0 => {
            ue(&mut p)?;
        }
        2 => {}
        _ => return None,
    }
    ue(&mut p)?;
    read(&mut p, 1)?;
    ue(&mut p)?; // 宽、高（宏块）
    ue(&mut p)?;
    if read(&mut p, 1)? == 0 {
        return None;
    }
    read(&mut p, 1)?;
    if read(&mut p, 1)? != 0 {
        for _ in 0..4 {
            ue(&mut p)?;
        }
    }

    let vui = read(&mut p, 1)? != 0;
    if vui {
        if read(&mut p, 1)? != 0 && read(&mut p, 8)? == 255 {
            read(&mut p, 32)?;
        }
        if read(&mut p, 1)? != 0 {
            read(&mut p, 1)?;
        }
    }
    let start = bits.len() - p.len() - usize::from(!vui);
    if vui && read(&mut p, 1)? != 0 {
        read(&mut p, 4)?;
        if read(&mut p, 1)? != 0 {
            read(&mut p, 24)?;
        }
    }
    let end = bits.len() - p.len();
    // video_format = 5，有限范围，原色、传递函数和矩阵均为 BT.709。
    let mut signal = vec![1, 1, 0, 1, 0, 1];
    for _ in 0..3 {
        signal.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    }
    if !vui {
        signal.splice(..0, [1, 0, 0]);
        signal.extend([0; 6]);
    }
    if !p.contains(&1) || bits[start..end] == signal {
        return None;
    }
    bits.splice(start..end, signal);
    bits.truncate(bits.iter().rposition(|&b| b == 1)? + 1);
    bits.resize(bits.len().next_multiple_of(8), 0);
    let mut out = Vec::new();
    for chunk in bits.as_chunks::<8>().0 {
        let byte = chunk.iter().fold(0u8, |v, &b| (v << 1) | b);
        if byte <= 3 && out.ends_with(&[0, 0]) {
            out.push(3);
        }
        out.push(byte);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::bt709_sps;

    #[test]
    fn tag_preserves_timing_and_skips_tagged_sps() {
        // MF 转码的 720p 参数集，期望值由 FFmpeg h264_metadata 独立生成。
        let input = b"\x67\x42\xc0\x1f\x95\xb0\x14\x01\x6e\xc0\x44\x00\x00\x03\x00\x04\
                      \x00\x00\x03\x00\xc0\x36\x82\x21\x1b\x80";
        let expected = b"\x67\x42\xc0\x1f\x95\xb0\x14\x01\x6e\xc0\x5a\x80\x80\x80\xa0\x00\
                         \x00\x03\x00\x20\x00\x00\x06\x01\xb4\x11\x08\xdc";
        assert_eq!(bt709_sps(input).as_deref(), Some(expected.as_slice()));
        assert!(bt709_sps(expected).is_none());
        assert!(bt709_sps(&input[..9]).is_none());
    }
}
