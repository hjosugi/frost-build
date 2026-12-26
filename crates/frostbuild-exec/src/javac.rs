//! One serial compiler per build. Each request points at its own hermetic
//! tree and receives a fresh compiler context. No compiled objects live here.
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use frostbuild_core::graph::{ActionKind, ActionNode};

use crate::{was_cancelled, CommandBatch, Engine};

pub(crate) struct Worker {
    java: PathBuf,
    process: Child,
    requests: Sender<Vec<String>>,
    replies: Receiver<(u32, Vec<u8>)>,
    _source: tempfile::TempDir,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Worker {
    fn start(java: PathBuf, engine: &Engine<'_>) -> Result<Self> {
        let source = tempfile::tempdir()?;
        let path = source.path().join("FrostJavac.java");
        std::fs::write(&path, include_bytes!("FrostJavac.java"))?;
        let mut process = Command::new(&java)
            .arg(&path)
            .current_dir(source.path())
            .env_clear()
            .envs(engine.command_env.iter().map(|(k, v)| (k, v)))
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = process.stdin.take().context("javac input")?;
        let mut output = process.stdout.take().context("javac output")?;
        let (requests, queue) = mpsc::channel::<Vec<String>>();
        let (answers, replies) = mpsc::channel();
        let worker = Self {
            java,
            process,
            requests,
            replies,
            _source: source,
        };
        // Pipe I/O must never keep a scheduler thread from cancelling.
        std::thread::Builder::new()
            .name("frost-javac".into())
            .spawn(move || -> std::io::Result<()> {
                for arguments in queue {
                    input.write_all(&(arguments.len() as u32).to_be_bytes())?;
                    for arg in arguments {
                        input.write_all(&(arg.len() as u32).to_be_bytes())?;
                        input.write_all(arg.as_bytes())?;
                    }
                    input.flush()?;
                    let mut field = [0; 4];
                    output.read_exact(&mut field)?;
                    let status = u32::from_be_bytes(field);
                    output.read_exact(&mut field)?;
                    let len = u32::from_be_bytes(field) as usize;
                    if len > 4 * 1024 * 1024 {
                        break;
                    }
                    let mut bytes = vec![0; len];
                    output.read_exact(&mut bytes)?;
                    if answers.send((status, bytes)).is_err() {
                        break;
                    }
                }
                Ok(())
            })?;
        Ok(worker)
    }

    fn compile(&self, args: Vec<String>) -> Result<String> {
        let start = Instant::now();
        self.requests
            .send(args)
            .map_err(|_| anyhow::anyhow!("javac stopped"))?;
        loop {
            ensure!(!was_cancelled(), "javac cancelled");
            ensure!(
                start.elapsed() < Duration::from_secs(60),
                "worker timed out"
            );
            match self.replies.recv_timeout(Duration::from_millis(100)) {
                Ok((0, bytes)) => return Ok(String::from_utf8_lossy(&bytes).into_owned()),
                Ok(_) => bail!("javac returned diagnostics"),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("worker exited"),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

fn inside(root: &Path, arg: &str) -> Option<String> {
    let path = Path::new(arg);
    if arg.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    root.join(path).to_str().map(str::to_owned)
}

// Never give a reused process arbitrary JVM flags, plugins, response files,
// processors or classpaths. The ordinary command path handles those unchanged.
fn arguments(root: &Path, argv: &[String]) -> Option<Vec<String>> {
    let mut options = argv.iter();
    let mut result = Vec::new();
    let mut destination = false;
    let mut no_processors = false;
    let mut sources = 0;
    let mut classpath = false;
    while let Some(arg) = options.next() {
        result.push(arg.clone());
        match arg.as_str() {
            "-g" | "-g:none" | "-parameters" | "-Werror" => (),
            "-proc:none" => no_processors = true,
            "-encoding" => {
                let value = options.next()?;
                if !value.eq_ignore_ascii_case("UTF-8") {
                    return None;
                }
                result.push(value.clone());
            }
            "--release" => {
                let version = options.next()?;
                version.parse::<u16>().ok()?;
                result.push(version.clone());
            }
            "-d" if !destination => {
                destination = true;
                result.push(inside(root, options.next()?)?);
            }
            "-cp" | "-classpath" | "--class-path" if !classpath => {
                classpath = true;
                let path = options.next()?;
                if path.contains([':', ';']) || !path.ends_with(".jar") {
                    return None;
                }
                let file = inside(root, path)?;
                if !Path::new(&file).is_file() {
                    return None;
                }
                result.push(file);
            }
            _ if !arg.starts_with(['-', '@']) && arg.ends_with(".java") => {
                result.pop();
                result.push(inside(root, arg)?);
                sources += 1;
            }
            _ => return None,
        }
    }
    if !classpath {
        result.extend(["-classpath".into(), root.to_str()?.to_owned()]);
    }
    (no_processors && destination && sources > 0).then_some(result)
}

impl Engine<'_> {
    pub(crate) fn try_javac(
        &self,
        action: &ActionNode,
        tree: &Path,
    ) -> Result<Option<CommandBatch>> {
        if !self.opts.javac_worker
            || self.opts.check_determinism
            || action.kind != ActionKind::Command
            || !action.pass_env.is_empty()
            || !action.env.is_empty()
            || !action.followup_argv.is_empty()
            || self.timeout_for(action).is_some()
            || self.action_reads_a_stamp(action)
            || action.preserve_outputs
            || action.depfile.is_some()
            || !action.clean_dirs.is_empty()
            || !action.output_dirs.is_empty()
            || self.command_env.iter().any(|(name, _)| {
                matches!(
                    name.to_str(),
                    Some(
                        "CLASSPATH"
                            | "JAVA_TOOL_OPTIONS"
                            | "_JAVA_OPTIONS"
                            | "JDK_JAVA_OPTIONS"
                            | "JDK_JAVAC_OPTIONS"
                    )
                )
            })
        {
            return Ok(None);
        }
        let tool = Path::new(&action.argv[0]);
        if tool.file_stem() != Some(std::ffi::OsStr::new("javac")) {
            return Ok(None);
        }
        let Some(args) = arguments(tree, &action.argv[1..]) else {
            return Ok(None);
        };
        let javac = if tool.is_absolute() {
            tool.to_path_buf()
        } else if tool.components().count() == 1 {
            frostbuild_core::paths::find_on_path(&action.argv[0], |p| p.is_file())
                .context("javac path")?
        } else {
            return Ok(None);
        };
        let javac = javac.canonicalize()?;
        let java = javac.with_file_name(format!("java{}", std::env::consts::EXE_SUFFIX));
        if !java.is_file()
            || !javac
                .parent()
                .is_some_and(|bin| bin.join("../lib/modules").is_file())
        {
            return Ok(None);
        }
        let mut slot = self.javac.lock().unwrap();
        ensure!(!was_cancelled(), "cancelled");
        if slot.as_ref().is_none_or(|worker| worker.java != java) {
            *slot = Some(Worker::start(java, self)?);
        }
        let worker = slot.as_ref().unwrap();
        if self.opts.verbose {
            eprintln!("{}: javac worker pid {}", action.id, worker.process.id());
        }
        match worker.compile(args) {
            Ok(captured) => Ok(Some(CommandBatch {
                captured,
                failure: None,
            })),
            Err(error) => {
                *slot = None;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workers_only_see_private_files_and_cannot_load_processors() {
        let allowed = ["-proc:none", "-d", "classes", "Foo.java"].map(String::from);
        assert!(arguments(Path::new("private"), &allowed).is_some());
        assert!(arguments(Path::new("private"), &allowed[1..]).is_none());
        for arg in [
            "../Foo.java",
            "/src/Foo.java",
            "@opts",
            "-Xplugin:Bad",
            "-processor",
            "-J-Xmx4g",
        ] {
            let mut bad = allowed.to_vec();
            bad.push(arg.into());
            assert!(arguments(Path::new("private"), &bad).is_none());
        }
    }
}
