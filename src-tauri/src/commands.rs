use std::sync::Arc;

use tauri::State;

use crate::manager::Manager;
use crate::models::{
    AddTasksRequest, ProbeView, Settings, TaskRecord,
};

#[tauri::command]
pub fn list_tasks(manager: State<'_, Arc<Manager>>) -> Vec<TaskRecord> {
    manager.list_tasks()
}

#[tauri::command]
pub fn get_settings(manager: State<'_, Arc<Manager>>) -> Settings {
    manager.get_settings()
}

#[tauri::command]
pub fn update_settings(
    manager: State<'_, Arc<Manager>>,
    settings: Settings,
) -> Result<Settings, String> {
    manager.update_settings(settings)
}

#[tauri::command]
pub async fn add_tasks(
    manager: State<'_, Arc<Manager>>,
    request: AddTasksRequest,
) -> Result<Vec<TaskRecord>, String> {
    manager.add_tasks(request)
}

#[tauri::command]
pub fn pause_task(manager: State<'_, Arc<Manager>>, id: String) -> Result<(), String> {
    manager.pause_task(&id)
}

#[tauri::command]
pub fn resume_task(manager: State<'_, Arc<Manager>>, id: String) -> Result<(), String> {
    manager.resume_task(&id)
}

#[tauri::command]
pub async fn remove_task(
    manager: State<'_, Arc<Manager>>,
    id: String,
    delete_partial: bool,
) -> Result<bool, String> {
    let manager = manager.inner().clone();
    manager.remove_task(&id, delete_partial).await
}

#[tauri::command]
pub fn pause_all(manager: State<'_, Arc<Manager>>) -> Result<(), String> {
    manager.pause_all()
}

#[tauri::command]
pub fn resume_all(manager: State<'_, Arc<Manager>>) -> Result<(), String> {
    manager.resume_all()
}

#[tauri::command]
pub fn open_task(manager: State<'_, Arc<Manager>>, id: String) -> Result<(), String> {
    manager.open_task(&id)
}

#[tauri::command]
pub fn reveal_task(manager: State<'_, Arc<Manager>>, id: String) -> Result<(), String> {
    manager.reveal_task(&id)
}

#[tauri::command]
pub fn open_directory(manager: State<'_, Arc<Manager>>, path: String) -> Result<(), String> {
    manager.open_directory(&path)
}

#[tauri::command]
pub fn clear_completed(manager: State<'_, Arc<Manager>>) -> Result<usize, String> {
    manager.clear_completed()
}

#[tauri::command]
pub async fn probe_url(
    manager: State<'_, Arc<Manager>>,
    url: String,
) -> Result<ProbeView, String> {
    let manager = manager.inner().clone();
    manager.probe_url(&url).await
}
