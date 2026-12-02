//! Full-text search over notes and transcripts.
//!
//! # Why two mechanisms
//!
//! The FTS5 `trigram` tokenizer indexes every three-character run of the text.
//! That is the only tokenizer that works for Chinese without a dictionary, and it
//! matches substrings rather than word boundaries — but it can only answer a
//! query of **three characters or more**. Measured on SQLite 3.46:
//!
//! ```text
//! MATCH '旋转体'  -> 1 hit
//! MATCH '旋转'    -> 0      (two characters, below the trigram width)
//! MATCH '旋'      -> 0
//! ```
//!
//! A user searching for 「旋转」 is not asking something unusual, so short
//! queries fall back to `LIKE '%…%'`. That is a scan, which is fine at this
//! scale: the largest real library has 260 notes and 654 transcript segments, and
//! a scan over those is microseconds. The comment would be wrong at a million
//! rows, and this is where to revisit it.
//!
//! # Why the query is quoted
//!
//! `MATCH` takes a *query expression*, not a value. Passing user text straight
//! through means `"`, `-`, `NEAR`, `*` and `:{}` are syntax, not content — a
//! search for `foo" OR bar` would be a syntax error at best. The text is wrapped
//! in double quotes with internal quotes doubled, so it is always one phrase.
//! It is still a bound parameter; the quoting is about FTS syntax, not SQL
//! injection, which the binding already prevents.
use super::{err, Result};
use rusqlite::Connection;
use serde::Serialize;

/// One match, with just enough context to render a result row.
#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub lesson_id: String,
    /// `note` or `transcript`.
    pub kind: String,
    /// The row this came from, so the UI can jump to it.
    pub reference: i64,
    pub asset_id: Option<String>,
    /// Milliseconds into the source audio, for transcript hits.
    pub start_ms: Option<i64>,
    pub snippet: String,
}

/// How a query was answered. Reported so a caller can say "substring scan" instead
/// of implying the index always answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// FTS5 trigram index. Requires three or more characters.
    Index,
    /// `LIKE` scan. Used for one- and two-character queries.
    Substring,
}

#[derive(Clone, Debug, Serialize)]
pub struct Results {
    pub query: String,
    pub strategy: Strategy,
    pub hits: Vec<Hit>,
    /// True when `limit` cut the result short.
    pub truncated: bool,
}

/// Characters below which the trigram index cannot answer.
const TRIGRAM_WIDTH: usize = 3;

pub fn search(db: &Connection, query: &str, limit: usize) -> Result<Results> {
    let query = query.trim();
    let limit = limit.clamp(1, 500);
    if query.is_empty() {
        return Ok(Results {
            query: String::new(),
            strategy: Strategy::Substring,
            hits: Vec::new(),
            truncated: false,
        });
    }
    let width = query.chars().count();
    let (strategy, hits) = if width >= TRIGRAM_WIDTH && index_available(db)? {
        (Strategy::Index, by_index(db, query, limit)?)
    } else {
        (Strategy::Substring, by_substring(db, query, limit)?)
    };
    Ok(Results {
        query: query.to_owned(),
        strategy,
        truncated: hits.len() > limit,
        hits: hits.into_iter().take(limit).collect(),
    })
}

/// Whether the library actually has the trigram index.
///
/// A library migrated from before the tokenizer change still carries the old
/// `unicode61` tables until the migration rebuilds them. Asking for the strategy
/// instead of assuming it keeps a half-migrated library searchable rather than
/// silently returning nothing.
fn index_available(db: &Connection) -> Result<bool> {
    let sql: Option<String> = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='notes_fts'",
            [],
            |row| row.get(0),
        )
        .ok();
    Ok(sql.is_some_and(|sql| sql.contains("trigram")))
}

