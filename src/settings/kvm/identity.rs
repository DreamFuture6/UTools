//! 设备展示信息仅在加密认证后交换，授权仍只依据方向和公钥。
use super::layout::Panel;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{net::Ipv4Addr, sync::LazyLock};
use windows_sys::Win32::System::SystemInformation::*;
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};
use zeroize::Zeroize;

pub type Key = [u8; 32];
pub type Code = [u8; 6];

pub fn code() -> Result<Code> {
    // 去掉 0/O、1/I/L，以及容易看成 2、5、6、8、9 的 Z、S、G、B、Q。
    const SET: &[u8] = b"ACDEFHJKMNPRTUVWXY23456789";
    const BASE: u32 = SET.len() as u32;
    const COUNT: u32 = BASE.pow(6);
    loop {
        let mut n = getrandom::u32()?;
        if n >= u32::MAX - u32::MAX % COUNT {
            continue;
        }
        let out: Code = std::array::from_fn(|_| {
            let c = SET[(n % BASE) as usize];
            n /= BASE;
            c
        });
        if out.iter().any(u8::is_ascii_digit) && out.iter().any(u8::is_ascii_uppercase) {
            return Ok(out);
        }
    }
}

pub const RATES: [u16; 6] = [60, 125, 250, 500, 750, 1000];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    pub name: String,
    pub system: String,
}

impl Computer {
    pub fn validate(&self) -> Result<()> {
        for text in [&self.name, &self.system] {
            if text.trim().is_empty()
                || text.len() > 192
                || text.chars().any(|c| {
                    c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                })
            {
                return Err("设备信息无效".into());
            }
        }
        Ok(())
    }
}

pub static LOCAL: LazyLock<Computer> = LazyLock::new(|| {
    let mut buf = [0; 256];
    let mut len = buf.len() as u32;
    let name = if unsafe {
        GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len)
    } != 0
    {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
    };
    let system = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            KEY_READ | KEY_WOW64_64KEY,
        )
        .and_then(|k| {
            let product: String = k.get_value("ProductName")?;
            let build = k
                .get_value::<String, _>("CurrentBuildNumber")
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            Ok(
                if product.starts_with("Windows 10") || product.starts_with("Windows 11") {
                    if build >= 22000 || product.starts_with("Windows 11") {
                        "Windows 11".into()
                    } else {
                        "Windows 10".into()
                    }
                } else {
                    product
                },
            )
        })
        .unwrap_or_else(|_| "Windows".into());
    Computer { name, system }
});

#[derive(Serialize, Deserialize)]
pub struct Device {
    pub key: Key,
    pub sender: bool,
    pub computer: Computer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ip: Option<Ipv4Addr>,
    pub layout: Vec<Panel>,
}

#[derive(Serialize, Deserialize)]
pub struct Identity {
    pub secret: Key,
    pub sender: bool,
    pub enabled: bool,
    pub hz: u16,
    #[serde(default = "default_clipboard_mb")]
    pub clipboard_mb: u16,
    pub devices: Vec<Device>,
}

pub const fn default_clipboard_mb() -> u16 {
    1024
}

impl Drop for Identity {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl Identity {
    pub fn new() -> Result<Self> {
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)?;
        Ok(Self {
            secret,
            sender: false,
            enabled: false,
            hz: RATES[3],
            clipboard_mb: default_clipboard_mb(),
            devices: vec![],
        })
    }

    pub fn paired(&self) -> impl Iterator<Item = &Device> {
        self.devices.iter().filter(|d| d.sender == self.sender)
    }

    // DHCP 可能把旧地址分给另一台同样已配对的电脑。快捷连接必须匹配选中设备。
    pub fn trusted(&mut self, key: Key, sender: bool, expected: Option<Key>) -> Result<bool> {
        let known = self.device(key, sender).is_some();
        if expected.is_some_and(|selected| selected != key || !known) {
            return Err("该地址的设备与所选配对记录不符，请核对 IPv4 地址后手动连接".into());
        }
        Ok(known)
    }

    pub fn device(&mut self, key: Key, sender: bool) -> Option<&mut Device> {
        self.devices
            .iter_mut()
            .find(|d| d.sender == sender && d.key == key)
    }

    pub fn remember(
        &mut self,
        key: Key,
        sender: bool,
        computer: Computer,
        peer: Ipv4Addr,
        new: bool,
    ) -> Result<bool> {
        let last_ip = sender.then_some(peer);
        if let Some(d) = self.device(key, sender) {
            if d.computer == computer && d.last_ip == last_ip {
                return Ok(false);
            }
            d.computer = computer;
            d.last_ip = last_ip;
        } else if new {
            self.devices.push(Device {
                key,
                sender,
                computer,
                last_ip,
                layout: vec![],
            });
        } else {
            return Err("设备授权已撤销".into());
        }
        Ok(true)
    }

    pub fn forget(&mut self, key: Key, sender: bool) {
        self.devices.retain(|d| d.key != key || d.sender != sender);
    }
}

#[cfg(test)]
#[path = "tests/identity.rs"]
mod tests;
