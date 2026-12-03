use crate::model::UsageTotals;
use crate::util::now_unix;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use tokio_rusqlite::{Connection, OptionalExtension, params, rusqlite};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub profile: String,
    pub protocol: String,
    pub system_prompt: String,
    pub kind: String,
    pub observer_session: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub status: String,
    pub usage: UsageTotals,
}

#[derive(Clone, Debug)]
pub struct NewSession {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub profile: String,
    pub protocol: String,
    pub system_prompt: String,
    pub kind: String,
    pub observer_session: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredEvent {
    pub seq: i64,
    pub kind: String,
    pub payload: Value,
    pub at: i64,
}

#[derive(Clone)]
pub struct SessionStore {
    conn: Connection,
}

fn sql_err<E: std::fmt::Display>(error: E) -> anyhow::Error {
    anyhow!("SQLite 错误: {error}")
}

impl SessionStore {
    pub async fn open(path: &Path) -> Result<Arc<Self>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建数据库目录失败: {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .await
            .map_err(sql_err)
            .with_context(|| format!("打开数据库失败: {}", path.display()))?;
        let store = Arc::new(Self { conn });
        store.initialize().await?;
        Ok(store)
    }

    pub async fn open_in_memory() -> Result<Arc<Self>> {
        let conn = Connection::open_in_memory().await.map_err(sql_err)?;
        let store = Arc::new(Self { conn });
        store.initialize().await?;
        Ok(store)
    }

    async fn initialize(&self) -> Result<()> {
        self.conn
            .call(|conn| -> rusqlite::Result<()> {
                conn.execute_batch(
                    r#"
                    PRAGMA journal_mode = WAL;
                    PRAGMA synchronous = NORMAL;
                    PRAGMA busy_timeout = 5000;
                    PRAGMA foreign_keys = ON;

                    CREATE TABLE IF NOT EXISTS sessions (
                        id TEXT PRIMARY KEY,
                        title TEXT NOT NULL,
                        cwd TEXT NOT NULL,
                        profile TEXT NOT NULL,
                        protocol TEXT NOT NULL,
                        system_prompt TEXT NOT NULL,
                        kind TEXT NOT NULL DEFAULT 'main',
                        observer_session TEXT,
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        status TEXT NOT NULL DEFAULT 'idle',
                        usage_json TEXT NOT NULL DEFAULT '{}'
                    );

                    CREATE TABLE IF NOT EXISTS events (
                        session_id TEXT NOT NULL,
                        seq INTEGER NOT NULL,
                        kind TEXT NOT NULL,
                        payload TEXT NOT NULL,
                        created_at INTEGER NOT NULL,
                        PRIMARY KEY (session_id, seq),
                        FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
                    );

                    CREATE INDEX IF NOT EXISTS idx_events_session
                        ON events(session_id, seq);
                    CREATE INDEX IF NOT EXISTS idx_sessions_updated
                        ON sessions(updated_at DESC);
                    "#,
                )?;
                Ok(())
            })
            .await
            .map_err(sql_err)
    }

