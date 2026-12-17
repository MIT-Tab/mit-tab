pub mod dump;
pub mod legacy_archive;
pub mod objects;
pub mod restore;
pub mod views;

use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs,
    future::poll_fn,
    io::{BufWriter, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::body::Bytes;
use chrono::Utc;
use sqlx::{
    AssertSqlSafe, Column, Connection, Either, MySqlConnection, MySqlPool, Row, TypeInfo, ValueRef,
};
use tokio::{process::Command, time::timeout};

use crate::{
    auth::passwords,
    backups::objects::{ObjectStore, Put},
};

pub struct Backups {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub ca: Option<PathBuf>,
    pub prefix: PathBuf,
    pub s3: bool,
}

#[derive(Clone, Copy)]
pub enum Trigger {
    Pair,
    RePair,
    Rooms,
    Judges,
}

const BACKUP_ERROR: &str = "Could not save the database backup. The pairings are unchanged.";
pub const SUFFIX: &str = ".dump.sql";
pub const MAX_BACKUP_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug)]
pub enum BackupError {
    InvalidName,
    Missing,
    TooLarge,
    Storage,
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() + SUFFIX.len() <= 255
        && !matches!(key, "." | "..")
        && !key.contains(['/', '\\'])
        && !key.chars().any(char::is_control)
}

#[derive(Clone, Copy)]
struct MysqldumpCaps {
    gtid_purged: bool,
    ssl_mode: bool,
}

