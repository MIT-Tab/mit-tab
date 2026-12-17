use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

use crate::backups::{Backups, objects::ObjectStore};

use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions, MySqlSslMode};

pub struct PoolConfig {
    pub max_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Option<Duration>,
}

impl PoolConfig {
    fn from_lookup<F>(mut get: F) -> Result<Self, &'static str>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let shared = get("MYSQL_SHARED_CLUSTER").is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        });
        let max_connections = match non_empty(&mut get, "MITTAB_DATABASE_POOL_SIZE") {
            Some(value) => parse_bounded_u32(
                &value,
                1,
                64,
                "MITTAB_DATABASE_POOL_SIZE must be an integer between 1 and 64",
            )?,
            None if shared => shared_pool_size(&mut get),
            None => 10,
        };
        let acquire_seconds = match non_empty(&mut get, "MITTAB_DATABASE_ACQUIRE_TIMEOUT_SECONDS") {
            Some(value) => parse_bounded_u64(
                &value,
                1,
                300,
                "MITTAB_DATABASE_ACQUIRE_TIMEOUT_SECONDS must be an integer between 1 and 300",
            )?,
            None if shared => 10,
            None => 5,
        };
        let idle_timeout = match non_empty(&mut get, "MITTAB_DATABASE_IDLE_TIMEOUT_SECONDS") {
            Some(value) => Some(Duration::from_secs(parse_bounded_u64(
                &value,
                1,
                3600,
                "MITTAB_DATABASE_IDLE_TIMEOUT_SECONDS must be an integer between 1 and 3600",
            )?)),
            None if shared => Some(Duration::from_secs(30)),
            None => None,
        };
        Ok(Self {
            max_connections,
            acquire_timeout: Duration::from_secs(acquire_seconds),
            idle_timeout,
        })
    }
}

fn non_empty<F>(get: &mut F, name: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    get(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn parse_bounded_u32(
    value: &str,
    min: u32,
    max: u32,
    message: &'static str,
) -> Result<u32, &'static str> {
    value
        .parse::<u32>()
        .ok()
        .filter(|number| (min..=max).contains(number))
        .ok_or(message)
}

fn parse_bounded_u64(
    value: &str,
    min: u64,
    max: u64,
    message: &'static str,
) -> Result<u64, &'static str> {
    value
        .parse::<u64>()
        .ok()
        .filter(|number| (min..=max).contains(number))
        .ok_or(message)
}

fn shared_pool_size<F>(get: &mut F) -> u32
where
    F: FnMut(&str) -> Option<String>,
{
    let workers = non_empty(get, "GUNICORN_WORKERS")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|&value| value > 0);
    let connections = non_empty(get, "GUNICORN_CONNECTIONS")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|&value| value > 0);
    match (workers, connections) {
        (Some(workers), Some(connections)) => workers.saturating_mul(connections).clamp(1, 64),
        // Leave two connections free for backup/restore under the minimum 4-connection tenant budget.
        _ => 2,
    }
}

pub struct Config {
    pub listen: SocketAddr,
    pub db: MySqlConnectOptions,
    pub pool: PoolConfig,
    pub django_secret: Option<String>,
    pub signing_key: Option<String>,
    pub backups: Backups,
}

