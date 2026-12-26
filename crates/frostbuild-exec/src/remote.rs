//! The remote cache, as seen from an action.
//!
//! Every path here is best-effort by construction. A remote that is slow,
//! unreachable or wrong must cost time and nothing else, so a miss, a timeout
//! and a malformed response all fall through to running the action.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

use frostbuild_core::journal::JournalEntry;

use crate::report::Outcome;
use crate::{journal_id, Engine};

/// One action's successful result, waiting for the uploader.
struct UploadJob {
    trace_key: String,
    discovered: BTreeMap<String, String>,
    outputs: BTreeMap<String, String>,
    duration_ms: u64,
}

/// A background publisher for the shared cache.
///
/// Upload work is off the critical path: hashing and reading outputs already
/// happened locally, but sending them is pure network time. One thread is
/// enough because a cache upload is bandwidth-bound and must not compete with
/// the build for cores; the ordinary result is that the build ends without
/// waiting for the connection.
pub(crate) struct Uploader {
    sender: Option<mpsc::Sender<UploadJob>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Uploader {
    pub(crate) fn start(remote: Arc<frostbuild_core::remote::RemoteCache>, root: PathBuf) -> Self {
        let (sender, receiver) = mpsc::channel::<UploadJob>();
        let handle = std::thread::Builder::new()
            .name("frost-remote-upload".into())
            .spawn(move || {
                for job in receiver {
                    let mut remote_digests = BTreeMap::new();
                    for (path, digest) in &job.outputs {
                        if let Some(remote_digest) = remote.put_blob(digest, &root.join(path)) {
                            remote_digests.insert(digest.clone(), remote_digest);
                        }
                    }
                    remote.put_action(
                        &job.trace_key,
                        &frostbuild_core::remote::RemoteAction {
                            discovered: job.discovered,
                            outputs: job.outputs,
                            remote: remote_digests,
                            duration_ms: job.duration_ms,
                        },
                    );
                }
            })
            .ok();
        Self {
            sender: Some(sender),
            handle,
        }
    }

    fn publish(&self, job: UploadJob) {
        if let Some(sender) = &self.sender {
            // A disconnected worker only costs cache population; the local
            // result is already recorded and correct.
            let _ = sender.send(job);
        }
    }

    /// Drain the queue and join the worker. Called when the engine is dropped,
    /// so counters and cache contents are complete before `run` returns.
    pub(crate) fn finish(&mut self) {
        self.sender.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Uploader {
    fn drop(&mut self) {
        self.finish();
    }
}

impl<'a> Engine<'a> {
    /// Every declared output was recorded, and nothing was recorded that this
    /// action no longer claims. With owned directories the recorded set is
    /// discovered rather than declared, so membership is checked against the
    /// declared directories instead of by count.
    /// Record and report a shared-cache hit, or nothing when the action has to
    /// run. A journal write failure is not fatal here: the outputs are already
    /// correct, and the next build simply checks again.
    pub(crate) fn try_remote(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
    ) -> Option<Outcome> {
        if self.opts.dry_run || self.opts.no_cache {
            return None;
        }
        let entry = self.remote_hit(action, inputs)?;
        let _ =
            self.journal
                .lock()
                .unwrap()
                .record(self.root, journal_id(self.graph, action), entry);
        Some(Outcome::Cached)
    }

    /// The action key over *declared* inputs only.
    ///
    /// This is what a shared cache can be asked for on a cold workspace, where
    /// the inputs a previous run discovered are not known yet. The entry it
    /// addresses records those discovered inputs with their digests, so
    /// accepting it still requires every one of them to match what is on disk.
    fn trace_key(&self, action: &frostbuild_core::graph::ActionNode) -> Option<String> {
        let declared: Vec<String> = action
            .inputs
            .iter()
            .map(|&file| self.graph.files[file].path.clone())
            .collect();
        let digests = self.digest_all(&declared).ok()?;
        if digests
            .values()
            .any(|digest| digest == frostbuild_core::hashcache::MISSING)
        {
            return None;
        }
        Some(self.action_key(action, &digests))
    }

    /// Try to satisfy an action from the shared cache.
    ///
    /// Returns the journal entry to record on success. Every failure — a miss,
    /// a discovered input that no longer matches, a blob that does not verify,
    /// a transport error — returns `None`, and the caller executes the action.
    fn remote_hit(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
    ) -> Option<JournalEntry> {
        let remote = self.opts.remote.as_ref()?;
        let trace_key = self.trace_key(action)?;
        let recorded = remote.action(&trace_key)?;
        // The producing run read these; this workspace must have the same
        // bytes at those paths or the result does not apply here.
        let discovered: Vec<String> = recorded.discovered.keys().cloned().collect();
        let current = self.digest_all(&discovered).ok()?;
        if discovered
            .iter()
            .any(|path| current.get(path) != recorded.discovered.get(path))
        {
            return None;
        }
        if !self.recorded_output_set_is_this_action(action, &recorded.outputs) {
            return None;
        }
        // Stage every blob into the local CAS first, so a partially available
        // remote leaves the workspace untouched.
        let staging = self.root.join(".frost/remote");
        if std::fs::create_dir_all(&staging).is_err() {
            return None;
        }
        for digest in recorded.outputs.values() {
            if self.cas.has(digest) {
                continue;
            }
            let staged = staging.join(digest);
            if !remote.stage_blob(
                digest,
                recorded.remote.get(digest).map(String::as_str),
                &staged,
            ) {
                let _ = std::fs::remove_file(&staged);
                return None;
            }
            let published = self.cas.put(&staged, digest).is_ok();
            let _ = std::fs::remove_file(&staged);
            if !published {
                return None;
            }
        }
        let mut entry = JournalEntry {
            key: String::new(),
            inputs: inputs.clone(),
            discovered: discovered.clone(),
            outputs: recorded.outputs.clone(),
            duration_ms: recorded.duration_ms,
            reason: "remote cache hit".into(),
        };
        entry.inputs.retain(|path, _| {
            action
                .inputs
                .iter()
                .any(|&file| self.graph.files[file].path == *path)
        });
        entry.inputs.extend(current);
        entry.key = self.action_key(action, &entry.inputs);
        if !self.restore_outputs(action, &entry).unwrap_or(false) {
            return None;
        }
        Some(entry)
    }

    /// Publish what an action produced for other workspaces.
    pub(crate) fn remote_publish(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        entry: &JournalEntry,
    ) {
        let Some(remote) = self.opts.remote.as_ref() else {
            return;
        };
        if !remote.uploads() {
            return;
        }
        let Some(trace_key) = self.trace_key(action) else {
            return;
        };
        let mut discovered = BTreeMap::new();
        for path in &entry.discovered {
            match entry.inputs.get(path) {
                Some(digest) => {
                    discovered.insert(path.clone(), digest.clone());
                }
                // Without its digest the trace cannot be checked by a
                // consumer, so the entry is not published at all.
                None => return,
            }
        }
        let Some(uploader) = &self.uploader else {
            // No worker means uploads are compiled out or the build is a
            // no-cache dry run; the synchronous path would only delay it.
            return;
        };
        uploader.publish(UploadJob {
            trace_key,
            discovered,
            outputs: entry.outputs.clone(),
            duration_ms: entry.duration_ms,
        });
    }
}

#[cfg(unix)]
impl Engine<'_> {
    /// Only send file actions without ambient environment, discovery, or
    /// mutable state. A cache lookup alone never authorizes an input upload.
    pub(crate) fn execute_remote(
        &self,
        remote: &frostbuild_core::remote::RemoteCache,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
    ) -> anyhow::Result<Option<crate::CommandBatch>> {
        use crate::materialize::{Strategy, Tree};
        use anyhow::{ensure, Context};
        use frostbuild_core::graph::ActionKind;
        use frostbuild_core::manifest::ResponseFileMode;
        use frostbuild_core::remote::ExecutionAction;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;

        if !matches!(action.kind, ActionKind::Command | ActionKind::Genrule)
            || !action.sandbox
            || self.opts.sandbox
            || self.opts.hermetic
            || self.opts.check_determinism
            || self.opts.no_cache
            || self.opts.timeout.is_some()
            || action.preserve_outputs
            || !action.pass_env.is_empty()
            || !action.env.is_empty()
            || !action.followup_argv.is_empty()
            || !action.clean_dirs.is_empty()
            || !action.order_only_inputs.is_empty()
            || !action.output_dirs.is_empty()
            || action.depfile.is_some()
            || self.action_reads_a_stamp(action)
            || action.outputs.is_empty()
            || self
                .graph
                .targets
                .get(&action.target)
                .is_some_and(|target| {
                    target.response_file != ResponseFileMode::Off || target.timeout_secs.is_some()
                })
        {
            return Ok(None);
        }
        let mut spec = ExecutionAction {
            arguments: action.argv.clone(),
            environment: [
                ("LANG".into(), "C".into()),
                ("LC_ALL".into(), "C".into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
            ]
            .into(),
            outputs: action
                .outputs
                .iter()
                .map(|&id| self.graph.files[id].path.clone())
                .collect(),
            ..Default::default()
        };
        let mut remaining = 256_u64 * 1024 * 1024;
        for (name, expected) in inputs {
            let path = Path::new(name);
            if path.is_absolute()
                || !path
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Ok(None);
            }
            let absolute = self.root.join(path);
            if absolute.canonicalize()? != absolute {
                return Ok(None);
            }
            let info = fs::symlink_metadata(&absolute)?;
            if !info.is_file() || info.len() > remaining {
                return Ok(None);
            }
            remaining -= info.len();
            let data = fs::read(absolute)?;
            let mode = info.permissions().mode() & 0o111 != 0;
            let hash = blake3::Hasher::new()
                .update(if mode { b"x" } else { b"-" })
                .update(&data)
                .finalize();
            ensure!(
                hash.to_hex().as_str() == expected,
                "input changed before upload"
            );
            spec.inputs.insert(name.clone(), (data, mode));
        }
        // A relative program must be part of the declared input tree. Bare
        // drivers and absolute programs are supplied by the worker image.
        let program = Path::new(&action.argv[0]);
        if program.is_relative() && action.argv[0].contains('/') {
            let key = action.argv[0].strip_prefix("./").unwrap_or(&action.argv[0]);
            if !spec.inputs.get(key).is_some_and(|(_, mode)| *mode) {
                return Ok(None);
            }
        }
        let client = remote
            .execution_client()
            .context("REAPI worker unavailable")?;
        let result = client.run_action(spec)?;
        ensure!(!crate::was_cancelled(), "cancelled during remote execution");
        let id = blake3::hash(journal_id(self.graph, action).as_bytes()).to_hex();
        let tree = Tree::create(
            self.root.join(".frost/remote-stage").join(id.as_str()),
            Strategy::Copy,
        )?;
        let staged = (|| -> anyhow::Result<()> {
            for (name, (data, mode)) in result.files {
                let path = tree.root.join(name);
                fs::create_dir_all(path.parent().context("output parent")?)?;
                fs::write(&path, data)?;
                if mode {
                    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
                }
            }
            ensure!(
                !crate::was_cancelled(),
                "cancelled before remote publication"
            );
            self.publish_hermetic_outputs(action, &tree)
        })();
        let _ = fs::remove_dir_all(&tree.root);
        staged?;
        let mut captured = String::from_utf8_lossy(&result.stdout).into_owned();
        captured.push_str(&String::from_utf8_lossy(&result.stderr));
        if self.opts.verbose {
            eprintln!("{}: executed via REAPI", action.id);
        }
        Ok(Some(crate::CommandBatch {
            captured,
            failure: None,
        }))
    }
}