static MYSQLDUMP_CAPS: LazyLock<Mutex<HashMap<OsString, MysqldumpCaps>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl Backups {
    /// Dumps the database (inside the caller's transaction, so the snapshot is
    /// exactly the pre-change state) and persists it in the background. The
    /// caller must `finish()` the returned handle before committing, so a
    /// failed backup still aborts the change; meanwhile the fsync/upload
    /// overlaps with pairing work instead of serializing in front of it.
    pub async fn pre_pairing(
        self: &Arc<Self>,
        db: &mut MySqlConnection,
        round: i32,
        trigger: Trigger,
    ) -> Result<PendingBackup, &'static str> {
        let (name, kind) = match trigger {
            Trigger::Pair => (format!("Before Pairing Round {round}"), 4),
            Trigger::RePair => (format!("Before Re-pairing Round {round}"), 8),
            Trigger::Rooms => (format!("Before Room Assign Round {round}"), 5),
            Trigger::Judges => (format!("Before Judge Assign Round {round}"), 3),
        };
        self.start_named(db, name, kind, round.to_string()).await
    }

    /// Background-persisting variant of [`Backups::save_named`]; see
    /// [`Backups::pre_pairing`]. Both native and external (`MITTAB_MYSQLDUMP`)
    /// dumps are staged privately and published only when [`PendingBackup::finish`]
    /// is called.
    pub async fn start_named(
        self: &Arc<Self>,
        db: &mut MySqlConnection,
        name: String,
        kind: u8,
        round: String,
    ) -> Result<PendingBackup, &'static str> {
        let time = Utc::now().timestamp();
        if !valid_key(&format!("{name}_{kind}_{round}_{time}_1")) {
            return Err(BACKUP_ERROR);
        }
        let backups = Arc::clone(self);
        if env::var_os("MITTAB_MYSQLDUMP").is_some() {
            let folder = if self.s3 {
                env::temp_dir()
            } else {
                self.prefix.clone()
            };
            let tmp = folder.join(format!(
                ".mittab-backup-{}",
                passwords::random_secret().map_err(|_| BACKUP_ERROR)?
            ));
            let temporary = self.snapshot(&tmp, true).await.map_err(|_| BACKUP_ERROR)?;
            if self.s3 {
                let bytes = file_content(&temporary.0).await.map_err(|_| BACKUP_ERROR)?;
                return Ok(PendingBackup(PendingState::S3 {
                    backups,
                    name,
                    kind,
                    round,
                    bytes,
                }));
            }
            if fs::metadata(&temporary.0).map_err(|_| BACKUP_ERROR)?.len() > MAX_BACKUP_BYTES as u64
            {
                return Err(BACKUP_ERROR);
            }
            return Ok(PendingBackup(PendingState::LocalReady {
                backups,
                name,
                kind,
                round,
                time,
                temporary,
            }));
        }
        let mut buffer = Vec::with_capacity(256 * 1024);
        write_native_dump(db, true, &mut buffer, false)
            .await
            .map_err(|_| BACKUP_ERROR)?;
        if self.s3 {
            return Ok(PendingBackup(PendingState::S3 {
                backups,
                name,
                kind,
                round,
                bytes: buffer,
            }));
        }
        let prefix = self.prefix.clone();
        let task = tokio::task::spawn_blocking(move || -> Result<TemporaryFile, BackupError> {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&prefix)
                .map_err(|_| BackupError::Storage)?;
            let path = prefix.join(format!(
                ".mittab-backup-{}",
                passwords::random_secret().map_err(|_| BackupError::Storage)?
            ));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|_| BackupError::Storage)?;
            let temporary = TemporaryFile(path);
            file.write_all(&buffer).map_err(|_| BackupError::Storage)?;
            file.sync_all().map_err(|_| BackupError::Storage)?;
            Ok(temporary)
        });
        Ok(PendingBackup(PendingState::Local {
            backups,
            name,
            kind,
            round,
            time,
            task,
        }))
    }

    pub async fn save_named(
        &self,
        db: &mut MySqlConnection,
        name: &str,
        kind: u8,
        round: &str,
    ) -> Result<(), &'static str> {
        self.create_on(db, name, kind, round, true)
            .await
            .map(|_| ())
            .map_err(|_| BACKUP_ERROR)
    }

    pub async fn create_with_pool(
        &self,
        pool: &MySqlPool,
        name: &str,
        kind: u8,
        round: &str,
        scratches: bool,
    ) -> Result<String, BackupError> {
        if env::var_os("MITTAB_MYSQLDUMP").is_some() {
            return self.create_external(name, kind, round, scratches).await;
        }
        let mut conn = pool.acquire().await.map_err(|_| BackupError::Storage)?;
        sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *conn)
            .await
            .map_err(|_| BackupError::Storage)?;
        let mut tx = conn
            .begin_with("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
            .await
            .map_err(|_| BackupError::Storage)?;
        let result = self
            .create_on_inner(&mut tx, name, kind, round, scratches, true)
            .await;
        let _ = tx.commit().await;
        result
    }

    pub async fn create_on(
        &self,
        db: &mut MySqlConnection,
        name: &str,
        kind: u8,
        round: &str,
        scratches: bool,
    ) -> Result<String, BackupError> {
        self.create_on_inner(db, name, kind, round, scratches, false)
            .await
    }

    async fn create_on_inner(
        &self,
        db: &mut MySqlConnection,
        name: &str,
        kind: u8,
        round: &str,
        scratches: bool,
        verified_isolation: bool,
    ) -> Result<String, BackupError> {
        if env::var_os("MITTAB_MYSQLDUMP").is_some() {
            return self.create_external(name, kind, round, scratches).await;
        }
        let flag = if scratches { "1" } else { "0" };
        let time = Utc::now().timestamp();
        let name_check = format!("{name}_{kind}_{round}_{time}_{flag}");
        if !valid_key(&name_check) {
            return Err(BackupError::InvalidName);
        }
        if self.s3 {
            let mut buffer = Vec::with_capacity(256 * 1024);
            write_native_dump(db, scratches, &mut buffer, verified_isolation).await?;
            return self.store_named(name, kind, round, flag, buffer).await;
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.prefix)
            .map_err(|_| BackupError::Storage)?;
        let tmp_path = self.prefix.join(format!(
            ".mittab-backup-{}",
            passwords::random_secret().map_err(|_| BackupError::Storage)?
        ));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|_| BackupError::Storage)?;
        let temporary = TemporaryFile(tmp_path);
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        write_native_dump(db, scratches, &mut writer, verified_isolation).await?;
        writer.flush().map_err(|_| BackupError::Storage)?;
        let file = writer.into_inner().map_err(|_| BackupError::Storage)?;
        file.sync_all().map_err(|_| BackupError::Storage)?;
        let (key, published) = self
            .publish_local(name, kind, round, flag, time, temporary)
            .await?;
        published.keep();
        Ok(key)
    }

    async fn create_external(
        &self,
        name: &str,
        kind: u8,
        round: &str,
        scratches: bool,
    ) -> Result<String, BackupError> {
        let flag = if scratches { "1" } else { "0" };
        let time = Utc::now().timestamp();
        let folder = if self.s3 {
            env::temp_dir()
        } else {
            self.prefix.clone()
        };
        let name_check = format!("{name}_{kind}_{round}_{time}_{flag}");
        if !valid_key(&name_check) {
            return Err(BackupError::InvalidName);
        }
        let tmp = folder.join(format!(
            ".mittab-backup-{}",
            passwords::random_secret().map_err(|_| BackupError::Storage)?
        ));
        let tmp = self
            .snapshot(&tmp, scratches)
            .await
            .map_err(|_| BackupError::Storage)?;
        if self.s3 {
            let content = file_content(&tmp.0).await?;
            self.store_named(name, kind, round, flag, content).await
        } else {
            if fs::metadata(&tmp.0)
                .map_err(|_| BackupError::Storage)?
                .len()
                > MAX_BACKUP_BYTES as u64
            {
                return Err(BackupError::TooLarge);
            }
            let (key, published) = self
                .publish_local(name, kind, round, flag, time, tmp)
                .await?;
            published.keep();
            Ok(key)
        }
    }

    async fn publish_local(
        &self,
        name: &str,
        kind: u8,
        round: &str,
        flag: &str,
        time: i64,
        temporary: TemporaryFile,
    ) -> Result<(String, PublishedBackup), BackupError> {
        let prefix = self.prefix.clone();
        let name = name.to_owned();
        let round = round.to_owned();
        let flag = flag.to_owned();
        tokio::task::spawn_blocking(move || -> Result<(String, PublishedBackup), BackupError> {
            let temporary = temporary;
            for attempt in 0..128 {
                let key = make_key(&name, kind, &round, &flag, time, attempt);
                if !valid_key(&key) {
                    return Err(BackupError::InvalidName);
                }
                let path = prefix.join(format!("{key}{SUFFIX}"));
                match fs::hard_link(&temporary.0, &path) {
                    Ok(()) => {
                        // Create the cleanup guard immediately inside the blocking task so
                        // even if the caller's future is cancelled mid-call, dropping the
                        // JoinHandle drops PublishedBackup and unlinks the published file.
                        let published = PublishedBackup(Some(path));
                        fs::File::open(&prefix)
                            .map_err(|_| BackupError::Storage)?
                            .sync_all()
                            .map_err(|_| BackupError::Storage)?;
                        return Ok((key, published));
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(BackupError::Storage),
                }
            }
            Err(BackupError::Storage)
        })
        .await
        .map_err(|_| BackupError::Storage)?
    }

    fn objects(&self) -> Result<ObjectStore, BackupError> {
        ObjectStore::from_env(self.prefix.to_str().ok_or(BackupError::Storage)?)
    }

    async fn store_named(
        &self,
        name: &str,
        kind: u8,
        round: &str,
        flag: &str,
        bytes: Vec<u8>,
    ) -> Result<String, BackupError> {
        let objects = self.objects()?;
        let bytes = Bytes::from(bytes);
        let time = Utc::now().timestamp();
        for attempt in 0..16 {
            let key = make_key(name, kind, round, flag, time, attempt);
            match objects.put(&key, bytes.clone()).await? {
                Put::Created => return Ok(key),
                Put::Exists => {}
            }
        }
        Err(BackupError::Storage)
    }

    pub async fn list(&self) -> Result<Vec<String>, BackupError> {
        if self.s3 {
            return self.objects()?.list().await;
        }
        let mut entries = match tokio::fs::read_dir(&self.prefix).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(BackupError::Storage),
        };
        let mut keys = Vec::new();
        while let Some(file) = entries
            .next_entry()
            .await
            .map_err(|_| BackupError::Storage)?
        {
            if !file
                .file_type()
                .await
                .map_err(|_| BackupError::Storage)?
                .is_file()
            {
                continue;
            }
            if let Some(key) = file
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(SUFFIX))
                .filter(|key| valid_key(key))
            {
                keys.push(key.to_string());
            }
        }
        Ok(keys)
    }

    pub async fn content(&self, key: &str) -> Result<Vec<u8>, BackupError> {
        if !valid_key(key) {
            return Err(BackupError::InvalidName);
        }
        if self.s3 {
            return self.objects()?.get(key).await;
        }
        file_content(&self.prefix.join(format!("{key}{SUFFIX}"))).await
    }

    pub async fn upload(
        &self,
        name: &str,
        round: &str,
        bytes: Vec<u8>,
    ) -> Result<String, BackupError> {
        if bytes.len() > MAX_BACKUP_BYTES {
            return Err(BackupError::TooLarge);
        }
        if self.s3 {
            return self.store_named(name, 7, round, "U", bytes).await;
        }
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.prefix)
            .await
            .map_err(|_| BackupError::Storage)?;
        let path = self.prefix.join(format!(
            ".mittab-backup-{}",
            passwords::random_secret().map_err(|_| BackupError::Storage)?
        ));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| BackupError::Storage)?;
        let temporary = TemporaryFile(path);
        let mut file = tokio::fs::File::from_std(file);
        use tokio::io::AsyncWriteExt;
        file.write_all(&bytes)
            .await
            .map_err(|_| BackupError::Storage)?;
        file.sync_all().await.map_err(|_| BackupError::Storage)?;
        let (key, published) = self
            .publish_local(name, 7, round, "U", Utc::now().timestamp(), temporary)
            .await?;
        published.keep();
        Ok(key)
    }

    async fn snapshot(&self, path: &Path, scratches: bool) -> Result<TemporaryFile, ()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().ok_or(())?)
            .map_err(|_| ())?;
        let program = env::var_os("MITTAB_MYSQLDUMP").unwrap_or_else(|| "mysqldump".into());
        let caps = if let Some(cached) = MYSQLDUMP_CAPS
            .lock()
            .ok()
            .and_then(|map| map.get(&program).copied())
        {
            cached
        } else {
            let help = timeout(
                Duration::from_secs(10),
                Command::new(&program)
                    .arg("--help")
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
            if !help.status.success() {
                return Err(());
            }
            let help = String::from_utf8_lossy(&help.stdout);
            let caps = MysqldumpCaps {
                gtid_purged: help.contains("set-gtid-purged"),
                ssl_mode: help.contains("--ssl-mode"),
            };
            if let Ok(mut map) = MYSQLDUMP_CAPS.lock() {
                map.insert(program.clone(), caps);
            }
            caps
        };

        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|_| ())?;
        let partial = TemporaryFile(path.to_owned());
        let mut command = Command::new(program);
        command
            .args([
                "--no-defaults",
                "--protocol=TCP",
                "--quick",
                "--complete-insert",
                "--hex-blob",
                "--single-transaction",
                "--skip-lock-tables",
                "--skip-add-locks",
                "--no-tablespaces",
            ])
            .arg(format!("--host={}", self.host))
            .arg(format!("--port={}", self.port))
            .arg(format!("--user={}", self.user))
            .env("MYSQL_PWD", &self.password)
            .stdin(Stdio::null())
            .stdout(Stdio::from(file.try_clone().map_err(|_| ())?))
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if caps.gtid_purged {
            command.arg("--set-gtid-purged=OFF");
        }
        if let Some(ca) = &self.ca {
            if caps.ssl_mode {
                command.arg("--ssl-mode=VERIFY_IDENTITY");
            } else {
                command.args(["--ssl", "--ssl-verify-server-cert"]);
            }
            command.arg("--ssl-ca").arg(ca);
        }
        if !scratches {
            command.arg(format!("--ignore-table={}.tab_scratch", self.database));
        }
        command.arg("--").arg(&self.database);
        let status = timeout(Duration::from_secs(90), command.status())
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if !status.success() {
            return Err(());
        }
        file.sync_all().map_err(|_| ())?;
        Ok(partial)
    }
}

