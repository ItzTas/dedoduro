use sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};
use std::env;
use std::sync::Once;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::{Uuid, Version};

const TEMPLATE: &str = "dedoduro_template";
const PREFIX: &str = "dedoduro_test_";
const STALE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

static SWEPT: Once = Once::new();

pub struct TestDb {
    connection: DatabaseConnection,
    url: String,
    admin: String,
    name: String,
}

impl TestDb {
    pub fn connection(&self) -> &DatabaseConnection {
        &self.connection
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

pub async fn database() -> Option<TestDb> {
    let admin = admin_url()?;
    sweep_once(&admin);
    match create(&admin).await {
        Ok(database) => Some(database),
        Err(reason) => unavailable(&reason),
    }
}

pub async fn scratch_database() -> Option<Scratch> {
    let admin = admin_url()?;
    sweep_once(&admin);
    match create_scratch(&admin).await {
        Ok(scratch) => Some(scratch),
        Err(reason) => unavailable(&reason),
    }
}

async fn create_scratch(admin: &str) -> Result<Scratch, String> {
    let name = unique_name();
    execute(admin, &format!("CREATE DATABASE {name} TEMPLATE template0")).await?;
    Ok(Scratch {
        url: with_database(admin, &name)?,
        admin: admin.to_owned(),
        name,
    })
}

pub struct Scratch {
    url: String,
    admin: String,
    name: String,
}

impl Scratch {
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop_database(&self.admin, &self.name);
    }
}

fn admin_url() -> Option<String> {
    match env::var("TEST_DATABASE_URL") {
        Ok(url) if !url.is_empty() => Some(url),
        _ => unavailable("TEST_DATABASE_URL is not set"),
    }
}

fn unavailable<T>(reason: &str) -> Option<T> {
    if env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!("Postgres is required when CI is set: {reason}");
    }
    eprintln!("skipping: {reason}");
    None
}

async fn create(admin: &str) -> Result<TestDb, String> {
    let name = unique_name();
    execute(
        admin,
        &format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"),
    )
    .await?;
    let url = with_database(admin, &name)?;
    let connection = Database::connect(url.as_str())
        .await
        .map_err(|error| format!("connect to the test database {name}: {error}"))?;
    Ok(TestDb {
        connection,
        url,
        admin: admin.to_owned(),
        name,
    })
}

fn unique_name() -> String {
    format!("{PREFIX}{}", Uuid::now_v7().simple())
}

fn stale(name: &str, now: SystemTime) -> bool {
    let Some(hex) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let Ok(id) = Uuid::try_parse(hex) else {
        return false;
    };
    if id.simple().to_string() != hex || id.get_version() != Some(Version::SortRand) {
        return false;
    }
    let Some(timestamp) = id.get_timestamp() else {
        return false;
    };
    let (seconds, nanos) = timestamp.to_unix();
    let created = UNIX_EPOCH + Duration::new(seconds, nanos);
    now.duration_since(created)
        .is_ok_and(|age| age > STALE_AFTER)
}

fn sweep_once(admin: &str) {
    SWEPT.call_once(|| {
        let admin = admin.to_owned();
        let swept = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?;
            runtime.block_on(sweep(&admin, SystemTime::now()))
        })
        .join();
        match swept {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("sweep stale test databases: {error}"),
            Err(_) => eprintln!("sweep stale test databases: the thread panicked"),
        }
    });
}

async fn sweep(admin: &str, now: SystemTime) -> Result<(), String> {
    let connection = Database::connect(admin)
        .await
        .map_err(|error| format!("connect to the test server: {error}"))?;
    let listed = connection
        .query_all_raw(Statement::from_string(
            connection.get_database_backend(),
            format!("SELECT datname FROM pg_database WHERE starts_with(datname, '{PREFIX}')"),
        ))
        .await;
    let closed = connection.close().await;
    let rows = listed.map_err(|error| format!("list the test databases: {error}"))?;
    closed.map_err(|error| format!("close the admin connection: {error}"))?;
    for row in rows {
        let name: String = row
            .try_get_by_index(0)
            .map_err(|error| format!("read a database name: {error}"))?;
        if !stale(&name, now) {
            continue;
        }
        execute(
            admin,
            &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
        )
        .await?;
    }
    Ok(())
}

fn with_database(admin: &str, name: &str) -> Result<String, String> {
    let mut url = Url::parse(admin).map_err(|_| "TEST_DATABASE_URL is not a URL".to_owned())?;
    url.set_path(name);
    Ok(url.into())
}

async fn execute(admin: &str, statement: &str) -> Result<(), String> {
    let connection = Database::connect(admin)
        .await
        .map_err(|error| format!("connect to the test server: {error}"))?;
    let result = connection.execute_unprepared(statement).await;
    let closed = connection.close().await;
    result.map_err(|error| format!("{statement}: {error}"))?;
    closed.map_err(|error| format!("close the admin connection: {error}"))
}

impl Drop for TestDb {
    fn drop(&mut self) {
        drop_database(&self.admin, &self.name);
    }
}

fn drop_database(admin: &str, name: &str) {
    let admin = admin.to_owned();
    let statement = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
    let dropped = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(execute(&admin, &statement))
    })
    .join();
    match dropped {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("drop the test database {name}: {error}"),
        Err(_) => eprintln!("drop the test database {name}: the thread panicked"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::{NoContext, Timestamp};

    const CREATED: u64 = 1_797_328_800;
    const SIX_HOURS: u64 = 6 * 60 * 60;

    fn created_at(seconds: u64) -> Uuid {
        Uuid::new_v7(Timestamp::from_unix(NoContext, seconds, 0))
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn stale_after_six_hours() {
        let name = format!("dedoduro_test_{}", created_at(CREATED).simple());

        assert!(!stale(&name, at(CREATED - 60)));
        assert!(!stale(&name, at(CREATED + SIX_HOURS)));
        assert!(stale(&name, at(CREATED + SIX_HOURS + 1)));
    }

    #[test]
    fn stale_names_only_test_databases() {
        let id = created_at(CREATED);
        let version_four = Uuid::from_u128(0x0193_9a4e_7b2c_4000_8000_0000_0000_00aa);
        let names = [
            "dedoduro".to_owned(),
            "dedoduro_template".to_owned(),
            "postgres".to_owned(),
            "dedoduro_test_".to_owned(),
            "dedoduro_test_backup".to_owned(),
            format!("dedoduro_test_{}", id.hyphenated()),
            format!("dedoduro_test_{}", id.simple().to_string().to_uppercase()),
            format!("dedoduro_test_{}", version_four.simple()),
            format!("other_test_{}", id.simple()),
        ];

        for name in names {
            assert!(!stale(&name, at(CREATED + 2 * SIX_HOURS)), "{name}");
        }
    }
}
