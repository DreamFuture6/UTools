#[cfg(windows)]
pub mod native;
pub mod recognizer;

use crate::Result;
use recognizer::SIGNS;
use serde::{Deserialize, Serialize};

pub type Commands = Vec<Vec<String>>;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub sign: String,
    pub name: String,
    pub commands: Commands,
    #[serde(default = "crate::settings::default_action_enabled")]
    pub enabled: bool,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub apps: Vec<String>,
    pub actions: Vec<Action>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub enabled: bool,
    // 边缘按上滚、下滚、中键排列，触发角只有进入动作。
    pub actions: Vec<Commands>,
}

pub const POSITIONS: [&str; 8] = [
    "左边缘",
    "右边缘",
    "上边缘",
    "下边缘",
    "左上角",
    "右上角",
    "左下角",
    "右下角",
];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub arrow: bool,
    pub width: i32,
    pub font: i32,
    pub offset: i32,
    pub timeout: i32,
    pub distance: i32,
    pub sensitivity: u8,
    pub global: Vec<Action>,
    pub groups: Vec<Group>,
    pub excluded: Vec<String>,
    pub triggers: [Trigger; 8],
    pub zone_enabled: bool,
    pub zone_shake: bool,
    pub zone_rows: u8,
    pub zone_columns: u8,
}

pub fn matches_app(rule: &str, exe: &str) -> bool {
    fn stem(app: &str) -> &str {
        match app.rsplit_once('.') {
            Some((name, ext)) if ext.eq_ignore_ascii_case("exe") => name,
            _ => app,
        }
    }
    stem(rule).eq_ignore_ascii_case(stem(exe))
}

impl Config {
    pub fn shake_enabled(&self) -> bool {
        self.zone_enabled && self.zone_shake
    }

    pub fn list(&self, group: Option<usize>) -> &[Action] {
        match group {
            Some(i) => &self.groups[i].actions,
            None => &self.global,
        }
    }

    // 以按下时的程序和窗口标题为准。
    pub fn allows(&self, exe: &str, title: &str) -> bool {
        !self.excluded.iter().any(|rule| {
            if let Some((app, pattern)) = rule.split_once('|') {
                (app.is_empty() || matches_app(app, exe))
                    && title.to_lowercase().contains(&pattern.to_lowercase())
            } else {
                matches_app(rule, exe)
            }
        })
    }

    pub fn group(&self, exe: &str) -> Option<usize> {
        self.groups
            .iter()
            .position(|g| g.apps.iter().any(|app| matches_app(app, exe)))
    }

    pub fn find(&self, group: Option<usize>, sign: &str) -> Option<&Action> {
        group
            .into_iter()
            .flat_map(|i| &self.groups[i].actions)
            .chain(&self.global)
            .find(|a| a.enabled && a.sign == sign)
    }

    pub fn validate(&mut self) -> Result<()> {
        if !(2..=10).contains(&self.zone_rows) || !(2..=10).contains(&self.zone_columns) {
            return Err("拖拽区行列数应为 2 到 10".into());
        }
        if !(1..=10).contains(&self.width)
            || !(8..=72).contains(&self.font)
            || !(0..=500).contains(&self.offset)
            || self.offset % 10 != 0
            || !(500..=2000).contains(&self.timeout)
            || self.timeout % 100 != 0
            || !(1..=50).contains(&self.distance)
            || self.sensitivity > 100
        {
            return Err("手势设置超出范围".into());
        }
        for (i, trigger) in self.triggers.iter_mut().enumerate() {
            if trigger.actions.len() != if i < 4 { 3 } else { 1 } {
                return Err("边缘或触发角指令数量无效".into());
            }
            for commands in &mut trigger.actions {
                if !commands.is_empty() || i >= 4 {
                    validate_commands(commands)?;
                }
            }
        }
        for (i, g) in self.groups.iter().enumerate() {
            if g.name.trim().is_empty()
                || self.groups[..i]
                    .iter()
                    .any(|old| old.name.eq_ignore_ascii_case(&g.name))
            {
                return Err("分组名称不能为空或重复".into());
            }
        }
        for list in
            std::iter::once(&mut self.global).chain(self.groups.iter_mut().map(|g| &mut g.actions))
        {
            for action in list {
                if action.name.trim().is_empty() || !SIGNS.iter().any(|s| s.0 == action.sign) {
                    return Err("请填写名称并选择内置手势".into());
                }
                validate_commands(&mut action.commands)?;
            }
        }
        Ok(())
    }
}

// 指令名、界面显示、默认参数。界面和原文共用同一校验与执行路径。
pub const OPS: &[(&str, &str, &str)] = &[
    ("SendKeys", "发送快捷键", "Ctrl+C"),
    ("Window", "窗口操作", "Maximize"),
    ("Delay", "等待毫秒", "200"),
    ("Internal", "应用操作", "Capture"),
    ("System", "电脑系统", "VolumeUp"),
    ("Execute", "打开程序", "calc.exe"),
    ("OpenUrl", "打开网址", ""),
    ("Text", "输入文字", ""),
];