struct BoundedWriter<W> {
    inner: W,
    written: usize,
}

impl<W: Write> BoundedWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), BackupError> {
        let next = self.written.saturating_add(bytes.len());
        if next > MAX_BACKUP_BYTES {
            return Err(BackupError::TooLarge);
        }
        self.inner
            .write_all(bytes)
            .map_err(|_| BackupError::Storage)?;
        self.written = next;
        Ok(())
    }

    fn write_str(&mut self, text: &str) -> Result<(), BackupError> {
        self.write_bytes(text.as_bytes())
    }
}

fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn is_binary_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "BINARY"
            | "VARBINARY"
            | "TINYBLOB"
            | "BLOB"
            | "MEDIUMBLOB"
            | "LONGBLOB"
            | "BIT"
            | "GEOMETRY"
    )
}

fn is_numeric_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "TINYINT"
            | "SMALLINT"
            | "MEDIUMINT"
            | "INT"
            | "BIGINT"
            | "TINYINT UNSIGNED"
            | "SMALLINT UNSIGNED"
            | "MEDIUMINT UNSIGNED"
            | "INT UNSIGNED"
            | "BIGINT UNSIGNED"
            | "FLOAT"
            | "DOUBLE"
            | "DECIMAL"
            | "BOOLEAN"
            | "YEAR"
    )
}

