use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::Launcher;
use crate::Result;

pub(super) struct Docker {
    seccomp: PathBuf,
}

impl Docker {
    pub(super) fn new(seccomp: &Path) -> Result<Self> {
        let seccomp = seccomp.canonicalize()?;
        if !seccomp.is_file() {
            return Err("meeting worker needs the Chrome seccomp profile".into());
        }
        Ok(Self { seccomp })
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
        let output = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--pull=never",
                "--name",
                &Self::name(id),
                "--shm-size=512m",
                "--log-driver=none",
                "--security-opt",
            ])
            .arg(format!("seccomp={}", self.seccomp.display()))
            .args([
                "--mount",
                &bind(job, "/job.json", ",readonly")?,
                "--mount",
                &bind(results, "/results", "")?,
                "--mount",
                "type=volume,source=cynosure-whisper-models,target=/models",
                "-e",
                "HF_HUB_OFFLINE=1",
                "cynosure-meeting-worker:prototype",
                "run",
                "/job.json",
                "--out",
                "/results",
            ])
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

    fn finished(&self, id: &str) -> Result<bool> {
        Ok(matches!(
            self.state(id)?.as_deref(),
            Some("exited" | "dead") | None
        ))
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
