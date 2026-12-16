use sea_orm::{ConnectionTrait, Database, DatabaseConnection};
use std::env;
use std::thread;
use url::Url;
use uuid::Uuid;

const TEMPLATE: &str = "dedoduro_template";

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
    match create(&admin).await {
        Ok(database) => Some(database),
        Err(reason) => unavailable(&reason),
    }
}

pub async fn scratch_database() -> Option<Scratch> {
    let admin = admin_url()?;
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
    format!("dedoduro_test_{}", Uuid::now_v7().simple())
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