    pub async fn create_session(&self, new: NewSession) -> Result<SessionRecord> {
        let now = now_unix();
        let id = new.id.clone();
        let title = new.title.clone();
        let cwd = new.cwd.clone();
        let profile = new.profile.clone();
        let protocol = new.protocol.clone();
        let system_prompt = new.system_prompt.clone();
        let kind = new.kind.clone();
        let observer = new.observer_session.clone();
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                conn.execute(
                    "INSERT INTO sessions
                        (id, title, cwd, profile, protocol, system_prompt, kind, observer_session,
                         created_at, updated_at, status, usage_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, 'idle', '{}')",
                    params![
                        id,
                        title,
                        cwd,
                        profile,
                        protocol,
                        system_prompt,
                        kind,
                        observer,
                        now
                    ],
                )?;
                Ok(())
            })
            .await
            .map_err(sql_err)?;
        self.get_session(&new.id)
            .await?
            .context("新建会话后无法读取会话记录")
    }

    pub async fn get_session(&self, id: &str) -> Result<Option<SessionRecord>> {
        let id = id.to_string();
        self.conn
            .call(move |conn| -> rusqlite::Result<Option<SessionRecord>> {
                let row = conn
                    .query_row(
                        "SELECT id, title, cwd, profile, protocol, system_prompt, kind,
                                observer_session, created_at, updated_at, status, usage_json
                         FROM sessions WHERE id = ?1",
                        params![id],
                        row_to_session,
                    )
                    .optional()?;
                Ok(row)
            })
            .await
            .map_err(sql_err)
    }

    pub async fn list_sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let limit = limit.max(1) as i64;
        self.conn
            .call(move |conn| -> rusqlite::Result<Vec<SessionRecord>> {
                let mut stmt = conn.prepare(
                    "SELECT id, title, cwd, profile, protocol, system_prompt, kind,
                            observer_session, created_at, updated_at, status, usage_json
                     FROM sessions ORDER BY updated_at DESC LIMIT ?1",
                )?;
                let rows = stmt
                    .query_map(params![limit], row_to_session)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(sql_err)
    }

    pub async fn append_event(&self, session_id: &str, kind: &str, payload: &Value) -> Result<i64> {
        let session_id = session_id.to_string();
        let kind = kind.to_string();
        let payload = serde_json::to_string(payload).context("序列化事件失败")?;
        let now = now_unix();
        self.conn
            .call(move |conn| -> rusqlite::Result<i64> {
                let tx = conn.transaction()?;
                let seq: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT INTO events (session_id, seq, kind, payload, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![session_id, seq, kind, payload, now],
                )?;
                tx.execute(
                    "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                    params![now, session_id],
                )?;
                tx.commit()?;
                Ok(seq)
            })
            .await
            .map_err(sql_err)
    }

    pub async fn load_events(&self, session_id: &str) -> Result<Vec<StoredEvent>> {
        let session_id = session_id.to_string();
        self.conn
            .call(move |conn| -> rusqlite::Result<Vec<StoredEvent>> {
                let mut stmt = conn.prepare(
                    "SELECT seq, kind, payload, created_at FROM events
                     WHERE session_id = ?1 ORDER BY seq ASC",
                )?;
                let rows = stmt
                    .query_map(params![session_id], |row| {
                        let payload: String = row.get(2)?;
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            payload,
                            row.get::<_, i64>(3)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let events = rows
                    .into_iter()
                    .map(|(seq, kind, payload, at)| {
                        let payload = serde_json::from_str(&payload).unwrap_or(Value::Null);
                        StoredEvent {
                            seq,
                            kind,
                            payload,
                            at,
                        }
                    })
                    .collect::<Vec<_>>();
                Ok(events)
            })
            .await
            .map_err(sql_err)
    }

    pub async fn recent_events(&self, session_id: &str, limit: usize) -> Result<Vec<StoredEvent>> {
        let session_id = session_id.to_string();
        let limit = limit.max(1) as i64;
        self.conn
            .call(move |conn| -> rusqlite::Result<Vec<StoredEvent>> {
                let mut stmt = conn.prepare(
                    "SELECT seq, kind, payload, created_at FROM events
                     WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![session_id, limit], |row| {
                        let payload: String = row.get(2)?;
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            payload,
                            row.get::<_, i64>(3)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let mut events = rows
                    .into_iter()
                    .map(|(seq, kind, payload, at)| {
                        let payload = serde_json::from_str(&payload).unwrap_or(Value::Null);
                        StoredEvent {
                            seq,
                            kind,
                            payload,
                            at,
                        }
                    })
                    .collect::<Vec<_>>();
                events.reverse();
                Ok(events)
            })
            .await
            .map_err(sql_err)
    }

    pub async fn set_status(&self, session_id: &str, status: &str) -> Result<()> {
        let session_id = session_id.to_string();
        let status = status.to_string();
        let now = now_unix();
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                conn.execute(
                    "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![status, now, session_id],
                )?;
                Ok(())
            })
            .await
            .map_err(sql_err)
    }

    pub async fn set_title(&self, session_id: &str, title: &str) -> Result<()> {
        let session_id = session_id.to_string();
        let title = title.to_string();
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                conn.execute(
                    "UPDATE sessions SET title = ?1 WHERE id = ?2",
                    params![title, session_id],
                )?;
                Ok(())
            })
            .await
            .map_err(sql_err)
    }

    pub async fn add_usage(
        &self,
        session_id: &str,
        usage: &crate::model::Usage,
    ) -> Result<UsageTotals> {
        let session_id = session_id.to_string();
        let usage = usage.clone();
        self.conn
            .call(move |conn| -> rusqlite::Result<UsageTotals> {
                let json: String = conn.query_row(
                    "SELECT usage_json FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )?;
                let mut totals: UsageTotals = serde_json::from_str(&json).unwrap_or_default();
                totals.add(&usage);
                let updated = serde_json::to_string(&totals).unwrap_or_else(|_| "{}".to_string());
                conn.execute(
                    "UPDATE sessions SET usage_json = ?1, updated_at = ?2 WHERE id = ?3",
                    params![updated, now_unix(), session_id],
                )?;
                Ok(totals)
            })
            .await
            .map_err(sql_err)
    }
}

fn row_to_session(
    row: &tokio_rusqlite::rusqlite::Row<'_>,
) -> tokio_rusqlite::rusqlite::Result<SessionRecord> {
    let usage_json: String = row.get(11)?;
    let usage: UsageTotals = serde_json::from_str(&usage_json).unwrap_or_default();
    Ok(SessionRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        cwd: row.get(2)?,
        profile: row.get(3)?,
        protocol: row.get(4)?,
        system_prompt: row.get(5)?,
        kind: row.get(6)?,
        observer_session: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
        status: row.get(10)?,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> Arc<SessionStore> {
        SessionStore::open_in_memory().await.unwrap()
    }

    fn new_session() -> NewSession {
        NewSession {
            id: "s1".to_string(),
            title: "test".to_string(),
            cwd: ".".to_string(),
            profile: "p".to_string(),
            protocol: "openai_chat".to_string(),
            system_prompt: "system".to_string(),
            kind: "main".to_string(),
            observer_session: None,
        }
    }

    #[tokio::test]
    async fn appends_events_in_order() {
        let store = store().await;
        store.create_session(new_session()).await.unwrap();
        let a = store
            .append_event("s1", "user_message", &serde_json::json!({"text": "a"}))
            .await
            .unwrap();
        let b = store
            .append_event("s1", "user_message", &serde_json::json!({"text": "b"}))
            .await
            .unwrap();
        assert_eq!(a, 1);
        assert_eq!(b, 2);
        let events = store.load_events("s1").await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].payload["text"], "a");
    }

    #[tokio::test]
    async fn persists_usage_totals() {
        let store = store().await;
        store.create_session(new_session()).await.unwrap();
        let usage = crate::model::Usage {
            input_tokens: 100,
            output_tokens: 20,
            cached_tokens: 80,
            total_tokens: 120,
            reported: true,
            ..Default::default()
        };
        let totals = store.add_usage("s1", &usage).await.unwrap();
        assert_eq!(totals.requests, 1);
        assert_eq!(totals.cached_tokens, 80);
        let session = store.get_session("s1").await.unwrap().unwrap();
        assert_eq!(session.usage.input_tokens, 100);
    }
}