impl Config {
    pub fn from_env() -> Result<Self, &'static str> {
        let listen = env::var("MITTAB_RUST_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:8000".into())
            .parse()
            .map_err(|_| "MITTAB_RUST_LISTEN must be a socket address")?;
        let pool = PoolConfig::from_lookup(|name| env::var(name).ok())?;
        let host = env::var("MYSQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let port = env::var("MYSQL_PORT")
            .unwrap_or_else(|_| "3306".into())
            .parse()
            .map_err(|_| "MYSQL_PORT must be a TCP port")?;
        let database = env::var("MYSQL_DATABASE").unwrap_or_else(|_| "mittab".into());
        let username = env::var("MYSQL_USER").unwrap_or_else(|_| "root".into());
        let password = env::var("MYSQL_PASSWORD").unwrap_or_default();
        let options = MySqlConnectOptions::new()
            .host(&host)
            .port(port)
            .database(&database)
            .username(&username)
            .password(&password)
            .charset("utf8mb4")
            .timezone(Some("+00:00".into()));

        let (db, ca) = if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            (options.ssl_mode(MySqlSslMode::Preferred), None)
        } else {
            let ca = env::var_os("MYSQL_SSL_CA")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from("tmp").join(
                        env::var_os("MYSQL_SSL_FILENAME")
                            .unwrap_or_else(|| "digitalocean-db-ca.pem".into()),
                    )
                });
            if !ca.is_file() {
                return Err("Configure a readable MYSQL_SSL_CA for remote MySQL");
            }
            (
                options.ssl_mode(MySqlSslMode::VerifyIdentity).ssl_ca(&ca),
                Some(ca),
            )
        };
        let (s3, prefix) = backup_destination()?;
        let django_secret = env::var("MITTAB_DJANGO_SECRET_KEY")
            .ok()
            .filter(|key| !key.is_empty());
        let signing_key = non_empty(&mut |name| env::var(name).ok(), "MITTAB_SIGNING_KEY");
        if signing_key.as_ref().is_some_and(|key| key.len() < 32) {
            return Err("MITTAB_SIGNING_KEY must contain at least 32 bytes");
        }
        Ok(Self {
            listen,
            db,
            pool,
            django_secret,
            signing_key,
            backups: Backups {
                host,
                port,
                database,
                user: username,
                password,
                ca,
                prefix,
                s3,
            },
        })
    }

    pub async fn connect(&self) -> Result<sqlx::MySqlPool, &'static str> {
        let mut options = MySqlPoolOptions::new()
            .max_connections(self.pool.max_connections)
            .acquire_timeout(self.pool.acquire_timeout);
        if let Some(idle_timeout) = self.pool.idle_timeout {
            options = options.idle_timeout(Some(idle_timeout));
        }
        options
            .after_connect(|db, _| {
                Box::pin(async move {
                    sqlx::query("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                        .execute(db)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(self.db.clone())
            .await
            .map_err(|_| "Could not connect to the MySQL database")
    }
}

// Validate configuration locally before initialization. Never probe a bucket,
// and never fall back to a shared prefix or ephemeral disk on a configuration error.
fn backup_destination() -> Result<(bool, PathBuf), &'static str> {
    let storage = env::var_os("BACKUP_STORAGE").unwrap_or_default();
    let prefix = env::var_os("BACKUP_PREFIX").filter(|value| !value.is_empty());
    match storage.to_str().map(str::trim) {
        Some("" | "LOCAL") => Ok((
            false,
            prefix
                .map(PathBuf::from)
                .unwrap_or_else(|| "mittab/backups".into()),
        )),
        Some("S3") => {
            let prefix = prefix
                .as_deref()
                .and_then(|value| value.to_str())
                .filter(|value| !value.trim().is_empty())
                .ok_or("Set a tournament-specific BACKUP_PREFIX for S3 backups")?;
            ObjectStore::from_env(prefix)
                .map_err(|_| "Invalid S3 backup configuration. Check the prefix, bucket, endpoint, region and credentials.")?;
            Ok((true, prefix.into()))
        }
        _ => Err("BACKUP_STORAGE must be LOCAL or S3"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::PoolConfig;

    fn config(entries: &[(&str, &str)]) -> Result<PoolConfig, &'static str> {
        PoolConfig::from_lookup(|name| {
            entries
                .iter()
                .find(|&&(key, _)| key == name)
                .map(|&(_, value)| value.to_owned())
        })
    }

    #[test]
    fn standalone_pool_uses_default_limits() {
        let pool = config(&[]).expect("standalone defaults");
        assert_eq!(pool.max_connections, 10);
        assert_eq!(pool.acquire_timeout, Duration::from_secs(5));
        assert_eq!(pool.idle_timeout, None);
    }

    #[test]
    fn shared_mysql_pool_bounds_connections_and_idle_timeout() {
        let minimal = config(&[("MYSQL_SHARED_CLUSTER", "true")]).expect("shared defaults");
        assert_eq!(minimal.max_connections, 2);
        assert_eq!(minimal.acquire_timeout, Duration::from_secs(10));
        assert_eq!(minimal.idle_timeout, Some(Duration::from_secs(30)));

        let sized = config(&[
            ("MYSQL_SHARED_CLUSTER", "true"),
            ("GUNICORN_WORKERS", "2"),
            ("GUNICORN_CONNECTIONS", "3"),
        ])
        .expect("deployer shared sizing");
        assert_eq!(sized.max_connections, 6);
        assert_eq!(sized.idle_timeout, Some(Duration::from_secs(30)));
    }

    #[test]
    fn explicit_pool_overrides_take_precedence_and_reject_invalid_values() {
        let custom = config(&[
            ("MYSQL_SHARED_CLUSTER", "true"),
            ("GUNICORN_WORKERS", "2"),
            ("GUNICORN_CONNECTIONS", "3"),
            ("MITTAB_DATABASE_POOL_SIZE", "4"),
            ("MITTAB_DATABASE_ACQUIRE_TIMEOUT_SECONDS", "15"),
            ("MITTAB_DATABASE_IDLE_TIMEOUT_SECONDS", "45"),
        ])
        .expect("explicit overrides");
        assert_eq!(custom.max_connections, 4);
        assert_eq!(custom.acquire_timeout, Duration::from_secs(15));
        assert_eq!(custom.idle_timeout, Some(Duration::from_secs(45)));

        assert!(config(&[("MITTAB_DATABASE_POOL_SIZE", "0")]).is_err());
        assert!(config(&[("MITTAB_DATABASE_POOL_SIZE", "abc")]).is_err());
        assert!(config(&[("MITTAB_DATABASE_ACQUIRE_TIMEOUT_SECONDS", "0")]).is_err());
        assert!(config(&[("MITTAB_DATABASE_IDLE_TIMEOUT_SECONDS", "0")]).is_err());
    }
}
