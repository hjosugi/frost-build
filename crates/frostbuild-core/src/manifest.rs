use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths::validate_rel_path;

pub const MANIFEST_FILE: &str = "frost.toml";

/// The implicit platform backed by the root `[toolchain]` table. Building for
/// it keeps historical output paths and cache identities unchanged.
pub const HOST_PLATFORM: &str = "host";

/// The profile every workspace has without declaring one.
pub const DEFAULT_PROFILE: &str = "debug";

/// A ceiling on `flaky_retries`, so a genuinely broken test cannot be made to
/// look green by asking for enough attempts. Bazel's `--flaky_test_attempts`
/// caps at 10 total attempts for the same reason.
pub const MAX_FLAKY_RETRIES: u32 = 9;

/// C and C++ driver names a workspace gets without declaring any.
///
/// `cc` and `c++` are the POSIX-conventional names and exist on Linux and
/// macOS. On Windows they generally do not: a MinGW installation provides
/// `gcc`/`g++`, and MSVC provides `cl`. Defaulting to `cc` there meant a
/// scaffolded workspace could not compile anything until the author looked up
/// why `compiler "cc" not found in PATH` appeared on a host we publish a
/// release archive for.
pub fn default_cc() -> &'static str {
    if cfg!(windows) {
        "gcc"
    } else {
        "cc"
    }
}

pub fn default_cxx() -> &'static str {
    if cfg!(windows) {
        "g++"
    } else {
        "c++"
    }
}

/// Archiver flags a workspace gets without declaring any.
///
/// `D` asks for a deterministic archive — identical bytes for identical
/// members, independent of when they were written — which is why it is the
/// default wherever it exists. The cctools `ar` that Xcode ships rejects it
/// outright (`illegal option -- D`), so keeping it unconditional made every
/// archive action fail on a macOS host with a default manifest. There, member
/// identity already comes from the object files Frost tracks, and a workspace
/// that wants the flag can point `ar` at `llvm-ar` and set `arflags`.
pub fn default_arflags() -> &'static [String] {
    static FLAGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FLAGS.get_or_init(|| {
        if cfg!(target_os = "macos") {
            vec!["rcs".to_string()]
        } else {
            vec!["rcsD".to_string()]
        }
    })
}

/// The closest candidates to `input`, best first, at most `limit` of them.
///
/// Labels are scored by their parts rather than as whole strings. In a
/// workspace every target is `//some/package:name`, and edit distance over the
/// whole label is dominated by the package prefix — `//apps/cli:cli` is one
/// edit from `//apps/cli:clip` and eight from `//core:cli`, though only one of
/// those is a plausible typo of the name.
///
/// The name decides and the package breaks ties, in that order. The name is
/// what identifies a target; the package only says where it lives. So an exact
/// name in another package still beats a distant name in the one that was
/// typed — someone who writes `//core:cli` when `//apps/cli:cli` exists got
/// the location wrong, not the thing.
pub fn suggestions<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Vec<&'a str> {
    let (input_package, input_name) = split_label(input);
    let budget = 1 + input_name.chars().count() / 3;
    let mut scored: Vec<(usize, usize, &str)> = Vec::new();
    for candidate in candidates {
        let (package, name) = split_label(candidate);
        let name_distance = edit_distance(input_name, name);
        if name_distance <= budget {
            scored.push((
                name_distance,
                edit_distance(input_package, package),
                candidate,
            ));
        }
    }
    scored.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, _, name)| name).collect()
}

/// `//pkg:name` into its parts. A bare name is its own name in no package, so
/// single-manifest workspaces compare exactly as they always did.
fn split_label(label: &str) -> (&str, &str) {
    match label.rsplit_once(':') {
        Some((package, name)) => (package, name),
        None => ("", label),
    }
}

/// One edit per three characters: short names need a near-exact match, longer
/// ones tolerate a typo or two. A suggestion that is not actually similar is
/// worse than no suggestion.
fn suggestion_budget(input: &str) -> usize {
    1 + input.chars().count() / 3
}

pub fn closest<'a>(input: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(input, candidate);
        if best.is_none() || best.is_some_and(|(d, _)| distance < d) {
            best = Some((distance, candidate));
        }
    }
    best.filter(|&(distance, _)| distance <= suggestion_budget(input))
        .map(|(_, name)| name)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        current[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let substitute = previous[j] + usize::from(ca != cb);
            current[j + 1] = substitute.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    CcBinary,
    CcLibrary,
    CcTest,
    Genrule,
    Test,
    KofunBinary,
    Command,
}

impl TargetKind {
    /// Every kind, so a caller that offers or validates the set cannot drift
    /// from the enum by forgetting to add one.
    pub const ALL: [TargetKind; 7] = [
        TargetKind::CcBinary,
        TargetKind::CcLibrary,
        TargetKind::CcTest,
        TargetKind::Genrule,
        TargetKind::Test,
        TargetKind::KofunBinary,
        TargetKind::Command,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TargetKind::CcBinary => "cc_binary",
            TargetKind::CcLibrary => "cc_library",
            TargetKind::CcTest => "cc_test",
            TargetKind::Genrule => "genrule",
            TargetKind::Test => "test",
            TargetKind::KofunBinary => "kofun_binary",
            TargetKind::Command => "command",
        }
    }
}

/// How an action may carry its argv through a response file (`@file`).
///
/// Long link lines and generated command adapters can exceed the host's
/// argument-length limit. Bazel and Ninja both hand the tool an `@file`
/// instead. The mode is declared rather than inferred so a reviewed manifest
/// says whether the tool understands it, and turning it on is a deliberate
/// change that invalidates the action key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResponseFileMode {
    /// Pass argv directly. The historical behavior.
    #[default]
    Off,
    /// Use a response file only when the expanded argv exceeds
    /// `response_file_threshold` bytes.
    Auto,
    /// Always pass argv through a response file.
    Always,
}

impl ResponseFileMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ResponseFileMode::Off => "off",
            ResponseFileMode::Auto => "auto",
            ResponseFileMode::Always => "always",
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    #[allow(dead_code)]
    name: Option<String>,
    #[serde(default)]
    default_targets: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawToolchain {
    cc: Option<String>,
    cxx: Option<String>,
    ar: Option<String>,
    /// Coverage reporter paired with `cc`. Only `--coverage` builds run it, so
    /// it is not resolved or fingerprinted otherwise.
    gcov: Option<String>,
    kofunc: Option<String>,
    /// Named language/build tools used by `kind = "command"` targets.
    #[serde(default)]
    tools: BTreeMap<String, String>,
    #[serde(default)]
    arflags: Option<Vec<String>>,
    #[serde(default)]
    cflags: Vec<String>,
    #[serde(default)]
    cxxflags: Vec<String>,
    #[serde(default)]
    ldflags: Vec<String>,
}

/// A named build platform: a toolchain overlay for cross/device builds.
/// Unset drivers inherit from the root `[toolchain]`; flags are appended
/// after the root toolchain's flags; `sysroot` expands to `--sysroot=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPlatform {
    cc: Option<String>,
    cxx: Option<String>,
    ar: Option<String>,
    gcov: Option<String>,
    kofunc: Option<String>,
    /// Per-platform overrides/additions for `[toolchain.tools]`.
    #[serde(default)]
    tools: BTreeMap<String, String>,
    #[serde(default)]
    arflags: Option<Vec<String>>,
    sysroot: Option<String>,
    #[serde(default)]
    cflags: Vec<String>,
    #[serde(default)]
    cxxflags: Vec<String>,
    #[serde(default)]
    ldflags: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    #[serde(default)]
    cflags: Vec<String>,
    #[serde(default)]
    cxxflags: Vec<String>,
    #[serde(default)]
    ldflags: Vec<String>,
}

/// Every key a `[target.*]` table accepts, in declaration order.
///
/// `RawTarget` is `deny_unknown_fields`, so this is the whole surface. It is
/// spelled out rather than derived because `frost fmt` orders these keys and a
/// new one has to be given a position deliberately; a test compares the two
/// lists so adding a field here is what raises the question there.
pub const TARGET_KEYS: &[&str] = &[
    "kind",
    "srcs",
    "deps",
    "fetches",
    "includes",
    "cflags",
    "ldflags",
    "cmd",
    "tool",
    "args",
    "env",
    "pass_env",
    "steps",
    "clean_dirs",
    "preserve_outputs",
    "timeout",
    "resources",
    "shard_count",
    "flaky_retries",
    "lint_allow",
    "visibility",
    "platform",
    "depfile",
    "depfile_format",
    "inputs",
    "outputs",
    "output_dirs",
    "sandbox",
    "response_file",
    "response_file_threshold",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    kind: TargetKind,
    #[serde(default)]
    srcs: Vec<String>,
    #[serde(default)]
    deps: Vec<String>,
    /// Workspace-level `[fetch.*]` entries whose materialized trees this
    /// target reads.
    #[serde(default)]
    fetches: Vec<String>,
    #[serde(default)]
    includes: Vec<String>,
    #[serde(default)]
    cflags: Vec<String>,
    #[serde(default)]
    ldflags: Vec<String>,
    cmd: Option<String>,
    /// Named `[toolchain.tools]` entry used by a command target.
    tool: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    pass_env: Vec<String>,
    /// Additional direct-argv commands run after the primary command.
    #[serde(default)]
    steps: Vec<RawCommandStep>,
    /// Configuration-isolated intermediate directories reset before execution.
    #[serde(default)]
    clean_dirs: Vec<String>,
    /// Keep declared outputs in place while rerunning an incremental compiler.
    #[serde(default)]
    preserve_outputs: bool,
    /// Seconds this action may run before Frost stops it. Absent means the
    /// invocation decides; see `BuildOptions::timeout`.
    timeout: Option<u64>,
    /// Scheduler admission requirements. They affect when an action starts,
    /// never its output identity.
    resources: Option<ActionResources>,
    /// Test targets only: split this test into N independently cached and
    /// scheduled actions. Absent or 1 leaves the target a single action.
    shard_count: Option<u32>,
    /// Test targets only: rerun a failing test up to N more times before
    /// calling it failed. Absent or 0 means one attempt.
    flaky_retries: Option<u32>,
    /// Lint rule ids this target has decided it can live with.
    #[serde(default)]
    lint_allow: Vec<String>,
    /// Who may depend on this target. Absent means every package may, which is
    /// what keeps an existing workspace building; see `crate::visibility`.
    visibility: Option<Vec<String>>,
    /// `[target.NAME.platform.PLAT]` overlays, applied when building for that
    /// platform.
    #[serde(default)]
    platform: BTreeMap<String, RawTargetPlatform>,
    /// Optional dynamic dependency file (Makefile format by default).
    depfile: Option<String>,
    /// Format of the dynamic dependency report; see `depfile::Format`.
    depfile_format: Option<String>,
    #[serde(default)]
    inputs: Vec<String>,
    #[serde(default)]
    outputs: Vec<String>,
    /// Directories whose entire contents are this target's output, for tools
    /// whose output file names cannot be written down in advance.
    #[serde(default)]
    output_dirs: Vec<String>,
    /// Tests may opt out of sandboxing when they intentionally inspect the host.
    sandbox: Option<bool>,
    /// Pass this action's argv through `@file` instead of the command line.
    response_file: Option<ResponseFileMode>,
    /// Byte threshold for `response_file = "auto"`; default 131072.
    response_file_threshold: Option<usize>,
}

/// What one `[target.NAME.platform.PLAT]` section may say.
///
/// A closed list rather than "any target key": the point is to express that a
/// source or a flag differs per platform, not to let a target become a
/// different target. Anything that would change the *shape* of the graph —
/// kind, outputs, tool — is absent on purpose, so `frost query` answers the
/// same question whatever platform you happen to be building.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTargetPlatform {
    srcs: Option<Vec<String>>,
    deps: Option<Vec<String>>,
    includes: Option<Vec<String>>,
    #[serde(default)]
    cflags: Vec<String>,
    #[serde(default)]
    ldflags: Vec<String>,
}

/// The resolved form of one platform overlay; see [`Target::for_platform`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetPlatform {
    /// Replace the base list. A source set is an identity: appending would
    /// make `main_posix.c` and `main_windows.c` both compile.
    pub srcs: Option<Vec<String>>,
    pub deps: Option<Vec<String>>,
    pub includes: Option<Vec<String>>,
    /// Appended to the base. Flags already accumulate everywhere else in a
    /// frost manifest — toolchain, then profile, then target — so this is that
    /// same rule one level down rather than a new one to remember.
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommandStep {
    tool: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStamp {
    #[serde(default)]
    command: Vec<String>,
    stable_prefix: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFetch {
    #[serde(default)]
    requires: Vec<String>,
    url: String,
    sha256: String,
    strip_prefix: Option<String>,
    vendor_dir: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(default)]
    workspace: RawWorkspace,
    #[serde(default)]
    toolchain: RawToolchain,
    #[serde(default)]
    platform: BTreeMap<String, RawPlatform>,
    #[serde(default)]
    profile: BTreeMap<String, RawProfile>,
    #[serde(default)]
    target: BTreeMap<String, RawTarget>,
    #[serde(default)]
    fetch: BTreeMap<String, RawFetch>,
    stamp: Option<RawStamp>,
    #[serde(default)]
    visibility: BTreeMap<String, RawVisibilityGroup>,
}

/// A named visibility list, declared once in the root manifest and referenced
/// as `group:NAME`. The point is that a boundary shared by twenty targets is
/// written down once, so widening it is one reviewable edit rather than twenty.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVisibilityGroup {
    #[serde(default)]
    allow: Vec<String>,
}

/// How a workspace obtains values from outside the build; see
/// [`crate::stamp`] for what the split buys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stamp {
    /// Direct argv, run once per build from the workspace root. Not a shell
    /// string: a workspace that wants a shell writes `["sh", "-c", "…"]` and
    /// can see that it did, which is the same rule command targets follow.
    pub command: Vec<String>,
    /// Keys beginning with this participate in action keys; the rest do not.
    pub stable_prefix: String,
}

/// One immutable archive fetched explicitly into a workspace-owned directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FetchSpec {
    #[serde(default)]
    pub requires: Vec<String>,
    pub url: String,
    pub sha256: String,
    pub strip_prefix: Option<String>,
    pub vendor_dir: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Toolchain {
    pub cc: String,
    pub cxx: String,
    pub ar: String,
    /// The reporter that turns `.gcda` counters into a coverage report. Paired
    /// with `cc`, since the data format is the compiler's: a cross toolchain
    /// needs its own (`aarch64-linux-gnu-gcov`), and reading device counters
    /// with the host `gcov` fails on the version stamp rather than silently.
    pub gcov: String,
    /// Kofun compiler driver. It is optional so C-only workspaces do not need
    /// Kofun installed merely to fingerprint their configured toolchain.
    pub kofunc: Option<String>,
    pub tools: BTreeMap<String, String>,
    pub arflags: Vec<String>,
    pub cflags: Vec<String>,
    pub cxxflags: Vec<String>,
    pub ldflags: Vec<String>,
}

/// Toolchain overlay declared as `[platform.<name>]`; see `RawPlatform`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Platform {
    pub cc: Option<String>,
    pub cxx: Option<String>,
    pub ar: Option<String>,
    pub gcov: Option<String>,
    pub kofunc: Option<String>,
    pub tools: BTreeMap<String, String>,
    pub arflags: Option<Vec<String>>,
    pub sysroot: Option<String>,
    pub cflags: Vec<String>,
    pub cxxflags: Vec<String>,
    pub ldflags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Profile {
    pub cflags: Vec<String>,
    pub cxxflags: Vec<String>,
    pub ldflags: Vec<String>,
}

/// Scheduler-only requirements declared with `resources = { ... }`.
///
/// CPU is an integer token count rather than a percentage: it keeps admission
/// deterministic and gives `--local-cpu-resources` the same unit. RAM is MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActionResources {
    pub cpu: u32,
    pub ram_mb: u64,
    pub exclusive: bool,
}

