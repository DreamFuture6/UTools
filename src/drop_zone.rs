//! 仅配置随设置保存，文件路径和文本只由本次运行的拖拽区持有。
use crate::{
    DropZone, Result, ZoneItem,
    mouse::Config,
    utils::{cursor_position, fit_position, model, notify, work_area},
};
use slint::{ComponentHandle, SharedString, winit_030::WinitWindowAccessor};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
};

#[cfg(windows)]
mod native;

fn hover(ui: &DropZone, x: i32, y: i32, files: bool) -> i32 {
    let pos = ui.window().position();
    let scale = ui.window().scale_factor();
    ui.invoke_hover(
        (x - pos.x) as f32 / scale,
        (y - pos.y) as f32 / scale,
        files,
    )
}

#[derive(Debug, PartialEq)]
enum Entry {
    Text(String),
    Files(Vec<PathBuf>),
}

fn file_icon(path: &Path) -> i32 {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "svg" | "ico"
        | "heic" => 5,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" => 6,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" => 7,
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" => 8,
        "doc" | "docx" | "txt" | "rtf" | "md" | "odt" | "log" | "wps" => 9,
        "xls" | "xlsx" | "csv" | "ods" | "et" => 10,
        "ppt" | "pptx" | "odp" | "dps" => 11,
        "rs" | "c" | "cpp" | "h" | "py" | "js" | "ts" | "html" | "css" | "java" | "json"
        | "xml" | "toml" | "slint" => 12,
        "exe" | "msi" | "lnk" | "app" | "bat" => 13,
        "pdf" => 14,
        _ if path.is_dir() => 4,
        _ => 3,
    }
}

fn name(path: &Path) -> SharedString {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().as_ref().into()
}

fn file_key<'a>(path: &'a Path, scratch: &'a mut PathBuf) -> &'a Path {
    if !cfg!(windows) {
        return path;
    }
    path.clone_into(scratch);
    scratch.as_mut_os_str().make_ascii_lowercase();
    scratch
}

fn prune_files(files: &mut Vec<PathBuf>) -> bool {
    files.retain(|p| p.try_exists().unwrap_or(true));
    !files.is_empty()
}

impl Entry {
    fn view(&self) -> ZoneItem {
        let (icon, caption) = match self {
            Self::Text(text) => {
                let line = text.trim().lines().next().unwrap_or("空文本");
                let end = line.char_indices().nth(80).map_or(line.len(), |(i, _)| i);
                (1, line[..end].into())
            }
            Self::Files(files) if files.len() == 1 => (file_icon(&files[0]), name(&files[0])),
            Self::Files(files) => (2, format!("{} 个文件", files.len()).into()),
        };
        ZoneItem { icon, caption }
    }
}

#[derive(Default)]
struct Grid(Vec<Option<Entry>>);

impl Grid {
    fn preview(&self, index: usize) -> SharedString {
        let Some(Some(Entry::Files(files))) = self.0.get(index) else {
            return SharedString::default();
        };
        let mut lines: Vec<_> = files.iter().take(10).map(|p| name(p)).collect();
        if files.len() > 10 {
            lines.push("…".into());
        }
        lines.join("\n").into()
    }

    fn resize(&mut self, capacity: usize) {
        self.0.retain(Option::is_some);
        self.0.resize_with(capacity, || None);
    }

    fn prune_at(&mut self, index: usize) -> bool {
        let Some(Some(Entry::Files(files))) = self.0.get_mut(index) else {
            return false;
        };
        let count = files.len();
        if !prune_files(files) {
            self.0[index] = None;
        } else if files.len() != count {
            self.dedup_files(index);
        } else {
            return false;
        }
        true
    }

    fn prune(&mut self) {
        for i in 0..self.0.len() {
            self.prune_at(i);
        }
    }

    fn set_text(&mut self, index: usize, text: String) {
        let entry = Some(Entry::Text(text));
        if let Some(slot @ (None | Some(Entry::Text(_)))) = self.0.get(index)
            && *slot != entry
        {
            match self.0.iter().position(|s| *s == entry) {
                Some(old) if slot.is_none() => self.0.swap(old, index),
                Some(_) => self.0[index] = None,
                None => self.0[index] = entry,
            }
        }
    }

    // 组内按路径去重。仅当成员完全相同时，移动原条目并保留其顺序。
    fn dedup_files(&mut self, index: usize) {
        let Some(Entry::Files(files)) = &mut self.0[index] else {
            return;
        };
        let mut scratch = PathBuf::new();
        let mut keys = HashSet::with_capacity(files.len());
        files.retain(|p| keys.insert(file_key(p, &mut scratch).to_owned()));
        for (i, slot) in self.0.iter_mut().enumerate() {
            if i != index
                && let Some(Entry::Files(group)) = slot
                && group.len() == keys.len()
                && group
                    .iter()
                    .all(|p| keys.contains(file_key(p, &mut scratch)))
            {
                self.0[index] = slot.take();
                break;
            }
        }
    }