pub fn choices(op: &str) -> &'static [(&'static str, &'static str)] {
    match op {
        "Window" => &[
            ("Maximize", "最大化 / 还原"),
            ("Minimize", "最小化"),
            ("Restore", "还原"),
            ("Close", "关闭"),
            ("Pin", "置顶"),
            ("Top", "切换置顶"),
            ("TaskView", "任务视图"),
            ("Switch", "切换窗口"),
        ],
        "System" => &[
            ("VolumeUp", "音量加"),
            ("VolumeDown", "音量减"),
            ("Mute", "静音切换"),
            ("BrightnessUp", "亮度加"),
            ("BrightnessDown", "亮度减"),
            ("Lock", "锁定"),
            ("Sleep", "睡眠"),
            ("Shutdown", "关机"),
            ("Restart", "重启"),
        ],
        "Internal" => &[
            ("Capture", "截图"),
            ("OCR", "文字识别"),
            ("Reopen", "恢复上次关闭的贴图"),
            ("CloseAll", "关闭所有贴图"),
            ("Settings", "打开配置"),
            ("Exit", "退出程序"),
        ],
        _ => &[],
    }
}

pub fn parse(raw: &str) -> Result<Commands> {
    let data: Vec<Vec<serde_json::Value>> = serde_json::from_str(raw).map_err(|e| {
        format!(
            "第 {} 行第 {} 列格式有误，请使用嵌套的 JSON 数组",
            e.line(),
            e.column()
        )
    })?;
    let mut commands = Vec::new();
    for row in data {
        let mut args = Vec::new();
        for value in row {
            args.push(match value {
                serde_json::Value::String(s) => s,
                serde_json::Value::Number(n) => n.to_string(),
                _ => return Err("指令参数必须是字符串或数字".into()),
            });
        }
        commands.push(args);
    }
    validate_commands(&mut commands)?;
    Ok(commands)
}

fn is_web_url(arg: &str) -> bool {
    arg.split_once("://").is_some_and(|(scheme, address)| {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && !address.is_empty()
            && !address.starts_with(['/', '?', '#'])
            && !address.contains(char::is_whitespace)
    })
}

pub fn validate_commands(commands: &mut Commands) -> Result<()> {
    if commands.is_empty() {
        return Err("至少需要一条指令".into());
    }
    for (i, row) in commands.iter_mut().enumerate() {
        let n = i + 1;
        let [op, arg, rest @ ..] = row.as_mut_slice() else {
            return Err(format!("第 {n} 条需要指令名和参数").into());
        };
        if arg.is_empty() || !rest.is_empty() && (op != "Execute" || rest.len() != 1) {
            return Err(format!("第 {n} 条的参数数量或内容无效").into());
        }
        if op == "Screenshot" && matches!(arg.as_str(), "Capture" | "OCR") {
            *op = "Internal".into();
        }
        if op == "System" && arg == "Hibernate" {
            *arg = "Sleep".into();
        }
        let options = choices(op);
        if !options.is_empty() && !options.iter().any(|p| p.0 == arg) {
            let values = options.iter().map(|p| p.0).collect::<Vec<_>>().join("、");
            return Err(format!("第 {n} 条：{op} 参数可选 {values}").into());
        }
        let err = match op.as_str() {
            "SendKeys" if keys(arg).is_none() => "无法识别快捷键，例如 Ctrl+Shift+T",
            // 兼容旧版“打开程序或网址”，带启动参数的指令保持原样。
            "Execute" if rest.is_empty() && is_web_url(arg) => {
                *op = "OpenUrl".into();
                continue;
            }
            "OpenUrl" if !is_web_url(arg) => "请输入完整的 http:// 或 https:// 网址",
            "Delay" if arg.parse::<u32>().is_err() => "等待时间为非负整数（毫秒）",
            _ if !OPS.iter().any(|x| x.0 == op) => "未知指令",
            _ => continue,
        };
        return Err(format!("第 {n} 条：{err}").into());
    }
    Ok(())
}

