//! Release, packed-runtime, and marketplace metadata contracts.
//!
//! These types deliberately live beside the existing plugin wire contract.
//! They describe distribution and installation; they do not change the
//! `plugin.v1` adapter frames.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const RELEASE_SCHEMA: &str = include_str!("../schema/release.v1.schema.json");
pub const RUNTIME_SCHEMA: &str = include_str!("../schema/runtime.v1.schema.json");
pub const RUNTIME_PLAN_SCHEMA: &str = include_str!("../schema/runtime-plan.v1.schema.json");
pub const MARKETPLACE_SCHEMA: &str = include_str!("../schema/marketplace.v1.schema.json");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub os: String,
    pub arch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GeWuCompatibility {
    pub api: String,
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeRef {
    pub id: String,
    pub version: String,
    pub target: Target,
    pub artifact: Artifact,
    pub manifest: Artifact,
    pub profile: String,
    pub requirements: SystemRequirements,
    pub unpacked_bytes: u64,
    pub installed_bytes_upper_bound: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemRequirements {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_glibc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_os_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provenance {
    pub builder: String,
    pub source: String,
    pub source_commit: String,
    pub build_inputs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sbom: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Revocation {
    pub reason: String,
    pub revoked_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutableHint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default)]
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProbeSpec {
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

/// Acquisition strategy for one runtime on one target. `kind` is the
/// discriminator; the variants carry only typed, bounded data so an Agent can
/// choose a provider without executing catalog text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RuntimeProvider {
    External {
        id: String,
        target: Target,
        executable: ExecutableHint,
        probe: ProbeSpec,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        binaries: BTreeMap<String, String>,
    },
    Managed {
        id: String,
        target: Target,
        manager: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        channels: Vec<String>,
        packages: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pip: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pip_index: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pip_extra_index: Option<String>,
        probe: ProbeSpec,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        binaries: BTreeMap<String, String>,
    },
    Bundled(RuntimeRef),
}

impl RuntimeProvider {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::External { .. } => "external",
            Self::Managed { .. } => "managed",
            Self::Bundled(_) => "bundled",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::External { id, .. } | Self::Managed { id, .. } => id,
            Self::Bundled(runtime) => &runtime.id,
        }
    }

    pub fn target(&self) -> &Target {
        match self {
            Self::External { target, .. } | Self::Managed { target, .. } => target,
            Self::Bundled(runtime) => &runtime.target,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimePlan {
    pub schema_version: String,
    pub policies: Vec<String>,
    pub providers: Vec<RuntimeProvider>,
}

impl RuntimePlan {
    /// First provider compatible with `target` and `policy`, using the plan's
    /// declared preference order when the policy is `auto`.
    pub fn select(&self, policy: &str, target: &Target) -> Option<&RuntimeProvider> {
        let kinds: Vec<&str> = match policy {
            "external" | "managed" | "bundled" => vec![policy],
            _ => self.policies.iter().map(String::as_str).collect(),
        };
        kinds.iter().find_map(|kind| {
            self.providers
                .iter()
                .find(|provider| provider.kind() == *kind && provider.target() == target)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Release {
    pub schema_version: String,
    pub release_id: String,
    pub plugin: String,
    pub version: String,
    pub channel: String,
    pub gewu: GeWuCompatibility,
    pub package: Artifact,
    pub runtime_plan: RuntimePlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<String>,
    pub capabilities: Vec<String>,
    pub permissions: Vec<String>,
    pub provenance: Provenance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation: Option<Revocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MarketplaceIndex {
    pub schema_version: String,
    pub repository: String,
    pub generated_at: String,
    pub expires_at: String,
    pub key_id: String,
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MarketplaceSignature {
    pub algorithm: String,
    pub key_id: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignedMarketplaceIndex {
    pub index: MarketplaceIndex,
    pub signature: MarketplaceSignature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeManifest {
    pub schema_version: String,
    pub id: String,
    pub version: String,
    pub plugin: String,
    pub target: Target,
    pub launcher: String,
    pub launcher_mode: RuntimeLauncherMode,
    pub probe: String,
    pub capabilities: Vec<String>,
    pub installation: RuntimeInstallation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RuntimeInstallation {
    Ready,
    PixiPack {
        archive: String,
        unpacker: String,
        environment_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeLauncherMode {
    Adapter,
    Interpreter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseSelectionError {
    NotFound,
    Revoked,
    Expired,
    IncompatibleApi,
    RuntimeUnavailable,
    IncompatibleHost,
}

impl std::fmt::Display for ReleaseSelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NotFound => "release is not present in the marketplace index",
            Self::Revoked => "release has been revoked",
            Self::Expired => "marketplace index has expired",
            Self::IncompatibleApi => "release requires an incompatible plugin API",
            Self::RuntimeUnavailable => "release has no compatible runtime",
            Self::IncompatibleHost => {
                "release requires a different GeWu version; check for a host update"
            }
        };
        f.write_str(message)
    }
}

impl std::error::Error for ReleaseSelectionError {}

impl MarketplaceIndex {
    /// Select a release and runtime without consulting the filesystem or
    /// executing any plugin code. Timestamps are RFC3339 strings, so the
    /// canonical UTC form sorts lexicographically.
    pub fn select(
        &self,
        plugin: &str,
        channel: &str,
        target: &Target,
        now: &str,
    ) -> Result<(&Release, &RuntimeRef), ReleaseSelectionError> {
        if now >= self.expires_at.as_str() {
            return Err(ReleaseSelectionError::Expired);
        }
        self.select_version(plugin, None, channel, target, now)
    }

    pub fn select_version(
        &self,
        plugin: &str,
        version: Option<&str>,
        channel: &str,
        target: &Target,
        now: &str,
    ) -> Result<(&Release, &RuntimeRef), ReleaseSelectionError> {
        let release = self.select_matching(plugin, version, channel, now, |release| {
            release
                .bundled_runtimes()
                .any(|r| r.target == *target)
                .then_some(())
                .ok_or(ReleaseSelectionError::RuntimeUnavailable)
        })?;
        let runtime = release
            .bundled_runtimes()
            .find(|runtime| runtime.target == *target)
            .ok_or(ReleaseSelectionError::RuntimeUnavailable)?;
        Ok((release, runtime))
    }

    /// Select a release without requiring a bundled runtime. Provider-based
    /// releases may carry only a runtime plan and no packed artifact.
    pub fn select_release_version(
        &self,
        plugin: &str,
        version: Option<&str>,
        channel: &str,
        now: &str,
    ) -> Result<&Release, ReleaseSelectionError> {
        self.select_matching(plugin, version, channel, now, |_| Ok(()))
    }

    pub fn select_matching(
        &self,
        plugin: &str,
        version: Option<&str>,
        channel: &str,
        now: &str,
        compatible: impl Fn(&Release) -> Result<(), ReleaseSelectionError>,
    ) -> Result<&Release, ReleaseSelectionError> {
        if now >= self.expires_at.as_str() {
            return Err(ReleaseSelectionError::Expired);
        }
        let mut candidates: Vec<_> = self
            .releases
            .iter()
            .filter(|r| {
                r.plugin == plugin && r.channel == channel && version.is_none_or(|v| r.version == v)
            })
            .filter_map(|r| semver::Version::parse(&r.version).ok().map(|v| (v, r)))
            .collect();
        candidates.sort_by(|(a, _), (b, _)| b.cmp(a));
        let mut failure = None;
        for (_, release) in candidates {
            let result = if release.revocation.is_some() {
                Err(ReleaseSelectionError::Revoked)
            } else if release.gewu.api != "gewu.plugin/v1"
                || release.schema_version != "gewu.release/v1"
            {
                Err(ReleaseSelectionError::IncompatibleApi)
            } else {
                compatible(release)
            };
            match result {
                Ok(()) => return Ok(release),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        Err(failure.unwrap_or(ReleaseSelectionError::NotFound))
    }
}

impl Release {
    pub fn bundled_runtimes(&self) -> impl Iterator<Item = &RuntimeRef> {
        self.runtime_plan
            .providers
            .iter()
            .filter_map(|provider| match provider {
                RuntimeProvider::Bundled(runtime) => Some(runtime),
                _ => None,
            })
    }

    pub fn check_host(&self, version: &str) -> Result<(), ReleaseSelectionError> {
        let requirement = semver::VersionReq::parse(&self.gewu.host)
            .map_err(|_| ReleaseSelectionError::IncompatibleHost)?;
        let version =
            semver::Version::parse(version).map_err(|_| ReleaseSelectionError::IncompatibleHost)?;
        if requirement.matches(&version) {
            Ok(())
        } else {
            Err(ReleaseSelectionError::IncompatibleHost)
        }
    }
}