    fn insert(&mut self, index: usize, entry: Entry) -> bool {
        match (self.0.get_mut(index), entry) {
            (Some(None), Entry::Text(text)) => {
                self.set_text(index, text);
                return true;
            }
            (Some(slot @ None), files @ Entry::Files(_)) => *slot = Some(files),
            (Some(Some(Entry::Files(dst))), Entry::Files(src)) => dst.extend(src),
            _ => return false,
        }
        self.dedup_files(index);
        true
    }

    fn place(&mut self, from: usize, to: i32, side: i32) {
        if to == -1 {
            if let Some(slot) = self.0.get_mut(from) {
                *slot = None;
            }
            return;
        }
        let to = to as usize;
        let Ok([source, target]) = self.0.get_disjoint_mut([from, to]) else {
            return;
        };
        if side != 0 {
            // 方块左右两侧是插入位置，中央才合并文件。
            let slot = self.0.remove(from);
            self.0
                .insert(to + usize::from(side > 0) - usize::from(from < to), slot);
        } else if let (Some(Entry::Files(src)), Some(Entry::Files(dst))) = (source, target) {
            dst.append(src);
            self.0[from] = None;
            self.dedup_files(to);
        } else {
            self.0.swap(from, to);
        }
    }
}

#[derive(Default)]
pub struct Zone {
    enabled: Cell<bool>,
    shape: Cell<(u8, u8)>,
    grid: RefCell<Grid>,
    window: RefCell<slint::Weak<DropZone>>,
}

impl Zone {
    pub fn configure(&self, config: &Config, resized: bool) {
        self.enabled.set(config.zone_enabled);
        if !config.zone_enabled {
            self.hide();
        }
        let shape = (config.zone_rows, config.zone_columns);
        if self.shape.replace(shape) == shape {
            if resized && let Some(ui) = self.window.borrow().upgrade() {
                self.position(&ui, false);
            }
            return;
        }
        let mut grid = self.grid.borrow_mut();
        grid.prune();
        grid.resize(usize::from(shape.0 * shape.1));
        drop(grid);
        if let Some(ui) = self.window.borrow().upgrade() {
            ui.set_current(-1);
            self.refresh(&ui);
            self.position(&ui, false);
        }
    }

    fn refresh(&self, ui: &DropZone) {
        let grid = self.grid.borrow();
        let slots = &grid.0;
        ui.set_count(slots.iter().flatten().count() as i32);
        ui.set_items(model(
            slots
                .iter()
                .map(|item| item.as_ref().map(Entry::view).unwrap_or_default()),
        ));
    }

    fn receive(&self, ui: &DropZone, mut entry: Entry) -> bool {
        if let Entry::Files(files) = &mut entry
            && !prune_files(files)
        {
            return false;
        }
        let index = ui.get_external() as usize;
        if !self.enabled.get() || !self.grid.borrow_mut().insert(index, entry) {
            return false;
        }
        self.refresh(ui);
        true
    }

