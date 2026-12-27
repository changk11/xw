//! SQLite persistence layer: articles, user state (read/favorite/read-later), dedup, cleanup.

use crate::model::{Article, ArticleQuery, ArticleView, FeedFilter, SourceConfig};
use crate::parser::compute_article_id;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("数据库错误: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub struct Storage {
    conn: Connection,
}

pub struct IngestResult {
    pub inserted: usize,
    pub updated: usize,
    pub dedup_skipped: usize,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        Self::init_conn(&conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(&conn)?;
        Ok(Self { conn })
    }

    fn init_conn(conn: &Connection) -> Result<(), StorageError> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -4000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS articles (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                source_name TEXT NOT NULL,
                guid TEXT NOT NULL,
                title TEXT NOT NULL,
                url TEXT NOT NULL,
                summary TEXT NOT NULL,
                category TEXT NOT NULL,
                published_at INTEGER NOT NULL,
                fetched_at INTEGER NOT NULL,
                dedup_key TEXT NOT NULL,
                is_read INTEGER NOT NULL DEFAULT 0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                is_read_later INTEGER NOT NULL DEFAULT 0,
                UNIQUE(source_id, guid)
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_articles_dedup ON articles(dedup_key);
            CREATE INDEX IF NOT EXISTS idx_articles_pub ON articles(published_at DESC);
            CREATE INDEX IF NOT EXISTS idx_articles_cat_pub ON articles(category, published_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS articles_fts USING fts5(
                title, summary, source_name,
                content='articles',
                content_rowid='rowid',
                tokenize='trigram'
            );

            CREATE TRIGGER IF NOT EXISTS articles_ai AFTER INSERT ON articles BEGIN
                INSERT INTO articles_fts(rowid, title, summary, source_name)
                VALUES (new.rowid, new.title, new.summary, new.source_name);
            END;

            CREATE TRIGGER IF NOT EXISTS articles_ad AFTER DELETE ON articles BEGIN
                INSERT INTO articles_fts(articles_fts, rowid, title, summary, source_name)
                VALUES ('delete', old.rowid, old.title, old.summary, old.source_name);
            END;

            CREATE TRIGGER IF NOT EXISTS articles_au AFTER UPDATE OF title, summary ON articles BEGIN
                INSERT INTO articles_fts(articles_fts, rowid, title, summary, source_name)
                VALUES ('delete', old.rowid, old.title, old.summary, old.source_name);
                INSERT INTO articles_fts(rowid, title, summary, source_name)
                VALUES (new.rowid, new.title, new.summary, new.source_name);
            END;
            "#,
        )?;
        Ok(())
    }

