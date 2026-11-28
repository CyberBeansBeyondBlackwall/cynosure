use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{DockerWorkerOptions, Launcher, Poll};
use crate::Result;

pub(super) struct Docker {
    seccomp: PathBuf,
    options: DockerWorkerOptions,
}

impl Docker {
    pub(super) fn new(seccomp: &Path, options: DockerWorkerOptions) -> Result<Self> {
        let seccomp = seccomp.canonicalize()?;
        if !seccomp.is_file() {
            return Err("meeting worker needs the Chrome seccomp profile".into());
        }
        if options.openrouter_transcription
            && !std::env::var("OPENROUTER_API_KEY").is_ok_and(|key| !key.trim().is_empty())
        {
            return Err("OPENROUTER_API_KEY is required for OpenRouter transcription".into());
        }
        Ok(Self { seccomp, options })
    }

    fn name(id: &str) -> String {
        format!("cynosure-{id}")
    }

    fn state(&self, id: &str) -> Result<Option<String>> {
        let output = Command::new("docker")
            .args([
                "container",
                "ls",
                "--all",
                "--filter",
                &format!("name=^/{}$", Self::name(id)),
                "--format",
                "{{.State}}",
            ])
            .output()
            .map_err(|_| "could not run Docker for the meeting worker")?;
        if !output.status.success() {
            return Err("could not inspect meeting worker in Docker".into());
        }
        let state = String::from_utf8(output.stdout)?;
        Ok((!state.trim().is_empty()).then(|| state.trim().to_owned()))
    }

    fn start_created(&self, id: &str) -> Result<()> {
        let output = Command::new("docker")
            .args(["container", "start", &Self::name(id)])
            .output()
            .map_err(|_| "could not run Docker for the meeting worker")?;
        if output.status.success() {
            Ok(())
        } else {
            Err("could not start meeting worker; check the local Docker image and mounts".into())
        }
    }
}

impl Launcher for Docker {
    fn launch(&self, id: &str, job: &Path, results: &Path) -> Result<()> {
        match self.state(id)?.as_deref() {
            Some("created") => return self.start_created(id),
            Some(_) => return Ok(()),
            None => (),
        }
        let bind = |path: &Path, target, suffix| -> Result<String> {
            let source = path
                .to_str()
                .filter(|s| !s.contains([',', '"', '\n', '\r']))
                .ok_or("meeting worker paths must be UTF-8 without commas, quotes or newlines")?;
            Ok(format!("type=bind,source={source},target={target}{suffix}"))
        };
        let mut command = Command::new("docker");
        command
            .args([
                "run",
                "--detach",
                "--pull=never",
                "--name",
                &Self::name(id),
                "--shm-size=512m",
                "--tmpfs",
                "/tmp:rw,exec,nosuid,mode=1777",
                "--tmpfs",
                "/home/node:rw,exec,nosuid,uid=1000,gid=1000,mode=0700",
                "--log-driver=none",
                "--security-opt",
            ])
            .arg(format!("seccomp={}", self.seccomp.display()))
            .args([
                "--mount",
                &bind(job, "/job.json", ",readonly")?,
                "--mount",
                &bind(results, "/results", "")?,
            ]);
        if self.options.openrouter_transcription {
            command.args([
                "--env",
                "MEETING_TRANSCRIBER=openrouter",
                "--env",
                "OPENROUTER_API_KEY",
            ]);
        } else {
            command.args([
                "--mount",
                "type=volume,source=cynosure-whisper-models,target=/models",
                "-e",
                "HF_HUB_OFFLINE=1",
            ]);
        }
        command.args([
            "cynosure-meeting-worker:prototype",
            "run",
            "/job.json",
            "--out",
            "/results",
        ]);
        if self.options.keep_audio {
            command.arg("--keep-audio");
        }
        let output = command
            .output()
            .map_err(|_| "could not run Docker for the meeting worker")?;
        // A replay after launch, or another dispatcher racing it, sees the same name.
        if output.status.success() {
            return Ok(());
        }
        match self.state(id)?.as_deref() {
            Some("created") => self.start_created(id),
            Some(_) => Ok(()),
            None => Err(
                "could not start meeting worker; check the local Docker image and mounts".into(),
            ),
        }
    }

    fn poll(&self, id: &str, _job: &Path, _result: &Path) -> Result<Poll> {
        Ok(match self.state(id)?.as_deref() {
            Some("exited" | "dead") | None => Poll::Ready,
            _ => Poll::Pending,
        })
    }

    fn cleanup(&self, id: &str) -> Result<()> {
        if self.state(id)?.is_none() {
            return Ok(());
        }
        let output = Command::new("docker")
            .args(["container", "rm", &Self::name(id)])
            .output()?;
        if !output.status.success() {
            return Err("could not remove stopped meeting worker container".into());
        }
        Ok(())
    }
}
