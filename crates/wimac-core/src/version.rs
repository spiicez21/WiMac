//! WiMac's four-part release version (`major.minor.patch.build`).
//!
//! The first three parts come from the workspace `Cargo.toml`; the build
//! number from `WIMAC_BUILD` at compile time (set by the release workflow
//! from the tag), defaulting to 0 for local builds.

/// Release channel shown next to the version.
pub const CHANNEL: &str = "beta";

/// Pure: join a semver `x.y.z` and a build number.
pub fn four_part(semver: &str, build: &str) -> String {
    let base = semver.split(['-', '+']).next().unwrap_or(semver);
    let build = if build.chars().all(|c| c.is_ascii_digit()) && !build.is_empty() {
        build
    } else {
        "0"
    };
    format!("{base}.{build}")
}

/// This build's version, e.g. `1.0.0.0`.
pub fn version() -> String {
    four_part(
        env!("CARGO_PKG_VERSION"),
        option_env!("WIMAC_BUILD").unwrap_or("0"),
    )
}

/// Version with channel, e.g. `1.0.0.0 beta`.
pub fn display() -> String {
    format!("{} {CHANNEL}", version())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_parts() {
        assert_eq!(four_part("1.0.0", "7"), "1.0.0.7");
        assert_eq!(four_part("1.2.3-beta.1", "0"), "1.2.3.0");
        assert_eq!(four_part("1.0.0", ""), "1.0.0.0");
        assert_eq!(four_part("1.0.0", "x1"), "1.0.0.0");
        assert!(display().ends_with(" beta"));
    }
}
