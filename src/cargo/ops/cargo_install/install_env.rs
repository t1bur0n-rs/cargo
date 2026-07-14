use crate::core::SourceId;
use crate::core::resolver::CliFeatures;
use crate::ops::{CompileOptions, InstallTracker, resolve_root};
use crate::util::into_url::IntoUrl;
use crate::{CargoResult, GlobalContext, ops};
use cargo_util_schemas::core::GitReference;
use semver::VersionReq;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum FeaturesField {
    All(String),
    List(Vec<String>),
}

impl Default for FeaturesField {
    fn default() -> Self {
        FeaturesField::List(vec![])
    }
}

impl FeaturesField {
    pub(crate) fn from_install_info(
        features: &BTreeSet<String>,
        all_features: bool,
        no_default_features: bool,
    ) -> Option<Self> {
        if all_features {
            Some(FeaturesField::All("*".to_string()))
        } else if no_default_features || !features.is_empty() {
            Some(FeaturesField::List(features.iter().cloned().collect()))
        } else {
            None
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct EnvCrate {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    locked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    features: Option<FeaturesField>,
}

impl EnvCrate {
    fn to_cli_features(&self) -> CargoResult<CliFeatures> {
        match &self.features {
            None => CliFeatures::from_command_line(&[], false, true),
            Some(FeaturesField::List(v)) if v.is_empty() => {
                CliFeatures::from_command_line(&[], false, true)
            }
            Some(FeaturesField::All(s)) if s == "*" => {
                CliFeatures::from_command_line(&[], true, true)
            }
            Some(FeaturesField::List(v)) => CliFeatures::from_command_line(v, false, true),
            Some(FeaturesField::All(_)) => {
                anyhow::bail!("invalid features value, use \"*\" for all features")
            }
        }
    }
}

fn prepare_opts(
    c: &EnvCrate,
    base_opts: &CompileOptions,
    failed: &mut Vec<(String, anyhow::Error)>,
) -> Option<(CompileOptions, Vec<(String, Option<VersionReq>)>)> {
    let mut opts = base_opts.clone();

    let cli_features = match c.to_cli_features() {
        Ok(f) => f,
        Err(e) => {
            failed.push((c.name.clone(), e));
            return None;
        }
    };
    opts.cli_features = cli_features;

    let version = match c
        .version
        .as_ref()
        .map(|v| v.parse::<VersionReq>())
        .transpose()
    {
        Ok(v) => v,
        Err(e) => {
            failed.push((c.name.clone(), e.into()));
            return None;
        }
    };
    let krates = vec![(c.name.clone(), version)];

    Some((opts, krates))
}

fn handle_install_result(
    result: CargoResult<()>,
    name: String,
    succeeded: &mut Vec<String>,
    failed: &mut Vec<(String, anyhow::Error)>,
) {
    match result {
        Ok(_) => succeeded.push(name.clone()),
        Err(e) => failed.push((name.clone(), e)),
    }
}

fn install_registry(
    reg: &[&EnvCrate],
    gctx: &mut GlobalContext,
    root: Option<&str>,
    source_id: SourceId,
    base_opts: &CompileOptions,
    force: bool,
    no_track: bool,
    dry_run: bool,
    succeeded: &mut Vec<String>,
    failed: &mut Vec<(String, anyhow::Error)>,
) {
    for c in reg {
        let Some((opts, krates)) = prepare_opts(c, base_opts, failed) else {
            continue;
        };

        handle_install_result(
            ops::install(
                gctx, root, krates, source_id, false, &opts, force, no_track, dry_run,
            ),
            c.name.clone(),
            succeeded,
            failed,
        );
    }
}

fn install_git(
    reg: &[&EnvCrate],
    gctx: &mut GlobalContext,
    root: Option<&str>,
    base_opts: &CompileOptions,
    force: bool,
    no_track: bool,
    dry_run: bool,
    succeeded: &mut Vec<String>,
    failed: &mut Vec<(String, anyhow::Error)>,
) {
    for c in reg {
        let specified = [c.branch.is_some(), c.tag.is_some(), c.rev.is_some()]
            .iter()
            .filter(|&&x| x)
            .count();

        if specified > 1 {
            failed.push((
                c.name.clone(),
                anyhow::anyhow!(
                    "crate `{}` specifies multiple of branch/tag/rev — only one is allowed",
                    c.name
                ),
            ));
            continue;
        }

        let gitref = match (&c.branch, &c.tag, &c.rev) {
            (Some(branch), _, _) => GitReference::Branch(branch.clone()),
            (_, Some(tag), _) => GitReference::Tag(tag.clone()),
            (_, _, Some(rev)) => GitReference::Rev(rev.clone()),
            _ => GitReference::DefaultBranch,
        };

        let url = match c.git.as_ref().unwrap().into_url() {
            Ok(u) => u,
            Err(e) => {
                failed.push((c.name.clone(), e.into()));
                continue;
            }
        };

        let source_id = match SourceId::for_git(&url, gitref) {
            Ok(s) => s,
            Err(e) => {
                failed.push((c.name.clone(), e));
                continue;
            }
        };

        let Some((opts, krates)) = prepare_opts(c, base_opts, failed) else {
            continue;
        };

        handle_install_result(
            ops::install(
                gctx, root, krates, source_id, false, &opts, force, no_track, dry_run,
            ),
            c.name.clone(),
            succeeded,
            failed,
        );
    }
}



#[derive(Serialize, Deserialize)]
pub struct EnvFile {
    crates: Vec<EnvCrate>,
}

pub fn to_toml_format(env_file: &EnvFile) -> CargoResult<String> {
    toml::to_string_pretty(env_file).map_err(Into::into)
}

pub fn to_json_format(env_file: &EnvFile) -> CargoResult<String> {
    serde_json::to_string_pretty(env_file).map_err(Into::into)
}

impl EnvFile {
    pub fn load(path: &Path) -> CargoResult<Self> {
        let content = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&content)?)
    }

    pub fn installed_crates(tracker: InstallTracker, pinned: bool) -> Self {
        let crates = tracker
            .all_install_info()
            .map(|(pkg_id, features, all_features, no_default_features)| {
                let source_id = pkg_id.source_id();

                let (git, branch, tag, rev) = if source_id.is_git() {
                    let url = source_id.url();
                    let (branch, tag, rev) = match source_id.git_reference() {
                        Some(GitReference::Branch(b)) => (Some(b.clone()), None, None),
                        Some(GitReference::Tag(t)) => (None, Some(t.clone()), None),
                        Some(GitReference::Rev(r)) => (None, None, Some(r.clone())),
                        _ => (None, None, None),
                    };
                    (Some(url.to_string()), branch, tag, rev)
                } else {
                    (None, None, None, None)
                };

                EnvCrate {
                    name: pkg_id.name().to_string(),
                    version: pinned.then(|| pkg_id.version().to_string()),
                    // locked state is not tracked in install metadata — must be set manually
                    locked: false,
                    git,
                    branch,
                    tag,
                    rev,
                    features: FeaturesField::from_install_info(
                        features,
                        all_features,
                        no_default_features,
                    ),
                }
            })
            .collect();
        Self { crates }
    }

    pub fn install(
        &self,
        gctx: &mut GlobalContext,
        root: Option<&str>,
        base_opts: &CompileOptions, // passed from exec()
        force: bool,
        no_track: bool,
        dry_run: bool,
    ) -> CargoResult<()> {
        // Note: We process each crate individually rather than batching by feature
        // configuration for simplicity. Future work could group crates with identical
        // CompileOptions to reduce registry update overhead, but correctness and
        // clarity are prioritized for this initial implementation.
        let mut registry_unlocked: Vec<&EnvCrate> = Vec::new();
        let mut registry_locked: Vec<&EnvCrate> = Vec::new();
        let mut git_unlocked: Vec<&EnvCrate> = Vec::new();
        let mut git_locked: Vec<&EnvCrate> = Vec::new();

        for c in &self.crates {
            match (c.git.is_some(), c.locked) {
                (true, true) => git_locked.push(c),
                (true, false) => git_unlocked.push(c),
                (false, true) => registry_locked.push(c),
                (false, false) => registry_unlocked.push(c),
            }
        }

        let mut succeeded: Vec<String> = Vec::new();
        let mut failed: Vec<(String, anyhow::Error)> = Vec::new();

        let original_locked = !gctx.lock_update_allowed();

        let source_id = SourceId::crates_io(gctx)?;
        gctx.set_locked(false);
        install_registry(
            &registry_unlocked,
            gctx,
            root,
            source_id,
            base_opts,
            force,
            no_track,
            dry_run,
            &mut succeeded,
            &mut failed,
        );

        install_git(
            &git_unlocked,
            gctx,
            root,
            base_opts,
            force,
            no_track,
            dry_run,
            &mut succeeded,
            &mut failed,
        );

        gctx.set_locked(true);
        install_registry(
            &registry_locked,
            gctx,
            root,
            source_id,
            base_opts,
            force,
            no_track,
            dry_run,
            &mut succeeded,
            &mut failed,
        );

        install_git(
            &git_locked,
            gctx,
            root,
            base_opts,
            force,
            no_track,
            dry_run,
            &mut succeeded,
            &mut failed,
        );

        if !succeeded.is_empty() {
            gctx.shell().status(
                "Summary",
                format!("Successfully installed: {}", succeeded.join(", ")),
            )?;
        }
        if !failed.is_empty() {
            for (_, err) in &failed {
                crate::display_error(err, &mut gctx.shell());
            }
            gctx.shell().status(
                "Summary",
                format!(
                    "Failed to install: {}",
                    failed
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )?;
            anyhow::bail!("some crates failed to install");
        }

        gctx.set_locked(original_locked);
        Ok(())
    }
}

pub fn export(
    gctx: &mut GlobalContext,
    root: Option<&str>,
    path: &Path,
    pinned: bool,
) -> CargoResult<()> {
    let root = resolve_root(root, gctx)?;
    let tracker = InstallTracker::load(gctx, &root)?;

    let crates = EnvFile::installed_crates(tracker, pinned);
    let serialized = to_toml_format(&crates)?;

    std::fs::write(path, &serialized)?;
    gctx.shell()
        .status("Exporting", format!("env file to {}", path.display()))
}