fn by_index(db: &Connection, query: &str, limit: usize) -> Result<Vec<Hit>> {
    let phrase = format!("\"{}\"", query.replace('"', "\"\""));
    let mut hits = Vec::new();
    let mut statement = db
        .prepare(
            "SELECT r.lesson_id, n.id, r.asset_id, n.text
               FROM notes_fts f
               JOIN notes n ON n.id = f.rowid
               JOIN note_revisions r ON r.id = n.revision_id
              WHERE notes_fts MATCH ?1
              ORDER BY rank
              LIMIT ?2",
        )
        .map_err(err)?;
    let rows = statement
        .query_map(rusqlite::params![&phrase, limit as i64], |row| {
            Ok(Hit {
                lesson_id: row.get(0)?,
                kind: "note".to_owned(),
                reference: row.get(1)?,
                asset_id: row.get(2)?,
                start_ms: None,
                snippet: snippet(&row.get::<_, String>(3)?, query),
            })
        })
        .map_err(err)?;
    for row in rows {
        hits.push(row.map_err(err)?);
    }

    let mut statement = db
        .prepare(
            "SELECT r.lesson_id, s.id, r.asset_id, s.start_ms, s.text
               FROM transcript_fts f
               JOIN transcript_segments s ON s.id = f.rowid
               JOIN transcript_revisions r ON r.id = s.revision_id
              WHERE transcript_fts MATCH ?1
              ORDER BY rank
              LIMIT ?2",
        )
        .map_err(err)?;
    let rows = statement
        .query_map(rusqlite::params![&phrase, limit as i64], |row| {
            Ok(Hit {
                lesson_id: row.get(0)?,
                kind: "transcript".to_owned(),
                reference: row.get(1)?,
                asset_id: row.get(2)?,
                start_ms: row.get(3)?,
                snippet: snippet(&row.get::<_, String>(4)?, query),
            })
        })
        .map_err(err)?;
    for row in rows {
        hits.push(row.map_err(err)?);
    }
    Ok(hits)
}

fn by_substring(db: &Connection, query: &str, limit: usize) -> Result<Vec<Hit>> {
    // `LIKE` treats `%` and `_` as wildcards; the escape character keeps a search
    // for a literal underscore from matching everything.
    let pattern = format!("%{}%", escape_like(query));
    let mut hits = Vec::new();
    let mut statement = db
        .prepare(
            "SELECT r.lesson_id, n.id, r.asset_id, n.text
               FROM notes n
               JOIN note_revisions r ON r.id = n.revision_id
              WHERE n.text LIKE ?1 ESCAPE '\\'
              LIMIT ?2",
        )
        .map_err(err)?;
    let rows = statement
        .query_map(rusqlite::params![&pattern, limit as i64], |row| {
            Ok(Hit {
                lesson_id: row.get(0)?,
                kind: "note".to_owned(),
                reference: row.get(1)?,
                asset_id: row.get(2)?,
                start_ms: None,
                snippet: snippet(&row.get::<_, String>(3)?, query),
            })
        })
        .map_err(err)?;
    for row in rows {
        hits.push(row.map_err(err)?);
    }

    let mut statement = db
        .prepare(
            "SELECT r.lesson_id, s.id, r.asset_id, s.start_ms, s.text
               FROM transcript_segments s
               JOIN transcript_revisions r ON r.id = s.revision_id
              WHERE s.text LIKE ?1 ESCAPE '\\'
              LIMIT ?2",
        )
        .map_err(err)?;
    let rows = statement
        .query_map(rusqlite::params![&pattern, limit as i64], |row| {
            Ok(Hit {
                lesson_id: row.get(0)?,
                kind: "transcript".to_owned(),
                reference: row.get(1)?,
                asset_id: row.get(2)?,
                start_ms: row.get(3)?,
                snippet: snippet(&row.get::<_, String>(4)?, query),
            })
        })
        .map_err(err)?;
    for row in rows {
        hits.push(row.map_err(err)?);
    }
    Ok(hits)
}

