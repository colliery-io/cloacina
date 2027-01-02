/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The plugin interface version of a built Rust package (CLOACINA-T-1085).
//!
//! A Rust package is a library. Its build uses one version of the
//! `CloacinaPlugin` interface. fidius does not refuse a library of another
//! interface version at load. Its load error names fidius ABI numbers or
//! interface hashes, and the workflow loaders do not check the hash. The
//! descriptor of the library holds the number. So cloacina checks it here,
//! and the error names both versions.
//!
//! A minor release can change the interface. Then a package pinned to the old
//! minor builds again against the old crates and keeps the old interface.
//! Its team changes the pin and publishes again. The server lists such
//! packages ([`needs_new_build_reason`]).

use crate::fleet::PLUGIN_INTERFACE_VERSION;

/// The start of the error of `check_plugin_interface`.
pub(crate) const INTERFACE_MISMATCH: &str = "plugin interface mismatch";

/// The error for a library of interface `built_for`, when a build that loads
/// interface `loads` opens it.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn interface_mismatch(built_for: u32, loads: u32) -> String {
    format!(
        "{INTERFACE_MISMATCH}: the library was built for plugin interface {built_for}, \
         this build loads plugin interface {loads}"
    )
}

/// Refuse a library whose descriptor names another plugin interface version
/// than the [`PLUGIN_INTERFACE_VERSION`] of this build.
pub(crate) fn check_plugin_interface(library_interface: u32) -> Result<(), String> {
    check_plugin_interface_against(library_interface, PLUGIN_INTERFACE_VERSION)
}

/// Refuse a library whose descriptor names another plugin interface version
/// than `loads`.
pub(crate) fn check_plugin_interface_against(
    library_interface: u32,
    loads: u32,
) -> Result<(), String> {
    if library_interface == loads {
        Ok(())
    } else {
        Err(interface_mismatch(library_interface, loads))
    }
}