impl Default for ActionResources {
    fn default() -> Self {
        Self {
            cpu: 1,
            ram_mb: 0,
            exclusive: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub name: String,
    pub kind: TargetKind,
    pub srcs: Vec<String>,
    pub deps: Vec<String>,
    /// Names of workspace-level pinned fetch declarations this target reads.
    pub fetches: Vec<String>,
    /// Materialized regular files, resolved during workspace loading and
    /// appended to every action belonging to this target.
    pub fetch_inputs: Vec<String>,
    /// Exported include directories, visible to this target and dependents.
    pub includes: Vec<String>,
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
    /// Genrule only: shell command with `${in}` / `${out}` / `${outs}`.
    pub cmd: Option<String>,
    /// Command target only: named tool plus direct argv (no shell).
    pub tool: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub pass_env: Vec<String>,
    pub steps: Vec<CommandStep>,
    pub clean_dirs: Vec<String>,
    pub preserve_outputs: bool,
    /// Seconds this action may run before it is stopped. A limit is about the
    /// environment, not the result, so it is deliberately not action-key
    /// material (docs/16_action_key_audit.md).
    pub timeout_secs: Option<u64>,
    /// Resources reserved while each action belonging to this target runs.
    /// Scheduling policy only: deliberately absent from action keys.
    pub resources: ActionResources,
    /// How many independently cached and scheduled actions this test becomes.
    /// Always at least 1; only test kinds may declare more.
    pub shard_count: u32,
    /// Lint rule ids `frost lint` should not report for this target.
    ///
    /// Some findings are true and unavoidable: a Maven build genuinely needs
    /// `$HOME/.m2`, so `volatile-pass-env` is correct and the workspace still
    /// has to pass `HOME`. Suppressing it in the manifest keeps the cost
    /// written down next to the thing that pays it, which a global ignore file
    /// does not.
    pub lint_allow: Vec<String>,
    /// Who may depend on this target, as written. `None` is the default and
    /// means every package; `Some([])` means nothing outside its own package.
    ///
    /// Kept as text rather than parsed rules because a group reference can only
    /// be checked once the whole workspace is loaded, and a target in a package
    /// manifest is built before the root's groups are known.
    ///
    /// Deliberately not action-key material: visibility says who may ask for a
    /// target, not what building it produces (docs/16).
    pub visibility: Option<Vec<String>>,
    /// Per-platform overlays, keyed by a name the root manifest declares.
    pub platform_overlays: BTreeMap<String, TargetPlatform>,
    /// How many extra attempts a failing test gets before it is reported as
    /// failed. 0 means the first failure is the verdict.
    ///
    /// Deliberately not action-key material: it is a policy about how hard to
    /// look for a verdict, not part of what the test does, so turning it on
    /// must not invalidate a result that already passed cleanly.
    pub flaky_retries: u32,
    pub depfile: Option<String>,
    /// How this action reports the inputs it read. `showincludes` is read from
    /// captured output, so it comes without a `depfile` path.
    pub depfile_format: crate::depfile::Format,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// Command target only: directories Frost owns entirely. Every file under
    /// one is recorded as an output of the action that declared it.
    pub output_dirs: Vec<String>,
    pub sandbox: bool,
    /// How this target's argv may travel through a response file.
    pub response_file: ResponseFileMode,
    /// Byte threshold used when `response_file` is `Auto`.
    pub response_file_threshold: usize,
    /// Package directory relative to the workspace root (empty for root).
    pub package: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandStep {
    pub tool: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub default_targets: Vec<String>,
    pub toolchain: Toolchain,
    pub platforms: BTreeMap<String, Platform>,
    pub profiles: BTreeMap<String, Profile>,
    pub targets: BTreeMap<String, Target>,
    /// Pinned archives, materialized only by the explicit `frost fetch` command.
    #[serde(default)]
    pub fetches: BTreeMap<String, FetchSpec>,
    /// Workspace-level, so it is declared in the root manifest only.
    #[serde(default)]
    pub stamp: Option<Stamp>,
    /// Named visibility lists, workspace-level for the same reason.
    #[serde(default)]
    pub visibility_groups: BTreeMap<String, Vec<String>>,
    /// Manifest and fetched-state definition files used by graph caching.
    pub manifest_paths: Vec<String>,
}

/// A manifest that would not load, and exactly where.
///
/// The TOML parser records a byte span for every syntax and shape error.
/// Throwing that away is what turns "this file is wrong" into a hunt, so it is
/// carried on a type of our own rather than only inside a formatted string:
/// `frost` prints the position and a snippet, and `frost lsp` puts the squiggle
/// on the same bytes without re-deriving them from the text.
#[derive(Debug)]
pub struct ManifestError {
    /// The manifest as it was named to the reader, so the message points at a
    /// path they can open.
    pub path: PathBuf,
    /// Byte range in the document, when the parser recorded one.
    pub span: Option<std::ops::Range<usize>>,
    /// 1-based position of the span's start.
    pub line: usize,
    pub column: usize,
    /// What is wrong, with no position and no notes attached.
    pub headline: String,
    /// Supporting lines: the valid alternatives, and a suggestion when one of
    /// them is close enough to what was written to be what was meant.
    pub notes: Vec<String>,
    /// The offending line, for the snippet.
    source_line: Option<String>,
}

impl ManifestError {
    fn from_toml(path: &Path, text: &str, error: &toml::de::Error) -> Self {
        let span = error.span();
        let (line, column, source_line) = match &span {
            Some(span) => position_of(text, span.start),
            None => (1, 1, None),
        };
        // "unknown field `src`, expected one of `kind`, `srcs`, …" is one
        // sentence carrying two different things: what is wrong, and what would
        // have been right. Split so the first is the headline a reader acts on
        // and the second is a note they consult.
        let message = error.message();
        let (headline, alternatives) = match message.split_once(", expected one of ") {
            Some((headline, rest)) => (headline.to_string(), Some(rest.to_string())),
            None => (message.to_string(), None),
        };
        let mut notes = Vec::new();
        if let Some(alternatives) = &alternatives {
            if let Some(suggestion) = suggest_from(&headline, alternatives) {
                notes.push(format!("did you mean `{suggestion}`?"));
            }
            notes.push(format!("expected one of {alternatives}"));
        }
        Self {
            // `/` on every host. A manifest writes its own paths that way — the
            // spec says so — and the reason to report a workspace-relative path
            // at all was that it reads the same everywhere; `core\frost.toml`
            // on Windows and `core/frost.toml` elsewhere would give that up.
            path: PathBuf::from(path.to_string_lossy().replace('\\', "/")),
            span,
            line,
            column,
            headline,
            notes,
            source_line,
        }
    }

    /// The problem and its notes, without the position or the snippet.
    ///
    /// This is what an editor shows: it already knows which file and which
    /// line, and repeating them inside the message is noise there while being
    /// the whole point in a terminal.
    pub fn message(&self) -> String {
        let mut message = self.headline.clone();
        for note in &self.notes {
            message.push_str("; ");
            message.push_str(note);
        }
        message
    }
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `path:line:column: message` first, because that is the form every
        // editor and every `grep` already knows how to jump to.
        write!(
            f,
            "{}:{}:{}: {}",
            self.path.display(),
            self.line,
            self.column,
            self.headline
        )?;
        if let (Some(source), Some(span)) = (&self.source_line, &self.span) {
            let gutter = " ".repeat(self.line.to_string().len());
            // The caret covers the span, clamped to the line: a span that runs
            // to the end of the input would otherwise draw past it.
            let width = span.len().max(1).min(
                source
                    .chars()
                    .count()
                    .saturating_sub(self.column - 1)
                    .max(1),
            );
            write!(
                f,
                "\n{gutter} |\n{} | {source}\n{gutter} | {}{}",
                self.line,
                " ".repeat(self.column - 1),
                "^".repeat(width),
            )?;
        }
        for note in &self.notes {
            write!(f, "\n  = {note}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ManifestError {}

/// 1-based line and column of a byte offset, with the line it lands on.
fn position_of(text: &str, offset: usize) -> (usize, usize, Option<String>) {
    let mut start = 0usize;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let end = start + line.len();
        if offset < end || end == text.len() {
            let within = offset.saturating_sub(start);
            let trimmed = line.trim_end_matches(['\n', '\r']);
            // Columns count characters, not bytes: a caret under a multi-byte
            // character otherwise lands in the middle of it.
            let column = trimmed
                .get(..within.min(trimmed.len()))
                .map_or(within, |prefix| prefix.chars().count());
            return (index + 1, column + 1, Some(trimmed.to_string()));
        }
        start = end;
    }
    (1, 1, None)
}

/// The alternative closest to the name a message says is unknown.
fn suggest_from(headline: &str, alternatives: &str) -> Option<String> {
    let wrong = backticked(headline)?;
    let candidates: Vec<&str> = alternatives.split(", ").filter_map(backticked).collect();
    closest(wrong, candidates.iter().copied()).map(str::to_string)
}

fn backticked(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once('`')?;
    let (inner, _) = rest.split_once('`')?;
    Some(inner)
}

/// A workspace load with the manifest and the verdict kept apart.
///
/// A build wants only the verdict: an unknown dependency means it must not
/// proceed. An editor wants both — the error is the diagnostic, and the
/// targets that *did* load are what "go to definition" and "find references"
/// answer from. Those stay correct while one label somewhere is wrong, and a
/// server that discarded them would go quiet exactly when it is most wanted.
pub struct Load {
    /// Every target that parsed, present even when a cross-file check failed.
    /// `None` only when the workspace could not be assembled at all.
    pub manifest: Option<Manifest>,
    pub error: Option<anyhow::Error>,
}

impl Manifest {
    pub fn load(workspace_root: &Path) -> Result<Self> {
        let load = Self::load_reporting(workspace_root);
        match (load.manifest, load.error) {
            (_, Some(error)) => Err(error),
            (Some(manifest), None) => Ok(manifest),
            (None, None) => unreachable!("a load with no manifest reports why"),
        }
    }

    /// Read the workspace, reporting what is wrong with it separately from
    /// what it contains. See [`Load`].
    pub fn load_reporting(workspace_root: &Path) -> Load {
        match Self::assemble(workspace_root) {
            Err(error) => Load {
                manifest: None,
                error: Some(error),
            },
            Ok(mut manifest) => {
                let error = validate_dependencies(&manifest.targets)
                    .and_then(|()| validate_default_targets(&manifest))
                    .and_then(|()| validate_visibility(&manifest))
                    .and_then(|()| validate_platform_overlays(&manifest))
                    .and_then(|()| validate_fetch_references(&manifest))
                    .and_then(|()| resolve_fetch_inputs(workspace_root, &mut manifest))
                    .err();
                Load {
                    manifest: Some(manifest),
                    error,
                }
            }
        }
    }

    /// Stable postorder of pinned prerequisites, with shared archives visited once.
    pub fn fetch_order(&self, names: &[String]) -> Result<Vec<String>> {
        fetch_order(&self.fetches, names)
    }

    /// Load declarations for the explicit `frost fetch` command.
    ///
    /// Unlike [`Self::load`], this intentionally does not require fetched
    /// trees to exist yet; creating those trees is the command's whole job.
    pub fn load_for_fetch(workspace_root: &Path) -> Result<Self> {
        let manifest = Self::assemble(workspace_root)?;
        validate_dependencies(&manifest.targets)?;
        validate_default_targets(&manifest)?;
        validate_visibility(&manifest)?;
        validate_platform_overlays(&manifest)?;
        validate_fetch_references(&manifest)?;
        Ok(manifest)
    }

    /// Every manifest in the workspace, merged. Cross-file checks are the
    /// caller's, so that a caller which needs the result anyway can have it.
    fn assemble(workspace_root: &Path) -> Result<Self> {
        let path = workspace_root.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path).map_err(|_| {
            anyhow::anyhow!(
                "no {MANIFEST_FILE} in {}. run `frost init` to write one, \
                 or `-C <dir>` to build somewhere else",
                workspace_root.display()
            )
        })?;
        // Workspace-relative, like the package manifests below it and like
        // every path the manifest itself declares. It is also what keeps the
        // message identical on every machine, which is what makes it something
        // a snapshot can hold.
        let raw: RawManifest = toml::from_str(&text)
            .map_err(|error| ManifestError::from_toml(Path::new(MANIFEST_FILE), &text, &error))?;
        let root_has_workspace = toml::from_str::<toml::Value>(&text)
            .ok()
            .and_then(|v| v.get("workspace").cloned())
            .is_some();
        let mut manifest = Self::from_raw_unvalidated(raw)?;
        for target in manifest.targets.values_mut() {
            target.deps = target
                .deps
                .iter()
                .map(|dep| dep.strip_prefix("//:").unwrap_or(dep).to_string())
                .collect();
        }
        manifest.default_targets = manifest
            .default_targets
            .iter()
            .map(|name| name.strip_prefix("//:").unwrap_or(name).to_string())
            .collect();
        manifest.manifest_paths.push(MANIFEST_FILE.to_string());
        let fetch_roots: Vec<String> = manifest
            .fetches
            .values()
            .map(|fetch| fetch.vendor_dir.clone())
            .collect();
        expand_manifest_paths(&mut manifest, workspace_root, "", &fetch_roots)?;

        if root_has_workspace {
            let mut packages = discover_package_manifests(workspace_root, &fetch_roots)?;
            packages.sort();
            for rel in packages {
                let package = rel
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .to_str()
                    .context("non-UTF-8 package path is not supported")?
                    .replace('\\', "/");
                if package.is_empty() {
                    continue;
                }
                let package_text = std::fs::read_to_string(workspace_root.join(&rel))
                    .with_context(|| format!("failed to read {}", rel.display()))?;
                let package_raw: RawManifest = toml::from_str(&package_text)
                    .map_err(|error| ManifestError::from_toml(&rel, &package_text, &error))?;
                let mut child = Self::from_raw_unvalidated(package_raw)?;
                if !child.visibility_groups.is_empty() {
                    bail!(
                        "[visibility.*] groups in {} are workspace-level and belong in the \
                         root {MANIFEST_FILE}",
                        rel.display()
                    );
                }
                if child.stamp.is_some() {
                    // One build has one set of stamp values. A package section
                    // would either be ignored — the failure this rejects — or
                    // mean the command runs per package, which is a different
                    // and much worse feature.
                    bail!(
                        "[stamp] in {} is workspace-level and belongs in the root {MANIFEST_FILE}",
                        rel.display()
                    );
                }
                if !child.fetches.is_empty() {
                    bail!(
                        "[fetch.*] entries in {} are workspace-level and belong in the root {MANIFEST_FILE}",
                        rel.display()
                    );
                }
                expand_manifest_paths(&mut child, workspace_root, &package, &fetch_roots)?;
                for (local, mut target) in child.targets {
                    let canonical = format!("//{package}:{local}");
                    target.name = canonical.clone();
                    target.package = package.clone();
                    target.deps = target
                        .deps
                        .iter()
                        .map(|dep| resolve_label(dep, &package))
                        .collect();
                    if manifest.targets.insert(canonical.clone(), target).is_some() {
                        bail!("duplicate target label {canonical:?}");
                    }
                }
                manifest.manifest_paths.push(
                    rel.to_str()
                        .context("non-UTF-8 manifest path is not supported")?
                        .replace('\\', "/"),
                );
            }
        }
        // No `validate_*` call belongs here, and one arriving in a merge is the
        // second time it has: `load_reporting` needs the manifests that parsed
        // even when the verdict is an error, because that is the state a
        // manifest is in for most of the time `frost lsp` is looking at one.
        // Validation runs in `load_reporting` and `from_raw`, which is where a
        // new check goes.
        Ok(manifest)
    }

    pub fn parse_str(text: &str) -> Result<Self> {
        let raw: RawManifest = toml::from_str(text)
            .map_err(|error| ManifestError::from_toml(Path::new(MANIFEST_FILE), text, &error))?;
        Self::from_raw(raw)
    }

    /// Parse one manifest file the way [`Manifest::load`] parses each of them:
    /// syntax and per-target shape, and none of the cross-file checks that
    /// need the rest of the workspace to answer.
    ///
    /// `frost lsp` reports on whatever is in an editor's buffer, which is one
    /// file and is usually mid-edit. Running the whole-workspace validation
    /// against it alone would call a dependency unknown because the package
    /// declaring it was never read — a confident diagnostic about the wrong
    /// thing. `path` only names the file in the error, so the message matches
    /// the one a build prints for the same mistake.
    pub fn parse_document(path: &Path, text: &str) -> Result<Self> {
        let raw: RawManifest =
            toml::from_str(text).map_err(|error| ManifestError::from_toml(path, text, &error))?;
        Self::from_raw_unvalidated(raw)
    }

    /// Resolves the effective toolchain for a platform: the root `[toolchain]`
    /// for `host`, otherwise that toolchain with the `[platform.<name>]`
    /// overlay applied (driver overrides, appended flags, sysroot expansion).
    pub fn toolchain_for(&self, platform: &str) -> Result<Toolchain> {
        if platform == HOST_PLATFORM {
            return Ok(self.toolchain.clone());
        }
        let Some(spec) = self.platforms.get(platform) else {
            let known: Vec<&str> = self.platforms.keys().map(String::as_str).collect();
            if let Some(hint) = closest(platform, known.iter().copied()) {
                bail!("unknown platform {platform:?}. did you mean {hint:?}?");
            }
            bail!(
                "unknown platform {platform:?}{}",
                if known.is_empty() {
                    ". this workspace declares no [platform.*] sections".to_string()
                } else {
                    format!(". declared platforms: {}", known.join(", "))
                }
            );
        };
        let base = &self.toolchain;
        let mut resolved = Toolchain {
            cc: spec.cc.clone().unwrap_or_else(|| base.cc.clone()),
            cxx: spec.cxx.clone().unwrap_or_else(|| base.cxx.clone()),
            ar: spec.ar.clone().unwrap_or_else(|| base.ar.clone()),
            gcov: spec.gcov.clone().unwrap_or_else(|| base.gcov.clone()),
            kofunc: spec.kofunc.clone().or_else(|| base.kofunc.clone()),
            tools: base.tools.clone(),
            arflags: spec.arflags.clone().unwrap_or_else(|| base.arflags.clone()),
            cflags: base.cflags.clone(),
            cxxflags: base.cxxflags.clone(),
            ldflags: base.ldflags.clone(),
        };
        resolved.tools.extend(spec.tools.clone());
        if let Some(sysroot) = &spec.sysroot {
            let flag = format!("--sysroot={sysroot}");
            resolved.cflags.push(flag.clone());
            resolved.ldflags.push(flag);
        }
        resolved.cflags.extend(spec.cflags.iter().cloned());
        resolved.cxxflags.extend(spec.cxxflags.iter().cloned());
        resolved.ldflags.extend(spec.ldflags.iter().cloned());
        Ok(resolved)
    }

    fn from_raw(raw: RawManifest) -> Result<Self> {
        let manifest = Self::from_raw_unvalidated(raw)?;
        if manifest.targets.is_empty() {
            bail!("manifest declares no [target.*] sections");
        }
        validate_dependencies(&manifest.targets)?;
        validate_default_targets(&manifest)?;
        validate_visibility(&manifest)?;
        validate_platform_overlays(&manifest)?;
        validate_fetch_references(&manifest)?;
        Ok(manifest)
    }

    fn from_raw_unvalidated(raw: RawManifest) -> Result<Self> {
        let mut fetches = BTreeMap::new();
        for (name, spec) in raw.fetch {
            if !valid_target_name(&name) {
                bail!("fetch name must match [A-Za-z0-9_-]+, got {name:?}");
            }
            fetches.insert(
                name.clone(),
                build_fetch(spec).with_context(|| format!("invalid fetch {name:?}"))?,
            );
        }
        validate_fetch_vendor_dirs(&fetches)?;

        let mut targets = BTreeMap::new();
        for (name, spec) in raw.target {
            let target =
                build_target(&name, spec).with_context(|| format!("invalid target {name:?}"))?;
            targets.insert(name, target);
        }

        let default_targets = if raw.workspace.default_targets.is_empty() {
            let binaries: Vec<String> = targets
                .values()
                .filter(|t| matches!(t.kind, TargetKind::CcBinary | TargetKind::KofunBinary))
                .map(|t| t.name.clone())
                .collect();
            if binaries.is_empty() {
                targets.keys().cloned().collect()
            } else {
                binaries
            }
        } else {
            raw.workspace.default_targets
        };

        let mut platforms = BTreeMap::new();
        for (name, spec) in raw.platform {
            if name == HOST_PLATFORM {
                bail!("platform name {HOST_PLATFORM:?} is reserved for the root [toolchain]");
            }
            if !valid_target_name(&name) {
                bail!("platform name must match [A-Za-z0-9_-]+, got {name:?}");
            }
            platforms.insert(
                name,
                Platform {
                    cc: spec.cc,
                    cxx: spec.cxx,
                    ar: spec.ar,
                    gcov: spec.gcov,
                    kofunc: spec.kofunc,
                    tools: spec.tools,
                    arflags: spec.arflags,
                    sysroot: spec.sysroot,
                    cflags: spec.cflags,
                    cxxflags: spec.cxxflags,
                    ldflags: spec.ldflags,
                },
            );
        }

        Ok(Self {
            default_targets,
            toolchain: Toolchain {
                cc: raw.toolchain.cc.unwrap_or_else(|| default_cc().to_string()),
                cxx: raw
                    .toolchain
                    .cxx
                    .unwrap_or_else(|| default_cxx().to_string()),
                ar: raw.toolchain.ar.unwrap_or_else(|| "ar".to_string()),
                gcov: raw.toolchain.gcov.unwrap_or_else(|| "gcov".to_string()),
                kofunc: raw.toolchain.kofunc,
                tools: raw.toolchain.tools,
                arflags: raw
                    .toolchain
                    .arflags
                    .unwrap_or_else(|| default_arflags().to_vec()),
                cflags: raw.toolchain.cflags,
                cxxflags: raw.toolchain.cxxflags,
                ldflags: raw.toolchain.ldflags,
            },
            platforms,
            profiles: raw
                .profile
                .into_iter()
                .map(|(name, p)| {
                    (
                        name,
                        Profile {
                            cflags: p.cflags,
                            cxxflags: p.cxxflags,
                            ldflags: p.ldflags,
                        },
                    )
                })
                .collect(),
            targets,
            fetches,
            stamp: raw.stamp.map(build_stamp).transpose()?,
            visibility_groups: raw
                .visibility
                .into_iter()
                .map(|(name, group)| (name, group.allow))
                .collect(),
            manifest_paths: Vec::new(),
        })
    }
}

fn build_stamp(raw: RawStamp) -> Result<Stamp> {
    if raw.command.is_empty() {
        bail!("[stamp] needs a command, e.g. command = [\"tools/workspace_status.sh\"]");
    }
    let stable_prefix = raw
        .stable_prefix
        .unwrap_or_else(|| crate::stamp::DEFAULT_STABLE_PREFIX.to_string());
    Ok(Stamp {
        command: raw.command,
        stable_prefix,
    })
}

fn build_fetch(raw: RawFetch) -> Result<FetchSpec> {
    let url = raw.url.trim();
    if url != raw.url
        || url.chars().any(char::is_whitespace)
        || !(url.starts_with("https://") || url.starts_with("http://"))
        || url
            .split_once("://")
            .is_none_or(|(_, rest)| rest.is_empty())
    {
        bail!("url must be an absolute http:// or https:// URL");
    }
    if raw.sha256.len() != 64 || !raw.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("sha256 must contain exactly 64 hexadecimal characters");
    }
    let strip_prefix = raw
        .strip_prefix
        .as_deref()
        .map(validate_rel_path)
        .transpose()
        .context("strip_prefix")?;
    let vendor_dir = validate_rel_path(&raw.vendor_dir).context("vendor_dir")?;
    if vendor_dir == ".frost"
        || vendor_dir.starts_with(".frost/")
        || vendor_dir == ".git"
        || vendor_dir.starts_with(".git/")
        || vendor_dir == "target"
        || vendor_dir.starts_with("target/")
    {
        bail!("vendor_dir {vendor_dir:?} uses a Frost-, Git-, or Cargo-owned directory");
    }
    Ok(FetchSpec {
        requires: raw.requires,
        url: raw.url,
        sha256: raw.sha256.to_ascii_lowercase(),
        strip_prefix,
        vendor_dir,
    })
}

impl Target {
    /// This target as it is built for `platform`.
    ///
    /// Borrowed unchanged when nothing is declared for that platform, which is
    /// almost every target. The resolved value is what reaches the action key,
    /// so a platform section changes the key exactly as writing the same value
    /// at the top level would — being conditional is not a property of the
    /// value, only of how it was written.
    pub fn for_platform(&self, platform: &str) -> std::borrow::Cow<'_, Self> {
        let Some(overlay) = self.platform_overlays.get(platform) else {
            return std::borrow::Cow::Borrowed(self);
        };
        let mut resolved = self.clone();
        if let Some(srcs) = &overlay.srcs {
            resolved.srcs = srcs.clone();
        }
        if let Some(deps) = &overlay.deps {
            resolved.deps = deps.clone();
        }
        if let Some(includes) = &overlay.includes {
            resolved.includes = includes.clone();
        }
        resolved.cflags.extend(overlay.cflags.iter().cloned());
        resolved.ldflags.extend(overlay.ldflags.iter().cloned());
        resolved
            .platform_overlays
            .retain(|name, _| name == platform);
        std::borrow::Cow::Owned(resolved)
    }

    /// Which platform sections this target declares, for a reader asking why a
    /// build looks the way it does.
    pub fn platform_names(&self) -> Vec<&str> {
        self.platform_overlays.keys().map(String::as_str).collect()
    }
}

fn valid_target_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn build_target(name: &str, spec: RawTarget) -> Result<Target> {
    if !valid_target_name(name) {
        bail!("target name must match [A-Za-z0-9_-]+");
    }
    if spec.resources.is_some_and(|resources| resources.cpu == 0) {
        bail!("resources.cpu must be at least 1");
    }

    // Sharding is a property of a test runner's protocol, so only test kinds
    // may declare it. On anything else the field would parse and do nothing,
    // which is the kind of silence that costs an afternoon.
    if let Some(shards) = spec.shard_count {
        if !matches!(spec.kind, TargetKind::Test | TargetKind::CcTest) {
            bail!("shard_count applies to test and cc_test targets only");
        }
        if shards == 0 {
            bail!("shard_count must be at least 1");
        }
    }

    // Same reasoning as shard_count: on a non-test kind the field would parse
    // and do nothing. Retrying a compile that failed is also a different and
    // much worse idea than retrying a test, so the restriction is not just
    // tidiness.
    if let Some(retries) = spec.flaky_retries {
        if !matches!(spec.kind, TargetKind::Test | TargetKind::CcTest) {
            bail!("flaky_retries applies to test and cc_test targets only");
        }
        if retries > MAX_FLAKY_RETRIES {
            bail!(
                "flaky_retries must be at most {MAX_FLAKY_RETRIES}; \
                 a test needing more attempts than that is broken, not flaky"
            );
        }
    }

    let srcs = validate_paths(&spec.srcs).context("srcs")?;
    let includes = validate_paths(&spec.includes).context("includes")?;
    let inputs = validate_paths(&spec.inputs).context("inputs")?;
    let outputs = validate_paths(&spec.outputs).context("outputs")?;
    let output_dirs = validate_paths(&spec.output_dirs).context("output_dirs")?;
    let clean_dirs = validate_paths(&spec.clean_dirs).context("clean_dirs")?;
    let depfile = spec
        .depfile
        .as_deref()
        .map(validate_rel_path)
        .transpose()
        .context("depfile")?;
    let depfile_format = match spec.depfile_format.as_deref() {
        None | Some("make") => crate::depfile::Format::Make,
        Some("lines") => crate::depfile::Format::Lines,
        Some("showincludes") => crate::depfile::Format::ShowIncludes,
        Some(other) => {
            bail!("unknown depfile_format {other:?} (supported: make, lines, showincludes)")
        }
    };
    // `showincludes` is read from captured output, because that is where MSVC
    // writes it; every other format names a file.
    if depfile_format.reads_captured_output() {
        if depfile.is_some() {
            bail!("depfile_format = \"showincludes\" reads captured output and takes no depfile");
        }
    } else if spec.depfile_format.is_some() && depfile.is_none() {
        bail!(
            "depfile_format = {:?} requires a depfile path",
            depfile_format.as_str()
        );
    }
    let has_command_fields = spec.tool.is_some()
        || !spec.args.is_empty()
        || !spec.env.is_empty()
        || !spec.pass_env.is_empty()
        || !spec.steps.is_empty()
        || !clean_dirs.is_empty()
        || spec.preserve_outputs
        || depfile.is_some()
        || spec.depfile_format.is_some()
        || !output_dirs.is_empty();

    match spec.kind {
        TargetKind::CcBinary | TargetKind::CcLibrary | TargetKind::CcTest => {
            if srcs.is_empty() {
                bail!("{} requires non-empty srcs", spec.kind.as_str());
            }
            if spec.cmd.is_some() || !inputs.is_empty() || !outputs.is_empty() {
                bail!(
                    "{} must not set genrule fields (cmd/inputs/outputs)",
                    spec.kind.as_str()
                );
            }
            if has_command_fields {
                bail!("{} must not set command adapter fields", spec.kind.as_str());
            }
        }
        TargetKind::KofunBinary => {
            validate_kofun_binary_sources(&srcs)?;
            if !includes.is_empty() || !spec.cflags.is_empty() || !spec.ldflags.is_empty() {
                bail!("kofun_binary does not support includes/cflags/ldflags");
            }
            if spec.cmd.is_some() || !inputs.is_empty() || !outputs.is_empty() {
                bail!("kofun_binary must not set genrule fields (cmd/inputs/outputs)");
            }
            if has_command_fields {
                bail!("kofun_binary must not set command adapter fields");
            }
        }
        TargetKind::Genrule => {
            if spec.cmd.as_deref().map(str::trim).unwrap_or("").is_empty() {
                bail!("genrule requires a non-empty cmd");
            }
            if outputs.is_empty() {
                bail!("genrule requires non-empty outputs");
            }
            if !srcs.is_empty() {
                bail!("genrule uses inputs, not srcs");
            }
            if !spec.cflags.is_empty() || !spec.ldflags.is_empty() {
                bail!("genrule must not set cflags/ldflags");
            }
            if has_command_fields {
                bail!("genrule must not set command adapter fields");
            }
        }
        TargetKind::Test => {
            let has_shell = spec
                .cmd
                .as_deref()
                .is_some_and(|cmd| !cmd.trim().is_empty());
            let has_direct = spec.tool.is_some();
            if has_shell == has_direct {
                bail!("test requires exactly one of cmd or tool");
            }
            if !outputs.is_empty() {
                bail!("test success output is managed by Frost; outputs must be empty");
            }
            if !srcs.is_empty() {
                bail!("test uses inputs, not srcs");
            }
            if !spec.cflags.is_empty() || !spec.ldflags.is_empty() {
                bail!("test must not set cflags/ldflags");
            }
            if has_shell && has_command_fields {
                bail!("shell test must not set command adapter fields");
            }
            if has_direct {
                let tool = spec.tool.as_deref().map(str::trim).unwrap_or("");
                if !valid_target_name(tool) {
                    bail!("direct test requires tool = \"NAME\" matching [A-Za-z0-9_-]+");
                }
                if !spec.steps.is_empty()
                    || !clean_dirs.is_empty()
                    || spec.preserve_outputs
                    || depfile.is_some()
                {
                    bail!(
                        "direct test does not support steps, clean_dirs, preserve_outputs or depfile"
                    );
                }
                for name in spec.env.keys().chain(&spec.pass_env) {
                    if !valid_env_name(name) {
                        bail!("invalid environment variable name {name:?}");
                    }
                }
                let mut pass_env = spec.pass_env.clone();
                pass_env.sort();
                if pass_env.windows(2).any(|pair| pair[0] == pair[1]) {
                    bail!("test pass_env contains a duplicate name");
                }
                if pass_env.iter().any(|name| spec.env.contains_key(name)) {
                    bail!("test env and pass_env must not contain the same name");
                }
            }
        }
        TargetKind::Command => {
            let tool = spec.tool.as_deref().map(str::trim).unwrap_or("");
            if !valid_target_name(tool) {
                bail!("command requires tool = \"NAME\" matching [A-Za-z0-9_-]+");
            }
            if outputs.is_empty() && output_dirs.is_empty() {
                bail!("command requires non-empty outputs or output_dirs");
            }
            if outputs.iter().any(|output| !output.contains("${config}")) {
                bail!(
                    "command outputs must contain ${{config}} so profile/platform builds stay isolated"
                );
            }
            if output_dirs.iter().any(|dir| !dir.contains("${config}")) {
                bail!(
                    "command output_dirs must contain ${{config}} so profile/platform builds stay isolated"
                );
            }
            // Frost deletes and republishes an owned directory wholesale, so
            // anything else that names a path inside one would be describing
            // the same bytes under two different ownership rules.
            for dir in &output_dirs {
                let prefix = format!("{}/", dir.trim_end_matches('/'));
                if let Some(other) = output_dirs
                    .iter()
                    .find(|other| *other != dir && other.starts_with(&prefix))
                {
                    bail!("command output_dir {other:?} is nested inside {dir:?}");
                }
                if let Some(output) = outputs.iter().find(|output| output.starts_with(&prefix)) {
                    bail!("command output {output:?} is inside output_dir {dir:?}");
                }
                if let Some(clean) = clean_dirs
                    .iter()
                    .find(|clean| clean.starts_with(&prefix) || **clean == *dir)
                {
                    bail!("command clean_dir {clean:?} is inside output_dir {dir:?}");
                }
                if depfile
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&prefix))
                {
                    bail!("command depfile must not be inside output_dir {dir:?}");
                }
            }
            if depfile
                .as_ref()
                .is_some_and(|path| !path.contains("${config}"))
            {
                bail!("command depfile must contain ${{config}}");
            }
            if clean_dirs.iter().any(|path| !path.contains("${config}")) {
                bail!("command clean_dirs must contain ${{config}}");
            }
            if spec.cmd.is_some()
                || !srcs.is_empty()
                || !includes.is_empty()
                || !spec.cflags.is_empty()
                || !spec.ldflags.is_empty()
            {
                bail!("command uses tool/args/inputs/outputs, not C or genrule fields");
            }
            for name in spec.env.keys().chain(&spec.pass_env) {
                if !valid_env_name(name) {
                    bail!("invalid environment variable name {name:?}");
                }
            }
            let mut pass_env = spec.pass_env.clone();
            pass_env.sort();
            if pass_env.windows(2).any(|pair| pair[0] == pair[1]) {
                bail!("command pass_env contains a duplicate name");
            }
            if pass_env.iter().any(|name| spec.env.contains_key(name)) {
                bail!("command env and pass_env must not contain the same name");
            }
            for step in &spec.steps {
                if !valid_target_name(&step.tool) {
                    bail!(
                        "command step tool {:?} must match [A-Za-z0-9_-]+",
                        step.tool
                    );
                }
            }
        }
    }

