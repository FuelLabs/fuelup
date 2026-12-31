//! # `build-channel`
//!
//! This crate is a script that allows the user to generate a channel (TOML file) that
//! makes components developed by Fuel Labs available for consumption through fuelup.
//!
//! # Examples:
//!
//! To build a channel with the latest versions,
//!
//! ```sh
//! build-channel my-channel.toml 2023-02-13
//! ```
//!
//! To build a channel while specifying a specific version for a component,
//!
//! ```sh
//! build-channel my-channel.toml 2023-02-13 forc=0.35.0
//! ```
//!
//! To build a channel while specifying the GitHub run ID (used in CI) and
//! a specific version for a component,
//!
//! ```sh
//! build-channel my-channel.toml 2023-02-13 123456789 forc=0.35.0
//! ```
//!
//! To build a nightly channel,
//!
//! ```sh
//! build-channel --nightly my-channel.toml 2023-02-13
//! ```
//!
//! # Published components and the released `fuelup`
//!
//! A channel lists the published components of this workspace's `components.toml`.
//! The `fuelup` that users have installs only the ones that its own, built-in
//! `components.toml` knows as published, and skips the others silently. So, before
//! building a channel, the script compares the published components of the workspace
//! with those of the latest `fuelup` release, and stops if they differ: `fuelup` must
//! be released first. `--allow-unreleased-components` builds the channel regardless.
//! The check is not done for a nightly channel.

use anyhow::{bail, Result};
use clap::Parser;
use component::{Component, Components};
use fuelup::channel::{Channel, HashedBinary, Package};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fs;
use std::io::Read;
use std::thread;
use std::time::Duration;

const MAX_ATTEMPTS: u32 = 3;
const INITIAL_RETRY_DELAY_MS: u64 = 1000;

static TODAY: Lazy<String> = Lazy::new(|| chrono::Utc::now().format("%Y%m%d").to_string());

/// Fetch URL content with retry logic and exponential backoff.
/// Makes up to MAX_ATTEMPTS total attempts (1 initial + 2 retries).
fn fetch_with_retry(url: &str) -> Result<Vec<u8>> {
    let mut last_error = None;
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 {
            let delay = INITIAL_RETRY_DELAY_MS * 2u64.pow(attempt - 1);
            eprintln!(
                "Retry attempt {} for {} (waiting {}ms)",
                attempt, url, delay
            );
            thread::sleep(Duration::from_millis(delay));
        }

        match ureq::get(url).call() {
            Ok(res) => {
                let mut data = Vec::new();
                if let Err(e) = res.into_reader().read_to_end(&mut data) {
                    last_error = Some(format!("Failed to read response body: {}", e));
                    continue;
                }
                return Ok(data);
            }
            Err(e) => {
                last_error = Some(format!("{}", e));
            }
        }
    }

    bail!(
        "Failed to fetch {} after {} attempts: {}",
        url,
        MAX_ATTEMPTS,
        last_error.unwrap_or_else(|| "unknown error".to_string())
    )
}

/// Parse a single key-value pair
fn parse_key_val<T, U>(s: &str) -> Result<(T, U), Box<dyn Error + Send + Sync + 'static>>
where
    T: std::str::FromStr,
    T::Err: Error + Send + Sync + 'static,
    U: std::str::FromStr,
    U::Err: Error + Send + Sync + 'static,
{
    let pos = s
        .find('=')
        .ok_or_else(|| format!("invalid KEY=value: no `=` found in `{}`", s))?;
    let key = s[..pos].parse()?;
    let value_str = &s[pos + 1..];
    // Handle version strings with 'v' prefix
    let cleaned_value_str = value_str.strip_prefix('v').unwrap_or(value_str);
    let value = cleaned_value_str.parse()?;
    Ok((key, value))
}

