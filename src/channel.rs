use crate::{
    constants::{
        CHANNEL_LATEST_FILE_NAME, CHANNEL_MAINNET_FILE_NAME, CHANNEL_NIGHTLY_FILE_NAME,
        CHANNEL_TESTNET_FILE_NAME, DATE_FORMAT_URL_FRIENDLY, FUELUP_GH_PAGES,
    },
    download::{download, DownloadCfg},
    toolchain::{DistToolchainDescription, DistToolchainName},
};
use anyhow::{bail, Result};
use component::Components;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Debug};
use time::Date;
use toml_edit::de;
use tracing::warn;

pub const LATEST: &str = "latest";
pub const STABLE: &str = "stable";
pub const IGNITION: &str = "ignition";
pub const TESTNET: &str = "testnet";
pub const MAINNET: &str = "mainnet";
pub const NIGHTLY: &str = "nightly";

pub const CHANNELS: [&str; 4] = [LATEST, NIGHTLY, TESTNET, MAINNET];

#[derive(Debug, Deserialize, Serialize)]
pub struct HashedBinary {
    pub url: String,
    pub hash: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Channel {
    pub pkg: BTreeMap<String, Package>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Package {
    pub target: BTreeMap<String, HashedBinary>,
    pub version: Version,
    pub fuels_version: Option<String>,
}

pub fn is_dateless_distributed_toolchain(name: &str) -> bool {
    name == TESTNET || name == MAINNET
}

fn format_nightly_url(date: &Date) -> Result<String> {
    Ok(format!(
        "channels/nightly/{}",
        &date.format(DATE_FORMAT_URL_FRIENDLY)?,
    ))
}

fn construct_channel_url(desc: &DistToolchainDescription) -> Result<String> {
    let mut url = FUELUP_GH_PAGES.to_owned();
    match desc.name {
        DistToolchainName::Latest => {
            if let Some(date) = desc.date {
                url.push_str(&format!("channels/latest/channel-fuel-latest-{date}.toml"));
            } else {
                url.push_str(CHANNEL_LATEST_FILE_NAME);
            }
        }

        DistToolchainName::Nightly => {
            if let Some(date) = desc.date {
                url.push_str(&format_nightly_url(&date)?);
                url.push('/');
            }
            url.push_str(CHANNEL_NIGHTLY_FILE_NAME);
        }
        DistToolchainName::Testnet => url.push_str(CHANNEL_TESTNET_FILE_NAME),
        DistToolchainName::Mainnet => url.push_str(CHANNEL_MAINNET_FILE_NAME),
    };

    Ok(url)
}

impl Channel {
    pub fn from_dist_channel(desc: &DistToolchainDescription) -> Result<Self> {
        let channel_url = construct_channel_url(desc)?;
        let toml = match download(&channel_url) {
            Ok(t) => String::from_utf8(t)?,
            Err(_) => bail!("Could not read {}", &channel_url),
        };
        Self::from_toml(&toml)
    }

    pub fn from_toml(toml: &str) -> Result<Self> {
        let channel: Channel = de::from_str(toml)?;
        Ok(channel)
    }

    pub fn build_download_configs(&self) -> Vec<DownloadCfg> {
        let mut cfgs = self
            .pkg
            .iter()
            .filter(|(component_name, _)| Components::contains_published(component_name))
            .map(|(name, package)| {
                DownloadCfg::from_package(name, package).map_err(|_| {
                    warn!(
                        "Failed to recognize component: '{}'.
If this component should be downloadable, try running `fuelup self update` and re-run the installation.",
                        &name
                    )
                })
            })
            .filter_map(Result::ok)
            .collect::<Vec<DownloadCfg>>();
        cfgs.sort_by(|a, b| a.name.cmp(&b.name));
        cfgs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{download::DownloadCfg, file::read_file};

    #[test]
    fn channel_from_toml() {
        let channel_path = std::env::current_dir()
            .unwrap()
            .join("tests/channel-fuel-latest-example.toml");
        let channel_file = read_file("channel-fuel-latest-example", channel_path).unwrap();
        let channel = Channel::from_toml(&channel_file).unwrap();

        assert_eq!(channel.pkg.keys().len(), 2);
        assert!(channel.pkg.contains_key("forc"));
        assert_eq!(
            channel.pkg["forc"].version,
            Version::parse("0.17.0").unwrap()
        );
        assert_eq!(channel.pkg["forc"].fuels_version, Some("0.36".to_string()));
        assert!(channel.pkg.contains_key("fuel-core"));
        assert_eq!(
            channel.pkg["fuel-core"].version,
            Version::parse("0.9.4").unwrap()
        );
        assert_eq!(channel.pkg["fuel-core"].fuels_version, None);

        let targets = &channel.pkg["forc"].target;
        assert_eq!(targets.len(), 4);

        for target in targets.keys() {
            assert!(!targets[target].url.is_empty());
            assert!(!targets[target].hash.is_empty());
        }
        assert!(targets.contains_key("darwin_amd64"));
        assert!(targets.contains_key("darwin_arm64"));
        assert!(targets.contains_key("linux_amd64"));
        assert!(targets.contains_key("linux_arm64"));

        let targets = &channel.pkg["fuel-core"].target;
        assert_eq!(targets.len(), 4);

        for target in targets.keys() {
            assert!(!targets[target].url.is_empty());
            assert!(!targets[target].hash.is_empty());
        }
        assert!(targets.contains_key("aarch64-apple-darwin"));
        assert!(targets.contains_key("aarch64-unknown-linux-gnu"));
        assert!(targets.contains_key("x86_64-apple-darwin"));
        assert!(targets.contains_key("x86_64-unknown-linux-gnu"));
    }

    #[test]
    fn channel_from_toml_nightly() {
        let channel_path = std::env::current_dir()
            .unwrap()
            .join("tests/channel-fuel-nightly-example.toml");
        let channel_file = read_file("channel-fuel-nightly-example", channel_path).unwrap();
        let channel = Channel::from_toml(&channel_file).unwrap();

        assert_eq!(channel.pkg.keys().len(), 2);
        assert!(channel.pkg.contains_key("forc"));
        assert_eq!(
            channel.pkg["forc"].version,
            Version::parse("0.24.3+nightly.20220915.0b69f4d4").unwrap()
        );
        assert!(channel.pkg.contains_key("fuel-core"));
        assert_eq!(
            channel.pkg["fuel-core"].version,
            Version::parse("0.10.1+nightly.20220915.bd5901f").unwrap()
        );

        let targets = &channel.pkg["forc"].target;
        assert_eq!(targets.len(), 4);

        for target in targets.keys() {
            assert!(!targets[target].url.is_empty());
            assert!(!targets[target].hash.is_empty());
        }
        assert!(targets.contains_key("darwin_amd64"));
        assert!(targets.contains_key("darwin_arm64"));
        assert!(targets.contains_key("linux_amd64"));
        assert!(targets.contains_key("linux_arm64"));

        let targets = &channel.pkg["fuel-core"].target;
        assert_eq!(targets.len(), 4);

        for target in targets.keys() {
            assert!(!targets[target].url.is_empty());
            assert!(!targets[target].hash.is_empty());
        }
        assert!(targets.contains_key("aarch64-apple-darwin"));
        assert!(targets.contains_key("aarch64-unknown-linux-gnu"));
        assert!(targets.contains_key("x86_64-apple-darwin"));
        assert!(targets.contains_key("x86_64-unknown-linux-gnu"));
    }

    #[test]
    fn download_cfgs_from_channel() {
        let channel_path = std::env::current_dir()
            .unwrap()
            .join("tests/channel-fuel-latest-example.toml");
        let channel_file = read_file("channel-fuel-latest-example", channel_path).unwrap();
        let channel = Channel::from_toml(&channel_file).unwrap();

        let cfgs: Vec<DownloadCfg> = channel.build_download_configs();

        assert_eq!(cfgs.len(), 2);
        assert_eq!(cfgs[0].name, "forc");
        assert_eq!(cfgs[0].version, Version::parse("0.17.0").unwrap());
        assert_eq!(cfgs[1].name, "fuel-core");
        assert_eq!(cfgs[1].version, Version::parse("0.9.4").unwrap());
    }

    #[test]
    fn channel_toml_roundtrip_preserves_legacy_manifest() {
        // The legacy manifest uses top-level `published_by` metadata and old target names.
        let channel_path = std::env::current_dir()
            .unwrap()
            .join("tests/channel-fuel-latest-example.toml");
        let channel_file = read_file("channel-fuel-latest-example", channel_path).unwrap();
        let channel = Channel::from_toml(&channel_file).unwrap();

        let serialized = toml_edit::ser::to_string(&channel).unwrap();
        let roundtripped = Channel::from_toml(&serialized).unwrap();

        assert_eq!(roundtripped.pkg.len(), channel.pkg.len());
        for (name, package) in &channel.pkg {
            let reparsed = roundtripped.pkg.get(name).unwrap();
            assert_eq!(reparsed.version, package.version);
            assert_eq!(reparsed.fuels_version, package.fuels_version);
            assert_eq!(reparsed.target.len(), package.target.len());
            for (target, binary) in &package.target {
                let reparsed_binary = reparsed.target.get(target).unwrap();
                assert_eq!(reparsed_binary.url, binary.url);
                assert_eq!(reparsed_binary.hash, binary.hash);
            }
        }
    }
}