    let response_file = spec.response_file.unwrap_or_default();
    if spec.response_file_threshold.is_some() && response_file != ResponseFileMode::Auto {
        bail!("response_file_threshold requires response_file = \"auto\"");
    }
    if let Some(threshold) = spec.response_file_threshold {
        if threshold < 4096 {
            bail!("response_file_threshold must be at least 4096 bytes");
        }
    }
    if response_file != ResponseFileMode::Off {
        if spec.kind == TargetKind::Genrule {
            bail!("genrule cmd is a shell string and takes no response_file");
        }
        if spec.kind == TargetKind::Test && spec.tool.is_none() {
            bail!("a shell test takes no response_file");
        }
    }

    Ok(Target {
        name: name.to_string(),
        kind: spec.kind,
        srcs,
        deps: spec.deps,
        fetches: spec.fetches,
        fetch_inputs: Vec::new(),
        includes,
        cflags: spec.cflags,
        ldflags: spec.ldflags,
        cmd: spec.cmd,
        tool: spec.tool,
        args: spec.args,
        env: spec.env,
        pass_env: spec.pass_env,
        steps: spec
            .steps
            .into_iter()
            .map(|step| CommandStep {
                tool: step.tool,
                args: step.args,
            })
            .collect(),
        clean_dirs,
        preserve_outputs: spec.preserve_outputs,
        timeout_secs: spec.timeout,
        resources: spec.resources.unwrap_or_default(),
        shard_count: spec.shard_count.unwrap_or(1),
        flaky_retries: spec.flaky_retries.unwrap_or(0),
        lint_allow: spec.lint_allow.clone(),
        visibility: spec.visibility.clone(),
        platform_overlays: spec
            .platform
            .iter()
            .map(|(name, overlay)| {
                (
                    name.clone(),
                    TargetPlatform {
                        srcs: overlay.srcs.clone(),
                        deps: overlay.deps.clone(),
                        includes: overlay.includes.clone(),
                        cflags: overlay.cflags.clone(),
                        ldflags: overlay.ldflags.clone(),
                    },
                )
            })
            .collect(),
        depfile,
        depfile_format,
        inputs,
        outputs,
        output_dirs,
        sandbox: spec.sandbox.unwrap_or(true),
        response_file,
        response_file_threshold: spec.response_file_threshold.unwrap_or(131_072),
        package: String::new(),
    })
}

/// Every nested package manifest, absolute, or none when the root does not
/// declare a `[workspace]`.
///
/// Gated on the declaration for the same reason loading is: without it, the
/// subdirectories of a repository are not its packages, and a tool that walked
/// into them anyway would rewrite the sample workspaces from the root.
pub fn package_manifests(root: &Path) -> Result<Vec<PathBuf>> {
    let text = std::fs::read_to_string(root.join(MANIFEST_FILE))
        .with_context(|| format!("failed to read {}", root.join(MANIFEST_FILE).display()))?;
    let value = toml::from_str::<toml::Value>(&text).ok();
    let declares_workspace = value
        .as_ref()
        .is_some_and(|value| value.get("workspace").is_some());
    if !declares_workspace {
        return Ok(Vec::new());
    }
    let fetch_roots: Vec<String> = value
        .as_ref()
        .and_then(|value| value.get("fetch"))
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|fetches| fetches.values())
        .filter_map(|fetch| fetch.get("vendor_dir"))
        .filter_map(toml::Value::as_str)
        .filter_map(|path| validate_rel_path(path).ok())
        .collect();
    let mut found = discover_package_manifests(root, &fetch_roots)?;
    found.sort();
    Ok(found
        .into_iter()
        .filter(|rel| rel != Path::new(MANIFEST_FILE))
        .map(|rel| root.join(rel))
        .collect())
}

