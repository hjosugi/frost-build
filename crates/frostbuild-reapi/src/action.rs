//! Build a deterministic REAPI action and verify its entire result before
//! handing any bytes back to the executor.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use prost::Message;

use crate::client::{from_proto_digest, to_proto_digest};
use crate::proto::build::bazel::remote::execution::v2 as pb;
use crate::{Digest, ReapiClient};

#[derive(Default)]
struct Directory {
    files: BTreeMap<String, pb::FileNode>,
    children: BTreeMap<String, Directory>,
}

type Blobs = BTreeMap<Digest, Vec<u8>>;

fn store(blobs: &mut Blobs, bytes: Vec<u8>) -> pb::Digest {
    let digest = Digest::sha256(&bytes);
    let wire = to_proto_digest(&digest);
    blobs.entry(digest).or_insert(bytes);
    wire
}

fn valid(path: &str) -> bool {
    !path.contains(['\\', ':', '\0']) && path.split('/').all(|p| !matches!(p, "" | "." | ".."))
}

impl Directory {
    fn insert(&mut self, path: &str, digest: pb::Digest, executable: bool) -> Result<()> {
        ensure!(valid(path), "invalid REAPI input path {path:?}");
        let mut dir = self;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            ensure!(
                !dir.files.contains_key(part),
                "duplicate input component {part}"
            );
            if parts.peek().is_none() {
                ensure!(
                    !dir.children.contains_key(part),
                    "input also names a directory"
                );
                dir.files.insert(
                    part.into(),
                    pb::FileNode {
                        name: part.into(),
                        digest: Some(digest),
                        is_executable: executable,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
            dir = dir.children.entry(part.into()).or_default();
        }
        bail!("missing input name")
    }

    fn encode(self, blobs: &mut Blobs) -> pb::Digest {
        let directories = self
            .children
            .into_iter()
            .map(|(name, dir)| pb::DirectoryNode {
                name,
                digest: Some(dir.encode(blobs)),
            })
            .collect();
        let message = pb::Directory {
            files: self.files.into_values().collect(),
            directories,
            ..Default::default()
        };
        store(blobs, message.encode_to_vec())
    }
}

#[derive(Debug, Default)]
pub struct Action {
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, (Vec<u8>, bool)>,
    pub outputs: BTreeSet<String>,
    pub platform: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct Completed {
    pub files: BTreeMap<String, (Vec<u8>, bool)>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Action {
    fn prepare(self) -> Result<(Digest, Blobs)> {
        ensure!(!self.arguments.is_empty(), "empty action");
        ensure!(
            !self.outputs.is_empty() && self.outputs.iter().all(|p| valid(p)),
            "invalid output paths"
        );
        let mut blobs = Blobs::new();
        let mut root = Directory::default();
        for (path, (data, mode)) in self.inputs {
            ensure!(!self.outputs.contains(&path), "input/output overlap");
            root.insert(&path, store(&mut blobs, data), mode)?;
        }
        let command = pb::Command {
            arguments: self.arguments,
            output_paths: self.outputs.into_iter().collect(),
            environment_variables: self
                .environment
                .into_iter()
                .map(|(name, value)| pb::command::EnvironmentVariable { name, value })
                .collect(),
            ..Default::default()
        };
        let action = pb::Action {
            command_digest: Some(store(&mut blobs, command.encode_to_vec())),
            input_root_digest: Some(root.encode(&mut blobs)),
            platform: (!self.platform.is_empty()).then(|| pb::Platform {
                properties: self
                    .platform
                    .into_iter()
                    .map(|(name, value)| pb::platform::Property { name, value })
                    .collect(),
            }),
            ..Default::default()
        };
        let digest = store(&mut blobs, action.encode_to_vec());
        Ok((from_proto_digest(&digest), blobs))
    }
}

impl ReapiClient {
    pub fn run_action(&self, action: Action) -> Result<Completed> {
        ensure!(
            self.capabilities().exec_enabled,
            "server has no execution capability"
        );
        let expected = action.outputs.clone();
        let (digest, mut blobs) = action.prepare()?;
        let missing = self.find_missing_blobs(&blobs.keys().cloned().collect::<Vec<_>>())?;
        let uploads = missing
            .into_iter()
            .map(|digest| {
                let bytes = blobs
                    .remove(&digest)
                    .context("server requested an unknown blob")?;
                Ok((digest, bytes))
            })
            .collect::<Result<Vec<_>>>()?;
        self.upload_blobs(&uploads)?;
        let response = self.execute(&digest, false)?;
        ensure!(
            response
                .status
                .as_ref()
                .is_none_or(|status| status.code == 0),
            "REAPI execution returned an error status"
        );
        let result = response.result.context("Execute omitted its result")?;
        self.verified_result(&expected, result)
    }

    fn content(
        &self,
        data: Vec<u8>,
        digest: Option<pb::Digest>,
        required: bool,
    ) -> Result<Vec<u8>> {
        let Some(digest) = digest else {
            ensure!(!required, "missing output digest");
            return Ok(data);
        };
        let digest = from_proto_digest(&digest);
        ensure!(
            (0..=256 * 1024 * 1024).contains(&digest.size_bytes),
            "oversized output"
        );
        if data.is_empty() && digest.size_bytes > 0 {
            return Ok(self.download_blob(&digest)?);
        }
        ensure!(digest.verify(&data), "inline digest mismatch");
        Ok(data)
    }

    // Reject legacy symlink fields as well as the unified v2.1 field.
    #[allow(deprecated)]
    fn verified_result(
        &self,
        expected: &BTreeSet<String>,
        result: pb::ActionResult,
    ) -> Result<Completed> {
        ensure!(
            result.exit_code == 0,
            "remote command exited with {}",
            result.exit_code
        );
        ensure!(
            result.output_directories.is_empty()
                && result.output_symlinks.is_empty()
                && result.output_file_symlinks.is_empty()
                && result.output_directory_symlinks.is_empty(),
            "unexpected output type"
        );
        let mut files = BTreeMap::new();
        ensure!(
            result.output_files.len() == expected.len(),
            "wrong output count"
        );
        for file in result.output_files {
            ensure!(
                expected.contains(&file.path) && !files.contains_key(&file.path),
                "unexpected or duplicate output"
            );
            files.insert(
                file.path,
                (
                    self.content(file.contents, file.digest, true)?,
                    file.is_executable,
                ),
            );
        }
        Ok(Completed {
            files,
            stdout: self.content(result.stdout_raw, result.stdout_digest, false)?,
            stderr: self.content(result.stderr_raw, result.stderr_digest, false)?,
        })
    }
}
