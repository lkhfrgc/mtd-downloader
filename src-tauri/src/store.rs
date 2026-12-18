use std::path::PathBuf;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{Category, Queue, Settings, TaskRecord};

pub struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("无法创建数据目录：{error}"))?;
        }
        let connection = Connection::open(path).map_err(|error| format!("无法打开任务数据库：{error}"))?;
        let store = Self { connection: Mutex::new(connection) };
        store.migrate()?;
        Ok(store)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let connection =
            Connection::open_in_memory().map_err(|error| format!("无法打开内存数据库：{error}"))?;
        let store = Self { connection: Mutex::new(connection) };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<(), String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS tasks (
                     id TEXT PRIMARY KEY,
                     payload TEXT NOT NULL,
                     created_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS settings (
                     key TEXT PRIMARY KEY,
                     payload TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS queues (
                     id TEXT PRIMARY KEY,
                     payload TEXT NOT NULL,
                     sort_order INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS categories (
                     id TEXT PRIMARY KEY,
                     payload TEXT NOT NULL,
                     sort_order INTEGER NOT NULL DEFAULT 0
                 );
                 PRAGMA user_version = 3;",
            )
            .map_err(|error| format!("无法初始化任务数据库：{error}"))
    }

    pub fn load_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        let mut statement = connection
            .prepare("SELECT payload FROM tasks ORDER BY created_at ASC, rowid ASC")
            .map_err(|error| format!("无法读取任务列表：{error}"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("无法读取任务列表：{error}"))?;
        let mut tasks = Vec::new();
        for row in rows {
            let raw = row.map_err(|error| format!("无法读取任务列表：{error}"))?;
            match serde_json::from_str::<TaskRecord>(&raw) {
                Ok(task) => tasks.push(task),
                Err(error) => eprintln!("mtd: skipped an unreadable task row: {error}"),
            }
        }
        Ok(tasks)
    }

    pub fn save_task(&self, task: &TaskRecord) -> Result<(), String> {
        let payload =
            serde_json::to_string(task).map_err(|error| format!("无法序列化任务状态：{error}"))?;
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute(
                "INSERT INTO tasks(id, payload, created_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
                params![task.id, payload, task.created_at],
            )
            .map_err(|error| format!("无法保存任务状态：{error}"))?;
        Ok(())
    }

    pub fn delete_task(&self, id: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute("DELETE FROM tasks WHERE id = ?1", params![id])
            .map_err(|error| format!("无法删除任务：{error}"))?;
        Ok(())
    }

    pub fn load_queues(&self) -> Result<Vec<Queue>, String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        let mut statement = connection
            .prepare("SELECT payload FROM queues ORDER BY sort_order ASC, rowid ASC")
            .map_err(|error| format!("无法读取队列：{error}"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("无法读取队列：{error}"))?;
        let mut queues = Vec::new();
        for row in rows {
            let raw = row.map_err(|error| format!("无法读取队列：{error}"))?;
            match serde_json::from_str::<Queue>(&raw) {
                Ok(queue) => queues.push(queue),
                Err(error) => eprintln!("mtd: skipped an unreadable queue row: {error}"),
            }
        }
        Ok(queues)
    }

    pub fn save_queue(&self, queue: &Queue) -> Result<(), String> {
        let payload = serde_json::to_string(queue).map_err(|error| format!("无法序列化队列：{error}"))?;
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute(
                "INSERT INTO queues(id, payload, sort_order) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET payload = excluded.payload,
                                              sort_order = excluded.sort_order",
                params![queue.id, payload, queue.sort_order],
            )
            .map_err(|error| format!("无法保存队列：{error}"))?;
        Ok(())
    }

    pub fn delete_queue(&self, id: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute("DELETE FROM queues WHERE id = ?1", params![id])
            .map_err(|error| format!("无法删除队列：{error}"))?;
        Ok(())
    }

    pub fn load_categories(&self) -> Result<Vec<Category>, String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        let mut statement = connection
            .prepare("SELECT payload FROM categories ORDER BY sort_order ASC, rowid ASC")
            .map_err(|error| format!("无法读取分类：{error}"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("无法读取分类：{error}"))?;
        let mut categories = Vec::new();
        for row in rows {
            let raw = row.map_err(|error| format!("无法读取分类：{error}"))?;
            match serde_json::from_str::<Category>(&raw) {
                Ok(category) => categories.push(category),
                Err(error) => eprintln!("mtd: skipped an unreadable category row: {error}"),
            }
        }
        Ok(categories)
    }

    pub fn save_category(&self, category: &Category, sort_order: i64) -> Result<(), String> {
        let payload =
            serde_json::to_string(category).map_err(|error| format!("无法序列化分类：{error}"))?;
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute(
                "INSERT INTO categories(id, payload, sort_order) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET payload = excluded.payload,
                                              sort_order = excluded.sort_order",
                params![category.id, payload, sort_order],
            )
            .map_err(|error| format!("无法保存分类：{error}"))?;
        Ok(())
    }

    pub fn delete_category(&self, id: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute("DELETE FROM categories WHERE id = ?1", params![id])
            .map_err(|error| format!("无法删除分类：{error}"))?;
        Ok(())
    }

    pub fn load_settings(&self) -> Result<Option<Settings>, String> {
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        let raw: Option<String> = connection
            .query_row("SELECT payload FROM settings WHERE key = 'main'", [], |row| row.get(0))
            .optional()
            .map_err(|error| format!("无法读取设置：{error}"))?;
        match raw {
            None => Ok(None),
            Some(raw) => serde_json::from_str::<Settings>(&raw)
                .map(Some)
                .map_err(|error| format!("设置文件已损坏：{error}")),
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), String> {
        let payload =
            serde_json::to_string(settings).map_err(|error| format!("无法序列化设置：{error}"))?;
        let connection = self.connection.lock().unwrap_or_else(|p| p.into_inner());
        connection
            .execute(
                "INSERT INTO settings(key, payload) VALUES ('main', ?1)
                 ON CONFLICT(key) DO UPDATE SET payload = excluded.payload",
                params![payload],
            )
            .map_err(|error| format!("无法保存设置：{error}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_settings_and_preserves_task_insertion_order() {
        let store = Store::open_in_memory().unwrap();
        let mut settings = Settings::default();
        settings.default_connections = 12;
        store.save_settings(&settings).unwrap();
        assert_eq!(store.load_settings().unwrap().unwrap().default_connections, 12);

        let mut first = crate::models::TaskRecord {
            id: "a".into(),
            url: "https://example.test/a.bin".into(),
            name: "a.bin".into(),
            directory: "C:/Downloads".into(),
            path: None,
            file_name: None,
            status: crate::models::TaskStatus::Queued,
            bytes: 0,
            total_bytes: None,
            speed_bps: 0,
            connections: 8,
            active_connections: 0,
            adaptive: true,
            limit_rate: 0,
            overwrite: false,
            conflict: mtd_core::ConflictPolicy::Rename,
            has_headers: false,
            sha256: None,
            error: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            completed_at: None,
            resumed_from_bytes: 0,
            queue_id: "default".into(),
            position: 0,
            auto_category: false,
            category_id: None,
            pause_reason: None,
            attempts: 0,
            retry_at: None,
        };
        let second = {
            let mut task = first.clone();
            task.id = "b".into();
            task
        };
        store.save_task(&first).unwrap();
        store.save_task(&second).unwrap();
        first.status = crate::models::TaskStatus::Completed;
        store.save_task(&first).unwrap();
        let loaded = store.load_tasks().unwrap();
        assert_eq!(loaded.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(loaded[0].status, crate::models::TaskStatus::Completed);
        store.delete_task("a").unwrap();
        assert_eq!(store.load_tasks().unwrap().len(), 1);
    }
}