fn discover_package_manifests(root: &Path, excluded_roots: &[String]) -> Result<Vec<PathBuf>> {
    fn walk(
        root: &Path,
        dir: &Path,
        excluded_roots: &[String],
        out: &mut Vec<PathBuf>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_str(), Some(".git" | ".frost" | "target")) {
                continue;
            }
            let ty = entry.file_type()?;
            if ty.is_dir() && !ty.is_symlink() {
                let relative = entry
                    .path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if excluded_roots.contains(&relative) {
                    continue;
                }
                // A subdirectory whose own manifest declares `[workspace]` is
                // the root of a separate workspace: a vendored dependency, a
                // sample, an unrelated project that happens to live in this
                // tree. Absorbing its targets as packages would silently drop
                // the toolchain, profiles and default targets it declared for
                // itself, so discovery stops at that boundary rather than
                // descending through it.
                if declares_workspace(&entry.path().join(MANIFEST_FILE)) {
                    continue;
                }
                walk(root, &entry.path(), excluded_roots, out)?;
            } else if ty.is_file() && name == MANIFEST_FILE {
                out.push(entry.path().strip_prefix(root).unwrap().to_path_buf());
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, excluded_roots, &mut out)?;
    Ok(out)
}

/// Whether a manifest claims to be a workspace root.
///
/// Unreadable and unparseable files answer "no" so that the boundary check
/// never turns into a second place that reports manifest syntax errors; a file
/// that is genuinely a package is parsed, and reported on, where packages are.
fn declares_workspace(manifest: &Path) -> bool {
    std::fs::read_to_string(manifest)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .is_some_and(|value| value.get("workspace").is_some())
}

/// A dependency label as written, resolved against the package that wrote it:
/// `//pkg:name` is already absolute, `//:name` names a root target, and
/// anything else is local to `package`.
pub fn resolve_label(raw: &str, package: &str) -> String {
    if let Some(root) = raw.strip_prefix("//:") {
        root.to_string()
    } else if raw.starts_with("//") {
        raw.to_string()
    } else {
        format!("//{package}:{}", raw.trim_start_matches(':'))
    }
}

fn prefix_path(package: &str, path: &str) -> String {
    if package.is_empty() {
        path.to_string()
    } else {
        format!("{package}/{path}")
    }
}

fn path_is_in_tree(path: &str, tree: &str) -> bool {
    path == tree
        || path
            .strip_prefix(tree)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn has_glob(path: &str) -> bool {
    path.bytes().any(|b| matches!(b, b'*' | b'?' | b'['))
}

fn expand_paths(
    root: &Path,
    package: &str,
    paths: &[String],
    excluded_roots: &[String],
) -> Result<Vec<String>> {
    let mut expanded = Vec::new();
    let mut ignore_builder = ignore::gitignore::GitignoreBuilder::new(root);
    for file in [".gitignore", ".frostignore"] {
        let path = root.join(file);
        if path.exists() {
            ignore_builder.add(path);
        }
    }
    let ignored = ignore_builder.build()?;
    for path in paths {
        let rel = prefix_path(package, path);
        if !has_glob(path) {
            expanded.push(rel);
            continue;
        }
        let pattern = root.join(&rel).to_string_lossy().to_string();
        let matches = glob::glob(&pattern).with_context(|| format!("invalid glob {path:?}"))?;
        let before = expanded.len();
        for item in matches {
            let item = item.with_context(|| format!("failed to expand glob {path:?}"))?;
            if !item.is_file() {
                continue;
            }
            let relative = item
                .strip_prefix(root)
                .context("glob escaped workspace")?
                .to_str()
                .context("non-UTF-8 source path is not supported")?
                .replace('\\', "/");
            if !relative.starts_with(".frost/")
                && !relative.starts_with(".git/")
                && !excluded_roots
                    .iter()
                    .any(|excluded| path_is_in_tree(&relative, excluded))
                && !ignored
                    .matched_path_or_any_parents(&item, false)
                    .is_ignore()
            {
                expanded.push(relative);
            }
        }
        // A pattern that matches nothing is a typo far more often than an
        // intent, and the damage shows up somewhere else: a cc_library whose
        // srcs vanished still archives, and the build fails at the link with
        // a message about symbols rather than about the glob. Say it here,
        // where the cause is.
        if expanded.len() == before {
            bail!("{path:?} matched no files");
        }
    }
    expanded.sort();
    expanded.dedup();
    Ok(expanded)
}

fn expand_manifest_paths(
    manifest: &mut Manifest,
    root: &Path,
    package: &str,
    excluded_roots: &[String],
) -> Result<()> {
    for (name, target) in manifest.targets.iter_mut() {
        target.package = package.to_string();
        target.srcs = expand_paths(root, package, &target.srcs, excluded_roots)
            .with_context(|| format!("target {name:?} srcs"))?;
        if target.kind == TargetKind::KofunBinary {
            validate_kofun_binary_sources(&target.srcs)
                .with_context(|| format!("target {name:?} expanded srcs"))?;
        }
        target.inputs = expand_paths(root, package, &target.inputs, excluded_roots)
            .with_context(|| format!("target {name:?} inputs"))?;
        target.includes = target
            .includes
            .iter()
            .map(|p| prefix_path(package, p))
            .collect();
        target.outputs = target
            .outputs
            .iter()
            .map(|p| prefix_path(package, p))
            .collect();
        target.output_dirs = target
            .output_dirs
            .iter()
            .map(|p| prefix_path(package, p))
            .collect();
        target.clean_dirs = target
            .clean_dirs
            .iter()
            .map(|p| prefix_path(package, p))
            .collect();
        target.depfile = target
            .depfile
            .as_ref()
            .map(|path| prefix_path(package, path));
    }
    Ok(())
}

fn validate_kofun_binary_sources(srcs: &[String]) -> Result<()> {
    if srcs.len() != 1 {
        bail!("kofun_binary requires exactly one source");
    }
    if !srcs[0].ends_with(".kofun") {
        bail!("kofun_binary source must use the .kofun extension");
    }
    Ok(())
}

fn validate_dependencies(targets: &BTreeMap<String, Target>) -> Result<()> {
    for target in targets.values() {
        let overlay_deps = target
            .platform_overlays
            .values()
            .filter_map(|overlay| overlay.deps.as_ref())
            .flatten();
        for dep in target.deps.iter().chain(overlay_deps) {
            if dep == &target.name {
                bail!("target {:?} depends on itself", target.name);
            }
            if !targets.contains_key(dep) {
                bail!("target {:?} has unknown dep {dep:?}", target.name);
            }
        }
    }
    Ok(())
}

fn validate_fetch_vendor_dirs(fetches: &BTreeMap<String, FetchSpec>) -> Result<()> {
    let entries: Vec<_> = fetches.iter().collect();
    for (index, (name, spec)) in entries.iter().enumerate() {
        for (other_name, other) in entries.iter().skip(index + 1) {
            let left = format!("{}/", spec.vendor_dir);
            let right = format!("{}/", other.vendor_dir);
            if spec.vendor_dir == other.vendor_dir
                || spec.vendor_dir.starts_with(&right)
                || other.vendor_dir.starts_with(&left)
            {
                bail!(
                    "fetches {name:?} and {other_name:?} have overlapping vendor_dir values {:?} and {:?}",
                    spec.vendor_dir,
                    other.vendor_dir
                );
            }
        }
    }
    Ok(())
}

fn fetch_order(fetches: &BTreeMap<String, FetchSpec>, names: &[String]) -> Result<Vec<String>> {
    let mut active = std::collections::BTreeSet::new();
    let mut done = std::collections::BTreeSet::new();
    let mut order = Vec::new();
    let mut stack: Vec<_> = names
        .iter()
        .rev()
        .map(|name| (name.as_str(), false))
        .collect();
    while let Some((name, finish)) = stack.pop() {
        if finish {
            active.remove(name);
            done.insert(name);
            order.push(name.to_owned());
        } else if !done.contains(name) {
            if !active.insert(name) {
                bail!("cycle in fetch prerequisites at {name:?}");
            }
            let spec = fetches
                .get(name)
                .with_context(|| format!("unknown fetch {name:?} in prerequisites"))?;
            stack.push((name, true));
            stack.extend(spec.requires.iter().rev().map(|dep| (dep.as_str(), false)));
        }
    }
    Ok(order)
}

fn validate_fetch_references(manifest: &Manifest) -> Result<()> {
    manifest.fetch_order(&manifest.fetches.keys().cloned().collect::<Vec<_>>())?;
    for (target_name, target) in &manifest.targets {
        let mut seen = std::collections::BTreeSet::new();
        for name in &target.fetches {
            if !seen.insert(name) {
                bail!("target {target_name:?} lists fetch {name:?} more than once");
            }
            if !manifest.fetches.contains_key(name) {
                let known: Vec<&str> = manifest.fetches.keys().map(String::as_str).collect();
                if let Some(hint) = closest(name, known.iter().copied()) {
                    bail!(
                        "target {target_name:?} names unknown fetch {name:?}. did you mean {hint:?}?"
                    );
                }
                bail!("target {target_name:?} names unknown fetch {name:?}");
            }
        }
    }
    for (fetch_name, fetch) in &manifest.fetches {
        for (target_name, target) in &manifest.targets {
            let written_paths = target
                .outputs
                .iter()
                .chain(&target.output_dirs)
                .chain(&target.clean_dirs)
                .chain(target.depfile.iter());
            for path in written_paths {
                if path_is_in_tree(path, &fetch.vendor_dir)
                    || path_is_in_tree(&fetch.vendor_dir, path)
                {
                    bail!(
                        "fetch {fetch_name:?} vendor_dir {:?} overlaps path {path:?} written by target {target_name:?}",
                        fetch.vendor_dir
                    );
                }
            }
        }
    }
    Ok(())
}

fn resolve_fetch_inputs(workspace_root: &Path, manifest: &mut Manifest) -> Result<()> {
    let fetches = manifest.fetches.clone();
    for (target_name, target) in manifest.targets.iter_mut() {
        let mut inputs = Vec::new();
        let closure = fetch_order(&fetches, &target.fetches)?;
        for name in &closure {
            let spec = &fetches[name];
            let vendor_root = workspace_root.join(&spec.vendor_dir);
            crate::fetch::reject_symlink_components(workspace_root, &spec.vendor_dir)?;
            let state = crate::fetch::FetchState::read(&vendor_root).map_err(|error| {
                anyhow::anyhow!(
                    "target {target_name:?} needs fetch {name:?}, which is missing or invalid at {:?}; run `frost fetch {name}` ({error:#})",
                    spec.vendor_dir,
                )
            })?;
            if state.schema != crate::fetch::STATE_SCHEMA
                || state.name != *name
                || state.url != spec.url
                || state.sha256 != spec.sha256
                || state.strip_prefix != spec.strip_prefix
                || state.vendor_dir != spec.vendor_dir
            {
                bail!(
                    "target {target_name:?} needs fetch {name:?}, but {:?} is stale for the current declaration; run `frost fetch {name}`",
                    spec.vendor_dir
                );
            }
            let snapshot = crate::fetch::snapshot_tree(&vendor_root)
                .with_context(|| format!("invalid materialized fetch {name:?}"))?;
            inputs.extend(
                snapshot
                    .files
                    .into_iter()
                    .map(|path| format!("{}/{path}", spec.vendor_dir)),
            );
            let state_path = format!("{}/{}", spec.vendor_dir, crate::fetch::STATE_FILE);
            inputs.push(state_path.clone());
            manifest.manifest_paths.push(state_path);
        }
        inputs.sort();
        inputs.dedup();
        target.fetch_inputs = inputs;
    }
    manifest.manifest_paths.sort();
    manifest.manifest_paths.dedup();
    Ok(())
}

/// Every dependency crosses a boundary its target allows.
///
/// At load rather than at build: a dependency that is not permitted is a
/// statement about the manifest, and reporting it only when someone happens to
/// build that path would make the boundary depend on what you asked for.
fn validate_visibility(manifest: &Manifest) -> Result<()> {
    let mut groups: BTreeMap<String, Vec<crate::visibility::Rule>> = BTreeMap::new();
    // Two passes: the names have to exist before a rule may reference one, and
    // a group referencing a group is refused rather than resolved, so the
    // matcher never has to terminate a cycle.
    let empty = BTreeMap::new();
    for (name, entries) in &manifest.visibility_groups {
        let mut rules = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.starts_with("group:") {
                bail!(
                    "visibility group {name:?} names another group in {entry:?}. \
                     Groups are one level deep: list the packages instead"
                );
            }
            rules.push(
                crate::visibility::Rule::parse(entry, &empty)
                    .with_context(|| format!("invalid [visibility.{name}]"))?,
            );
        }
        groups.insert(name.clone(), rules);
    }

    let mut parsed: BTreeMap<&str, Vec<crate::visibility::Rule>> = BTreeMap::new();
    for (name, target) in &manifest.targets {
        let Some(entries) = target.visibility.as_ref() else {
            continue;
        };
        let mut rules = Vec::with_capacity(entries.len());
        for entry in entries {
            rules.push(
                crate::visibility::Rule::parse(entry, &groups)
                    .with_context(|| format!("invalid visibility on target {name:?}"))?,
            );
        }
        parsed.insert(name.as_str(), rules);
    }

    for (name, target) in &manifest.targets {
        let overlay_deps = target
            .platform_overlays
            .values()
            .filter_map(|overlay| overlay.deps.as_ref())
            .flatten();
        for dep in target.deps.iter().chain(overlay_deps) {
            let Some(rules) = parsed.get(dep.as_str()) else {
                // No declaration is the default, and the default is public.
                continue;
            };
            let dependency = &manifest.targets[dep];
            if crate::visibility::admits(rules, name, &target.package, &dependency.package, &groups)
            {
                continue;
            }
            // Both ends and the rule that applied: the reader is usually the
            // author of the dependent, who can see their own manifest and not
            // the one that decided this.
            bail!(
                "target {name:?} depends on {dep:?}, which is visible to {}. \
                 Either add {:?} to {dep}'s visibility, or depend on something \
                 that package exports",
                crate::visibility::describe(rules),
                match target.package.is_empty() {
                    true => name.clone(),
                    false => format!("//{}/...", target.package),
                }
            );
        }
    }
    Ok(())
}

/// Every `[target.*.platform.NAME]` names a platform the workspace declares.
///
/// An undeclared name is a typo that would otherwise do nothing at all: the
/// overlay would sit in the manifest looking applied and never fire, and the
/// symptom is a cross build that silently compiles the wrong sources.
fn validate_platform_overlays(manifest: &Manifest) -> Result<()> {
    for (name, target) in &manifest.targets {
        for platform in target.platform_overlays.keys() {
            if platform == HOST_PLATFORM || manifest.platforms.contains_key(platform) {
                continue;
            }
            let known: Vec<&str> = std::iter::once(HOST_PLATFORM)
                .chain(manifest.platforms.keys().map(String::as_str))
                .collect();
            let hint = closest(platform, known.iter().copied())
                .map(|other| format!(", did you mean {other:?}?"))
                .unwrap_or_else(|| format!(". declared platforms: {}", known.join(", ")));
            bail!("target {name:?} has a section for undeclared platform {platform:?}{hint}");
        }
    }
    Ok(())
}

fn validate_default_targets(manifest: &Manifest) -> Result<()> {
    for name in &manifest.default_targets {
        if !manifest.targets.contains_key(name) {
            bail!("workspace.default_targets names unknown target {name:?}");
        }
    }
    Ok(())
}

fn validate_paths(raw: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(raw.len());
    for p in raw {
        out.push(validate_rel_path(p)?);
    }
    Ok(out)
}

/// Language families whose build artifact can be scaffolded without guessing
/// package-manager or dynamic-output semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScaffoldLanguage {
    Native,
    Java,
    Rust,
    Go,
    TypeScript,
    Python,
}

impl ScaffoldLanguage {
    /// The `--language` spelling, also used in every diagnostic so the message
    /// names a flag value the caller can paste back.
    pub fn as_str(self) -> &'static str {
        match self {
            ScaffoldLanguage::Native => "native",
            ScaffoldLanguage::Java => "java",
            ScaffoldLanguage::Rust => "rust",
            ScaffoldLanguage::Go => "go",
            ScaffoldLanguage::TypeScript => "typescript",
            ScaffoldLanguage::Python => "python",
        }
    }
}

/// A starter manifest for a directory that has supported sources but no
/// `frost.toml` yet.
///
/// Deliberately shallow: it reports what it found and writes the smallest
/// manifest that builds it, rather than inferring a target layout the author
/// did not ask for. Anything beyond one binary and one library is a decision
/// the author should make in the file, where it is visible.
#[derive(Debug)]
pub struct Scaffold {
    pub manifest: String,
    /// What the scan saw, for the caller to print.
    pub summary: Vec<String>,
}

const BAZEL_MARKERS: &[&str] = &[
    "MODULE.bazel",
    "WORKSPACE",
    "WORKSPACE.bazel",
    "BUILD",
    "BUILD.bazel",
];
const JAVA_PROJECT_MARKERS: [&str; 7] = [
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "gradlew",
    "mvnw",
];

#[derive(Default)]
struct ScaffoldFiles {
    sources: BTreeMap<ScaffoldLanguage, Vec<String>>,
    markers: Vec<String>,
}

impl ScaffoldFiles {
    fn scan(root: &Path, only: Option<ScaffoldLanguage>) -> Result<Self> {
        let mut files = Self::default();
        files.walk(root, root, 0, only)?;
        for sources in files.sources.values_mut() {
            sources.sort_unstable();
        }
        files.markers.sort_unstable();
        Ok(files)
    }

    fn named(&self, names: &[&str]) -> Vec<&str> {
        self.markers
            .iter()
            .map(String::as_str)
            .filter(|path| names.contains(&path.rsplit('/').next().unwrap()))
            .collect()
    }

