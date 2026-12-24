use super::*;

#[test]
fn available_gestures_follow_the_edited_list() {
    let all = icons();
    let mut c = crate::settings::Config::default();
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
