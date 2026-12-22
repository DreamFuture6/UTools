use super::{Manager, default_action_enabled, show_child, themed};
use crate::{
    ActionRowData, GestureDialog, GestureIcon, GesturePrefs, GroupDialog, Instruction,
    MouseSettings, Result, Settings, TargetApp,
    mouse::{
        self, Action, Commands, Config, Group, OPS,
        recognizer::{self, SIGNS},
    },
    utils::model,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use std::{cell::RefCell, fmt::Write, rc::Rc};

fn icons() -> ModelRc<GestureIcon> {
    model(SIGNS.iter().map(|&(name, raw)| {
        let points = recognizer::points(raw);
        let (x, y) = points[0];
        let mut path = format!("M{x} {y}");
        for &(a, b) in &points[1..] {
            let _ = write!(path, " L{a} {b}");
        }
        let [a, b, c] = recognizer::arrow(&points, 16.);
        let markers = format!(
            "M{} {y} a7 7 0 1 0 14 0 a7 7 0 1 0 -14 0 Z M{:.2} {:.2} L{:.2} {:.2} L{:.2} {:.2} Z",
            x - 7.,
            a.0,
            a.1,
            b.0,
            b.1,
            c.0,
            c.1
        );
        GestureIcon {
            name: name.into(),
            path: path.into(),
            markers: markers.into(),
        }
    }))
}

fn available_icons(
    icons: &ModelRc<GestureIcon>,
    list: &[Action],
    editing: i32,
) -> ModelRc<GestureIcon> {
    model(icons.iter().filter(|icon| {
        !list
            .iter()
            .enumerate()
            .any(|(i, a)| i as i32 != editing && a.sign == icon.name.as_str())
    }))
}

#[test]
fn available_gestures_follow_the_edited_list() {
    let all = icons();
    let mut c = super::Config::default();
    let actions = &mut c.mouse.global;
    actions[0].enabled = false;
    let free = available_icons(&all, actions, -1);
    assert_eq!(free.row_count() + actions.len(), all.row_count());
    let assigned = |icon: GestureIcon| icon.name.as_str() == actions[0].sign;
    assert!(!free.iter().any(assigned));
    let editing = available_icons(&all, actions, 0);
    assert_eq!(editing.row_count(), free.row_count() + 1);
    assert!(editing.iter().any(assigned));

    c.mouse.groups.push(Group {
        actions: actions.clone(),
        ..Default::default()
    });
    let removed = list_mut(&mut c, 0, Some(0)).remove(0);
    let freed = available_icons(&all, c.mouse.list(Some(0)), -1);
    assert!(freed.iter().any(|icon| icon.name == removed.sign.as_str()));
    assert!(c.mouse.global[0] == removed);
}

fn windows() -> ModelRc<TargetApp> {
    #[cfg(windows)]
    return model(
        mouse::native::windows()
            .into_iter()
            .map(|(exe, caption)| TargetApp {
                exe: exe.into(),
                caption: caption.into(),
            }),
    );
    #[cfg(not(windows))]
    ModelRc::default()
}

fn group_index(g: &MouseSettings, c: &Config) -> Option<usize> {
    let i = g.get_group().max(0) as usize;
    (g.get_tab() == 2 && !c.groups.is_empty()).then(|| i.min(c.groups.len() - 1))
}

fn trigger_index(kind: i32, i: i32) -> usize {
    ((kind - 2) * 4 + i) as usize
}

fn describe(commands: &Commands) -> SharedString {
    if commands.is_empty() {
        "未设置".into()
    } else {
        serde_json::to_string(commands).unwrap().into()
    }
}

fn action_row(a: &Action) -> ActionRowData {
    ActionRowData {
        title: a.name.as_str().into(),
        enabled: a.enabled,
        detail: describe(&a.commands),
        ..Default::default()
    }
}

pub(super) fn refresh(ui: &Settings, config: &super::Config) {
    let g = ui.global::<MouseSettings>();
    let c = &config.mouse;
    let kind = ui.get_action_kind();
    if kind == 1 {
        let conflicts = ui.get_conflicts();
        g.set_actions(model(config.hotkeys.iter().enumerate().map(|(i, a)| {
            ActionRowData {
                key: a.sign.as_str().into(),
                conflict: conflicts
                    .row_data(super::SHORTCUTS.len() + i)
                    .unwrap_or_default(),
                ..action_row(a)
            }
        })));
        return;
    }
    if kind >= 2 {
        g.set_actions(model((0..4).map(|i| {
            let n = trigger_index(kind, i);
            let trigger = &c.triggers[n];
            let mut row = ActionRowData {
                sign: n as i32,
                title: mouse::POSITIONS[n].into(),
                enabled: trigger.enabled,
                ..Default::default()
            };
            if kind == 2 {
                row.edge_actions = model(trigger.actions.iter().map(describe));
            } else {
                row.detail = describe(&trigger.actions[0]);
            }
            row
        })));
        return;
    }
    if kind != 0 {
        return;
    }
    let tab = g.get_tab();
    if matches!(tab, 1 | 2 | 4) && g.get_icons().row_count() == 0 {
        g.set_icons(icons());
    }
    match tab {
        0 => g.set_prefs(GesturePrefs {
            enabled: c.enabled,
            arrow: c.arrow,
            thickness: c.width,
            font: c.font,
            offset: c.offset,
            timeout: c.timeout,
            distance: c.distance,
            sensitivity: c.sensitivity.into(),
        }),
        1 | 2 => {
            let idx = group_index(&g, c);
            if tab == 2 {
                g.set_groups(model(
                    c.groups.iter().map(|group| group.name.as_str().into()),
                ));
                if let Some(i) = idx {
                    g.set_group(i as i32);
                    g.set_programs(c.groups[i].apps.join("、").into());
                } else {
                    g.set_actions(ModelRc::default());
                    g.set_programs(SharedString::default());
                    return;
                }
            }
            g.set_actions(model(c.list(idx).iter().map(|a| ActionRowData {
                sign: SIGNS.iter().position(|s| s.0 == a.sign).unwrap_or_default() as i32,
                ..action_row(a)
            })));
        }
        3 => {
            let query = g.get_search().trim().to_lowercase();
            g.set_excluded(model(
                c.excluded
                    .iter()
                    .filter(|rule| rule.to_lowercase().contains(&query))
                    .map(|rule| rule.as_str().into()),
            ));
        }
        _ => {}
    }
}

fn list_mut(c: &mut super::Config, kind: i32, group: Option<usize>) -> &mut Vec<Action> {
    match (kind, group) {
        (1, _) => &mut c.hotkeys,
        (_, Some(i)) => &mut c.mouse.groups[i].actions,
        _ => &mut c.mouse.global,
    }
}

impl Manager {
    #[cfg(windows)]
    pub(super) fn apply_gestures(&self, c: &Config) {
        use mouse::native::{Host, Listener};
        let tray = self.tray.clone();
        if let Err(e) = Listener::sync(&mut self.listener.borrow_mut(), c, move |event| {
            let _ = tray.upgrade_in_event_loop(move |t| Host::App(t.as_weak()).handle(event));
        }) {
            crate::utils::notify("启用鼠标监听失败", &e.to_string());
        }
    }

    fn change_mouse(&self, edit: impl FnOnce(&mut Config) -> Result<()>) -> Result<()> {
        let mut next = self.config.borrow().clone();
        edit(&mut next.mouse)?;
        next.mouse.validate()?;
        self.save(next, None)
    }

    fn update_mouse(&self, edit: impl FnOnce(&mut Config) -> Result<()>) {
        if let Err(e) = self.change_mouse(edit) {
            self.message("无法保存手势", &e.to_string());
            if let Some(ui) = self.window.borrow().upgrade() {
                refresh(&ui, &self.config.borrow());
            }
        }
    }

    fn confirm_delete(
        self: &Rc<Self>,
        target: &str,
        remove: impl FnOnce(&mut super::Config) + 'static,
    ) {
        let m = self.clone();
        super::prompt(
            self.window.borrow().upgrade().as_ref(),
            "确认删除",
            &format!("确定删除{target}？"),
            "删除",
            true,
            move || m.save_action_change(remove),
        );
    }

    pub(super) fn bind_gestures(self: &Rc<Self>, ui: &Settings) {
        let g = ui.global::<MouseSettings>();
        let m = self.clone();
        g.on_refresh(move || {
            if let Some(ui) = m.window.borrow().upgrade() {
                refresh(&ui, &m.config.borrow());
            }
        });
        g.on_windows(windows);
        let m = self.clone();
        g.on_option(move |key, v| {
            m.update_mouse(|c| {
                match key {
                    0 => c.enabled = v != 0,
                    1 => c.arrow = v != 0,
                    2 => c.width = v,
                    3 => c.font = v,
                    4 => c.offset = v,
                    5 => c.timeout = v,
                    6 => c.distance = v,
                    7 => c.sensitivity = v as u8,
                    _ => {}
                }
                Ok(())
            })
        });
        let m = self.clone();
        let parent = ui.as_weak();
        g.on_reset_actions(move || {
            let m = m.clone();
            super::prompt(
                parent.upgrade().as_ref(),
                "恢复通用动作",
                "确定恢复通用动作？特定动作不受影响。",
                "恢复默认值",
                false,
                move || {
                    m.update_mouse(|c| {
                        c.global = Config::default().global;
                        Ok(())
                    })
                },
            );
        });
        let m = self.clone();
        g.on_toggle_action(move |i| m.update_action(i, None));
        let m = self.clone();
        g.on_move_action(move |i, delta| m.update_action(i, Some(delta)));
        let m = self.clone();
        g.on_remove_action(move |i, name| {
            let Some(ui) = m.window.borrow().upgrade() else {
                return;
            };
            let kind = ui.get_action_kind();
            let group = group_index(&ui.global::<MouseSettings>(), &m.config.borrow().mouse);
            let remove = move |c: &mut super::Config| {
                list_mut(c, kind, group).remove(i as usize);
            };
            let label = if kind == 1 { "全局热键" } else { "动作" };
            m.confirm_delete(&format!("{label}「{name}」"), remove);
        });
        let m = self.clone();
        g.on_edit_action(move |i| {
            if let Err(e) = m.edit_action(i) {
                m.message("打开动作失败", &e.to_string());
            }
        });
        let m = self.clone();
        g.on_edit_group(move |i| {
            if let Err(e) = m.edit_group(i) {
                m.message("打开分组失败", &e.to_string());
            }
        });
        let m = self.clone();
        g.on_remove_group(move |name| {
            m.confirm_delete(&format!("分组「{name}」及其全部动作"), move |c| {
                c.mouse.groups.retain(|g| g.name != name.as_str());
            });
        });
        let m = self.clone();
        g.on_exclude(move |rule| {
            let rule = rule.trim();
            if rule.is_empty() {
                return;
            }
            if let Some(ui) = m.window.borrow().upgrade() {
                ui.global::<MouseSettings>().set_search("".into());
            }
            m.update_mouse(|c| {
                if rule.ends_with('|') {
                    return Err("请填写窗口标题关键词".into());
                }
                if !c.excluded.iter().any(|s| s.eq_ignore_ascii_case(rule)) {
                    c.excluded.push(rule.into());
                }
                Ok(())
            });
        });
        let m = self.clone();
        g.on_remove_rule(move |rule| {
            m.confirm_delete(&format!("排除规则「{rule}」"), move |c| {
                c.mouse.excluded.retain(|r| r != rule.as_str());
            });
        });
    }

    fn edit_group(self: &Rc<Self>, index: i32) -> Result<()> {
        let Some(ui) = self.window.borrow().upgrade() else {
            return Ok(());
        };
        let dialog = themed(GroupDialog::new()?);
        if let Some(group) = self.config.borrow().mouse.groups.get(index as usize) {
            dialog.set_group_name(group.name.as_str().into());
            dialog.set_programs(group.apps.join("\n").into());
        }
        dialog.on_windows(windows);
        let m = self.clone();
        let weak = dialog.as_weak();
        dialog.on_save(move || {
            let Some(d) = weak.upgrade() else {
                return false;
            };
            let mut selected = index;
            let result = m.change_mouse(|c| {
                if index < 0 {
                    selected = c.groups.len() as i32;
                    c.groups.push(Group::default());
                }
                let g = &mut c.groups[selected as usize];
                g.name = d.get_group_name().trim().into();
                g.apps.clear();
                for app in d.get_programs().lines() {
                    let app = app.trim().rsplit(['\\', '/']).next().unwrap_or_default();
                    if !app.is_empty() && !g.apps.iter().any(|s| mouse::matches_app(s, app)) {
                        g.apps.push(app.into());
                    }
                }
                Ok(())
            });
            if let Err(e) = result {
                d.set_problem(e.to_string().into());
                return false;
            }
            if let Some(ui) = m.window.borrow().upgrade() {
                ui.global::<MouseSettings>().set_group(selected);
                refresh(&ui, &m.config.borrow());
            }
            true
        });
        show_child(Some(&ui), dialog)
    }

    fn save_action_change(&self, edit: impl FnOnce(&mut super::Config)) {
        let mut c = self.config.borrow().clone();
        edit(&mut c);
        if let Err(e) = self.save(c, None) {
            self.message("无法保存动作", &e.to_string());
        }
    }

    fn update_action(&self, i: i32, delta: Option<i32>) {
        let Some(ui) = self.window.borrow().upgrade() else {
            return;
        };
        let kind = ui.get_action_kind();
        self.save_action_change(|c| {
            if kind >= 2 {
                let t = &mut c.mouse.triggers[trigger_index(kind, i)];
                t.enabled = !t.enabled;
                return;
            }
            let group = group_index(&ui.global::<MouseSettings>(), &c.mouse);
            let list = list_mut(c, kind, group);
            match delta {
                Some(by) => list.swap(i as usize, (i + by) as usize),
                None => {
                    let a = &mut list[i as usize];
                    a.enabled = !a.enabled;
                }
            }
        });
    }

    fn edit_action(self: &Rc<Self>, index: i32) -> Result<()> {
        let Some(ui) = self.window.borrow().upgrade() else {
            return Ok(());
        };
        let dialog = themed(GestureDialog::new()?);
        let g = ui.global::<MouseSettings>();
        let kind = ui.get_action_kind();
        dialog.set_kind(kind);
        dialog.set_operations(model(OPS.iter().map(|op| op.1.into())));
        bind_steps(&dialog);
        if kind >= 2 {
            self.bind_trigger(&dialog, trigger_index(kind, index));
            return show_child(Some(&ui), dialog);
        }
        let config = self.config.borrow();
        let idx = group_index(&g, &config.mouse);
        let list = if kind == 1 {
            &config.hotkeys
        } else {
            config.mouse.list(idx)
        };
        let action = list.get(index as usize);
        let sign = action.map(|a| a.sign.as_str());
        if kind == 1 {
            self.bind_hotkey(&dialog);
            dialog.set_hotkey(sign.unwrap_or_default().into());
        } else {
            let icons = available_icons(&g.get_icons(), list, index);
            if icons.row_count() == 0 {
                return Err("当前列表中的手势已全部使用".into());
            }
            let choice = sign.and_then(|s| icons.iter().position(|icon| icon.name == s));
            dialog.set_choice(choice.unwrap_or_default() as i32);
            dialog.set_icons(icons);
        }
        if let Some(a) = action {
            dialog.set_action_name(a.name.as_str().into());
            set_steps(&dialog, &a.commands);
        } else {
            dialog.set_steps(model(std::iter::once(step(0, &[]))));
        }
        drop(config);
        let m = self.clone();
        bind_save(&dialog, move |d| {
            let mut c = m.config.borrow().clone();
            let list = list_mut(&mut c, kind, idx);
            let action = Action {
                name: d.get_action_name().trim().into(),
                sign: if kind == 1 {
                    d.get_hotkey().to_string()
                } else {
                    d.get_icons()
                        .row_data(d.get_choice() as usize)
                        .ok_or("请选择手势")?
                        .name
                        .to_string()
                },
                commands: commands(d)?,
                enabled: list
                    .get(index as usize)
                    .map_or_else(default_action_enabled, |old| old.enabled),
            };
            let i = if index < 0 {
                list.push(action);
                list.len() - 1
            } else {
                list[index as usize] = action;
                index as usize
            };
            if kind == 0 {
                c.mouse.validate()?;
                m.save(c, None)
            } else {
                m.save(c, Some(super::SHORTCUTS.len() + i))
            }
        });
        show_child(Some(&ui), dialog)
    }

    fn bind_trigger(self: &Rc<Self>, d: &GestureDialog, index: usize) {
        let actions = self.config.borrow().mouse.triggers[index].actions.clone();
        d.set_action_name(mouse::POSITIONS[index].into());
        set_steps(d, &actions[0]);
        let draft = Rc::new(RefCell::new(actions));
        let weak = d.as_weak();
        let rows = draft.clone();
        d.on_select_direction(move |next| {
            let Some(d) = weak.upgrade() else { return };
            if next == d.get_direction() {
                return;
            }
            with_commands(&d, |seq| {
                rows.borrow_mut()[d.get_direction() as usize] = seq;
                d.set_direction(next);
                set_steps(&d, &rows.borrow()[next as usize]);
            });
        });
        let m = self.clone();
        bind_save(d, move |d| {
            m.change_mouse(|c| {
                let t = &mut c.triggers[index];
                t.actions.clone_from(&draft.borrow());
                t.actions[d.get_direction() as usize] = commands(d)?;
                Ok(())
            })
        });
    }
}

fn bind_save(d: &GestureDialog, save: impl Fn(&GestureDialog) -> Result<()> + 'static) {
    let weak = d.as_weak();
    d.on_save(move || {
        let Some(d) = weak.upgrade() else {
            return false;
        };
        if let Err(e) = save(&d) {
            d.set_problem(e.to_string().into());
            return false;
        }
        true
    });
}

fn step(op: i32, args: &[String]) -> Instruction {
    let (cmd, _, default) = OPS[op as usize];
    let arg = args.first().map_or(default, String::as_str);
    let choices = mouse::choices(cmd);
    Instruction {
        op,
        arg: arg.into(),
        extra: args.get(1).map_or("", String::as_str).into(),
        choice: choices.iter().position(|p| p.0 == arg).unwrap_or_default() as i32,
        options: if choices.is_empty() {
            ModelRc::default()
        } else {
            model(choices.iter().map(|p| p.1.into()))
        },
    }
}

#[test]
fn editor_steps_keep_defaults_choices_and_launch_arguments() {
    for (op, &(cmd, _, default)) in OPS.iter().enumerate() {
        assert_eq!(step(op as i32, &[]).arg, default);
        for (i, &(value, label)) in mouse::choices(cmd).iter().enumerate() {
            let row = step(op as i32, &[value.into()]);
            assert_eq!(row.choice, i as i32);
            assert_eq!(row.options.row_data(i).unwrap(), label);
        }
    }
    let execute = OPS.iter().position(|op| op.0 == "Execute").unwrap();
    let row = step(execute as i32, &["app.exe".into(), "--test".into()]);
    assert_eq!(row.arg, "app.exe");
    assert_eq!(row.extra, "--test");
}

fn set_steps(d: &GestureDialog, commands: &Commands) {
    if d.get_raw_mode() {
        let json = commands
            .iter()
            .map(|row| serde_json::to_string(row).unwrap())
            .collect::<Vec<_>>()
            .join(",\n  ");
        d.set_raw(format!("[\n  {json}\n]").into());
        return;
    }
    d.set_steps(model(commands.iter().map(|row| {
        let op = OPS.iter().position(|op| op.0 == row[0]).unwrap();
        step(op as i32, &row[1..])
    })));
}

fn commands(d: &GestureDialog) -> Result<Commands> {
    if d.get_raw_mode() {
        let raw = d.get_raw();
        if d.get_kind() == 2 && raw.chars().filter(|c| !c.is_whitespace()).eq(['[', ']']) {
            return Ok(vec![]);
        }
        return mouse::parse(&raw);
    }
    let mut rows: Commands = d
        .get_steps()
        .iter()
        .map(|s| {
            let op = OPS[s.op as usize].0;
            let arg = mouse::choices(op)
                .get(s.choice as usize)
                .map_or(s.arg.as_str(), |p| p.0);
            let mut row = vec![op.to_string(), arg.to_string()];
            if !s.extra.is_empty() {
                row.push(s.extra.to_string());
            }
            row
        })
        .collect();
    if d.get_kind() != 2 || !rows.is_empty() {
        mouse::validate_commands(&mut rows)?;
    }
    Ok(rows)
}

fn with_commands(d: &GestureDialog, apply: impl FnOnce(Commands)) {
    match commands(d) {
        Ok(rows) => {
            apply(rows);
            d.set_problem("".into());
        }
        Err(e) => d.set_problem(e.to_string().into()),
    }
}

fn bind_steps(d: &GestureDialog) {
    let weak = d.as_weak();
    d.on_validate(move || {
        if let Some(d) = weak.upgrade() {
            with_commands(&d, drop);
        }
    });
    let weak = d.as_weak();
    d.on_mode(move |raw| {
        let Some(d) = weak.upgrade() else {
            return;
        };
        if d.get_raw_mode() == raw {
            return;
        }
        with_commands(&d, |rows| {
            d.set_raw_mode(raw);
            set_steps(&d, &rows);
        });
    });
    d.on_new_step(|op| step(op, &[]));
}