    /// Insert or update articles from a feed.
    /// Dedup order:
    /// 1. (source_id, guid) unique key -> update existing article fields, preserving user flags.
    /// 2. dedup_key (normalized link or title/source/time hash) -> skip or merge onto existing article.
    pub fn ingest_articles(&mut self, articles: &[Article]) -> Result<IngestResult, StorageError> {
        let tx = self.conn.transaction()?;
        let mut res = IngestResult {
            inserted: 0,
            updated: 0,
            dedup_skipped: 0,
        };

        for a in articles {
            let id = compute_article_id(&a.source_id, &a.guid, &a.url);
            let by_guid: Option<String> = tx
                .query_row(
                    "SELECT id FROM articles WHERE source_id = ?1 AND guid = ?2",
                    params![a.source_id, a.guid],
                    |r| r.get(0),
                )
                .optional()?;

            let existing_id = by_guid;
            let conflict_dedup: Option<String> = tx
                .query_row(
                    "SELECT id FROM articles WHERE dedup_key = ?1",
                    params![a.dedup_key],
                    |r| r.get(0),
                )
                .optional()?;

            let dedup_belongs_to_other = conflict_dedup
                .as_deref()
                .is_some_and(|d| Some(d) != existing_id.as_deref());
            match existing_id {
                Some(id) => {
                    // Same (source_id, guid): update content, never clobber user flags or summary with empty.
                    if dedup_belongs_to_other {
                        // dedup_key already used by another row; update fields without changing dedup_key.
                        tx.execute(
                            "UPDATE articles SET title=?2, url=?3, summary = CASE WHEN ?4 <> '' THEN ?4 ELSE summary END, \
                             category=?5, \
                             published_at = CASE WHEN ?8 = 0 OR published_at = fetched_at THEN ?6 ELSE published_at END, \
                             fetched_at=?7 WHERE id=?1",
                            params![id, a.title, a.url, a.summary, a.category, a.published_at, a.fetched_at, a.published_estimated as i64],
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE articles SET title=?2, url=?3, summary = CASE WHEN ?4 <> '' THEN ?4 ELSE summary END, \
                             category=?5, \
                             published_at = CASE WHEN ?9 = 0 OR published_at = fetched_at THEN ?6 ELSE published_at END, \
                             fetched_at=?7, dedup_key=?8 WHERE id=?1",
                            params![id, a.title, a.url, a.summary, a.category, a.published_at, a.fetched_at, a.dedup_key, a.published_estimated as i64],
                        )?;
                    }
                    res.updated += 1;
                }
                None if dedup_belongs_to_other => {
                    let existing_dedup_id = conflict_dedup.unwrap();
                    // Cross-source duplicate (e.g. syndicated news with same link/title):
                    // keep the earlier stored row (and its read/favorite flags), just refresh fetched_at.
                    tx.execute(
                        "UPDATE articles SET fetched_at=?2 WHERE id=?1",
                        params![existing_dedup_id, a.fetched_at],
                    )?;
                    res.dedup_skipped += 1;
                }
                None => {
                    tx.execute(
                        "INSERT INTO articles (id, source_id, source_name, guid, title, url, summary, category, published_at, fetched_at, dedup_key) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                        params![id, a.source_id, a.source_name, a.guid, a.title, a.url, a.summary, a.category, a.published_at, a.fetched_at, a.dedup_key],
                    )?;
                    res.inserted += 1;
                }
            }
        }
        tx.commit()?;
        Ok(res)
    }

    pub fn query_articles(
        &self,
        q: &ArticleQuery,
        source_priorities: &std::collections::HashMap<String, i32>,
    ) -> Result<Vec<ArticleView>, StorageError> {
        self.query_articles_with_focus(q, source_priorities, &[])
    }