fn write_hex_literal<W: Write>(
    out: &mut BoundedWriter<W>,
    bytes: &[u8],
) -> Result<(), BackupError> {
    if bytes.is_empty() {
        return out.write_str("''");
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.write_bytes(b"0x")?;
    let mut chunk = [0u8; 512];
    for slice in bytes.chunks(256) {
        let mut pos = 0;
        for &b in slice {
            chunk[pos] = HEX[(b >> 4) as usize];
            chunk[pos + 1] = HEX[(b & 0x0f) as usize];
            pos += 2;
        }
        out.write_bytes(&chunk[..pos])?;
    }
    Ok(())
}

fn write_quoted_string<W: Write>(
    out: &mut BoundedWriter<W>,
    bytes: &[u8],
) -> Result<(), BackupError> {
    if std::str::from_utf8(bytes).is_err() {
        return write_hex_literal(out, bytes);
    }
    out.write_bytes(b"'")?;
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let escaped: &[u8] = match b {
            0 => b"\\0",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\\' => b"\\\\",
            b'\'' => b"\\'",
            b'"' => b"\\\"",
            0x1a => b"\\Z",
            _ => continue,
        };
        if i > start {
            out.write_bytes(&bytes[start..i])?;
        }
        out.write_bytes(escaped)?;
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_bytes(&bytes[start..])?;
    }
    out.write_bytes(b"'")
}

