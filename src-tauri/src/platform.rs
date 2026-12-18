use std::path::Path;

use crate::models::TaskRecord;

pub fn open_path(path: &Path) -> Result<(), String> {
    open::that(path).map_err(|error| format!("无法打开“{}”：{error}", path.display()))
}

pub fn reveal_path(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        return open_path(path);
    }
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("explorer.exe");
        command.arg(format!("/select,{}", path.display()));
        command
            .spawn()
            .map_err(|error| format!("无法在资源管理器中定位文件：{error}"))?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let parent = path.parent().unwrap_or(path);
        open_path(parent)
    }
}

pub fn open_task(record: &TaskRecord) -> Result<(), String> {
    let Some(path) = record.expected_path() else {
        return Err("这个任务还没有确定保存位置，请稍候再试。".into());
    };
    if !path.is_file() {
        return Err("文件尚未完成，或已经被移动或删除。".into());
    }
    open_path(&path)
}

pub fn reveal_task(record: &TaskRecord) -> Result<(), String> {
    if let Some(path) = record.expected_path() {
        if path.exists() {
            return reveal_path(&path);
        }
    }
    let directory = Path::new(&record.directory);
    if directory.is_dir() {
        return open_path(directory);
    }
    Err("保存目录不存在，请检查磁盘或重新选择目录。".into())
}