    fn open(&self, ui: &DropZone, index: i32, member: i32) {
        let mut grid = self.grid.borrow_mut();
        let i = index as usize;
        let target = match grid.0.get(i) {
            Some(Some(Entry::Text(text))) => {
                ui.set_draft(text.as_str().into());
                ui.set_current(index);
                return;
            }
            // 清理失效路径前记住用户点击的文件，避免错开到下一项。
            Some(Some(Entry::Files(paths))) => paths.get(member as usize).cloned(),
            _ => return,
        };
        let changed = grid.prune_at(i);
        let paths = match &grid.0[i] {
            Some(Entry::Files(paths)) => paths.as_slice(),
            _ => &[],
        };
        if paths.len() > 1 {
            ui.set_members(model(paths.iter().map(|p| name(p))));
            ui.set_current(index);
        } else {
            ui.set_current(-1);
        }
        let file = if member < 0 && paths.len() == 1 {
            Some(paths[0].clone())
        } else {
            target.filter(|p| !changed || paths.contains(p))
        };
        drop(grid);
        if changed {
            self.refresh(ui);
        }
        if let Some(file) = file {
            #[cfg(windows)]
            native::open(&file);
            #[cfg(not(windows))]
            let _ = std::process::Command::new(if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            })
            .arg(file)
            .spawn();
        }
    }

    #[cfg(not(windows))]
    fn bind_files(self: &Rc<Self>, ui: &DropZone) {
        use slint::winit_030::{EventResult, winit::event::WindowEvent};
        let pending = Rc::new(RefCell::new(Vec::new()));
        let (zone, weak) = (self.clone(), ui.as_weak());
        ui.window().on_winit_window_event(move |window, event| {
            if let WindowEvent::DroppedFile(path) = event {
                pending.borrow_mut().push(path.clone());
                if pending.borrow().len() == 1 {
                    let (files, zone, weak) = (pending.clone(), zone.clone(), weak.clone());
                    let pt = cursor_position(window);
                    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                        let paths = files.take();
                        if let Some(ui) = weak.upgrade()
                            && hover(&ui, pt.x, pt.y, true) >= 0
                        {
                            zone.receive(&ui, Entry::Files(paths));
                            ui.set_external(-1);
                        }
                    });
                }
            }
            EventResult::Propagate
        });
    }

    fn position(&self, ui: &DropZone, follow: bool) {
        let (rows, columns) = self.shape.get();
        ui.set_rows(rows.into());
        ui.set_columns(columns.into());
        let window = ui.window();
        let mut pos = if follow {
            cursor_position(window)
        } else {
            window.position()
        };
        window.with_winit_window(|w| {
            let Some(area @ (_, _, width, height, scale)) = work_area(w, pos) else {
                return;
            };
            let unit = ui.global::<crate::Theme>().get_unit();
            let scale = scale * unit;
            let cell = 94f32
                .min((width as f32 / scale - 24.) / columns as f32)
                .min((height as f32 / scale - 92.) / rows as f32)
                .floor()
                .max(40.);
            ui.set_cell(cell * unit);
            let size = slint::LogicalSize::new(
                (columns as f32 * cell + 24.).max(184.),
                rows as f32 * cell + 92.,
            )
            .to_physical(scale);
            if follow {
                pos.x -= size.width as i32 / 2;
                pos.y -= size.height as i32 / 2;
            }
            window.set_position(fit_position(pos, size, area));
            window.set_size(size);
        });
    }

    fn hide(&self) -> bool {
        self.window
            .take()
            .upgrade()
            .is_some_and(|ui| ui.hide().is_ok())
    }

    pub fn toggle(self: &Rc<Self>) {
        if !self.hide() {
            self.show();
        }
    }

    pub fn show(self: &Rc<Self>) {
        if !self.enabled.get() {
            return;
        }
        let zone = self.clone();
        let _ = slint::spawn_local(async move {
            if let Err(e) = zone.present().await {
                notify("打开拖拽区失败", &e.to_string());
            }
        });
    }

    async fn present(self: &Rc<Self>) -> Result<()> {
        self.grid.borrow_mut().prune();
        if let Some(ui) = self.window.borrow().upgrade() {
            ui.window().set_minimized(false);
            if !ui.get_editing() {
                ui.set_current(-1);
            }
            self.refresh(&ui);
            self.position(&ui, true);
            return Ok(());
        }
        let ui = crate::settings::themed(DropZone::new()?);
        self.window.replace(ui.as_weak());
        let window = ui.window().winit_window().await?;
        if !self.enabled.get() || self.window.borrow().upgrade().is_none() {
            return Ok(());
        }
        #[cfg(windows)]
        {
            crate::utils::prepare_tool_window(&window);
            native::register(&window, &ui, self)?;
        }
        #[cfg(not(windows))]
        self.bind_files(&ui);
        let zone = self.clone();
        ui.on_preview(move |i| zone.grid.borrow().preview(i as usize));
        ui.on_move_window(move || {
            let _ = window.drag_window();
        });
        let zone = self.clone();
        ui.on_place(move |from, to, side| {
            zone.update_grid(|g| g.place(from as usize, to, side));
        });
        let zone = self.clone();
        ui.on_clear(move || zone.update_grid(|g| g.0.fill_with(|| None)));
        let (zone, weak) = (self.clone(), ui.as_weak());
        ui.on_open(move |i, j| {
            if let Some(ui) = weak.upgrade() {
                zone.open(&ui, i, j);
            }
        });
        let zone = self.clone();
        ui.on_save(move |i, text| {
            zone.update_grid(|g| g.set_text(i as usize, text.to_string()));
        });
        self.refresh(&ui);
        self.position(&ui, true);
        ui.show()?;
        Ok(())
    }

    fn update_grid(&self, edit: impl FnOnce(&mut Grid)) {
        if let Some(ui) = self.window.borrow().upgrade() {
            edit(&mut self.grid.borrow_mut());
            self.refresh(&ui);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_text_moves_on_drop_but_not_on_edit() {
        let mut grid = Grid::default();
        grid.resize(4);
        let original = "相同标题\n正文";
        assert!(grid.insert(2, Entry::Text(original.into())));
        assert!(grid.insert(0, Entry::Text(original.into())));
        assert!(grid.0[2].is_none());
        assert_eq!(grid.0[0], Some(Entry::Text(original.into())));
        assert!(grid.insert(1, Entry::Text("相同标题\n另一段".into())));
        assert!(grid.0[1].is_some());
        grid.set_text(1, original.into());
        grid.set_text(0, original.into());
        assert!(grid.0[1].is_none());
        assert_eq!(grid.0[0], Some(Entry::Text(original.into())));
        let title = "文".repeat(80);
        let text = Entry::Text(format!("{title}尾"));
        assert_eq!(text.view().caption, title.as_str());
    }

    #[test]
    fn only_identical_entries_move_to_the_drop_target() {
        let mut grid = Grid::default();
        grid.resize(9);
        let files = |names: &[&str]| Entry::Files(names.iter().map(PathBuf::from).collect());
        grid.insert(3, files(&["a/x", "a/x", "b/x"]));
        grid.insert(1, files(&["a/x"]));
        grid.insert(2, files(&["b/x", "c"]));
        grid.insert(4, files(&["a/x", "b/x", "c"]));
        grid.insert(0, files(&["b/x", "a/x"]));
        assert!(grid.0[3].is_none());
        assert_eq!(grid.0[0], Some(files(&["a/x", "b/x"])));
        assert_eq!(grid.0[1], Some(files(&["a/x"])));
        assert_eq!(grid.0[2], Some(files(&["b/x", "c"])));
        assert_eq!(grid.0[4], Some(files(&["a/x", "b/x", "c"])));
        #[cfg(windows)]
        {
            grid.insert(5, files(&[r"A\X"]));
            assert!(grid.0[1].is_none());
            assert_eq!(grid.0[5], Some(files(&["a/x"])));
        }
        grid.place(2, 0, 0);
        assert_eq!(grid.0[0], Some(files(&["a/x", "b/x", "c"])));
        assert!(grid.0[2].is_none() && grid.0[4].is_none());
        grid.insert(0, files(&["c", "d"]));
        assert_eq!(grid.0[0], Some(files(&["a/x", "b/x", "c", "d"])));
        assert_eq!(grid.0.iter().flatten().count(), 2);
    }

    #[test]
    fn group_preview_limits_names_and_marks_overflow() {
        for n in [2, 10, 11, 20] {
            let paths = (1..=n)
                .map(|i| PathBuf::from(format!("folder/{i}.txt")))
                .collect();
            let grid = Grid(vec![Some(Entry::Files(paths))]);
            let preview = grid.preview(0);
            assert_eq!(preview.lines().count(), n.min(11));
            assert_eq!(preview.lines().next(), Some("1.txt"));
            assert_eq!(preview.ends_with('…'), n > 10);
            assert_eq!(preview.contains("10.txt"), n >= 10);
            assert!(!preview.contains("11.txt"));
        }
    }

    #[test]
    fn merge_move_and_remove_only_paths() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let other = tempfile::NamedTempFile::new()?;
        let path = file.path().to_path_buf();
        let mut grid = Grid::default();
        grid.resize(9);
        assert!(grid.insert(0, Entry::Files(vec![path.clone()])));
        grid.insert(1, Entry::Files(vec![path.clone()]));
        assert!(grid.0[0].is_none());
        assert_eq!(grid.0[1], Some(Entry::Files(vec![path.clone()])));
        assert!(grid.insert(0, Entry::Files(vec![other.path().into()])));
        grid.place(0, 1, 0);
        assert!(grid.0[0].is_none());
        assert_eq!(
            grid.0[1],
            Some(Entry::Files(vec![path.clone(), other.path().into()]))
        );
        drop(other);
        grid.prune();
        assert_eq!(grid.0[1], Some(Entry::Files(vec![path.clone()])));
        grid.place(1, 5, 0);
        grid.place(5, -1, 0);
        assert!(grid.0.iter().all(Option::is_none));
        assert!(path.exists());
        grid.insert(3, Entry::Files(vec![path]));
        drop(file);
        grid.prune();
        assert!(grid.0[3].is_none());
        assert_eq!(file_icon(Path::new("photo.JpG")), 5);
        assert_eq!(file_icon(Path::new("other.unknown")), 3);
        Ok(())
    }

    #[test]
    fn resize_keeps_order_and_discards_overflow() {
        let mut grid = Grid::default();
        grid.resize(9);
        for i in 0..5 {
            assert!(grid.insert(i * 2, Entry::Text(i.to_string())));
        }
        grid.place(8, 0, -1);
        grid.place(1, 3, 1);
        grid.resize(4);
        grid.resize(9);
        let mut entries = grid.0.into_iter().flatten();
        for i in [4, 1, 0, 2] {
            assert_eq!(entries.next(), Some(Entry::Text(i.to_string())));
        }
        assert_eq!(entries.next(), None);
    }
}
