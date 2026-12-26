//! Turning an action into processes: argv, environment, stamps and timeouts.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use frostbuild_core::manifest::ResponseFileMode;

use crate::process::{resolve_timeout, terminate_process_tree, wait_for_child, was_cancelled};
use crate::sandbox::sandbox_command;
use crate::{describe_exit, resolve_action_program, CommandBatch, Engine, RUNNING_PROCESS_GROUPS};

/// Quote one argument for an `@file`, in the shell-like syntax GCC, Clang and
/// MSVC all accept: whitespace-bearing or empty arguments are double-quoted,
/// with backslashes and quotes escaped.
fn quote_response_argument(argument: &str) -> String {
    let needs_quotes = argument.is_empty()
        || argument
            .chars()
            .any(|character| character.is_whitespace() || character == '"' || character == '\\');
    if !needs_quotes {
        return argument.to_string();
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for character in argument.chars() {
        if character == '\\' || character == '"' {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

impl<'a> Engine<'a> {
    /// The limit for one action: what the target declared, else what the
    /// invocation asked for, else the default that only tests carry.
    pub(crate) fn timeout_for(
        &self,
        action: &frostbuild_core::graph::ActionNode,
    ) -> Option<Duration> {
        resolve_timeout(
            self.graph
                .targets
                .get(&action.target)
                .and_then(|target| target.timeout_secs),
            self.opts.timeout,
            action.kind,
        )
    }

    /// Naming the source is the difference between a limit a reader can change
    /// and one they have to go looking for.
    fn describe_timeout_source(&self, action: &frostbuild_core::graph::ActionNode) -> String {
        if self
            .graph
            .targets
            .get(&action.target)
            .is_some_and(|target| target.timeout_secs.is_some())
        {
            return format!("timeout declared by target {}", action.target);
        }
        if self.opts.timeout.is_some() {
            return "--timeout".to_string();
        }
        "the default test timeout; declare `timeout` on the target to change it".to_string()
    }

    pub(crate) fn run_action_commands(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
    ) -> std::result::Result<CommandBatch, String> {
        #[cfg(unix)]
        if let Some(remote) = self
            .opts
            .remote
            .as_deref()
            .filter(|r| r.execution_enabled())
        {
            match self.execute_remote(remote, action, inputs) {
                Ok(Some(batch)) => return Ok(batch),
                Ok(None) => (),
                Err(error) => {
                    if was_cancelled() {
                        return Err("cancelled during remote execution".into());
                    }
                    if self.opts.verbose {
                        eprintln!(
                            "{}: remote execution failed, running locally ({error:#})",
                            action.id
                        );
                    }
                }
            }
        }
        if let Some(spec) = &action.coverage {
            return Ok(self.merge_coverage(action, spec));
        }
        // `sandbox = false` on a target opts out of both backends: it names a
        // target that has to see the workspace, however isolation is done.
        let Some(strategy) = self.hermetic.filter(|_| action.sandbox) else {
            return self.run_argvs(action, inputs, None);
        };
        let tree = self
            .prepare_hermetic_tree(action, inputs, strategy)
            .map_err(|error| format!("failed to prepare the hermetic tree: {error:#}"))?;
        let mut tree = tree;
        let batch = match self.try_javac(action, &tree.root) {
            Ok(Some(batch)) => Ok(batch),
            Ok(None) => self.run_argvs(action, inputs, Some(&tree.root)),
            Err(error) => {
                if was_cancelled() {
                    return Err("cancelled during javac request".into());
                }
                if self.opts.verbose {
                    eprintln!("javac worker unavailable ({error:#}), retrying cold");
                }
                // A dropped worker may have written a prefix of its class files.
                tree = self
                    .prepare_hermetic_tree(action, inputs, strategy)
                    .map_err(|e| format!("resetting javac request: {e:#}"))?;
                self.run_argvs(action, inputs, Some(&tree.root))
            }
        };
        let result = batch.and_then(|mut batch| {
            if let Err(violation) = tree.verify_links() {
                match batch.failure {
                    None => batch.failure = Some((action.argv.clone(), violation)),
                    Some(_) => {
                        batch.captured.push_str(&violation);
                        batch.captured.push('\n');
                    }
                }
            }
            if batch.failure.is_none() {
                self.publish_hermetic_outputs(action, &tree)
                    .map_err(|error| {
                        format!("failed to publish outputs from the hermetic tree: {error:#}")
                    })?;
            }
            Ok(batch)
        });
        let _ = std::fs::remove_dir_all(&tree.root);
        result
    }

    /// Run the action's command lines in order, in `cwd` (a hermetic tree) or
    /// the workspace root.
    fn run_argvs(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
        cwd: Option<&std::path::Path>,
    ) -> std::result::Result<CommandBatch, String> {
        let mut captured = String::new();
        for argv in std::iter::once(&action.argv).chain(&action.followup_argv) {
            // The graph carries the reference; the value arrives here, once
            // per build. Doing it at execution rather than at graph
            // construction is what lets the graph stay a pure function of the
            // manifest, and therefore stay cacheable.
            let argv = self
                .stamped_argv(action, argv)
                .map_err(|error| format!("{error:#}"))?;
            let (spawn_argv, response_file) = self
                .response_file_argv(action, &argv, cwd)
                .map_err(|error| format!("{error:#}"))?;
            let mut command = self
                .command_for_argv(action, inputs, &spawn_argv, cwd)
                .map_err(|error| format!("{error:#}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            let child = command
                .spawn()
                .map_err(|error| format!("failed to spawn {:?}: {error}", argv[0]))?;
            let pid = child.id();
            {
                let mut groups = RUNNING_PROCESS_GROUPS
                    .get_or_init(|| Mutex::new(BTreeSet::new()))
                    .lock()
                    .unwrap();
                groups.insert(pid);
                // Close the spawn/registration race: request_cancellation may
                // have run after `spawn` but before this process group became
                // visible. It sets the flag before taking the same mutex, so
                // either that call kills us or this check does.
                if was_cancelled() {
                    terminate_process_tree(pid);
                }
            }
            let limit = self.timeout_for(action);
            let waited = wait_for_child(child, pid, limit);
            RUNNING_PROCESS_GROUPS
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .remove(&pid);
            if let Some(path) = &response_file {
                let _ = std::fs::remove_file(path);
            }
            let (output, timed_out) = match waited {
                Ok(waited) => waited,
                Err(error) => {
                    return Err(format!("failed waiting for {}: {error}", action.id));
                }
            };
            if timed_out {
                let limit = limit.unwrap_or_default();
                captured.push_str(&String::from_utf8_lossy(&output.stdout));
                captured.push_str(&String::from_utf8_lossy(&output.stderr));
                return Ok(CommandBatch {
                    captured,
                    failure: Some((
                        argv.to_vec(),
                        format!(
                            "timed out after {}s ({})",
                            limit.as_secs(),
                            self.describe_timeout_source(action)
                        ),
                    )),
                });
            }
            captured.push_str(&String::from_utf8_lossy(&output.stdout));
            captured.push_str(&String::from_utf8_lossy(&output.stderr));
            if !output.status.success() {
                return Ok(CommandBatch {
                    captured,
                    failure: Some((argv.to_vec(), describe_exit(&output.status))),
                });
            }
        }
        Ok(CommandBatch {
            captured,
            failure: None,
        })
    }

    /// Apply the target's declared response-file mode to one command line.
    ///
    /// The transformed argv is what spawns; the returned path belongs to the
    /// caller, which removes it after the process exits. A target that asked
    /// for `auto` and stayed under the threshold keeps the direct argv, so the
    /// common case allocates nothing.
    fn response_file_argv<'argv>(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        argv: &'argv [String],
        cwd: Option<&Path>,
    ) -> Result<(Cow<'argv, [String]>, Option<PathBuf>)> {
        let Some(target) = self.graph.targets.get(&action.target) else {
            return Ok((Cow::Borrowed(argv), None));
        };
        let mode = target.response_file;
        if mode == ResponseFileMode::Off {
            return Ok((Cow::Borrowed(argv), None));
        }
        // bubblewrap mounts only the paths the action declared, so a response
        // file written outside that set would be invisible. Inline argv is
        // always correct; `--hermetic` gets the feature because its tree can
        // hold the file.
        if self.opts.sandbox && action.sandbox {
            return Ok((Cow::Borrowed(argv), None));
        }
        let bytes: usize = argv.iter().map(|arg| arg.len() + 1).sum();
        if mode == ResponseFileMode::Auto && bytes < target.response_file_threshold {
            return Ok((Cow::Borrowed(argv), None));
        }
        if argv.len() < 2 {
            // A lone `@file` would look like an argument, not a tool plus one.
            return Ok((Cow::Borrowed(argv), None));
        }
        let directory = match cwd {
            Some(tree) => tree.join(".frost-rsp"),
            None => self.root.join(".frost/rsp"),
        };
        std::fs::create_dir_all(&directory)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(action.id.as_bytes());
        for arg in argv {
            hasher.update(&[0]);
            hasher.update(arg.as_bytes());
        }
        let path = directory.join(format!("{}.rsp", hasher.finalize().to_hex()));
        let mut contents = String::with_capacity(bytes);
        for arg in argv.iter().skip(1) {
            contents.push_str(&quote_response_argument(arg));
            contents.push('\n');
        }
        std::fs::write(&path, contents)?;
        let spawned = vec![argv[0].clone(), format!("@{}", path.display())];
        Ok((Cow::Owned(spawned), Some(path)))
    }

    /// Run a coverage merge in process rather than spawning it.
    ///
    /// The work is one `gcov` call per counter file plus a merge into lcov, and
    /// the shell pipeline that did the same would need `lcov` or `gcovr` —
    /// neither of which ships with a toolchain, while `gcov` does. Doing it here
    /// keeps a Perl dependency out of every CI image that wants coverage, and
    /// keeps the merge one cacheable action rather than a script per test.
    ///
    /// Emptiness is a *failure*, not an empty tracefile: 0% is a number someone
    /// would act on, and "not measured" is a different statement from "nothing
    /// covered". A missing `.gcno` is a warning on the captured output, which is
    /// where the rest of an action's diagnostics go.
    fn merge_coverage(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        spec: &frostbuild_core::graph::CoverageSpec,
    ) -> CommandBatch {
        let mut captured = String::new();
        let gcda_dirs: Vec<std::path::PathBuf> = spec
            .gcda_dirs
            .iter()
            .map(|dir| self.root.join(dir))
            .collect();
        let notes: Vec<std::path::PathBuf> =
            spec.notes.iter().map(|note| self.root.join(note)).collect();
        let gcov = &action.argv[0];
        let mut warnings = Vec::new();
        let lcov =
            match frostbuild_core::coverage::merge(self.root, &gcda_dirs, &notes, gcov, |warning| {
                warnings.push(warning)
            }) {
                Ok(lcov) => lcov,
                Err(error) => {
                    return CommandBatch {
                        captured,
                        failure: Some((action.argv.clone(), format!("{error:#}"))),
                    }
                }
            };
        for warning in warnings {
            captured.push_str(&format!("coverage: {warning}\n"));
        }
        if lcov.is_empty() {
            return CommandBatch {
                captured,
                failure: Some((
                    action.argv.clone(),
                    format!(
                        "no coverage data for {}: the test produced no counters, \
                         or none of the files it covered are in this workspace",
                        action.target
                    ),
                )),
            };
        }
        let destination = self.root.join(&spec.output);
        let written = destination
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&destination, &lcov));
        if let Err(error) = written {
            return CommandBatch {
                captured,
                failure: Some((
                    action.argv.clone(),
                    format!("writing {}: {error}", spec.output),
                )),
            };
        }
        CommandBatch {
            captured,
            failure: None,
        }
    }

    fn command_for_argv(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        inputs: &BTreeMap<String, String>,
        argv: &[String],
        cwd: Option<&std::path::Path>,
    ) -> Result<Command> {
        let mut command = if self.opts.sandbox && action.sandbox {
            sandbox_command(self.root, self.graph, action, inputs, argv)?
        } else {
            // In a hermetic tree a workspace-relative program resolves inside
            // the tree, so a tool nobody declared is as absent as any other
            // undeclared file.
            let cwd = cwd.unwrap_or(self.root);
            let mut command = Command::new(resolve_action_program(cwd, &argv[0]));
            command.args(&argv[1..]).current_dir(cwd);
            command
        };
        command
            .env_clear()
            .envs(self.command_env.iter().map(|(key, value)| (key, value)))
            .envs(self.stamped_env(action)?.iter())
            .env("LC_ALL", "C")
            .env("LANG", "C")
            // Actions never read from the terminal. Inheriting stdin lets a
            // command that expects input (`cat > out` when ${in} expanded to
            // nothing, an accidental interactive prompt) block forever with no
            // output and no diagnostic, which looks exactly like a slow build.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for name in &action.pass_env {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok(command)
    }

    /// This action's argv with every `${stamp.KEY}` replaced by its value.
    ///
    /// Borrowed unchanged for the overwhelming majority of actions, which
    /// reference no stamp at all.
    fn stamped_argv<'argv>(
        &self,
        action: &frostbuild_core::graph::ActionNode,
        argv: &'argv [String],
    ) -> Result<Cow<'argv, [String]>> {
        if !self.action_reads_a_stamp(action) {
            return Ok(Cow::Borrowed(argv));
        }
        let context = format!("action {:?}", action.id);
        argv.iter()
            .map(|arg| self.expand_stamps(arg, &context))
            .collect::<Result<Vec<_>>>()
            .map(Cow::Owned)
    }

    fn stamped_env<'env>(
        &self,
        action: &'env frostbuild_core::graph::ActionNode,
    ) -> Result<Cow<'env, BTreeMap<String, String>>> {
        if !self.action_reads_a_stamp(action) {
            return Ok(Cow::Borrowed(&action.env));
        }
        let context = format!("action {:?} environment", action.id);
        action
            .env
            .iter()
            .map(|(name, value)| Ok((name.clone(), self.expand_stamps(value, &context)?)))
            .collect::<Result<BTreeMap<_, _>>>()
            .map(Cow::Owned)
    }

    /// With stamping off, a reference expands to nothing rather than failing:
    /// `--no-stamp` exists to build without the values, and a workspace that
    /// has a `[stamp]` section is one that references it.
    fn expand_stamps(&self, text: &str, context: &str) -> Result<String> {
        match &self.opts.stamps {
            Some(stamps) => frostbuild_core::stamp::expand(text, stamps, context),
            None => Ok(frostbuild_core::stamp::blank(text, context)?),
        }
    }

    pub(crate) fn action_reads_a_stamp(&self, action: &frostbuild_core::graph::ActionNode) -> bool {
        !action.stable_stamps.is_empty() || !action.volatile_stamps.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::quote_response_argument;

    #[test]
    fn plain_arguments_are_written_verbatim() {
        assert_eq!(quote_response_argument("-O2"), "-O2");
        assert_eq!(quote_response_argument("/tmp/a.o"), "/tmp/a.o");
    }

    #[test]
    fn whitespace_and_quotes_survive_the_round_trip_shape() {
        assert_eq!(quote_response_argument("a b"), "\"a b\"");
        assert_eq!(quote_response_argument(""), "\"\"");
        assert_eq!(quote_response_argument("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_response_argument("a\\b"), "\"a\\\\b\"");
    }
}
