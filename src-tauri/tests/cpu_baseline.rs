// SPDX-License-Identifier: Apache-2.0

//! Distributed x86-64 binaries must start on CPUs without AVX. The release
//! workflow runs the Linux ones under an emulated x86-64-v2 CPU; Windows has no
//! such step, so the build settings themselves are checked for every target.

use std::collections::BTreeMap;

fn target_cpus(config: &str) -> BTreeMap<String, String> {
    let mut target = None;
    let mut cpus = BTreeMap::new();
    for line in config.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            target = section.strip_prefix("target.").map(str::to_owned);
        } else if let (Some(target), Some((_, value))) = (&target, line.split_once("target-cpu=")) {
            let cpu = value.split(['"', ',', ' ']).next().unwrap_or_default();
            cpus.insert(target.clone(), cpu.to_owned());
        }
    }
    cpus
}

#[test]
fn x86_64_targets_stay_on_the_v2_baseline() {
    let cpus = target_cpus(include_str!("../.cargo/config.toml"));
    for target in ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"] {
        assert_eq!(
            cpus.get(target).map(String::as_str),
            Some("x86-64-v2"),
            "{target}"
        );
    }
}
