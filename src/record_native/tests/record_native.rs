use super::*;

#[test]
fn original_bitrate_scales_with_frame_rate_and_limits() {
    assert_eq!(original_bitrate(64, 64, 5.), 1_000_000);
    assert_eq!(original_bitrate(640, 360, 24.), 2_000_000);
    assert_eq!(original_bitrate(640, 360, 48.), 4_000_000);
    assert_eq!(original_bitrate(1920, 1080, 24.), 4_000_000);
    assert_eq!(original_bitrate(3840, 2160, 60.), 30_000_000);
}
