//! An operator-selected local Docker Engine runs one approved test command.
//! The daemon and the cached image are trusted inputs. Never pull an image.
use crate::{
    process::{ProjectResult, run_project_process},
    providers::support::random,
};
use serde::Serialize;
use std::{
    env, fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(8);
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

fn unavailable() -> io::Error {
    io::Error::other(
        "isolated test requires an explicit local Docker executable, socket and cached image ID",
    )
}

fn container_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Docker {
    cli: PathBuf,
    cli_identity: (u64, u64),
    socket: PathBuf,
    socket_identity: (u64, u64),
    image: String,
}

impl Docker {
    pub(crate) fn configured() -> io::Result<Self> {
        let path = |name| -> io::Result<PathBuf> {
            let path = env::var_os(name)
                .map(PathBuf::from)
                .ok_or_else(unavailable)?;
            if !path.is_absolute() {
                return Err(unavailable());
            }
            path.canonicalize()
        };
        let cli = path("OVVU_TEST_DOCKER")?;
        let socket = path("OVVU_TEST_SOCKET")?;
        let image = env::var("OVVU_TEST_IMAGE").map_err(|_| unavailable())?;
        let meta = fs::metadata(&socket)?;
        let executable = fs::metadata(&cli)?;
        if !executable.is_file()
            || !meta.file_type().is_socket()
            // SAFETY: Effective UID is independent of Rust memory.
            || meta.uid() != unsafe { libc::geteuid() }
            || socket.to_str().is_none_or(|value| value.chars().any(char::is_control))
            || !image.strip_prefix("sha256:").is_some_and(container_id)
        {
            return Err(unavailable());
        }
        Ok(Self {
            cli,
            cli_identity: (executable.dev(), executable.ino()),
            socket,
            socket_identity: (meta.dev(), meta.ino()),
            image,
        })
    }

    pub(crate) fn scope(&self, source: &Path) -> String {
        format!(
            "Docker {} at {}; image {}; host path {} mounted read-only at /workspace; writes in guest /tmp; network none; 30 s; output sent to selected provider",
            self.cli.display(),
            self.socket.display(),
            self.image,
            source.display()
        )
    }

    fn docker(&self) -> Command {
        let mut command = Command::new(&self.cli);
        command
            .env_clear()
            .args(["--config", "/var/empty", "--host"])
            .arg(format!("unix://{}", self.socket.display()));
        command
    }

    fn command(&self, operation: &str) -> Command {
        let mut command = self.docker();
        command.args(["container", operation]);
        command
    }

    pub(crate) fn run(
        &self,
        source: &Path,
        script: &str,
        mut cancelled: impl FnMut() -> io::Result<bool>,
    ) -> io::Result<impl Serialize> {
        #[derive(Serialize)]
        struct Receipt {
            exit_code: Option<i32>,
            stopped: Option<&'static str>,
            output: String,
        }

        if cancelled()? {
            return Ok(Receipt {
                exit_code: None,
                stopped: Some("cancelled before create"),
                output: String::new(),
            });
        }
        // Never allow the path to be interpreted as a second mount option.
        let source = source
            .to_str()
            .filter(|value| !value.contains([',', '"']) && !value.chars().any(char::is_control))
            .ok_or_else(unavailable)?;
        let name = format!("ovvu-test-{:032x}", u128::from_ne_bytes(random()?));
        let user = format!("{}:{}", unsafe { libc::geteuid() }, unsafe {
            libc::getegid()
        });
        if user.starts_with("0:") {
            return Err(unavailable());
        }
        let mount =
            format!("type=bind,src={source},dst=/workspace,readonly,bind-recursive=disabled");
        let mut inspect_image = self.docker();
        inspect_image.args([
            "image",
            "inspect",
            "--format",
            "{{json .Config.Volumes}}",
            &self.image,
        ]);
        let verified_image =
            run_project_process(&mut inspect_image, CONTROL_TIMEOUT, 256, false, || {
                Ok(false)
            })
            .is_ok_and(|image| confirmed(&image) && matches!(image.output.trim(), "null" | "{}"));
        if !verified_image {
            return Ok(Receipt {
                exit_code: None,
                stopped: Some("cached image unavailable or declares implicit volumes"),
                output: String::new(),
            });
        }
        if cancelled()? {
            return Ok(Receipt {
                exit_code: None,
                stopped: Some("cancelled before create"),
                output: String::new(),
            });
        }
        let mut create = self.command("create");
        create
            .args([
                "--name",
                &name,
                "--pull=never",
                "--network=none",
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--ipc=none",
                "--pids-limit=64",
                "--memory=512m",
                "--cpus=1",
                "--log-driver=none",
                "--user",
                &user,
                "--mount",
                &mount,
                "--tmpfs",
                "/tmp:rw,nosuid,nodev,size=128m,mode=1777",
                "--env",
                "HOME=/tmp",
                "--env",
                "CARGO_TARGET_DIR=/tmp/target",
                "--workdir=/workspace",
                "--entrypoint=/bin/sh",
                &self.image,
                "-c",
            ])
            .arg(format!("exec 2>&1\n{script}"));
        // Creation has a separate bound. Until the daemon returns an ID the
        // delivery state is uncertain and no command can be started by OVVU.
        let created = run_project_process(&mut create, CONTROL_TIMEOUT, 256, false, || Ok(false))?;
        let id = created.output.trim();
        if !confirmed(&created) || !container_id(id) {
            return Err(io::Error::other(
                "isolated create unconfirmed; test was not started",
            ));
        }

        let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancelled()? {
                return Ok(Receipt {
                    exit_code: None,
                    stopped: Some("cancelled before start"),
                    output: String::new(),
                });
            }
            let mut start = self.command("start");
            start.args(["--attach", id]);
            let result = run_project_process(&mut start, TEST_TIMEOUT, 8 * 1024, false, cancelled)?;
            if let Some(stopped) = result.stopped {
                return Ok(Receipt {
                    exit_code: None,
                    stopped: Some(stopped),
                    output: result.output,
                });
            }
            let mut inspect = self.command("inspect");
            inspect.args(["--format", "{{.State.Status}} {{.State.ExitCode}}", id]);
            let inspected =
                run_project_process(&mut inspect, CONTROL_TIMEOUT, 256, false, || Ok(false))?;
            let exit_code = inspected
                .output
                .trim()
                .strip_prefix("exited ")
                .and_then(|code| code.parse().ok());
            if !confirmed(&inspected) || exit_code.is_none() {
                return Err(io::Error::other("isolated command outcome unconfirmed"));
            }
            Ok(Receipt {
                exit_code,
                stopped: None,
                output: result.output,
            })
        }));

        let mut remove = self.command("rm");
        remove.args(["--force", "--volumes", id]);
        let removed = run_project_process(&mut remove, CONTROL_TIMEOUT, 256, false, || Ok(false))?;
        if !confirmed(&removed) || removed.output.trim() != id {
            return Err(io::Error::other("isolated container cleanup unconfirmed"));
        }
        match execution {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

fn confirmed(result: &ProjectResult) -> bool {
    result.exit_code == Some(0) && result.stopped.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn exact_docker_identifier() {
        assert!(container_id(&"1234abcdef".repeat(7)[..64]));
        for invalid in [
            "sha256:123",
            "local/image:tag",
            "--privileged",
            "",
            &"A".repeat(64),
        ] {
            assert!(!container_id(invalid));
        }
    }

    #[test]
    #[ignore = "requires an explicitly configured disposable Docker VM and synthetic source directory"]
    fn native_isolated_project_test() {
        let docker = Docker::configured().unwrap();
        let root = PathBuf::from(env::var_os("OVVU_TEST_FIXTURE_ROOT").unwrap());
        assert_eq!(
            fs::read_to_string(root.join("source.txt")).unwrap(),
            "fixture\n"
        );
        let outside = root.parent().unwrap().join("private-fixture.txt");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "private witness\n");
        let probe = format!(
            r#"
set -eu
[ "$(cat /workspace/source.txt)" = fixture ]
[ "$(id -u)" -ne 0 ]
[ "$HOME" = /tmp ]
[ ! -e /run/docker.sock ] && [ ! -e /var/run/docker.sock ]
[ "$(ls /sys/class/net)" = lo ]
if echo bad > /workspace/blocked; then exit 31; fi
if echo bad > /outside; then exit 32; fi
if cat "{}"; then exit 33; fi
if wget -T 1 -O /dev/null http://192.0.2.1; then exit 34; fi
echo ok > /tmp/allowed
[ "$(cat /tmp/allowed)" = ok ]
echo scope-verified
"#,
            outside.display()
        );
        let result =
            serde_json::to_value(docker.run(&root, &probe, || Ok(false)).unwrap()).unwrap();
        assert_eq!(result["exit_code"], 0, "{result}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("scope-verified")
        );
        assert!(!root.join("blocked").exists());
        assert!(!root.join("allowed").exists());

        let started = Instant::now();
        let cancelled = docker
            .run(&root, "sleep 20 & echo descendant-started; wait", || {
                Ok(started.elapsed() >= Duration::from_secs(2))
            })
            .unwrap();
        let cancelled = serde_json::to_value(cancelled).unwrap();
        assert_eq!(cancelled["stopped"], "cancelled", "{cancelled}");
        assert!(
            cancelled["output"]
                .as_str()
                .unwrap()
                .contains("descendant-started")
        );

        let bounded = docker
            .run(
                &root,
                "sleep 40 & echo deadline-descendant-started; wait",
                || Ok(false),
            )
            .unwrap();
        let bounded = serde_json::to_value(bounded).unwrap();
        assert_eq!(bounded["stopped"], "deadline", "{bounded}");
        assert!(
            bounded["output"]
                .as_str()
                .unwrap()
                .contains("deadline-descendant-started")
        );

        let mut list = docker.command("ls");
        list.args(["-aq", "--filter", "name=ovvu-test-"]);
        let listed =
            run_project_process(&mut list, CONTROL_TIMEOUT, 256, false, || Ok(false)).unwrap();
        assert!(confirmed(&listed));
        assert!(listed.output.is_empty());
    }
}
