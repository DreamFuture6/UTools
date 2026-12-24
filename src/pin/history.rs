use super::*;
use crate::{HistoryItem, PinHistory, settings, utils};
use slint::{Model, SharedString};
use std::{cmp::Reverse, sync::mpsc, thread};

fn timestamp(id: &str) -> i64 {
    id.split('-')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

// 窗口只持有当前视口附近的缩略图。串行解码，每张图开始前丢弃过时的滚动请求。
fn bind_tiles(ui: &PinHistory, dir: PathBuf) -> Result<()> {
    let (send, receive) = mpsc::channel::<std::vec::IntoIter<SharedString>>();
    let target = ui.as_weak();
    thread::Builder::new()
        .name("pin-thumbnails".into())
        .spawn(move || {
            while let Ok(mut jobs) = receive.recv() {
                while let Some(id) = jobs.next() {
                    match receive.try_recv() {
                        Ok(new) => {
                            jobs = new;
                            continue;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    let Ok(image) = load_image(&dir, &id) else {
                        continue;
                    };
                    let (w, h) = image.dimensions();
                    let scale = 320. / f64::from(w.max(h));
                    let fit = |n: u32| (f64::from(n) * scale).round().max(1.) as u32;
                    let thumb = image::imageops::thumbnail(&image, fit(w), fit(h));
                    let posted = target.upgrade_in_event_loop(move |ui| {
                        let tiles = ui.get_tiles();
                        let visible = tiles.iter().enumerate().find(|(_, t)| t.id == id);
                        if let Some((i, mut item)) = visible {
                            item.picture = image_for_ui(&thumb);
                            tiles.set_row_data(i, item);
                        }
                    });
                    if posted.is_err() {
                        return;
                    }
                }
            }
        })?;

    let weak = ui.as_weak();
    ui.on_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ids = ui.get_ids();
        let old = ui.get_tiles();
        let range = ui.get_first()..ui.get_last();
        let mut jobs = Vec::new();
        let tiles = utils::model(range.filter_map(|i| {
            let id = ids.row_data(i as usize)?;
            let ready = old
                .iter()
                .find(|t| t.id == id && t.picture.size().width > 0);
            if let Some(tile) = ready {
                return Some(tile);
            }
            jobs.push(id.clone());
            let date = chrono::DateTime::from_timestamp_nanos(timestamp(&id))
                .with_timezone(&chrono::Local);
            Some(HistoryItem {
                id,
                taken: date.format("%Y-%m-%d %H:%M:%S").to_string().into(),
                picture: Image::default(),
            })
        }));
        ui.set_tiles(tiles);
        let _ = send.send(jobs.into_iter());
    });
    Ok(())
}

impl Manager {
    pub(super) fn refresh_history(&self) {
        let Some(ui) = self.history.borrow().upgrade() else {
            return;
        };
        let closed = self.closed.borrow();
        let active = self.active.borrow();
        let records = closed
            .iter()
            .chain(active.iter().filter_map(|p| p.remembered()));
        // 缩放、透明度、恢复或关闭贴图都不会改变总数，无需重新排序。
        if records.clone().count() == ui.get_ids().row_count() {
            return;
        }
        let mut ids: Vec<_> = records.map(|r| r.id.as_str()).collect();
        ids.sort_by_key(|id| Reverse(timestamp(id)));
        ui.set_ids(utils::model(ids.into_iter().map(SharedString::from)));
    }

    pub(super) fn show_history(self: &Rc<Self>) -> Result<()> {
        if let Some(ui) = self.history.borrow().upgrade() {
            ui.window().set_minimized(false);
            focus_window(ui.window());
            return Ok(());
        }
        let ui = settings::themed(PinHistory::new()?);
        bind_tiles(&ui, self.dir.clone())?;
        self.history.replace(ui.as_weak());
        self.refresh_history();
        let (pins, weak) = (self.clone(), ui.as_weak());
        ui.on_action(move |id, action| {
            let Some(ui) = weak.upgrade() else { return };
            notify_error("贴图操作失败", pins.history_action(&ui, &id, action));
        });
        slint::spawn_local(async move {
            if let Err(e) = settings::show_window(&ui).await {
                notify("打开历史贴图失败", &e.to_string());
                return;
            }
            #[cfg(windows)]
            ui.window().with_winit_window(|w| {
                use winit::window::WindowButtons;
                w.set_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE);
                if let Ok(hwnd) = utils::win32_handle(w) {
                    utils::mark_window(hwnd, utils::IGNORE_RESIZE);
                }
            });
        })?;
        Ok(())
    }

    fn closed_index(&self, id: &str) -> Option<usize> {
        self.closed.borrow().iter().position(|r| r.id == id)
    }

    fn active_pin(&self, id: &str) -> Option<Rc<Pin>> {
        let pins = self.active.borrow();
        pins.iter().find(|p| p.record.id == id).cloned()
    }

    fn history_action(self: &Rc<Self>, ui: &PinHistory, id: &str, action: i32) -> Result<()> {
        match action {
            0 => ui.set_preview(image_for_ui(&load_image(&self.dir, id)?)),
            1 => {
                if let Some(index) = self.closed_index(id) {
                    self.restore(index)?;
                } else if let Some(pin) = self.active_pin(id) {
                    pin.ui.window().set_minimized(false);
                    focus_window(pin.ui.window());
                }
            }
            2 => utils::save_image_dialog(&load_image(&self.dir, id)?)?,
            3 => {
                let (pins, id) = (self.clone(), id.to_owned());
                settings::prompt(
                    Some(ui),
                    "删除贴图",
                    "确定删除这条贴图记录？",
                    "删除",
                    true,
                    move || notify_error("删除记录失败", pins.delete_record(&id)),
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn delete_record(&self, id: &str) -> Result<()> {
        if let Some(index) = self.closed_index(id) {
            let record = self.closed.borrow_mut().remove(index);
            self.save()
                .inspect_err(|_| self.closed.borrow_mut().insert(index, record))?;
        } else if let Some(pin) = self.active_pin(id).filter(|p| p.remember.get()) {
            pin.remember.set(false);
            self.save().inspect_err(|_| pin.remember.set(true))?;
        } else {
            return Ok(());
        }
        fs::remove_file(pin_path(&self.dir, id))?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/history.rs"]
mod tests;