#[derive(Debug, Parser)]
struct Args {
    /// Specify if we are building a nightly channel
    #[clap(long, short)]
    pub nightly: bool,
    /// the TOML file name
    pub out_file: String,
    /// the publish date
    pub publish_date: String,
    /// the GitHub run ID
    #[clap(long)]
    pub github_run_id: Option<String>,
    /// Build the channel even if its published components differ from those of the
    /// latest `fuelup` release. The released `fuelup` does not install the components
    /// that it does not know as published.
    #[clap(long)]
    pub allow_unreleased_components: bool,
    /// key-value pairs of components and their versions to include in a channel, eg. forc=0.35.0
    #[clap(value_parser = parse_key_val::<String, Version>)]
    pub packages: Vec<(String, Version)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct LatestReleaseApiResponse {
    url: String,
    tag_name: String,
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Release {
    assets: Vec<Asset>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Asset {
    browser_download_url: String,
    name: String,
}

fn get_version(component: &Component) -> Result<Version> {
    let handle = ureq::builder().user_agent("fuelup").build();
    let mut data = Vec::new();

    // For monorepo components, we need to filter by component-specific tags
    let url = format!(
        "https://api.github.com/repos/FuelLabs/{}/releases",
        component.repository_name
    );

    let resp = handle.get(&url).call()?;

    resp.into_reader().read_to_end(&mut data)?;
    let releases: Vec<LatestReleaseApiResponse> =
        serde_json::from_str(&String::from_utf8_lossy(&data))?;

    // Find the latest release with a tag that matches this component
    for release in releases {
        let tag = &release.tag_name;

        let prefix = format!("{}-", component.name);
        let version_str = if let Some(stripped) = tag.strip_prefix(&prefix) {
            // Component-specific tag like "forc-wallet-0.16.1"
            stripped.to_string()
        } else if let Some(stripped) = tag.strip_prefix('v') {
            // Legacy v-prefixed tag for older releases
            stripped.to_string()
        } else {
            // Try parsing the tag as-is (could be version-only for single-component repos)
            tag.clone()
        };

        if let Ok(version) = Version::parse(&version_str) {
            return Ok(version);
        }
    }

    bail!("No valid version found for component {}", component.name)
}

/// Returns the tag of the latest `fuelup` release, e.g. `v0.29.0`.
fn latest_fuelup_release_tag() -> Result<String> {
    const FUELUP_LATEST_RELEASE_API_URL: &str =
        "https://api.github.com/repos/FuelLabs/fuelup/releases/latest";

    let handle = ureq::builder().user_agent("fuelup").build();
    let mut data = Vec::new();
    handle
        .get(FUELUP_LATEST_RELEASE_API_URL)
        .call()?
        .into_reader()
        .read_to_end(&mut data)?;
    let release: LatestReleaseApiResponse = serde_json::from_str(&String::from_utf8_lossy(&data))?;

    Ok(release.tag_name)
}

/// Returns the published components of the `components.toml` that is built into
/// the `fuelup` released with `tag`.
fn released_publishables(tag: &str) -> Result<Vec<Component>> {
    let url = format!("https://raw.githubusercontent.com/FuelLabs/fuelup/{tag}/components.toml");
    let toml = String::from_utf8(fetch_with_retry(&url)?)?;

    Ok(Components::from_toml(&toml)?
        .component
        .into_values()
        .filter(|c| c.publish.is_some())
        .collect())
}

/// Returns a description of each component of `publishables` that the `fuelup`
/// with the `released` published components would not install, or would install
/// from another place: a component that is not among `released`, or is defined
/// differently there.
fn unreleased_components(publishables: &[Component], released: &[Component]) -> Vec<String> {
    publishables
        .iter()
        .filter_map(
            |component| match released.iter().find(|c| c.name == component.name) {
                None => Some(format!(
                    "'{}' is not a published component there",
                    component.name
                )),
                Some(released) if released != component => {
                    Some(format!("'{}' is defined differently there", component.name))
                }
                Some(_) => None,
            },
        )
        .collect()
}

/// Checks that the latest `fuelup` release installs every component of
/// `publishables` the way this workspace defines it.
fn validate_publishables_are_released(publishables: &[Component]) -> Result<()> {
    let tag = latest_fuelup_release_tag()?;
    let unreleased = unreleased_components(publishables, &released_publishables(&tag)?);

    if !unreleased.is_empty() {
        bail!(
            "The published components differ from those of the latest fuelup release, {tag}:
  - {}
fuelup {tag} would not install them as this channel defines them.
Release fuelup first, or pass `--allow-unreleased-components`.",
            unreleased.join("\n  - ")
        )
    }

    Ok(())
}

fn components_exists(components: &HashMap<String, Version>) -> bool {
    components.contains_key(&"forc".to_string())
        && components.contains_key(&"fuel-core".to_string())
}

fn validate_components(nightly: bool, components: &HashMap<String, Version>) -> Result<()> {
    if nightly && !components.is_empty() {
        bail!("Cannot specify versions when building 'nightly' channel")
    } else if !nightly && !components_exists(components) {
        println!(
"warning: You are not specifying versions for 'forc' and 'fuel-core' when building a channel.
This could result in incompatibility between forc and fuel-core."
        )
    }

    Ok(())
}

/// Generates a channel TOML based on the components downloadable from the 'sway-nightly-binaries'
/// repository. This TOML should be made available by fuelup.
fn write_nightly_document(channel: &mut Channel, components: Vec<Component>) -> Result<()> {
    let mut data = Vec::new();
    let nightly_release_url = format!(
        "https://api.github.com/repos/FuelLabs/sway-nightly-binaries/releases/tags/nightly-{}",
        *TODAY
    );

    let resp = ureq::get(&nightly_release_url).call()?;
    resp.into_reader().read_to_end(&mut data)?;
    let release: Release = serde_json::from_str(&String::from_utf8_lossy(&data))?;

    for asset in release.assets {
        for component in &components {
            // Asset name example: fuel-core-0.15.1+nightly.20230111.a5514420e5-x86_64-unknown-linux-gnu.tar.gz
            // If an asset's name matches a component's declared tarball_prefix in components.toml,
            // we want to store the download information in a channel.
            if let Some(stripped) = asset.name.strip_prefix(&component.tarball_prefix) {
                println!("\nWriting package info for component '{}'", &component.name);

                // Example output: Some((0.15.1+nightly.20230111.a5514420e5, x86_64-unknown-linux-gnu.tar.gz))
                // We want to record the version and target in the channel toml.
                let mut split = stripped[1..].split('-').peekable();
                // We have two options for version string, either it is the first sub string or
                // first two substrings. This is because a version can be either in the form of:
                //  - v0.15.1
                //  - v0.15.1-rc1
                let version_number = split
                    .next()
                    .map(|version_number| version_number.to_string());
                let version = if split
                    .peek()
                    .map(|version_str| version_str.starts_with("rc"))
                    == Some(true)
                {
                    let version_rc = split.next();
                    match (version_number, version_rc) {
                        (Some(version_number), Some(version_rc)) => {
                            Some(format!("{version_number}-{version_rc}"))
                        }
                        _ => None,
                    }
                } else {
                    version_number
                };
                let tarball_name_parts = split.collect::<Vec<&str>>();
                let tarball_name = tarball_name_parts.join("-");
                if let Some((version, tarball_name)) =
                    version.map(|version| (version, tarball_name))
                {
                    let version = Version::parse(&version)?;

                    // Example output: Some((x86_64-unknown-linux-gnu, tar.gz))
                    if let Some((target, _)) = tarball_name.split_once('.') {
                        let mut data = Vec::new();
                        ureq::get(&asset.browser_download_url)
                            .call()?
                            .into_reader()
                            .read_to_end(&mut data)?;
                        let mut hasher = Sha256::new();
                        hasher.update(data);
                        let actual_hash = format!("{:x}", hasher.finalize());

                        println!(
                            "url: {}\nhash: {}",
                            &asset.browser_download_url, &actual_hash
                        );
                        let package =
                            channel
                                .pkg
                                .entry(component.name.clone())
                                .or_insert(Package {
                                    version: version.clone(),
                                    fuels_version: None,
                                    target: IndexMap::new(),
                                });
                        package.version = version;
                        package.target.insert(
                            target.to_string(),
                            HashedBinary {
                                url: asset.browser_download_url.clone(),
                                hash: actual_hash,
                            },
                        );
                    };
                }
            }
        }
    }
    Ok(())
}

/// Generates a channel TOML based on the components downloadable from the different Fuel Labs
/// repositories. This TOML should be made available by fuelup. You may optionally specify
/// the versions that should be included in this channel.
fn write_document(
    channel: &mut Channel,
    components: Vec<Component>,
    component_versions: HashMap<String, Version>,
) -> Result<()> {
    for component in components {
        println!("\nWriting package info for component '{}'", &component.name);

        let version = match component_versions.get(&component.name) {
            Some(v) => v.clone(),
            None => get_version(&component)?,
        };

        // Allow components to move between repositories over time while keeping
        // older versions downloadable from their original repositories.
        let repo = component.repository_for_version(&version);
        let tag = component.tag_for_version(&version);
        let tarball_prefix_base = component.tarball_prefix_for_version(&version);
        let tarball_prefix = if tarball_prefix_base == "forc-binaries" {
            tarball_prefix_base.to_string()
        } else {
            format!("{}-{}", tarball_prefix_base, version)
        };

        let mut target_binaries = IndexMap::new();

        for target in &component.targets {
            println!("Adding url and hash for target '{}'", &target);

            let url = format!(
                "https://github.com/FuelLabs/{}/releases/download/{}/{}-{}.tar.gz",
                repo, tag, tarball_prefix, target
            );

            let data = fetch_with_retry(&url)?;
            let mut hasher = Sha256::new();
            hasher.update(&data);
            let actual_hash = format!("{:x}", hasher.finalize());
            println!("url: {}\nhash: {}", &url, &actual_hash);

            target_binaries.insert(
                target.to_string(),
                HashedBinary {
                    url,
                    hash: actual_hash,
                },
            );
        }

        channel.pkg.insert(
            component.name.clone(),
            Package {
                version,
                fuels_version: None,
                target: target_binaries,
            },
        );
    }
    Ok(())
}

/// Serializes a channel into the TOML manifest consumed by `fuelup`.
fn channel_to_toml(channel: &Channel) -> Result<String> {
    Ok(toml::to_string_pretty(channel)?)
}

fn main() -> Result<()> {
    let args = Args::parse();

    let mut component_versions: HashMap<String, Version> = HashMap::new();
    for (component, version) in args.packages {
        component_versions.insert(component, version);
    }
    validate_components(args.nightly, &component_versions)?;

    let components = Components::collect_publishables()?;

    if !args.nightly && !args.allow_unreleased_components {
        validate_publishables_are_released(&components)?;
    }

    let mut channel = Channel {
        published_by: None,
        date: None,
        pkg: BTreeMap::new(),
    };

    if args.nightly {
        write_nightly_document(&mut channel, components)?;
    } else {
        write_document(&mut channel, components, component_versions)?;
    }

    channel.date = Some(args.publish_date);
    channel.published_by = args.github_run_id.map(|github_run_id| {
        format!("https://github.com/FuelLabs/fuelup/actions/runs/{github_run_id}")
    });

    println!("writing channel: '{}'", &args.out_file);
    let channel_str = channel_to_toml(&channel)?;
    fs::write(&args.out_file, &channel_str)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unreleased_components() {
        let publishables = Components::collect_publishables().unwrap();

        // The released `fuelup` has the same published components.
        assert!(unreleased_components(&publishables, &publishables).is_empty());

        // The released `fuelup` does not know `forc-client` as published.
        let released: Vec<Component> = publishables
            .iter()
            .filter(|c| c.name != "forc-client")
            .cloned()
            .collect();
        assert_eq!(
            unreleased_components(&publishables, &released),
            vec!["'forc-client' is not a published component there"]
        );

        // The released `fuelup` takes `forc-client` from another repository.
        let released: Vec<Component> = publishables
            .iter()
            .cloned()
            .map(|mut c| {
                if c.name == "forc-client" {
                    c.repository_name = "sway".to_string();
                }
                c
            })
            .collect();
        assert_eq!(
            unreleased_components(&publishables, &released),
            vec!["'forc-client' is defined differently there"]
        );

        // A published component that only the released `fuelup` has is not a problem.
        let fewer: Vec<Component> = publishables
            .iter()
            .filter(|c| c.name != "forc-client")
            .cloned()
            .collect();
        assert!(unreleased_components(&fewer, &publishables).is_empty());
    }

    #[test]
    fn test_get_version_no_broken_prefix() {
        // Test that the version string doesn't have broken prefixes
        let forc_wallet = Component::from_name("forc-wallet").unwrap();

        let version = get_version(&forc_wallet).unwrap();
        let version_str = version.to_string();

        // Should not have mangled prefix from incorrect tag parsing
        assert!(
            !version_str.starts_with("orc-wallet"),
            "Version should not have broken prefix: {}",
            version_str
        );
        assert!(
            !version_str.contains("forc-wallet"),
            "Version should be clean semver without component name: {}",
            version_str
        );

        println!("Version string is clean: {}", version_str);
    }

    #[test]
    fn test_get_version_fuel_core() {
        let fuel_core = Component::from_name("fuel-core").unwrap();
        let version = get_version(&fuel_core).unwrap();
        assert!(!version.to_string().is_empty());
        println!("fuel-core version: {}", version);
    }

    #[test]
    fn test_forc_crypto_url_generation() {
        let forc_crypto = Component::from_name("forc-crypto").unwrap();

        // Legacy version (< 0.71.0) should use sway repo with forc-binaries tarball
        let legacy = Version::new(0, 70, 1);
        let repo = forc_crypto.repository_for_version(&legacy);
        let tag = forc_crypto.tag_for_version(&legacy);
        let prefix = forc_crypto.tarball_prefix_for_version(&legacy);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("sway", "v0.70.1", "forc-binaries")
        );

        // Migrated version (>= 0.71.0) should use forc repo with forc-crypto tarball
        let migrated = Version::new(0, 71, 0);
        let repo = forc_crypto.repository_for_version(&migrated);
        let tag = forc_crypto.tag_for_version(&migrated);
        let prefix = forc_crypto.tarball_prefix_for_version(&migrated);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("forc", "forc-crypto-0.71.0", "forc-crypto")
        );
    }

    #[test]
    fn test_forc_node_url_generation() {
        let forc_node = Component::from_name("forc-node").unwrap();

        // Legacy version (< 0.71.0) should use sway repo with forc-binaries tarball
        let legacy = Version::new(0, 70, 1);
        let repo = forc_node.repository_for_version(&legacy);
        let tag = forc_node.tag_for_version(&legacy);
        let prefix = forc_node.tarball_prefix_for_version(&legacy);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("sway", "v0.70.1", "forc-binaries")
        );

        // Migrated version (>= 0.71.0) should use forc repo with forc-node tarball
        let migrated = Version::new(0, 71, 0);
        let repo = forc_node.repository_for_version(&migrated);
        let tag = forc_node.tag_for_version(&migrated);
        let prefix = forc_node.tarball_prefix_for_version(&migrated);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("forc", "forc-node-0.71.0", "forc-node")
        );
    }

    #[test]
    fn test_forc_client_url_generation() {
        let forc_client = Component::from_name("forc-client").unwrap();

        // Legacy version (< 0.71.0) should use sway repo with forc-binaries tarball
        let legacy = Version::new(0, 70, 1);
        let repo = forc_client.repository_for_version(&legacy);
        let tag = forc_client.tag_for_version(&legacy);
        let prefix = forc_client.tarball_prefix_for_version(&legacy);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("sway", "v0.70.1", "forc-binaries")
        );

        // Migrated version (>= 0.71.0) should use forc repo with forc-client tarball
        let migrated = Version::new(0, 71, 0);
        let repo = forc_client.repository_for_version(&migrated);
        let tag = forc_client.tag_for_version(&migrated);
        let prefix = forc_client.tarball_prefix_for_version(&migrated);
        assert_eq!(
            (repo, tag.as_str(), prefix),
            ("forc", "forc-client-0.71.0", "forc-client")
        );
    }

    fn package(
        version: &str,
        fuels_version: Option<&str>,
        targets: &[(&str, &str, &str)],
    ) -> Package {
        Package {
            version: Version::parse(version).unwrap(),
            fuels_version: fuels_version.map(str::to_string),
            target: targets
                .iter()
                .map(|(target, url, hash)| {
                    (
                        target.to_string(),
                        HashedBinary {
                            url: url.to_string(),
                            hash: hash.to_string(),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn serializes_stable_channel_as_legacy_manifest() {
        let channel = Channel {
            published_by: Some("https://github.com/FuelLabs/fuelup/actions/runs/12345".to_string()),
            date: Some("2023-02-13".to_string()),
            pkg: BTreeMap::from([
                (
                    "forc".to_string(),
                    package(
                        "0.35.0",
                        Some("0.36"),
                        &[
                            (
                                "linux_amd64",
                                "https://example.com/forc-linux-amd64",
                                "hash-1",
                            ),
                            (
                                "linux_arm64",
                                "https://example.com/forc-linux-arm64",
                                "hash-2",
                            ),
                            (
                                "darwin_amd64",
                                "https://example.com/forc-darwin-amd64",
                                "hash-3",
                            ),
                            (
                                "darwin_arm64",
                                "https://example.com/forc-darwin-arm64",
                                "hash-4",
                            ),
                        ],
                    ),
                ),
                (
                    "fuel-core".to_string(),
                    package(
                        "0.15.1",
                        None,
                        &[
                            (
                                "aarch64-unknown-linux-gnu",
                                "https://example.com/fuel-core-aarch64-linux",
                                "hash-5",
                            ),
                            (
                                "x86_64-unknown-linux-gnu",
                                "https://example.com/fuel-core-x86_64-linux",
                                "hash-6",
                            ),
                        ],
                    ),
                ),
            ]),
        };

        let serialized = channel_to_toml(&channel).unwrap();
        let expected = r#"published_by = "https://github.com/FuelLabs/fuelup/actions/runs/12345"
date = "2023-02-13"

[pkg.forc]
version = "0.35.0"
fuels_version = "0.36"

[pkg.forc.target.linux_amd64]
url = "https://example.com/forc-linux-amd64"
hash = "hash-1"

[pkg.forc.target.linux_arm64]
url = "https://example.com/forc-linux-arm64"
hash = "hash-2"

[pkg.forc.target.darwin_amd64]
url = "https://example.com/forc-darwin-amd64"
hash = "hash-3"

[pkg.forc.target.darwin_arm64]
url = "https://example.com/forc-darwin-arm64"
hash = "hash-4"

[pkg.fuel-core]
version = "0.15.1"

[pkg.fuel-core.target.aarch64-unknown-linux-gnu]
url = "https://example.com/fuel-core-aarch64-linux"
hash = "hash-5"

[pkg.fuel-core.target.x86_64-unknown-linux-gnu]
url = "https://example.com/fuel-core-x86_64-linux"
hash = "hash-6"
"#;
        assert_eq!(serialized, expected);

        let reparsed = Channel::from_toml(&serialized).unwrap();
        assert_eq!(reparsed.date, channel.date);
        assert_eq!(reparsed.published_by, channel.published_by);
        let forc = &reparsed.pkg["forc"];
        assert_eq!(forc.version, Version::parse("0.35.0").unwrap());
        assert_eq!(forc.fuels_version.as_deref(), Some("0.36"));
        assert_eq!(
            forc.target.keys().collect::<Vec<_>>(),
            vec!["linux_amd64", "linux_arm64", "darwin_amd64", "darwin_arm64"]
        );
        let fuel_core = &reparsed.pkg["fuel-core"];
        assert_eq!(fuel_core.fuels_version, None);
        assert_eq!(
            fuel_core.target.keys().collect::<Vec<_>>(),
            vec!["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
        );
    }

    #[test]
    fn serializes_nightly_channel_without_optional_metadata() {
        let channel = Channel {
            published_by: None,
            date: Some("2023-02-13".to_string()),
            pkg: BTreeMap::from([(
                "fuel-core".to_string(),
                package(
                    "0.10.1+nightly.20220915.bd5901f",
                    None,
                    &[(
                        "x86_64-unknown-linux-gnu",
                        "https://example.com/nightly",
                        "hash",
                    )],
                ),
            )]),
        };

        let serialized = channel_to_toml(&channel).unwrap();
        assert_eq!(
            serialized,
            concat!(
                "date = \"2023-02-13\"\n\n",
                "[pkg.fuel-core]\n",
                "version = \"0.10.1+nightly.20220915.bd5901f\"\n\n",
                "[pkg.fuel-core.target.x86_64-unknown-linux-gnu]\n",
                "url = \"https://example.com/nightly\"\n",
                "hash = \"hash\"\n",
            )
        );
        assert!(!serialized.contains("published_by"));
        assert!(!serialized.contains("fuels_version"));

        let reparsed = Channel::from_toml(&serialized).unwrap();
        assert_eq!(reparsed.date.as_deref(), Some("2023-02-13"));
        assert_eq!(reparsed.published_by, None);
        assert_eq!(
            reparsed.pkg["fuel-core"].version,
            Version::parse("0.10.1+nightly.20220915.bd5901f").unwrap()
        );
    }

    #[test]
    fn serializes_different_channel_dates_and_components() {
        let make_channel = |date: &str, component: &str| Channel {
            published_by: None,
            date: Some(date.to_string()),
            pkg: BTreeMap::from([(
                component.to_string(),
                package(
                    "0.1.0",
                    None,
                    &[("linux_amd64", "https://example.com", "hash")],
                ),
            )]),
        };

        let first = channel_to_toml(&make_channel("2023-01-01", "forc")).unwrap();
        let second = channel_to_toml(&make_channel("2024-12-31", "fuel-core")).unwrap();
        assert_ne!(first, second);
        assert!(first.contains("date = \"2023-01-01\""));
        assert!(first.contains("[pkg.forc]"));
        assert!(second.contains("date = \"2024-12-31\""));
        assert!(second.contains("[pkg.fuel-core]"));
        assert_eq!(
            Channel::from_toml(&first).unwrap().pkg["forc"]
                .version
                .to_string(),
            "0.1.0"
        );
        assert_eq!(
            Channel::from_toml(&second).unwrap().pkg["fuel-core"]
                .version
                .to_string(),
            "0.1.0"
        );
    }

    #[test]
    fn rejects_invalid_package_and_nightly_arguments() {
        assert!(parse_key_val::<String, Version>("forc").is_err());
        assert!(parse_key_val::<String, Version>("forc=not-a-version").is_err());
        assert_eq!(
            parse_key_val::<String, Version>("forc=v0.35.0").unwrap().1,
            Version::parse("0.35.0").unwrap()
        );
        assert!(Args::try_parse_from([
            "build-channel",
            "channel.toml",
            "2023-02-13",
            "forc=not-a-version",
        ])
        .is_err());

        let versions = HashMap::from([("forc".to_string(), Version::parse("0.35.0").unwrap())]);
        let err = validate_components(true, &versions).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Cannot specify versions when building 'nightly' channel"
        );
    }
}
