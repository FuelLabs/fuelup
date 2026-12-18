#!/usr/bin/env python3
"""Checks that an installed toolchain holds everything its channel promises.

A channel lists packages. The executables of a package are in `components.toml`.
The `fuelup` that installed the toolchain decides, from the `components.toml`
that is built into it, which packages of the channel it installs, and it skips
the others silently. This script fails when an executable of a package of the
channel is not in the toolchain.

Usage:
    check-installed-toolchain.py <channel.toml> <components.toml> <toolchain bin dir>
"""

import os
import sys
import tomllib


def missing_executables(channel, components, bin_dir):
    """Returns `(package, executable)` for each executable that is not in `bin_dir`."""
    missing = []
    for package in sorted(channel["pkg"]):
        component = components["component"].get(package)
        if component is None:
            raise SystemExit(f"error: package '{package}' of the channel is not in components.toml")
        for executable in component["executables"]:
            path = os.path.join(bin_dir, executable)
            if not (os.path.isfile(path) and os.access(path, os.X_OK)):
                missing.append((package, executable))
    return missing


def main():
    if len(sys.argv) != 4:
        raise SystemExit(__doc__)
    channel_path, components_path, bin_dir = sys.argv[1:]

    with open(channel_path, "rb") as f:
        channel = tomllib.load(f)
    with open(components_path, "rb") as f:
        components = tomllib.load(f)

    if not os.path.isdir(bin_dir):
        raise SystemExit(f"error: '{bin_dir}' is not a directory")

    for package in sorted(channel["pkg"]):
        print(f"{package} {channel['pkg'][package]['version']}")

    missing = missing_executables(channel, components, bin_dir)
    if missing:
        print(f"\nerror: the toolchain in '{bin_dir}' misses executables of the channel:", file=sys.stderr)
        for package, executable in missing:
            print(f"  - {executable} (package '{package}')", file=sys.stderr)
        print(
            "\nThe installed fuelup does not install these packages. Its built-in"
            "\ncomponents.toml is probably older than the channel: release fuelup.",
            file=sys.stderr,
        )
        sys.exit(1)

    print(f"\nThe toolchain in '{bin_dir}' has every executable of the channel.")


if __name__ == "__main__":
    main()
