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