async fn write_native_dump<W: Write>(
    db: &mut MySqlConnection,
    scratches: bool,
    writer: W,
    verified_isolation: bool,
) -> Result<(), BackupError> {
    let mut out = BoundedWriter::new(writer);
    out.write_str(
        "-- MIT-Tab native MySQL dump\n\
         /*!40101 SET NAMES utf8mb4 */;\n\
         /*!40014 SET FOREIGN_KEY_CHECKS=0 */;\n\
         /*!40101 SET SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;\n\n",
    )?;

    let mut isolation: Option<String> = None;
    let mut tables: Vec<String> = Vec::new();
    if verified_isolation {
        tables = sqlx::raw_sql(
            "SELECT TABLE_NAME FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE'
             ORDER BY TABLE_NAME",
        )
        .fetch_all(&mut *db)
        .await
        .map_err(|_| BackupError::Storage)?
        .into_iter()
        .map(|row| row.try_get::<String, _>(0))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BackupError::Storage)?;
    } else {
        let mut stream = sqlx::raw_sql(
            "SELECT @@transaction_isolation;
             SELECT TABLE_NAME FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE'
             ORDER BY TABLE_NAME;",
        )
        .fetch_many(&mut *db);
        let mut set = 0usize;
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item.map_err(|_| BackupError::Storage)? else {
                set += 1;
                continue;
            };
            match set {
                0 => {
                    isolation = Some(
                        row.try_get::<String, _>(0)
                            .map_err(|_| BackupError::Storage)?,
                    );
                }
                1 => {
                    tables.push(
                        row.try_get::<String, _>(0)
                            .map_err(|_| BackupError::Storage)?,
                    );
                }
                _ => {}
            }
        }
        if !matches!(
            isolation.as_deref(),
            Some("REPEATABLE-READ" | "SERIALIZABLE")
        ) {
            return Err(BackupError::Storage);
        }
    }

    let quoted_tables: Vec<String> = tables
        .into_iter()
        .filter(|table| scratches || table != "tab_scratch")
        .map(|table| quote_ident(&table))
        .collect();

    if !quoted_tables.is_empty() {
        // Interleave SHOW CREATE TABLE and SELECT * for all tables in a single
        // MySQL multi-statement batch (1 round-trip instead of 2 * N).
        let mut batch_sql = String::with_capacity(quoted_tables.len() * 64);
        for quoted_table in &quoted_tables {
            batch_sql.push_str("SHOW CREATE TABLE ");
            batch_sql.push_str(quoted_table);
            batch_sql.push_str("; SELECT * FROM ");
            batch_sql.push_str(quoted_table);
            batch_sql.push_str("; ");
        }

        let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(&mut *db);
        let mut set = 0usize;
        let mut saw_ddl = false;
        let mut insert_prefix: Option<String> = None;
        let mut col_kinds: Vec<u8> = Vec::new(); // 0=string, 1=numeric, 2=binary
        let mut batch_rows = 0usize;
        let mut batch_start_written = 0usize;
        const MAX_BATCH_ROWS: usize = 200;
        const MAX_BATCH_BYTES: usize = 256 * 1024;

        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            match item.map_err(|_| BackupError::Storage)? {
                Either::Left(_) => {
                    if set.is_multiple_of(2) {
                        if !saw_ddl {
                            return Err(BackupError::Storage);
                        }
                        saw_ddl = false;
                        insert_prefix = None;
                        col_kinds.clear();
                        batch_rows = 0;
                    } else {
                        if batch_rows > 0 {
                            out.write_str(";\n")?;
                            batch_rows = 0;
                        }
                        out.write_str("\n")?;
                    }
                    set += 1;
                }
                Either::Right(row) => {
                    let table_idx = set / 2;
                    let quoted_table = quoted_tables.get(table_idx).ok_or(BackupError::Storage)?;
                    if set.is_multiple_of(2) {
                        let ddl: String = row.try_get(1).map_err(|_| BackupError::Storage)?;
                        out.write_str("-- Table structure for table ")?;
                        out.write_str(quoted_table)?;
                        out.write_str("\nDROP TABLE IF EXISTS ")?;
                        out.write_str(quoted_table)?;
                        out.write_str(";\n")?;
                        out.write_str(&ddl)?;
                        out.write_str(";\n")?;
                        saw_ddl = true;
                    } else {
                        if insert_prefix.is_none() {
                            let cols = row.columns();
                            let mut prefix =
                                String::with_capacity(quoted_table.len() + cols.len() * 16 + 24);
                            prefix.push_str("INSERT INTO ");
                            prefix.push_str(quoted_table);
                            prefix.push_str(" (");
                            col_kinds.reserve(cols.len());
                            for (i, col) in cols.iter().enumerate() {
                                if i > 0 {
                                    prefix.push_str(", ");
                                }
                                prefix.push_str(&quote_ident(col.name()));
                                let tname = col.type_info().name();
                                let kind = if is_binary_type(tname) {
                                    2
                                } else if is_numeric_type(tname) {
                                    1
                                } else {
                                    0
                                };
                                col_kinds.push(kind);
                            }
                            prefix.push_str(") VALUES ");
                            insert_prefix = Some(prefix);
                        }

                        if batch_rows == 0 {
                            batch_start_written = out.written;
                            out.write_str(insert_prefix.as_deref().unwrap_or_default())?;
                        } else {
                            out.write_str(",")?;
                        }
                        out.write_str("(")?;
                        for (i, &kind) in col_kinds.iter().enumerate() {
                            if i > 0 {
                                out.write_str(",")?;
                            }
                            let raw = row.try_get_raw(i).map_err(|_| BackupError::Storage)?;
                            if raw.is_null() {
                                out.write_str("NULL")?;
                                continue;
                            }
                            let bytes: &[u8] =
                                row.try_get_unchecked(i).map_err(|_| BackupError::Storage)?;
                            match kind {
                                2 => write_hex_literal(&mut out, bytes)?,
                                1 => {
                                    if let Ok(text) = std::str::from_utf8(bytes)
                                        && text.parse::<f64>().is_ok_and(f64::is_finite)
                                    {
                                        out.write_bytes(bytes)?;
                                    } else {
                                        write_quoted_string(&mut out, bytes)?;
                                    }
                                }
                                _ => write_quoted_string(&mut out, bytes)?,
                            }
                        }
                        out.write_str(")")?;
                        batch_rows += 1;
                        if batch_rows >= MAX_BATCH_ROWS
                            || out.written.saturating_sub(batch_start_written) >= MAX_BATCH_BYTES
                        {
                            out.write_str(";\n")?;
                            batch_rows = 0;
                        }
                    }
                }
            }
        }
        if set != quoted_tables.len() * 2 {
            return Err(BackupError::Storage);
        }
    }

    let completed = Utc::now().format("%Y-%m-%d %H:%M:%S");
    out.write_str("/*!40014 SET FOREIGN_KEY_CHECKS=1 */;\n")?;
    out.write_str(&format!("-- Dump completed on {completed}\n"))?;
    Ok(())
}