    /// Same as `query_articles`, but when `focus_categories` is non-empty and the query is an
    /// unscoped list (`FeedFilter::All` / `Unread` with empty search), articles whose category is in
    /// `focus_categories` sort first (in the given order), then everything else, each group by
    /// `published_at DESC`. Explicit category/search/filter queries stay pure chronological.
    pub fn query_articles_with_focus(
        &self,
        q: &ArticleQuery,
        source_priorities: &std::collections::HashMap<String, i32>,
        focus_categories: &[&str],
    ) -> Result<Vec<ArticleView>, StorageError> {
        let mut sql = String::from(
            "SELECT a.id, a.title, a.summary, a.url, a.source_id, a.source_name, a.category, a.published_at, a.is_read, a.is_favorite, a.is_read_later \
             FROM articles a WHERE 1=1",
        );
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        match &q.filter {
            FeedFilter::All => {}
            FeedFilter::Category(cat) if cat != "全部" => {
                sql.push_str(&format!(" AND a.category = ?{}", param_values.len() + 1));
                param_values.push(Box::new(cat.clone()));
            }
            FeedFilter::Category(_) => {}
            FeedFilter::Unread => sql.push_str(" AND a.is_read = 0"),
            FeedFilter::Favorites => sql.push_str(" AND a.is_favorite = 1"),
            FeedFilter::ReadLater => sql.push_str(" AND a.is_read_later = 1"),
        }

        let search = q.search.trim();
        if !search.is_empty() {
            // FTS5 trigram substring match works for Chinese (>=3 bytes = >=1 CJK char) and words.
            // For 1-2 character queries (2-6 bytes; 2 chars CJK = 6 bytes >= 3), trigram needs >=3 chars OR fallback LIKE.
            let chars = search.chars().count();
            if chars >= 3 {
                // FTS5 trigram tokenizer requires >= 3 codepoints for MATCH
                let escaped = search.replace('"', "");
                sql.push_str(&format!(
                    " AND a.rowid IN (SELECT rowid FROM articles_fts WHERE articles_fts MATCH ?{})",
                    param_values.len() + 1
                ));
                param_values.push(Box::new(format!("\"{escaped}\"")));
            } else {
                let like = format!("%{}%", escape_like(search));
                sql.push_str(&format!(
                    " AND (a.title LIKE ?{} ESCAPE '\\' OR a.summary LIKE ?{} ESCAPE '\\' OR a.source_name LIKE ?{})",
                    param_values.len() + 1,
                    param_values.len() + 1,
                    param_values.len() + 1
                ));
                param_values.push(Box::new(like));
            }
        }

        let use_focus = !focus_categories.is_empty()
            && search.is_empty()
            && matches!(q.filter, FeedFilter::All | FeedFilter::Unread);
        if use_focus {
            sql.push_str(" ORDER BY CASE a.category");
            for (rank, cat) in focus_categories.iter().enumerate() {
                let ph = param_values.len() + 1;
                sql.push_str(&format!(" WHEN ?{ph} THEN {rank}"));
                param_values.push(Box::new((*cat).to_string()));
            }
            sql.push_str(&format!(" ELSE {} END, a.published_at DESC, a.fetched_at DESC", focus_categories.len()));
        } else {
            sql.push_str(" ORDER BY a.published_at DESC, a.fetched_at DESC");
        }
        sql.push_str(" LIMIT ");
        let limit_pos = param_values.len() + 1;
        sql.push_str(&format!("?{} OFFSET ?{}", limit_pos, limit_pos + 1));
        param_values.push(Box::new(q.limit.clamp(1, 2000) as i64));
        param_values.push(Box::new(q.offset.max(0) as i64));

        let mut stmt = self.conn.prepare(&sql)?;
        let params_ref: Vec<&dyn rusqlite::ToSql> =
            param_values.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(params_ref.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)? != 0,
                row.get::<_, i64>(9)? != 0,
                row.get::<_, i64>(10)? != 0,
            ))
        })?;

        let mut out = Vec::new();
        for r in rows {
            let (
                id,
                title,
                summary,
                url,
                source_id,
                source_name,
                category,
                published_at,
                is_read,
                is_favorite,
                is_read_later,
            ) = r?;
            let prio = source_priorities.get(&source_id).copied().unwrap_or(50);
            let _ = prio;
            out.push(ArticleView {
                id,
                title,
                summary,
                url,
                source_id,
                source_name,
                category,
                published_at,
                is_read,
                is_favorite,
                is_read_later,
                score: 0.0,
            });
        }
        Ok(out)
    }

    pub fn set_flag(
        &self,
        article_id: &str,
        flag: UserFlag,
        value: bool,
    ) -> Result<bool, StorageError> {
        let col = match flag {
            UserFlag::Read => "is_read",
            UserFlag::Favorite => "is_favorite",
            UserFlag::ReadLater => "is_read_later",
        };
        let sql = format!("UPDATE articles SET {col} = ?2 WHERE id = ?1");
        let n = self.conn.execute(&sql, params![article_id, value as i64])?;
        Ok(n > 0)
    }

    pub fn toggle_flag(&self, article_id: &str, flag: UserFlag) -> Result<bool, StorageError> {
        let col = match flag {
            UserFlag::Read => "is_read",
            UserFlag::Favorite => "is_favorite",
            UserFlag::ReadLater => "is_read_later",
        };
        let sql = format!("UPDATE articles SET {col} = 1 - {col} WHERE id = ?1 RETURNING {col}");
        let v: Option<i64> = self
            .conn
            .query_row(&sql, params![article_id], |r| r.get(0))
            .optional()?;
        Ok(v.map(|x| x != 0).unwrap_or(false))
    }

    pub fn mark_all_read(&self, category: Option<&str>) -> Result<usize, StorageError> {
        let n = match category {
            Some(c) if c != "全部" => self.conn.execute(
                "UPDATE articles SET is_read = 1 WHERE category = ?1 AND is_read = 0",
                params![c],
            )?,
            _ => self
                .conn
                .execute("UPDATE articles SET is_read = 1 WHERE is_read = 0", [])?,
        };
        Ok(n)
    }

    pub fn get_url(&self, article_id: &str) -> Result<Option<String>, StorageError> {
        let u = self
            .conn
            .query_row(
                "SELECT url FROM articles WHERE id = ?1",
                params![article_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(u)
    }

    /// Delete non-favorite articles older than `retention_days` (and cap total non-favorite rows).
    pub fn cleanup_old(
        &self,
        retention_days: i64,
        now_ts: i64,
        max_rows: usize,
    ) -> Result<usize, StorageError> {
        let cutoff = now_ts - retention_days.clamp(1, 365) * 86400;
        let mut n = self.conn.execute(
            "DELETE FROM articles WHERE is_favorite = 0 AND is_read_later = 0 AND published_at < ?1",
            params![cutoff],
        )?;
        // Enforce a soft cap on total non-favorite rows (e.g. 25,000) to bound DB size indefinitely
        let max_rows_i64 = max_rows.clamp(1000, 100_000) as i64;
        n += self.conn.execute(
            "DELETE FROM articles WHERE is_favorite = 0 AND is_read_later = 0 AND id IN (\
                SELECT id FROM articles WHERE is_favorite = 0 AND is_read_later = 0 \
                ORDER BY published_at DESC LIMIT -1 OFFSET ?1\
             )",
            params![max_rows_i64],
        )?;
        Ok(n)
    }

    pub fn count_articles(&self) -> Result<i64, StorageError> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM articles", [], |r| r.get(0))?)
    }

    pub fn count_by_source(&self) -> Result<std::collections::HashMap<String, i64>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT source_id, COUNT(*) FROM articles GROUP BY source_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut map = std::collections::HashMap::new();
        for r in rows {
            let (k, v) = r?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn count_where(&self, clause: &str) -> Result<i64, StorageError> {
        let sql = format!("SELECT COUNT(*) FROM articles WHERE {clause}");
        Ok(self.conn.query_row(&sql, [], |r| r.get(0))?)
    }

    pub fn count_where_unread(&self) -> Result<i64, StorageError> {
        self.count_where("is_read = 0")
    }

    pub fn count_where_favorite(&self) -> Result<i64, StorageError> {
        self.count_where("is_favorite = 1")
    }

    pub fn db_file_size_bytes(&self) -> u64 {
        self.conn
            .pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0))
            .ok()
            .zip(
                self.conn
                    .pragma_query_value(None, "page_size", |r| r.get::<_, i64>(0))
                    .ok(),
            )
            .map(|(pages, size)| (pages * size).max(0) as u64)
            .unwrap_or(0)
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, Copy, Clone)]
pub enum UserFlag {
    Read,
    Favorite,
    ReadLater,
}

