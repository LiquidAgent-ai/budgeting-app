//! Watch a local folder for bank/card exports and import them without Teller or Plaid.
//!
//! Drop files into a subfolder named after the Anchored account, or map names in
//! `mapping.json`. Anchored never stores bank passwords and never logs into a bank.

use crate::config::logging::{error_event, short_reason};
use crate::db::Db;
use crate::import;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const SETTLE_SECS: u64 = 2;
const STATEMENT_EXTS: &[&str] = &["csv", "tsv", "txt", "ofx", "qfx", "qif"];
const SKIP_EXTS: &[&str] = &["crdownload", "part", "tmp", "download", "partial"];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanSummary {
    pub imported_files: usize,
    pub skipped_files: usize,
    pub unmatched_files: usize,
    pub failed_files: usize,
    pub imported_rows: usize,
    pub skipped_rows: usize,
}

impl ScanSummary {
    pub fn did_work(&self) -> bool {
        self.imported_files + self.skipped_files + self.failed_files > 0
    }
}

pub fn ensure_layout(inbox_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(inbox_dir)
        .map_err(|_| "could not create the statement inbox".to_string())?;
    fs::create_dir_all(inbox_dir.join("processed"))
        .map_err(|_| "could not create the statement inbox".to_string())?;
    fs::create_dir_all(inbox_dir.join("failed"))
        .map_err(|_| "could not create the statement inbox".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(inbox_dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn scan_once(db: &Db, inbox_dir: &Path) -> Result<ScanSummary, String> {
    ensure_layout(inbox_dir)?;
    let mapping = load_mapping(inbox_dir);
    let mut summary = ScanSummary::default();
    let mut files = Vec::new();
    collect_statement_files(inbox_dir, inbox_dir, &mut files)?;

    for path in files {
        match import_one(db, inbox_dir, &path, &mapping) {
            Ok(FileOutcome::Imported { imported, skipped }) => {
                summary.imported_files += 1;
                summary.imported_rows += imported;
                summary.skipped_rows += skipped;
            }
            Ok(FileOutcome::SkippedDuplicate) => {
                summary.skipped_files += 1;
            }
            Ok(FileOutcome::Unmatched) => {
                summary.unmatched_files += 1;
            }
            Ok(FileOutcome::NotReady) => {}
            Err(_) => {
                summary.failed_files += 1;
                let _ = move_aside(inbox_dir, &path, "failed");
            }
        }
    }
    Ok(summary)
}

enum FileOutcome {
    Imported { imported: usize, skipped: usize },
    SkippedDuplicate,
    Unmatched,
    NotReady,
}

fn import_one(
    db: &Db,
    inbox_dir: &Path,
    path: &Path,
    mapping: &HashMap<String, String>,
) -> Result<FileOutcome, String> {
    if !file_is_ready(path)? {
        return Ok(FileOutcome::NotReady);
    }
    let Some(account_ref) = account_ref_for(inbox_dir, path, mapping) else {
        return Ok(FileOutcome::Unmatched);
    };
    let account_id = match import::find_account_id(db, &account_ref) {
        Ok(id) => id,
        Err(_) => return Ok(FileOutcome::Unmatched),
    };
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("statement.csv");
    let bytes = fs::read(path).map_err(|_| "could not read a statement file".to_string())?;
    match import::import_bytes(db, &account_id, filename, &bytes) {
        Ok(result) => {
            move_aside(inbox_dir, path, "processed")?;
            if result.imported == 0 {
                Ok(FileOutcome::SkippedDuplicate)
            } else {
                Ok(FileOutcome::Imported {
                    imported: result.imported,
                    skipped: result.skipped,
                })
            }
        }
        Err(err) => {
            error_event(&format!(
                "statement inbox import failed: {}",
                short_reason(&err)
            ));
            Err(err)
        }
    }
}

fn account_ref_for(
    inbox_dir: &Path,
    path: &Path,
    mapping: &HashMap<String, String>,
) -> Option<String> {
    let filename = path.file_name()?.to_str()?;
    if let Some(mapped) = lookup_mapping(mapping, filename) {
        return Some(mapped);
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        if let Some(mapped) = lookup_mapping(mapping, stem) {
            return Some(mapped);
        }
    }
    let parent = path.parent()?;
    if parent != inbox_dir {
        if let Some(folder) = parent.file_name().and_then(|n| n.to_str()) {
            if let Some(mapped) = lookup_mapping(mapping, folder) {
                return Some(mapped);
            }
            return Some(folder.to_string());
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
}

fn lookup_mapping(mapping: &HashMap<String, String>, key: &str) -> Option<String> {
    if let Some(value) = mapping.get(key) {
        return Some(value.clone());
    }
    let needle = import::normalize_account_key(key);
    mapping.iter().find_map(|(k, v)| {
        if import::normalize_account_key(k) == needle {
            Some(v.clone())
        } else {
            None
        }
    })
}

fn load_mapping(inbox_dir: &Path) -> HashMap<String, String> {
    let path = inbox_dir.join("mapping.json");
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        error_event("statement inbox mapping.json could not be read");
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (key, value) in map {
        if let Some(name) = value.as_str() {
            let name = name.trim();
            if !key.trim().is_empty() && !name.is_empty() {
                out.insert(key, name.to_string());
            }
        }
    }
    out
}

fn collect_statement_files(
    inbox_dir: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|_| "could not read the statement inbox".to_string())?;
    for entry in entries {
        let entry = entry.map_err(|_| "could not read the statement inbox".to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|_| "could not read the statement inbox".to_string())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if dir != inbox_dir {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.eq_ignore_ascii_case("processed") || name.eq_ignore_ascii_case("failed") {
                continue;
            }
            collect_statement_files(inbox_dir, &path, out)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if is_statement_file(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_statement_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.eq_ignore_ascii_case("mapping.json") || name.starts_with('.') {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if SKIP_EXTS.iter().any(|skip| *skip == ext) {
        return false;
    }
    STATEMENT_EXTS.iter().any(|ok| *ok == ext)
}

fn file_is_ready(path: &Path) -> Result<bool, String> {
    let meta = fs::metadata(path).map_err(|_| "could not read a statement file".to_string())?;
    if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
        return Err("statement file is empty or larger than 8 MB".into());
    }
    let modified = meta
        .modified()
        .unwrap_or(SystemTime::UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(now.saturating_sub(modified) >= SETTLE_SECS)
}

fn move_aside(inbox_dir: &Path, path: &Path, bucket: &str) -> Result<(), String> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("statement");
    let account_folder = path
        .parent()
        .filter(|parent| *parent != inbox_dir)
        .and_then(|parent| parent.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unfiled");
    let dest_dir = inbox_dir.join(bucket).join(sanitize_folder(account_folder));
    fs::create_dir_all(&dest_dir).map_err(|_| "could not archive a statement file".to_string())?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let mut dest = dest_dir.join(format!("{stamp}-{filename}"));
    let mut n = 1u32;
    while dest.exists() {
        dest = dest_dir.join(format!("{stamp}-{n}-{filename}"));
        n += 1;
    }
    fs::rename(path, dest).map_err(|_| "could not archive a statement file".to_string())?;
    Ok(())
}

fn sanitize_folder(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "unfiled".into()
    } else {
        cleaned.to_string()
    }
}

/// Used by tests to confirm an account exists after inbox import.
#[cfg(test)]
fn transaction_count(db: &Db) -> i64 {
    let conn = db.lock().unwrap();
    conn.query_row("SELECT COUNT(*) FROM transactions", [], |r| r.get(0))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::sql;
    use rusqlite::params;
    use std::time::Duration;
    use uuid::Uuid;

    fn temp_pair() -> (PathBuf, Db) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("anchored-inbox-test-{nanos}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = Db::open(
            dir.join("anchored.db"),
            "inbox-test-key-value-32chars-min".into(),
        )
        .unwrap();
        (dir, db)
    }

    fn add_account(db: &Db, name: &str) -> String {
        let id = Uuid::new_v4().to_string();
        let conn = db.lock().unwrap();
        conn.execute(
            sql::INSERT_MANUAL_ACCOUNT,
            params![id, name, "checking", 0.0, 0.0, Option::<String>::None],
        )
        .unwrap();
        id
    }

    fn drop_csv(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            "Date,Description,Amount\n2024-06-01,RENT,1850.00\n2024-06-02,PAYROLL,-3200.00\n",
        )
        .unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        let aged = SystemTime::now()
            .checked_sub(Duration::from_secs(SETTLE_SECS + 2))
            .unwrap();
        file.set_modified(aged).unwrap();
    }

    #[test]
    fn imports_file_from_account_named_folder() {
        let (dir, db) = temp_pair();
        add_account(&db, "Everyday Checking");
        let inbox = dir.join("inbox");
        drop_csv(&inbox.join("Everyday Checking").join("export.csv"));
        let summary = scan_once(&db, &inbox).unwrap();
        assert_eq!(summary.imported_files, 1);
        assert_eq!(summary.imported_rows, 2);
        assert_eq!(transaction_count(&db), 2);
        assert!(!inbox.join("Everyday Checking").join("export.csv").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mapping_json_sends_root_file_to_account() {
        let (dir, db) = temp_pair();
        add_account(&db, "Amex Gold");
        let inbox = dir.join("inbox");
        ensure_layout(&inbox).unwrap();
        fs::write(
            inbox.join("mapping.json"),
            r#"{"Activity.csv":"Amex Gold"}"#,
        )
        .unwrap();
        drop_csv(&inbox.join("Activity.csv"));
        let summary = scan_once(&db, &inbox).unwrap();
        assert_eq!(summary.imported_files, 1);
        assert_eq!(transaction_count(&db), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unmatched_file_stays_in_inbox() {
        let (dir, db) = temp_pair();
        add_account(&db, "Everyday Checking");
        let inbox = dir.join("inbox");
        drop_csv(&inbox.join("unknown-bank.csv"));
        let summary = scan_once(&db, &inbox).unwrap();
        assert_eq!(summary.unmatched_files, 1);
        assert_eq!(transaction_count(&db), 0);
        assert!(inbox.join("unknown-bank.csv").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_symlinks_and_partial_downloads() {
        let (dir, db) = temp_pair();
        add_account(&db, "Everyday Checking");
        let inbox = dir.join("inbox");
        ensure_layout(&inbox).unwrap();
        fs::create_dir_all(inbox.join("Everyday Checking")).unwrap();
        fs::write(
            inbox
                .join("Everyday Checking")
                .join("export.csv.crdownload"),
            "x",
        )
        .unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                dir.join("anchored.db"),
                inbox.join("Everyday Checking").join("leak.csv"),
            )
            .unwrap();
        }
        let summary = scan_once(&db, &inbox).unwrap();
        assert_eq!(summary.imported_files, 0);
        assert_eq!(transaction_count(&db), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