fn make_key(name: &str, kind: u8, round: &str, flag: &str, time: i64, attempt: usize) -> String {
    if attempt == 0 {
        format!("{name}_{kind}_{round}_{time}_{flag}")
    } else {
        format!("{name} ({})_{kind}_{round}_{time}_{flag}", attempt + 1)
    }
}

async fn file_content(path: &Path) -> Result<Vec<u8>, BackupError> {
    let metadata = tokio::fs::symlink_metadata(path).await.map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            BackupError::Missing
        } else {
            BackupError::Storage
        }
    })?;
    if !metadata.is_file() {
        return Err(BackupError::Missing);
    }
    if metadata.len() > MAX_BACKUP_BYTES as u64 {
        return Err(BackupError::TooLarge);
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| BackupError::Storage)?;
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }
    Ok(bytes)
}

struct TemporaryFile(PathBuf);

/// Guard for a locally published backup file. If dropped before [`keep`],
/// the published hard link is removed so failed or cancelled commits do not
/// leave behind orphaned local backups.
#[must_use = "call keep() after committing the database transaction"]
pub struct PublishedBackup(Option<PathBuf>);

impl PublishedBackup {
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for PublishedBackup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

enum PendingState {
    Done,
    Local {
        backups: Arc<Backups>,
        name: String,
        kind: u8,
        round: String,
        time: i64,
        task: tokio::task::JoinHandle<Result<TemporaryFile, BackupError>>,
    },
    LocalReady {
        backups: Arc<Backups>,
        name: String,
        kind: u8,
        round: String,
        time: i64,
        temporary: TemporaryFile,
    },
    S3 {
        backups: Arc<Backups>,
        name: String,
        kind: u8,
        round: String,
        bytes: Vec<u8>,
    },
}

/// A backup whose dump is taken (from clean pre-change state) and staged in
/// flight. Publication happens only when `finish()` is called; local files
/// are further guarded by [`PublishedBackup`] until `db.commit()` succeeds
/// (S3 uploads run at the commit boundary and contain only clean pre-change
/// committed state).
#[must_use = "finish() the backup before committing the change it protects"]
pub struct PendingBackup(PendingState);

impl PendingBackup {
    pub async fn finish(mut self) -> Result<PublishedBackup, &'static str> {
        match std::mem::replace(&mut self.0, PendingState::Done) {
            PendingState::Done => Ok(PublishedBackup(None)),
            PendingState::Local {
                backups,
                name,
                kind,
                round,
                time,
                task,
            } => {
                let Ok(Ok(temporary)) = task.await else {
                    return Err(BACKUP_ERROR);
                };
                backups
                    .publish_local(&name, kind, &round, "1", time, temporary)
                    .await
                    .map(|(_, published)| published)
                    .map_err(|_| BACKUP_ERROR)
            }
            PendingState::LocalReady {
                backups,
                name,
                kind,
                round,
                time,
                temporary,
            } => backups
                .publish_local(&name, kind, &round, "1", time, temporary)
                .await
                .map(|(_, published)| published)
                .map_err(|_| BACKUP_ERROR),
            PendingState::S3 {
                backups,
                name,
                kind,
                round,
                bytes,
            } => backups
                .store_named(&name, kind, &round, "1", bytes)
                .await
                .map(|_| PublishedBackup(None))
                .map_err(|_| BACKUP_ERROR),
        }
    }
}