    fn generate(&self, root: &Path, language: ScaffoldLanguage) -> Result<Scaffold> {
        let Some(sources) = self.sources.get(&language) else {
            let label = match language {
                ScaffoldLanguage::Native => "C or C++",
                ScaffoldLanguage::Java => "Java",
                ScaffoldLanguage::Rust => "Rust",
                ScaffoldLanguage::Go => "Go",
                ScaffoldLanguage::TypeScript => "TypeScript",
                ScaffoldLanguage::Python => "Python",
            };
            bail!("no {label} sources under {}; choose another --language or add a direct command target", root.display());
        };
        match language {
            ScaffoldLanguage::Native => scaffold_native(root, sources),
            ScaffoldLanguage::Java => scaffold_java(root, sources),
            ScaffoldLanguage::Rust => scaffold_rust(root, sources, self),
            ScaffoldLanguage::Go => scaffold_go(root, sources),
            ScaffoldLanguage::TypeScript => scaffold_typescript(root, sources),
            ScaffoldLanguage::Python => scaffold_python(root, sources),
        }
    }
}

pub fn scaffold(root: &Path) -> Result<Scaffold> {
    let files = ScaffoldFiles::scan(root, None)?;
    let found: Vec<_> = files
        .sources
        .iter()
        .map(|(&language, sources)| (language, sources.len()))
        .collect();
    match found.as_slice() {
        [(language, _)] => {
            reject_owned_by_package_manager(root, *language, &files)?;
            files.generate(root, *language)
        }
        [] => bail!(
            "no safely scaffoldable C/C++, Java, Rust, Go, TypeScript or Python sources \
             under {}. use a kind = \"command\" target with [toolchain.tools] for Gradle, \
             Maven, npm or another tool that owns its own build",
            root.display()
        ),
        many => bail!(
            "sources for several languages were found under {} ({}). choose one of {} so \
             init does not silently omit half of a polyglot workspace",
            root.display(),
            many.iter()
                .map(|(language, count)| format!("{} x{count}", language.as_str()))
                .collect::<Vec<_>>()
                .join(", "),
            many.iter()
                .map(|(language, _)| format!("`frost init --language {}`", language.as_str()))
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

pub fn scaffold_for(root: &Path, language: ScaffoldLanguage) -> Result<Scaffold> {
    ScaffoldFiles::scan(root, Some(language))?.generate(root, language)
}

/// Auto-detection stops where another tool owns dependency resolution, plugin
/// or task semantics. Guessing there produces a manifest that looks right and
/// builds something else, which is worse than refusing.
fn reject_owned_by_package_manager(
    root: &Path,
    language: ScaffoldLanguage,
    files: &ScaffoldFiles,
) -> Result<()> {
    match language {
        ScaffoldLanguage::Native => {
            let bazel = files.named(BAZEL_MARKERS);
            if !bazel.is_empty() {
                bail!(
                    "native sources and an existing Bazel project marker ({}) were found. \
                     init will not bypass Bazel's configured graph: run \
                     `frost import-bazel --dry-run` to review an import, or use \
                     `frost init --language native` only if a direct C/C++ build is intentional",
                    bazel.join(", ")
                );
            }
            let ninja = files.named(&["build.ninja"]);
            if !ninja.is_empty() {
                bail!(
                    "native sources and an existing Ninja graph ({}) were found. init will not \
                     bypass its generated edges: run `frost import-ninja build.ninja` to import \
                     the supported subset, or use `frost init --language native` only if a \
                     direct C/C++ build is intentional",
                    ninja.join(", ")
                );
            }
            Ok(())
        }
        ScaffoldLanguage::Java => {
            let markers = files.named(&JAVA_PROJECT_MARKERS);
            if markers.is_empty() {
                return Ok(());
            }
            bail!(
                "Java sources and an existing Gradle/Maven project marker ({}) were found. \
                 init will not bypass dependency, plugin or task semantics: declare that \
                 build as a kind = \"command\" boundary, or use `frost init --language \
                 java` only if a direct javac/JAR build is intentional",
                markers.join(", ")
            )
        }
        // Both automatic and explicit Rust scaffolds must honor Cargo's edition
        // and reject package semantics a single rustc call cannot reproduce.
        ScaffoldLanguage::Rust => Ok(()),
        ScaffoldLanguage::Go => {
            let owning: Vec<&str> = files
                .named(&["go.mod"])
                .into_iter()
                .filter(|module| go_module_requires_dependencies(&root.join(module)))
                .collect();
            if owning.is_empty() {
                return Ok(());
            }
            bail!(
                "go.mod declares module requirements ({}). init will not resolve the module \
                 graph: keep `go build` behind a kind = \"command\" target, or use \
                 `frost init --language go` only if a direct build of this package is intentional",
                owning.join(", ")
            )
        }
        ScaffoldLanguage::TypeScript => {
            let owning: Vec<&str> = files
                .named(&["package.json"])
                .into_iter()
                .filter(|package| package_json_declares_dependencies(&root.join(package)))
                .collect();
            if owning.is_empty() {
                return Ok(());
            }
            bail!(
                "package.json declares dependencies ({}). npm owns that graph and its scripts: \
                 run `frost import-npm` to import the validation gates and explicit build \
                 boundaries, or use `frost init --language typescript` only if a direct tsc \
                 build is intentional",
                owning.join(", ")
            )
        }
        ScaffoldLanguage::Python => {
            let owning: Vec<&str> = files
                .named(&["pyproject.toml"])
                .into_iter()
                .filter(|project| pyproject_declares_dependencies(&root.join(project)))
                .collect();
            if owning.is_empty() {
                return Ok(());
            }
            bail!(
                "pyproject.toml declares runtime dependencies ({}). init packs a pure-Python \
                 tree and does not resolve or vendor an environment: keep the installer behind \
                 a kind = \"command\" target, or use `frost init --language python` only if \
                 packing this source tree is intentional",
                owning.join(", ")
            )
        }
    }
}

/// A root Cargo package can supply the edition for one standard binary. Keep
/// dependency resolution, inherited settings and target selection with Cargo.
fn cargo_binary_edition(root: &Path, files: &ScaffoldFiles) -> Result<Option<String>> {
    let manifests = files.named(&["Cargo.toml"]);
    let scripts = files.named(&["build.rs"]);
    if manifests.is_empty() && scripts.is_empty() {
        return Ok(None);
    }
    let cargo = "Cargo already owns this build. Run `cargo build` or keep cargo behind a kind = \"command\" target";
    if manifests != ["Cargo.toml"] || !scripts.is_empty() {
        bail!(
            "{cargo} for {}",
            manifests
                .into_iter()
                .chain(scripts)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml"))
        .context("reading Cargo.toml")?
        .parse()
        .with_context(|| format!("invalid Cargo.toml. {cargo}"))?;
    let package = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .with_context(|| format!("Cargo.toml requires a standard [package]. {cargo}"))?;
    let simple = manifest.iter().all(|(key, value)| match key.as_str() {
        "package" => true,
        "dependencies" | "dev-dependencies" | "build-dependencies" | "features" => {
            value.as_table().is_some_and(|table| table.is_empty())
        }
        _ => false,
    });
    let inherited = package
        .values()
        .any(|value| value.get("workspace").and_then(toml::Value::as_bool) == Some(true));
    if !simple
        || inherited
        || package.contains_key("workspace")
        || package.contains_key("links")
        || package
            .get("build")
            .is_some_and(|v| v.as_bool() != Some(false))
        || package
            .get("autobins")
            .is_some_and(|v| v.as_bool() != Some(true))
        || !root.join("src/main.rs").is_file()
        || files.sources[&ScaffoldLanguage::Rust]
            .iter()
            .any(|p| p == "src/lib.rs" || p.starts_with("src/bin/"))
    {
        bail!("{cargo} for Cargo.toml");
    }
    let edition = match package.get("edition") {
        None => "2015", // Cargo's default when a package omits the edition.
        Some(value) => value
            .as_str()
            .filter(|e| matches!(*e, "2015" | "2018" | "2021" | "2024"))
            .with_context(|| format!("unsupported edition in Cargo.toml. {cargo}"))?,
    };
    Ok(Some(edition.to_owned()))
}

fn go_module_requires_dependencies(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .map(str::trim)
        .any(|line| line == "require (" || line.starts_with("require "))
}

fn package_json_declares_dependencies(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    ["\"dependencies\"", "\"devDependencies\"", "\"scripts\""]
        .iter()
        .any(|key| match text.split_once(key) {
            // An empty object is a declaration of nothing.
            Some((_, rest)) => !rest.trim_start().starts_with(": {}"),
            None => false,
        })
}

fn pyproject_declares_dependencies(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines().map(str::trim).any(|line| {
        line == "[tool.poetry.dependencies]"
            || line == "[project.optional-dependencies]"
            || (line.starts_with("dependencies") && !line.replace(' ', "").ends_with("=[]"))
    })
}

fn scaffold_native(root: &Path, sources: &[String]) -> Result<Scaffold> {
    let has_include = root.join("include").is_dir();
    // A file defining main is the binary; everything else is library code.
    let entry = sources
        .iter()
        .find(|path| defines_main(&root.join(path)))
        .cloned();

    let mut summary = vec![format!("{} source file(s)", sources.len())];
    let mut manifest = String::from("[workspace]\n");

    let (binary_srcs, library_srcs): (Vec<String>, Vec<String>) = match &entry {
        Some(entry) => {
            summary.push(format!("entry point: {entry}"));
            (
                vec![entry.clone()],
                sources.iter().filter(|s| *s != entry).cloned().collect(),
            )
        }
        None => {
            summary.push("no main() found, so everything becomes a library".into());
            (Vec::new(), sources.to_vec())
        }
    };
    if has_include {
        summary.push("include/ used as the exported header directory".into());
    }

    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .map(sanitize_name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "app".to_string());
    let lib_name = format!("{name}_lib");

    let default_target = if binary_srcs.is_empty() {
        // Nothing defines main, so a library is the only honest default.
        name.clone()
    } else {
        name.clone()
    };
    manifest.push_str(&format!("default_targets = [\"{default_target}\"]\n\n"));
    // The drivers are written out rather than left implicit so the manifest
    // stays reviewable, and they are the host's conventional names: `cc`/`c++`
    // on Unix, `gcc`/`g++` where those do not exist.
    manifest.push_str(&format!(
        "[toolchain]\ncc = \"{}\"\ncxx = \"{}\"\ncflags = [\"-Wall\"]\n\n\
         [profile.debug]\ncflags = [\"-O0\", \"-g\"]\n\n\
         [profile.release]\ncflags = [\"-O3\", \"-DNDEBUG\"]\n\n",
        default_cc(),
        default_cxx(),
    ));

    if binary_srcs.is_empty() {
        manifest.push_str(&format!("[target.{name}]\nkind = \"cc_library\"\n"));
        manifest.push_str(&format!("srcs = {}\n", toml_array(&library_srcs)));
        if has_include {
            manifest.push_str("includes = [\"include\"]\n");
        }
    } else {
        if !library_srcs.is_empty() {
            manifest.push_str(&format!("[target.{lib_name}]\nkind = \"cc_library\"\n"));
            manifest.push_str(&format!("srcs = {}\n", toml_array(&library_srcs)));
            if has_include {
                manifest.push_str("includes = [\"include\"]\n");
            }
            manifest.push('\n');
        }
        manifest.push_str(&format!("[target.{name}]\nkind = \"cc_binary\"\n"));
        manifest.push_str(&format!("srcs = {}\n", toml_array(&binary_srcs)));
        if !library_srcs.is_empty() {
            manifest.push_str(&format!("deps = [\"{lib_name}\"]\n"));
        } else if has_include {
            manifest.push_str("includes = [\"include\"]\n");
        }
    }

    Ok(Scaffold { manifest, summary })
}

fn scaffold_java(root: &Path, sources: &[String]) -> Result<Scaffold> {
    let name = root
        .file_name()
        .and_then(|value| value.to_str())
        .map(sanitize_name)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "app".to_string());
    let mut main_classes = sources
        .iter()
        .filter_map(|source| java_main_class(&root.join(source)))
        .collect::<Vec<_>>();
    main_classes.sort();
    main_classes.dedup();

    let mut summary = vec![format!("{} Java source file(s)", sources.len())];
    match main_classes.as_slice() {
        [] => summary.push("no public static void main found; generating a library JAR".into()),
        [main] => summary.push(format!("entry point: {main}")),
        [main, rest @ ..] => summary.push(format!(
            "entry point: {main} (selected first of {}; review generated main class)",
            rest.len() + 1
        )),
    }

    let classes = format!(".frost/tmp/${{config}}/java/{name}");
    let output = format!(".frost/out/${{config}}/{name}.jar");
    let mut pack_args = vec![
        "pack-jar".to_string(),
        "--input".to_string(),
        "${clean_dir}".to_string(),
        "--output".to_string(),
        "${out}".to_string(),
    ];
    if let Some(main) = main_classes.first() {
        pack_args.extend(["--main-class".to_string(), main.clone()]);
    }
    let outputs = toml_array(std::slice::from_ref(&output));
    let manifest = format!(
        "[workspace]\ndefault_targets = [\"{name}\"]\n\n\
         [toolchain.tools]\njavac = \"javac\"\nfrost = \"frost\"\n\n\
         [target.{name}]\nkind = \"command\"\ntool = \"javac\"\n\
         args = [\"-encoding\", \"UTF-8\", \"-g\", \"-d\", \"${{clean_dir}}\", \"${{in}}\"]\n\
         inputs = {}\noutputs = {outputs}\nclean_dirs = [{classes:?}]\n\
         steps = [{{ tool = \"frost\", args = {} }}]\n\
         # `javac` and `java` are stubs on macOS that pick the JDK from\n\
         # JAVA_HOME, so a build that cleared it would compile for a different\n\
         # JDK than the one the developer runs. Its value is action-key\n\
         # material, so switching JDKs invalidates rather than mixes.\n\
         pass_env = [\"JAVA_HOME\"]\nsandbox = false\n",
        toml_array(sources),
        toml_array(&pack_args),
    );
    Ok(Scaffold { manifest, summary })
}

fn scaffold_rust(root: &Path, sources: &[String], files: &ScaffoldFiles) -> Result<Scaffold> {
    let cargo_edition = cargo_binary_edition(root, files)?;
    let entry = if cargo_edition.is_some() {
        "src/main.rs"
    } else {
        sources.iter().find(|path| contains_declaration(&root.join(path), "fn main("))
            .map(String::as_str).with_context(|| format!(
                "no `fn main` under {}: a library-only crate has no single artifact init can name. keep cargo as the packaging owner behind a kind = \"command\" target",
                root.display()
            ))?
    };
    let edition = cargo_edition.as_deref().unwrap_or("2021");
    let name = workspace_name(root);
    let output = format!(
        ".frost/out/${{config}}/{name}{}",
        std::env::consts::EXE_SUFFIX
    );
    let summary = vec![
        format!("{} Rust source file(s)", sources.len()),
        format!("entry point: {entry}"),
        "rustc is driven directly; cargo remains the owner of dependencies and packaging".into(),
    ];
    let manifest = format!(
        "# Generated by `frost init` after detecting Rust sources and one crate root.\n\
         # Next: frost build\n\
         # TODO: review the inferred Rust edition and direct-rustc boundary.\n\
         [workspace]\ndefault_targets = [\"{name}\"]\n\n\
         [toolchain.tools]\nrustc = \"rustc\"\n\n\
         # One direct `rustc` call on the crate root. Every .rs file is declared\n\
         # as an input so editing any module invalidates this action; rustc still\n\
         # decides which of them it actually reads.\n\
         [target.{name}]\nkind = \"command\"\ntool = \"rustc\"\n\
         args = [\"--edition\", \"{edition}\", {entry:?}, \"-o\", \"${{out}}\"]\n\
         inputs = {}\noutputs = {}\nsandbox = false\n",
        toml_array(sources),
        toml_array(std::slice::from_ref(&output)),
    );
    Ok(Scaffold { manifest, summary })
}

fn scaffold_go(root: &Path, sources: &[String]) -> Result<Scaffold> {
    let sources: Vec<String> = sources
        .iter()
        .filter(|path| !path.ends_with("_test.go"))
        .cloned()
        .collect();
    let Some(entry) = sources
        .iter()
        .find(|path| {
            let file = root.join(path);
            contains_declaration(&file, "func main(") && contains_declaration(&file, "package main")
        })
        .cloned()
    else {
        bail!(
            "no `func main` in a `package main` file under {}: init cannot name the \
             artifact of a library-only module",
            root.display()
        )
    };

    let name = workspace_name(root);
    let output = format!(".frost/out/${{config}}/{name}");
    let mut summary = vec![
        format!("{} Go source file(s)", sources.len()),
        format!("entry point: {entry}"),
    ];

    // With a module, `go build` addresses the package; without one it only
    // accepts the file list of that package.
    let package_dir = entry.rsplit_once('/').map(|(dir, _)| dir.to_string());
    let mut args = vec!["build".to_string(), "-o".to_string(), "${out}".to_string()];
    if root.join("go.mod").is_file() {
        let package = match &package_dir {
            Some(dir) => format!("./{dir}"),
            None => ".".to_string(),
        };
        summary.push(format!("go.mod found; building package {package}"));
        args.push(package);
    } else {
        let siblings: Vec<String> = sources
            .iter()
            .filter(|path| path.rsplit_once('/').map(|(dir, _)| dir.to_string()) == package_dir)
            .filter(|path| contains_declaration(&root.join(path), "package main"))
            .cloned()
            .collect();
        summary.push(format!(
            "no go.mod; building {} file(s) of package main directly",
            siblings.len()
        ));
        args.extend(siblings);
    }

    let manifest = format!(
        "# Generated by `frost init` after detecting Go sources and one package main.\n\
         # Next: frost build\n\
         # TODO: review whether the Go module graph belongs behind a command boundary.\n\
         [workspace]\ndefault_targets = [\"{name}\"]\n\n\
         [toolchain.tools]\ngo = \"go\"\n\n\
         # `go build` keeps its own build cache under HOME, which Frost passes\n\
         # through; the action key still covers the declared sources and the\n\
         # `go` binary itself.\n\
         [target.{name}]\nkind = \"command\"\ntool = \"go\"\n\
         args = {}\ninputs = {}\noutputs = {}\nsandbox = false\n",
        toml_array(&args),
        toml_array(&sources),
        toml_array(std::slice::from_ref(&output)),
    );
    Ok(Scaffold { manifest, summary })
}

fn scaffold_typescript(root: &Path, sources: &[String]) -> Result<Scaffold> {
    let name = workspace_name(root);
    let output_dir = "dist/${config}".to_string();
    let mut summary = vec![format!("{} TypeScript source file(s)", sources.len())];

    // `tsc` names its outputs after the module graph, so Frost owns the whole
    // directory instead of a file list it cannot write down in advance.
    let mut args = Vec::new();
    if root.join("tsconfig.json").is_file() {
        summary.push("tsconfig.json drives the compile; --outDir is overridden by Frost".into());
        args.extend([
            "-p".to_string(),
            "tsconfig.json".to_string(),
            "--outDir".to_string(),
            "${output_dir}".to_string(),
        ]);
    } else {
        summary.push("no tsconfig.json; compiler options are written into the manifest".into());
        args.extend([
            "--outDir".to_string(),
            "${output_dir}".to_string(),
            "--module".to_string(),
            "es2022".to_string(),
            "--target".to_string(),
            "es2022".to_string(),
            "--moduleResolution".to_string(),
            "bundler".to_string(),
            "${in}".to_string(),
        ]);
    }
    summary.push("`tsc` must be on PATH; check with `frost doctor`".into());

    let mut inputs = sources.to_vec();
    if root.join("tsconfig.json").is_file() {
        inputs.push("tsconfig.json".to_string());
        inputs.sort();
    }
    let manifest = format!(
        "# Generated by `frost init` after detecting TypeScript sources.\n\
         # Next: frost build\n\
         # TODO: review the compiler options and Frost-owned output directory.\n\
         [workspace]\ndefault_targets = [\"{name}\"]\n\n\
         [toolchain.tools]\ntsc = \"tsc\"\n\n\
         [target.{name}]\nkind = \"command\"\ntool = \"tsc\"\n\
         args = {}\ninputs = {}\noutput_dirs = [{output_dir:?}]\nsandbox = false\n",
        toml_array(&args),
        toml_array(&inputs),
    );
    Ok(Scaffold { manifest, summary })
}

fn scaffold_python(root: &Path, sources: &[String]) -> Result<Scaffold> {
    let pyproject = std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default();
    let distribution = pyproject_field(&pyproject, "name").unwrap_or_else(|| workspace_name(root));
    let version = pyproject_field(&pyproject, "version").unwrap_or_else(|| "0.1.0".to_string());
    if !version
        .split('.')
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        bail!(
            "pyproject.toml version {version:?} is not a normalized numeric release, which \
             `frost pack-wheel` requires for a standards-compliant wheel filename. set a \
             numeric version, or declare the packaging step as its own command target"
        );
    }

    // The wheel installs the contents of its input root into purelib, so the
    // root must be the directory that holds the importable package.
    let package_root = if root.join("src").is_dir() && sources.iter().any(|s| s.starts_with("src/"))
    {
        "src".to_string()
    } else {
        match sources
            .iter()
            .find(|path| path.ends_with("__init__.py"))
            .and_then(|path| path.rsplit_once('/'))
            .and_then(|(dir, _)| dir.rsplit_once('/').map(|(parent, _)| parent.to_string()))
        {
            Some(parent) => parent,
            None => ".".to_string(),
        }
    };
    let inputs: Vec<String> = sources
        .iter()
        .filter(|path| package_root == "." || path.starts_with(&format!("{package_root}/")))
        .cloned()
        .collect();
    if inputs.is_empty() {
        bail!(
            "no Python sources under the detected package root {package_root:?}; declare the \
             packaging step as its own command target"
        );
    }

    let normalized = distribution
        .to_ascii_lowercase()
        .replace(['-', '.'], "_")
        .replace(' ', "_");
    let output = format!(".frost/out/${{config}}/{normalized}-{version}-py3-none-any.whl");
    let summary = vec![
        format!("{} Python source file(s)", inputs.len()),
        format!("distribution {distribution} {version}, packed from {package_root}/"),
        "a deterministic wheel is the artifact; the interpreter and installer stay yours".into(),
    ];
    let manifest = format!(
        "# Generated by `frost init` after detecting a pure-Python source tree.\n\
         # Next: frost build\n\
         # TODO: review the inferred distribution, version and package root.\n\
         [workspace]\ndefault_targets = [\"{normalized}\"]\n\n\
         [toolchain.tools]\nfrost = \"frost\"\n\n\
         # `frost pack-wheel` writes a deterministic, standards-compliant pure-Python\n\
         # wheel: no interpreter runs, so the action is reproducible by construction.\n\
         [target.{normalized}]\nkind = \"command\"\ntool = \"frost\"\n\
         args = [\"pack-wheel\", \"--input\", {package_root:?}, \"--distribution\", \
         {distribution:?}, \"--version\", {version:?}, \"--output\", \"${{out}}\"]\n\
         inputs = {}\noutputs = {}\nsandbox = false\n",
        toml_array(&inputs),
        toml_array(std::slice::from_ref(&output)),
    );
    Ok(Scaffold { manifest, summary })
}

fn workspace_name(root: &Path) -> String {
    root.file_name()
        .and_then(|name| name.to_str())
        .map(sanitize_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "app".to_string())
}

/// Textual declaration probe shared by the non-native scaffolds. Comment lines
/// are skipped; anything subtler belongs in the file the author reads.
fn contains_declaration(path: &Path, needle: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with("//") && !line.starts_with('#') && !line.starts_with('*'))
        .any(|line| line.contains(needle))
}

/// First `key = "value"` of the `[project]` table. Deliberately not a full TOML
/// parse: a miss falls back to a default the summary prints.
fn pyproject_field(text: &str, key: &str) -> Option<String> {
    let mut in_project = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_project = line == "[project]";
            continue;
        }
        if !in_project {
            continue;
        }
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(value) = rest.trim_start().strip_prefix('=') {
                let value = value.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

impl ScaffoldFiles {
    fn walk(
        &mut self,
        root: &Path,
        dir: &Path,
        depth: usize,
        only: Option<ScaffoldLanguage>,
    ) -> Result<()> {
        if depth > 8 {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.')
                || matches!(
                    name.as_ref(),
                    "target"
                        | "build"
                        | "node_modules"
                        | "dist"
                        | "vendor"
                        | "venv"
                        | "__pycache__"
                        | "site-packages"
                )
            {
                continue;
            }
            let ty = entry.file_type()?;
            let path = entry.path();
            if ty.is_dir() {
                self.walk(root, &path, depth + 1, only)?;
            } else if ty.is_file() {
                let language = match path.extension().and_then(|e| e.to_str()) {
                    Some("c" | "cc" | "cpp" | "cxx" | "C" | "c++") => {
                        Some(ScaffoldLanguage::Native)
                    }
                    Some("java") => Some(ScaffoldLanguage::Java),
                    Some("rs") => Some(ScaffoldLanguage::Rust),
                    Some("go") => Some(ScaffoldLanguage::Go),
                    Some("ts" | "tsx") => Some(ScaffoldLanguage::TypeScript),
                    Some("py") => Some(ScaffoldLanguage::Python),
                    _ => None,
                };
                let relative = || {
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                };
                if let Some(language) =
                    language.filter(|lang| only.is_none_or(|selected| selected == *lang))
                {
                    self.sources.entry(language).or_default().push(relative());
                }
                if BAZEL_MARKERS.contains(&name.as_ref())
                    || JAVA_PROJECT_MARKERS.contains(&name.as_ref())
                    || matches!(
                        name.as_ref(),
                        "build.ninja"
                            | "Cargo.toml"
                            | "build.rs"
                            | "go.mod"
                            | "package.json"
                            | "pyproject.toml"
                    )
                {
                    self.markers.push(relative());
                }
            }
        }
        Ok(())
    }
}

fn java_main_class(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let has_main = text.lines().map(str::trim).any(|line| {
        !line.starts_with("//")
            && (line.contains("static void main(") || line.contains("static void main ("))
    });
    if !has_main {
        return None;
    }
    let class = path.file_stem()?.to_str()?;
    let package = text.lines().map(str::trim).find_map(|line| {
        let package = line.strip_prefix("package ")?.strip_suffix(';')?.trim();
        (!package.is_empty()
            && package
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._$".contains(character)))
        .then_some(package)
    });
    Some(match package {
        Some(package) => format!("{package}.{class}"),
        None => class.to_string(),
    })
}

/// Whether a file looks like it defines `main`. A scaffold is allowed to be
/// wrong here — the author reads the file it wrote — so this stays a textual
/// check rather than pulling in a parser.
fn defines_main(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with("//") && !line.starts_with('*'))
        .any(|line| line.contains("main(") && (line.contains("int ") || line.starts_with("main(")))
}

fn sanitize_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    name.trim_matches('-').to_string()
}

fn toml_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|v| format!("{v:?}")).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {

    #[test]
    fn suggestions_prefer_the_package_the_author_already_named() {
        let known = [
            "//apps/cli:cli",
            "//apps/cli:clip",
            "//core:core",
            "//core:core_test",
        ];

        // The package is already right, so the near name in it comes first.
        let hints = suggestions("//apps/cli:cl", known, 3);
        assert_eq!(hints.first(), Some(&"//apps/cli:cli"));

        // Comparing whole labels would rank by prefix length instead of by the
        // part that was actually mistyped, which is the bug this avoids.
        let hints = suggestions("//core:cor", known, 3);
        assert_eq!(hints.first(), Some(&"//core:core"));

        // The package only breaks ties. Both of these are one edit from the
        // typed name, so the one in the package already named wins -- and
        // dropping the package term entirely would sort them alphabetically
        // and pick the other.
        let tie = ["//apps/cli:clx", "//core:clx"];
        assert_eq!(
            suggestions("//core:cli", tie, 3).first(),
            Some(&"//core:clx")
        );

        // But an exact name elsewhere beats a distant name here: someone who
        // writes //core:cli when //apps/cli:cli exists got the location wrong,
        // not the thing.
        let split = ["//apps/cli:cli", "//core:cty"];
        assert_eq!(
            suggestions("//core:cli", split, 3).first(),
            Some(&"//apps/cli:cli")
        );

        // A bare name in a single-manifest workspace behaves as it always did.
        assert_eq!(suggestions("parsel", ["parser", "walker"], 3), ["parser"]);

        // Nothing similar suggests nothing. A wrong suggestion is worse than
        // none, because it sends the reader somewhere confidently.
        assert!(suggestions("zzzzzzzz", ["parser", "walker"], 3).is_empty());

        // At most `limit`, best first.
        let hints = suggestions("parse", ["parser", "parsex", "parsed", "parseq"], 2);
        assert_eq!(hints.len(), 2);
    }

    #[test]
    fn an_unknown_key_is_told_which_key_was_meant() {
        // serde names all twenty-three accepted keys, which buries the one
        // that matters.
        let error = Manifest::parse_str(
            r#"
            [target.app]
            kind = "cc_binary"
            src = ["main.c"]
            "#,
        )
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("unknown field `src`"), "{text}");
        assert!(text.contains("did you mean `srcs`?"), "{text}");
    }

    #[test]
    fn a_key_that_resembles_nothing_gets_no_invented_suggestion() {
        let error = Manifest::parse_str(
            r#"
            [target.app]
            kind = "cc_binary"
            srcs = ["main.c"]
            quantumflux = 1
            "#,
        )
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("unknown field `quantumflux`"), "{text}");
        assert!(!text.contains("did you mean"), "{text}");
    }

    #[test]
    fn a_broken_manifest_says_where_it_broke() {
        // Line, column, the offending line and a caret. The span comes from
        // `toml`, so this notices a dependency bump that takes it away; the
        // rendering is ours, because `frost lsp` needs the position as a range
        // rather than as a sentence, and `path:line:column:` is what an editor
        // and a terminal both already know how to read.
        let error = Manifest::parse_str("[target.app\nkind = \"cc_binary\"\n").unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("frost.toml:1:12:"), "{text}");
        assert!(text.contains("[target.app"), "{text}");
        assert!(text.contains('^'), "{text}");
    }

    use super::*;

    const OK: &str = r#"
        [workspace]
        default_targets = ["app"]

        [toolchain]
        cc = "gcc"
        cflags = ["-O2"]

        [target.util]
        kind = "cc_library"
        srcs = ["src/util.c"]
        includes = ["include"]

        [target.app]
        kind = "cc_binary"
        srcs = ["src/main.c"]
        deps = ["util"]

        [target.gen]
        kind = "genrule"
        cmd = "sh gen.sh ${out}"
        inputs = ["gen.sh"]
        outputs = ["gen/config.h"]
    "#;

    #[test]
    fn parses_valid_manifest() {
        let m = Manifest::parse_str(OK).unwrap();
        assert_eq!(m.default_targets, vec!["app"]);
        assert_eq!(m.toolchain.cc, "gcc");
        assert_eq!(m.targets.len(), 3);
        assert_eq!(m.targets["app"].deps, vec!["util"]);
    }

    #[test]
    fn parses_and_validates_scheduler_resources() {
        let manifest = Manifest::parse_str(
            r#"
            [target.heavy]
            kind = "genrule"
            cmd = "true"
            outputs = ["heavy.out"]
            resources = { cpu = 3, ram_mb = 4096, exclusive = true }
            "#,
        )
        .unwrap();
        assert_eq!(
            manifest.targets["heavy"].resources,
            ActionResources {
                cpu: 3,
                ram_mb: 4096,
                exclusive: true,
            }
        );

        let error = Manifest::parse_str(
            r#"
            [target.impossible]
            kind = "genrule"
            cmd = "true"
            outputs = ["out"]
            resources = { cpu = 0 }
            "#,
        )
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("resources.cpu must be at least 1"),
            "{error}"
        );
    }

    #[test]
    fn rejects_unknown_dep() {
        let text = r#"
            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
            deps = ["nope"]
        "#;
        let err = Manifest::parse_str(text).unwrap_err().to_string();
        assert!(err.contains("unknown dep"), "{err}");
    }

    #[test]
    fn rejects_self_dep() {
        let text = r#"
            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
            deps = ["app"]
        "#;
        let err = Manifest::parse_str(text).unwrap_err().to_string();
        assert!(err.contains("depends on itself"), "{err}");
    }

    #[test]
    fn rejects_absolute_src() {
        let text = r#"
            [target.app]
            kind = "cc_binary"
            srcs = ["/etc/passwd"]
        "#;
        assert!(Manifest::parse_str(text).is_err());
    }

    #[test]
    fn rejects_genrule_without_outputs() {
        let text = r#"
            [target.g]
            kind = "genrule"
            cmd = "true"
        "#;
        assert!(Manifest::parse_str(text).is_err());
    }

    #[test]
    fn command_targets_require_config_isolation_and_named_tools() {
        let valid = r#"
            [toolchain.tools]
            javac = "javac"

            [platform.device.tools]
            javac = "device-javac"

            [target.java]
            kind = "command"
            tool = "javac"
            args = ["-d", "${out_dir}", "${in}"]
            inputs = ["src/Hello.java"]
            outputs = [".frost/out/${config}/java/Hello.class"]
            env = { RELEASE = "1" }
            pass_env = ["JAVA_HOME"]
            clean_dirs = [".frost/tmp/${config}/java"]
            preserve_outputs = true
            steps = [{ tool = "javac", args = ["--version"] }]
            sandbox = false
        "#;
        let manifest = Manifest::parse_str(valid).unwrap();
        let target = &manifest.targets["java"];
        assert_eq!(target.kind, TargetKind::Command);
        assert_eq!(target.tool.as_deref(), Some("javac"));
        assert_eq!(target.pass_env, vec!["JAVA_HOME"]);
        assert_eq!(target.steps[0].tool, "javac");
        assert_eq!(target.clean_dirs, vec![".frost/tmp/${config}/java"]);
        assert!(target.preserve_outputs);
        assert_eq!(manifest.toolchain.tools["javac"], "javac");
        assert_eq!(
            manifest.toolchain_for("device").unwrap().tools["javac"],
            "device-javac"
        );

        for invalid in [
            valid.replace("${config}/", ""),
            valid.replace("tool = \"javac\"", ""),
            valid.replace("pass_env = [\"JAVA_HOME\"]", "pass_env = [\"BAD=NAME\"]"),
            valid.replace(
                "clean_dirs = [\".frost/tmp/${config}/java\"]",
                "clean_dirs = [\".frost/tmp/java\"]",
            ),
        ] {
            assert!(
                Manifest::parse_str(&invalid).is_err(),
                "invalid command target was accepted:\n{invalid}"
            );
        }
    }

    #[test]
    fn depfile_format_selects_where_the_dependency_report_comes_from() {
        let manifest = |extra: &str| {
            format!(
                r#"
                [toolchain.tools]
                cl = "cl.exe"

                [target.obj]
                kind = "command"
                tool = "cl"
                args = ["/c", "${{in}}"]
                inputs = ["src/main.c"]
                outputs = [".frost/out/${{config}}/main.obj"]
                {extra}
                "#
            )
        };
        let make = Manifest::parse_str(&manifest(
            "depfile = \".frost/out/${config}/main.d\"\ndepfile_format = \"make\"",
        ))
        .unwrap();
        assert_eq!(
            make.targets["obj"].depfile_format,
            crate::depfile::Format::Make
        );

        // MSVC writes its includes to stdout, so this format takes no path.
        let showincludes =
            Manifest::parse_str(&manifest("depfile_format = \"showincludes\"")).unwrap();
        assert_eq!(
            showincludes.targets["obj"].depfile_format,
            crate::depfile::Format::ShowIncludes
        );
        assert!(showincludes.targets["obj"].depfile.is_none());

        for invalid in [
            "depfile_format = \"clang-scan-deps\"",
            "depfile_format = \"showincludes\"\ndepfile = \".frost/out/${config}/main.d\"",
            "depfile_format = \"lines\"",
        ] {
            assert!(
                Manifest::parse_str(&manifest(invalid)).is_err(),
                "invalid depfile_format was accepted: {invalid}"
            );
        }
    }

    #[test]
    fn command_targets_may_own_output_directories_instead_of_naming_files() {
        // A bundler names its outputs after their content, so the file list
        // cannot be written down in advance. Declaring the directory is the
        // only honest description of what the action produces.
        let valid = r#"
            [toolchain.tools]
            npm = "npm"

            [target.web]
            kind = "command"
            tool = "npm"
            args = ["run", "build"]
            inputs = ["src/**/*.ts", "package.json"]
            output_dirs = ["dist/${config}"]
        "#;
        let manifest = Manifest::parse_str(valid).unwrap();
        let target = &manifest.targets["web"];
        assert!(target.outputs.is_empty(), "no file needs to be named");
        assert_eq!(target.output_dirs, vec!["dist/${config}"]);

        for invalid in [
            // Without ${config} two configurations would publish into one tree.
            valid.replace("dist/${config}", "dist"),
            // Ownership of the same bytes must not be claimed twice.
            valid.replace(
                "output_dirs = [\"dist/${config}\"]",
                "output_dirs = [\"dist/${config}\", \"dist/${config}/assets\"]",
            ),
            format!("{valid}\noutputs = [\"dist/${{config}}/index.html\"]"),
            valid.replace(
                "output_dirs = [\"dist/${config}\"]",
                "output_dirs = [\"dist/${config}\"]\nclean_dirs = [\"dist/${config}/tmp\"]",
            ),
            // Only command targets own directories.
            valid.replace("kind = \"command\"", "kind = \"genrule\"") + "\ncmd = \"true\"\n",
        ] {
            assert!(
                Manifest::parse_str(&invalid).is_err(),
                "invalid output_dirs target was accepted:\n{invalid}"
            );
        }
    }

    #[test]
    fn tests_accept_exactly_one_shell_or_direct_argv_contract() {
        let direct = Manifest::parse_str(
            r#"
            [toolchain.tools]
            pytest = "python3"

            [target.unit]
            kind = "test"
            tool = "pytest"
            args = ["-m", "pytest", "tests/unit.py"]
            inputs = ["src/**/*.py", "tests/unit.py"]
            env = { PYTHONHASHSEED = "0" }
            pass_env = ["PYTHONPATH"]
            sandbox = false
            "#,
        )
        .unwrap();
        assert_eq!(direct.targets["unit"].tool.as_deref(), Some("pytest"));
        assert_eq!(direct.targets["unit"].pass_env, ["PYTHONPATH"]);

        for invalid in [
            "[target.t]\nkind='test'\n",
            "[target.t]\nkind='test'\ncmd='true'\ntool='runner'\n",
            "[target.t]\nkind='test'\ntool='runner'\noutputs=['out']\n",
            "[target.t]\nkind='test'\ntool='runner'\nsteps=[{tool='runner',args=[]}]\n",
        ] {
            assert!(
                Manifest::parse_str(invalid).is_err(),
                "invalid test target was accepted: {invalid}"
            );
        }
    }

    #[test]
    fn rejects_unknown_field() {
        let text = r#"
            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
            cost_ms = 30
        "#;
        assert!(Manifest::parse_str(text).is_err());
    }

    #[test]
    fn parses_kofun_binary_and_rejects_unsupported_shapes() {
        let text = r#"
            [toolchain]
            kofunc = "tools/kofun"

            [target.app]
            kind = "kofun_binary"
            srcs = ["src/main.kofun"]
        "#;
        let manifest = Manifest::parse_str(text).unwrap();
        assert_eq!(manifest.toolchain.kofunc.as_deref(), Some("tools/kofun"));
        assert_eq!(manifest.targets["app"].kind, TargetKind::KofunBinary);
        assert_eq!(manifest.default_targets, vec!["app"]);

        for invalid in [
            "[target.app]\nkind='kofun_binary'\nsrcs=[]\n",
            "[target.app]\nkind='kofun_binary'\nsrcs=['a.kofun','b.kofun']\n",
            "[target.app]\nkind='kofun_binary'\nsrcs=['main.kf']\n",
            "[target.app]\nkind='kofun_binary'\nsrcs=['main.kofun']\ncflags=['-O2']\n",
        ] {
            assert!(
                Manifest::parse_str(invalid).is_err(),
                "invalid Kofun target was accepted: {invalid}"
            );
        }
    }

    #[test]
    fn platform_overlay_resolves_toolchain() {
        let text = r#"
            [toolchain]
            cc = "gcc"
            cxx = "g++"
            kofunc = "host-kofun"
            cflags = ["-O2"]

            [platform.aarch64]
            cc = "aarch64-linux-gnu-gcc"
            kofunc = "aarch64-kofun"
            sysroot = "sysroots/aarch64"
            cflags = ["-mcpu=cortex-a53"]
            ldflags = ["-static"]

            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
        "#;
        let m = Manifest::parse_str(text).unwrap();

        let host = m.toolchain_for(HOST_PLATFORM).unwrap();
        assert_eq!(host.cc, "gcc");
        assert_eq!(host.kofunc.as_deref(), Some("host-kofun"));
        assert_eq!(host.cflags, vec!["-O2"]);
        assert_eq!(host.arflags, default_arflags());

        let cross = m.toolchain_for("aarch64").unwrap();
        assert_eq!(cross.cc, "aarch64-linux-gnu-gcc");
        assert_eq!(cross.kofunc.as_deref(), Some("aarch64-kofun"));
        assert_eq!(cross.cxx, "g++", "unset drivers inherit the root toolchain");
        assert_eq!(
            cross.cflags,
            vec!["-O2", "--sysroot=sysroots/aarch64", "-mcpu=cortex-a53"]
        );
        assert_eq!(cross.ldflags, vec!["--sysroot=sysroots/aarch64", "-static"]);
    }

    #[test]
    fn unknown_platform_errors_with_candidates() {
        let m = Manifest::parse_str(
            r#"
            [platform.rv64]
            cc = "riscv64-elf-gcc"

            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
            "#,
        )
        .unwrap();
        let err = m.toolchain_for("nope").unwrap_err().to_string();
        assert!(err.contains("unknown platform"), "{err}");
        assert!(err.contains("rv64"), "{err}");
    }

    #[test]
    fn suggests_only_genuinely_close_names() {
        assert_eq!(closest("relase", ["debug", "release"]), Some("release"));
        assert_eq!(closest("aarch65", ["aarch64", "riscv"]), Some("aarch64"));
        assert_eq!(closest("ap", ["app", "lib"]), Some("app"));
        // A short name that resembles nothing gets no suggestion: a wrong
        // hint sends the reader down the wrong path.
        assert_eq!(closest("zzz", ["debug", "release"]), None);
        assert_eq!(closest("windows", ["aarch64"]), None);
        assert_eq!(closest("anything", []), None);
    }

    #[test]
    fn rejects_reserved_host_platform() {
        let text = r#"
            [platform.host]
            cc = "gcc"

            [target.app]
            kind = "cc_binary"
            srcs = ["a.c"]
        "#;
        let err = Manifest::parse_str(text).unwrap_err().to_string();
        assert!(err.contains("reserved"), "{err}");
    }

    #[test]
    fn default_targets_fall_back_to_binaries() {
        let text = r#"
            [target.lib]
            kind = "cc_library"
            srcs = ["l.c"]

            [target.tool]
            kind = "cc_binary"
            srcs = ["t.c"]
        "#;
        let m = Manifest::parse_str(text).unwrap();
        assert_eq!(m.default_targets, vec!["tool"]);
    }

    #[test]
    fn java_scaffold_is_a_parseable_deterministic_jar_pipeline() {
        let root =
            std::env::temp_dir().join(format!("frost-core-java-scaffold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/main/java/com/example")).unwrap();
        std::fs::write(
            root.join("src/main/java/com/example/App.java"),
            "package com.example;\n\
             public final class App {\n\
               public static void main(String[] args) {\n\
                 System.out.println(\"java-init-ok\");\n\
               }\n\
             }\n",
        )
        .unwrap();

        let scaffold = scaffold(&root).unwrap();
        assert!(
            scaffold
                .summary
                .iter()
                .any(|line| line == "entry point: com.example.App"),
            "{:?}",
            scaffold.summary
        );
        let manifest = Manifest::parse_str(&scaffold.manifest).unwrap();
        let target_name = root.file_name().unwrap().to_str().unwrap();
        let target = &manifest.targets[target_name];
        assert_eq!(target.kind, TargetKind::Command);
        assert_eq!(target.tool.as_deref(), Some("javac"));
        assert_eq!(
            target.outputs,
            [format!(".frost/out/${{config}}/{target_name}.jar")]
        );
        assert_eq!(target.steps.len(), 1);
        assert_eq!(target.steps[0].tool, "frost");
        assert_eq!(
            target.steps[0].args,
            [
                "pack-jar",
                "--input",
                "${clean_dir}",
                "--output",
                "${out}",
                "--main-class",
                "com.example.App",
            ]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mixed_native_and_java_scaffold_requires_an_explicit_language() {
        let root =
            std::env::temp_dir().join(format!("frost-core-mixed-scaffold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.c"), "int main(void) { return 0; }\n").unwrap();
        std::fs::write(
            root.join("src/App.java"),
            "public final class App { public static void main(String[] args) {} }\n",
        )
        .unwrap();

        let error = scaffold(&root).unwrap_err().to_string();
        assert!(error.contains("--language native"), "{error}");
        assert!(error.contains("--language java"), "{error}");
        let explicit = scaffold_for(&root, ScaffoldLanguage::Java).unwrap();
        assert!(explicit.manifest.contains("inputs = [\"src/App.java\"]"));
        assert!(!explicit.manifest.contains("src/main.c"));
        Manifest::parse_str(&explicit.manifest).unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn java_scaffold_does_not_silently_bypass_gradle_or_maven() {
        for marker in ["pom.xml", "build.gradle.kts"] {
            let root = std::env::temp_dir().join(format!(
                "frost-core-java-project-scaffold-{}-{}",
                marker.replace('.', "-"),
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("src/main/java")).unwrap();
            std::fs::write(
                root.join("src/main/java/App.java"),
                "public final class App { public static void main(String[] args) {} }\n",
            )
            .unwrap();
            std::fs::write(root.join(marker), "project configuration\n").unwrap();

            let error = scaffold(&root).unwrap_err().to_string();
            assert!(error.contains(marker), "{error}");
            assert!(error.contains("kind = \"command\""), "{error}");
            let explicit = scaffold_for(&root, ScaffoldLanguage::Java).unwrap();
            Manifest::parse_str(&explicit.manifest).unwrap();

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    fn scaffold_fixture(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "frost-core-scaffold-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        root
    }

    #[test]
    fn rust_scaffold_drives_rustc_directly_and_declares_every_module() {
        let root = scaffold_fixture("rust");
        std::fs::write(
            root.join("src/main.rs"),
            "mod helper;\nfn main() { println!(\"{}\", helper::value()); }\n",
        )
        .unwrap();
        std::fs::write(root.join("src/helper.rs"), "pub fn value() -> i32 { 42 }\n").unwrap();

        let scaffold = scaffold(&root).unwrap();
        assert!(
            scaffold
                .summary
                .iter()
                .any(|line| line == "entry point: src/main.rs"),
            "{:?}",
            scaffold.summary
        );
        let manifest = Manifest::parse_str(&scaffold.manifest).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        let target = &manifest.targets[name];
        assert_eq!(target.kind, TargetKind::Command);
        assert_eq!(target.tool.as_deref(), Some("rustc"));
        assert_eq!(
            target.args,
            ["--edition", "2021", "src/main.rs", "-o", "${out}"]
        );
        // A module the crate root pulls in must invalidate the action even
        // though rustc, not Frost, decides that it is read.
        assert_eq!(target.inputs, ["src/helper.rs", "src/main.rs"]);
        assert_eq!(
            target.outputs,
            [format!(
                ".frost/out/${{config}}/{name}{}",
                std::env::consts::EXE_SUFFIX
            )]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cargo_only_settings_point_both_init_modes_to_cargo() {
        let root = scaffold_fixture("cargo-owned-settings");
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        for settings in [
            "edition.workspace = true",
            "build = \"generate.rs\"",
            "[workspace]",
            "[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"",
            "[features]\ndefault = [\"extra\"]\nextra = []",
        ] {
            std::fs::write(
                root.join("Cargo.toml"),
                format!("[package]\nname = \"hello\"\nversion = \"0.1.0\"\n{settings}\n"),
            )
            .unwrap();
            for result in [scaffold(&root), scaffold_for(&root, ScaffoldLanguage::Rust)] {
                assert!(
                    format!("{:#}", result.unwrap_err()).contains("cargo build"),
                    "{settings}"
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_scaffold_refuses_a_library_only_crate() {
        let root = scaffold_fixture("rust-lib");
        std::fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n").unwrap();

        let error = scaffold(&root).unwrap_err().to_string();
        assert!(error.contains("no `fn main`"), "{error}");
        assert!(error.contains("kind = \"command\""), "{error}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn go_scaffold_uses_package_mode_only_when_a_module_exists() {
        let root = scaffold_fixture("go");
        std::fs::write(
            root.join("src/main.go"),
            "package main\nimport \"fmt\"\nfunc main() { fmt.Println(\"go\") }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/support.go"),
            "package main\nfunc support() int { return 1 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/main_test.go"),
            "package main\nimport \"testing\"\nfunc TestX(t *testing.T) {}\n",
        )
        .unwrap();

        // No module: `go build` only accepts the file list of that package,
        // and test files are not part of the binary.
        let file_mode = scaffold(&root).unwrap();
        let manifest = Manifest::parse_str(&file_mode.manifest).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        let target = &manifest.targets[name];
        assert_eq!(
            target.args,
            ["build", "-o", "${out}", "src/main.go", "src/support.go"]
        );
        assert!(!target
            .inputs
            .iter()
            .any(|input| input.ends_with("_test.go")));

        std::fs::write(root.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let package_mode = scaffold(&root).unwrap();
        let manifest = Manifest::parse_str(&package_mode.manifest).unwrap();
        assert_eq!(
            manifest.targets[name].args,
            ["build", "-o", "${out}", "./src"]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn typescript_scaffold_owns_the_output_directory() {
        let root = scaffold_fixture("typescript");
        std::fs::write(root.join("src/index.ts"), "export const x: number = 1;\n").unwrap();

        // tsc names its outputs after the module graph, so the directory is
        // the only honest declaration.
        let plain = scaffold(&root).unwrap();
        let manifest = Manifest::parse_str(&plain.manifest).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        let target = &manifest.targets[name];
        assert_eq!(target.tool.as_deref(), Some("tsc"));
        assert_eq!(target.output_dirs, ["dist/${config}"]);
        assert!(target.outputs.is_empty());
        assert!(target.args.contains(&"${output_dir}".to_string()));

        std::fs::write(root.join("tsconfig.json"), "{\"compilerOptions\": {}}\n").unwrap();
        let configured = scaffold(&root).unwrap();
        let manifest = Manifest::parse_str(&configured.manifest).unwrap();
        let target = &manifest.targets[name];
        assert_eq!(
            target.args,
            ["-p", "tsconfig.json", "--outDir", "${output_dir}"]
        );
        // The config decides what is compiled, so it is an input too.
        assert!(target.inputs.contains(&"tsconfig.json".to_string()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn python_scaffold_packs_a_normalized_deterministic_wheel() {
        let root = scaffold_fixture("python");
        std::fs::create_dir_all(root.join("src/demo_pkg")).unwrap();
        std::fs::write(
            root.join("src/demo_pkg/__init__.py"),
            "def message():\n    return 'ok'\n",
        )
        .unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[project]\nname = \"Demo.Pkg-name\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();

        let scaffold = scaffold(&root).unwrap();
        let manifest = Manifest::parse_str(&scaffold.manifest).unwrap();
        let target = &manifest.targets["demo_pkg_name"];
        assert_eq!(target.tool.as_deref(), Some("frost"));
        assert_eq!(
            target.outputs,
            ["".to_owned() + ".frost/out/${config}/demo_pkg_name-1.2.3-py3-none-any.whl"]
        );
        assert!(target.args.contains(&"pack-wheel".to_string()));
        assert!(target.args.contains(&"Demo.Pkg-name".to_string()));
        assert_eq!(target.inputs, ["src/demo_pkg/__init__.py"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn python_scaffold_refuses_a_version_no_wheel_filename_can_carry() {
        let root = scaffold_fixture("python-version");
        std::fs::create_dir_all(root.join("src/demo")).unwrap();
        std::fs::write(root.join("src/demo/__init__.py"), "x = 1\n").unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[project]\nname = \"demo\"\nversion = \"1.0.0b1\"\n",
        )
        .unwrap();

        let error = scaffold(&root).unwrap_err().to_string();
        assert!(
            error.contains("not a normalized numeric release"),
            "{error}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_detection_refuses_what_a_package_manager_already_owns() {
        // Each case: the marker file, its content, the language that stays
        // available as a deliberate override, and a phrase the message owes
        // the reader.
        let cases: [(&str, &str, &str, ScaffoldLanguage, &str); 6] = [
            (
                "bazel",
                "MODULE.bazel",
                "module(name = \"x\")\n",
                ScaffoldLanguage::Native,
                "frost import-bazel --dry-run",
            ),
            (
                "ninja",
                "build.ninja",
                "rule cc\n  command = cc -c $in -o $out\n",
                ScaffoldLanguage::Native,
                "frost import-ninja build.ninja",
            ),
            (
                "cargo",
                "Cargo.toml",
                "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
                ScaffoldLanguage::Rust,
                "Cargo already owns this build",
            ),
            (
                "gomod",
                "go.mod",
                "module x\n\ngo 1.22\n\nrequire github.com/x/y v1.0.0\n",
                ScaffoldLanguage::Go,
                "declares module requirements",
            ),
            (
                "npm",
                "package.json",
                "{\n  \"name\": \"x\",\n  \"dependencies\": { \"left-pad\": \"1.0.0\" }\n}\n",
                ScaffoldLanguage::TypeScript,
                "frost import-npm",
            ),
            (
                "pep621",
                "pyproject.toml",
                "[project]\nname = \"demo\"\nversion = \"1.0.0\"\ndependencies = [\"requests\"]\n",
                ScaffoldLanguage::Python,
                "does not resolve or vendor an environment",
            ),
        ];

        for (label, marker, content, language, expected) in cases {
            let root = scaffold_fixture(label);
            match language {
                ScaffoldLanguage::Native => {
                    std::fs::write(root.join("src/main.c"), "int main(void) { return 0; }\n")
                        .unwrap()
                }
                ScaffoldLanguage::Rust => {
                    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap()
                }
                ScaffoldLanguage::Go => {
                    std::fs::write(root.join("src/main.go"), "package main\nfunc main() {}\n")
                        .unwrap()
                }
                ScaffoldLanguage::TypeScript => {
                    std::fs::write(root.join("src/index.ts"), "export const x = 1;\n").unwrap()
                }
                ScaffoldLanguage::Python => {
                    std::fs::create_dir_all(root.join("src/demo")).unwrap();
                    std::fs::write(root.join("src/demo/__init__.py"), "x = 1\n").unwrap();
                }
                other => panic!("unexpected language {other:?}"),
            }
            std::fs::write(root.join(marker), content).unwrap();

            let error = scaffold(&root).unwrap_err().to_string();
            assert!(error.contains(expected), "{label}: {error}");
            assert!(error.contains(marker), "{label}: {error}");
            if language == ScaffoldLanguage::Rust {
                let explicit = scaffold_for(&root, language).unwrap_err().to_string();
                assert!(explicit.contains("cargo build"), "{explicit}");
                std::fs::remove_dir_all(&root).unwrap();
                continue;
            }
            assert!(
                error.contains(&format!("--language {}", language.as_str())),
                "{label}: {error}"
            );

            // The override still works: refusing is about guessing, not ability.
            let explicit = scaffold_for(&root, language).unwrap();
            Manifest::parse_str(&explicit.manifest).unwrap();

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn target_keys_is_what_the_parser_accepts() {
        // `TARGET_KEYS` is written down, and a written-down list of someone
        // else's fields goes stale silently. It did: `platform` arrived on
        // `RawTarget` and the list did not notice, because the only thing
        // comparing it to anything compared it to another written-down list.
        //
        // serde names every accepted field when it rejects one, so the parser
        // can be asked directly.
        let error = Manifest::parse_str(
            "[target.app]\nkind = \"cc_binary\"\nsrcs = [\"a.c\"]\nzzz_not_a_key = 1\n",
        )
        .unwrap_err();
        let text = format!("{error:#}");
        let (_, listed) = text
            .split_once("expected one of ")
            .expect("serde lists the fields it accepts");
        let mut accepted: Vec<&str> = listed
            .split(',')
            .map(|item| {
                item.trim()
                    .trim_matches(|c: char| c == '`' || c.is_whitespace())
            })
            .filter(|item| !item.is_empty())
            .collect();
        accepted.sort_unstable();
        let mut declared: Vec<&str> = TARGET_KEYS.to_vec();
        declared.sort_unstable();
        assert_eq!(declared, accepted);
    }

    /// Every key the loader accepts in the table a probe manifest puts
    /// `zzz_probe` into, read from serde's own rejection message.
    ///
    /// The same technique as `target_keys_is_what_the_parser_accepts`, applied
    /// to every table: the parser is the only list that cannot go stale.
    fn accepted_keys(probe: &str) -> std::collections::BTreeSet<String> {
        let error = Manifest::parse_str(probe).expect_err(probe);
        let text = format!("{error:#}");
        let (_, listed) = text
            .split_once("`zzz_probe`")
            .and_then(|(_, rest)| rest.split_once("expected "))
            .unwrap_or_else(|| {
                panic!("serde did not list the accepted keys for {probe:?}: {text}")
            });
        let listed = listed.lines().next().unwrap_or_default();
        let listed = listed.split("did you mean").next().unwrap_or_default();
        // "expected one of `a`, `b`", "expected `a` or `b`" and "expected
        // `a`" are serde's three spellings; the names are what sits between
        // backticks in each.
        let keys: std::collections::BTreeSet<String> = listed
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect();
        assert!(!keys.is_empty(), "no keys listed for {probe:?}: {text}");
        keys
    }

    #[test]
    fn the_manifest_reference_documents_exactly_the_accepted_keys() {
        // docs/guide/reference/manifest.md promises to be the complete key
        // list. A key added to a `Raw*` struct without a row there, or a row
        // left behind after a key is removed, fails here — so the reference is
        // generated in the only sense that matters: it cannot disagree with
        // the loader and still pass.
        let probes: [(&str, &str); 12] = [
            ("root", "zzz_probe = 1\n"),
            ("workspace", "[workspace]\nzzz_probe = 1\n"),
            ("toolchain", "[toolchain]\nzzz_probe = 1\n"),
            ("platform", "[platform.dev]\nzzz_probe = 1\n"),
            ("profile", "[profile.dev]\nzzz_probe = 1\n"),
            (
                "target",
                "[target.app]\nkind = \"cc_binary\"\nzzz_probe = 1\n",
            ),
            ("target-kinds", "[target.app]\nkind = \"zzz_probe\"\n"),
            (
                "target-steps",
                "[target.app]\nkind = \"command\"\nsteps = [{ tool = \"t\", zzz_probe = 1 }]\n",
            ),
            (
                "target-resources",
                "[target.app]\nkind = \"command\"\nresources = { zzz_probe = 1 }\n",
            ),
            (
                "target-platform",
                "[target.app]\nkind = \"cc_binary\"\n\n[target.app.platform.dev]\nzzz_probe = 1\n",
            ),
            ("fetch", "[fetch.dep]\nzzz_probe = 1\n"),
            ("stamp", "[stamp]\nzzz_probe = 1\n"),
        ];
        let mut implemented: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            probes
                .iter()
                .map(|(table, probe)| (*table, accepted_keys(probe)))
                .collect();
        implemented.insert(
            "visibility",
            accepted_keys("[visibility.g]\nzzz_probe = 1\n"),
        );
        // The kinds are an enum rather than a struct; they must also be the
        // whole of `TargetKind::ALL`, which `frost init` and completion use.
        let all_kinds: std::collections::BTreeSet<String> = TargetKind::ALL
            .iter()
            .map(|kind| kind.as_str().to_string())
            .collect();
        assert_eq!(implemented["target-kinds"], all_kinds);

        let reference =
            include_str!("../../../docs/guide/reference/manifest.md").replace("\r\n", "\n");
        let mut documented: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();
        for rest in reference.split("<!-- frost-keys: ").skip(1) {
            let (table, body) = rest.split_once(" -->").expect("closed frost-keys marker");
            let rows: std::collections::BTreeSet<String> = body
                .lines()
                .skip_while(|line| !line.starts_with('|'))
                .take_while(|line| line.starts_with('|'))
                .skip(2) // the header row and the |---| separator
                .map(|row| {
                    row.trim_start_matches('|')
                        .split('|')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .trim_matches('`')
                        .to_string()
                })
                .collect();
            assert!(
                documented.insert(table, rows).is_none(),
                "docs/guide/reference/manifest.md has two `{table}` key tables"
            );
        }

        let tables = |map: &std::collections::BTreeMap<&str, _>| -> Vec<String> {
            map.keys().map(|table: &&str| table.to_string()).collect()
        };
        assert_eq!(
            tables(&documented),
            tables(&implemented),
            "every table the loader accepts needs a frost-keys table in the reference"
        );
        for (table, keys) in &implemented {
            let rows = &documented[table];
            let missing: Vec<&String> = keys.difference(rows).collect();
            let stale: Vec<&String> = rows.difference(keys).collect();
            assert!(
                missing.is_empty() && stale.is_empty(),
                "docs/guide/reference/manifest.md `{table}` table: undocumented keys \
                 {missing:?}, documented keys the loader rejects {stale:?}"
            );
        }
    }

    #[test]
    fn a_manifest_error_reads_the_same_on_every_host() {
        // Package manifests are discovered by walking the filesystem, so their
        // paths arrive with the host's separator. The message is meant to be
        // the same string everywhere — that is why it is workspace-relative
        // rather than absolute — so the separator is normalized with it.
        let text = "[target.core]\nkind = \"cc_library\"\nsrc = [\"src/core.c\"]\n";
        let error = Manifest::parse_document(
            &PathBuf::from("core").join("nested").join(MANIFEST_FILE),
            text,
        )
        .unwrap_err();

        let rendered = format!("{error:#}");
        assert!(
            rendered.starts_with("core/nested/frost.toml:3:1: unknown field `src`"),
            "{rendered}"
        );
        assert!(!rendered.contains('\\'), "{rendered}");
    }

    #[test]
    fn package_discovery_stops_at_a_nested_workspace_root() {
        // A repository that builds itself with Frost also contains sample and
        // vendored workspaces. Those declare their own toolchain and default
        // targets, so absorbing their targets as packages would build them
        // with the outer workspace's configuration — silently, and wrongly.
        let root = std::env::temp_dir().join(format!(
            "frost-core-nested-workspace-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lib/src")).unwrap();
        std::fs::create_dir_all(root.join("vendor/demo/src")).unwrap();
        std::fs::create_dir_all(root.join("vendor/demo/nested")).unwrap();
        std::fs::write(root.join("lib/src/lib.c"), "int lib(void) { return 1; }\n").unwrap();
        std::fs::write(
            root.join("vendor/demo/src/a.c"),
            "int a(void) { return 2; }\n",
        )
        .unwrap();

        std::fs::write(
            root.join(MANIFEST_FILE),
            "[workspace]\ndefault_targets = [\"//lib:lib\"]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("lib/frost.toml"),
            "[target.lib]\nkind = \"cc_library\"\nsrcs = [\"src/lib.c\"]\n",
        )
        .unwrap();
        // Its own root, with its own toolchain — not a package of the above.
        std::fs::write(
            root.join("vendor/demo/frost.toml"),
            "[workspace]\ndefault_targets = [\"a\"]\n\n\
             [target.a]\nkind = \"cc_library\"\nsrcs = [\"src/a.c\"]\n",
        )
        .unwrap();
        // A package of the vendored workspace. It is reached only by
        // descending through that workspace's root, so the outer workspace
        // must not see it either — the boundary skips the subtree, not just
        // the manifest that marks it.
        std::fs::write(
            root.join("vendor/demo/nested/b.c"),
            "int b(void) { return 3; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("vendor/demo/nested/frost.toml"),
            "[target.b]\nkind = \"cc_library\"\nsrcs = [\"b.c\"]\n",
        )
        .unwrap();

        let manifest = Manifest::load(&root).unwrap();

        assert_eq!(
            manifest.targets.keys().collect::<Vec<_>>(),
            vec!["//lib:lib"],
            "only the outer workspace's own packages are packages"
        );
        assert_eq!(
            manifest.manifest_paths,
            vec!["frost.toml", "lib/frost.toml"]
        );

        // The vendored workspace still builds as one, from its own root.
        let vendored = Manifest::load(&root.join("vendor/demo")).unwrap();
        assert_eq!(
            vendored.targets.keys().collect::<Vec<_>>(),
            vec!["//nested:b", "a"]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_prerequisites_are_ordered_and_checked_before_download() {
        let pin = |name: &str, requires: &str| {
            format!(
            "[fetch.{name}]\nurl='https://example.invalid/{name}.zip'\nsha256='{}'\nvendor_dir='vendor/{name}'\nrequires=[{requires}]\n", "a".repeat(64))
        };
        let base = "[target.app]\nkind='cc_library'\nsrcs=['a.c']\n";
        let diamond = format!(
            "{base}{}{}{}{}",
            pin("a", "'b','c'"),
            pin("b", "'d'"),
            pin("c", "'d'"),
            pin("d", "")
        );
        let manifest = Manifest::parse_str(&diamond).unwrap();
        assert_eq!(
            manifest.fetch_order(&["a".into(), "c".into()]).unwrap(),
            ["d", "b", "c", "a"]
        );
        for (text, expected) in [
            (pin("a", "'x'"), "unknown fetch"),
            (pin("a", "'a'"), "cycle"),
            (format!("{}{}", pin("a", "'b'"), pin("b", "'a'")), "cycle"),
        ] {
            let message = Manifest::parse_str(&format!("{base}{text}"))
                .unwrap_err()
                .to_string();
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn pinned_fetch_declarations_are_closed_and_referenced_by_name() {
        let hash = "A".repeat(64);
        let manifest = Manifest::parse_str(&format!(
            "[fetch.dep]\nurl = \"https://example.invalid/dep.tar.gz\"\n\
             sha256 = \"{hash}\"\nstrip_prefix = \"dep-1\"\nvendor_dir = \"vendor/dep\"\n\
             \n[target.app]\nkind = \"cc_library\"\nsrcs = [\"a.c\"]\nfetches = [\"dep\"]\n"
        ))
        .unwrap();
        assert_eq!(manifest.targets["app"].fetches, ["dep"]);
        assert_eq!(manifest.fetches["dep"].sha256, "a".repeat(64));

        let unknown = Manifest::parse_str(
            "[target.app]\nkind = \"cc_library\"\nsrcs = [\"a.c\"]\nfetches = [\"missing\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(unknown.contains("unknown fetch \"missing\""), "{unknown}");

        let overlap = Manifest::parse_str(&format!(
            "[fetch.a]\nurl = \"https://example.invalid/a.zip\"\nsha256 = \"{}\"\nvendor_dir = \"vendor\"\n\
             [fetch.b]\nurl = \"https://example.invalid/b.zip\"\nsha256 = \"{}\"\nvendor_dir = \"vendor/b\"\n\
             [target.app]\nkind = \"cc_library\"\nsrcs = [\"a.c\"]\n",
            "1".repeat(64),
            "2".repeat(64)
        ))
        .unwrap_err()
        .to_string();
        assert!(overlap.contains("overlapping vendor_dir"), "{overlap}");

        let written = Manifest::parse_str(&format!(
            "[fetch.dep]\nurl = \"https://example.invalid/dep.zip\"\nsha256 = \"{}\"\nvendor_dir = \"vendor/dep\"\n\
             [target.generate]\nkind = \"genrule\"\ncmd = \"generate\"\ninputs = [\"a\"]\noutputs = [\"vendor/dep/generated\"]\n",
            "4".repeat(64)
        ))
        .unwrap_err()
        .to_string();
        assert!(written.contains("overlaps path"), "{written}");
    }

    #[test]
    fn fetch_loading_is_network_free_and_resolves_materialized_files() {
        let root =
            std::env::temp_dir().join(format!("frost-core-fetch-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.c"), "int a(void) { return 1; }\n").unwrap();
        let sha256 = "3".repeat(64);
        std::fs::write(
            root.join(MANIFEST_FILE),
            format!(
                "[workspace]\ndefault_targets = [\"app\"]\n\
                 [fetch.dep]\nurl = \"https://example.invalid/dep.zip\"\nsha256 = \"{sha256}\"\nvendor_dir = \"vendor/dep\"\n\
                 [target.app]\nkind = \"cc_library\"\nsrcs = [\"**/*.c\"]\nfetches = [\"dep\"]\n"
            ),
        )
        .unwrap();

        Manifest::load_for_fetch(&root).unwrap();
        let missing = Manifest::load(&root).unwrap_err().to_string();
        assert!(missing.contains("run `frost fetch dep`"), "{missing}");

        let vendor = root.join("vendor/dep");
        std::fs::create_dir_all(&vendor).unwrap();
        std::fs::write(vendor.join("data.txt"), "pinned\n").unwrap();
        std::fs::write(
            vendor.join("foreign.c"),
            "int foreign(void) { return 2; }\n",
        )
        .unwrap();
        std::fs::write(
            vendor.join(MANIFEST_FILE),
            "[target.foreign]\nkind = \"cc_library\"\nsrcs = [\"foreign.c\"]\n",
        )
        .unwrap();
        let tree = crate::fetch::snapshot_tree(&vendor).unwrap();
        crate::fetch::FetchState {
            schema: crate::fetch::STATE_SCHEMA.to_string(),
            name: "dep".to_string(),
            url: "https://example.invalid/dep.zip".to_string(),
            sha256,
            strip_prefix: None,
            vendor_dir: "vendor/dep".to_string(),
            tree_digest: tree.digest,
            cas_digest: "archive".to_string(),
        }
        .write(&vendor)
        .unwrap();

        let manifest = Manifest::load(&root).unwrap();
        assert_eq!(manifest.targets.keys().collect::<Vec<_>>(), [&"app"]);
        assert_eq!(manifest.targets["app"].srcs, ["a.c"]);
        assert_eq!(
            manifest.targets["app"].fetch_inputs,
            [
                "vendor/dep/.frost-fetch.json",
                "vendor/dep/data.txt",
                "vendor/dep/foreign.c",
                "vendor/dep/frost.toml"
            ]
        );
        assert!(manifest
            .manifest_paths
            .contains(&"vendor/dep/.frost-fetch.json".to_string()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn response_file_modes_parse_and_default_to_off() {
        let manifest = Manifest::parse_str(
            "[target.app]\nkind='cc_binary'\nsrcs=['a.c']\n\n\
             [target.link]\nkind='command'\ntool='cc'\nargs=[]\n\
             outputs=['.frost/out/${config}/x']\nresponse_file='auto'\n\
             response_file_threshold=4096\n",
        )
        .unwrap();
        assert_eq!(manifest.targets["app"].response_file, ResponseFileMode::Off);
        assert_eq!(manifest.targets["app"].response_file_threshold, 131_072);
        assert_eq!(
            manifest.targets["link"].response_file,
            ResponseFileMode::Auto
        );
        assert_eq!(manifest.targets["link"].response_file_threshold, 4096);
    }

    #[test]
    fn a_response_file_on_a_shell_target_is_refused() {
        // A genrule is one shell string; an `@file` would be an argument to
        // the shell, not to the tool the author meant.
        let error = Manifest::parse_str(
            "[target.generated]\nkind='genrule'\ncmd='true'\noutputs=['a']\n\
             response_file='always'\n",
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("shell string"), "{error:#}");
        let error = Manifest::parse_str(
            "[target.shelltest]\nkind='test'\ncmd='true'\ninputs=[]\nresponse_file='auto'\n",
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("shell test"), "{error:#}");
    }

    #[test]
    fn a_threshold_without_auto_is_refused() {
        let error = Manifest::parse_str(
            "[target.link]\nkind='command'\ntool='cc'\nargs=[]\n\
             outputs=['.frost/out/${config}/x']\nresponse_file='always'\n\
             response_file_threshold=8192\n",
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("requires response_file"),
            "{error:#}"
        );
    }
}
