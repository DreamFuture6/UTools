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