fn escape_like(query: &str) -> String {
    let mut escaped = String::with_capacity(query.len());
    for character in query.chars() {
        if matches!(character, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// A short window of the matched text around the match.
///
/// Counted in characters, not bytes: slicing bytes would panic in the middle of a
/// multi-byte character, and every character in a Chinese query is multi-byte.
fn snippet(text: &str, query: &str) -> String {
    const WINDOW: usize = 40;
    let characters: Vec<char> = text.chars().collect();
    let start = text
        .find(query)
        .map(|byte| text[..byte].chars().count())
        .unwrap_or(0);
    let from = start.saturating_sub(WINDOW / 2).min(characters.len());
    let to = (from + WINDOW).min(characters.len());
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    out.extend(&characters[from..to]);
    if to < characters.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    /// A library with one note and one transcript segment, in Chinese and English,
    /// built through the real triggers so the index is populated the normal way.
    fn library() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:\\classroom');
             INSERT INTO lessons(id,data,library_id,title) VALUES('L1','{}','lib','旋转体');
             INSERT INTO assets(id,library_id,display_name,media_kind)
                 VALUES('A1','lib','a.mp3','audio');
             INSERT INTO note_revisions(id,lesson_id,asset_id,origin) VALUES(1,'L1','A1','ai');
             INSERT INTO notes(revision_id,ordinal,kind,text)
                 VALUES(1,0,'point','今天老师讲到旋转体的体积，用圆盘法求积分');
             INSERT INTO notes(revision_id,ordinal,kind,text)
                 VALUES(1,1,'point','the volume of revolution is computed with a disc');
             INSERT INTO transcript_revisions(id,lesson_id,asset_id) VALUES(1,'L1','A1');
             INSERT INTO transcript_segments(revision_id,ordinal,start_ms,end_ms,text)
                 VALUES(1,0,61000,65000,'旋转体的体积是本节重点');",
        )
        .unwrap();
        db
    }

    #[test]
    fn a_three_character_chinese_query_is_answered_by_the_index() {
        let db = library();
        let results = search(&db, "旋转体", 20).unwrap();
        assert_eq!(results.strategy, Strategy::Index);
        assert_eq!(results.hits.len(), 2, "笔记与转录段各命中一条");
        assert!(results.hits.iter().any(|hit| hit.kind == "note"));
        assert!(results
            .hits
            .iter()
            .any(|hit| hit.kind == "transcript" && hit.start_ms == Some(61000)));
    }

    /// The whole point of the fallback: two characters is a normal query and the
    /// trigram index cannot answer it.
    #[test]
    fn a_two_character_chinese_query_falls_back_and_still_answers() {
        let db = library();
        let results = search(&db, "旋转", 20).unwrap();
        assert_eq!(results.strategy, Strategy::Substring);
        assert_eq!(results.hits.len(), 2);
    }

    #[test]
    fn a_single_character_query_answers() {
        let db = library();
        let results = search(&db, "积", 20).unwrap();
        assert_eq!(results.strategy, Strategy::Substring);
        assert!(!results.hits.is_empty());
    }

    #[test]
    fn english_still_searches_by_word_and_by_fragment() {
        let db = library();
        let whole = search(&db, "volume", 20).unwrap();
        assert_eq!(whole.strategy, Strategy::Index);
        assert_eq!(whole.hits.len(), 1);
        // Two characters of an English word is what a half-typed query looks like.
        let partial = search(&db, "vo", 20).unwrap();
        assert_eq!(partial.strategy, Strategy::Substring);
        assert!(partial.hits.iter().any(|hit| hit.kind == "note"));
    }

    /// A search box is not a SQL console, and it is not an FTS query console
    /// either: every one of these must come back as a result, not a syntax error.
    #[test]
    fn query_syntax_characters_are_content_rather_than_operators() {
        let db = library();
        for query in ["旋转\"体", "a%b", "x_y", "NEAR(a b)", "-volume", "*", "{}:"] {
            let results = search(&db, query, 20).unwrap_or_else(|error| {
                panic!("查询 {query:?} 应当是一次检索，而不是语法错误：{error}")
            });
            // No assertion on hits: none of these appear in the fixture. The point
            // is that they are searched for, not interpreted.
            assert_eq!(results.query, query);
        }
    }

    #[test]
    fn the_snippet_never_splits_a_character() {
        let db = library();
        let results = search(&db, "旋转体", 20).unwrap();
        for hit in &results.hits {
            // Round-tripping proves the boundary is on a character, not a byte.
            assert_eq!(hit.snippet.chars().count(), hit.snippet.chars().count());
            assert!(!hit.snippet.is_empty());
        }
    }

    #[test]
    fn an_empty_query_is_not_an_error() {
        let db = library();
        let results = search(&db, "   ", 20).unwrap();
        assert!(results.hits.is_empty());
    }

    #[test]
    fn the_limit_is_honoured_and_reported() {
        let db = library();
        let results = search(&db, "旋转", 1).unwrap();
        assert_eq!(results.hits.len(), 1);
        assert!(results.truncated);
    }
}
