use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::Path;

pub fn repository(root: &Path, remote: &str) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git/config"),
        format!(
            "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@example.test:other/app.git\n[remote \"origin\"]\n\turl = {remote}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    )
    .unwrap();
}

pub fn refused_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

pub fn fixture(name: &str, stop_hook_active: Option<bool>) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}-input.jsonl"));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|input| {
            stop_hook_active.is_none_or(|wanted| input["stop_hook_active"] == json!(wanted))
        })
        .unwrap()
}
