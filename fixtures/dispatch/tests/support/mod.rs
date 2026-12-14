//! Each test owns its server until its isolated Cadre runtimes have dropped.
use std::{
    fs::File,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use cadre::{Error, Result};

const BIN: &str = "/usr/lib/postgresql/18/bin";

pub struct Postgres {
    pub url: String,
    _local: Option<Arc<Cluster>>,
}

struct Cluster {
    root: tempfile::TempDir,
    child: Child,
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let stopped = Command::new(Path::new(BIN).join("pg_ctl"))
            .current_dir(self.root.path())
            .args(["-D", "data", "-m", "immediate", "-t", "5", "stop"])
            .output()
            .is_ok_and(|output| output.status.success());
        if !stopped {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl Postgres {
    pub fn start() -> Result<Option<Self>> {
        if let Ok(url) = std::env::var("CADRE_TEST_POSTGRES_URL") {
            return Ok(Some(Self { url, _local: None }));
        }
        let bin = Path::new(BIN);
        let required = std::env::var("CADRE_REQUIRE_POSTGRES").as_deref() == Ok("1");
        if !bin.join("pg_ctl").is_file() && !required {
            eprintln!("Skipping PostgreSQL test because pg_ctl is unavailable");
            return Ok(None);
        }

        // Tests in one binary can share the server. TestLoader isolates their schemas.
        // The last test owns shutdown, even when it exits early.
        static LOCAL: Mutex<Weak<Cluster>> = Mutex::new(Weak::new());
        let mut local = LOCAL.lock().unwrap();
        let cluster = match local.upgrade() {
            Some(cluster) => cluster,
            None => {
                let cluster = match Cluster::start() {
                    Ok(cluster) => Arc::new(cluster),
                    Err(error) => {
                        let message = error.to_string();
                        if !required
                            && [
                                "Permission denied",
                                "Operation not permitted",
                                "could not create Unix-domain socket",
                            ]
                            .iter()
                            .any(|reason| message.contains(reason))
                        {
                            eprintln!(
                                "Skipping PostgreSQL test because socket setup failed: {message}"
                            );
                            return Ok(None);
                        }
                        return Err(error);
                    }
                };
                *local = Arc::downgrade(&cluster);
                cluster
            }
        };
        let url = format!(
            "postgresql:///postgres?host={}&user=postgres",
            cluster.root.path().display()
        );
        Ok(Some(Self {
            url,
            _local: Some(cluster),
        }))
    }
}

impl Cluster {
    fn start() -> Result<Self> {
        let bin = Path::new(BIN);
        let mut temp = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let root = temp.tempdir_in("/tmp")?;
        let socket = root.path();
        let init = Command::new(bin.join("initdb"))
            .current_dir(socket)
            .args(["-D", "data", "-U", "postgres", "--auth=trust", "--no-sync"])
            .output()?;
        if !init.status.success() {
            return Err(Error::msg(
                String::from_utf8_lossy(&init.stderr).into_owned(),
            ));
        }
        let log = File::create(socket.join("pg.log"))?;
        let child = Command::new(bin.join("postgres"))
            .current_dir(socket)
            .args(["-D", "data", "-h", "", "-F", "-k"])
            .arg(socket)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        let mut cluster = Cluster { root, child };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if cluster.child.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(Error::msg(format!(
                    "PostgreSQL startup failed: {}",
                    std::fs::read_to_string(cluster.root.path().join("pg.log"))?
                )));
            }
            if Command::new(bin.join("pg_isready"))
                .arg("-h")
                .arg(cluster.root.path())
                .args(["-U", "postgres"])
                .output()?
                .status
                .success()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(cluster)
    }
}
