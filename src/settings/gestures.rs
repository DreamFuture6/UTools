use super::{Manager, default_action_enabled, themed};
use crate::{
    ActionRowData, GestureDialog, GestureIcon, GesturePrefs, GroupDialog, Instruction,
    MouseSettings, Result, Settings, TargetApp,
    mouse::{
        self, Action, Commands, Config, Group, OPS,
        recognizer::{self, SIGNS},
    },
    utils::focus_window,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, fmt::Write, rc::Rc};

type Dialog<T> = Rc<RefCell<Option<T>>>;

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items.collect::<Vec<_>>())).into()
}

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
fn available_gestures_exclude_assigned_signs() {
    let all = icons();
    let mut actions = Config::default().global;
    actions[0].enabled = false;
    let free = available_icons(&all, &actions, -1);
    assert_eq!(free.row_count() + actions.len(), all.row_count());
    let assigned = |icon: GestureIcon| icon.name.as_str() == actions[0].sign;
    assert!(!free.iter().any(assigned));
    let editing = available_icons(&all, &actions, 0);
    assert_eq!(editing.row_count(), free.row_count() + 1);
    assert!(editing.iter().any(assigned));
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

fn action_row(a: &Action) -> ActionRowData {
    ActionRowData {
        title: a.name.as_str().into(),
        enabled: a.enabled,
        detail: serde_json::to_string(&a.commands).unwrap().into(),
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
            let mut detail = String::new();
            for (j, commands) in trigger.actions.iter().enumerate() {
                if kind == 2 {
                    detail.push_str(["上滚  ", "\n下滚  ", "\n中键  "][j]);
                }
                if commands.is_empty() {
                    detail.push_str("未设置");
                } else {
                    detail.push_str(&serde_json::to_string(commands).unwrap());
                }
            }
            ActionRowData {
                sign: n as i32,
                title: mouse::POSITIONS[n].into(),
                enabled: trigger.enabled,
                detail: detail.into(),
                ..Default::default()
            }
        })));
        return;
    }
    if kind != 0 || g.get_icons().row_count() == 0 {
        return;
    }
    g.set_prefs(GesturePrefs {
        enabled: c.enabled,
        arrow: c.arrow,
        thickness: c.width,
        font: c.font,
        offset: c.offset,
        timeout: c.timeout,
        distance: c.distance,
        sensitivity: c.sensitivity.into(),
    });
    match g.get_tab() {
        1 | 2 => {
            let idx = group_index(&g, c);
            if g.get_tab() == 2 {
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

fn modify<T>(rows: &mut Vec<T>, i: i32, delta: i32) {
    if delta == 0 {
        rows.remove(i as usize);
    } else {
        rows.swap(i as usize, (i + delta) as usize);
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
    fn apply_gestures_inner(&self, c: &Config) -> Result<()> {
        let mut listener = self.listener.borrow_mut();
        if !c.enabled && !c.triggers.iter().any(|t| t.enabled) {
            listener.take();
        } else if let Some(active) = listener.as_ref() {
            active.update(c);
        } else {
            *listener = Some(mouse::native::Listener::start(c, self.tray.clone())?);
        }
        if let Some(capture) = self.capture.upgrade() {
            mouse::native::set_color(capture.global::<crate::Theme>().get_region_border());
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn apply_gestures(&self, c: &Config) {
        if let Err(e) = self.apply_gestures_inner(c) {
            crate::utils::notify("启用鼠标监听失败", &e.to_string());
        }
    }

    fn change_mouse(&self, edit: impl FnOnce(&mut Config) -> Result<()>) -> Result<()> {
        let mut next = self.config.borrow().clone();
        edit(&mut next.mouse)?;
        next.mouse.validate()?;
        self.save(next, None)
    }

    fn update_mouse(&self, edit: impl FnOnce(&mut Config, Option<usize>) -> Result<()>) {
        let Some(ui) = self.window.borrow().upgrade() else {
            return;
        };
        let g = ui.global::<MouseSettings>();
        if let Err(e) = self.change_mouse(|c| {
            let i = group_index(&g, c);
            edit(c, i)
        }) {
            self.message("无法保存手势", &e.to_string());
            refresh(&ui, &self.config.borrow());
        }
    }

    pub(super) fn bind_gestures(self: &Rc<Self>, ui: &Settings) {
        let g = ui.global::<MouseSettings>();
        let m = self.clone();
        g.on_refresh(move || {
            if let Some(ui) = m.window.borrow().upgrade() {
                let g = ui.global::<MouseSettings>();
                if ui.get_action_kind() == 0 && g.get_icons().row_count() == 0 {
                    g.set_icons(icons());
                }
                refresh(&ui, &m.config.borrow());
            }
        });
        g.on_windows(windows);
        let m = self.clone();
        g.on_option(move |key, v| {
            m.update_mouse(|c, _| {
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
                    m.update_mouse(|c, _| {
                        c.global = Config::default().global;
                        Ok(())
                    })
                },
            );
        });
        let m = self.clone();
        g.on_toggle_action(move |i| {
            m.update_action(i, None);
        });
        let m = self.clone();
        g.on_modify_action(move |i, delta| {
            m.update_action(i, Some(delta));
        });
        let m = self.clone();
        let action = Dialog::default();
        g.on_edit_action(move |i| {
            if let Err(e) = m.edit_action(i, &action) {
                m.message("打开动作失败", &e.to_string());
            }
        });
        let m = self.clone();
        let group = Dialog::default();
        g.on_edit_group(move |i| {
            if let Err(e) = m.edit_group(i, &group) {
                m.message("打开分组失败", &e.to_string());
            }
        });
        let m = self.clone();
        g.on_remove_group(move || {
            m.update_mouse(|c, idx| {
                if let Some(i) = idx {
                    c.groups.remove(i);
                }
                Ok(())
            })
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
            m.update_mouse(|c, _| {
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
            m.update_mouse(|c, _| {
                c.excluded.retain(|r| r != rule.as_str());
                Ok(())
            })
        });
    }

    fn edit_group(self: &Rc<Self>, index: i32, slot: &Dialog<GroupDialog>) -> Result<()> {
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
                let mut apps = Vec::<String>::new();
                for app in d
                    .get_programs()
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let app = app.rsplit(['\\', '/']).next().unwrap_or_default();
                    if !app.is_empty() && !apps.iter().any(|s| mouse::matches_app(s, app)) {
                        apps.push(app.into());
                    }
                }
                if index < 0 {
                    selected = c.groups.len() as i32;
                    c.groups.push(Group::default());
                }
                let g = &mut c.groups[selected as usize];
                g.name = d.get_group_name().trim().into();
                g.apps = apps;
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
        show_dialog(&ui, dialog, slot)
    }

    fn update_action(&self, i: i32, delta: Option<i32>) {
        let Some(ui) = self.window.borrow().upgrade() else {
            return;
        };
        let mut c = self.config.borrow().clone();
        let kind = ui.get_action_kind();
        if kind >= 2 {
            let t = &mut c.mouse.triggers[trigger_index(kind, i)];
            t.enabled = !t.enabled;
        } else {
            let group = group_index(&ui.global::<MouseSettings>(), &c.mouse);
            let list = list_mut(&mut c, kind, group);
            if let Some(delta) = delta {
                modify(list, i, delta);
            } else {
                let a = &mut list[i as usize];
                a.enabled = !a.enabled;
            }
        }
        if let Err(e) = self.save(c, None) {
            self.message("无法保存动作", &e.to_string());
        }
    }

    fn edit_action(self: &Rc<Self>, index: i32, slot: &Dialog<GestureDialog>) -> Result<()> {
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
            return show_dialog(&ui, dialog, slot);
        }
        let idx = group_index(&g, &self.config.borrow().mouse);
        {
            let config = self.config.borrow();
            let list = if kind == 1 {
                &config.hotkeys
            } else {
                config.mouse.list(idx)
            };
            let action = list.get(index as usize);
            if kind == 1 {
                self.bind_hotkey(&dialog);
                if let Some(a) = action {
                    dialog.set_hotkey(a.sign.as_str().into());
                }
            } else {
                let icons = available_icons(&g.get_icons(), list, index);
                if icons.row_count() == 0 {
                    return Err("当前列表中的手势已全部使用".into());
                }
                if let Some(a) = action {
                    dialog.set_choice(
                        icons
                            .iter()
                            .position(|icon| icon.name.as_str() == a.sign)
                            .unwrap_or_default() as i32,
                    );
                }
                dialog.set_icons(icons);
            }
            if let Some(a) = action {
                dialog.set_action_name(a.name.as_str().into());
                set_steps(&dialog, &a.commands);
            } else {
                dialog.set_steps(model(std::iter::once(step(0))));
            }
        }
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
        show_dialog(&ui, dialog, slot)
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

fn show_dialog<T: ComponentHandle + 'static>(ui: &Settings, d: T, slot: &Dialog<T>) -> Result<()> {
    let parent = ui.as_weak();
    let owner = Rc::downgrade(slot);
    d.window().on_close_requested(move || {
        if let Some(ui) = parent.upgrade() {
            super::enable(&ui, true);
            focus_window(ui.window());
        }
        if let Some(slot) = owner.upgrade() {
            slot.take();
        }
        slint::CloseRequestResponse::HideWindow
    });
    super::show_child(Some(ui), &d)?;
    slot.replace(Some(d));
    Ok(())
}

fn step(op: i32) -> Instruction {
    let (cmd, _, arg) = OPS[op as usize];
    let choices = mouse::choices(cmd);
    Instruction {
        op,
        arg: arg.into(),
        options: if choices.is_empty() {
            ModelRc::default()
        } else {
            model(choices.iter().map(|p| p.1.into()))
        },
        ..Default::default()
    }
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
        let mut s = step(OPS.iter().position(|op| op.0 == row[0]).unwrap() as i32);
        s.arg = row[1].as_str().into();
        s.choice = mouse::choices(&row[0])
            .iter()
            .position(|p| p.0 == row[1])
            .unwrap_or_default() as i32;
        s.extra = row.get(2).map_or("", String::as_str).into();
        s
    })));
}

fn commands(d: &GestureDialog) -> Result<Commands> {
    if d.get_raw_mode() {
        if d.get_kind() == 2 && d.get_raw().split_whitespace().collect::<String>() == "[]" {
            return Ok(vec![]);
        }
        return mouse::parse(&d.get_raw());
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
    let weak = d.as_weak();
    d.on_change_op(move |i, op| {
        if let Some(d) = weak.upgrade() {
            d.get_steps().set_row_data(i as usize, step(op));
            d.invoke_validate();
        }
    });
    let weak = d.as_weak();
    d.on_modify(move |i, move_by| {
        if let Some(d) = weak.upgrade() {
            let mut rows = d.get_steps().iter().collect::<Vec<_>>();
            if i < 0 {
                rows.push(step(0));
            } else if rows.len() > 1 || d.get_kind() == 2 {
                modify(&mut rows, i, move_by);
            }
            d.set_steps(model(rows.into_iter()));
            d.invoke_validate();
        }
    });
}