pub fn merge_source_status(
    sources: &[SourceConfig],
    fetching: &std::collections::HashSet<String>,
    counts: &std::collections::HashMap<String, i64>,
) -> Vec<crate::model::SourceStatusView> {
    sources
        .iter()
        .map(|s| crate::model::SourceStatusView {
            source_id: s.id.clone(),
            name: s.name.clone(),
            category: s.category.clone(),
            url: s.url.clone(),
            enabled: s.enabled,
            last_success_at: s.last_success_at.unwrap_or(0),
            last_error: s.last_error.clone().unwrap_or_default(),
            fetching: fetching.contains(&s.id),
            article_count: counts.get(&s.id).copied().unwrap_or(0),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_article(
        source: &str,
        guid: &str,
        title: &str,
        url: &str,
        dedup: &str,
        pub_at: i64,
    ) -> Article {
        Article {
            id: String::new(),
            source_id: source.into(),
            source_name: source.into(),
            guid: guid.into(),
            title: title.into(),
            url: url.into(),
            summary: "摘要内容".into(),
            category: "科技".into(),
            published_at: pub_at,
            fetched_at: pub_at,
            dedup_key: dedup.into(),
            published_estimated: false,
        }
    }

    #[test]
    fn upsert_preserves_user_flags_and_dedups() {
        let mut st = Storage::open_in_memory().unwrap();
        let a1 = mk_article(
            "s1",
            "g1",
            "人工智能最新突破",
            "https://a.com/1",
            "k1",
            1000,
        );
        let r1 = st.ingest_articles(&[a1.clone()]).unwrap();
        assert_eq!(r1.inserted, 1);

        let id = compute_article_id("s1", "g1", "https://a.com/1");
        st.set_flag(&id, UserFlag::Read, true).unwrap();
        st.set_flag(&id, UserFlag::Favorite, true).unwrap();

        let mut a1_updated = a1.clone();
        a1_updated.summary = "更新后的摘要".into();
        let r2 = st.ingest_articles(&[a1_updated]).unwrap();
        assert_eq!(r2.updated, 1);
        assert_eq!(st.count_articles().unwrap(), 1);

        let views = st
            .query_articles(&ArticleQuery::default(), &Default::default())
            .unwrap();
        assert!(views[0].is_read);
        assert!(views[0].is_favorite);
        assert_eq!(views[0].summary, "更新后的摘要");

        // Duplicate across source with same dedup_key is skipped
        let a_dup = mk_article(
            "s2",
            "other-guid",
            "人工智能最新突破",
            "https://a.com/1",
            "k1",
            1000,
        );
        let r3 = st.ingest_articles(&[a_dup]).unwrap();
        assert_eq!(r3.dedup_skipped, 1);
        assert_eq!(st.count_articles().unwrap(), 1);

        // Favorite is never deleted by retention cleanup
        let removed = st.cleanup_old(7, 1_000_000, 10_000).unwrap();
        assert_eq!(removed, 0);
        st.set_flag(&id, UserFlag::Favorite, false).unwrap();
        let removed2 = st.cleanup_old(7, 1_000_000, 10_000).unwrap();
        assert_eq!(removed2, 1);
    }

    #[test]
    fn search_handles_cjk_two_chars_and_long_phrases() {
        let mut st = Storage::open_in_memory().unwrap();
        st.ingest_articles(&[
            mk_article(
                "s1",
                "g1",
                "半导体芯片产业报告",
                "https://a.com/1",
                "k1",
                2000,
            ),
            mk_article(
                "s2",
                "g2",
                "新能源汽车市场销量",
                "https://a.com/2",
                "k2",
                1900,
            ),
        ])
        .unwrap();

        for q in ["半导体", "芯片", "新能", "车"] {
            let res = st
                .query_articles(
                    &ArticleQuery {
                        search: q.into(),
                        ..Default::default()
                    },
                    &Default::default(),
                )
                .unwrap();
            assert_eq!(res.len(), 1, "search for {q} failed");
        }
    }

    #[test]
    fn focus_categories_lead_default_all_and_leave_explicit_filters_chronological() {
        let mut st = Storage::open_in_memory().unwrap();
        let mut tech_new = mk_article("s-tech", "g1", "最新手机发布", "https://a.com/1", "k1", 3000);
        let mut esports = mk_article("s-es", "g2", "某战队夺得联赛冠军", "https://a.com/2", "k2", 1500);
        esports.category = "电竞".into();
        let mut cs2_old = mk_article("s-cs2", "g3", "CS2 更新日志", "https://a.com/3", "k3", 1000);
        cs2_old.category = "CS2".into();
        tech_new.category = "科技".into();
        st.ingest_articles(&[tech_new, esports, cs2_old]).unwrap();

        let focus = ["CS2", "电竞"];
        let all = st
            .query_articles_with_focus(
                &ArticleQuery::default(),
                &Default::default(),
                &focus,
            )
            .unwrap();
        let cats: Vec<&str> = all.iter().map(|a| a.category.as_str()).collect();
        assert_eq!(cats, vec!["CS2", "电竞", "科技"]);

        // Plain query_articles (no focus) stays purely chronological
        let plain = st
            .query_articles(&ArticleQuery::default(), &Default::default())
            .unwrap();
        assert_eq!(plain[0].category, "科技");

        // Explicit category filter is unaffected by focus ordering
        let tech_only = st
            .query_articles_with_focus(
                &ArticleQuery {
                    filter: FeedFilter::Category("科技".into()),
                    ..Default::default()
                },
                &Default::default(),
                &focus,
            )
            .unwrap();
        assert_eq!(tech_only.len(), 1);
        assert_eq!(tech_only[0].category, "科技");

        // Search is unaffected by focus ordering
        let searched = st
            .query_articles_with_focus(
                &ArticleQuery {
                    search: "手机发布".into(),
                    ..Default::default()
                },
                &Default::default(),
                &focus,
            )
            .unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].category, "科技");
    }
}