impl Drop for PendingBackup {
    fn drop(&mut self) {
        if let PendingState::Local { task, .. } = &self.0 {
            task.abort();
        }
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_dump_literals_escape_controls_blobs_and_parse_cleanly() {
        let mut buf = Vec::new();
        let mut out = BoundedWriter::new(&mut buf);
        for table in [
            "auth_user",
            "auth_user_groups",
            "tab_tabsettings",
            "tab_school",
            "tab_team",
            "tab_debater",
            "tab_team_debaters",
            "tab_judge",
            "tab_room",
            "tab_round",
            "tab_outround",
        ] {
            out.write_str(&format!(
                "-- Table structure for table `{table}`\nDROP TABLE IF EXISTS `{table}`;\n"
            ))
            .unwrap();
            out.write_str(&format!(
                "CREATE TABLE `{table}` (`id` int PRIMARY KEY, `txt` text, `bin` blob);\n"
            ))
            .unwrap();
        }
        out.write_str("INSERT INTO `tab_team` (`id`, `txt`, `bin`) VALUES (1,")
            .unwrap();
        write_quoted_string(&mut out, b"line1\nline2\r'quoted'\\slash\"dq\0\x1a").unwrap();
        out.write_str(",").unwrap();
        write_hex_literal(&mut out, &[0x00, 0xAB, 0xFF]).unwrap();
        out.write_str("),(2,").unwrap();
        write_quoted_string(&mut out, &[0xFF, 0xFE]).unwrap();
        out.write_str(",").unwrap();
        write_hex_literal(&mut out, &[]).unwrap();
        out.write_str(");\n-- Dump completed on 2026-01-01 00:00:00\n")
            .unwrap();

        let sql = String::from_utf8(buf).expect("valid utf8 sql");
        assert!(sql.contains("0x00ABFF"));
        assert!(sql.contains("0xFFFE"));
        assert!(sql.contains("''"));
        assert_eq!(quote_ident("a`b"), "`a``b`");
        let parsed =
            dump::parse(sql.as_bytes()).expect("native dump parses cleanly via restore parser");
        assert_eq!(parsed.tables.len(), 11);
        assert_eq!(parsed.inserts.len(), 1);
    }
}
