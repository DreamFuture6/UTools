//! 不参与配置迁移的本机数据。由当前 Windows 账户加密，并绑定本机安装标识。
use super::kvm::identity::Identity;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::Path, ptr::null, sync::LazyLock};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
use zeroize::{Zeroize, Zeroizing};

const FILE: &str = "settings.dat";
const BOUND: &[u8] = b"ZQ01";

// MachineGuid 只读一次，仅作为 DPAPI 附加熵，不写入文件或参与联网。
fn machine() -> Result<&'static [u8]> {
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY},
    };
    static GUID: LazyLock<Option<String>> = LazyLock::new(|| {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Cryptography",
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            )
            .ok()?
            .get_value::<String, _>("MachineGuid")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    Ok(GUID
        .as_deref()
        .ok_or("无法读取本机 Windows 安装标识")?
        .as_bytes())
}

#[derive(Serialize, Deserialize)]
pub(super) struct Data {
    uuid: [u8; 16],
    pub kvm: Identity,
    // 保留当前版本不识别的其它功能数据。
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl Data {
    pub fn load() -> Result<Self> {
        Self::open(&std::env::current_exe()?.with_file_name(FILE))
    }

    fn open(path: &Path) -> Result<Self> {
        if path.try_exists()? {
            let file = fs::read(path)?;
            let guid = machine()?;
            if let Some(blob) = file.strip_prefix(BOUND) {
                return Ok(serde_json::from_slice(&protect(blob, false, guid)?)?);
            }
            // 仅首次升级：原文件必须已通过当前账户的 DPAPI 校验，原子写回后再使用。
            let data: Self = serde_json::from_slice(&protect(&file, false, &[])?)?;
            data.write(path)?;
            return Ok(data);
        }
        let mut uuid = [0; 16];
        getrandom::fill(&mut uuid)?;
        uuid[6] = (uuid[6] & 0x0f) | 0x40;
        uuid[8] = (uuid[8] & 0x3f) | 0x80;
        let data = Self {
            uuid,
            kvm: Identity::new()?,
            other: Default::default(),
        };
        data.write(path)?;
        Ok(data)
    }

    // 只有主线程提交变更，连接线程只读取身份。
    pub fn save(&self) -> Result<()> {
        self.write(&std::env::current_exe()?.with_file_name(FILE))
    }

    fn write(&self, path: &Path) -> Result<()> {
        let data = Zeroizing::new(serde_json::to_vec(self)?);
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法访问程序目录")?)?;
        temp.write_all(BOUND)?;
        temp.write_all(&protect(&data, true, machine()?)?)?;
        temp.persist(path)?;
        Ok(())
    }
}

fn protect(bytes: &[u8], seal: bool, entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if bytes.is_empty() {
        return Err("本机数据文件已损坏".into());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let binding = CRYPT_INTEGER_BLOB {
        cbData: entropy.len().try_into()?,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let extra = if entropy.is_empty() { null() } else { &binding };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                null(),
                extra,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                extra,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err("本机数据文件与当前电脑或 Windows 账户不匹配，或文件已损坏".into());
        }
        let buf = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let result = Zeroizing::new(buf.to_vec());
        buf.zeroize();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
#[path = "tests/data.rs"]
mod tests;