// Windows 虚拟键码。编辑器和导入配置时也使用相同的解析规则。
pub fn keys(input: &str) -> Option<Vec<u16>> {
    input
        .split('+')
        .map(|s| {
            let s = s.trim().to_ascii_uppercase();
            Some(match s.as_str() {
                "CTRL" | "CONTROL" => 0x11,
                "SHIFT" => 0x10,
                "ALT" => 0x12,
                "WIN" | "META" => 0x5b,
                "ENTER" | "RETURN" => 13,
                "TAB" => 9,
                "ESC" | "ESCAPE" => 27,
                "SPACE" => 32,
                "BACKSPACE" => 8,
                "DELETE" | "DEL" => 46,
                "INSERT" | "INS" => 45,
                "HOME" => 36,
                "END" => 35,
                "PAGEUP" | "PGUP" => 33,
                "PAGEDOWN" | "PGDN" => 34,
                "LEFT" => 37,
                "UP" => 38,
                "RIGHT" => 39,
                "DOWN" => 40,
                "BACK" | "BROWSERBACK" => 166,
                "FORWARD" | "BROWSERFORWARD" => 167,
                "MUTE" | "VOLUMEMUTE" => 173,
                "VOLUMEDOWN" => 174,
                "VOLUMEUP" => 175,
                "NEXTTRACK" => 176,
                "PREVTRACK" => 177,
                "PLAYPAUSE" => 179,
                "PRINTSCREEN" => 44,
                "PLUS" | "=" => 187,
                "MINUS" | "-" => 189,
                "," => 188,
                "." => 190,
                "/" => 191,
                ";" => 186,
                "[" => 219,
                "]" => 221,
                "\\" => 220,
                "'" => 222,
                "\x60" => 192,
                _ if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                    s.as_bytes()[0] as u16
                }
                _ => {
                    111 + s
                        .strip_prefix('F')?
                        .parse::<u16>()
                        .ok()
                        .filter(|n| (1..=24).contains(n))?
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_trigger_defaults_and_direction_count() {
        let mut c: Config = serde_json::from_str("{}").unwrap();
        let mut triggers = c.triggers.iter().enumerate();
        assert!(triggers.all(|(i, t)| t.enabled == (i < 2)));
        assert_eq!(c.triggers[0].actions[0][0][1], "BrightnessUp");
        assert_eq!(c.triggers[1].actions[2][0][1], "Mute");
        c.triggers[0].actions.pop();
        assert!(c.validate().is_err());
    }

    #[test]
    fn exclusion_and_group_precede_global() {
        let mut c = Config::default();
        c.groups.push(Group {
            name: "编辑器".into(),
            apps: vec!["Code.exe".into()],
            actions: vec![],
        });
        c.excluded = vec!["game.exe".into(), "Code.exe|设置".into()];
        assert!(!c.allows("GAME.EXE", ""));
        assert!(!c.allows("code.exe", "项目设置"));
        assert!(c.allows("code.exe", "文件"));
        let mut action = c.global[0].clone();
        action.name = "分组动作".into();
        c.groups.push(Group {
            name: "开发工具".into(),
            apps: vec!["code".into()],
            actions: vec![action.clone()],
        });
        let group = c.group("CODE.EXE");
        assert_eq!(group, Some(0));
        assert!(c.find(group, "UP") == Some(&c.global[0]));
        c.groups[0].actions.push(action.clone());
        assert!(c.find(group, "UP") == Some(&action));
        c.groups[0].actions[0].enabled = false;
        assert!(c.find(group, "UP") == Some(&c.global[0]));
        assert!(c.find(c.group("other.exe"), "UP").is_some());
        c.global[0].enabled = false;
        assert!(c.find(None, "UP").is_none());
        c.validate().unwrap();
    }

    #[test]
    fn command_lists_are_validated_in_order() {
        for raw in [
            "[]",
            "[[]]",
            r#"[["SendKeys"]]"#,
            r#"[["SendKeys","Ctrl+?"]]"#,
            r#"[["Window","bad"]]"#,
            r#"[["System","bad"]]"#,
            r#"[["OpenUrl","calc.exe"]]"#,
            r#"[["OpenUrl","https://"]]"#,
            r#"[["OpenUrl","https://example.com","arg"]]"#,
        ] {
            assert!(parse(raw).is_err(), "{raw}");
        }
        let steps = parse(
            r#"[["SendKeys","Ctrl+C"],["Delay",120],["SendKeys","Ctrl+V"],
                ["Window","Switch"],["Window","Pin"],["Screenshot","OCR"],["System","Hibernate"],
                ["Execute","app.exe","-a"],["Execute","HTTPS://example.com"],
                ["Window","TaskView"],["OpenUrl","http://localhost"],["Internal","Exit"]]"#,
        )
        .unwrap();
        assert_eq!(steps[1][1], "120");
        assert_eq!(steps[5], ["Internal", "OCR"]);
        assert_eq!(steps[6], ["System", "Sleep"]);
        assert_eq!(steps[7], ["Execute", "app.exe", "-a"]);
        assert_eq!(steps[8], ["OpenUrl", "HTTPS://example.com"]);
        assert_eq!(keys("Ctrl+PgDn"), Some(vec![17, 34]));
        assert_eq!(keys("Win+Tab"), Some(vec![0x5b, 9]));
        assert_eq!(keys("Alt+Tab"), Some(vec![0x12, 9]));
    }
}