/// The interface version of the library, as a load error gives it. Two errors
/// give it: the error of `check_plugin_interface`, and the error of a
/// workflow library of an older fidius whose descriptor names it
/// ([`crate::registry::loader::NativeLoadError`]). `None` for any other
/// error.
pub fn built_for_of_error(message: &str) -> Option<u32> {
    let rest = message.split("built for plugin interface ").nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// True when the load failure means that the library has another interface
/// or another fidius ABI. A build from source against the crates of this
/// release fixes such a failure. The fidius texts are the ABI check
/// ("incompatible ABI version") and the hash check ("interface hash
/// mismatch"). The cloacina text is `INTERFACE_MISMATCH`.
pub fn is_stale_artifact_error(message: &str) -> bool {
    message.contains("incompatible ABI version")
        || message.contains("interface hash mismatch")
        || message.contains(INTERFACE_MISMATCH)
}

/// The start of the text of `stale_native_provider`.
const STALE_PROVIDER: &str = "the bundled native provider '";

/// The error for the library of a bundled native provider that has another
/// fidius ABI (CLOACINA-T-1734). `abi` is the ABI of the library and `error`
/// is the fidius text.
///
/// A provider library has no `CloacinaPlugin` descriptor, so its ABI gives
/// the plugin interface. The releases with ABI 600 have interface 9.
#[cfg(any(test, feature = "constructors-wasm"))]
pub(crate) fn stale_native_provider(name: &str, version: &str, abi: u32, error: &str) -> String {
    let built_for = match abi {
        600 => "plugin interface 9",
        _ => "another plugin interface",
    };
    format!(
        "{STALE_PROVIDER}{name}' {version} was built for {built_for} ({error}). Use a release \
         of the provider for Cloacina {}, and publish the package again",
        release_minor()
    )
}

/// The minor of this release (`0.13`), for the step a team takes.
pub(crate) fn release_minor() -> String {
    let release = cloacina_api_types::version::RELEASE;
    cloacina_api_types::version::Release::parse(release)
        .map(|r| r.minor_label())
        .unwrap_or_else(|_| release.to_string())
}

/// The text for a package whose rebuild failed with `error`, an error of
/// [`is_stale_artifact_error`]. The cause is a bundled native provider, or the
/// crates that the package pins.
pub fn stale_rebuild_reason(built_for: Option<u32>, error: &str) -> String {
    let why = if error.contains(STALE_PROVIDER) {
        error
    } else {
        "it resolves the crates of the old release again (a pin to the old minor, or its \
         Cargo.lock)"
    };
    needs_new_build_reason(built_for, why)
}

/// The text for a package that needs a new publish. It gives the interface of
/// the library and the interface that this release loads. It says why the
/// build from the kept source did not fix it, and it gives the step. When
/// `why` has the text of `stale_native_provider`, the step is that text.
pub fn needs_new_build_reason(built_for: Option<u32>, why: &str) -> String {
    let built = format!(
        "{}; this release loads plugin interface {PLUGIN_INTERFACE_VERSION}.",
        built_for_text(built_for)
    );
    if let Some(start) = why.find(STALE_PROVIDER) {
        let cause = why[start..].lines().next().unwrap_or_default();
        return format!("{built} The cause: {}.", cause.trim_end_matches('.'));
    }
    format!(
        "{built} The rebuild from its kept source did not change that: {why}. Change the \
         `cloacina` pin in the package's Cargo.toml to \"{minor}\", update Cargo.lock, and \
         publish the package again.",
        minor = release_minor()
    )
}

/// The text of a package that gets no rebuild from its kept source, because the
/// compiler may not run its code (CLOACINA-T-1781). `why` says what to do.
pub fn refused_rebuild_reason(built_for: Option<u32>, why: &str) -> String {
    format!(
        "{}; this release loads plugin interface {PLUGIN_INTERFACE_VERSION}. The compiler did \
         not build the package again: {why}",
        built_for_text(built_for)
    )
}

/// The text of a package that needs a new publish because the maintenance
/// build could not fetch its dependencies, `tries` times (CLOACINA-T-1499).
/// The step is to fix the source the reason names: the `cloacina` pin is not
/// the cause.
pub fn fetch_failed_reason(built_for: Option<u32>, tries: u32, why: &str) -> String {
    format!(
        "{built}; this release loads plugin interface {PLUGIN_INTERFACE_VERSION}. The rebuild \
         from its kept source could not fetch its dependencies ({tries} tries): {why}. Make \
         that source reachable from the build (its URL, its access, or the tenant's package \
         sources), then publish the package again.",
        built = built_for_text(built_for),
    )
}

fn built_for_text(built_for: Option<u32>) -> String {
    match built_for {
        Some(v) => format!("built for plugin interface {v}"),
        None => "built for another plugin interface or fidius version; the plugin interface \
                 it was built for cannot be read from its library"
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mismatch_names_both_versions_and_reads_back() {
        let msg = interface_mismatch(7, 8);
        assert!(msg.contains("plugin interface 7"), "{msg}");
        assert!(msg.contains("plugin interface 8"), "{msg}");
        assert_eq!(built_for_of_error(&format!("load failed: {msg}")), Some(7));
        assert!(is_stale_artifact_error(&msg));
        assert!(check_plugin_interface(PLUGIN_INTERFACE_VERSION).is_ok());
        assert_eq!(
            check_plugin_interface(PLUGIN_INTERFACE_VERSION + 1).unwrap_err(),
            interface_mismatch(PLUGIN_INTERFACE_VERSION + 1, PLUGIN_INTERFACE_VERSION)
        );
    }

    #[test]
    fn the_stale_classifier_keeps_the_fidius_texts() {
        assert!(is_stale_artifact_error(
            "Failed to load library at /tmp/x.so: incompatible ABI version: got 200, expected 500"
        ));
        assert!(is_stale_artifact_error(
            "interface hash mismatch: got 0xdead, expected 0xbeef"
        ));
        assert!(!is_stale_artifact_error("No space left on device"));
        assert_eq!(
            built_for_of_error("incompatible ABI version: got 200, expected 500"),
            None
        );
    }

    #[test]
    fn the_reason_names_the_versions_and_the_step() {
        let reason = needs_new_build_reason(Some(7), "it resolved the old crates");
        assert!(reason.contains("built for plugin interface 7"), "{reason}");
        assert!(
            reason.contains(&format!(
                "loads plugin interface {PLUGIN_INTERFACE_VERSION}"
            )),
            "{reason}"
        );
        assert!(reason.contains(&release_minor()), "{reason}");
        assert!(reason.contains("publish the package again"), "{reason}");
    }

    /// CLOACINA-T-1734: the step for a native provider names the provider, not
    /// the `cloacina` pin of the package.
    #[test]
    fn the_reason_for_a_stale_native_provider_names_the_provider() {
        let error = stale_native_provider(
            "cloacina-provider-s3",
            "0.1.0",
            600,
            "incompatible ABI version: got 600, expected 700",
        );
        assert!(is_stale_artifact_error(&error), "{error}");
        assert_eq!(built_for_of_error(&error), Some(9));

        let reason = stale_rebuild_reason(Some(9), &format!("describe failed: {error}\nmore"));
        assert!(reason.contains("built for plugin interface 9"), "{reason}");
        assert!(reason.contains("'cloacina-provider-s3' 0.1.0"), "{reason}");
        assert!(reason.contains("publish the package again."), "{reason}");
        assert!(!reason.contains("Cargo.toml"), "{reason}");
        assert!(!reason.contains("more"), "{reason}");

        let unknown = stale_native_provider("p", "0.1.0", 500, "incompatible ABI version");
        assert_eq!(built_for_of_error(&unknown), None);
        let pins = stale_rebuild_reason(Some(9), "incompatible ABI version: got 600");
        assert!(pins.contains("Cargo.toml"), "{pins}");
    }

    #[test]
    fn a_reason_with_no_known_interface_says_it_cannot_be_read() {
        let reason = needs_new_build_reason(None, "it resolved the old crates");
        assert!(reason.contains("cannot be read"), "{reason}");
        assert_eq!(built_for_of_error(&reason), None);
    }
}
