//! SQLite 剪贴板持久化存储（单文件 DELETE 模式、极低页缓存、零大 mmap）。
//!
//! 借鉴 Wox `clipboard_db.go` 的长期留存模型，同时去掉会拉高常驻内存的 256MB mmap：
//! - `PRAGMA cache_size = -512`（约 512 KiB 页缓存）
//! - `PRAGMA mmap_size = 0`（不把整个 DB 映射进常驻地址空间）
//! - 收藏条目（`is_favorite = 1`）永久免疫按天过期与最大条数清理。

use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Image,
    File,
}

impl ClipKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::File => "file",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "image" => Self::Image,
            "file" => Self::File,
            _ => Self::Text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipRecord {
    pub id: String,
    pub kind: ClipKind,
    pub content: String,
    pub content_hash: String,
    pub image_path: Option<String>,
    pub preview_path: Option<String>,
    pub icon_path: Option<String>,
    pub file_paths: Vec<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_size: Option<u64>,
    pub alias: Option<String>,
    pub source_app: Option<String>,
    pub is_favorite: bool,
    pub updated_at: i64,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardDbStats {
    pub total_count: usize,
    pub favorite_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct RemovedMediaPaths {
    pub paths: Vec<String>,
}

pub struct ClipboardDb {
    conn: Connection,
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl ClipboardDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path).map_err(|e| format!("打开剪贴板数据库失败: {e}"))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "
            PRAGMA journal_mode = DELETE;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -512;
            PRAGMA mmap_size = 0;
            PRAGMA temp_store = MEMORY;
            PRAGMA busy_timeout = 3000;

            CREATE TABLE IF NOT EXISTS clipboard_history (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                content TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                image_path TEXT,
                preview_path TEXT,
                icon_path TEXT,
                file_paths TEXT,
                width INTEGER,
                height INTEGER,
                file_size INTEGER,
                alias TEXT,
                source_app TEXT,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_clip_updated ON clipboard_history(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_clip_hash ON clipboard_history(kind, content_hash);
            CREATE INDEX IF NOT EXISTS idx_clip_kind ON clipboard_history(kind);
            CREATE INDEX IF NOT EXISTS idx_clip_fav ON clipboard_history(is_favorite);
            ",
        )
        .map_err(|e| format!("初始化剪贴板表结构失败: {e}"))?;
        // 兼容旧版本 clipboard.db：补齐 source_app 列（已存在时忽略）。
        let _ = conn.execute(
            "ALTER TABLE clipboard_history ADD COLUMN source_app TEXT",
            [],
        );
        Ok(Self { conn })
    }

    /// 若同 `(kind, content_hash)` 已存在，直接置顶其 `updated_at` 并返回已有记录 ID；
    /// 否则插入新记录。返回 `(id, inserted_new)`。
    pub fn upsert_dedup(&self, rec: &ClipRecord) -> Result<(String, bool), String> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM clipboard_history WHERE kind = ?1 AND content_hash = ?2 LIMIT 1",
                params![rec.kind.as_str(), rec.content_hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(id) = existing {
            self.conn
                .execute(
                    "UPDATE clipboard_history
                     SET updated_at = ?1, source_app = COALESCE(?2, source_app)
                     WHERE id = ?3",
                    params![rec.updated_at, rec.source_app, id],
                )
                .map_err(|e| e.to_string())?;
            return Ok((id, false));
        }

        let files_json = if rec.file_paths.is_empty() {
            None
        } else {
            serde_json::to_string(&rec.file_paths).ok()
        };

        self.conn
            .execute(
                "INSERT INTO clipboard_history (
                    id, kind, content, content_hash, image_path, preview_path, icon_path,
                    file_paths, width, height, file_size, alias, source_app, is_favorite, updated_at, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    rec.id,
                    rec.kind.as_str(),
                    rec.content,
                    rec.content_hash,
                    rec.image_path,
                    rec.preview_path,
                    rec.icon_path,
                    files_json,
                    rec.width.map(i64::from),
                    rec.height.map(i64::from),
                    rec.file_size.map(|v| v as i64),
                    rec.alias,
                    rec.source_app,
                    if rec.is_favorite { 1i64 } else { 0i64 },
                    rec.updated_at,
                    rec.created_at,
                ],
            )
            .map_err(|e| format!("写入剪贴板历史失败: {e}"))?;

        Ok((rec.id.clone(), true))
    }

    pub fn list_recent(
        &self,
        kind_filter: Option<ClipKind>,
        limit: usize,
    ) -> Result<Vec<ClipRecord>, String> {
        let cap = limit.max(1) as i64;
        let mut out = Vec::new();
        if let Some(k) = kind_filter {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, content, content_hash, image_path, preview_path, icon_path,
                            file_paths, width, height, file_size, alias, is_favorite, updated_at, created_at, source_app
                     FROM clipboard_history
                     WHERE kind = ?1
                     ORDER BY updated_at DESC
                     LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![k.as_str(), cap], row_to_record)
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                out.push(row);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, content, content_hash, image_path, preview_path, icon_path,
                            file_paths, width, height, file_size, alias, is_favorite, updated_at, created_at, source_app
                     FROM clipboard_history
                     ORDER BY updated_at DESC
                     LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cap], row_to_record)
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// 全库多词 SQLite 检索（突破内存最近 600 条窗口，覆盖 content / alias / file_paths / source_app）。
    ///
    /// - 全部词元经 `ESCAPE '\'` 字面转义并参数绑定，杜绝 LIKE 通配符滥用与注入；
    /// - 收藏项与近期项优先排序，支持按类型与链接前缀筛选。
    pub fn search_full_db(
        &self,
        kind_filter: Option<ClipKind>,
        only_links: bool,
        tokens: &[String],
        limit: usize,
    ) -> Result<Vec<ClipRecord>, String> {
        let cap = limit.max(1) as i64;
        let mut sql = String::from(
            "SELECT id, kind, content, content_hash, image_path, preview_path, icon_path,
                    file_paths, width, height, file_size, alias, is_favorite, updated_at, created_at, source_app
             FROM clipboard_history
             WHERE 1 = 1",
        );
        let mut owned_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(k) = kind_filter {
            sql.push_str(" AND kind = ?");
            owned_params.push(rusqlite::types::Value::Text(k.as_str().to_owned()));
        }
        if only_links {
            sql.push_str(
                " AND (LOWER(content) LIKE 'http://%' OR LOWER(content) LIKE 'https://%')",
            );
        }
        for token in tokens.iter().filter(|t| !t.is_empty()).take(8) {
            let pattern = format!("%{}%", escape_like_literal(&token.to_lowercase()));
            sql.push_str(
                " AND (LOWER(content) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(alias, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(file_paths, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(source_app, '')) LIKE ? ESCAPE '\\')",
            );
            owned_params.push(rusqlite::types::Value::Text(pattern.clone()));
            owned_params.push(rusqlite::types::Value::Text(pattern.clone()));
            owned_params.push(rusqlite::types::Value::Text(pattern.clone()));
            owned_params.push(rusqlite::types::Value::Text(pattern));
        }
        sql.push_str(" ORDER BY is_favorite DESC, updated_at DESC LIMIT ?");
        owned_params.push(rusqlite::types::Value::Integer(cap));

        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(owned_params), row_to_record)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(row);
        }
        Ok(out)
    }

    pub fn set_favorite(&self, id: &str, favorite: bool) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE clipboard_history SET is_favorite = ?1 WHERE id = ?2",
                params![if favorite { 1i64 } else { 0i64 }, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 设置或清除单条记录的别名（空白串自动归一为 `None`）。
    pub fn update_alias(&self, id: &str, alias: Option<&str>) -> Result<(), String> {
        let normalized = alias.map(str::trim).filter(|s| !s.is_empty());
        self.conn
            .execute(
                "UPDATE clipboard_history SET alias = ?1 WHERE id = ?2",
                params![normalized, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 从共享 `favorites/pinned.toml` 反向对齐置顶状态与别名（保证 Favorites → Clipboard 双向一致）。
    pub fn sync_from_pinned(&self, pinned: &[(String, Option<String>)]) -> Result<(), String> {
        let pinned_ids: std::collections::HashSet<&str> =
            pinned.iter().map(|(id, _)| id.as_str()).collect();
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM clipboard_history WHERE is_favorite = 1")
            .map_err(|e| e.to_string())?;
        let current_favs: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        drop(stmt);

        for fav_id in current_favs {
            if !pinned_ids.contains(fav_id.as_str()) {
                let _ = self.set_favorite(&fav_id, false);
            }
        }
        for (id, alias) in pinned {
            let normalized = alias.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let _ = self.conn.execute(
                "UPDATE clipboard_history SET is_favorite = 1, alias = ?1 WHERE id = ?2",
                params![normalized, id],
            );
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<RemovedMediaPaths, String> {
        let removed = self.collect_media_for_ids(&[id.to_string()]);
        self.conn
            .execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(removed)
    }

    /// 清理超过保留天数的非收藏记录，并返回待删磁盘图片路径。
    pub fn prune_expired(
        &self,
        now_ms: i64,
        text_days: i64,
        image_days: i64,
    ) -> Result<RemovedMediaPaths, String> {
        let day_ms: i64 = 24 * 60 * 60 * 1000;
        let text_cutoff = now_ms.saturating_sub(text_days.max(1).saturating_mul(day_ms));
        let image_cutoff = now_ms.saturating_sub(image_days.max(1).saturating_mul(day_ms));

        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM clipboard_history
                 WHERE is_favorite = 0 AND (
                     (kind IN ('text', 'file') AND updated_at < ?1) OR
                     (kind = 'image' AND updated_at < ?2)
                 )",
            )
            .map_err(|e| e.to_string())?;
        let ids: Vec<String> = stmt
            .query_map(params![text_cutoff, image_cutoff], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        if ids.is_empty() {
            return Ok(RemovedMediaPaths::default());
        }
        let media = self.collect_media_for_ids(&ids);
        for id in &ids {
            let _ = self
                .conn
                .execute("DELETE FROM clipboard_history WHERE id = ?1", params![id]);
        }
        Ok(media)
    }

    /// 超过最大条数时按时间淘汰最旧的非收藏记录。
    pub fn enforce_max_count(&self, max_items: usize) -> Result<RemovedMediaPaths, String> {
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let excess = total.saturating_sub(max_items as i64);
        if excess <= 0 {
            return Ok(RemovedMediaPaths::default());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM clipboard_history
                 WHERE is_favorite = 0
                 ORDER BY updated_at ASC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let ids: Vec<String> = stmt
            .query_map(params![excess], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        let media = self.collect_media_for_ids(&ids);
        for id in &ids {
            let _ = self
                .conn
                .execute("DELETE FROM clipboard_history WHERE id = ?1", params![id]);
        }
        Ok(media)
    }

    /// 统计总条数与收藏条数（供设置页展示存储健康信息）。
    pub fn stats(&self) -> Result<ClipboardDbStats, String> {
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let favs: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM clipboard_history WHERE is_favorite = 1",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(ClipboardDbStats {
            total_count: total.max(0) as usize,
            favorite_count: favs.max(0) as usize,
        })
    }

    /// 一键清空所有非收藏历史记录，返回删除条数与待清理磁盘图片路径（收藏项永久保留）。
    pub fn clear_non_favorites(&self) -> Result<(usize, RemovedMediaPaths), String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM clipboard_history WHERE is_favorite = 0")
            .map_err(|e| e.to_string())?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        drop(stmt);
        if ids.is_empty() {
            return Ok((0, RemovedMediaPaths::default()));
        }
        let media = self.collect_media_for_ids(&ids);
        let removed = self
            .conn
            .execute("DELETE FROM clipboard_history WHERE is_favorite = 0", [])
            .map_err(|e| e.to_string())?;
        Ok((removed, media))
    }

    /// 释放 SQLite 空闲页缓存（在窗口隐藏 / 内存告警时调用）。
    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }

    fn collect_media_for_ids(&self, ids: &[String]) -> RemovedMediaPaths {
        let mut out = RemovedMediaPaths::default();
        for id in ids {
            let row: Option<(Option<String>, Option<String>, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT image_path, preview_path, icon_path FROM clipboard_history WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten();
            if let Some((a, b, c)) = row {
                for p in [a, b, c].into_iter().flatten() {
                    if !p.is_empty() {
                        out.paths.push(p);
                    }
                }
            }
        }
        out
    }
}

fn escape_like_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClipRecord> {
    let kind_str: String = row.get(1)?;
    let files_json: Option<String> = row.get(7)?;
    let file_paths: Vec<String> = files_json
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let width: Option<i64> = row.get(8)?;
    let height: Option<i64> = row.get(9)?;
    let file_size: Option<i64> = row.get(10)?;
    let fav: i64 = row.get(12)?;
    Ok(ClipRecord {
        id: row.get(0)?,
        kind: ClipKind::parse(&kind_str),
        content: row.get(2)?,
        content_hash: row.get(3)?,
        image_path: row.get(4)?,
        preview_path: row.get(5)?,
        icon_path: row.get(6)?,
        file_paths,
        width: width.and_then(|v| u32::try_from(v).ok()),
        height: height.and_then(|v| u32::try_from(v).ok()),
        file_size: file_size.and_then(|v| u64::try_from(v).ok()),
        alias: row.get(11)?,
        source_app: row.get(15)?,
        is_favorite: fav != 0,
        updated_at: row.get(13)?,
        created_at: row.get(14)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_rec(id: &str, text: &str, hash: &str, ts: i64, fav: bool) -> ClipRecord {
        ClipRecord {
            id: id.into(),
            kind: ClipKind::Text,
            content: text.into(),
            content_hash: hash.into(),
            image_path: None,
            preview_path: None,
            icon_path: None,
            file_paths: Vec::new(),
            width: None,
            height: None,
            file_size: None,
            alias: None,
            source_app: None,
            is_favorite: fav,
            updated_at: ts,
            created_at: ts,
        }
    }

    #[test]
    fn dedup_bumps_timestamp_and_favorites_survive_expiry() {
        let db = ClipboardDb::open_in_memory().unwrap();
        let day = 24 * 60 * 60 * 1000;
        let old = 1_000_000;
        let now = old + 100 * day;

        db.upsert_dedup(&text_rec("a", "old text", "h1", old, false))
            .unwrap();
        db.upsert_dedup(&text_rec("b", "pinned text", "h2", old, true))
            .unwrap();
        // 重复内容只更新时间戳，不插入第二行
        let (id, inserted) = db
            .upsert_dedup(&text_rec("c", "old text", "h1", old + 50, false))
            .unwrap();
        assert_eq!(id, "a");
        assert!(!inserted);

        db.prune_expired(now, 30, 7).unwrap();
        let rows = db.list_recent(None, 20).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "b");
        assert!(rows[0].is_favorite);
    }

    #[test]
    fn enforce_max_count_keeps_newest_and_favorites() {
        let db = ClipboardDb::open_in_memory().unwrap();
        db.upsert_dedup(&text_rec("fav", "keep me", "hf", 10, true))
            .unwrap();
        for i in 0..5 {
            db.upsert_dedup(&text_rec(
                &format!("r{i}"),
                &format!("text {i}"),
                &format!("h{i}"),
                100 + i,
                false,
            ))
            .unwrap();
        }
        db.enforce_max_count(3).unwrap();
        let rows = db.list_recent(None, 20).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().any(|r| r.id == "fav"));
        assert!(rows.iter().any(|r| r.id == "r4"));
    }

    #[test]
    fn search_full_db_finds_entries_beyond_600_and_escapes_like_wildcards() {
        let db = ClipboardDb::open_in_memory().unwrap();
        let mut old_rec = text_rec(
            "ancient-1",
            "100% real_target_value \\ backslash",
            "h-ancient",
            100,
            false,
        );
        old_rec.alias = Some("my-secret-alias".into());
        db.upsert_dedup(&old_rec).unwrap();

        // 再插入 700 条新记录把 ancient-1 挤出最近 600 条窗口
        for i in 0..700 {
            db.upsert_dedup(&text_rec(
                &format!("new-{i}"),
                &format!("ordinary filler line {i}"),
                &format!("h-new-{i}"),
                1_000 + i,
                false,
            ))
            .unwrap();
        }

        // 1) 按原文与别名全库检索都能命中第 1 条
        let by_text = db
            .search_full_db(
                Some(ClipKind::Text),
                false,
                &["100%".into(), "real_target".into()],
                20,
            )
            .unwrap();
        assert_eq!(by_text.len(), 1);
        assert_eq!(by_text[0].id, "ancient-1");

        let by_alias = db
            .search_full_db(None, false, &["my-secret-alias".into()], 20)
            .unwrap();
        assert_eq!(by_alias.len(), 1);
        assert_eq!(by_alias[0].id, "ancient-1");

        // 2) LIKE 通配符 `%` 不得误匹配所有普通记录
        let pct_only = db
            .search_full_db(None, false, &["100%".into()], 20)
            .unwrap();
        assert_eq!(pct_only.len(), 1);
        assert_eq!(pct_only[0].id, "ancient-1");

        // 3) update_alias 修改与清空别名即时可检索
        db.update_alias("ancient-1", Some("  prod-key  ")).unwrap();
        let renamed = db
            .search_full_db(None, false, &["prod-key".into()], 20)
            .unwrap();
        assert_eq!(renamed.len(), 1);
        assert_eq!(renamed[0].alias.as_deref(), Some("prod-key"));

        db.update_alias("ancient-1", Some("   ")).unwrap();
        let cleared = db
            .search_full_db(None, false, &["prod-key".into()], 20)
            .unwrap();
        assert!(cleared.is_empty());
    }

    #[test]
    fn differential_search_full_db_matches_naive_linear_scan() {
        let db = ClipboardDb::open_in_memory().unwrap();
        let mut records = Vec::new();
        let mut rng: u64 = 0x5011_D1FF_9988_7766;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let pieces = [
            "alpha",
            "BETA",
            "100%",
            "under_score",
            "back\\slash",
            "quote's",
            "中文片段",
            "https://github.com/cyber-fishing",
            "http://localhost:8080/api",
        ];
        for i in 0..60usize {
            let kind = match i % 4 {
                0 | 1 => ClipKind::Text,
                2 => ClipKind::Image,
                _ => ClipKind::File,
            };
            let p1 = pieces[(next() as usize) % pieces.len()];
            let p2 = pieces[(next() as usize) % pieces.len()];
            let content = if i % 5 == 0 {
                format!("https://example.com/{p1}/{i}")
            } else {
                format!("{p1} {p2} item-{i}")
            };
            let alias = if i % 3 == 0 {
                Some(format!("tag_{}", pieces[(next() as usize) % pieces.len()]))
            } else {
                None
            };
            let file_paths = if kind == ClipKind::File {
                vec![format!("/tmp/{p1}/doc_{i}.txt")]
            } else {
                Vec::new()
            };
            let rec = ClipRecord {
                id: format!("rec-{i:03}"),
                kind,
                content,
                content_hash: format!("hash-{i:03}"),
                image_path: None,
                preview_path: None,
                icon_path: None,
                file_paths,
                width: None,
                height: None,
                file_size: None,
                alias,
                source_app: None,
                is_favorite: i % 7 == 0,
                updated_at: 10_000 + (i as i64) * 10,
                created_at: 10_000 + (i as i64) * 10,
            };
            db.upsert_dedup(&rec).unwrap();
            records.push(rec);
        }

        // 15 行笨参考实现：直接线性扫描内存中的 records
        let naive_search = |kind_filter: Option<ClipKind>,
                            only_links: bool,
                            tokens: &[String],
                            limit: usize|
         -> Vec<String> {
            let mut hits: Vec<&ClipRecord> = records
                .iter()
                .filter(|r| kind_filter.is_none_or(|k| r.kind == k))
                .filter(|r| {
                    if !only_links {
                        return true;
                    }
                    let low = r.content.to_ascii_lowercase();
                    low.starts_with("http://") || low.starts_with("https://")
                })
                .filter(|r| {
                    let c_low = r.content.to_ascii_lowercase();
                    let a_low = r.alias.as_deref().unwrap_or("").to_ascii_lowercase();
                    let f_low = if r.file_paths.is_empty() {
                        String::new()
                    } else {
                        serde_json::to_string(&r.file_paths)
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                    };
                    tokens.iter().filter(|t| !t.is_empty()).take(8).all(|tok| {
                        let t_low = tok.to_ascii_lowercase();
                        c_low.contains(&t_low) || a_low.contains(&t_low) || f_low.contains(&t_low)
                    })
                })
                .collect();
            hits.sort_by(|a, b| {
                b.is_favorite
                    .cmp(&a.is_favorite)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });
            hits.truncate(limit.max(1));
            hits.into_iter().map(|r| r.id.clone()).collect()
        };

        let query_tokens = [
            "alpha",
            "beta",
            "100%",
            "under_score",
            "back\\slash",
            "quote's",
            "中文",
            "tag_",
            "doc_",
            "github",
            "nonexistent_xyz",
        ];

        for _ in 0..200 {
            let kind_filter = match next() % 4 {
                0 => None,
                1 => Some(ClipKind::Text),
                2 => Some(ClipKind::Image),
                _ => Some(ClipKind::File),
            };
            let only_links = next() % 5 == 0;
            let tok_count = (next() as usize) % 3;
            let tokens: Vec<String> = (0..tok_count)
                .map(|_| query_tokens[(next() as usize) % query_tokens.len()].to_owned())
                .collect();
            let limit = ((next() as usize) % 15) + 1;

            let got: Vec<String> = db
                .search_full_db(kind_filter, only_links, &tokens, limit)
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect();
            let expected = naive_search(kind_filter, only_links, &tokens, limit);
            assert_eq!(
                got, expected,
                "SQLite search_full_db disagreed with naive oracle: kind={kind_filter:?} only_links={only_links} tokens={tokens:?}"
            );
        }
    }

    #[test]
    fn monkey_500_ops_clipboard_db_preserves_favorites_and_bounds() {
        let db = ClipboardDb::open_in_memory().unwrap();
        let mut rng: u64 = 0xC11B_0A5D_1234_5678;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut pinned_ids = std::collections::BTreeSet::new();
        let mut ts = 10_000_000i64;
        for step in 0..500u64 {
            ts += 1_000;
            match next() % 6 {
                0..=2 => {
                    let bucket = next() % 25;
                    let text = format!("payload-{bucket}-'; DROP TABLE clipboard_history; --");
                    let id = format!("id-{step}-{bucket}");
                    let hash = format!("h-{bucket}");
                    let (actual_id, _) = db
                        .upsert_dedup(&text_rec(&id, &text, &hash, ts, false))
                        .unwrap();
                    if next() % 5 == 0 {
                        db.set_favorite(&actual_id, true).unwrap();
                        pinned_ids.insert(actual_id);
                    }
                }
                3 => {
                    // 极端保留天数也不溢出，收藏项永不丢失
                    let days = if next() % 2 == 0 { i64::MAX / 2 } else { 1 };
                    db.prune_expired(ts + 100 * 86_400_000, days, 1).unwrap();
                }
                4 => {
                    db.enforce_max_count(10).unwrap();
                }
                _ => {
                    db.shrink_memory();
                }
            }
            let rows = db.list_recent(None, 200).unwrap();
            let live_ids: std::collections::BTreeSet<String> =
                rows.iter().map(|r| r.id.clone()).collect();
            for pid in &pinned_ids {
                assert!(
                    live_ids.contains(pid),
                    "step={step}: pinned favorite {pid} was evicted!"
                );
            }
        }
    }
}
