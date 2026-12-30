use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const DAY: i64 = 86_400_000_000;
const LIMIT: i64 = 1 << 30;
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

pub struct Cache {
    pub db: Connection,
    dir: PathBuf,
}

pub struct Speech {
    pub scope: String,
    pub language: String,
    pub text: String,
}

impl Cache {
    pub fn open(data: &Path) -> Result<Self> {
        let dir = data.join("wav");
        fs::create_dir_all(&dir)?;
        let db = Connection::open(data.join("studio.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
            digest BLOB PRIMARY KEY, expires INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tokens (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, digest BLOB UNIQUE NOT NULL,
            prefix TEXT NOT NULL, created_at INTEGER DEFAULT (unixepoch())
        );
        CREATE TABLE IF NOT EXISTS clips (
            id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL,
            language TEXT NOT NULL, text TEXT NOT NULL, bytes INTEGER NOT NULL,
            expires INTEGER NOT NULL, UNIQUE(scope,language,text)
        );
        CREATE INDEX IF NOT EXISTS expiry ON clips(expires);
        CREATE INDEX IF NOT EXISTS history ON clips(scope,expires);",
        )?;
        // Reconcile interrupted file writes before accepting requests.
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|x| x != "wav") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|x| x.to_str())
                .and_then(|x| x.parse::<i64>().ok())
            else {
                continue;
            };
            if !db
                .prepare_cached("SELECT 1 FROM clips WHERE id=? AND bytes=?")?
                .exists(params![id, path.metadata()?.len()])?
            {
                fs::remove_file(path)?;
            }
        }
        let cache = Self { db, dir };
        for id in cache.ids("SELECT id FROM clips", [])? {
            if !cache.path(id).try_exists()? {
                cache.db.execute("DELETE FROM clips WHERE id=?", [id])?;
            }
        }
        cache.purge(now())?;
        Ok(cache)
    }

    fn path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("{id}.wav"))
    }
    fn ids(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<i64>> {
        Ok(self
            .db
            .prepare(sql)?
            .query_map(args, |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    fn remove(&self, id: i64) -> Result<()> {
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.db.execute("DELETE FROM clips WHERE id=?", [id])?;
        Ok(())
    }
    pub fn purge(&self, at: i64) -> Result<()> {
        for id in self.ids("SELECT id FROM clips WHERE expires<=?", [at])? {
            self.remove(id)?;
        }
        Ok(())
    }
    pub fn revoke(&self, id: &str) -> Result<bool> {
        if self.db.execute("DELETE FROM tokens WHERE id=?", [id])? == 0 {
            return Ok(false);
        }
        for clip in self.ids("SELECT id FROM clips WHERE scope=?", [id])? {
            self.remove(clip)?;
        }
        Ok(true)
    }
    pub fn hit(&self, key: &Speech) -> Result<Option<(i64, File)>> {
        let at = now();
        let id = self.db.query_row("UPDATE clips SET expires=? WHERE scope=? AND language=? AND text=? AND expires>? RETURNING id",
            params![at+DAY, key.scope, key.language, key.text, at], |r| r.get::<_,i64>(0)).optional()?;
        id.map(|i| Ok((i, File::open(self.path(i))?))).transpose()
    }
    pub fn replay(&self, id: i64, renew: bool) -> Result<Option<File>> {
        let at = now();
        if !self
            .db
            .prepare_cached("SELECT 1 FROM clips WHERE id=? AND scope='studio' AND expires>?")?
            .exists([id, at])?
        {
            return Ok(None);
        }
        if renew {
            self.db
                .execute("UPDATE clips SET expires=? WHERE id=?", [at + DAY, id])?;
        }
        Ok(Some(File::open(self.path(id))?))
    }
    pub fn store(&mut self, key: &Speech, wav: &[u8]) -> Result<i64> {
        self.insert(key, wav, LIMIT)
    }
    fn insert(&mut self, key: &Speech, wav: &[u8], limit: i64) -> Result<i64> {
        if !matches!(key.scope.as_str(), "studio" | "admin") {
            ensure!(
                self.db
                    .prepare("SELECT 1 FROM tokens WHERE id=?")?
                    .exists([&key.scope])?,
                "Token 已撤销。"
            );
        }
        let at = now();
        self.purge(at)?;
        let size = wav.len() as i64;
        ensure!(size <= limit, "音频超过缓存上限。");
        let mut total: i64 =
            self.db
                .query_row("SELECT coalesce(sum(bytes),0) FROM clips", [], |r| r.get(0))?;
        while total + size > limit {
            let (id, bytes): (i64, i64) = self.db.query_row(
                "SELECT id,bytes FROM clips ORDER BY expires,id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            self.remove(id)?;
            total -= bytes;
        }
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO clips(scope,language,text,bytes,expires) VALUES(?,?,?,?,?)",
            params![key.scope, key.language, key.text, size, at + DAY],
        )?;
        let id = tx.last_insert_rowid();
        let path = self.dir.join(format!("{id}.wav"));
        if let Err(e) = fs::write(&path, wav)
            .map_err(anyhow::Error::from)
            .and_then(|_| Ok(tx.commit()?))
        {
            let _ = fs::remove_file(path);
            return Err(e);
        }
        Ok(id)
    }
    pub fn history(&self, limit: usize) -> Result<Value> {
        let at = now();
        let mut stmt = self.db.prepare("SELECT id,language,text,expires,bytes FROM clips WHERE scope='studio' AND expires>? ORDER BY expires DESC,id DESC LIMIT ?")?;
        let mut items: Vec<Value> = stmt.query_map(params![at, limit+1], |r| Ok(json!({
            "id":r.get::<_,i64>(0)?, "voice":crate::VOICE, "language":r.get::<_,String>(1)?, "text":r.get::<_,String>(2)?,
            "expires_at":r.get::<_,i64>(3)?, "duration":(r.get::<_,i64>(4)?-44) as f64/48000.0
        })))?.collect::<rusqlite::Result<_>>()?;
        let more = items.len() > limit;
        items.truncate(limit);
        Ok(json!({"items":items,"now":at,"more":more}))
    }
}

#[test]
fn expiry_and_shared_lru() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("k2-{}", rand::random::<u64>()));
    let mut c = Cache::open(&dir)?;
    let key = |scope: &str, language: &str| Speech {
        scope: scope.into(),
        language: language.into(),
        text: "test".into(),
    };
    let zh = key("studio", "zh");
    let first = c.insert(&zh, &[1; 50], 100)?;
    let second = c.insert(&key("admin", "ja"), &[2; 50], 100)?;
    assert!(c.replay(second, true)?.is_none());
    c.db.execute(
        "UPDATE clips SET expires=? WHERE id=?",
        [now() + 1_000_000, second],
    )?;
    assert_eq!(c.hit(&zh)?.unwrap().0, first);
    let before = now();
    let third = c.insert(&key("studio", "en"), &[3; 50], 100)?;
    assert!(!c.path(second).exists() && c.path(first).exists());
    assert_eq!(c.history(1)?["more"], true);
    c.purge(before + DAY - 1)?;
    assert!(c.path(third).exists());
    c.purge(now() + DAY)?;
    assert!(c.hit(&zh)?.is_none() && !c.path(third).exists());
    drop(c);
    fs::remove_dir_all(dir)?;
    Ok(())
}
