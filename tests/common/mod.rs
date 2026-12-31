//! Runs the real `rubigo` in a home directory of its own. Nothing outside of it can be touched:
//! PATH holds only the fake tools of the test, and every https request goes to a local proxy that
//! notes it and refuses it.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

pub const ID: &str = "org.example.App";

pub struct Home {
    dir: tempfile::TempDir,
    proxy: String,
    asked: Arc<Mutex<Vec<String>>>,
}

pub struct Out {
    pub ok: bool,
    /// What it printed, errors included.
    pub text: String,
}

/// Answers each request on a thread with what `answer` makes of its first line.
pub fn serve(answer: impl Fn(&str) -> Vec<u8> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            let mut req = [0u8; 4096];
            let n = s.read(&mut req).unwrap_or(0);
            let text = String::from_utf8_lossy(&req[..n]);
            let _ = s.write_all(&answer(text.lines().next().unwrap_or("")));
        }
    });
    format!("http://{addr}")
}

pub fn response(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

impl Home {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let proxy = serve(move |line| {
            let host = line.split_whitespace().nth(1).unwrap_or("").to_string();
            seen.lock().unwrap().push(host);
            response("403 Forbidden", b"")
        });
        Self { dir, proxy, asked }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Where Rubigo keeps its apps and their list.
    pub fn data(&self) -> PathBuf {
        self.path("data/rubigo")
    }

    /// The https addresses that Rubigo tried to reach.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// A fake tool on PATH. It notes how it was called, then runs `body`.
    pub fn tool(&self, name: &str, body: &str) -> PathBuf {
        let file = self.path("bin").join(name);
        let calls = self.path("calls");
        let text = format!(
            "#!/bin/sh\necho \"{name} $*\" >> '{}'\n{body}\n",
            calls.display()
        );
        // Written by another process: a file still open for writing here cannot be started.
        let done = Command::new("/bin/sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
            .arg(text)
            .arg(&file)
            .status()
            .unwrap();
        assert!(done.success());
        file
    }

    /// How the fake tools were called, in order.
    pub fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// A catalog on disk with one app and these installers.
    pub fn catalog(&self, installers: Value) -> String {
        let index = json!({"schema_version": 1, "topics": [], "apps": [{
            "id": ID, "name": "App", "summary": "", "license": "MIT", "homepage": "",
            "source_code": "", "topics": [], "installers": installers,
        }]});
        let file = self.path("index.json");
        std::fs::write(&file, index.to_string()).unwrap();
        file.display().to_string()
    }

    pub fn run(&self, catalog: &str, args: &[&str], env: &[(&str, &str)]) -> Out {
        let out = Command::new(env!("CARGO_BIN_EXE_rubigo"))
            .args(["--catalog", catalog])
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path())
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("PATH", self.path("bin"))
            .env("HTTPS_PROXY", &self.proxy)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        Out {
            ok: out.status.success(),
            text: String::from_utf8_lossy(&text).into_owned(),
        }
    }

    /// The ids in the list of installed apps, as it is on disk.
    pub fn installed(&self) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(self.data().join("installed.json")) else {
            return Vec::new();
        };
        let list: Value = serde_json::from_str(&text).unwrap();
        list["apps"].as_object().unwrap().keys().cloned().collect()
    }

    /// Write the list of installed apps with one app in it.
    pub fn record(&self, installer: Value, run: &[&str], dir: Option<PathBuf>) {
        std::fs::create_dir_all(self.data()).unwrap();
        let list = json!({"apps": {ID: {
            "method": "test", "installer": installer, "run": run, "dir": dir,
        }}});
        std::fs::write(self.data().join("installed.json"), list.to_string()).unwrap();
    }
}
