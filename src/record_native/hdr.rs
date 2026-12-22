use super::*;
use windows_sys::Win32::Devices::Display::*;
use xcap::image::RgbaImage;

// 将当前桌面坐标映射到显示目标。SDR 屏幕仍走原来的 GDI 路径。
fn white_level(origin: (i32, i32)) -> Option<f32> {
    unsafe {
        let (mut count, mut modes) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut count, &mut modes) != 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
        let mut info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut count,
            paths.as_mut_ptr(),
            &mut modes,
            info.as_mut_ptr(),
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        let target = paths[..count as usize].iter().find_map(|path| {
            let mode = info.get(path.sourceInfo.Anonymous.modeInfoIdx as usize)?;
            let pos = mode.Anonymous.sourceMode.position;
            ((pos.x, pos.y) == origin).then_some(path.targetInfo)
        })?;
        let header = |kind, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: kind,
            size: size as u32,
            adapterId: target.adapterId,
            id: target.id,
        };
        let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
        color.header = header(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            size_of_val(&color),
        );
        // advancedColorEnabled
        if DisplayConfigGetDeviceInfo(&mut color.header) != 0 || color.Anonymous.value & 2 == 0 {
            return None;
        }
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        white.header = header(
            DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size_of_val(&white),
        );
        (DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel >= 1000)
            .then_some(white.SDRWhiteLevel as f32 / 1000.)
    }
}

// scRGB 的 1.0 表示 80 尼特。先还原此显示器的 SDR 白点，再编码为 sRGB。
// 以 FP16 位模式查表，长截图的每一帧共用同一张表。
fn srgb_table(white: f32) -> Vec<u8> {
    let mut table = vec![0; 65536];
    // 负数和次正规数在 8 位输出中均为 0。正正规数只需调整指数偏移和尾数位置。
    for (bits, v) in table[..0x7c00].iter_mut().enumerate().skip(0x400) {
        let linear = f32::from_bits(((bits as u32) << 13) + ((127 - 15) << 23)) / white;
        let srgb = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1. / 2.4) - 0.055
        };
        *v = (srgb * 255.).round() as u8;
    }
    table
}

pub(crate) struct HdrCapture {
    desktop: Desktop,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    table: Vec<u8>,
    _runtime: WinRt,
}

impl HdrCapture {
    pub fn open(origin: (i32, i32), screen: (u32, u32), crop: [u32; 4]) -> Option<Self> {
        let white = white_level(origin)?;
        Self::new(origin, screen, crop, white)
            .inspect_err(|_e| {
                debug_log!("HDR 采集不可用，使用常规截图：{_e}");
            })
            .ok()
    }

    fn new(origin: (i32, i32), screen: (u32, u32), crop: [u32; 4], white: f32) -> Result<Self> {
        let runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
        let (device, context) = create_device()?;
        let desktop = Desktop::new(
            &device,
            origin,
            screen,
            crop,
            DirectXPixelFormat::R16G16B16A16Float,
            false,
        )?;
        let staging = texture(
            &device,
            crop[2] - crop[0],
            crop[3] - crop[1],
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            0,
        )?;
        let table = srgb_table(white);
        let start = Instant::now();
        while !desktop.copy_latest(&context, &staging)? {
            if start.elapsed() > Duration::from_millis(500) {
                return Err("等待 HDR 截图超时".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Self {
            desktop,
            context,
            staging,
            table,
            _runtime: runtime,
        })
    }

    pub fn capture(&self) -> Result<RgbaImage> {
        // 桌面静止时可能没有新帧，此时暂存纹理仍是上一帧。
        self.desktop.copy_latest(&self.context, &self.staging)?;
        self.current_frame()
    }

    pub fn current_frame(&self) -> Result<RgbaImage> {
        let region = self.desktop.region;
        let (width, height) = (region.right - region.left, region.bottom - region.top);
        let mut image = RgbaImage::new(width, height);
        let mut data = D3D11_MAPPED_SUBRESOURCE::default();
        let lut = &self.table;
        unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut data))?;
            // 映射的 FP16 纹理按行对齐，不能假定相邻行之间没有填充。
            for (y, row) in image.rows_mut().enumerate() {
                let ptr = data.pData.byte_add(y * data.RowPitch as usize);
                let src = std::slice::from_raw_parts(ptr.cast::<[u16; 4]>(), width as usize);
                for (out, &[r, g, b, _]) in row.zip(src) {
                    out.0 = [lut[r as usize], lut[g as usize], lut[b as usize], 255];
                }
            }
            self.context.Unmap(&self.staging, 0);
        }
        Ok(image)
    }
}

#[test]
fn sc_rgb_preserves_sdr_gray_and_highlights() {
    let standard = srgb_table(1.);
    let boosted = srgb_table(3.5);
    // 线性 0.25、0.5、1.0 在 80 和 280 尼特的桌面上应得到相同的 sRGB。
    for (normal, bright, expected) in [
        (0x3400, 0x3b00, 137),
        (0x3800, 0x3f00, 188),
        (0x3c00, 0x4300, 255),
    ] {
        assert_eq!(standard[normal], expected);
        assert_eq!(boosted[bright], expected);
    }
    assert_eq!(boosted[0xbc00], 0);
    assert_eq!(boosted[0x4400], 255);
}
